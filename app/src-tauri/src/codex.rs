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

/// The engine behind the window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EngineChoice {
    /// The built-in Ant engine.
    Ant,
    /// Bundled Codex through the company sign-in: the default.
    CompanyCodex,
    /// Codex with its own provider, from a Codex home the person configured.
    CodexHome,
}

/// `ANT_CODEX_COMPANY_SSO=0` chooses the Ant engine and `=1` the company's Codex even when `ANT_CODEX_HOME` is set;
/// otherwise a non-empty `ANT_CODEX_HOME` chooses that Codex home, and nothing set chooses the company's Codex.
fn engine_choice(company_sso: Option<&str>, codex_home: Option<&std::ffi::OsStr>) -> EngineChoice {
    match company_sso.map(str::trim) {
        Some("0") => EngineChoice::Ant,
        Some("1") => EngineChoice::CompanyCodex,
        _ if codex_home.is_some_and(|path| !path.is_empty()) => EngineChoice::CodexHome,
        _ => EngineChoice::CompanyCodex,
    }
}

fn current_engine() -> EngineChoice {
    let company_sso = std::env::var("ANT_CODEX_COMPANY_SSO").ok();
    engine_choice(company_sso.as_deref(), std::env::var_os("ANT_CODEX_HOME").as_deref())
}

pub fn company_sso() -> bool {
    current_engine() == EngineChoice::CompanyCodex
}

pub fn enabled() -> bool {
    current_engine() != EngineChoice::Ant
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
        let ant_home = ant_engine::ant_home()?;
        let (home, gateway, policy) = if company_sso() {
            let gateway = CompanyGateway::start(ant_home.clone()).await?;
            // Ask queen now for the person's models and the company's settings: the window may not have
            // loaded them yet, and Codex keeps what it is started with.
            company::refresh_models(&ant_home).await?;
            let policy = CodexPolicy::from_company(&company::client_config().unwrap_or_default())?;
            let home = ant_home.join("codex-company");
            tokio::fs::create_dir_all(&home)
                .await
                .map_err(|error| error.to_string())?;
            (home, Some(gateway), Some(policy))
        } else {
            let home = PathBuf::from(
                std::env::var_os("ANT_CODEX_HOME").ok_or("ANT_CODEX_HOME is required")?,
            );
            if !home.is_absolute() || !home.join("config.toml").is_file() {
                return Err(
                    "ANT_CODEX_HOME must be an absolute directory containing a Codex config.toml."
                        .into(),
                );
            }
            (home, None, None)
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
            for (key, value) in [
                ("model".to_owned(), json!(model)),
                ("model_catalog_json".to_owned(), json!(catalog)),
                ("model_provider".to_owned(), json!(PROVIDER)),
                (
                    "shell_environment_policy.exclude".to_owned(),
                    json!([LOCAL_KEY]),
                ),
                (
                    format!("model_providers.{PROVIDER}.name"),
                    json!("Ant Queen"),
                ),
                (
                    format!("model_providers.{PROVIDER}.base_url"),
                    json!(gateway.url),
                ),
                (
                    format!("model_providers.{PROVIDER}.env_key"),
                    json!(LOCAL_KEY),
                ),
                (
                    format!("model_providers.{PROVIDER}.wire_api"),
                    json!("responses"),
                ),
                (
                    format!("model_providers.{PROVIDER}.supports_websockets"),
                    json!(false),
                ),
            ] {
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

    pub async fn pending(&self) -> Result<Value, String> {
        let connection = self.active().await?;
        Ok(json!(
            connection
                .approvals
                .lock()
                .unwrap()
                .values()
                .collect::<Vec<_>>()
        ))
    }

    pub async fn respond(&self, id: Value, decision: &str) -> Result<(), String> {
        let connection = self.active().await?;
        let key = id.to_string();
        if !connection.approvals.lock().unwrap().contains_key(&key) {
            return Err("Codex no longer has that approval request.".into());
        }
        let decision = match decision {
            "accept" => "accept",
            "decline" => "decline",
            _ => return Err("Choose approve or deny for this Codex request.".into()),
        };
        connection
            .write(&json!({"id": id, "result": {"decision": decision}}))
            .await?;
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
        match method {
            "thread/rewind" => return Err("Rewind is unavailable in Codex sessions.".into()),
            "command/list" => return Ok(json!({"data": []})),
            _ => {}
        }
        let connection = self.active().await?;
        codex_policy::without_overrides(method, &mut params);
        if let Some(policy) = connection.policy.as_ref() {
            policy.add_instructions(method, &mut params);
        }
        connection.request(method, params).await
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

async fn company_model_catalog(app: &AppHandle, home: &Path) -> Result<PathBuf, String> {
    let template = app
        .path()
        .resolve("codex/models.json", BaseDirectory::Resource)
        .map_err(|error| error.to_string())?;
    let raw = tokio::fs::read(template)
        .await
        .map_err(|error| format!("Could not read the bundled Codex model catalog: {error}"))?;
    let source: Value = serde_json::from_slice(&raw).map_err(|error| error.to_string())?;
    let profile = source["models"]
        .as_array()
        .and_then(|models| {
            models
                .iter()
                .find(|entry| entry["apply_patch_tool_type"] == "freeform")
        })
        .ok_or("The bundled model catalog has no native patch profile.")?;
    let (models, _) = company::models();
    let models: Vec<_> = models
        .iter()
        .map(|name| {
            let mut info = profile.clone();
            info["slug"] = json!(name);
            info["display_name"] = json!(name);
            if let Some(context_window) = company::model_info(name).context_window {
                info["context_window"] = json!(context_window);
                info["max_context_window"] = json!(context_window);
            }
            info
        })
        .collect();
    let path = home.join("queen-models.json");
    tokio::fs::write(&path, json!({"models": models}).to_string())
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
            (
                Some("item/commandExecution/requestApproval" | "item/fileChange/requestApproval"),
                false,
            ) => {
                self.approvals
                    .lock()
                    .unwrap()
                    .insert(id.to_string(), message.clone());
                let _ = app.emit(
                    "codex-approval",
                    json!({"connectionId": self.id, "message": message}),
                );
            }
            (Some(_), false) => {
                let _ = self.write(&json!({"id": id, "error": {"code": -32601, "message": "Unsupported Ant Drones request"}})).await;
            }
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
    fn codex_with_the_company_sign_in_is_the_default_engine() {
        let home = Some(OsStr::new(r"C:\codex-home"));
        assert_eq!(engine_choice(None, None), EngineChoice::CompanyCodex);
        assert_eq!(engine_choice(Some(""), Some(OsStr::new(""))), EngineChoice::CompanyCodex);
        assert_eq!(engine_choice(Some("0"), None), EngineChoice::Ant, "0 keeps the Ant engine");
        assert_eq!(engine_choice(Some(" 0 "), home), EngineChoice::Ant);
        assert_eq!(engine_choice(None, home), EngineChoice::CodexHome);
        assert_eq!(engine_choice(Some("1"), home), EngineChoice::CompanyCodex, "1 wins over a Codex home");
    }
}
