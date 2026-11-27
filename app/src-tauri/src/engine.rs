//! The engine behind the UI: ant-core, spoken to through the same small
//! JSON-RPC vocabulary the page was written for (`thread/start`,
//! `turn/start`, `item/agentMessage/delta`, ...). Requests arrive through
//! the `codex_request` command; notifications go out as `codex-event`,
//! approval requests as `codex-approval`.
//!
//! A thread is an ant session: its id is the session id, its history is
//! the session file, and resuming one loads it like `ant -c` does.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};

use ant_core::trust;
use ant_core::{
    Agent, AgentConfig, AgentEvent, ApiProvider, PermissionMode, ContentBlock, ContextLimits, Hooks, McpManager, MediaSettings,
    MediaSource, MediaSupport, Message, ModelClient, PROJECT_FILE, PermissionDecision, PermissionHandler,
    PermissionRequest, Question, Role, SessionStore, SkillLibrary, TodoStatus, ToolContext, ToolRegistry, Usage,
    error_chain, load_context_files, load_custom, load_settings_files, skill_prompt,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::{Mutex, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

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

/// Folder of each open chat, for the "Changes" panel.
static THREAD_DIRS: StdMutex<Option<HashMap<String, PathBuf>>> = StdMutex::new(None);

pub fn thread_dir(thread_id: &str) -> Option<PathBuf> {
    THREAD_DIRS.lock().ok()?.as_ref()?.get(thread_id).cloned()
}

fn remember_dir(thread_id: &str, dir: &Path) {
    if let Ok(mut g) = THREAD_DIRS.lock() {
        g.get_or_insert_with(HashMap::new).insert(thread_id.to_owned(), dir.to_owned());
    }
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
}

struct Connection {
    id: u64,
    home: PathBuf,
    store: SessionStore,
    /// The user's own MCP servers and, in the Enterprise build, the company's connectors. Replaced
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

#[derive(Default)]
pub struct Bridge {
    connection: Mutex<Option<Arc<Connection>>>,
    generation: AtomicU64,
    pending: Pending,
    next_request: Arc<AtomicU64>,
}

fn emit(app: &AppHandle, connection: u64, method: &str, params: Value) {
    let _ = app.emit("codex-event", json!({"connectionId": connection, "message": {"method": method, "params": params}}));
}

fn now_secs() -> f64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0.0, |d| d.as_secs_f64())
}

// ---- permissions: approvals shown in the page ----

struct UiPermissions {
    app: AppHandle,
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
        let _ = self.app.emit("codex-approval", json!({"connectionId": self.connection, "message": message}));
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
        let _ = self.app.emit("codex-approval", json!({"connectionId": self.connection, "message": message}));
        // A closed page counts as skipping the question.
        rx.await.ok().flatten()
    }
}

// ---- connect ----

#[tauri::command]
pub async fn codex_connect(bridge: State<'_, Bridge>) -> Result<Value, String> {
    let mut guard = bridge.connection.lock().await;
    if let Some(c) = guard.as_ref() {
        return Ok(info(c));
    }
    let home = ant_home()?;
    // Housekeeping: scratch folders of sessions unused for a week.
    let scratch_root = home.join("scratch");
    tauri::async_runtime::spawn_blocking(move || ant_core::scratch::clean_old(&scratch_root));
    let settings = load_settings_files(Some(&home.join("settings.json")), &[])
        .map_err(|e| format!("~/.ant/settings.json: {}", error_chain(&e)))?;
    // Fail early with a readable message if the API is not set up. The Enterprise build has no API
    // setup; its gateway key comes from the company sign-in, checked when a session starts.
    if !crate::company::enabled() { ant_core::default_client(&settings).map(|_| ()).map_err(|e| match e {
        ant_core::LlmError::MissingApiKey | ant_core::LlmError::MissingBaseUrl => {
            format!("{} — open Settings › Model & API to set it up", error_chain(&e))
        }
        other => error_chain(&other),
    })?; }
    // The user's own MCP servers and the company's connectors; a project's start per folder once
    // approved (see build_agent).
    let mcp = connect_mcp(&settings.mcp_servers, &home).await;
    let id = bridge.generation.fetch_add(1, Ordering::Relaxed) + 1;
    let c = Arc::new(Connection {
        id,
        store: SessionStore::new(home.join("sessions")),
        home,
        mcp: StdMutex::new(Arc::new(mcp)),
        project_mcp: Mutex::new(HashMap::new()),
        threads: Mutex::new(HashMap::new()),
    });
    let out = info(&c);
    *guard = Some(c);
    Ok(out)
}

