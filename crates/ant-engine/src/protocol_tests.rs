//! The engine's vocabulary, exercised end to end: requests in through [`Engine::request`], everything
//! else out through a recording sink, with a scripted model standing in for ant-queen. These pin down
//! what ant-drones and ant-worker can rely on, so the engine can be reshaped underneath them.

use std::path::Path;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use ant_core::llm::mock::{ScriptedClient, text_response, tool_response};
use ant_core::llm::{DeltaSink, ModelRequest};
use ant_core::{LlmError, ModelClient};
use ant_core::types::ModelResponse;
use async_trait::async_trait;

use super::*;

const WAIT: Duration = Duration::from_secs(10);

/// Keeps every notification and approval the engine sends.
#[derive(Default)]
struct Recorder {
    events: StdMutex<Vec<(String, Value)>>,
    approvals: StdMutex<Vec<Value>>,
}

impl EventSink for Recorder {
    fn event(&self, _connection: u64, method: &str, params: Value) {
        self.events.lock().unwrap().push((method.to_owned(), params));
    }

    fn approval(&self, _connection: u64, message: Value) {
        self.approvals.lock().unwrap().push(message);
    }
}

impl Recorder {
    fn methods(&self) -> Vec<String> {
        self.events.lock().unwrap().iter().map(|(m, _)| m.clone()).collect()
    }

    fn all(&self, method: &str) -> Vec<Value> {
        self.events.lock().unwrap().iter().filter(|(m, _)| m == method).map(|(_, p)| p.clone()).collect()
    }

    async fn event(&self, method: &str) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(p) = self.all(method).into_iter().next() {
                    return p;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("no `{method}` within {WAIT:?}; got {:?}", self.methods()))
    }

    async fn approval(&self) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                if let Some(m) = self.approvals.lock().unwrap().first().cloned() {
                    return m;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("an approval request")
    }
}

/// A model that never answers, for turns that have to be interrupted.
struct Hang;

#[async_trait]
impl ModelClient for Hang {
    async fn send(&self, _request: &ModelRequest<'_>, _on_delta: DeltaSink<'_>) -> Result<ModelResponse, LlmError> {
        std::future::pending().await
    }
}

/// A backend whose model is whatever the test says, with no company behind it.
struct TestBackend {
    model: StdMutex<Arc<dyn ModelClient>>,
    /// When set, there is nobody to work for: the sentence a person would be shown.
    refuse: StdMutex<Option<String>>,
    /// The most permissive mode this backend allows.
    max_mode: StdMutex<Option<PermissionMode>>,
}

#[async_trait]
impl Backend for TestBackend {
    async fn assignment(&self, _home: &Path) -> Result<Assignment, String> {
        if let Some(why) = self.refuse.lock().unwrap().clone() {
            return Err(why);
        }
        Ok(Assignment {
            client: self.model.lock().unwrap().clone(),
            model: "test-model".to_owned(),
            model_info: ant_core::company::ModelInfo::default(),
            context_window: None,
            rules: ant_core::company::ClientConfig::default(),
            who: String::new(),
        })
    }

    fn models(&self) -> (Vec<String>, Option<String>) {
        (vec!["test-model".to_owned()], Some("test-model".to_owned()))
    }

    fn allowed_mode(&self, wanted: PermissionMode) -> PermissionMode {
        match *self.max_mode.lock().unwrap() {
            Some(max) if wanted.rank() > max.rank() => max,
            _ => wanted,
        }
    }
}

impl TestBackend {
    fn new(client: Arc<dyn ModelClient>) -> Arc<Self> {
        Arc::new(Self { model: StdMutex::new(client), refuse: StdMutex::new(None), max_mode: StdMutex::new(None) })
    }
}

struct Rig {
    backend: Arc<TestBackend>,
    engine: Engine,
    sink: Arc<Recorder>,
    home: tempfile::TempDir,
    project: tempfile::TempDir,
}

impl Rig {
    /// A connected engine whose model gives these answers in order.
    async fn scripted(answers: Vec<ModelResponse>) -> Self {
        Self::with_client(Arc::new(ScriptedClient::new(answers))).await
    }

