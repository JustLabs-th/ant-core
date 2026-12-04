use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Duration,
};

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, path::BaseDirectory};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::{Mutex as AsyncMutex, oneshot},
};

use ant_core::company;

use crate::codex_gateway::{CompanyGateway, LOCAL_KEY, PROVIDER};
use crate::codex_policy::{self, CodexPolicy};
use crate::{codex_requests, home, skills};

type Reply = oneshot::Sender<Result<Value, String>>;

#[derive(Default)]
pub struct Codex {
    connection: AsyncMutex<Option<Arc<Connection>>>,
}

struct Connection {
    id: u64,
    next: AtomicU64,
    closed: AtomicBool,
    child: AsyncMutex<Child>,
    stdin: AsyncMutex<ChildStdin>,
    replies: Mutex<HashMap<u64, Reply>>,
    approvals: Mutex<HashMap<String, Value>>,
    info: Mutex<Value>,
    gateway: Mutex<Option<CompanyGateway>>,
    /// The company's settings this session was started with; none for a separately configured Codex home.
    policy: Option<CodexPolicy>,
}

static CONNECTIONS: AtomicU64 = AtomicU64::new(1000);

/// The folder Codex keeps its sessions and `AGENTS.md` in: the one a developer names in `ANT_CODEX_HOME` (with its
/// own provider in its `config.toml`), else `codex-company` in Ant's home, used with the company sign-in.
fn configured_home(ant_home: &Path, codex_home: Option<&std::ffi::OsStr>) -> (PathBuf, bool) {
    match codex_home.filter(|path| !path.is_empty()) {
        Some(path) => (PathBuf::from(path), false),
        None => (ant_home.join("codex-company"), true),
    }
}

/// Codex's home, and whether it runs through the company sign-in.
pub fn codex_home() -> Result<(PathBuf, bool), String> {
    Ok(configured_home(&home::ant_home()?, std::env::var_os("ANT_CODEX_HOME").as_deref()))
}

/// Whether Codex runs through the company sign-in (the usual case) rather than a developer's own Codex home.
pub fn company_sso() -> bool {
    std::env::var_os("ANT_CODEX_HOME").is_none_or(|path| path.is_empty())
}

