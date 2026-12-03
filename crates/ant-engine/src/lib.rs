//! The engine behind ant-drones (the GUI) and ant-worker: ant-core, spoken to through a small
//! JSON-RPC vocabulary (`thread/start`, `turn/start`, `item/agentMessage/delta`, ...). It knows
//! nothing about any window or network: requests come in through [`Engine::request`], and
//! everything it has to say goes out through an [`EventSink`] the host supplies (Tauri events in the
//! app, a connection to ant-queen in the worker).
//!
//! A thread is an ant session: its id is the session id, its history is
//! the session file, and resuming one loads it like `ant -c` does.

pub mod backend;
pub mod changes;
pub mod git_tool;
mod learning;
mod schedule;
mod settings_edit;
mod skills;

pub use backend::{Assignment, Backend};

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use ant_core::trust;
use ant_core::{
    Agent, AgentConfig, AgentEvent, PermissionMode, ContentBlock, ContextLimits, Hooks, McpManager, MediaSettings,
    MediaSource, MediaSupport, Message, PROJECT_FILE, PermissionDecision, PermissionHandler,
    PermissionRequest, PolicyConfig, Question, Role, SessionStore, SkillLibrary, TodoStatus, ToolContext, ToolRegistry, Usage,
    error_chain, load_context_files, load_custom, load_settings_files, skill_prompt,
};
use ant_core::sandbox::{SandboxConfig, SandboxMode};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

/// Where the engine's output goes. The host decides how it travels: a window event, a message on a socket.
pub trait EventSink: Send + Sync {
    /// A notification (`turn/started`, `item/agentMessage/delta`, `serverRequest/resolved`, ...).
    fn event(&self, connection: u64, method: &str, params: Value);
    /// A request waiting for the person's answer: a tool approval or a question. `message` is a
    /// JSON-RPC request (`id`, `method`, `params`); the answer comes back through [`Engine::respond`].
    fn approval(&self, connection: u64, message: Value);
}

/// What the engine writes to.
pub type Sink = Arc<dyn EventSink>;

const DEFAULT_MODEL: &str = "claude-sonnet-5-5";
/// What ant-core puts after a compaction summary (see `Agent::compact`).
const COMPACTION_ACK: &str = "Understood. I'll continue from that summary.";

/// Where ant keeps its settings, sessions and logs (same as the CLI).
pub fn ant_home() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("ANT_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .map(|h| PathBuf::from(h).join(".ant"))
        .ok_or_else(|| "could not find the home folder".to_owned())
}

// ---- names and archive (the session files themselves are never rewritten) ----

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct ThreadMeta {
    #[serde(default)]
    names: BTreeMap<String, String>,
    #[serde(default)]
    archived: Vec<String>,
}

fn meta_path(home: &Path) -> PathBuf {
    home.join("app-threads.json")
}

