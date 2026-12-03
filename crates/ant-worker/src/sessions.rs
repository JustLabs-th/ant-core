//! The sessions people have open on this worker. Each has its own engine; frames in from queen drive it, and
//! what it says goes out as numbered frames that are kept so a reconnect can fill any hole.
//!
//! The engine is the part that knows what a request means (`ant-engine/PROTOCOL.md`); this module only
//! carries frames to it and back.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use ant_engine::{Backend, Engine, EventSink};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use crate::frame::{Frame, kind};
use crate::sequence::{Arrival, Inbox, Outbox};

struct Session {
    engine: Arc<Engine>,
    outbox: Outbox,
    inbox: Inbox,
}

#[derive(Default)]
struct State {
    sessions: HashMap<String, Session>,
    /// Where frames go while there is a connection to queen; none between connections.
    link: Option<UnboundedSender<Frame>>,
}

pub struct Sessions {
    home: PathBuf,
    backend: Arc<dyn Backend>,
    state: Mutex<State>,
}

/// Hands what an engine says to the session's frames.
struct FrameSink {
    sessions: Weak<Sessions>,
    session: String,
}

impl EventSink for FrameSink {
    fn event(&self, _connection: u64, method: &str, params: Value) {
        if let Some(sessions) = self.sessions.upgrade() {
            sessions.say(&self.session, kind::EVENT, "", json!({"method": method, "params": params}));
        }
    }

    fn approval(&self, _connection: u64, message: Value) {
        if let Some(sessions) = self.sessions.upgrade() {
            sessions.say(&self.session, kind::QUESTION, "", message);
        }
    }
}

