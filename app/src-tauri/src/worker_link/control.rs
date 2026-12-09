//! The controller's half of the worker link (`ant-queen/docs/worker-link.md`, section 4): the frames a person's
//! app sends to drive a worker, and what each frame from ant-queen means. Pure values: no socket, no clock, so
//! the rules are tested alone. The worker's half is ant-worker's `sessions`; the frames are `ant_link`'s.

use std::collections::HashMap;

use ant_link::frame::{Frame, kind};
use ant_link::sequence::{Arrival, Inbox, Outbox};
use serde_json::{Value, json};

/// What a frame from ant-queen means for the app.
#[derive(Debug, PartialEq)]
pub enum Heard {
    /// Send this back at once (a pong to queen's ping).
    Reply(Frame),
    /// Queen made session `session` for the `open` numbered `id`; the worker's own answer follows.
    Opened { id: String, session: String },
    /// The answer to request `id`: the worker's result, or why it or queen refused.
    Answered { id: String, session: String, result: Result<Value, String> },
    /// A notification from the worker's Codex (`{method, params}`), or queen's `worker/offline`.
    Event { session: String, body: Value },
    /// Codex waits on the person: the card to show (`ant_codex::requests::card`).
    Question { session: String, body: Value },
    /// The session is over, and why.
    Ended { session: String, reason: String },
    /// Queen refused something with no request to pin it on; on a session when `session` is not empty.
    Refused { session: String, message: String },
    /// Nothing to do (a pong, a frame already seen).
    Nothing,
}

/// The numbering of one open session.
#[derive(Default)]
struct Numbering {
    outbox: Outbox,
    inbox: Inbox,
}

/// One control connection's sessions. Request ids are unique on the connection.
#[derive(Default)]
pub struct Control {
    sessions: HashMap<String, Numbering>,
    last_id: u64,
}

impl Control {
    /// A new id for an `open` or a `request`.
    pub fn next_id(&mut self) -> String {
        self.last_id += 1;
        format!("c{}", self.last_id)
    }

    /// The sessions still open.
    pub fn sessions(&self) -> Vec<String> {
        self.sessions.keys().cloned().collect()
    }

    /// Asks queen for a session on the connection's worker. `params` reaches the worker as the open's `params`.
    pub fn open(&self, id: &str, params: Value) -> Frame {
        Frame { id: id.to_owned(), ..Frame::bare(kind::OPEN, params) }
    }

    /// A Codex request (`{method, params}`) in `session`.
    pub fn request(&mut self, session: &str, id: &str, method: &str, params: Value) -> Result<Frame, String> {
        self.numbered(session, kind::REQUEST, id, json!({"method": method, "params": params}))
    }

    /// The person's answer to question `question` (the JSON-RPC id Codex gave it): `decision` is `accept`,
    /// `acceptForSession` or `decline`; `answer` is the text for a question that asked for one.
    pub fn answer(&mut self, session: &str, question: Value, decision: &str, answer: Option<&str>) -> Result<Frame, String> {
        let mut body = json!({"id": question, "decision": decision});
        if let Some(text) = answer {
            body["answer"] = json!(text);
        }
        self.numbered(session, kind::ANSWER, "", body)
    }

    /// Ends `session`. Queen tells the worker; nothing comes back for it.
    pub fn close(&mut self, session: &str, reason: &str) -> Result<Frame, String> {
        let frame = self.numbered(session, kind::CLOSE, "", json!({"reason": reason}))?;
        self.sessions.remove(session);
        Ok(frame)
    }

    fn numbered(&mut self, session: &str, t: &str, id: &str, body: Value) -> Result<Frame, String> {
        let s = self.sessions.get_mut(session).ok_or("This session on the worker has ended.")?;
        Ok(s.outbox.stamp(Frame::in_session(t, session, id, body), s.inbox.received()))
    }

    /// What one frame from queen means.
    pub fn receive(&mut self, frame: Frame) -> Heard {
        match frame.t.as_str() {
            kind::PING => Heard::Reply(Frame::bare(kind::PONG, Value::Null)),
            kind::WELCOME if !frame.s.is_empty() => {
                self.sessions.insert(frame.s.clone(), Numbering::default());
                Heard::Opened { id: frame.id, session: frame.s }
            }
            kind::ERROR => refused(frame),
            // Queen's own frames in a session carry no number: its close, its `worker/offline` event.
            kind::CLOSE if frame.n == 0 => self.end(frame.s, reason(&frame.body)),
            kind::EVENT if frame.n == 0 => Heard::Event { session: frame.s, body: frame.body },
            kind::RESPONSE | kind::EVENT | kind::QUESTION | kind::CLOSE => self.worker_said(frame),
            _ => Heard::Nothing,
        }
    }