impl Codex {
    pub async fn connect(&self, app: AppHandle) -> Result<Value, String> {
        let mut slot = self.connection.lock().await;
        if let Some(connection) = slot
            .as_ref()
            .filter(|connection| !connection.closed.load(Ordering::Acquire))
        {
            return Ok(connection.info.lock().unwrap().clone());
        }
        let ant_home = home::ant_home()?;
        let (home, company) = codex_home()?;
        let (gateway, policy) = if company {
            let gateway = CompanyGateway::start(ant_home.clone()).await?;
            // Ask queen now for the person's models and the company's settings: the window may not have
            // loaded them yet, and Codex keeps what it is started with.
            company::refresh_models(&ant_home).await?;
            let policy = CodexPolicy::from_company(&company::client_config().unwrap_or_default());
            tokio::fs::create_dir_all(&home)
                .await
                .map_err(|error| error.to_string())?;
            (Some(gateway), Some(policy))
        } else {
            if !home.is_absolute() || !home.join("config.toml").is_file() {
                return Err(
                    "ANT_CODEX_HOME must be an absolute directory containing a Codex config.toml."
                        .into(),
                );
            }
            (None, None)
        };
        let binary = std::env::var_os("ANT_CODEX_BIN")
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                app.path()
                    .resolve(
                        format!("codex/bin/codex{}", std::env::consts::EXE_SUFFIX),
                        BaseDirectory::Resource,
                    )
                    .ok()
                    .filter(|path| path.is_file())
                    .unwrap_or_else(|| "codex".into())
            });
        let mut command = Command::new(&binary);
        command
            .args(["app-server", "--stdio"])
            .env("CODEX_HOME", &home)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let (Some(gateway), Some(policy)) = (gateway.as_ref(), policy.as_ref()) {
            let model = company::models()
                .1
                .ok_or("Your company account has no allowed model.")?;
            let catalog = company_model_catalog(&app, &home).await?;
            command.env(LOCAL_KEY, &gateway.key);
            command.args(policy.args());
            let launch = [
                ("model".to_owned(), json!(model)),
                ("model_catalog_json".to_owned(), json!(catalog)),
                // Codex's bundled skills (image generation, OpenAI docs, installing skills) need OpenAI's service;
                // listing them costs every request about 2k tokens. The person's own skills stay.
                ("skills.bundled.enabled".to_owned(), json!(false)),
                // Codex lets the model ask the person a question only in plan mode unless this is on; the window
                // shows the question as a card in every chat.
                ("features.default_mode_request_user_input".to_owned(), json!(true)),
            ];
            for (key, value) in launch.into_iter().chain(gateway.codex_overrides()) {
                command.arg("-c").arg(format!("{key}={value}"));
            }
        }
        #[cfg(windows)]
        command.creation_flags(0x08000000); // CREATE_NO_WINDOW
        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not start Codex app-server: {error}"))?;
        let stdout = child.stdout.take().ok_or("Codex stdout is unavailable")?;
        let stdin = child.stdin.take().ok_or("Codex stdin is unavailable")?;
        let connection = Arc::new(Connection {
            id: CONNECTIONS.fetch_add(1, Ordering::Relaxed),
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            child: AsyncMutex::new(child),
            stdin: AsyncMutex::new(stdin),
            replies: Mutex::new(HashMap::new()),
            approvals: Mutex::new(HashMap::new()),
            info: Mutex::new(Value::Null),
            gateway: Mutex::new(gateway),
            policy,
        });
        let reader = connection.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                if let Ok(message) = serde_json::from_str::<Value>(&line) {
                    reader.receive(&app, message).await;
                }
            }
            reader.close();
            let _ = app.emit("codex-disconnected", json!({"connectionId": reader.id}));
        });
        let handshake =
            async {
                let init = connection.request("initialize", json!({
                "clientInfo": {"name": "ant-drones", "version": env!("CARGO_PKG_VERSION")}
            })).await?;
                connection.write(&json!({"method": "initialized"})).await?;
                // Skills made with the Ant engine stay where they are; Codex looks there too.
                let old_skills = ant_home.join(skills::OLD_ROOT);
                if old_skills.is_dir() {
                    connection.request("skills/extraRoots/set", json!({"extraRoots": [old_skills]})).await?;
                }
                Ok::<_, String>(init)
            }
            .await;
        let init = match handshake {
            Ok(init) => init,
            Err(error) => {
                connection.stop().await;
                return Err(error);
            }
        };
        let info = json!({
            "connectionId": connection.id,
            "engine": "codex",
            "binary": binary,
            "cwd": std::env::current_dir().ok(),
            "server": {"userAgent": init["userAgent"]}
        });
        *connection.info.lock().unwrap() = info.clone();
        *slot = Some(connection);
        Ok(info)
    }

    async fn active(&self) -> Result<Arc<Connection>, String> {
        self.connection
            .lock()
            .await
            .as_ref()
            .filter(|connection| !connection.closed.load(Ordering::Acquire))
            .cloned()
            .ok_or_else(|| "Codex app-server is disconnected.".into())
    }

    pub async fn disconnect(&self) {
        if let Some(connection) = self.connection.lock().await.take() {
            connection.stop().await;
        }
    }

    /// The requests waiting on the person, as the window's cards.
    pub async fn pending(&self) -> Result<Value, String> {
        let connection = self.active().await?;
        let cards: Vec<Value> = connection
            .approvals
            .lock()
            .unwrap()
            .values()
            .filter_map(|message| {
                let kind = codex_requests::Kind::of(message["method"].as_str()?)?;
                Some(codex_requests::card(kind, message))
            })
            .collect();
        Ok(json!(cards))
    }

    /// The person's answer to a request: `decision` is `accept`, `acceptForSession` or `decline`, and `answer` the
    /// text given to a question.
    pub async fn respond(&self, id: Value, decision: &str, answer: Option<&str>) -> Result<(), String> {
        let connection = self.active().await?;
        let key = id.to_string();
        let message = connection
            .approvals
            .lock()
            .unwrap()
            .get(&key)
            .cloned()
            .ok_or("Codex no longer has that request.")?;
        let kind = message["method"]
            .as_str()
            .and_then(codex_requests::Kind::of)
            .ok_or("Codex no longer has that request.")?;
        let result = codex_requests::reply(kind, &message, decision, answer)?;
        connection.write(&json!({"id": id, "result": result})).await?;
        connection.approvals.lock().unwrap().remove(&key);
        Ok(())
    }

    pub async fn request(&self, method: &str, mut params: Value) -> Result<Value, String> {
        if company_sso() {
            match method {
                "account/read" => return Ok(json!({"account": {"type": "company"}})),
                "model/list" => {
                    let (models, default) = company::models();
                    let data: Vec<_> = models.iter().map(|model| json!({
                        "id": model, "model": model, "displayName": model, "provider": PROVIDER,
                        "isDefault": default.as_deref() == Some(model.as_str()),
                        "defaultReasoningEffort": "medium", "supportedReasoningEfforts": [],
                    })).collect();
                    return Ok(json!({"data": data, "nextCursor": null}));
                }
                _ => {}
            }
        }
        if method == "thread/rewind" {
            return Err("Rewind is unavailable in Codex sessions.".into());
        }
        let connection = self.active().await?;
        if method == "command/list" {
            // The window's `/` list: the skills Codex finds for this folder.
            let cwds: Vec<&str> = params["cwd"].as_str().into_iter().collect();
            let listed = connection.request("skills/list", json!({"cwds": cwds})).await?;
            return Ok(skill_commands(&listed));
        }
        codex_policy::without_overrides(method, &mut params);
        if let Some(policy) = connection.policy.as_ref() {
            policy.apply(method, &mut params);
        }
        connection.request(method, params).await
    }

    /// The connected Codex's user agent, which names its version.
    pub async fn version(&self) -> Option<String> {
        let connection = self.active().await.ok()?;
        let info = connection.info.lock().unwrap();
        info["server"]["userAgent"].as_str().map(str::to_owned)
    }

    pub async fn changes(&self, thread_id: String) -> Result<Value, String> {
        let thread = self
            .request(
                "thread/read",
                json!({"threadId": thread_id, "includeTurns": true}),
            )
            .await?;
        Ok(crate::codex_changes::from_thread(&thread["thread"]))
    }
}

