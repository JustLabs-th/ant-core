//! Driving an ant-worker from this app through ant-queen (`ant-queen/docs/worker-link.md`). A person picks a worker
//! they may drive, opens a session (the worker starts a Codex for it), and the chat sends that Codex its requests.
//! The worker's Codex applies its own sandbox and approvals; the worker refuses a method a session may not call.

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

/// The person's control connections (one per worker) and the sessions open on them.
#[derive(Default)]
pub struct WorkerLinks {
    connections: tokio::sync::Mutex<HashMap<String, Arc<Connection>>>,
    sessions: Mutex<HashMap<String, Arc<Connection>>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl WorkerLinks {
    /// Opens a session on `worker` for the chat, which then sends its own requests (`request`): the worker starts a
    /// Codex for it under the person's policy. Returns `{session, worker, online, server}`.
    pub async fn connect(&self, url: &str, token: &str, worker: &str, listener: Listener) -> Result<Value, String> {
        let connection = self.connection(url, token, worker, listener).await?;
        let (session, started) = connection.open().await?;
        lock(&self.sessions).insert(session.clone(), connection.clone());
        Ok(json!({"session": session, "worker": worker, "online": connection.worker_online, "server": started["server"]}))
    }

    /// Sends a Codex request into `session`. The worker refuses a method a session there may not call.
    pub async fn request(&self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        let connection = lock(&self.sessions).get(session).cloned().ok_or("This session on the worker has ended.")?;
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

    /// The person's answer to a question (an approval card) Codex asked in `session`.
    pub fn answer(&self, session: &str, question: Value, decision: &str, text: Option<&str>) -> Result<(), String> {
        let connection = lock(&self.sessions).get(session).cloned().ok_or("This session on the worker has ended.")?;
        connection.answer(session, question, decision, text)
    }

    /// Ends `session` on the worker.
    pub fn close(&self, session: &str) {
        if let Some(connection) = lock(&self.sessions).remove(session) {
            connection.close(session);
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