fn load_meta(home: &Path) -> ThreadMeta {
    std::fs::read_to_string(meta_path(home)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn save_meta(home: &Path, meta: &ThreadMeta) -> Result<(), String> {
    let text = serde_json::to_string_pretty(meta).map_err(|e| e.to_string())?;
    std::fs::write(meta_path(home), text).map_err(|e| format!("could not save chat names: {e}"))
}

// ---- state ----

struct Thread {
    agent: Arc<Mutex<Agent>>,
    cwd: PathBuf,
    /// Set while a turn runs.
    cancel: Option<CancellationToken>,
    /// The id of the running turn, read by the permission handler.
    turn: Arc<StdMutex<String>>,
    /// Token totals for the thread, for `thread/tokenUsage/updated`.
    usage: Arc<StdMutex<Usage>>,
    turns_done: u64,
    /// How the folder looked when the first request started; what "Changes" compares with.
    baseline: Option<String>,
}

struct Connection {
    id: u64,
    /// Set when the connection ends, which stops its clock.
    closed: std::sync::atomic::AtomicBool,
    sink: Sink,
    backend: Arc<dyn Backend>,
    home: PathBuf,
    store: SessionStore,
    /// The user's own MCP servers and the company's connectors. Replaced
    /// on reload; threads keep the tools they started with.
    mcp: StdMutex<Arc<McpManager>>,
    /// MCP servers from a project's settings, started once it was approved.
    project_mcp: Mutex<HashMap<PathBuf, Arc<McpManager>>>,
    threads: Mutex<HashMap<String, Thread>>,
}

/// What the page is waiting to answer: an approval or a question from `ask_user`.
enum Reply {
    Decision(oneshot::Sender<PermissionDecision>),
    Answer(oneshot::Sender<Option<String>>),
}

impl Reply {
    /// The closed page's answer: "no" to an approval, skip a question.
    fn cancel(self) {
        match self {
            Reply::Decision(tx) => drop(tx.send(PermissionDecision::Deny)),
            Reply::Answer(tx) => drop(tx.send(None)),
        }
    }
}

type Pending = Arc<StdMutex<HashMap<u64, (Value, Reply)>>>;

/// One engine: at most one connection (one person's window or one controller) at a time.
pub struct Engine {
    /// Where settings, sessions and the like live (usually [`ant_home`]).
    home: PathBuf,
    /// A model that stands in for ant-queen, so tests can run a whole turn.
    backend: Arc<dyn Backend>,
    /// Serialises the scheduled tasks' files between the clock and the requests.
    schedule_lock: schedule::Lock,
    connection: Mutex<Option<Arc<Connection>>>,
    generation: AtomicU64,
    pending: Pending,
    next_request: Arc<AtomicU64>,
}


fn emit(sink: &Sink, connection: u64, method: &str, params: Value) {
    sink.event(connection, method, params);
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

// ---- permissions: approvals shown in the page ----

struct UiPermissions {
    sink: Sink,
    connection: u64,
    thread_id: String,
    turn: Arc<StdMutex<String>>,
    pending: Pending,
    next: Arc<AtomicU64>,
}

const FILE_TOOLS: &[&str] = &["write_file", "edit_file", "multi_edit", "notebook_edit", "xlsx_edit", "docx_edit", "create_skill"];

#[async_trait]
impl PermissionHandler for UiPermissions {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let turn = self.turn.lock().map(|t| t.clone()).unwrap_or_default();
        let method = if FILE_TOOLS.contains(&request.tool.as_str()) {
            "item/fileChange/requestApproval"
        } else {
            "item/commandExecution/requestApproval"
        };
        let command = if request.tool == "shell" { request.summary.clone() } else { format!("{} {}", request.tool, request.summary) };
        let message = json!({
            "id": id,
            "method": method,
            "params": {
                "threadId": self.thread_id, "turnId": turn, "itemId": request.tool_use_id,
                "command": command, "reason": request.reason,
                // What "always allow" would cover; absent when this call must be asked every time.
                "remember": request.remember,
            },
        });
        let (tx, rx) = oneshot::channel();
        if let Ok(mut p) = self.pending.lock() {
            p.insert(id, (message.clone(), Reply::Decision(tx)));
        }
        self.sink.approval(self.connection, message);
        // A closed page or a new connection counts as "no".
        rx.await.unwrap_or(PermissionDecision::Deny)
    }

    fn can_ask(&self) -> bool {
        true
    }

    async fn ask(&self, question: &Question) -> Option<String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let turn = self.turn.lock().map(|t| t.clone()).unwrap_or_default();
        let message = json!({
            "id": id,
            "method": "item/tool/requestUserInput",
            "params": {
                "threadId": self.thread_id, "turnId": turn,
                "question": question.question, "options": question.options, "multiSelect": question.multi_select,
            },
        });
        let (tx, rx) = oneshot::channel();
        if let Ok(mut p) = self.pending.lock() {
            p.insert(id, (message.clone(), Reply::Answer(tx)));
        }
        self.sink.approval(self.connection, message);
        // A closed page counts as skipping the question.
        rx.await.ok().flatten()
    }
}

// ---- connect ----

async fn connect_mcp(backend: &Arc<dyn Backend>, servers: &std::collections::BTreeMap<String, ant_core::McpServerConfig>, home: &Path) -> McpManager {
    let mut m = if servers.is_empty() { McpManager::default() } else { McpManager::connect(servers, home).await };
    backend.add_connectors(&mut m, home).await;
    m
}

impl Connection {
    fn mcp(&self) -> Arc<McpManager> {
        self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// Asks ant-queen for the tools this person has now and swaps them in, so a connector granted
    /// after the app started shows up in the next conversation without restarting it. Only the
    /// company server is touched; the others keep running. When ant-queen cannot be reached the
    /// tools from before stay, rather than vanishing in the middle of someone's work.
    async fn refresh_company_mcp(&self) {
        let Some(server) = self.backend.connector_server() else { return };
        let mut fresh = McpManager::default();
        let asked = tokio::time::timeout(std::time::Duration::from_secs(8), self.backend.add_connectors(&mut fresh, &self.home)).await;
        if asked.is_err() || (!fresh.is_connected(server) && self.mcp().is_connected(server)) {
            return;
        }
        let merged = self.mcp().with_server_from(server, &fresh);
        *self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(merged);
    }

    /// Connects the MCP servers again: after settings.json changed, after signing in, or after the
    /// person connected an account to a company connector (which changes the tools it offers).
    async fn reload_mcp(&self) -> Result<(), String> {
        let settings = load_settings_files(Some(&self.home.join("settings.json")), &[])
            .map_err(|e| format!("~/.ant/settings.json: {}", error_chain(&e)))?;
        let m = connect_mcp(&self.backend, &settings.mcp_servers, &self.home).await;
        *self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(m);
        Ok(())
    }
}

fn info(c: &Connection) -> Value {
    // No folder: the page never adds a project by itself.
    json!({"connectionId": c.id, "binary": "ant-core", "cwd": "", "server": {"userAgent": concat!("ant/", env!("CARGO_PKG_VERSION"))}})
}

impl Engine {
    /// An engine that keeps its settings, sessions and the like in `home` (the app uses [`ant_home`],
    /// which is `~/.ant`) and works for whoever `backend` says.
    pub fn new(home: impl Into<PathBuf>, backend: Arc<dyn Backend>) -> Self {
        Self {
            home: home.into(),
            backend,
            schedule_lock: Arc::default(),
            connection: Mutex::new(None),
            generation: AtomicU64::new(0),
            pending: Pending::default(),
            next_request: Arc::new(AtomicU64::new(0)),
        }
    }

    /// Starts a connection: events and approvals go to `sink`. A connection that was open is replaced.
    pub async fn connect(&self, sink: Sink) -> Result<Value, String> {
        let mut guard = self.connection.lock().await;
        if let Some(c) = guard.as_ref() {
            return Ok(info(c));
        }
        let home = self.home.clone();
        // Housekeeping: scratch folders of sessions unused for a week.
        let scratch_root = home.join("scratch");
        tokio::task::spawn_blocking(move || ant_core::scratch::clean_old(&scratch_root));
        let settings = load_settings_files(Some(&home.join("settings.json")), &[])
            .map_err(|e| format!("~/.ant/settings.json: {}", error_chain(&e)))?;
        // The user's own MCP servers and the company's connectors; a project's start per folder once
        // approved (see build_agent).
        let mcp = connect_mcp(&self.backend, &settings.mcp_servers, &home).await;
        let id = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let c = Arc::new(Connection {
            id,
            closed: std::sync::atomic::AtomicBool::new(false),
            sink,
            backend: self.backend.clone(),
            store: SessionStore::new(home.join("sessions")),
            home,
            mcp: StdMutex::new(Arc::new(mcp)),
            project_mcp: Mutex::new(HashMap::new()),
            threads: Mutex::new(HashMap::new()),
        });
        let out = info(&c);
        self.start_clock(&c);
        *guard = Some(c);
        Ok(out)
    }

    /// Checks for scheduled tasks that are due (catching up on ones missed while nothing was connected)
    /// and then every 20 seconds, for as long as this connection lasts. A due task goes out as
    /// `schedule/fired`.
    fn start_clock(&self, c: &Arc<Connection>) {
        let (c, home, lock) = (c.clone(), self.home.clone(), self.schedule_lock.clone());
        tokio::spawn(async move {
            // Let the page load and start listening first.
            tokio::time::sleep(std::time::Duration::from_secs(8)).await;
            while !c.closed.load(Ordering::Relaxed) {
                let (h, l) = (home.clone(), lock.clone());
                let due = tokio::task::spawn_blocking(move || schedule::due_now(&h, &l)).await.unwrap_or_default();
                for payload in due {
                    emit(&c.sink, c.id, "schedule/fired", payload);
                }
                tokio::time::sleep(std::time::Duration::from_secs(20)).await;
            }
        });
    }

    /// Ends the connection: running turns stop and open questions count as "no".
    pub async fn disconnect(&self) {
        let old = self.connection.lock().await.take();
        if let Some(c) = old {
            c.closed.store(true, Ordering::Relaxed);
            for t in c.threads.lock().await.values() {
                if let Some(cancel) = &t.cancel {
                    cancel.cancel();
                }
            }
        }
        if let Ok(mut p) = self.pending.lock() {
            for (_, (_, reply)) in p.drain() {
                reply.cancel();
            }
        }
    }

    /// The approvals and questions still waiting for an answer (a window that reloads asks for these).
    pub fn pending(&self) -> Result<Value, String> {
        let p = self.pending.lock().map_err(|e| e.to_string())?;
        Ok(Value::Array(p.values().map(|(m, _)| m.clone()).collect()))
    }

    /// Answers an approval or a question: `decision` is `accept`, `acceptForSession` or `decline`.
    pub async fn respond(&self, id: Value, decision: &str, answer: Option<String>) -> Result<(), String> {
        let key = id.as_u64().ok_or("unknown approval")?;
        let entry = self.pending.lock().map_err(|e| e.to_string())?.remove(&key);
        let (message, reply) = entry.ok_or("This request has expired")?;
        match reply {
            Reply::Decision(tx) => {
                let _ = tx.send(match decision {
                    "accept" => PermissionDecision::Allow,
                    "acceptForSession" => PermissionDecision::AllowAlways,
                    _ => PermissionDecision::Deny,
                });
            }
            // `decline` skips the question.
            Reply::Answer(tx) => {
                let _ = tx.send(answer.filter(|a| !a.trim().is_empty() && decision != "decline"));
            }
        }
        let c = self.connection.lock().await.clone();
        if let Some(c) = c {
            let p = &message["params"];
            emit(&c.sink, c.id, "serverRequest/resolved", json!({"threadId": p["threadId"], "turnId": p["turnId"], "requestId": key}));
        }
        Ok(())
    }

    /// The requests that only need the home folder: skills, lessons, settings, rules and remembered
    /// approvals. `None` when `method` is not one of them.
    async fn home_request(&self, method: &str, params: &Value) -> Option<Result<Value, String>> {
        let home = self.home.as_path();
        let arg = |key: &str| str_param(params, key);
        let to_value = |v: Result<Value, serde_json::Error>| v.map_err(|e| e.to_string());
        fn input<T: serde::de::DeserializeOwned>(params: &Value) -> Result<T, String> {
            serde_json::from_value(params.clone()).map_err(|e| format!("bad request: {e}"))
        }
        Some(match method {
            "skill/save" => input::<skills::SkillSaveInput>(params)
                .and_then(|i| skills::save(home, &i))
                .and_then(|v| to_value(serde_json::to_value(v))),
            "skill/read" => arg("project")
                .and_then(|p| skills::read(home, p, arg("name")?))
                .and_then(|v| to_value(serde_json::to_value(v))),
            "skill/write" => arg("project")
                .and_then(|p| skills::write(home, p, arg("name")?, arg("content")?))
                .map(|()| json!({})),
            "skill/suggestions" => match arg("project") {
                Ok(project) => learning::suggestions(home, project).await.and_then(|v| to_value(serde_json::to_value(v))),
                Err(e) => Err(e),
            },
            "lessons/list" => learning::list(home, params.get("project").and_then(Value::as_str))
                .and_then(|v| to_value(serde_json::to_value(v))),
            "lessons/remove" => arg("path").and_then(|p| learning::remove(p, arg("lesson")?)).map(|()| json!({})),
            "lessons/update" => arg("path").and_then(|p| learning::update(p, arg("old")?, arg("new")?)).map(|()| json!({})),
            "settings/read" => settings_edit::get(home).and_then(|v| to_value(serde_json::to_value(v))),
            "settings/write" => input::<settings_edit::GeneralInput>(params).and_then(|i| settings_edit::put(home, &i)).map(|()| json!({})),
            "rules/read" => settings_edit::rules_read(home).and_then(|v| to_value(serde_json::to_value(v))),
            "rules/write" => input::<settings_edit::RulesSettings>(params).and_then(|i| settings_edit::rules_save(home, &i)).map(|()| json!({})),
            "grants/list" => to_value(serde_json::to_value(settings_edit::grants_list(home))),
            "grants/revoke" => arg("workspace").and_then(|w| {
                let grant = serde_json::from_value(params.get("grant").cloned().unwrap_or(Value::Null)).map_err(|e| format!("bad request: {e}"))?;
                settings_edit::grants_revoke(home, w, &grant)
            }).map(|()| json!({})),
            "grants/clear" => settings_edit::grants_clear(home).map(|()| json!({})),
            "schedule/list" => schedule::list(home, &self.schedule_lock).and_then(|v| to_value(serde_json::to_value(v))),
            "schedule/save" => input::<schedule::Task>(params.get("task").unwrap_or(&Value::Null))
                .and_then(|t| schedule::save(home, &self.schedule_lock, &t))
                .and_then(|v| to_value(serde_json::to_value(v))),
            "schedule/remove" => arg("id")
                .and_then(|id| schedule::remove(home, &self.schedule_lock, id))
                .and_then(|v| to_value(serde_json::to_value(v))),
            _ => return None,
        })
    }

    /// One request of the vocabulary (`thread/start`, `turn/start`, ...). The answer is the result;
    /// progress arrives through the sink.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        // What only touches files in the home folder works without a connection, so Settings can fix a
        // settings file that stops the connection from opening.
        if let Some(answer) = self.home_request(method, &params).await {
            return answer;
        }
        let c = self.connection.lock().await.clone().ok_or("ant is not connected")?;
    match method {
        "account/read" => Ok(json!({"account": self.backend.account()})),
        "model/list" => Ok(models(&*self.backend)),
        "thread/list" => list_threads(&c, &params),
        "thread/start" => start_thread(self, &c, &params).await,
        "thread/resume" | "thread/read" => resume_thread(self, &c, &params).await,
        "turn/start" => start_turn(&c, &params).await,
        "command/list" => list_commands(&c, &params),
        "project/trust/read" => trust_read(&c, &params),
        "project/trust/set" => trust_set(&c, &params),
        "schedule/runNow" => {
            let payload = schedule::run_now(&self.home, &self.schedule_lock, str_param(&params, "id")?)?;
            emit(&c.sink, c.id, "schedule/fired", payload);
            schedule::list(&self.home, &self.schedule_lock).and_then(|v| serde_json::to_value(v).map_err(|e| e.to_string()))
        }
        "thread/changes" => thread_changes(&c, &params).await,
        "turn/interrupt" => {
            let id = str_param(&params, "threadId")?;
            if let Some(cancel) = c.threads.lock().await.get(id).and_then(|t| t.cancel.clone()) {
                cancel.cancel();
            }
            Ok(json!({}))
        }
        "thread/compact/start" => compact(&c, &params).await,
        "thread/rewind" => rewind(&c, &params).await,
        "thread/name/set" => {
            let mut meta = load_meta(&c.home);
            meta.names.insert(str_param(&params, "threadId")?.to_owned(), str_param(&params, "name")?.to_owned());
            save_meta(&c.home, &meta)?;
            Ok(json!({}))
        }
        "thread/archive" => {
            let id = str_param(&params, "threadId")?.to_owned();
            let mut meta = load_meta(&c.home);
            if !meta.archived.contains(&id) {
                meta.archived.push(id.clone());
            }
            save_meta(&c.home, &meta)?;
            c.threads.lock().await.remove(&id);
            Ok(json!({}))
        }
        "mcpServerStatus/list" => Ok(mcp_status(&c.mcp())),
        "config/mcpServer/reload" => c.reload_mcp().await.map(|()| json!({})),
        "app/list" => Ok(json!({"data": [], "nextCursor": null})),
        other => Err(format!("ant does not support `{other}` yet")),
    }
}
}

/// The engine's version, for "About".
pub fn version() -> String {
    format!("ant {}", env!("CARGO_PKG_VERSION"))
}

fn str_param<'a>(params: &'a Value, key: &str) -> Result<&'a str, String> {
    params.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing `{key}`"))
}