    /// A numbered frame the worker sent in a session.
    fn worker_said(&mut self, frame: Frame) -> Heard {
        let Some(s) = self.sessions.get_mut(&frame.s) else { return Heard::Nothing };
        match s.inbox.arrive(frame.n) {
            Arrival::Next => {}
            Arrival::Duplicate => return Heard::Nothing,
            // Queen keeps order on one connection, so a hole means frames were lost for good.
            Arrival::Gap => return self.end(frame.s, "Frames from the worker were lost; open the session again.".into()),
        }
        let Frame { t, s: session, id, body, .. } = frame;
        match t.as_str() {
            kind::RESPONSE => Heard::Answered { id, session, result: outcome(body) },
            kind::EVENT => Heard::Event { session, body },
            kind::QUESTION => Heard::Question { session, body },
            _ => {
                let why = reason(&body);
                self.end(session, why)
            }
        }
    }

    fn end(&mut self, session: String, reason: String) -> Heard {
        if self.sessions.remove(&session).is_none() {
            return Heard::Nothing;
        }
        Heard::Ended { session, reason }
    }
}

/// An `error` frame: the answer to the request it names, else a refusal on its session or the connection.
fn refused(frame: Frame) -> Heard {
    let (code, message) = frame.error_parts();
    let message = if message.is_empty() { code } else { message };
    if frame.id.is_empty() {
        return Heard::Refused { session: frame.s, message };
    }
    Heard::Answered { id: frame.id, session: frame.s, result: Err(message) }
}

/// The body of a worker's `response`: `{result}` or `{error}`, where the error is Codex's text or JSON-RPC error.
fn outcome(mut body: Value) -> Result<Value, String> {
    match body.get_mut("error").map(Value::take) {
        None | Some(Value::Null) => Ok(body.get_mut("result").map(Value::take).unwrap_or(Value::Null)),
        Some(Value::String(text)) => Err(text),
        Some(error) => Err(error.get("message").and_then(Value::as_str).map_or_else(|| error.to_string(), str::to_owned)),
    }
}