impl Sessions {
    pub fn new(home: PathBuf, backend: Arc<dyn Backend>) -> Arc<Self> {
        Arc::new(Self { home, backend, state: Mutex::default() })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Sends a frame of `session`, numbered, and keeps it. Without a connection it waits in the kept frames.
    fn say(&self, session: &str, t: &str, id: &str, body: Value) {
        let mut state = self.lock();
        let Some(s) = state.sessions.get_mut(session) else { return };
        let frame = s.outbox.stamp(Frame::in_session(t, session, id, body), s.inbox.received());
        if let Some(link) = &state.link {
            let _ = link.send(frame);
        }
    }

    /// A connection to queen is up: frames go to it, and each session replays what queen says it missed.
    /// `received` is, per session, the highest frame queen has from this worker.
    pub fn attach(&self, link: UnboundedSender<Frame>, received: &[(String, u64)]) {
        let mut state = self.lock();
        for (session, s) in &state.sessions {
            let known = received.iter().find(|(id, _)| id == session).map_or(0, |(_, n)| *n);
            for frame in s.outbox.after(known) {
                let _ = link.send(frame);
            }
        }
        state.link = Some(link);
    }

    pub fn detach(&self) {
        self.lock().link = None;
    }

    /// For each session, the highest frame received from queen: what a reconnecting `hello` asks to resume from.
    pub fn resume_points(&self) -> Vec<(String, u64)> {
        self.lock().sessions.iter().map(|(id, s)| (id.clone(), s.inbox.received())).collect()
    }

    /// Carries out one frame queen sent.
    pub async fn handle(self: &Arc<Self>, frame: Frame) {
        match frame.t.as_str() {
            kind::OPEN => self.open(frame).await,
            kind::REQUEST | kind::ANSWER | kind::CLOSE => self.in_session(frame).await,
            kind::ERROR => {
                let (code, message) = frame.error_parts();
                tracing::warn!(session = %frame.s, %code, "queen: {message}");
            }
            other => tracing::debug!("ignoring a {other} frame"),
        }
    }

    async fn open(self: &Arc<Self>, frame: Frame) {
        let engine = Arc::new(Engine::new(self.home.clone(), self.backend.clone()));
        let sink = Arc::new(FrameSink { sessions: Arc::downgrade(self), session: frame.s.clone() });
        let connected = engine.connect(sink).await;
        self.lock().sessions.insert(frame.s.clone(), Session { engine, outbox: Outbox::default(), inbox: Inbox::default() });
        self.say(&frame.s, kind::RESPONSE, &frame.id, answer(connected));
    }

    async fn in_session(self: &Arc<Self>, frame: Frame) {
        let engine = {
            let mut state = self.lock();
            let Some(s) = state.sessions.get_mut(&frame.s) else { return };
            match s.inbox.arrive(frame.n) {
                Arrival::Next => {}
                Arrival::Duplicate => return,
                Arrival::Gap => {
                    tracing::warn!(session = %frame.s, n = frame.n, "a frame from queen is missing");
                    return;
                }
            }
            s.engine.clone()
        };
        match frame.t.as_str() {
            kind::REQUEST => {
                let this = self.clone();
                // A request can take a while; the link must keep reading meanwhile.
                tokio::spawn(async move {
                    let method = frame.body.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
                    let params = frame.body.get("params").cloned().unwrap_or(Value::Null);
                    let result = engine.request(&method, params).await;
                    this.say(&frame.s, kind::RESPONSE, &frame.id, answer(result));
                });
            }
            kind::ANSWER => {
                let id = frame.body.get("id").cloned().unwrap_or(Value::Null);
                let decision = frame.body.get("decision").and_then(Value::as_str).unwrap_or("no");
                let text = frame.body.get("answer").and_then(Value::as_str).map(str::to_string);
                if let Err(e) = engine.respond(id, decision, text).await {
                    tracing::warn!(session = %frame.s, "answer not accepted: {e}");
                }
            }
            _ => {
                engine.disconnect().await;
                self.lock().sessions.remove(&frame.s);
            }
        }
    }
}

/// An engine's result as the body of a `response`: `{result}` or `{error}`.
fn answer(result: Result<Value, String>) -> Value {
    match result {
        Ok(result) => json!({"result": result}),
        Err(error) => json!({"error": error}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::NoGrantBackend;

    fn sessions() -> (Arc<Sessions>, tempfile::TempDir) {
        let home = tempfile::tempdir().unwrap();
        (Sessions::new(home.path().to_path_buf(), Arc::new(NoGrantBackend)), home)
    }

    fn open_frame(session: &str) -> Frame {
        Frame::in_session(kind::OPEN, session, "o1", json!({"person": {"id": "u1"}, "params": {}}))
    }

    fn request(session: &str, n: u64, id: &str, method: &str) -> Frame {
        let mut f = Frame::in_session(kind::REQUEST, session, id, json!({"method": method, "params": {}}));
        f.n = n;
        f
    }

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Frame>) -> Frame {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn opening_a_session_answers_with_the_engine_connection() {
        let (sessions, _home) = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        let reply = next(&mut rx).await;
        assert_eq!((reply.t.as_str(), reply.s.as_str(), reply.id.as_str(), reply.n), (kind::RESPONSE, "ses_1", "o1", 1));
        assert_eq!(reply.body["result"]["binary"], "ant-core");
    }

    #[tokio::test]
    async fn a_request_is_answered_once_even_if_queen_sends_it_twice() {
        let (sessions, _home) = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        let reply = next(&mut rx).await;
        assert_eq!((reply.t.as_str(), reply.id.as_str(), reply.n), (kind::RESPONSE, "r1", 2));
        assert_eq!(reply.a, 1, "it acknowledges the request it answers");
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        assert!(rx.try_recv().is_err(), "a replayed request was run again");
    }

    #[tokio::test]
    async fn a_request_the_engine_refuses_comes_back_as_an_error() {
        let (sessions, _home) = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "no/such/method")).await;
        let reply = next(&mut rx).await;
        assert!(reply.body["error"].is_string(), "{:?}", reply.body);
    }

    #[tokio::test]
    async fn a_reconnect_replays_only_what_queen_did_not_get() {
        let (sessions, _home) = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        next(&mut rx).await;
        sessions.detach();

        sessions.handle(request("ses_1", 2, "r2", "model/list")).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[("ses_1".to_string(), 2)]);
        let replayed = next(&mut rx).await;
        assert_eq!((replayed.id.as_str(), replayed.n), ("r2", 3), "frames 1 and 2 reached queen; frame 3 did not");
        assert_eq!(sessions.resume_points(), vec![("ses_1".to_string(), 2)]);
    }

    #[tokio::test]
    async fn closing_a_session_forgets_it() {
        let (sessions, _home) = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        let mut close = Frame::in_session(kind::CLOSE, "ses_1", "", Value::Null);
        close.n = 1;
        sessions.handle(close).await;
        assert!(sessions.resume_points().is_empty());
    }
}