fn settings_for(c: &Connection, cwd: &Path) -> Result<ant_core::Settings, String> {
    load_settings_files(
        Some(&c.home.join("settings.json")),
        &[&cwd.join(".ant").join("settings.json"), &cwd.join(".ant").join("settings.local.json")],
    )
    .map_err(|e| error_chain(&e))
}

/// The models the backend offers this person.
fn models(backend: &dyn Backend) -> Value {
    let (list, default) = backend.models();
    let data: Vec<Value> = list
        .iter()
        .map(|m| json!({
            "id": m, "model": m, "displayName": m, "provider": "ant-queen", "isDefault": default.as_deref() == Some(m.as_str()),
            "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [],
        }))
        .collect();
    json!({"data": data, "nextCursor": null})
}

/// Points the agent at a model alias.
fn choose_model(_c: &Connection, agent: &mut Agent, id: &str) -> Result<(), String> {
    agent.set_model(id);
    Ok(())
}

fn same_dir(a: &Path, b: &Path) -> bool {
    let norm = |p: &Path| {
        let s = p.to_string_lossy().replace('\\', "/");
        let s = s.trim_start_matches("//?/").trim_end_matches('/').to_owned();
        if cfg!(windows) { s.to_lowercase() } else { s }
    };
    norm(a) == norm(b)
}

fn list_threads(c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = params.get("cwd").and_then(Value::as_str).map(PathBuf::from);
    let meta = load_meta(&c.home);
    let data: Vec<Value> = c
        .store
        .list()
        .map_err(|e| error_chain(&e))?
        .into_iter()
        .filter(|s| cwd.as_ref().is_none_or(|d| same_dir(d, &s.cwd)))
        .filter(|s| !meta.archived.contains(&s.id) && s.message_count > 0)
        .map(|s| {
            json!({
                "id": s.id, "name": meta.names.get(&s.id), "preview": s.title,
                "cwd": s.cwd, "updatedAt": s.updated_at,
            })
        })
        .collect();
    Ok(json!({"data": data, "nextCursor": null}))
}

/// Builds an agent for `cwd` with the user's settings, project instructions, skills and subagents.
/// What the app's chat can draw, so the model uses it when it helps. The
/// CLI prints plain text, so this is only for the app.
const CHAT_FORMATTING: &str = "\n\n# Formatting in this chat\n\
Replies are shown as Markdown: headings, lists, tables and fenced code blocks with a language render properly. \
To show numbers as a chart, write a fenced block with the language `chart` holding one JSON object, e.g.\n\
```chart\n{\"type\": \"bar\", \"title\": \"Build time\", \"x\": \"day\", \"series\": [\"debug\", \"release\"], \
\"data\": [{\"day\": \"Mon\", \"debug\": 12, \"release\": 40}]}\n```\n\
`type` is bar, line, area or pie; a pie uses `nameKey` and `valueKey` instead of `x` and `series`. \
Use a chart only when comparing several numbers; never for one or two values. \
For flows, sequences, state machines or architecture, write a fenced block with the language `mermaid` \
holding Mermaid syntax (flowchart, sequenceDiagram, stateDiagram-v2, classDiagram, erDiagram, gantt); \
it is drawn as a diagram. Keep labels short and quote any label with punctuation.";