/// Codex's `skills/list` answer as the window's `/` commands: each enabled skill, with the SKILL.md a turn sends
/// as a skill input when the person picks it.
fn skill_commands(listed: &Value) -> Value {
    let mut seen = std::collections::BTreeSet::new();
    let data: Vec<Value> = listed["data"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|entry| entry["skills"].as_array().into_iter().flatten())
        .filter(|skill| skill["enabled"] != false)
        .filter(|skill| skill["name"].as_str().is_some_and(|name| seen.insert(name.to_owned())))
        .map(|skill| json!({"name": skill["name"], "description": skill["description"], "kind": "skill", "path": skill["path"]}))
        .collect();
    json!({"data": data})
}

async fn company_model_catalog(app: &AppHandle, home: &Path) -> Result<PathBuf, String> {
    let template = app
        .path()
        .resolve("codex/models.json", BaseDirectory::Resource)
        .map_err(|error| error.to_string())?;
    let raw = tokio::fs::read(template)
        .await
        .map_err(|error| format!("Could not read the bundled Codex model catalog: {error}"))?;
    let source: Value = serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
    let models: Vec<_> = company::models()
        .0
        .into_iter()
        .map(|name| {
            let info = company::model_info(&name);
            (name, info)
        })
        .collect();
    let catalog = crate::codex_models::queen_catalog(&source, &models)?;
    let path = home.join("queen-models.json");
    tokio::fs::write(&path, catalog.to_string())
        .await
        .map_err(|error| format!("Could not write the Queen model catalog: {error}"))?;
    Ok(path)
}