    async fn with_client(client: Arc<dyn ModelClient>) -> Self {
        let home = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let backend = TestBackend::new(client);
        let engine = Engine::new(home.path(), backend.clone());
        let sink = Arc::new(Recorder::default());
        engine.connect(sink.clone()).await.unwrap();
        Self { backend, engine, sink, home, project }
    }

    /// Replaces what the model will answer.
    fn script(&self, answers: Vec<ModelResponse>) {
        *self.backend.model.lock().unwrap() = Arc::new(ScriptedClient::new(answers));
    }

    fn cwd(&self) -> String {
        self.project.path().to_string_lossy().into_owned()
    }

    async fn start_thread(&self) -> String {
        let out = self.engine.request("thread/start", json!({"cwd": self.cwd()})).await.unwrap();
        out["thread"]["id"].as_str().unwrap().to_owned()
    }

    async fn say(&self, thread: &str, text: &str) -> Value {
        self.engine
            .request("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": text}]}))
            .await
            .unwrap()
    }

    /// Waits until `n` turns have completed and returns the last one.
    async fn completed(&self, n: usize) -> Value {
        tokio::time::timeout(WAIT, async {
            loop {
                let done = self.sink.all("turn/completed");
                if done.len() >= n {
                    return done[n - 1].clone();
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("turn {n} did not complete; got {:?}", self.sink.methods()))
    }
}

#[tokio::test]
async fn requests_need_a_connection_and_unknown_ones_are_refused() {
    let home = tempfile::tempdir().unwrap();
    let engine = Engine::new(home.path(), TestBackend::new(Arc::new(ScriptedClient::new([]))));
    assert_eq!(engine.request("model/list", json!({})).await.unwrap_err(), "ant is not connected");

    let info = engine.connect(Arc::new(Recorder::default())).await.unwrap();
    assert_eq!(info["connectionId"], 1);
    assert_eq!(info["binary"], "ant-core");
    // Connecting again keeps the connection.
    assert_eq!(engine.connect(Arc::new(Recorder::default())).await.unwrap()["connectionId"], 1);

    let err = engine.request("nonsense/method", json!({})).await.unwrap_err();
    assert!(err.contains("does not support `nonsense/method`"), "{err}");
    assert_eq!(engine.request("app/list", json!({})).await.unwrap()["data"], json!([]));
}

#[tokio::test]
async fn a_turn_streams_the_answer_and_completes() {
    let rig = Rig::scripted(vec![text_response("hello there")]).await;
    let thread = rig.start_thread().await;

    let started = rig.say(&thread, "hi").await;
    assert_eq!(started["turn"]["id"], "t1");
    assert_eq!(started["turn"]["status"], "inProgress");

    let done = rig.completed(1).await;
    assert_eq!(done["threadId"], thread.as_str());
    assert_eq!(done["turn"]["status"], "completed");

    let methods = rig.sink.methods();
    let pos = |m: &str| methods.iter().position(|x| x == m).unwrap_or_else(|| panic!("no `{m}` in {methods:?}"));
    assert!(pos("turn/started") < pos("item/agentMessage/delta"), "{methods:?}");
    assert!(pos("item/agentMessage/delta") < pos("turn/completed"), "{methods:?}");

    // The prompt is shown back as a user message; the answer is only deltas, which the page joins by item id.
    let items = rig.sink.all("item/completed");
    assert!(items.iter().any(|p| p["item"]["type"] == "userMessage" && p["item"]["content"][0]["text"] == "hi"), "{items:?}");
    let deltas = rig.sink.all("item/agentMessage/delta");
    assert_eq!(deltas.iter().map(|d| d["delta"].as_str().unwrap()).collect::<String>(), "hello there");
    assert!(deltas.iter().all(|d| d["itemId"] == deltas[0]["itemId"]), "one message, one item id");
}

#[tokio::test]
async fn a_second_turn_while_one_runs_is_refused_and_interrupt_ends_it() {
    let rig = Rig::with_client(Arc::new(Hang)).await;
    let thread = rig.start_thread().await;
    rig.say(&thread, "think forever").await;
    rig.sink.event("turn/started").await;

    let err = rig
        .engine
        .request("turn/start", json!({"threadId": thread, "input": [{"type": "text", "text": "again"}]}))
        .await
        .unwrap_err();
    assert_eq!(err, "this chat is already working");

    rig.engine.request("turn/interrupt", json!({"threadId": thread})).await.unwrap();
    assert_eq!(rig.completed(1).await["turn"]["status"], "interrupted");
}

#[tokio::test]
async fn a_file_change_waits_for_an_answer_and_runs_once_accepted() {
    let rig = Rig::scripted(vec![]).await;
    let file = rig.project.path().join("note.txt");
    rig.script(vec![
        tool_response("call-1", "write_file", json!({"path": file, "content": "written"})),
        text_response("done"),
    ]);
    let thread = rig.start_thread().await;
    rig.say(&thread, "write the note").await;

    let ask = rig.sink.approval().await;
    assert_eq!(ask["method"], "item/fileChange/requestApproval");
    assert_eq!(ask["params"]["threadId"], thread.as_str());
    assert!(!file.exists(), "nothing is written before the person says yes");
    assert_eq!(rig.engine.pending().unwrap().as_array().unwrap().len(), 1, "a reloaded window can ask what is open");

    rig.engine.respond(ask["id"].clone(), "accept", None).await.unwrap();
    assert_eq!(rig.completed(1).await["turn"]["status"], "completed");
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "written");
    assert!(rig.engine.pending().unwrap().as_array().unwrap().is_empty());
    let resolved = rig.sink.all("serverRequest/resolved");
    assert_eq!(resolved.len(), 1, "{:?}", rig.sink.methods());
    assert_eq!(resolved[0]["requestId"], ask["id"]);

    // An answer to something already answered is refused.
    assert_eq!(rig.engine.respond(ask["id"].clone(), "accept", None).await.unwrap_err(), "This request has expired");
}

#[tokio::test]
async fn declining_leaves_the_file_alone_and_the_turn_still_finishes() {
    let rig = Rig::scripted(vec![]).await;
    let file = rig.project.path().join("no.txt");
    rig.script(vec![
        tool_response("call-1", "write_file", json!({"path": file, "content": "x"})),
        text_response("understood"),
    ]);
    let thread = rig.start_thread().await;
    rig.say(&thread, "write it").await;
    let ask = rig.sink.approval().await;
    rig.engine.respond(ask["id"].clone(), "decline", None).await.unwrap();
    assert_eq!(rig.completed(1).await["turn"]["status"], "completed");
    assert!(!file.exists());
}

#[tokio::test]
async fn disconnecting_counts_open_questions_as_no() {
    let rig = Rig::scripted(vec![]).await;
    let file = rig.project.path().join("never.txt");
    rig.script(vec![
        tool_response("call-1", "write_file", json!({"path": file, "content": "x"})),
        text_response("ok"),
    ]);
    let thread = rig.start_thread().await;
    rig.say(&thread, "write it").await;
    rig.sink.approval().await;

    rig.engine.disconnect().await;
    assert!(rig.engine.pending().unwrap().as_array().unwrap().is_empty());
    assert!(!file.exists());
    assert_eq!(rig.engine.request("thread/list", json!({})).await.unwrap_err(), "ant is not connected");
}

async fn listed(rig: &Rig) -> Vec<Value> {
    let out = rig.engine.request("thread/list", json!({"cwd": rig.cwd()})).await.unwrap();
    out["data"].as_array().unwrap().clone()
}

#[tokio::test]
async fn chats_are_listed_named_archived_and_resumed() {
    let rig = Rig::scripted(vec![text_response("first answer")]).await;
    let thread = rig.start_thread().await;
    assert!(listed(&rig).await.is_empty(), "a chat with no messages is not listed yet");

    rig.say(&thread, "remember this").await;
    rig.completed(1).await;
    let chats = listed(&rig).await;
    assert_eq!(chats.len(), 1);
    assert_eq!(chats[0]["id"], thread.as_str());
    assert_eq!(chats[0]["preview"], "remember this");

    rig.engine.request("thread/name/set", json!({"threadId": thread, "name": "Notes"})).await.unwrap();
    assert_eq!(listed(&rig).await[0]["name"], "Notes");

    // A new engine on the same home (the app restarted) can open the chat with its history.
    let again = Engine::new(rig.home.path(), TestBackend::new(Arc::new(ScriptedClient::new([]))));
    again.connect(Arc::new(Recorder::default())).await.unwrap();
    let resumed = again.request("thread/resume", json!({"threadId": thread})).await.unwrap();
    assert_eq!(resumed["thread"]["name"], "Notes");
    let turns = resumed["thread"]["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 1, "{resumed}");

    rig.engine.request("thread/archive", json!({"threadId": thread})).await.unwrap();
    assert!(listed(&rig).await.is_empty());
    assert!(rig.engine.request("turn/start", json!({"threadId": thread, "input": []})).await.unwrap_err().contains("open the chat first"));
}

#[tokio::test]
async fn rewinding_undoes_a_turn_that_wrote_a_file() {
    let rig = Rig::scripted(vec![]).await;
    let file = rig.project.path().join("made.txt");
    rig.script(vec![
        tool_response("call-1", "write_file", json!({"path": file, "content": "made"})),
        text_response("made it"),
    ]);
    let thread = rig.start_thread().await;
    rig.say(&thread, "make the file").await;
    let ask = rig.sink.approval().await;
    rig.engine.respond(ask["id"].clone(), "accept", None).await.unwrap();
    rig.completed(1).await;
    assert!(file.exists());

    let back = rig.engine.request("thread/rewind", json!({"threadId": thread, "turnsBack": 1})).await.unwrap();
    assert!(!file.exists(), "the file the turn created is gone");
    assert!(back["thread"]["turns"].as_array().unwrap().is_empty(), "{back}");
    assert_eq!(back["deleted"].as_array().map_or(0, Vec::len), 1, "{back}");
}

#[tokio::test]
async fn the_model_list_and_the_version_are_reported() {
    assert!(version().starts_with("ant "));
    let rig = Rig::scripted(vec![]).await;
    let models = rig.engine.request("model/list", json!({})).await.unwrap();
    assert!(models["data"].is_array());
    assert_eq!(rig.engine.request("account/read", json!({})).await.unwrap()["account"]["type"], "ant-queen");
}

#[tokio::test]
async fn changes_are_kept_per_engine_and_count_what_a_chat_made() {
    let rig = Rig::scripted(vec![]).await;
    let other = Rig::scripted(vec![]).await;
    let file = rig.project.path().join("report.txt");
    rig.script(vec![
        tool_response("call-1", "write_file", json!({"path": file, "content": "one\ntwo\n"})),
        text_response("written"),
    ]);
    let thread = rig.start_thread().await;
    rig.say(&thread, "write the report").await;
    let ask = rig.sink.approval().await;
    rig.engine.respond(ask["id"].clone(), "accept", None).await.unwrap();
    rig.completed(1).await;

    let changes = rig.engine.request("thread/changes", json!({"threadId": thread})).await.unwrap();
    assert_eq!(changes["files"], 1, "{changes}");
    assert_eq!(changes["added"], 2, "{changes}");
    assert_eq!(changes["created"], json!(["report.txt"]), "{changes}");

    // Another engine knows nothing of this chat: the folders and baselines are not shared between engines.
    let err = other.engine.request("thread/changes", json!({"threadId": thread})).await.unwrap_err();
    assert_eq!(err, "Unknown chat folder");
}

#[tokio::test]
async fn what_the_backend_refuses_reaches_the_person_as_is() {
    let rig = Rig::scripted(vec![]).await;
    *rig.backend.refuse.lock().unwrap() = Some("Sign in with your company account to use Ant Code.".to_owned());
    let err = rig.engine.request("thread/start", json!({"cwd": rig.cwd()})).await.unwrap_err();
    assert_eq!(err, "Sign in with your company account to use Ant Code.");
}

#[tokio::test]
async fn the_backend_caps_the_permission_mode() {
    let rig = Rig::scripted(vec![text_response("ok")]).await;
    *rig.backend.max_mode.lock().unwrap() = Some(PermissionMode::Plan);
    let started = rig.engine.request("thread/start", json!({"cwd": rig.cwd()})).await.unwrap();
    assert_eq!(started["thread"]["mode"], "plan", "a new chat starts in the most the backend allows");

    // Asking for more on a turn is capped too.
    let thread = started["thread"]["id"].as_str().unwrap();
    rig.engine
        .request("turn/start", json!({"threadId": thread, "mode": "auto", "input": [{"type": "text", "text": "hi"}]}))
        .await
        .unwrap();
    rig.completed(1).await;
    let resumed = rig.engine.request("thread/resume", json!({"threadId": thread})).await.unwrap();
    assert_eq!(resumed["thread"]["mode"], "plan");
}

const SKILL: &str = "---\nname: weekly-report\ndescription: Summarise the week\n---\n\n# Weekly report\n";

#[tokio::test]
async fn settings_requests_work_without_a_connection() {
    // Nothing connected: a broken settings file must still be fixable from Settings.
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("settings.json"), "not json").unwrap();
    let engine = Engine::new(home.path(), TestBackend::new(Arc::new(ScriptedClient::new([]))));

    assert!(engine.request("rules/read", json!({})).await.unwrap_err().contains("not valid JSON"));
    std::fs::write(home.path().join("settings.json"), "{}").unwrap();
    let rules = engine.request("rules/read", json!({})).await.unwrap();
    assert_eq!(rules["mode"], "default");
    assert_eq!(rules["rememberApprovals"], true);

    engine
        .request("rules/write", json!({"allow": ["shell(cargo *)"], "deny": ["write(.env)"], "mode": "accept-edits", "rememberApprovals": false}))
        .await
        .unwrap();
    let back = engine.request("rules/read", json!({})).await.unwrap();
    assert_eq!(back["allow"], json!(["shell(cargo *)"]));
    assert_eq!(back["deny"], json!(["write(.env)"]));
    assert_eq!(back["mode"], "accept-edits");
    assert_eq!(back["rememberApprovals"], false);

    // A rule ant could not load is refused, and the file stays as it was.
    let err = engine.request("rules/write", json!({"allow": ["nonsense"]})).await.unwrap_err();
    assert!(err.contains("would not load"), "{err}");
    assert_eq!(engine.request("rules/read", json!({})).await.unwrap()["allow"], json!(["shell(cargo *)"]));
}

#[tokio::test]
async fn a_skill_is_saved_read_and_edited_by_request() {
    let home = tempfile::tempdir().unwrap();
    let project = tempfile::tempdir().unwrap();
    let engine = Engine::new(home.path(), TestBackend::new(Arc::new(ScriptedClient::new([]))));
    let cwd = project.path().to_string_lossy().into_owned();

    let saved = engine
        .request("skill/save", json!({"scope": "project", "projectPath": cwd, "name": "weekly-report", "content": SKILL}))
        .await
        .unwrap();
    assert!(std::path::Path::new(saved["path"].as_str().unwrap()).is_file(), "{saved}");
    let again = engine
        .request("skill/save", json!({"scope": "project", "projectPath": cwd, "name": "weekly-report", "content": SKILL}))
        .await
        .unwrap_err();
    assert!(again.contains("already exists"), "{again}");

    let read = engine.request("skill/read", json!({"project": cwd, "name": "weekly-report"})).await.unwrap();
    assert_eq!(read["content"], SKILL);
    assert_eq!(read["editable"], true);

    let edited = SKILL.replace("the week", "the month");
    engine.request("skill/write", json!({"project": cwd, "name": "weekly-report", "content": edited})).await.unwrap();
    assert_eq!(engine.request("skill/read", json!({"project": cwd, "name": "weekly-report"})).await.unwrap()["content"], edited);
    assert!(engine
        .request("skill/write", json!({"project": cwd, "name": "weekly-report", "content": "no front matter"}))
        .await
        .unwrap_err()
        .contains("front matter"));
    assert!(engine.request("skill/read", json!({"project": cwd, "name": "missing"})).await.unwrap_err().contains("no skill named"));
}

#[tokio::test]
async fn lessons_and_remembered_approvals_start_empty_and_refuse_other_files() {
    let home = tempfile::tempdir().unwrap();
    let engine = Engine::new(home.path(), TestBackend::new(Arc::new(ScriptedClient::new([]))));

    let lessons = engine.request("lessons/list", json!({"project": null})).await.unwrap();
    assert_eq!(lessons["machine"]["items"], json!([]));
    assert!(lessons["project"].is_null());
    let elsewhere = home.path().join("settings.json");
    let err = engine
        .request("lessons/remove", json!({"path": elsewhere.to_string_lossy(), "lesson": "x"}))
        .await
        .unwrap_err();
    assert!(err.contains("is not a lessons file"), "{err}");

    assert_eq!(engine.request("grants/list", json!({})).await.unwrap(), json!([]));
    engine.request("grants/clear", json!({})).await.unwrap();
}

#[tokio::test]
async fn scheduled_tasks_are_saved_listed_run_now_and_removed() {
    let rig = Rig::scripted(vec![]).await;
    let task = json!({
        "title": "Morning check", "description": "Look at the build", "prompt": "Run the tests and say what failed.",
        "cwd": rig.cwd(), "cron": "0 9 * * 1-5", "mode": "plan", "enabled": true,
    });

    let saved = rig.engine.request("schedule/save", json!({"task": task})).await.unwrap();
    let list = saved.as_array().unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0]["id"], "morning-check");
    assert!(list[0]["nextRun"].is_i64(), "{saved}");
    assert!(std::path::Path::new(list[0]["skillPath"].as_str().unwrap()).is_file());

    // Bad input is refused with the reason.
    let bad = json!({"title": "x", "description": "", "prompt": "p", "cwd": rig.cwd(), "cron": "0 9 * *", "mode": "plan"});
    assert!(rig.engine.request("schedule/save", json!({"task": bad})).await.unwrap_err().contains("5 fields"));

    // Run now hands the task to whoever is connected, like a typed message.
    rig.engine.request("schedule/runNow", json!({"id": "morning-check"})).await.unwrap();
    let fired = rig.sink.event("schedule/fired").await;
    assert_eq!(fired["prompt"], "Run the tests and say what failed.");
    assert_eq!(fired["name"], "Morning check");
    assert_eq!(fired["mode"], "plan");

    let after = rig.engine.request("schedule/remove", json!({"id": "morning-check"})).await.unwrap();
    assert!(after.as_array().unwrap().is_empty());
    assert!(rig.engine.request("schedule/runNow", json!({"id": "morning-check"})).await.unwrap_err().contains("no longer exists"));
}