async fn connect_mcp(servers: &std::collections::BTreeMap<String, ant_core::McpServerConfig>, home: &Path) -> McpManager {
    let mut m = if servers.is_empty() { McpManager::default() } else { McpManager::connect(servers, home).await };
    crate::company::add_mcp(&mut m, home).await;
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
        use crate::company::{MCP_SERVER, add_mcp, current, enabled};
        if !enabled() || current(&self.home).is_none() {
            return;
        }
        let mut fresh = McpManager::default();
        let asked = tokio::time::timeout(std::time::Duration::from_secs(8), add_mcp(&mut fresh, &self.home)).await;
        if asked.is_err() || (!fresh.is_connected(MCP_SERVER) && self.mcp().is_connected(MCP_SERVER)) {
            return;
        }
        let merged = self.mcp().with_server_from(MCP_SERVER, &fresh);
        *self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(merged);
    }

    /// Connects the MCP servers again: after settings.json changed, after signing in, or after the
    /// person connected an account to a company connector (which changes the tools it offers).
    async fn reload_mcp(&self) -> Result<(), String> {
        let settings = load_settings_files(Some(&self.home.join("settings.json")), &[])
            .map_err(|e| format!("~/.ant/settings.json: {}", error_chain(&e)))?;
        let m = connect_mcp(&settings.mcp_servers, &self.home).await;
        *self.mcp.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Arc::new(m);
        Ok(())
    }
}

fn info(c: &Connection) -> Value {
    // No folder: the page never adds a project by itself.
    json!({"connectionId": c.id, "binary": "ant-core", "cwd": "", "server": {"userAgent": concat!("ant/", env!("CARGO_PKG_VERSION"))}})
}

pub async fn disconnect(bridge: &Bridge) {
    let old = bridge.connection.lock().await.take();
    if let Some(c) = old {
        for t in c.threads.lock().await.values() {
            if let Some(cancel) = &t.cancel {
                cancel.cancel();
            }
        }
    }
    if let Ok(mut p) = bridge.pending.lock() {
        for (_, (_, reply)) in p.drain() {
            reply.cancel();
        }
    }
}

#[tauri::command]
pub async fn codex_disconnect(bridge: State<'_, Bridge>) -> Result<(), String> {
    disconnect(&bridge).await;
    Ok(())
}

#[tauri::command]
pub async fn codex_pending(bridge: State<'_, Bridge>) -> Result<Value, String> {
    let p = bridge.pending.lock().map_err(|e| e.to_string())?;
    Ok(Value::Array(p.values().map(|(m, _)| m.clone()).collect()))
}

