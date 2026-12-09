//! What goes over the link through ant-queen (`ant-queen/docs/worker-link.md`, section 4). Plain data: nothing
//! here opens a socket.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// The protocol versions this side speaks.
pub const VERSION_MIN: u32 = 1;
pub const VERSION_MAX: u32 = 1;

/// Frame types.
pub mod kind {
    pub const HELLO: &str = "hello";
    pub const WELCOME: &str = "welcome";
    pub const OPEN: &str = "open";
    pub const REQUEST: &str = "request";
    pub const RESPONSE: &str = "response";
    pub const EVENT: &str = "event";
    pub const QUESTION: &str = "question";
    pub const ANSWER: &str = "answer";
    pub const CLOSE: &str = "close";
    pub const PING: &str = "ping";
    pub const PONG: &str = "pong";
    pub const ERROR: &str = "error";
}

/// One message. Within a session each side numbers its own frames from 1 (`n`) and acknowledges the other
/// side's by putting the highest number it has received in `a`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Frame {
    pub v: u32,
    pub t: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub s: String,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub n: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub a: u64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub id: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub body: Value,
}

fn versions() -> Value {
    json!({"min": VERSION_MIN, "max": VERSION_MAX})
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Frame {
    /// A frame outside any session (hello, ping, pong).
    pub fn bare(t: &str, body: Value) -> Self {
        Self { v: VERSION_MAX, t: t.to_string(), s: String::new(), n: 0, a: 0, id: String::new(), body }
    }

    /// A frame of a session; the sequence numbers are filled in when it is sent.
    pub fn in_session(t: &str, session: &str, id: &str, body: Value) -> Self {
        Self { v: VERSION_MAX, t: t.to_string(), s: session.to_string(), n: 0, a: 0, id: id.to_string(), body }
    }

    /// The `hello` a worker opens with. `resume` names the sessions it had and the last frame queen sent for each.
    pub fn hello(worker_id: &str, secret: &str, resume: &[(String, u64)]) -> Self {
        let resume: Vec<Value> = resume.iter().map(|(s, a)| json!({"s": s, "a": a})).collect();
        Self::bare(
            kind::HELLO,
            json!({
                "versions": versions(),
                "id": worker_id,
                "secret": secret,
                "resume": resume,
            }),
        )
    }

    /// The `hello` a person's app opens a control connection with. It carries no credential: the person's
    /// bearer token was checked when the connection was made.
    pub fn control_hello() -> Self {
        Self::bare(kind::HELLO, json!({"versions": versions()}))
    }

    /// How the other side says "I refused": `(code, message)` of an `error` frame.
    pub fn error_parts(&self) -> (String, String) {
        let text = |k: &str| self.body.get(k).and_then(Value::as_str).unwrap_or_default().to_string();
        (text("code"), text("message"))
    }
}

/// What queen's `welcome` says about sessions this side had: for each, the highest frame queen received.
pub fn received_by_queen(welcome: &Frame) -> Vec<(String, u64)> {
    let Some(sessions) = welcome.body.get("sessions").and_then(Value::as_object) else {
        return Vec::new();
    };
    sessions
        .iter()
        .map(|(sid, v)| (sid.clone(), v.get("received").and_then(Value::as_u64).unwrap_or(0)))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_leaves_out_what_it_does_not_use() {
        let f = Frame::bare(kind::PONG, Value::Null);
        assert_eq!(serde_json::to_string(&f).unwrap(), r#"{"v":1,"t":"pong"}"#);
    }

    #[test]
    fn a_session_frame_round_trips() {
        let mut f = Frame::in_session(kind::RESPONSE, "ses_1", "r4", json!({"result": {"ok": true}}));
        f.n = 3;
        f.a = 2;
        let back: Frame = serde_json::from_str(&serde_json::to_string(&f).unwrap()).unwrap();
        assert_eq!(back, f);
    }

    #[test]
    fn the_hello_names_the_versions_the_worker_and_what_to_resume() {
        let f = Frame::hello("wk_1", "s3cret", &[("ses_1".into(), 7)]);
        assert_eq!(f.body["versions"], json!({"min": 1, "max": 1}));
        assert_eq!(f.body["id"], "wk_1");
        assert_eq!(f.body["resume"], json!([{"s": "ses_1", "a": 7}]));
    }

    #[test]
    fn the_control_hello_names_only_the_versions() {
        let f = Frame::control_hello();
        assert_eq!(f.t, kind::HELLO);
        assert_eq!(f.body, json!({"versions": {"min": 1, "max": 1}}));
    }

    #[test]
    fn the_welcome_says_how_much_queen_has_of_each_session() {
        let w: Frame = serde_json::from_str(
            r#"{"v":1,"t":"welcome","body":{"version":1,"id":"wk_1","label":"build","sessions":{"ses_1":{"received":5}}}}"#,
        )
        .unwrap();
        assert_eq!(received_by_queen(&w), vec![("ses_1".to_string(), 5)]);
    }

    #[test]
    fn an_error_frame_gives_its_code_and_message() {
        let f: Frame = serde_json::from_str(r#"{"v":1,"t":"error","body":{"code":"unauthorized","message":"no"}}"#).unwrap();
        assert_eq!(f.error_parts(), ("unauthorized".to_string(), "no".to_string()));
    }
}
