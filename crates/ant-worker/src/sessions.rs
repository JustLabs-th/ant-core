//! The sessions people have open on this worker. Each runs its own Codex app-server; frames in from queen drive it,
//! and what Codex says goes out as numbered frames that are kept so a reconnect can fill any hole.
//!
//! Codex is the part that knows what a request means (its app-server protocol); this module carries frames to it
//! and back, and turns Codex's requests that wait on a person into the cards ant-drones shows. Each session runs
//! under the Codex policy queen sent with its `open` (the person's policy capped by this worker's agent role), applied
//! and checked by the same code ant-drones uses (`ant_codex::policy`).

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, Weak};

use ant_codex::policy::{self, NativePolicy, Policy};
use ant_codex::{AppServer, Unasked, requests};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedSender;

use ant_link::frame::{Frame, kind};
use ant_link::sequence::{Arrival, Inbox, Outbox};

/// A started Codex: the server, what it says unasked, and its answer to `initialize`.
pub type Started = Result<(Arc<AppServer>, Unasked, Value), String>;

/// Starts a Codex for one session.
pub type Start = Box<dyn Fn(Opening) -> Pin<Box<dyn Future<Output = Started> + Send>> + Send + Sync>;

/// Who opened a session, the Codex policy it runs under, and the token its Codex calls queen with.
pub struct Opening {
    pub person: String,
    pub policy: Arc<Policy>,
    pub token: String,
}

impl Opening {
    /// Reads an `open` frame's body. A session queen sent no valid policy for does not start.
    fn of(body: &Value) -> Result<Self, String> {
        let person = body.pointer("/person/id").and_then(Value::as_str).filter(|id| !id.is_empty());
        let person = person.ok_or("Queen did not say who opened this session.")?.to_owned();
        let codex = body.get("codex").filter(|codex| !codex.is_null()).cloned();
        let codex = codex.ok_or("Queen sent no Codex policy for this session. Update Queen, or ask its administrator.")?;
        let policy = NativePolicy::decode(codex)?.compile()?;
        let token = body.get("token").and_then(Value::as_str).filter(|token| !token.is_empty());
        let token = token.ok_or("Queen sent no session token, so Codex could not call it. Update Queen.")?.to_owned();
        Ok(Self { person, policy: Arc::new(policy), token })
    }
}

/// A session's Codex and the policy every request to it goes through.
#[derive(Clone)]
struct Running {
    codex: Arc<AppServer>,
    policy: Arc<Policy>,
}

struct Session {
    /// The session's Codex, or why it could not start.
    codex: Result<Running, String>,
    /// Codex's requests waiting on the person, by their JSON-RPC id. An id is answered once.
    waiting: HashMap<String, Value>,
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
    start: Start,
    state: Mutex<State>,
}

