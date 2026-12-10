//! What ant-queen offers this person: the model aliases they may use (`/v1/models`), what each one can do, and the
//! company's settings for the app (`/v1/client-config`), kept in memory from the last answer.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use ant_codex::policy::{NativePolicy, Policy};
use serde::Deserialize;
use serde_json::Value;

use super::lock;
use super::settings::{Config, discover, http, unreachable};
use super::token::access_token;

/// What ant-queen says about a model alias. `None` means it did not say, so the app's own default applies.
#[derive(Debug, Clone, Default)]
pub struct ModelInfo {
    pub context_window: Option<u64>,
    pub images: Option<bool>,
}

/// The company's settings for the app, set by an ant-queen Owner: the person's Drones policy, which Codex applies
/// (`ant_codex::policy`), and what the app shows. The gateway enforces models, rates, budgets and logging whatever
/// the app does. Fields ant-queen sends for other clients are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    /// Always present once decoded (`decode_policy` refuses an answer without one).
    pub codex: Option<NativePolicy>,
    pub default_model: String,
    pub notice: String,
    pub retention_days: u32,
    pub capture_encryption: bool,
}

impl ClientConfig {
    /// The person's Drones policy as Codex applies it.
    pub fn policy(&self) -> Result<Policy, String> {
        self.codex.as_ref().ok_or_else(no_policy_response)?.compile()
    }
}

/// The model aliases ant-queen allows this person, from the last `/v1/models`.
static MODELS: Mutex<Vec<String>> = Mutex::new(Vec::new());
static MODEL_INFO: Mutex<Vec<(String, ModelInfo)>> = Mutex::new(Vec::new());
static CLIENT: Mutex<Option<ClientConfig>> = Mutex::new(None);

/// Forgets what ant-queen said, on signing out.
pub(super) fn forget() {
    lock(&MODELS).clear();
    lock(&MODEL_INFO).clear();
    *lock(&CLIENT) = None;
}

/// What ant-queen says about this model alias.
pub fn model_info(model: &str) -> ModelInfo {
    lock(&MODEL_INFO).iter().find(|(m, _)| m == model).map(|(_, i)| i.clone()).unwrap_or_default()
}

fn read_model_info(m: &Value) -> Option<(String, ModelInfo)> {
    Some((
        m.get("id")?.as_str()?.to_owned(),
        ModelInfo { context_window: m.get("context_window").and_then(Value::as_u64), images: m.get("images").and_then(Value::as_bool) },
    ))
}

/// The company's settings, from the last successful `/v1/client-config`.
pub fn client_config() -> Option<ClientConfig> {
    lock(&CLIENT).clone()
}

/// What people are told about recording: the company's notice, else one built from how ant-queen keeps
/// conversations.
pub fn notice() -> Option<String> {
    let c = client_config()?;
    if !c.notice.is_empty() {
        return Some(c.notice);
    }
    Some(format!(
        "Conversations through the company gateway are recorded{} and kept for {} days.",
        if c.capture_encryption { ", encrypted," } else { "" },
        c.retention_days
    ))
}

/// The models to offer, and the one to start with.
pub fn models() -> (Vec<String>, Option<String>) {
    let list = lock(&MODELS).clone();
    // An ANT_COMPANY_MODEL override first, then the company's default from ant-queen.
    let want = Config::load()
        .ok()
        .and_then(|c| c.model)
        .or_else(|| client_config().map(|c| c.default_model).filter(|m| !m.is_empty()));
    let default = match want {
        Some(m) if list.is_empty() || list.contains(&m) => Some(m),
        _ => list.first().cloned(),
    };
    (list, default)
}

const MODEL_AUTH_BACKOFF: Duration = Duration::from_secs(180);

type CompanyCatalog = (Vec<String>, ClientConfig);

struct ModelListResult {
    gateway: String,
    token: String,
    finished: Instant,
    rejected: bool,
    result: Result<CompanyCatalog, String>,
}

impl ModelListResult {
    fn for_request(&self, gateway: &str, token: &str, started: Instant) -> Option<Result<CompanyCatalog, String>> {
        if self.gateway == gateway && self.token == token
            && (started <= self.finished || (self.rejected && self.finished.elapsed() < MODEL_AUTH_BACKOFF))
        {
            return Some(self.result.clone());
        }
        None
    }
}

// Serialize discovery and renewal as well as the list request so simultaneous callers do not create competing
// refreshes for the same credential.
static MODEL_LIST_REFRESH: tokio::sync::Mutex<Option<ModelListResult>> = tokio::sync::Mutex::const_new(None);

/// Forgets the last list, so a new sign-in asks again.
pub(super) async fn forget_recent_list() {
    *MODEL_LIST_REFRESH.lock().await = None;
}

/// Asks ant-queen which models this person may use. Its refusal (no policy for their groups) is the message they
/// see.
pub async fn refresh_models(home: &Path) -> Result<Vec<String>, String> {
    refresh_catalog(home).await.map(|(models, _)| models)
}

pub async fn refresh_catalog(home: &Path) -> Result<CompanyCatalog, String> {
    let started = Instant::now();
    let mut previous = MODEL_LIST_REFRESH.lock().await;
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    if let Some(result) = previous.as_ref().and_then(|recent| recent.for_request(&c.gateway, &token, started)) {
        return result;
    }
    let mut rejected = false;
    let result = fetch_models(&c, &token, &mut rejected).await;
    *previous = Some(ModelListResult { gateway: c.gateway, token, finished: Instant::now(), rejected, result: result.clone() });
    result
}