async fn build_agent(
    bridge: &Engine,
    c: &Connection,
    cwd: &Path,
    thread_id: &str,
    turn: Arc<StdMutex<String>>,
    extra_instructions: Option<&str>,
) -> Result<Agent, String> {
    let mut s = settings_for(c, cwd)?;
    // Who the agent works for, which model, and the company's rules for them come from the backend.
    let Assignment { client, model, model_info: company_model, context_window, rules, who } = c.backend.assignment(&c.home).await?;
    // The person's own setting wins, then the build's or operator's, then what the backend says.
    if s.context_window.is_none() {
        s.context_window = context_window.or(company_model.context_window);
    }
    if s.max_tokens.is_none() {
        s.max_tokens = company_model.default_max_tokens;
    }
    // A model the backend marks as not thinking gets no budget; otherwise the person's, then the alias's.
    if company_model.thinking == Some(false) {
        s.thinking_budget = None;
    } else if s.thinking_budget.is_none() {
        s.thinking_budget = company_model.thinking_budget;
    }
    if s.max_steps.is_none() && rules.max_steps > 0 {
        s.max_steps = Some(rules.max_steps);
    }
    let mode = s.mode.or_else(|| PermissionMode::parse(&rules.default_mode)).unwrap_or_default();
    s.mode = Some(c.backend.allowed_mode(mode));
    // Company deny rules add to the person's own; one the backend sent but this build cannot parse is skipped.
    for raw in &rules.deny_rules {
        match ant_core::policy::Rule::parse(raw) {
            Ok(rule) => s.permissions.deny.push(rule),
            Err(e) => eprintln!("company deny rule skipped: {e}"),
        }
    }
    let company_instructions = rules.instructions.clone();
    let files = load_context_files(cwd, Some(&c.home.join(PROJECT_FILE)));
    let mut config = AgentConfig::new(model, cwd).with_project_context(&files);
    if let Some(extra) = extra_instructions.filter(|t| !t.trim().is_empty()) {
        config.system_prompt.push_str(&format!("\n\n# Instructions for this project\n{extra}"));
    }
    config.system_prompt.push_str(&who);
    if !company_instructions.trim().is_empty() {
        config.system_prompt.push_str(&format!("\n\n# Company instructions\n{}", company_instructions.trim()));
    }
    config.system_prompt.push_str(CHAT_FORMATTING);
    config.thinking_budget = s.thinking_budget;
    if let Some(tokens) = s.max_tokens {
        config.max_tokens = tokens;
    }
    // 0 means no limit.
    config.max_steps = match s.max_steps {
        Some(0) => usize::MAX,
        Some(n) => n,
        None => ant_core::agent::DEFAULT_MAX_STEPS,
    };
    if let Some(window) = s.context_window {
        config.context = ContextLimits { window, ..ContextLimits::default() };
    }
    let (images, pdf) = s.media.map_or((true, true), MediaSettings::flags);
    // Never send what ant-queen says the model cannot read.
    let (images, pdf) = (images && company_model.images != Some(false), pdf && company_model.pdf != Some(false));
    // Folders beyond the project: the person's own list plus the tool set's.
    let extra_dirs: Vec<PathBuf> = s.additional_directories.iter().chain(&rules.paths).map(PathBuf::from).collect();
    let sandbox = sandbox_for(&rules, cwd, &extra_dirs, &c.home).await?;
    let sandboxed = sandbox.is_on();
    let permissions: Arc<dyn PermissionHandler> = Arc::new(UiPermissions {
        sink: c.sink.clone(),
        connection: c.id,
        thread_id: thread_id.to_owned(),
        turn,
        pending: bridge.pending.clone(),
        next: bridge.next_request.clone(),
    });
    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        permissions,
        ToolContext::new(cwd).with_media(MediaSupport { images, pdf }).with_sandbox(sandbox),
        config,
    );
    // Read before `s.permissions` moves out of `s`.
    let remember_approvals = s.remembers_approvals();
    // What the settings and the company's tool set say about permissions. The tool set's hosts are the only
    // ones web requests may reach, and the company decides whether a command may leave its sandbox. Inside a
    // sandbox, auto mode asks nobody.
    agent.set_policy_config(PolicyConfig {
        rules: s.permissions,
        extra_dirs,
        fetch_hosts: rules.network_hosts.clone(),
        may_run_outside_sandbox: rules.may_run_outside_sandbox(),
        sandboxed,
    });
    if let Some(mode) = s.mode {
        agent.set_mode(mode);
    }
    // "Always allow" answers last beyond this session, unless the user turned that off.
    if remember_approvals {
        agent.set_grant_store(Some(ant_core::GrantStore::in_home(&c.home)));
    }
    // The project's hooks and MCP servers run only once the user approved them (see `project/trust`).
    let mut hooks = s.hooks.clone();
    if !s.project_hooks.is_empty() && trust::is_trusted(&c.home, trust::Kind::Hooks, cwd, &s.project_hooks) {
        hooks.extend(s.project_hooks.clone());
    }
    agent.set_hooks(Hooks::new(&hooks));
    agent.set_skills(Arc::new(SkillLibrary::load(Some(c.home.join("skills")), Some(cwd.join(".ant").join("skills")))));
    agent.set_lessons(ant_core::lessons::Lessons::new(Some(&c.home), Some(cwd)));
    agent.set_scratch_root(c.home.join("scratch"));
    agent.set_agent_definitions(load_custom(Some(&c.home), Some(&cwd.join(".ant"))).agents);
    agent.enable_subagents();
    // The company's connectors change while the app is open (a policy grants one, the Owner sets one
    // up, the person signs in): ask ant-queen what it offers now, for every conversation.
    c.refresh_company_mcp().await;
    for tool in c.mcp().tools() {
        agent.register_tool(tool);
    }
    if !s.project_mcp_servers.is_empty() && trust::is_trusted(&c.home, trust::Kind::McpServers, cwd, &s.project_mcp_servers) {
        let mut started = c.project_mcp.lock().await;
        let manager = match started.get(cwd) {
            Some(m) => m.clone(),
            None => {
                let m = Arc::new(McpManager::connect(&s.project_mcp_servers, cwd).await);
                started.insert(cwd.to_owned(), m.clone());
                m
            }
        };
        for tool in manager.tools() {
            agent.register_tool(tool);
        }
    }
    // What the person's company tool set permits comes last, so it covers the connectors and subagents too.
    agent.set_tool_filter(ant_core::ToolFilter::new(rules.tools.allow, rules.tools.deny));
    Ok(agent)
}

/// The boundary shell commands run inside, as the company requires it (the person has no setting of their own).
/// The folders it lets them use are prepared here, once. If that fails the agent is not built: a command must
/// never run without the boundary the company asks for.
async fn sandbox_for(
    rules: &ant_core::company::ClientConfig,
    cwd: &Path,
    extra_dirs: &[PathBuf],
    home: &Path,
) -> Result<SandboxConfig, String> {
    // An older queen says nothing (no boundary). A value this build does not know comes from a newer queen:
    // take the strictest boundary, not none.
    let mode = SandboxMode::parse(&rules.sandbox).unwrap_or(SandboxMode::AppContainer);
    let mut config = SandboxConfig { mode, ..SandboxConfig::default() };
    if !config.is_on() {
        return Ok(config);
    }
    config.writable = std::iter::once(cwd.to_path_buf()).chain(extra_dirs.iter().cloned()).collect();
    config.readable = rules.sandbox_readable.iter().map(PathBuf::from).collect();
    config.temp = Some(home.join("sandbox-temp"));
    let (prepared, home) = (config.clone(), home.to_owned());
    tokio::task::spawn_blocking(move || ant_core::sandbox::prepare(&prepared, &home))
        .await
        .map_err(|e| format!("preparing the sandbox stopped: {e}"))??;
    Ok(config)
}

/// A project's hooks and MCP servers, and whether each set was approved.
fn trust_read(c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    let s = settings_for(c, &cwd)?;
    let mut hooks = Vec::new();
    for (when, list) in [("before", &s.project_hooks.pre_tool), ("after", &s.project_hooks.post_tool)] {
        for h in list {
            hooks.push(json!({"when": when, "matcher": h.matcher.as_deref().unwrap_or("every tool"), "command": h.command}));
        }
    }
    let mcp: Vec<Value> = s.project_mcp_servers.iter().map(|(name, cfg)| json!({"name": name, "command": cfg.describe()})).collect();
    Ok(json!({
        "hooks": hooks,
        "hooksTrusted": s.project_hooks.is_empty() || trust::is_trusted(&c.home, trust::Kind::Hooks, &cwd, &s.project_hooks),
        "mcp": mcp,
        "mcpTrusted": s.project_mcp_servers.is_empty() || trust::is_trusted(&c.home, trust::Kind::McpServers, &cwd, &s.project_mcp_servers),
    }))
}