// ---- PROTOCOL.md says what the code does ----

/// The backticked first cell of every table row that starts with one, like "| `thread/start` |".
fn documented(section: &str) -> std::collections::BTreeSet<String> {
    let doc = include_str!("../PROTOCOL.md");
    let from = doc.find(&format!("\n## {section}")).unwrap_or_else(|| panic!("PROTOCOL.md has no `{section}` section"));
    let body = &doc[from + 1..];
    let end = body[3..].find("\n## ").map_or(body.len(), |i| i + 3);
    let mut names = std::collections::BTreeSet::new();
    for line in body[..end].lines() {
        let Some(cell) = line.strip_prefix("| ").and_then(|l| l.split(" | ").next()) else { continue };
        for part in cell.split(", ") {
            if let Some(name) = part.trim().strip_prefix('`').and_then(|n| n.strip_suffix('`')) {
                if name.contains('/') {
                    names.insert(name.to_owned());
                }
            }
        }
    }
    names
}

/// The quoted names in the engine's source that match `shape`, found with `marker` before them.
fn in_source(marker: &str, valid: impl Fn(&str) -> bool) -> std::collections::BTreeSet<String> {
    let src = include_str!("lib.rs");
    let src = &src[..src.find("#[cfg(test)]\nmod protocol_tests").unwrap_or(src.len())];
    let mut found = std::collections::BTreeSet::new();
    for line in src.lines() {
        let mut rest = line;
        while let Some(i) = rest.find(marker) {
            rest = &rest[i + marker.len()..];
            if let Some(name) = rest.strip_prefix('"').and_then(|r| r.split('"').next()) {
                if valid(name) {
                    found.insert(name.to_owned());
                }
            }
        }
    }
    found
}