#[tauri::command]
pub async fn codex_respond(
    app: AppHandle,
    bridge: State<'_, Bridge>,
    id: Value,
    decision: String,
    answer: Option<String>,
) -> Result<(), String> {
    let key = id.as_u64().ok_or("unknown approval")?;
    let entry = bridge.pending.lock().map_err(|e| e.to_string())?.remove(&key);
    let (message, reply) = entry.ok_or("This request has expired")?;
    match reply {
        Reply::Decision(tx) => {
            let _ = tx.send(match decision.as_str() {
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
    let c = bridge.connection.lock().await.clone();
    if let Some(c) = c {
        let p = &message["params"];
        emit(&app, c.id, "serverRequest/resolved", json!({"threadId": p["threadId"], "turnId": p["turnId"], "requestId": key}));
    }
    Ok(())
}

#[tauri::command]
pub async fn engine_version() -> Result<String, String> {
    Ok(format!("ant {}", env!("CARGO_PKG_VERSION")))
}

// ---- requests ----

#[tauri::command]
pub async fn codex_request(app: AppHandle, bridge: State<'_, Bridge>, method: String, params: Value) -> Result<Value, String> {
    let c = bridge.connection.lock().await.clone().ok_or("ant is not connected")?;
    match method.as_str() {
        "account/read" => account(&c),
        "model/list" => models(&c),
        "thread/list" => list_threads(&c, &params),
        "thread/start" => start_thread(&app, &bridge, &c, &params).await,
        "thread/resume" | "thread/read" => resume_thread(&app, &bridge, &c, &params).await,
        "turn/start" => start_turn(&app, &c, &params).await,
        "command/list" => list_commands(&c, &params),
        "project/trust/read" => trust_read(&c, &params),
        "project/trust/set" => trust_set(&c, &params),
        "turn/interrupt" => {
            let id = str_param(&params, "threadId")?;
            if let Some(cancel) = c.threads.lock().await.get(id).and_then(|t| t.cancel.clone()) {
                cancel.cancel();
            }
            Ok(json!({}))
        }
        "thread/compact/start" => compact(&app, &c, &params).await,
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

fn account(c: &Connection) -> Result<Value, String> {
    if crate::company::enabled() {
        return Ok(json!({"account": {"type": "ant-queen"}}));
    }
    let s = load_settings_files(Some(&c.home.join("settings.json")), &[]).map_err(|e| error_chain(&e))?;
    let provider = match s.api.provider {
        ApiProvider::Anthropic => "Anthropic API",
        ApiProvider::Openai => "OpenAI-compatible API",
    };
    let host = s.api.base_url.as_deref().and_then(|u| u.split("://").nth(1)).and_then(|r| r.split('/').next()).unwrap_or("");
    let label = if host.is_empty() { provider.to_owned() } else { format!("{provider} · {host}") };
    Ok(json!({"account": {"type": label}}))
}

/// Joins a provider id and a model id into the id the page uses.
const PROVIDER_SEP: &str = "::";

/// Every model of every registered provider (or the one model of the `api`
/// section). Ids are `provider::model` so a turn can be sent to the right one.
fn models(c: &Connection) -> Result<Value, String> {
    if crate::company::enabled() {
        let (list, default) = crate::company::models();
        let data: Vec<Value> = list
            .iter()
            .map(|m| json!({
                "id": m, "model": m, "displayName": m, "provider": "ant-queen", "isDefault": default.as_deref() == Some(m.as_str()),
                "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [],
            }))
            .collect();
        return Ok(json!({"data": data, "nextCursor": null}));
    }
    let s = load_settings_files(Some(&c.home.join("settings.json")), &[]).map_err(|e| error_chain(&e))?;
    let entry = |id: String, model: &str, provider: &str, default: bool| {
        json!({
            "id": id, "model": model, "displayName": model, "provider": provider, "isDefault": default,
            "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [],
        })
    };
    let Some(active) = s.active_provider() else {
        let model = s.model.unwrap_or_else(|| DEFAULT_MODEL.to_owned());
        return Ok(json!({"data": [entry(model.clone(), &model, "", true)], "nextCursor": null}));
    };
    let default_model = ant_core::default_client(&s).ok().and_then(|d| d.model).or_else(|| active.models.first().cloned());
    let data: Vec<Value> = s
        .providers
        .iter()
        .flat_map(|p| {
            let default_model = default_model.clone();
            p.models.iter().map(move |m| {
                let default = p.id == active.id && default_model.as_deref() == Some(m.as_str());
                entry(format!("{}{PROVIDER_SEP}{m}", p.id), m, p.label(), default)
            })
        })
        .collect();
    Ok(json!({"data": data, "nextCursor": null}))
}

/// Points the agent at the provider and model of a `provider::model` id.
/// A plain id only changes the model.
fn choose_model(c: &Connection, agent: &mut Agent, id: &str) -> Result<(), String> {
    let Some((provider_id, model)) = id.split_once(PROVIDER_SEP) else {
        agent.set_model(id);
        return Ok(());
    };
    let s = load_settings_files(Some(&c.home.join("settings.json")), &[]).map_err(|e| error_chain(&e))?;
    let p = s
        .providers
        .iter()
        .find(|p| p.id == provider_id)
        .ok_or_else(|| format!("the provider `{provider_id}` is no longer in Settings › Model & API"))?;
    let (client, _) = ant_core::provider_client(p).map_err(|e| format!("{}: {}", p.label(), error_chain(&e)))?;
    agent.set_client(client);
    agent.set_model(model);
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
    app: &AppHandle,
    bridge: &Bridge,
    c: &Connection,
    cwd: &Path,
    thread_id: &str,
    turn: Arc<StdMutex<String>>,
    extra_instructions: Option<&str>,
) -> Result<Agent, String> {
    let mut s = settings_for(c, cwd)?;
    // The Enterprise build talks only to the company gateway, with the signed-in person's key.
    let mut person = None;
    // What ant-queen says about the chosen model, and the company's instructions (Enterprise only).
    let mut company_model = crate::company::ModelInfo::default();
    let mut company_instructions = String::new();
    let (client, model): (Arc<dyn ModelClient>, String) = if crate::company::enabled() {
        let company = crate::company::Config::load()?;
        let saved = crate::company::current(&c.home).ok_or("Sign in with your company account to use Ant Code.")?;
        person = Some(saved.profile);
        let model = crate::company::models().1.ok_or("ant-queen gives your account no models; ask the gateway admin for an access policy.")?;
        // The person's own setting wins, then an ANT_COMPANY_CONTEXT override, then what ant-queen says.
        company_model = crate::company::model_info(&model);
        if s.context_window.is_none() {
            s.context_window = company.context_window.or(company_model.context_window);
        }
        if s.max_tokens.is_none() {
            s.max_tokens = company_model.default_max_tokens;
        }
        // A model ant-queen marks as not thinking gets no budget; otherwise the person's, then the alias's.
        if company_model.thinking == Some(false) {
            s.thinking_budget = None;
        } else if s.thinking_budget.is_none() {
            s.thinking_budget = company_model.thinking_budget;
        }
        let rules = crate::company::client_config().unwrap_or_default();
        if s.max_steps.is_none() && rules.max_steps > 0 {
            s.max_steps = Some(rules.max_steps);
        }
        let mode = s.mode.or_else(|| PermissionMode::parse(&rules.default_mode)).unwrap_or_default();
        s.mode = Some(crate::company::allowed_mode(mode));
        // Company deny rules add to the person's own; one ant-queen accepted but this build cannot parse is skipped.
        for raw in &rules.deny_rules {
            match ant_core::policy::Rule::parse(raw) {
                Ok(rule) => s.permissions.deny.push(rule),
                Err(e) => eprintln!("company deny rule skipped: {e}"),
            }
        }
        company_instructions = rules.instructions;
        (crate::company::client(&company, &c.home), model)
    } else {
        let chosen = ant_core::default_client(&s).map_err(|e| error_chain(&e))?;
        (chosen.client, chosen.model.unwrap_or_else(|| DEFAULT_MODEL.to_owned()))
    };
    let files = load_context_files(cwd, Some(&c.home.join(PROJECT_FILE)));
    let mut config = AgentConfig::new(model, cwd).with_project_context(&files);
    if let Some(extra) = extra_instructions.filter(|t| !t.trim().is_empty()) {
        config.system_prompt.push_str(&format!("\n\n# Instructions for this project\n{extra}"));
    }
    if let Some(p) = &person {
        config.system_prompt.push_str(&crate::company::render_profile(p));
    }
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
    let permissions: Arc<dyn PermissionHandler> = Arc::new(UiPermissions {
        app: app.clone(),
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
        ToolContext::new(cwd).with_media(MediaSupport { images, pdf }),
        config,
    );
    // Read before `s.permissions` moves out of `s`.
    let remember_approvals = s.remembers_approvals();
    agent.set_permission_rules(s.permissions);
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
    Ok(agent)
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

async fn start_thread(app: &AppHandle, bridge: &Bridge, c: &Connection, params: &Value) -> Result<Value, String> {
    let cwd = PathBuf::from(str_param(params, "cwd")?);
    if !cwd.is_dir() {
        return Err(format!("{} is not a folder", cwd.display()));
    }
    let model = settings_for(c, &cwd)?.model.unwrap_or_else(|| DEFAULT_MODEL.to_owned());
    let writer = c.store.create(&cwd, &model).map_err(|e| error_chain(&e))?;
    let id = writer.id().to_owned();
    let turn = Arc::new(StdMutex::new(String::new()));
    let instructions = params.get("developerInstructions").and_then(Value::as_str);
    let mut agent = build_agent(app, bridge, c, &cwd, &id, turn.clone(), instructions).await?;
    agent.attach_session(writer);
    let _ = agent.set_checkpoint_dir(c.home.join("checkpoints").join(&id));
    remember_dir(&id, &cwd);
    let mode = agent.mode();
    c.threads.lock().await.insert(
        id.clone(),
        Thread { agent: Arc::new(Mutex::new(agent)), cwd: cwd.clone(), cancel: None, turn, usage: Arc::default(), turns_done: 0 },
    );
    Ok(json!({"thread": thread_json(&id, &cwd, None, "", json!([]), mode)}))
}

async fn resume_thread(app: &AppHandle, bridge: &Bridge, c: &Connection, params: &Value) -> Result<Value, String> {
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
        let mut agent = build_agent(app, bridge, c, &cwd, &id, turn.clone(), None).await?;
        agent.set_history(loaded.messages);
        agent.attach_session(c.store.append_to(&id).map_err(|e| error_chain(&e))?);
        let _ = agent.set_checkpoint_dir(c.home.join("checkpoints").join(&id));
        remember_dir(&id, &cwd);
        threads.insert(
            id.clone(),
            Thread { agent: Arc::new(Mutex::new(agent)), cwd: cwd.clone(), cancel: None, turn, usage: Arc::default(), turns_done: count },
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

async fn start_turn(app: &AppHandle, c: &Arc<Connection>, params: &Value) -> Result<Value, String> {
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
            let mut mode = PermissionMode::parse(mode).ok_or_else(|| format!("unknown mode `{mode}`"))?;
            if crate::company::enabled() {
                mode = crate::company::allowed_mode(mode);
            }
            a.set_mode(mode);
        }
    }
    crate::changes::note_baseline(&thread_id, &cwd);

    let (app, c) = (app.clone(), c.clone());
    let started = now_secs();
    let (tid, uid) = (thread_id.clone(), turn_id.clone());
    emit(&app, c.id, "turn/started", json!({"threadId": tid, "turn": {"id": uid, "status": "inProgress", "items": [], "startedAt": started}}));
    // Images go back with their data so the chat can show them (they are
    // already scaled down to 2048px by the app).
    let shown: Vec<Value> = shown_input
        .as_array()
        .map(|items| {
            items
                .iter()
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let user_item = json!({"id": format!("{uid}-user"), "type": "userMessage", "content": shown});
    emit(&app, c.id, "item/started", json!({"threadId": tid, "turnId": uid, "item": user_item}));
    emit(&app, c.id, "item/completed", json!({"threadId": tid, "turnId": uid, "item": user_item}));
    tauri::async_runtime::spawn(async move {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let window = agent.lock().await.context_usage().window;
        let mut mapper = EventMapper::new(&app, c.id, &thread_id, &turn_id, usage, window);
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
        emit(&app, c.id, "turn/completed", json!({"threadId": thread_id, "turn": {
            "id": turn_id, "status": status, "items": [], "error": error,
            "startedAt": started, "completedAt": ended, "durationMs": ((ended - started) * 1000.0) as u64,
        }}));
    });
    Ok(json!({"turn": {"id": uid, "status": "inProgress", "items": []}}))
}

async fn compact(app: &AppHandle, c: &Arc<Connection>, params: &Value) -> Result<Value, String> {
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
    let (app, c) = (app.clone(), c.clone());
    let item = format!("{turn_id}-compact");
    let started = now_secs();
    emit(&app, c.id, "turn/started", json!({"threadId": thread_id, "turn": {"id": turn_id, "status": "inProgress", "items": [], "startedAt": started}}));
    emit(&app, c.id, "item/started", json!({"threadId": thread_id, "turnId": turn_id, "item": {"id": item, "type": "contextCompaction"}}));
    tauri::async_runtime::spawn(async move {
        let (tx, _rx) = mpsc::unbounded_channel();
        let result = agent.lock().await.compact(&tx).await;
        let (status, error) = match result {
            Ok(_) => ("completed", Value::Null),
            Err(e) => ("failed", json!({"message": error_chain(&e)})),
        };
        emit(&app, c.id, "item/completed", json!({"threadId": thread_id, "turnId": turn_id, "item": {"id": item, "type": "contextCompaction", "status": "completed"}}));
        emit(&app, c.id, "turn/completed", json!({"threadId": thread_id, "turn": {"id": turn_id, "status": status, "items": [], "error": error, "startedAt": started, "completedAt": now_secs()}}));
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
    app: AppHandle,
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
    fn new(app: &AppHandle, connection: u64, thread: &str, turn: &str, usage: Arc<StdMutex<Usage>>, window: u64) -> Self {
        Self {
            app: app.clone(),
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
        emit(&self.app, self.connection, method, params);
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
mod tests {
    use super::*;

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
