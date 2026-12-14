//! Driving an ant-worker from this app through ant-queen (`ant-queen/docs/worker-link.md`). A person picks a worker
//! they may drive, opens a session (the worker starts a Codex for it), and runs turns in one Codex thread there.
//! The worker's Codex applies its own sandbox and approvals; this app sends only the thread's folder and the text.

pub mod commands;
mod connection;
mod control;

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use serde_json::{Value, json};

pub use connection::{Connection, Listener};
pub use control::Heard;

/// The control URL for `worker`: the gateway (`https://…/v1`) as a WebSocket address.
pub fn control_url(gateway: &str, worker: &str) -> Result<String, String> {
    let mut url = url::Url::parse(&format!("{}/link/control", gateway.trim_end_matches('/')))
        .map_err(|_| "the gateway URL is not valid".to_owned())?;
    let scheme = match url.scheme() {
        "https" => "wss",
        "http" => "ws",
        _ => return Err("the gateway URL must be HTTPS".to_owned()),
    };
    url.set_scheme(scheme).map_err(|_| "the gateway URL cannot carry a WebSocket".to_owned())?;
    url.query_pairs_mut().append_pair("worker", worker);
    Ok(url.into())
}

/// What `thread/start` gets: only the folder on the worker, when the person named one.
pub fn thread_params(cwd: Option<&str>) -> Value {
    match cwd.map(str::trim).filter(|c| !c.is_empty()) {
        Some(cwd) => json!({"cwd": cwd}),
        None => json!({}),
    }
}

/// What `turn/start` gets: the person's text in the session's thread.
pub fn turn_params(thread: &str, text: &str) -> Value {
    json!({"threadId": thread, "input": [{"type": "text", "text": text, "text_elements": []}]})
}

/// A session open on a worker: the connection it travels on and, for one the Workers page opened, its one Codex
/// thread. A session the chat opened (`connect`) has none of its own: the chat sends its threads' requests itself.
struct Remote {
    connection: Arc<Connection>,
    thread: Option<String>,
}

/// The person's control connections (one per worker) and the sessions open on them.
#[derive(Default)]
pub struct WorkerLinks {
    connections: tokio::sync::Mutex<HashMap<String, Arc<Connection>>>,
    sessions: Mutex<HashMap<String, Remote>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl WorkerLinks {
    /// Opens a session on `worker` and starts a thread in it. `url` is its control URL, `token` the person's.
    /// Returns `{session, worker, online, thread, server}`.
    pub async fn open(&self, url: &str, token: &str, worker: &str, cwd: Option<&str>, listener: Listener) -> Result<Value, String> {
        let connection = self.connection(url, token, worker, listener).await?;
        let (session, started) = connection.open().await?;
        let thread = match connection.request(&session, "thread/start", thread_params(cwd)).await {
            Ok(result) => result,
            Err(why) => {
                connection.close(&session);
                return Err(why);
            }
        };
        let Some(thread_id) = thread.pointer("/thread/id").and_then(Value::as_str).map(str::to_owned) else {
            connection.close(&session);
            return Err("The worker's Codex started no thread.".to_owned());
        };
        lock(&self.sessions).insert(session.clone(), Remote { connection: connection.clone(), thread: Some(thread_id) });
        Ok(json!({
            "session": session,
            "worker": worker,
            "online": connection.worker_online,
            "thread": thread["thread"],
            "server": started["server"],
        }))
    }

    /// Opens a session on `worker` for the chat, which then sends its own requests (`request`): the worker starts a
    /// Codex for it under the person's policy. Returns `{session, worker, online, server}`.
    pub async fn connect(&self, url: &str, token: &str, worker: &str, listener: Listener) -> Result<Value, String> {
        let connection = self.connection(url, token, worker, listener).await?;
        let (session, started) = connection.open().await?;
        lock(&self.sessions).insert(session.clone(), Remote { connection: connection.clone(), thread: None });
        Ok(json!({"session": session, "worker": worker, "online": connection.worker_online, "server": started["server"]}))
    }

    /// Sends a Codex request into `session`. The worker refuses a method a session there may not call.
    pub async fn request(&self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        let connection = lock(&self.sessions).get(session).map(|r| r.connection.clone()).ok_or("This session on the worker has ended.")?;
        connection.request(session, method, params).await
    }

    /// The live connection to `worker`, dialling a new one when there is none.
    async fn connection(&self, url: &str, token: &str, worker: &str, listener: Listener) -> Result<Arc<Connection>, String> {
        let mut connections = self.connections.lock().await;
        if let Some(live) = connections.get(worker).filter(|c| !c.has_ended()) {
            return Ok(live.clone());
        }
        let dialled = Connection::dial(url, token, listener).await?;
        connections.insert(worker.to_owned(), dialled.clone());
        Ok(dialled)
    }

    fn remote(&self, session: &str) -> Result<(Arc<Connection>, String), String> {
        let sessions = lock(&self.sessions);
        let remote = sessions.get(session).ok_or("This session on the worker has ended.")?;
        let thread = remote.thread.clone().ok_or("This session has no thread of its own.")?;
        Ok((remote.connection.clone(), thread))
    }

    /// Starts a turn; its progress arrives as events. Returns Codex's answer (`{turn}`).
    pub async fn turn(&self, session: &str, text: &str) -> Result<Value, String> {
        if text.trim().is_empty() {
            return Err("Write something for the worker to do.".to_owned());
        }
        let (connection, thread) = self.remote(session)?;
        connection.request(session, "turn/start", turn_params(&thread, text)).await
    }

    /// Stops the running turn `turn`.
    pub async fn interrupt(&self, session: &str, turn: &str) -> Result<(), String> {
        let (connection, thread) = self.remote(session)?;
        connection.request(session, "turn/interrupt", json!({"threadId": thread, "turnId": turn})).await.map(drop)
    }

    /// The person's answer to a question (an approval card) Codex asked in `session`.
    pub fn answer(&self, session: &str, question: Value, decision: &str, text: Option<&str>) -> Result<(), String> {
        let connection = lock(&self.sessions).get(session).map(|r| r.connection.clone()).ok_or("This session on the worker has ended.")?;
        connection.answer(session, question, decision, text)
    }

    /// Ends `session` on the worker.
    pub fn close(&self, session: &str) {
        if let Some(remote) = lock(&self.sessions).remove(session) {
            remote.connection.close(session);
        }
    }

    /// Forgets a session that ended on its own (the worker or queen closed it, the connection dropped).
    pub fn forget(&self, session: &str) {
        lock(&self.sessions).remove(session);
    }

    /// Drops every connection (signing out): the person's sessions on workers end.
    pub async fn hang_up_all(&self) {
        lock(&self.sessions).clear();
        for (_, connection) in self.connections.lock().await.drain() {
            connection.hang_up();
        }
    }
}

#[cfg(test)]
mod tests;