#[test]
fn every_request_in_the_code_is_documented_and_the_other_way_round() {
    // The arms of the two dispatchers: `"method" =>` or `"method" |`.
    let src = include_str!("lib.rs");
    let src = &src[..src.find("#[cfg(test)]\nmod protocol_tests").unwrap()];
    let mut code = std::collections::BTreeSet::new();
    for line in src.lines() {
        let line = line.trim_start();
        let Some(rest) = line.strip_prefix('"') else { continue };
        let Some((name, after)) = rest.split_once('"') else { continue };
        let after = after.trim_start();
        if name.contains('/') && (after.starts_with("=>") || after.starts_with('|')) {
            code.insert(name.to_owned());
        }
        // `"thread/resume" | "thread/read" =>`: the alternatives
        if after.starts_with('|') {
            for alt in after.split('"').skip(1).step_by(2) {
                if alt.contains('/') {
                    code.insert(alt.to_owned());
                }
            }
        }
    }
    let doc: std::collections::BTreeSet<String> = documented("Requests");
    let undocumented: Vec<_> = code.difference(&doc).collect();
    let unimplemented: Vec<_> = doc.difference(&code).collect();
    assert!(undocumented.is_empty(), "requests the engine answers but PROTOCOL.md does not list: {undocumented:?}");
    assert!(unimplemented.is_empty(), "requests PROTOCOL.md lists but the engine does not answer: {unimplemented:?}");
}