/// Approves the project's hooks and/or MCP servers exactly as they are now;
/// any later change to them asks again. Shared with the CLI.
fn trust_set(c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    let s = settings_for(c, &cwd)?;
    let want = |key: &str| params.get(key).and_then(Value::as_bool).unwrap_or(false);
    if want("hooks") && !s.project_hooks.is_empty() {
        trust::remember(&c.home, trust::Kind::Hooks, &cwd, &s.project_hooks).map_err(|e| format!("could not save the approval: {e}"))?;
    }
    if want("mcp") && !s.project_mcp_servers.is_empty() {
        trust::remember(&c.home, trust::Kind::McpServers, &cwd, &s.project_mcp_servers).map_err(|e| format!("could not save the approval: {e}"))?;
    }
    trust_read(c, params)
}

fn thread_json(id: &str, cwd: &Path, name: Option<&String>, preview: &str, turns: Value, mode: PermissionMode) -> Value {
    json!({"id": id, "name": name, "preview": preview, "cwd": cwd, "updatedAt": now_secs(), "turns": turns, "mode": mode.as_str()})
}

async fn start_thread(bridge: &Engine, c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    if !cwd.is_dir() {
        return Err(format!("{} is not a folder", cwd.display()));
    }
    let model = settings_for(c, &cwd)?.model.unwrap_or_else(|| DEFAULT_MODEL.to_owned());
    let writer = c.store.create(&cwd, &model).map_err(|e| error_chain(&e))?;
    let id = writer.id().to_owned();
    let turn = Arc::new(StdMutex::new(String::new()));
    let instructions = params.get("developerInstructions").and_then(Value::as_str);
    let mut agent = build_agent(bridge, c, &cwd, &id, turn.clone(), instructions).await?;
    agent.attach_session(writer);
    let _ = agent.set_checkpoint_dir(c.home.join("checkpoints").join(&id));
    let mode = agent.mode();
    c.threads.lock().await.insert(
        id.clone(),
        Thread { agent: Arc::new(Mutex::new(agent)), cwd: cwd.clone(), cancel: None, turn, usage: Arc::default(), turns_done: 0, baseline: None },
    );
    Ok(json!({"thread": thread_json(&id, &cwd, None, "", json!([]), mode)}))
}

async fn resume_thread(bridge: &Engine, c: &Connection, params: &Value) -> Result<Value, String> {
    let id = str_param(params, "threadId")?.to_owned();
    let loaded = c.store.load(&id).map_err(|e| error_chain(&e))?;
    let cwd = loaded.meta.cwd.clone();
    let turns = history_turns(&loaded.messages);
    let count = turns.as_array().map_or(0, Vec::len) as u64;
    // The session's own title (its first prompt), even after a compaction replaced that message.
    let preview = c
        .store
        .list()
        .ok()
        .and_then(|all| all.into_iter().find(|s| s.id == id))
        .map(|s| s.title)
        .unwrap_or_default();
    let name = load_meta(&c.home).names.get(&id).cloned();

    let mut threads = c.threads.lock().await;
    if !threads.contains_key(&id) {
        let turn = Arc::new(StdMutex::new(String::new()));
        let mut agent = build_agent(bridge, c, &cwd, &id, turn.clone(), None).await?;
        agent.set_history(loaded.messages);
        agent.attach_session(c.store.append_to(&id).map_err(|e| error_chain(&e))?);
        let _ = agent.set_checkpoint_dir(c.home.join("checkpoints").join(&id));
            threads.insert(
            id.clone(),
            Thread { agent: Arc::new(Mutex::new(agent)), cwd: cwd.clone(), cancel: None, turn, usage: Arc::default(), turns_done: count, baseline: None },
        );
    }
    let mode = match threads.get(&id) {
        Some(t) => t.agent.lock().await.mode(),
        None => PermissionMode::Default,
    };
    Ok(json!({"thread": thread_json(&id, &cwd, name.as_ref(), &preview.chars().take(80).collect::<String>(), turns, mode)}))
}

// ---- turning saved history into the page's turns ----

fn tool_item(id: &str, name: &str, input: &Value, output: Option<(&str, bool)>) -> Value {
    let status = match output {
        None => "completed",
        Some((_, true)) => "failed",
        Some(_) => "completed",
    };
    let text = output.map_or("", |(t, _)| t);
    if name == "shell" {
        let exit = text.lines().next().and_then(|l| l.strip_prefix("exit code: ")).and_then(|c| c.trim().parse::<i64>().ok());
        return json!({"id": id, "type": "commandExecution", "command": input["command"], "aggregatedOutput": text, "status": status, "exitCode": exit});
    }
    if FILE_TOOLS.contains(&name) {
        let path = input.get("path").or_else(|| input.get("name")).and_then(Value::as_str).unwrap_or(name);
        return json!({"id": id, "type": "fileChange", "changes": [{"path": path, "diff": file_diff(name, input)}], "status": status});
    }
    if let Some(rest) = name.strip_prefix("mcp__") {
        let (server, tool) = rest.split_once("__").unwrap_or((rest, ""));
        return json!({"id": id, "type": "mcpToolCall", "server": server, "tool": tool, "status": status});
    }
    if name == "web_fetch" || name == "web_search" {
        let action = if name == "web_fetch" { json!({"type": "openPage", "url": input["url"]}) } else { json!({"type": "search", "query": input["query"]}) };
        return json!({"id": id, "type": "webSearch", "action": action, "status": status});
    }
    json!({"id": id, "type": "dynamicToolCall", "tool": tool_title(name, input), "status": status})
}

/// A short label for a built-in tool call, e.g. `read_file src/main.rs`.
fn tool_title(name: &str, input: &Value) -> String {
    let arg = ["path", "pattern", "description", "name", "id"].iter().find_map(|k| input.get(*k).and_then(Value::as_str));
    match arg {
        Some(a) => format!("{name} {}", a.chars().take(80).collect::<String>()),
        None => name.to_owned(),
    }
}

/// What a file tool changes, as a small unified-style diff for the page.
fn file_diff(name: &str, input: &Value) -> String {
    let lines = |s: &str, p: char| s.lines().map(|l| format!("{p}{l}")).collect::<Vec<_>>().join("\n");
    match name {
        "write_file" => lines(input["content"].as_str().unwrap_or(""), '+'),
        "edit_file" => format!(
            "{}\n{}",
            lines(input["old_string"].as_str().unwrap_or(""), '-'),
            lines(input["new_string"].as_str().unwrap_or(""), '+')
        ),
        "multi_edit" => input["edits"]
            .as_array()
            .map(|edits| {
                edits
                    .iter()
                    .map(|e| format!("{}\n{}", lines(e["old_string"].as_str().unwrap_or(""), '-'), lines(e["new_string"].as_str().unwrap_or(""), '+')))
                    .collect::<Vec<_>>()
                    .join("\n@@\n")
            })
            .unwrap_or_default(),
        _ => String::new(),
    }
}

