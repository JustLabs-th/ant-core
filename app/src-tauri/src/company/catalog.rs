//! What ant-queen offers this person: the model aliases they may use (`/v1/models`), what each one can do, and the
//! company's settings for the app (`/v1/client-config`), kept in memory from the last answer.

use std::path::Path;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::codex_policy::NativePolicy;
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

/// The company's settings for the app, set by an ant-queen Owner. Empty values leave the app's defaults. Codex
/// applies the ones it can (see `codex_policy`); the gateway enforces models, rates, budgets and logging whatever
/// the app does. Fields ant-queen sends for other clients are ignored.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub codex: Option<NativePolicy>,
    pub default_model: String,
    pub max_mode: String,
    pub instructions: String,
    pub notice: String,
    pub retention_days: u32,
    pub capture_encryption: bool,
    /// Folders besides the project the person's tool set lets the agent work in (absolute paths).
    pub paths: Vec<String>,
    /// Whether a command may leave the sandbox: `ask` lets the person approve each one; anything else (`never`, or
    /// nothing from an older queen) does not.
    pub sandbox_outside: String,
    /// The person's tool set: what it allows and denies (tool names, or rules such as `shell(git push:*)`).
    pub tools: ClientTools,
    /// Rules that apply to everyone, in the same form as `tools.deny`.
    pub deny_rules: Vec<String>,
    pub max_steps: u32,
    pub sandbox: String,
    pub sandbox_readable: Vec<String>,
    pub network_hosts: Vec<String>,
}

/// A tool set's allow and deny lists, as ant-queen sends them.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ClientTools {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl ClientConfig {
    /// Whether the person may approve a command that runs outside the sandbox.
    pub fn may_run_outside_sandbox(&self) -> bool {
        self.sandbox_outside.trim().eq_ignore_ascii_case("ask")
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

fn decode_policy(mut body: Value) -> Result<ClientConfig, String> {
    // Queen has a published Drones policy but could not resolve it for this person. The legacy fields beside it are
    // for older apps; using them here would bypass the published policy.
    if let Some(error) = body.get("codex_error").and_then(Value::as_str).filter(|error| !error.is_empty()) {
        return Err(error.to_owned());
    }
    if let Some(native) = body.as_object_mut().and_then(|object| object.remove("codex")) {
        let codex = NativePolicy::decode(native)?;
        let mut config: ClientConfig = serde_json::from_value(body).map_err(|_| invalid_policy_response())?;
        config.codex = Some(codex);
        return Ok(config);
    }
    // These values are explicit in Queen's contract, even when unrestricted. Missing values cannot supply permission.
    let required = ["max_mode", "max_steps", "sandbox", "sandbox_outside", "sandbox_readable", "network_hosts", "paths", "deny_rules"];
    if required.iter().any(|key| body.get(key).is_none())
        || ["/tools/allow", "/tools/deny"].iter().any(|key| body.pointer(key).is_none())
    {
        return Err(invalid_policy_response());
    }
    serde_json::from_value(body).map_err(|_| invalid_policy_response())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn an_unresolved_published_policy_cannot_fall_back_to_legacy_fields() {
        let body = json!({
            "codex_error": "Queen could not resolve your Drones policy (role \"ops\" gives tools but has no published Drones policy).",
            "max_mode": "", "max_steps": 0, "sandbox": "off", "sandbox_outside": "never", "sandbox_readable": [],
            "network_hosts": [], "paths": [], "deny_rules": [], "tools": {"allow": [], "deny": []}
        });
        assert!(decode_policy(body).unwrap_err().contains("ops"));
    }

    #[test]
    fn native_policy_takes_precedence_and_cannot_fall_back_when_invalid() {
        let mut body = json!({
            "sandbox": "appcontainer",
            "codex": {
                "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
                "writable_roots": [], "network": {"enabled": false},
                "commands": {"enabled": true, "rules": []},
                "web_search": "disabled", "instructions": ""
            }
        });
        let config = decode_policy(body.clone()).unwrap();
        assert!(crate::codex_policy::CodexPolicy::checked(&config).is_ok());
        body["codex"]["version"] = json!(2);
        assert!(decode_policy(body).unwrap_err().contains("version"));
    }

    #[test]
    fn policy_response_requires_explicit_permissions() {
        let complete = json!({
            "max_mode": "", "max_steps": 0, "sandbox": "off",
            "sandbox_outside": "never", "sandbox_readable": [], "network_hosts": [],
            "paths": [], "deny_rules": [], "tools": {"allow": [], "deny": []}
        });
        assert!(decode_policy(complete.clone()).is_ok());
        for invalid in [json!({}), json!(null), json!([])] {
            assert!(decode_policy(invalid).is_err());
        }
        let mut partial = complete.clone();
        partial["tools"] = json!({"allow": []});
        assert!(decode_policy(partial).is_err());
        let mut malformed = complete;
        malformed["tools"]["deny"] = json!("*");
        assert!(decode_policy(malformed).is_err());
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

    #[test]
    fn only_ask_lets_a_command_leave_the_sandbox_and_unknown_settings_are_ignored() {
        let said = |text: &str| serde_json::from_value::<ClientConfig>(json!({"sandbox_outside": text})).unwrap();
        assert!(said("ask").may_run_outside_sandbox());
        assert!(said(" Ask ").may_run_outside_sandbox());
        for text in ["never", "", "always", "yes"] {
            assert!(!said(text).may_run_outside_sandbox(), "{text:?} keeps commands inside");
        }
        let full: ClientConfig = serde_json::from_value(json!({"sandbox": "low", "deny_rules": ["x"], "tools": {"deny": ["y"]}, "max_mode": "plan"})).unwrap();
        assert_eq!(full.max_mode, "plan");
        assert!(!full.may_run_outside_sandbox(), "a queen that says nothing keeps commands inside");
    }
}