impl Connection {
    async fn write(&self, message: &Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(message).map_err(|error| error.to_string())?;
        line.push(b'\n');
        self.stdin
            .lock()
            .await
            .write_all(&line)
            .await
            .map_err(|error| format!("Could not send a message to Codex: {error}"))
    }

    async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = oneshot::channel();
        self.replies.lock().unwrap().insert(id, send);
        let result = match self
            .write(&json!({"id": id, "method": method, "params": params}))
            .await
        {
            Ok(()) => match tokio::time::timeout(Duration::from_secs(30), receive).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(_)) => Err("Codex app-server disconnected.".into()),
                Err(_) => Err(format!("Codex did not answer {method} within 30 seconds.")),
            },
            Err(error) => Err(error),
        };
        self.replies.lock().unwrap().remove(&id);
        result
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        self.replies.lock().unwrap().clear();
        self.approvals.lock().unwrap().clear();
        self.gateway.lock().unwrap().take();
    }

    async fn stop(&self) {
        self.close();
        let _ = self.child.lock().await.kill().await;
    }

    async fn receive(&self, app: &AppHandle, message: Value) {
        let id = &message["id"];
        let method = message["method"].as_str();
        match (method, id.is_null()) {
            (None, false) => {
                if let Some(reply) = id
                    .as_u64()
                    .and_then(|id| self.replies.lock().unwrap().remove(&id))
                {
                    let result = if let Some(error) =
                        message.pointer("/error/message").and_then(Value::as_str)
                    {
                        Err(error.to_owned())
                    } else {
                        Ok(message["result"].clone())
                    };
                    let _ = reply.send(result);
                }
            }
            (Some(method), false) => match codex_requests::Kind::of(method) {
                Some(kind) => {
                    let card = codex_requests::card(kind, &message);
                    self.approvals
                        .lock()
                        .unwrap()
                        .insert(id.to_string(), message.clone());
                    let _ = app.emit(
                        "codex-approval",
                        json!({"connectionId": self.id, "message": card}),
                    );
                }
                None => {
                    let _ = self.write(&json!({"id": id, "error": {"code": -32601, "message": "Unsupported Ant Drones request"}})).await;
                }
            },
            (Some(method), true) => {
                if method == "serverRequest/resolved" {
                    self.approvals
                        .lock()
                        .unwrap()
                        .remove(&message["params"]["requestId"].to_string());
                }
                let _ = app.emit(
                    "codex-event",
                    json!({"connectionId": self.id, "message": message}),
                );
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsStr;

    #[test]
    fn codex_uses_the_company_sign_in_unless_a_codex_home_is_named() {
        let ant = Path::new(r"C:\Users\me\.ant");
        assert_eq!(configured_home(ant, None), (ant.join("codex-company"), true));
        assert_eq!(configured_home(ant, Some(OsStr::new(""))), (ant.join("codex-company"), true));
        assert_eq!(configured_home(ant, Some(OsStr::new(r"C:\codex-home"))), (PathBuf::from(r"C:\codex-home"), false));
    }

    #[test]
    fn the_slash_list_is_each_enabled_skill_once_with_its_file() {
        let listed = json!({"data": [{"cwd": "C:/work", "errors": [], "skills": [
            {"name": "release", "description": "Ship it", "path": "C:/work/.agents/skills/release/SKILL.md", "enabled": true, "scope": "repo"},
            {"name": "old", "description": "Off", "path": "C:/x/SKILL.md", "enabled": false, "scope": "user"},
            {"name": "release", "description": "Same name again", "path": "C:/y/SKILL.md", "enabled": true, "scope": "user"}
        ]}]});
        assert_eq!(
            skill_commands(&listed),
            json!({"data": [{"name": "release", "description": "Ship it", "kind": "skill", "path": "C:/work/.agents/skills/release/SKILL.md"}]})
        );
        assert_eq!(skill_commands(&json!({})), json!({"data": []}));
    }
}