fn history_turns(messages: &[Message]) -> Value {
    // Tool results, by call id, to attach to their calls.
    let mut results: HashMap<&str, (&str, bool)> = HashMap::new();
    for m in messages {
        for b in &m.content {
            if let ContentBlock::ToolResult { tool_use_id, content, is_error, .. } = b {
                results.insert(tool_use_id, (content, *is_error));
            }
        }
    }
    let mut turns: Vec<Value> = Vec::new();
    let mut items: Vec<Value> = Vec::new();
    let mut n = 0;
    let flush = |items: &mut Vec<Value>, turns: &mut Vec<Value>, n: usize| {
        if !items.is_empty() {
            turns.push(json!({"id": format!("h{n}"), "status": "completed", "items": std::mem::take(items)}));
        }
    };
    for m in messages {
        let is_prompt = m.role == Role::User && m.content.iter().any(|b| matches!(b, ContentBlock::Text { .. }));
        // A compaction summary is shown as a note, not as something the user typed.
        if is_prompt && m.text().starts_with("[ant] The earlier part of this conversation") {
            flush(&mut items, &mut turns, n);
            n += 1;
            items.push(json!({"id": format!("c{n}"), "type": "contextCompaction"}));
            continue;
        }
        if is_prompt {
            flush(&mut items, &mut turns, n);
            n += 1;
            let text = m.text();
            let typed = text.split("\n\n[ant] Files the user mentioned:").next().unwrap_or(&text);
            // Files attached in the page were saved inline as "Attached file: <name>" blocks;
            // give them back as separate inputs so the page shows a file chip, not the content.
            let mut parts = typed.split("\n\nAttached file: ");
            let mut content = vec![json!({"type": "text", "text": parts.next().unwrap_or("")})];
            content.extend(parts.map(|f| json!({"type": "text", "text": format!("Attached file: {f}")})));
            for b in &m.content {
                if let ContentBlock::Image { source } = b {
                    content.push(json!({"type": "image", "url": format!("data:{};base64,{}", source.media_type, source.data)}));
                }
            }
            items.push(json!({"id": format!("u{n}"), "type": "userMessage", "content": content}));
            continue;
        }
        if m.role == Role::Assistant {
            for (i, b) in m.content.iter().enumerate() {
                match b {
                    // The reply ant adds after a compaction summary is scaffolding, not an answer.
                    ContentBlock::Text { text } if text == COMPACTION_ACK => {}
                    ContentBlock::Text { text } if !text.trim().is_empty() => {
                        items.push(json!({"id": format!("a{n}-{}-{i}", items.len()), "type": "agentMessage", "text": text}));
                    }
                    ContentBlock::Thinking { thinking, .. } if !thinking.trim().is_empty() => {
                        items.push(json!({"id": format!("r{n}-{}-{i}", items.len()), "type": "reasoning", "summary": [thinking]}));
                    }
                    ContentBlock::ToolUse { id, name, input } => {
                        items.push(tool_item(id, name, input, results.get(id.as_str()).copied()));
                    }
                    _ => {}
                }
            }
        }
    }
    flush(&mut items, &mut turns, n);
    Value::Array(turns)
}

// ---- a live turn ----

/// The `/` commands for a folder: the user's and the project's custom
/// commands, then skills. Built-in app commands are added by the page.
fn list_commands(c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    let custom = load_custom(Some(&c.home), Some(&cwd.join(".ant")));
    let skills = SkillLibrary::load(Some(c.home.join("skills")), Some(cwd.join(".ant").join("skills"))).snapshot();
    let mut data: Vec<Value> = custom
        .commands
        .iter()
        .map(|cmd| json!({"name": cmd.name, "description": cmd.description, "kind": "command"}))
        .collect();
    for skill in &skills.skills {
        if custom.command(&skill.name).is_none() {
            data.push(json!({"name": skill.name, "description": skill.description, "kind": "skill"}));
        }
    }
    Ok(json!({"data": data}))
}

/// Turns `/name args` into the custom command's or skill's prompt, as the
/// CLI does. Text that names neither is an error rather than sent as is.
fn expand_slash(home: &Path, cwd: &Path, text: &str) -> Result<Option<String>, String> {
    let Some(rest) = text.trim_start().strip_prefix('/') else { return Ok(None) };
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    if name.is_empty() || name.contains('/') {
        return Ok(None); // a path such as /etc/hosts, not a command
    }
    let custom = load_custom(Some(home), Some(&cwd.join(".ant")));
    if let Some(command) = custom.command(name) {
        return Ok(Some(command.prompt(args)));
    }
    let skills = SkillLibrary::load(Some(home.join("skills")), Some(cwd.join(".ant").join("skills"))).snapshot();
    let skill = skills.get(name).ok_or_else(|| format!("unknown command /{name}. Type / to see the commands and skills"))?;
    let body = skill
        .read_body()
        .map_err(|e| format!("could not read skill `{name}` from {}: {e}", skill.location()))?;
    Ok(Some(skill_prompt(skill, &body, args)))
}

fn parse_input(params: &Value) -> Result<Vec<ContentBlock>, String> {
    let mut text = String::new();
    let mut images = Vec::new();
    for input in params.get("input").and_then(Value::as_array).ok_or("missing `input`")? {
        match input.get("type").and_then(Value::as_str) {
            Some("text") => {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(input.get("text").and_then(Value::as_str).unwrap_or(""));
            }
            Some("image") => {
                let url = input.get("url").and_then(Value::as_str).unwrap_or("");
                let Some((head, data)) = url.strip_prefix("data:").and_then(|u| u.split_once(',')) else {
                    return Err("only pasted or attached images are supported".to_owned());
                };
                let media = head.strip_suffix(";base64").ok_or("images must be base64 data URLs")?;
                images.push(ContentBlock::Image { source: MediaSource::base64(media, data.to_owned()) });
            }
            _ => {}
        }
    }
    let mut content = vec![ContentBlock::Text { text }];
    content.extend(images);
    Ok(content)
}

async fn start_turn(c: &Arc<Connection>, params: &Value) -> Result<Value, String> {
    let thread_id = str_param(params, "threadId")?.to_owned();
    let mut content = parse_input(params)?;
    // The page shows the prompt from a `userMessage` item, as it was typed.
    let shown_input = params.get("input").cloned().unwrap_or_else(|| json!([]));
    let (agent, cancel, turn_id, usage, cwd) = {
        let mut threads = c.threads.lock().await;
        let t = threads.get_mut(&thread_id).ok_or("open the chat first")?;
        if t.cancel.is_some() {
            return Err("this chat is already working".to_owned());
        }
        t.turns_done += 1;
        let turn_id = format!("t{}", t.turns_done);
        *t.turn.lock().map_err(|e| e.to_string())? = turn_id.clone();
        let cancel = CancellationToken::new();
        t.cancel = Some(cancel.clone());
        (t.agent.clone(), cancel, turn_id, t.usage.clone(), t.cwd.clone())
    };
    if let Some(ContentBlock::Text { text }) = content.first_mut() {
        match expand_slash(&c.home, &cwd, text) {
            Ok(Some(expanded)) => *text = expanded,
            Ok(None) => {}
            Err(e) => {
                if let Some(t) = c.threads.lock().await.get_mut(&thread_id) {
                    t.cancel = None;
                    t.turns_done -= 1;
                }
                return Err(e);
            }
        }
    }
    {
        let mut a = agent.lock().await;
        if let Some(model) = params.get("model").and_then(Value::as_str).filter(|m| !m.is_empty())
            && let Err(e) = choose_model(c, &mut a, model)
        {
            drop(a);
            if let Some(t) = c.threads.lock().await.get_mut(&thread_id) {
                t.cancel = None;
                t.turns_done -= 1;
            }
            return Err(e);
        }
        if let Some(mode) = params.get("mode").and_then(Value::as_str) {
            let mode = PermissionMode::parse(mode).ok_or_else(|| format!("unknown mode `{mode}`"))?;
            a.set_mode(c.backend.allowed_mode(mode));
        }
    }
    let needs_baseline = c.threads.lock().await.get(&thread_id).is_some_and(|t| t.baseline.is_none());
    if needs_baseline {
        let dir = cwd.clone();
        let base = tokio::task::spawn_blocking(move || changes::baseline(&dir)).await.map_err(|e| e.to_string())?;
        if let Some(t) = c.threads.lock().await.get_mut(&thread_id) {
            t.baseline.get_or_insert(base);
        }
    }

    let c = c.clone();
    let started = now_secs();
    let (tid, uid) = (thread_id.clone(), turn_id.clone());
    emit(&c.sink, c.id, "turn/started", json!({"threadId": tid, "turn": {"id": uid, "status": "inProgress", "items": [], "startedAt": started}}));
    // Images go back with their data so the chat can show them (they are
    // already scaled down to 2048px by the app).
    let shown: Vec<Value> = shown_input
        .as_array()
        .map(|items| items.to_vec())
        .unwrap_or_default();
    let user_item = json!({"id": format!("{uid}-user"), "type": "userMessage", "content": shown});
    emit(&c.sink, c.id, "item/started", json!({"threadId": tid, "turnId": uid, "item": user_item}));
    emit(&c.sink, c.id, "item/completed", json!({"threadId": tid, "turnId": uid, "item": user_item}));
    tokio::spawn(async move {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let window = agent.lock().await.context_usage().window;
        let mut mapper = EventMapper::new(&c.sink, c.id, &thread_id, &turn_id, usage, window);
        let result = {
            let mut guard = agent.lock().await;
            let turn = guard.run_turn_with(content, &tx, &cancel);
            tokio::pin!(turn);
            loop {
                tokio::select! {
                    biased;
                    Some(e) = rx.recv() => mapper.on(e),
                    r = &mut turn => break r,
                }
            }
        };
        while let Ok(e) = rx.try_recv() {
            mapper.on(e);
        }
        mapper.finish_open_items();
        let (status, error) = match &result {
            Ok(_) => ("completed", Value::Null),
            Err(ant_core::AgentError::Cancelled) => ("interrupted", Value::Null),
            Err(e) => ("failed", json!({"message": error_chain(e)})),
        };
        if let Some(t) = c.threads.lock().await.get_mut(&thread_id) {
            t.cancel = None;
        }
        let ended = now_secs();
        emit(&c.sink, c.id, "turn/completed", json!({"threadId": thread_id, "turn": {
            "id": turn_id, "status": status, "items": [], "error": error,
            "startedAt": started, "completedAt": ended, "durationMs": ((ended - started) * 1000.0) as u64,
        }}));
    });
    Ok(json!({"turn": {"id": uid, "status": "inProgress", "items": []}}))
}