impl Sessions {
    pub fn new(start: Start) -> Arc<Self> {
        Arc::new(Self { start, state: Mutex::default() })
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
            // Queen sends its own close without a sequence number.
            kind::CLOSE if frame.n == 0 => self.close(&frame.s).await,
            kind::REQUEST | kind::ANSWER | kind::CLOSE => self.in_session(frame).await,
            kind::ERROR => {
                let (code, message) = frame.error_parts();
                tracing::warn!(session = %frame.s, %code, "queen: {message}");
            }
            other => tracing::debug!("ignoring a {other} frame"),
        }
    }

    async fn open(self: &Arc<Self>, frame: Frame) {
        let started = match Opening::of(&frame.body) {
            Ok(opening) => {
                let policy = opening.policy.clone();
                (self.start)(opening).await.map(|(codex, unasked, init)| (Running { codex, policy }, unasked, init))
            }
            Err(why) => Err(why),
        };
        let (codex, reply, unasked) = match started {
            Ok((running, unasked, init)) => (
                Ok(running),
                Ok(json!({"engine": "codex", "server": {"userAgent": init["userAgent"]}})),
                Some(unasked),
            ),
            Err(error) => (Err(error.clone()), Err(error), None),
        };
        let session = Session { codex, waiting: HashMap::new(), outbox: Outbox::default(), inbox: Inbox::default() };
        let replaced = self.lock().sessions.insert(frame.s.clone(), session);
        if let Some(Session { codex: Ok(old), .. }) = replaced {
            old.codex.stop().await;
        }
        self.say(&frame.s, kind::RESPONSE, &frame.id, answer(reply));
        if let Some(unasked) = unasked {
            tokio::spawn(relay(Arc::downgrade(self), frame.s, unasked));
        }
    }

    async fn in_session(self: &Arc<Self>, frame: Frame) {
        let codex = {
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
            s.codex.clone()
        };
        match frame.t.as_str() {
            kind::REQUEST => {
                let this = self.clone();
                // A request can take a while; the link must keep reading meanwhile.
                tokio::spawn(async move {
                    let method = frame.body.get("method").and_then(Value::as_str).unwrap_or_default().to_string();
                    let params = frame.body.get("params").cloned().unwrap_or(Value::Null);
                    // Every request a person sends goes through here: the one place a worker refuses what its
                    // Codex offers beyond the session's policy.
                    let result = match (codex, policy::check_worker_method(&method)) {
                        (Err(why), _) | (Ok(_), Err(why)) => Err(why),
                        (Ok(running), Ok(())) => {
                            let result = policy::request(&running.codex, Some(&running.policy), &method, params).await;
                            if method == "model/list" {
                                result.and_then(|page| ant_codex::catalog::managed_model_page(page, None, None))
                            } else { result }
                        }
                    };
                    this.say(&frame.s, kind::RESPONSE, &frame.id, answer(result));
                });
            }
            kind::ANSWER => {
                if let Err(e) = self.answer_codex(&frame).await {
                    tracing::warn!(session = %frame.s, "answer not accepted: {e}");
                }
            }
            _ => self.close(&frame.s).await,
        }
    }

    async fn close(&self, session: &str) {
        let closed = self.lock().sessions.remove(session);
        if let Some(Session { codex: Ok(running), .. }) = closed {
            running.codex.stop().await;
        }
    }

    /// The person's answer (`{id, decision, answer?}`) to a request Codex is waiting on.
    async fn answer_codex(&self, frame: &Frame) -> Result<(), String> {
        let id = frame.body.get("id").cloned().unwrap_or(Value::Null);
        let decision = frame.body.get("decision").and_then(Value::as_str).unwrap_or("decline");
        let text = frame.body.get("answer").and_then(Value::as_str);
        let (codex, result) = {
            let mut state = self.lock();
            let s = state.sessions.get_mut(&frame.s).ok_or("no such session")?;
            let key = id.to_string();
            let message = s.waiting.get(&key).ok_or("Codex is not waiting on that request")?;
            let kind = message["method"].as_str().and_then(requests::Kind::of).ok_or("not a request a person answers")?;
            let running = s.codex.clone()?;
            let result = requests::managed_reply(&running.policy, kind, message, decision, text)?;
            let codex = running.codex;
            s.waiting.remove(&key);
            (codex, result)
        };
        codex.write(&json!({"id": id, "result": result})).await
    }

    /// What Codex said unasked: a request that waits on the person goes out as a question card, a notification as
    /// an event, and a request no person can answer is refused.
    async fn heard_from_codex(&self, session: &str, message: Value) {
        let id = &message["id"];
        let Some(method) = message["method"].as_str() else { return };
        if id.is_null() {
            if method == "serverRequest/resolved" {
                self.forget_waiting(session, &message["params"]["requestId"]);
            }
            self.say(session, kind::EVENT, "", json!({"method": method, "params": message["params"]}));
            return;
        }
        match requests::Kind::of(method) {
            Some(kind) => {
                let card = requests::card(kind, &message);
                if let Some(s) = self.lock().sessions.get_mut(session) {
                    s.waiting.insert(id.to_string(), message.clone());
                }
                self.say(session, kind::QUESTION, "", card);
            }
            None => {
                let codex = self.lock().sessions.get(session).and_then(|s| s.codex.clone().ok()).map(|running| running.codex);
                if let Some(codex) = codex {
                    let refusal = json!({"id": id, "error": {"code": -32601, "message": "Unsupported ant-worker request"}});
                    let _ = codex.write(&refusal).await;
                }
            }
        }
    }

    fn forget_waiting(&self, session: &str, id: &Value) {
        if let Some(s) = self.lock().sessions.get_mut(session) {
            s.waiting.remove(&id.to_string());
        }
    }
}