async fn fetch_models(c: &Config, token: &str, rejected: &mut bool) -> Result<CompanyCatalog, String> {
    let resp = http()?.get(format!("{}/models", c.gateway)).bearer_auth(token).send().await.map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status();
    *rejected = matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let said = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("no reason given");
        return Err(format!("ant-queen refused (HTTP {}): {said}", status.as_u16()));
    }
    let data = body.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
    let list: Vec<String> = data.iter().filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned)).collect();
    let resp = http()?.get(format!("{}/client-config", c.gateway)).bearer_auth(token).send().await
        .map_err(|e| format!("Could not load your company's policy. {}", unreachable("ant-queen", &e)))?;
    if !resp.status().is_success() {
        return Err(format!("Could not load your company's policy (HTTP {}). Try again or contact your administrator.", resp.status().as_u16()));
    }
    let body: Value = resp.json().await.map_err(|_| invalid_policy_response())?;
    let cfg = decode_policy(body)?;
    *lock(&MODEL_INFO) = data.iter().filter_map(read_model_info).collect();
    *lock(&MODELS) = list.clone();
    *lock(&CLIENT) = Some(cfg.clone());
    Ok((list, cfg))
}

fn invalid_policy_response() -> String {
    "Queen returned an incomplete or invalid company policy. Contact your administrator to check the gateway version.".into()
}

fn no_policy_response() -> String {
    "Queen sent no Drones policy. Update Queen, or ask its administrator to publish one on Drones Policy.".into()
}

/// Reads `/v1/client-config`. Without a Drones policy Codex does not start: Queen says why in `codex_error`, and an
/// answer with neither is from a Queen too old for this app.
fn decode_policy(mut body: Value) -> Result<ClientConfig, String> {
    if let Some(error) = body.get("codex_error").and_then(Value::as_str).filter(|error| !error.is_empty()) {
        return Err(error.to_owned());
    }
    let native = body.as_object_mut().and_then(|object| object.remove("codex")).ok_or_else(no_policy_response)?;
    let codex = NativePolicy::decode(native)?;
    let mut config: ClientConfig = serde_json::from_value(body).map_err(|_| invalid_policy_response())?;
    config.codex = Some(codex);
    Ok(config)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v1() -> Value {
        json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": []},
            "web_search": "disabled", "instructions": ""
        })
    }

    #[test]
    fn codex_does_not_start_without_a_drones_policy() {
        let unresolved = json!({"codex_error": "Queen could not resolve your Drones policy (role \"ops\" gives tools but has no published Drones policy)."});
        assert!(decode_policy(unresolved).unwrap_err().contains("ops"));
        // A Queen too old to send one, or an answer that is not one at all.
        for answer in [json!({"default_model": "fast", "max_mode": "auto", "tools": {"allow": [], "deny": []}}), json!({}), json!(null), json!([])] {
            assert!(decode_policy(answer.clone()).is_err(), "{answer}");
        }
    }

    #[test]
    fn the_drones_policy_is_decoded_strictly() {
        let config = decode_policy(json!({"codex": v1(), "default_model": "fast", "notice": "Recorded."})).unwrap();
        assert_eq!((config.default_model.as_str(), config.notice.as_str()), ("fast", "Recorded."));
        assert_eq!(config.policy().unwrap().sandbox, "workspace-write");
        let mut newer = v1();
        newer["version"] = json!(2);
        assert!(decode_policy(json!({"codex": newer})).unwrap_err().contains("version"));
        let mut unknown = v1();
        unknown["network"]["allowed_domains"] = json!(["example.org"]);
        assert!(decode_policy(json!({"codex": unknown})).unwrap_err().contains("fields"));
    }

    #[test]
    fn model_list_reuses_overlapping_results_and_backs_off_auth_rejections() {
        let finished = Instant::now();
        let after = finished + Duration::from_millis(1);
        let mut recent = ModelListResult {
            gateway: "https://gateway.example/v1".into(),
            token: "current".into(),
            finished,
            rejected: false,
            result: Ok((vec!["model".into()], ClientConfig::default())),
        };
        let request = |recent: &ModelListResult, token, at| recent.for_request("https://gateway.example/v1", token, at).map(|result| result.map(|(models, _)| models));
        assert_eq!(request(&recent, "current", finished), Some(Ok(vec!["model".into()])));
        assert_eq!(request(&recent, "current", after), None);
        recent.rejected = true;
        recent.result = Err("HTTP 403".into());
        assert_eq!(request(&recent, "current", after), Some(Err("HTTP 403".into())));
        assert_eq!(request(&recent, "new", after), None);
        recent.finished -= MODEL_AUTH_BACKOFF;
        assert_eq!(request(&recent, "current", after), None);
    }

    #[test]
    fn reads_model_info_and_the_companys_notice() {
        let (id, info) = read_model_info(&json!({"id": "SRT-V1", "context_window": 32768, "images": false, "thinking": true})).unwrap();
        assert_eq!(id, "SRT-V1");
        assert_eq!((info.context_window, info.images), (Some(32768), Some(false)));

        // One test, because these read the shared company settings.
        *lock(&CLIENT) = None;
        assert_eq!(notice(), None);
        *lock(&CLIENT) = Some(ClientConfig { retention_days: 30, capture_encryption: true, ..Default::default() });
        assert_eq!(notice().as_deref(), Some("Conversations through the company gateway are recorded, encrypted, and kept for 30 days."));
        *lock(&CLIENT) = Some(ClientConfig { notice: "Read the policy.".into(), ..Default::default() });
        assert_eq!(notice().as_deref(), Some("Read the policy."));
        *lock(&CLIENT) = None;
    }
}