/// What the chat has changed in its folder since its first request (the "Changes" box).
async fn thread_changes(c: &Connection, params: &Value) -> Result<Value, String> {
    let id = str_param(params, "threadId")?;
    let (dir, base) = {
        let threads = c.threads.lock().await;
        let t = threads.get(id).ok_or("Unknown chat folder")?;
        (t.cwd.clone(), t.baseline.clone())
    };
    // A chat that has not started a request yet compares with the folder as it is now: nothing changed.
    let base = match base {
        Some(b) => b,
        None => {
            let d = dir.clone();
            tokio::task::spawn_blocking(move || changes::baseline(&d)).await.map_err(|e| e.to_string())?
        }
    };
    let changes = changes::since(dir, base).await?;
    serde_json::to_value(changes).map_err(|e| e.to_string())
}

async fn compact(c: &Arc<Connection>, params: &Value) -> Result<Value, String> {
    let thread_id = str_param(params, "threadId")?.to_owned();
    let (agent, turn_id) = {
        let mut threads = c.threads.lock().await;
        let t = threads.get_mut(&thread_id).ok_or("open the chat first")?;
        if t.cancel.is_some() {
            return Err("wait for the chat to finish first".to_owned());
        }
        t.turns_done += 1;
        (t.agent.clone(), format!("t{}", t.turns_done))
    };
    let c = c.clone();
    let item = format!("{turn_id}-compact");
    let started = now_secs();
    emit(&c.sink, c.id, "turn/started", json!({"threadId": thread_id, "turn": {"id": turn_id, "status": "inProgress", "items": [], "startedAt": started}}));
    emit(&c.sink, c.id, "item/started", json!({"threadId": thread_id, "turnId": turn_id, "item": {"id": item, "type": "contextCompaction"}}));
    tokio::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        let result = agent.lock().await.compact(&tx).await;
        let (status, error) = match result {
            Ok(_) => ("completed", Value::Null),
            Err(e) => ("failed", json!({"message": error_chain(&e)})),
        };
        emit(&c.sink, c.id, "item/completed", json!({"threadId": thread_id, "turnId": turn_id, "item": {"id": item, "type": "contextCompaction", "status": "completed"}}));
        emit(&c.sink, c.id, "turn/completed", json!({"threadId": thread_id, "turn": {"id": turn_id, "status": status, "items": [], "error": error, "startedAt": started, "completedAt": now_secs()}}));
    });
    Ok(json!({}))
}

/// Undoes the last `turnsBack` turns: files go back and the conversation is
/// cut. Returns the chat as it is now, and what was restored.
async fn rewind(c: &Arc<Connection>, params: &Value) -> Result<Value, String> {
    let id = str_param(params, "threadId")?.to_owned();
    let back = params.get("turnsBack").and_then(Value::as_u64).filter(|n| *n > 0).ok_or("missing `turnsBack`")? as usize;
    let agent = {
        let threads = c.threads.lock().await;
        let t = threads.get(&id).ok_or("open the chat first")?;
        if t.cancel.is_some() {
            return Err("stop the chat before rewinding".to_owned());
        }
        t.agent.clone()
    };
    let (report, mode) = {
        let mut a = agent.lock().await;
        let undoable = a.list_checkpoints().len();
        if back > undoable {
            return Err(if undoable == 0 {
                "nothing in this chat can be rewound (its changes were made before undo history was kept)".to_owned()
            } else {
                format!("only the last {undoable} request(s) of this chat can be rewound")
            });
        }
        let (tx, _rx) = mpsc::unbounded_channel();
        let report = a.rewind(undoable - back + 1, &tx).ok_or("nothing to rewind")?;
        (report, a.mode())
    };
    let loaded = c.store.load(&id).map_err(|e| error_chain(&e))?;
    let name = load_meta(&c.home).names.get(&id).cloned();
    let thread = thread_json(&id, &loaded.meta.cwd, name.as_ref(), "", history_turns(&loaded.messages), mode);
    Ok(json!({
        "thread": thread,
        "restored": report.restored, "deleted": report.deleted,
        "failed": report.failed.iter().map(|(p, why)| json!({"path": p, "reason": why})).collect::<Vec<_>>(),
        "conversationRestored": report.conversation_restored,
    }))
}

/// Turns agent events into the page's notifications.
struct EventMapper {
    sink: Sink,
    connection: u64,
    thread: String,
    turn: String,
    usage: Arc<StdMutex<Usage>>,
    window: u64,
    /// Current text and reasoning items; a new one starts after each tool call.
    text_item: Option<String>,
    reasoning_item: Option<String>,
    counter: u64,
    /// Started tool items not yet finished, with their item JSON.
    open: HashMap<String, Value>,
}

impl EventMapper {
    fn new(sink: &Sink, connection: u64, thread: &str, turn: &str, usage: Arc<StdMutex<Usage>>, window: u64) -> Self {
        Self {
            sink: sink.clone(),
            connection,
            thread: thread.to_owned(),
            turn: turn.to_owned(),
            usage,
            window,
            text_item: None,
            reasoning_item: None,
            counter: 0,
            open: HashMap::new(),
        }
    }

    fn send(&self, method: &str, mut params: Value) {
        params["threadId"] = json!(self.thread);
        params["turnId"] = json!(self.turn);
        emit(&self.sink, self.connection, method, params);
    }

    fn next_id(&mut self, prefix: &str) -> String {
        self.counter += 1;
        format!("{}-{prefix}{}", self.turn, self.counter)
    }

    fn break_text(&mut self) {
        self.text_item = None;
        self.reasoning_item = None;
    }