fn reason(body: &Value) -> String {
    body.get("reason").and_then(Value::as_str).unwrap_or("the session ended").to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from_queen(text: &str) -> Frame {
        serde_json::from_str(text).unwrap()
    }

    /// A control with session `ses_1` open.
    fn opened() -> Control {
        let mut c = Control::default();
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"welcome","s":"ses_1","id":"c1","body":{"session":"ses_1"}}"#)),
            Heard::Opened { id: "c1".into(), session: "ses_1".into() }
        );
        c
    }

    #[test]
    fn an_open_carries_its_id_and_parameters_but_no_session_or_number() {
        let mut c = Control::default();
        let id = c.next_id();
        let f = c.open(&id, json!({"cwd": "/srv"}));
        assert_eq!(serde_json::to_value(&f).unwrap(), json!({"v": 1, "t": "open", "id": "c1", "body": {"cwd": "/srv"}}));
        assert_ne!(c.next_id(), id, "ids are not reused on a connection");
    }

    #[test]
    fn requests_are_numbered_from_one_and_acknowledge_what_the_worker_sent() {
        let mut c = opened();
        let first = c.request("ses_1", "c2", "thread/start", json!({})).unwrap();
        assert_eq!((first.t.as_str(), first.s.as_str(), first.n, first.a), ("request", "ses_1", 1, 0));
        assert_eq!(first.body, json!({"method": "thread/start", "params": {}}));
        c.receive(from_queen(r#"{"v":1,"t":"response","s":"ses_1","n":1,"id":"c1","body":{"result":{}}}"#));
        let second = c.request("ses_1", "c3", "turn/start", json!({})).unwrap();
        assert_eq!((second.n, second.a), (2, 1));
    }

    #[test]
    fn nothing_can_be_sent_in_a_session_that_is_not_open() {
        let mut c = Control::default();
        assert!(c.request("ses_9", "c1", "turn/start", json!({})).is_err());
        assert!(c.answer("ses_9", json!(1), "accept", None).is_err());
    }

    #[test]
    fn a_response_answers_its_request_with_the_result_or_the_error() {
        let mut c = opened();
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"response","s":"ses_1","n":1,"id":"c1","body":{"result":{"engine":"codex"}}}"#)),
            Heard::Answered { id: "c1".into(), session: "ses_1".into(), result: Ok(json!({"engine": "codex"})) }
        );
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"response","s":"ses_1","n":2,"id":"c2","body":{"error":"codex is not installed"}}"#)),
            Heard::Answered { id: "c2".into(), session: "ses_1".into(), result: Err("codex is not installed".into()) }
        );
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"response","s":"ses_1","n":3,"id":"c3","body":{"error":{"code":-1,"message":"bad"}}}"#)),
            Heard::Answered { id: "c3".into(), session: "ses_1".into(), result: Err("bad".into()) }
        );
    }

    #[test]
    fn queen_refusing_a_request_answers_it_and_refusing_the_connection_does_not() {
        let mut c = Control::default();
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"error","id":"c1","body":{"code":"worker_offline","message":"the worker is not connected"}}"#)),
            Heard::Answered { id: "c1".into(), session: String::new(), result: Err("the worker is not connected".into()) }
        );
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"error","body":{"code":"forbidden"}}"#)),
            Heard::Refused { session: String::new(), message: "forbidden".into() }
        );
    }

    #[test]
    fn events_and_questions_pass_through_once_in_order() {
        let mut c = opened();
        let event = r#"{"v":1,"t":"event","s":"ses_1","n":1,"body":{"method":"turn/started","params":{}}}"#;
        assert_eq!(
            c.receive(from_queen(event)),
            Heard::Event { session: "ses_1".into(), body: json!({"method": "turn/started", "params": {}}) }
        );
        assert_eq!(c.receive(from_queen(event)), Heard::Nothing, "a replayed frame is not shown twice");
        assert_eq!(
            c.receive(from_queen(r#"{"v":1,"t":"question","s":"ses_1","n":2,"body":{"id":50,"method":"item/commandExecution/requestApproval"}}"#)),
            Heard::Question { session: "ses_1".into(), body: json!({"id": 50, "method": "item/commandExecution/requestApproval"}) }
        );
    }

    #[test]
    fn a_missing_frame_ends_the_session() {
        let mut c = opened();
        let heard = c.receive(from_queen(r#"{"v":1,"t":"event","s":"ses_1","n":3,"body":{}}"#));
        assert!(matches!(heard, Heard::Ended { ref session, .. } if session == "ses_1"));
        assert!(c.sessions().is_empty());
    }

    #[test]
    fn queen_says_when_the_worker_went_offline_without_a_number() {
        let mut c = opened();
        let heard = c.receive(from_queen(r#"{"v":1,"t":"event","s":"ses_1","body":{"method":"worker/offline","params":{}}}"#));
        assert_eq!(heard, Heard::Event { session: "ses_1".into(), body: json!({"method": "worker/offline", "params": {}}) });
        // The worker's own numbering is untouched: its next frame is still 1.
        assert!(matches!(c.receive(from_queen(r#"{"v":1,"t":"event","s":"ses_1","n":1,"body":{}}"#)), Heard::Event { .. }));
    }

    #[test]
    fn a_close_from_queen_or_the_worker_ends_the_session_once() {
        let mut c = opened();
        let close = r#"{"v":1,"t":"close","s":"ses_1","body":{"reason":"access withdrawn"}}"#;
        assert_eq!(c.receive(from_queen(close)), Heard::Ended { session: "ses_1".into(), reason: "access withdrawn".into() });
        assert_eq!(c.receive(from_queen(close)), Heard::Nothing);

        let mut c = opened();
        let heard = c.receive(from_queen(r#"{"v":1,"t":"close","s":"ses_1","n":1,"body":{"reason":"Codex exited"}}"#));
        assert_eq!(heard, Heard::Ended { session: "ses_1".into(), reason: "Codex exited".into() });
    }

    #[test]
    fn closing_a_session_says_so_once_and_forgets_it() {
        let mut c = opened();
        let f = c.close("ses_1", "closed by the person").unwrap();
        assert_eq!((f.t.as_str(), f.n), ("close", 1));
        assert!(c.close("ses_1", "again").is_err());
        assert!(c.sessions().is_empty());
    }

    #[test]
    fn an_answer_carries_the_question_id_and_the_decision() {
        let mut c = opened();
        let f = c.answer("ses_1", json!(50), "accept", None).unwrap();
        assert_eq!(f.body, json!({"id": 50, "decision": "accept"}));
        let f = c.answer("ses_1", json!("q2"), "accept", Some("blue")).unwrap();
        assert_eq!((f.n, f.body.clone()), (2, json!({"id": "q2", "decision": "accept", "answer": "blue"})));
    }

    #[test]
    fn queen_pings_are_answered() {
        let mut c = Control::default();
        assert_eq!(c.receive(from_queen(r#"{"v":1,"t":"ping"}"#)), Heard::Reply(Frame::bare(kind::PONG, Value::Null)));
        assert_eq!(c.receive(from_queen(r#"{"v":1,"t":"pong"}"#)), Heard::Nothing);
    }
}
