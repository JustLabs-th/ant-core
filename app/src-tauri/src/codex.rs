use std::{
    collections::HashMap,
    ffi::OsString,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

use ant_codex::{AppServer, Launch, requests};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, path::BaseDirectory};
use tokio::sync::Mutex as AsyncMutex;

use crate::company;

use crate::codex_gateway::{CompanyGateway, LOCAL_KEY, PROVIDER};
use crate::codex_policy::{self, CodexPolicy};
use crate::{home, skills};

#[derive(Default)]
pub struct Codex {
    connection: AsyncMutex<Option<Arc<Connection>>>,
}

struct Connection {
    id: u64,
    server: Arc<AppServer>,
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
        if let Some(connection) = slot.as_ref().filter(|connection| !connection.server.is_closed()) {
            return Ok(connection.info.lock().unwrap().clone());
        }
        let ant_home = home::ant_home()?;
        let (home, company) = codex_home()?;
        let (gateway, policy) = if company {
            // Ask queen now for the person's models and the company's settings: the window may not have
            // loaded them yet, and Codex keeps what it is started with.
            let (_, company_config) = company::refresh_catalog(&ant_home).await?;
            let policy = CodexPolicy::checked(&company_config)?;
            let gateway = CompanyGateway::start(ant_home.clone()).await?;
            tokio::fs::create_dir_all(&home)
                .await
                .map_err(|error| error.to_string())?;
            write_company_rules(&home, &policy.rules).await?;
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
        let mut launch = Launch {
            binary: binary.clone(),
            home: home.clone(),
            config: Vec::new(),
            env: Vec::new(),
            client: "ant-drones",
            version: env!("CARGO_PKG_VERSION"),
        };
        if let (Some(gateway), Some(policy)) = (gateway.as_ref(), policy.as_ref()) {
            let model = company::models()
                .1
                .ok_or("Your company account has no allowed model.")?;
            let catalog = company_model_catalog(&app, &home).await?;
            launch.env.push((OsString::from(LOCAL_KEY), OsString::from(&gateway.key)));
            launch.config.extend(policy.overrides.iter().cloned());
            launch.config.extend([
                ("model".to_owned(), json!(model)),
                ("model_catalog_json".to_owned(), json!(catalog)),
                // Codex's bundled skills (image generation, OpenAI docs, installing skills) need OpenAI's service;
                // listing them costs every request about 2k tokens. The person's own skills stay.
                ("skills.bundled.enabled".to_owned(), json!(false)),
                // Codex lets the model ask the person a question only in plan mode unless this is on; the window
                // shows the question as a card in every chat.
                ("features.default_mode_request_user_input".to_owned(), json!(true)),
            ]);
            launch.config.extend(gateway.codex_overrides());
        }
        let (server, mut incoming, init) = AppServer::start(launch).await?;
        if let Some(policy) = policy.as_ref() {
            let checked = match server.request("configRequirements/read", Value::Null).await {
                Ok(requirements) => policy.check_requirements(&requirements),
                Err(error) => Err(format!("Could not read this computer's Codex requirements: {error}")),
            };
            if let Err(error) = checked {
                server.stop().await;
                return Err(error);
            }
        }
        // Skills made with the Ant engine stay where they are; Codex looks there too.
        let old_skills = ant_home.join(skills::OLD_ROOT);
        if old_skills.is_dir()
            && let Err(error) = server.request("skills/extraRoots/set", json!({"extraRoots": [old_skills]})).await
        {
            server.stop().await;
            return Err(error);
        }
        let id = CONNECTIONS.fetch_add(1, Ordering::Relaxed);
        let info = json!({
            "connectionId": id,
            "engine": "codex",
            "binary": binary,
            "company": company,
            "cwd": std::env::current_dir().ok(),
            "server": {"userAgent": init["userAgent"]}
        });
        let connection = Arc::new(Connection {
            id,
            server,
            approvals: Mutex::new(HashMap::new()),
            info: Mutex::new(info.clone()),
            gateway: Mutex::new(gateway),
            policy,
        });
        let reader = connection.clone();
        tokio::spawn(async move {
            while let Some(message) = incoming.recv().await {
                reader.receive(&app, message).await;
            }
            reader.close();
            let _ = app.emit("codex-disconnected", json!({"connectionId": reader.id}));
        });
        *slot = Some(connection);
        Ok(info)
    }

    async fn active(&self) -> Result<Arc<Connection>, String> {
        self.connection
            .lock()
            .await
            .as_ref()
            .filter(|connection| !connection.server.is_closed())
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
                let kind = requests::Kind::of(message["method"].as_str()?)?;
                Some(requests::card(kind, message))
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
            .and_then(requests::Kind::of)
            .ok_or("Codex no longer has that request.")?;
        let result = requests::reply(kind, &message, decision, answer)?;
        connection.server.write(&json!({"id": id, "result": result})).await?;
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
            let listed = connection.server.request("skills/list", json!({"cwds": cwds})).await?;
            return Ok(skill_commands(&listed));
        }
        codex_policy::without_overrides(method, &mut params);
        if let Some(policy) = connection.policy.as_ref() {
            policy.apply(method, &mut params)?;
        }
        let mut response = connection.server.request(method, params).await?;
        if let Some(policy) = connection.policy.as_ref() {
            match policy.verify_thread(method, &response) {
                Ok(Some(notice)) => response["thread"]["companyPolicyNotice"] = json!(notice),
                Ok(None) => {}
                Err(error) => {
                    connection.server.stop().await;
                    return Err(error);
                }
            }
        }
        Ok(response)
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

/// Puts the commands the company forbids where Codex reads its rules, replacing what an earlier start wrote, so a
/// rule the company removed stops applying too.
async fn write_company_rules(home: &Path, rules: &str) -> Result<(), String> {
    let dir = home.join("rules");
    let write = async {
        tokio::fs::create_dir_all(&dir).await?;
        tokio::fs::write(dir.join("ant-company.rules"), rules).await
    };
    write.await.map_err(|error| format!("could not write the company's command rules for Codex: {error}"))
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
    fn close(&self) {
        self.approvals.lock().unwrap().clear();
        self.gateway.lock().unwrap().take();
    }

    async fn stop(&self) {
        self.close();
        self.server.stop().await;
    }

    /// What Codex says unasked: requests that wait on the person become cards, notifications go to the window.
    async fn receive(&self, app: &AppHandle, message: Value) {
        let id = &message["id"];
        let Some(method) = message["method"].as_str() else { return };
        if !id.is_null() {
            match requests::Kind::of(method) {
                Some(kind) => {
                    let card = requests::card(kind, &message);
                    self.approvals.lock().unwrap().insert(id.to_string(), message.clone());
                    let _ = app.emit("codex-approval", json!({"connectionId": self.id, "message": card}));
                }
                None => {
                    let unsupported = json!({"id": id, "error": {"code": -32601, "message": "Unsupported Ant Drones request"}});
                    let _ = self.server.write(&unsupported).await;
                }
            }
            return;
        }
        if method == "serverRequest/resolved" {
            self.approvals.lock().unwrap().remove(&message["params"]["requestId"].to_string());
        }
        let _ = app.emit("codex-event", json!({"connectionId": self.id, "message": message}));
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