    fn on(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta { text } => {
                let id = match &self.text_item {
                    Some(id) => id.clone(),
                    None => {
                        let id = self.next_id("m");
                        self.text_item = Some(id.clone());
                        id
                    }
                };
                self.send("item/agentMessage/delta", json!({"itemId": id, "delta": text}));
            }
            AgentEvent::ThinkingDelta { text } => {
                let id = match &self.reasoning_item {
                    Some(id) => id.clone(),
                    None => {
                        let id = self.next_id("r");
                        self.reasoning_item = Some(id.clone());
                        id
                    }
                };
                self.send("item/reasoning/summaryTextDelta", json!({"itemId": id, "summaryIndex": 0, "delta": text}));
            }
            AgentEvent::ToolInputDelta { .. } => {}
            AgentEvent::ToolCallStarted { id, name, summary } => {
                self.break_text();
                let input = json!({"command": summary, "path": summary.split(" (").next().unwrap_or(&summary), "query": summary, "url": summary});
                let mut item = tool_item(&id, &name, &input, None);
                if item["type"] == "dynamicToolCall" {
                    item["tool"] = json!(format!("{name} {summary}").trim().to_owned());
                }
                if item["type"] == "fileChange" {
                    item["changes"][0]["diff"] = json!("");
                }
                item["status"] = json!("inProgress");
                self.open.insert(id, item.clone());
                self.send("item/started", json!({"item": item}));
            }
            AgentEvent::ToolOutputDelta { id, text } => {
                self.send("item/commandExecution/outputDelta", json!({"itemId": id, "delta": text}));
            }
            AgentEvent::ToolCallFinished { id, is_error, preview, .. } => {
                if let Some(mut item) = self.open.remove(&id) {
                    item["status"] = json!(if is_error { "failed" } else { "completed" });
                    if item["type"] == "commandExecution" {
                        if let Some(code) = preview.strip_prefix("exit code: ").and_then(|c| c.trim().parse::<i64>().ok()) {
                            item["exitCode"] = json!(code);
                        }
                        // The output already streamed in; don't replace it.
                        if let Some(o) = item.as_object_mut() {
                            o.remove("aggregatedOutput");
                        }
                    }
                    if is_error {
                        item["error"] = json!({"message": preview});
                    }
                    self.send("item/completed", json!({"item": item}));
                }
            }
            AgentEvent::ToolCallDenied { id, reason, .. } => {
                if let Some(mut item) = self.open.remove(&id) {
                    item["status"] = json!("declined");
                    item["error"] = json!({"message": reason});
                    self.send("item/completed", json!({"item": item}));
                }
            }
            AgentEvent::StepUsage { usage } => {
                self.break_text();
                let total = {
                    let mut t = self.usage.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    t.add(&usage);
                    *t
                };
                let b = |u: &Usage| {
                    let input = u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens;
                    json!({"totalTokens": input + u.output_tokens, "inputTokens": input, "cachedInputTokens": u.cache_read_input_tokens, "outputTokens": u.output_tokens, "reasoningOutputTokens": 0})
                };
                self.send("thread/tokenUsage/updated", json!({"tokenUsage": {"total": b(&total), "last": b(&usage), "modelContextWindow": self.window}}));
            }
            AgentEvent::TodosUpdated { items } => {
                let plan: Vec<Value> = items
                    .iter()
                    .map(|t| {
                        let status = match t.status {
                            TodoStatus::Completed => "completed",
                            TodoStatus::InProgress => "inProgress",
                            TodoStatus::Pending => "pending",
                        };
                        json!({"step": t.content, "status": status})
                    })
                    .collect();
                self.send("turn/plan/updated", json!({"plan": plan}));
            }
            AgentEvent::ContextCompacted { .. } => {
                let id = self.next_id("c");
                self.send("item/started", json!({"item": {"id": id, "type": "contextCompaction"}}));
                self.send("item/completed", json!({"item": {"id": id, "type": "contextCompaction", "status": "completed"}}));
            }
            AgentEvent::SubagentEvent { task_id, event } => match *event {
                AgentEvent::ToolCallStarted { id, name, summary } => {
                    let item = json!({"id": format!("{task_id}:{id}"), "type": "dynamicToolCall", "tool": format!("↳ {name} {summary}"), "status": "inProgress"});
                    self.open.insert(format!("{task_id}:{id}"), item.clone());
                    self.send("item/started", json!({"item": item}));
                }
                AgentEvent::ToolCallFinished { id, is_error, .. } => {
                    self.on(AgentEvent::ToolCallFinished {
                        id: format!("{task_id}:{id}"),
                        name: String::new(),
                        is_error,
                        preview: String::new(),
                        duration_ms: 0,
                    });
                }
                AgentEvent::ToolCallDenied { id, reason, .. } => {
                    self.on(AgentEvent::ToolCallDenied { id: format!("{task_id}:{id}"), name: String::new(), reason });
                }
                _ => {}
            },
            AgentEvent::ContextPruned { .. } | AgentEvent::Warning { .. } => {}
        }
    }

    /// Anything still open when the turn ends was cut short.
    fn finish_open_items(&mut self) {
        for (_, mut item) in std::mem::take(&mut self.open) {
            item["status"] = json!("interrupted");
            self.send("item/completed", json!({"item": item}));
        }
    }
}

fn mcp_status(mcp: &McpManager) -> Value {
    let mut data: Vec<Value> = mcp
        .servers
        .iter()
        .map(|s| {
            let tools: serde_json::Map<String, Value> = s.tools.iter().map(|t| (t.clone(), json!({}))).collect();
            json!({"name": s.name, "runtimeStatus": "connected", "authStatus": "unsupported", "tools": tools})
        })
        .collect();
    data.extend(mcp.failures.iter().map(|(name, reason)| {
        json!({"name": name, "runtimeStatus": "failed", "authStatus": "unsupported", "tools": {}, "toolsError": reason})
    }));
    json!({"data": data, "nextCursor": null})
}

#[cfg(test)]
mod protocol_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_sandbox_is_whatever_the_company_says_and_off_when_it_says_nothing() {
        let company = |mode: &str| ant_core::company::ClientConfig { sandbox: mode.to_owned(), ..Default::default() };
        let dir = tempfile::tempdir().unwrap();
        for said in ["", "off", "OFF"] {
            let config = sandbox_for(&company(said), dir.path(), &[], dir.path()).await.unwrap();
            assert!(!config.is_on(), "{said:?}: an older queen, or one that asks for none, leaves the shell as it is");
        }
        // Nothing was prepared or written for "off".
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn saved_history_becomes_turns_with_items() {
        let messages = vec![
            Message::user_text("fix add"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking { thinking: "look first".into(), signature: String::new() },
                    ContentBlock::ToolUse { id: "c1".into(), name: "shell".into(), input: json!({"command": "cargo test"}) },
                    ContentBlock::ToolUse { id: "c2".into(), name: "edit_file".into(), input: json!({"path": "a.rs", "old_string": "a - b", "new_string": "a + b"}) },
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "exit code: 1\nfailed".into(), is_error: false, attachments: vec![] },
                    ContentBlock::ToolResult { tool_use_id: "c2".into(), content: "ok".into(), is_error: false, attachments: vec![] },
                ],
            },
            Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: "Fixed.".into() }] },
            Message::user_text("thanks\n\n[ant] Files the user mentioned:\n<file>...</file>"),
        ];
        let turns = history_turns(&messages);
        let turns = turns.as_array().unwrap();
        assert_eq!(turns.len(), 2);
        let items = turns[0]["items"].as_array().unwrap();
        let kinds: Vec<_> = items.iter().map(|i| i["type"].as_str().unwrap()).collect();
        assert_eq!(kinds, ["userMessage", "reasoning", "commandExecution", "fileChange", "agentMessage"]);
        assert_eq!(items[2]["exitCode"], 1);
        assert_eq!(items[3]["changes"][0]["diff"], "-a - b\n+a + b");
        assert_eq!(turns[1]["items"][0]["content"][0]["text"], "thanks", "attached file text is not shown again");
    }

    #[test]
    fn a_compaction_summary_is_not_shown_as_a_prompt() {
        let messages = vec![
            Message::user_text("[ant] The earlier part of this conversation was replaced by this summary to save context.\n\n<summary>x</summary>"),
            Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: COMPACTION_ACK.into() }] },
            Message::user_text("next question\n\nAttached file: a.txt\n\nhello"),
        ];
        let turns = history_turns(&messages);
        let first = &turns[0]["items"];
        assert_eq!(first[0]["type"], "contextCompaction");
        assert!(first.as_array().unwrap().iter().all(|i| i["type"] != "userMessage"));
        assert_eq!(first.as_array().unwrap().len(), 1, "the acknowledgement is not shown");
        assert_eq!(turns[1]["items"][0]["content"][0]["text"], "next question");
        assert_eq!(turns[1]["items"][0]["content"][1]["text"], "Attached file: a.txt\n\nhello");
    }

    #[test]
    fn page_input_becomes_content_blocks() {
        let content = parse_input(&json!({"input": [
            {"type": "text", "text": "what is this"},
            {"type": "text", "text": "Attached file: a.txt\n\nhi"},
            {"type": "image", "url": "data:image/png;base64,AAA="},
        ]}))
        .unwrap();
        assert!(matches!(&content[0], ContentBlock::Text { text } if text == "what is this\n\nAttached file: a.txt\n\nhi"));
        assert!(matches!(&content[1], ContentBlock::Image { source } if source.media_type == "image/png" && source.data == "AAA="));
        assert!(parse_input(&json!({"input": [{"type": "image", "url": "https://x/y.png"}]})).is_err());
    }
}