/// Carries what a session's Codex says until it exits or the worker lets go of the sessions.
async fn relay(sessions: Weak<Sessions>, session: String, mut unasked: Unasked) {
    while let Some(message) = unasked.recv().await {
        let Some(sessions) = sessions.upgrade() else { return };
        sessions.heard_from_codex(&session, message).await;
    }
    tracing::info!(%session, "Codex exited");
}

/// A result as the body of a `response`: `{result}` or `{error}`.
fn answer(result: Result<Value, String>) -> Value {
    match result {
        Ok(result) => json!({"result": result}),
        Err(error) => json!({"error": error}),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, DuplexStream};

    /// A Codex that answers `initialize` and `model/list`, opens a thread under the sandbox and approvals it is told
    /// (with network on for a `cwd` of "loose"), asks to run a command when a turn starts, says when the person
    /// answered, and refuses the rest.
    async fn fake_codex(from_worker: DuplexStream, mut to_worker: DuplexStream) {
        let mut lines = BufReader::new(from_worker).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            let out = match (message["method"].as_str(), id.is_null()) {
                (Some("initialize"), _) => vec![json!({"id": id, "result": {"userAgent": "fake-codex/1"}})],
                (Some("model/list"), _) => vec![json!({"id": id, "result": {"data": []}})],
                (Some("thread/start"), _) => {
                    let params = &message["params"];
                    let sandbox = if params["sandbox"] == "read-only" { "readOnly" } else { "workspaceWrite" };
                    vec![json!({"id": id, "result": {
                        "thread": {"id": "t1"}, "approvalPolicy": params["approvalPolicy"], "told": params,
                        "sandbox": {"type": sandbox, "networkAccess": params["cwd"] == "loose"},
                    }})]
                }
                (Some("turn/start"), _) if message["params"]["fixture"] == "permissions" => vec![
                    json!({"id": id, "result": {"turn": {"id": "u1"}}}),
                    json!({"id": 51, "method": "item/permissions/requestApproval", "params": {"threadId": "t1", "turnId": "u1", "permissions": {"network": {"enabled": true}}}}),
                ],
                (Some("turn/start"), _) => vec![
                    json!({"id": id, "result": {"turn": {"id": "u1"}}}),
                    json!({"method": "turn/started", "params": {"turn": {"id": "u1"}}}),
                    json!({"id": 50, "method": "item/commandExecution/requestApproval", "params": {"command": "ls"}}),
                ],
                (Some(method), false) => vec![json!({"id": id, "error": {"code": -1, "message": format!("no {method}")}})],
                (None, false) => vec![json!({"method": "answered", "params": message})],
                _ => vec![],
            };
            for message in out {
                to_worker.write_all(format!("{message}\n").as_bytes()).await.unwrap();
            }
        }
    }

    fn fake_start() -> Start {
        Box::new(|_opening| {
            Box::pin(async {
                let (worker_writes, codex_reads) = tokio::io::duplex(1 << 16);
                let (codex_writes, worker_reads) = tokio::io::duplex(1 << 16);
                tokio::spawn(fake_codex(codex_reads, codex_writes));
                AppServer::over(worker_reads, worker_writes, None, "test", "0").await
            })
        })
    }

    fn sessions() -> Arc<Sessions> {
        Sessions::new(fake_start())
    }

    /// The policy queen sends: the person's capped by the worker's agent role.
    fn codex_policy() -> Value {
        json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": []},
            "web_search": "disabled", "instructions": ""
        })
    }

    fn open_frame(session: &str) -> Frame {
        Frame::in_session(kind::OPEN, session, "o1", json!({"person": {"id": "u1"}, "params": {}, "codex": codex_policy(), "token": "ws_test"}))
    }

    fn request(session: &str, n: u64, id: &str, method: &str) -> Frame {
        request_with(session, n, id, method, json!({}))
    }

    fn request_with(session: &str, n: u64, id: &str, method: &str, params: Value) -> Frame {
        let mut f = Frame::in_session(kind::REQUEST, session, id, json!({"method": method, "params": params}));
        f.n = n;
        f
    }

    async fn next(rx: &mut tokio::sync::mpsc::UnboundedReceiver<Frame>) -> Frame {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.unwrap().unwrap()
    }

    #[tokio::test]
    async fn opening_a_session_answers_with_the_codex_it_started() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        let reply = next(&mut rx).await;
        assert_eq!((reply.t.as_str(), reply.s.as_str(), reply.id.as_str(), reply.n), (kind::RESPONSE, "ses_1", "o1", 1));
        assert_eq!(reply.body["result"]["engine"], "codex");
        assert_eq!(reply.body["result"]["server"]["userAgent"], "fake-codex/1");
    }

    #[tokio::test]
    async fn a_codex_that_cannot_start_answers_every_request_with_why() {
        let sessions = Sessions::new(Box::new(|_| Box::pin(async { Err("codex is not installed".to_string()) })));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        assert_eq!(next(&mut rx).await.body["error"], "codex is not installed");
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        assert_eq!(next(&mut rx).await.body["error"], "codex is not installed");
    }

    #[tokio::test]
    async fn a_session_without_a_codex_policy_does_not_start_codex() {
        let started = Arc::new(Mutex::new(false));
        let flag = started.clone();
        let sessions = Sessions::new(Box::new(move |_| {
            *flag.lock().unwrap() = true;
            Box::pin(async { Err("unreachable".to_string()) })
        }));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        let mut open = open_frame("ses_1");
        open.body.as_object_mut().unwrap().remove("codex");
        sessions.handle(open).await;
        assert!(next(&mut rx).await.body["error"].as_str().unwrap().contains("no Codex policy"));
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        assert!(next(&mut rx).await.body["error"].as_str().unwrap().contains("no Codex policy"));
        assert!(!*started.lock().unwrap(), "Codex was started without a policy");
    }

    #[tokio::test]
    async fn a_session_without_a_token_does_not_start_codex() {
        let sessions = Sessions::new(Box::new(|_| Box::pin(async { Err("unreachable".to_string()) })));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        let mut open = open_frame("ses_1");
        open.body.as_object_mut().unwrap().remove("token");
        sessions.handle(open).await;
        assert!(next(&mut rx).await.body["error"].as_str().unwrap().contains("no session token"));
    }

    #[tokio::test]
    async fn the_session_token_reaches_the_codex_it_starts() {
        let seen = Arc::new(Mutex::new(String::new()));
        let record = seen.clone();
        let sessions = Sessions::new(Box::new(move |opening: Opening| {
            *record.lock().unwrap() = opening.token;
            Box::pin(async { Err("not started in this test".to_string()) })
        }));
        sessions.handle(open_frame("ses_1")).await;
        assert_eq!(*seen.lock().unwrap(), "ws_test");
    }

    #[tokio::test]
    async fn a_thread_is_opened_under_the_policy_whatever_the_request_asks() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        let loosen = json!({"cwd": "/srv/build", "sandbox": "danger-full-access", "approvalPolicy": "never"});
        sessions.handle(request_with("ses_1", 1, "r1", "thread/start", loosen)).await;
        let reply = next(&mut rx).await;
        let told = &reply.body["result"]["told"];
        assert_eq!((&told["sandbox"], &told["approvalPolicy"]), (&json!("workspace-write"), &json!("on-request")), "{reply:?}");
    }

    #[tokio::test]
    async fn a_thread_looser_than_the_policy_stops_the_sessions_codex() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request_with("ses_1", 1, "r1", "thread/start", json!({"cwd": "loose"}))).await;
        let reply = next(&mut rx).await;
        assert!(reply.body["error"].as_str().unwrap().contains("did not apply your company's thread policy"), "{reply:?}");
        sessions.handle(request("ses_1", 2, "r2", "model/list")).await;
        assert!(next(&mut rx).await.body.get("error").is_some(), "Codex was stopped");
    }

    #[tokio::test]
    async fn a_request_is_answered_once_even_if_queen_sends_it_twice() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        let reply = next(&mut rx).await;
        assert_eq!((reply.t.as_str(), reply.id.as_str(), reply.n), (kind::RESPONSE, "r1", 2));
        assert_eq!(reply.body["result"], json!({"data": []}));
        assert_eq!(reply.a, 1, "it acknowledges the request it answers");
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(rx.try_recv().is_err(), "a replayed request was run again");
    }

    #[tokio::test]
    async fn a_request_codex_refuses_comes_back_as_an_error() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "turn/interrupt")).await;
        let reply = next(&mut rx).await;
        assert_eq!(reply.body["error"], "no turn/interrupt");
    }

    #[tokio::test]
    async fn a_method_that_would_reach_past_the_policy_never_reaches_codex() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        let escapes = [
            ("command/exec", json!({"command": ["sh", "-c", "id"], "sandboxPolicy": {"type": "dangerFullAccess"}})),
            ("fs/writeFile", json!({"path": "/etc/hosts", "dataBase64": ""})),
            ("fs/remove", json!({"path": "/srv"})),
            ("config/value/write", json!({"keyPath": "sandbox_mode", "value": "danger-full-access"})),
        ];
        for (n, (method, params)) in escapes.into_iter().enumerate() {
            sessions.handle(request_with("ses_1", n as u64 + 1, "r", method, params)).await;
            // The fake Codex would answer "no <method>"; this answer comes from the worker.
            let error = next(&mut rx).await.body["error"].as_str().unwrap().to_owned();
            assert!(error.starts_with(&format!("{method} is not allowed on a worker")), "{error}");
        }
        sessions.handle(request_with("ses_1", 5, "r5", "thread/start", json!({"cwd": "/srv/build"}))).await;
        assert_eq!(next(&mut rx).await.body["result"]["thread"]["id"], "t1", "a thread still opens");
    }

    #[tokio::test]
    async fn codex_asks_the_person_through_a_question_and_the_answer_goes_back_once() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "turn/start")).await;
        let mut seen = Vec::new();
        for _ in 0..3 {
            seen.push(next(&mut rx).await);
        }
        let event = seen.iter().find(|f| f.t == kind::EVENT).unwrap();
        assert_eq!(event.body["method"], "turn/started");
        let question = seen.iter().find(|f| f.t == kind::QUESTION).unwrap();
        assert_eq!((question.body["id"].clone(), question.body["params"]["command"].clone()), (json!(50), json!("ls")));

        let mut invalid = Frame::in_session(kind::ANSWER, "ses_1", "", json!({"id": 50, "decision": "invalid"}));
        invalid.n = 2;
        sessions.handle(invalid).await;
        assert!(rx.try_recv().is_err());

        let mut answer = Frame::in_session(kind::ANSWER, "ses_1", "", json!({"id": 50, "decision": "accept"}));
        answer.n = 3;
        sessions.handle(answer.clone()).await;
        let answered = next(&mut rx).await;
        assert_eq!(answered.body["method"], "answered");
        assert_eq!(answered.body["params"], json!({"id": 50, "result": {"decision": "accept"}}));

        answer.n = 4;
        sessions.handle(answer).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        assert!(rx.try_recv().is_err(), "an answered request was answered again");
    }

    #[tokio::test]
    async fn a_managed_permission_grant_is_refused_but_denial_reaches_codex() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request_with("ses_1", 1, "r1", "turn/start", json!({"fixture":"permissions"}))).await;
        let first = next(&mut rx).await;
        let second = next(&mut rx).await;
        let question = if first.t == kind::QUESTION { first } else { second };
        assert_eq!(question.body["id"], 51);
        assert_eq!(question.body["params"]["command"], "Allow network access for this turn");
        let mut grant = Frame::in_session(kind::ANSWER, "ses_1", "", json!({"id":51,"decision":"accept"}));
        grant.n = 2;
        sessions.handle(grant).await;
        assert!(sessions.lock().sessions["ses_1"].waiting.contains_key("51"));
        assert!(rx.try_recv().is_err(), "forbidden grant must not reach the engine");
        let mut deny = Frame::in_session(kind::ANSWER, "ses_1", "", json!({"id":51,"decision":"decline"}));
        deny.n = 3;
        sessions.handle(deny).await;
        let answered = next(&mut rx).await;
        assert_eq!(answered.body["params"]["result"], json!({"permissions":{},"scope":"turn"}));
        assert!(!sessions.lock().sessions["ses_1"].waiting.contains_key("51"));
    }

    #[tokio::test]
    #[ignore = "report-only worker protocol benchmark, run explicitly"]
    async fn benchmark_worker_protocol() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        let opened = std::time::Instant::now();
        sessions.handle(open_frame("ses_bench")).await;
        let reply = next(&mut rx).await;
        assert_eq!(reply.body["result"]["engine"], "codex");
        let open_ms = opened.elapsed().as_secs_f64() * 1000.0;
        let mut rpc = Vec::new();
        for n in 1..=210 {
            let started = std::time::Instant::now();
            sessions.handle(request("ses_bench", n, "bench", "model/list")).await;
            let reply = next(&mut rx).await;
            assert_eq!(reply.body["result"], json!({"data":[]}));
            if n > 10 { rpc.push(started.elapsed().as_secs_f64() * 1000.0); }
        }
        sessions.close("ses_bench").await;
        println!("ANT_BENCHMARK {}", json!({"kind":"worker_in_process_fixture","unit":"ms","open_ms":open_ms,"model_list_samples":rpc,"network":false}));
    }

    #[tokio::test]
    async fn replayed_turn_start_does_not_execute_again_after_reconnect() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        let request = request("ses_1", 1, "turn-1", "turn/start");
        sessions.handle(request.clone()).await;
        let mut frames = Vec::new();
        for _ in 0..3 { frames.push(next(&mut rx).await); }
        assert_eq!(frames.iter().filter(|f| f.t == kind::QUESTION).count(), 1);
        assert_eq!(frames.iter().filter(|f| f.t == kind::RESPONSE).count(), 1);
        let highest = frames.iter().map(|f| f.n).max().unwrap();
        sessions.detach();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[("ses_1".into(), highest)]);
        sessions.handle(request).await;
        assert_eq!(sessions.resume_points(), vec![("ses_1".into(), 1)]);
        assert!(tokio::time::timeout(std::time::Duration::from_millis(150), rx.recv()).await.is_err(), "replayed turn/start must not emit a second response or event");
        sessions.close("ses_1").await;
    }

    #[tokio::test]
    async fn a_reconnect_replays_only_what_queen_did_not_get() {
        let sessions = sessions();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[]);
        sessions.handle(open_frame("ses_1")).await;
        next(&mut rx).await;
        sessions.handle(request("ses_1", 1, "r1", "model/list")).await;
        next(&mut rx).await;
        sessions.detach();

        sessions.handle(request("ses_1", 2, "r2", "model/list")).await;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        sessions.attach(tx, &[("ses_1".to_string(), 2)]);
        let replayed = next(&mut rx).await;
        assert_eq!((replayed.id.as_str(), replayed.n), ("r2", 3), "frames 1 and 2 reached queen; frame 3 did not");
        assert_eq!(sessions.resume_points(), vec![("ses_1".to_string(), 2)]);
    }

    #[tokio::test]
    async fn queen_closes_a_session_without_a_sequence_number() {
        let sessions = sessions();
        sessions.handle(open_frame("ses_1")).await;
        let codex = sessions.lock().sessions["ses_1"].codex.clone().unwrap().codex;
        let close = Frame::in_session(kind::CLOSE, "ses_1", "", json!({"reason": "expired"}));
        sessions.handle(close.clone()).await;
        sessions.handle(close).await;

        assert!(sessions.resume_points().is_empty());
        assert!(codex.request("model/list", Value::Null).await.is_err());
    }

    #[tokio::test]
    async fn closing_a_session_forgets_it() {
        let sessions = sessions();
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