#[test]
fn every_notification_and_question_in_the_code_is_documented_and_the_other_way_round() {
    let mut code = in_source("emit(&c.sink, c.id, ", |n| n.contains('/'));
    code.extend(in_source("self.send(", |n| n.contains('/')));
    code.extend(in_source("let method = if FILE_TOOLS.contains(&request.tool.as_str()) {\n", |_| false));
    // Questions are built where `"method":` is written for the approval message.
    code.extend(in_source("\"method\": ", |n| n.starts_with("item/")));
    // The approval methods are quoted names ending in `requestApproval`, picked by the kind of tool.
    let src = include_str!("lib.rs");
    code.extend(src.split('"').skip(1).step_by(2).filter(|q| q.starts_with("item/") && q.ends_with("/requestApproval")).map(str::to_owned));
    let mut doc = documented("Notifications");
    doc.extend(documented("Questions"));
    let undocumented: Vec<_> = code.difference(&doc).collect();
    let unimplemented: Vec<_> = doc.difference(&code).collect();
    assert!(undocumented.is_empty(), "events the engine sends but PROTOCOL.md does not list: {undocumented:?}");
    assert!(unimplemented.is_empty(), "events PROTOCOL.md lists but the engine does not send: {unimplemented:?}");
}

#[tokio::test]
async fn the_documented_errors_are_what_the_engine_says() {
    let doc = include_str!("../PROTOCOL.md");
    for text in ["ant is not connected", "open the chat first", "this chat is already working", "Unknown chat folder", "This request has expired"] {
        assert!(doc.contains(text), "PROTOCOL.md should list `{text}`");
    }
    let rig = Rig::scripted(vec![]).await;
    let err = rig.engine.request("no/such", json!({})).await.unwrap_err();
    assert!(err.starts_with("ant does not support `no/such`"), "{err}");
    assert!(doc.contains("ant does not support"));
}
