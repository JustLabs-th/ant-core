//! Company sign-in: the way into ant-queen, the only model backend. The person signs in with the company's Keycloak (OAuth device
//! code: the app shows a short code, the browser does the sign-in), and every model call goes to the
//! company's ant-queen gateway with their Keycloak access token. ant-queen checks the token, maps the
//! person's groups to an access policy (models, rate, budget) and accounts usage per person.
//!
//! What is kept:
//! - the refresh token, in the [`TokenStore`](crate::TokenStore) the front-end gave (the system credential
//!   store in the app and the CLI); access tokens live only in memory and are
//!   refreshed shortly before they expire. Neither goes into a file, a session or the agent's context;
//! - `~/.ant/company.json`: who signed in (name, email, employee id, department, groups, roles...).
//!   The agent is told who it works for from this profile.
//!
//! The one URL fixed when a front-end is built is the gateway (`ANT_COMPANY_GATEWAY`, see
//! `scripts/company.env`), passed in with [`set_defaults`]. The sign-in settings (issuer, client) are read from ant-queen's
//! `/.well-known/ant-queen`, and each model's context window from its `/v1/models`, so they are set in
//! one place. `ANT_COMPANY_*` variables at run time still override what ant-queen says.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::LlmError;
use crate::PermissionMode;
use crate::llm::{DeltaSink, ModelClient, ModelRequest, OpenAiClient};
use crate::types::ModelResponse;

const FILE: &str = "company.json";
/// Refresh an access token this long before it expires.
const EARLY: Duration = Duration::from_secs(60);

/// What a front-end fixes when it is built: the gateway above all. Environment variables
/// (`ANT_COMPANY_*`) still win at run time. Fill it with [`company_defaults!`](crate::company_defaults)
/// and hand it to [`set_defaults`] at start-up.
#[derive(Debug, Clone, Default)]
pub struct Defaults {
    /// `ANT_COMPANY_GATEWAY`: ant-queen, up to and including `/v1`.
    pub gateway: Option<&'static str>,
    /// `ANT_COMPANY_ISSUER`: overrides the sign-in server ant-queen names.
    pub issuer: Option<&'static str>,
    /// `ANT_COMPANY_CLIENT_ID`: overrides the sign-in client ant-queen names.
    pub client_id: Option<&'static str>,
    /// `ANT_COMPANY_MODEL`: the model alias to start with.
    pub model: Option<&'static str>,
    /// `ANT_COMPANY_CONTEXT`: the context window, in tokens.
    pub context_window: Option<&'static str>,
}

/// The [`Defaults`] from the `ANT_COMPANY_*` variables as they were when the calling crate was
/// built. It has to be a macro: `option_env!` reads the environment of the crate it is written in.
#[macro_export]
macro_rules! company_defaults {
    () => {
        $crate::company::Defaults {
            gateway: option_env!("ANT_COMPANY_GATEWAY"),
            issuer: option_env!("ANT_COMPANY_ISSUER"),
            client_id: option_env!("ANT_COMPANY_CLIENT_ID"),
            model: option_env!("ANT_COMPANY_MODEL"),
            context_window: option_env!("ANT_COMPANY_CONTEXT"),
        }
    };
}

static DEFAULTS: Mutex<Defaults> = Mutex::new(Defaults { gateway: None, issuer: None, client_id: None, model: None, context_window: None });

/// Sets what this build knows; call it once at start-up, before anything else here.
pub fn set_defaults(defaults: Defaults) {
    *lock(&DEFAULTS) = defaults;
}

/// The variable `name`, else the built-in value `built` picks from the defaults.
fn setting(name: &str, built: fn(&Defaults) -> Option<&'static str>) -> Option<String> {
    let fallback = built(&lock(&DEFAULTS));
    std::env::var(name).ok().or_else(|| fallback.map(str::to_owned)).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

#[derive(Debug, Clone)]
pub struct Config {
    pub issuer: String,
    pub client_id: String,
    /// Where to sign in when ant-queen does it for us (its own device-code endpoints); `None` for a
    /// queen that publishes none, which is signed in to through the identity provider directly.
    pub broker: Option<Broker>,
    /// ant-queen, up to and including `/v1`.
    pub gateway: String,
    /// The model alias to start with; else the first one ant-queen allows.
    pub model: Option<String>,
    pub context_window: Option<u64>,
}

/// ant-queen's own sign-in endpoints, from its discovery document (docs/login-broker.md in ant-queen).
#[derive(Debug, Clone, PartialEq)]
pub struct Broker {
    pub device: String,
    pub token: String,
    pub revoke: Option<String>,
}

/// Reads the broker endpoints from ant-queen's discovery document. They must be plain HTTPS on the
/// gateway's own host, so a discovery document cannot send the sign-in elsewhere.
fn read_broker(body: &Value, gateway: &str) -> Option<Broker> {
    let host = url::Url::parse(gateway).ok()?.host_str()?.to_owned();
    let get = |key: &str| {
        let u = body.get(key).and_then(Value::as_str)?;
        let parsed = url::Url::parse(u).ok()?;
        (plain_url("sign-in", u).is_ok() && parsed.host_str() == Some(host.as_str())).then(|| u.to_owned())
    };
    Some(Broker { device: get("device_authorization_endpoint")?, token: get("token_endpoint")?, revoke: get("revocation_endpoint") })
}

/// HTTPS without credentials or a query; plain HTTP only to this machine (development).
fn plain_url(name: &str, url: &str) -> Result<(), String> {
    let u = url::Url::parse(url).map_err(|_| format!("the {name} URL is not valid"))?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(u.scheme() == "https" || (u.scheme() == "http" && local)) || !u.username().is_empty() || u.password().is_some() || u.query().is_some() {
        return Err(format!("the {name} URL must be plain HTTPS"));
    }
    Ok(())
}

impl Config {
    pub fn load() -> Result<Self, String> {
        let need = |name: &str, built: fn(&Defaults) -> Option<&'static str>| {
            setting(name, built).ok_or_else(|| format!("no {name}: the build that made this program did not set it"))
        };
        let found = lock(&FOUND).clone();
        let issuer = setting("ANT_COMPANY_ISSUER", |d| d.issuer)
            .or_else(|| found.as_ref().map(|f| f.issuer.clone()))
            .ok_or("the company sign-in settings have not been read from ant-queen yet")?;
        let c = Self {
            issuer: issuer.trim_end_matches('/').to_owned(),
            client_id: setting("ANT_COMPANY_CLIENT_ID", |d| d.client_id)
                .or_else(|| found.as_ref().map(|f| f.client_id.clone()))
                .unwrap_or_else(|| "ant-code".to_owned()),
            broker: found.and_then(|f| f.broker),
            gateway: need("ANT_COMPANY_GATEWAY", |d| d.gateway)?.trim_end_matches('/').to_owned(),
            model: setting("ANT_COMPANY_MODEL", |d| d.model),
            context_window: setting("ANT_COMPANY_CONTEXT", |d| d.context_window).and_then(|v| v.parse().ok()),
        };
        plain_url("sign-in", &c.issuer)?;
        plain_url("gateway", &c.gateway)?;
        Ok(c)
    }

    fn endpoint(&self, route: &str) -> String {
        format!("{}/protocol/openid-connect/{route}", self.issuer)
    }
}

/// Who signed in. Only what the identity provider said about the person; no tokens.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub username: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub employee_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub department: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub roles: Vec<String>,
    /// Other plain-text claims, kept as they came.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub other: Map<String, Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Saved {
    pub issuer: String,
    pub client_id: String,
    pub subject: String,
    pub profile: Profile,
    /// When the refresh token runs out (RFC 3339); `None` when Keycloak did not say.
    #[serde(default)]
    pub expires_at: Option<String>,
    pub signed_in_at: String,
    /// Signed in through ant-queen's own endpoints, so the refresh token is ant-queen's. Older
    /// sign-ins (through the identity provider directly) keep refreshing there until they end.
    #[serde(default)]
    pub broker: bool,
}

impl Saved {
    fn expired(&self) -> bool {
        self.expires_at.as_deref().is_some_and(|t| chrono::DateTime::parse_from_rfc3339(t).map_or(true, |t| t <= chrono::Utc::now()))
    }
}

fn path(home: &Path) -> PathBuf {
    home.join(FILE)
}

fn load(home: &Path) -> Option<Saved> {
    serde_json::from_str(&std::fs::read_to_string(path(home)).ok()?).ok()
}

fn save(home: &Path, saved: &Saved) -> Result<(), String> {
    let body = serde_json::to_string_pretty(saved).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let tmp = path(home).with_extension("json.tmp");
    std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, path(home))).map_err(|e| format!("could not save the sign-in: {e}"))
}

/// The signed-in person, when their sign-in is for this build's Keycloak and has not run out.
pub fn current(home: &Path) -> Option<Saved> {
    let config = Config::load().ok()?;
    let saved = load(home)?;
    if saved.expired() || saved.issuer != config.issuer || saved.client_id != config.client_id {
        return None;
    }
    crate::token_store::current().load()?;
    Some(saved)
}

/// What ant-queen says about signing in, from `/.well-known/ant-queen`.
#[derive(Clone)]
struct Found {
    issuer: String,
    client_id: String,
    broker: Option<Broker>,
    /// When discovery was last asked; a Found without a broker is asked again after [`RECHECK`].
    checked: Instant,
}
/// How long to wait before asking an ant-queen that published no sign-in endpoints again.
const RECHECK: Duration = Duration::from_secs(60);
static FOUND: Mutex<Option<Found>> = Mutex::new(None);
/// What ant-queen says about a model alias, from the last `/v1/models`. `None` means it did not
/// say, so the app's own default applies.
#[derive(Debug, Clone, Default)]
pub struct ModelInfo {
    pub context_window: Option<u64>,
    pub images: Option<bool>,
    pub pdf: Option<bool>,
    pub thinking: Option<bool>,
    pub thinking_budget: Option<u32>,
    pub default_max_tokens: Option<u32>,
}
static MODEL_INFO: Mutex<Vec<(String, ModelInfo)>> = Mutex::new(Vec::new());

/// What ant-queen says about this model alias.
pub fn model_info(model: &str) -> ModelInfo {
    lock(&MODEL_INFO).iter().find(|(m, _)| m == model).map(|(_, i)| i.clone()).unwrap_or_default()
}

fn read_model_info(m: &Value) -> Option<(String, ModelInfo)> {
    let n = |k: &str| m.get(k).and_then(Value::as_u64);
    let b = |k: &str| m.get(k).and_then(Value::as_bool);
    Some((
        m.get("id")?.as_str()?.to_owned(),
        ModelInfo {
            context_window: n("context_window"),
            images: b("images"),
            pdf: b("pdf"),
            thinking: b("thinking"),
            thinking_budget: n("thinking_budget").and_then(|v| u32::try_from(v).ok()),
            default_max_tokens: n("default_max_tokens").and_then(|v| u32::try_from(v).ok()),
        },
    ))
}

/// The company's settings for the app, set by an ant-queen Owner (`/v1/client-config`). Empty
/// values leave the app's defaults. The app applies them itself; the gateway enforces models,
/// rates, budgets and logging whatever the app does.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ClientConfig {
    pub default_model: String,
    pub default_mode: String,
    pub max_mode: String,
    pub max_steps: usize,
    pub deny_rules: Vec<String>,
    pub instructions: String,
    pub notice: String,
    pub retention_days: u32,
    pub capture_encryption: bool,
    /// The tools the person's tool set allows and denies (see `ToolFilter`). Empty lists leave every tool.
    pub tools: ToolLists,
    /// Folders besides the project the person's tool set lets the agent work in (absolute paths).
    pub paths: Vec<String>,
    /// The only hosts web requests may reach, when the tool set names any.
    pub network_hosts: Vec<String>,
    /// The boundary the company requires shell commands to run inside: `off`, `low` or `appcontainer`.
    pub sandbox: String,
    /// Folders outside the project that commands may read in an AppContainer (a toolchain).
    pub sandbox_readable: Vec<String>,
    /// Whether a command may leave the sandbox: `ask` lets the person approve each one; anything else (`never`,
    /// or nothing from an older queen) does not.
    pub sandbox_outside: String,
}

impl ClientConfig {
    /// Whether the person may approve a command that runs outside the company's sandbox.
    pub fn may_run_outside_sandbox(&self) -> bool {
        self.sandbox_outside.trim().eq_ignore_ascii_case("ask")
    }
}

/// Tool name patterns from the person's tool set.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ToolLists {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}
static CLIENT: Mutex<Option<ClientConfig>> = Mutex::new(None);

/// The company's settings, from the last successful `/v1/client-config`.
pub fn client_config() -> Option<ClientConfig> {
    lock(&CLIENT).clone()
}

/// `wanted`, unless the company allows only less permissive modes; then the most permissive one
/// it allows. Modes from most to least restrictive: plan, default, accept-edits, auto.
pub fn allowed_mode(wanted: PermissionMode) -> PermissionMode {
    match client_config().and_then(|c| PermissionMode::parse(&c.max_mode)) {
        Some(max) if wanted.rank() > max.rank() => max,
        _ => wanted,
    }
}

/// What people are told about recording: the company's notice, else one built from how ant-queen
/// keeps conversations.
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

/// Reads the sign-in settings from ant-queen when the build does not carry them. Cheap once done, so
/// every entry point calls it first.
pub async fn discover() -> Result<(), String> {
    if lock(&FOUND).as_ref().is_some_and(|f| f.broker.is_some() || f.checked.elapsed() < RECHECK) {
        return Ok(());
    }
    // A build that carries the issuer and client still asks ant-queen for its sign-in endpoints, but
    // an answer it cannot get is not an error: it signs in through the identity provider as before.
    let baked = setting("ANT_COMPANY_ISSUER", |d| d.issuer).zip(setting("ANT_COMPANY_CLIENT_ID", |d| d.client_id));
    let gateway = match (setting("ANT_COMPANY_GATEWAY", |d| d.gateway), &baked) {
        (Some(g), _) => g.trim_end_matches('/').to_owned(),
        (None, Some(_)) => return Ok(()),
        (None, None) => return Err("no ANT_COMPANY_GATEWAY: the build that made this program did not set it".to_owned()),
    };
    let gateway = gateway.as_str();
    plain_url("gateway", gateway)?;
    let base = gateway.strip_suffix("/v1").unwrap_or(gateway);
    // `<gateway>/discovery` first: proxies in front of ant-queen often forward only /v1/*. Then the
    // well-known path, which older ant-queen versions serve alone.
    let http = http()?;
    let mut last = String::new();
    let mut found = None;
    for url in [format!("{gateway}/discovery"), format!("{base}/.well-known/ant-queen")] {
        match http.get(&url).send().await {
            Ok(resp) if resp.status().is_success() => {
                found = Some(resp);
                break;
            }
            Ok(resp) => last = format!("ant-queen gave no sign-in settings (HTTP {})", resp.status().as_u16()),
            Err(e) => last = unreachable("ant-queen", &e),
        }
    }
    let Some(resp) = found else {
        return match baked {
            Some((issuer, client_id)) => {
                *lock(&FOUND) = Some(Found { issuer, client_id, broker: None, checked: Instant::now() });
                Ok(())
            }
            None => Err(last),
        };
    };
    let body: Value = resp.json().await.map_err(|_| "ant-queen's sign-in settings are not valid JSON".to_owned())?;
    let issuer = body.get("issuer").and_then(Value::as_str).ok_or("ant-queen's sign-in settings have no issuer")?.trim_end_matches('/').to_owned();
    plain_url("sign-in", &issuer)?;
    let client_id = body.get("client_id").and_then(Value::as_str).filter(|c| !c.is_empty()).unwrap_or("ant-code").to_owned();
    let broker = read_broker(&body, gateway);
    *lock(&FOUND) = Some(Found { issuer, client_id, broker, checked: Instant::now() });
    Ok(())
}

/// The access token in memory and when it stops working.
static ACCESS: Mutex<Option<(String, Instant)>> = Mutex::new(None);
static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// The model aliases ant-queen allows this person, from the last `/v1/models`.
static MODELS: Mutex<Vec<String>> = Mutex::new(Vec::new());
/// A device sign-in waiting for the person.
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

struct Pending {
    device_code: String,
    interval: Duration,
    until: Instant,
    /// Where to ask for the tokens, and whether that is ant-queen's own endpoint.
    token_url: String,
    broker: bool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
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

/// For the page: who is signed in, and what ant-queen allows them.
pub fn status(home: &Path) -> Value {
    let config = Config::load();
    let signed = current(home);
    let (list, model) = models();
    json!({
        "configError": config.as_ref().err(),
        "signedIn": signed.is_some(),
        "profile": signed.as_ref().map(|s| &s.profile),
        "expiresAt": signed.as_ref().and_then(|s| s.expires_at.as_ref()),
        "model": model,
        "models": list,
        "gateway": config.as_ref().ok().map(|c| &c.gateway),
        "notice": notice(),
        "maxMode": client_config().map(|c| c.max_mode).filter(|m| !m.is_empty()),
    })
}

pub fn sign_out(home: &Path) {
    let _ = std::fs::remove_file(path(home));
    let _ = crate::token_store::current().clear();
    *lock(&ACCESS) = None;
    lock(&MODELS).clear();
    lock(&MODEL_INFO).clear();
    *lock(&CLIENT) = None;
}

/// Signs out here and, when the sign-in was made through ant-queen, ends it there too, so the token
/// stops working at once. A failure to reach ant-queen does not stop signing out here.
pub async fn sign_out_remote(home: &Path) {
    let _refresh = REFRESH.lock().await;
    let revoke = load(home).filter(|s| s.broker).and_then(|_| lock(&FOUND).as_ref().and_then(|f| f.broker.as_ref()).and_then(|b| b.revoke.clone()));
    let refresh = crate::token_store::current().load();
    if let (Some(url), Some(token), Ok(c)) = (revoke, refresh, http()) {
        let _ = c.post(url).form(&[("token", token.as_str())]).send().await;
    }
    sign_out(home);
}

fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// Why a request never got an answer, in words a person can act on. reqwest's own text is only "error sending
/// request for url (...)"; the real cause (DNS, certificate, proxy, refused) sits in its `source()` chain.
fn unreachable(what: &str, e: &reqwest::Error) -> String {
    use std::error::Error as _;
    let mut chain = vec![e.to_string()];
    let mut next = e.source();
    while let Some(s) = next {
        chain.push(s.to_string());
        next = s.source();
    }
    let detail = chain.join(": ");
    let low = detail.to_lowercase();
    let host = e.url().and_then(|u| u.host_str()).unwrap_or("the server");
    let has = |words: &[&str]| words.iter().any(|w| low.contains(w));
    let why = if e.is_timeout() || has(&["timed out", "deadline has elapsed"]) {
        format!("{host} did not answer in time. Check that you are on the company network or VPN.")
    } else if has(&["dns error", "failed to lookup", "no such host", "name or service not known", "no address associated", "nodename nor servname", "os error 11001"]) {
        format!("this computer cannot find {host}. Connect to the company network or VPN, then try again.")
    } else if has(&["certificate", "unknownissuer", "unknown issuer", "self signed", "self-signed", "invalid peer", "unable to get local issuer", "notvalidforname"]) {
        format!("this computer does not trust the certificate of {host}. Install the company root certificate (SRT AI Platform Root CA), then restart Ant Code.")
    } else if has(&["proxy", "tunnel"]) {
        format!("the proxy could not reach {host}. Check the proxy settings (HTTPS_PROXY / NO_PROXY).")
    } else if has(&["connection refused", "os error 10061", "actively refused"]) {
        format!("{host} refused the connection. The service may be down, or a proxy on this computer is not running.")
    } else if has(&["connection reset", "connection closed", "broken pipe", "os error 10054", "unexpected eof"]) {
        format!("the connection to {host} was cut off. A firewall or proxy may be blocking it.")
    } else {
        format!("could not connect to {host}.")
    };
    format!("could not reach {what}: {why} ({detail})")
}

/// A token endpoint's answer: the JSON, or the OAuth error code and its description.
async fn oauth(resp: reqwest::Response) -> Result<Value, (String, String)> {
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    let code = body.get("error").and_then(Value::as_str).unwrap_or("http_error").to_owned();
    let said = body.get("error_description").and_then(Value::as_str).map_or_else(|| format!("HTTP {}", status.as_u16()), str::to_owned);
    Err((code, said))
}

fn secs(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

/// Keeps what a token response gave: the refresh token (the token store), the access token (memory).
fn keep_tokens(tokens: &Value) -> Result<String, String> {
    let access = tokens.get("access_token").and_then(Value::as_str).filter(|t| !t.is_empty()).ok_or("the sign-in returned no access token")?;
    if let Some(refresh) = tokens.get("refresh_token").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        crate::token_store::current().save(refresh).map_err(|e| format!("could not keep the sign-in: {e}"))?;
    }
    let life = Duration::from_secs(secs(tokens, "expires_in").unwrap_or(300));
    *lock(&ACCESS) = Some((access.to_owned(), Instant::now() + life));
    Ok(access.to_owned())
}

fn refresh_expiry(tokens: &Value) -> Option<String> {
    // 0 means an offline token that does not run out.
    secs(tokens, "refresh_expires_in")
        .filter(|s| *s > 0)
        .and_then(|s| i64::try_from(s).ok())
        .map(|s| (chrono::Utc::now() + chrono::Duration::seconds(s)).to_rfc3339())
}

/// A working access token: the one in memory, else a fresh one from the refresh token. A refused refresh
/// (signed out elsewhere, session ended, account disabled) signs out here too.
pub async fn access_token(home: &Path) -> Result<String, String> {
    if let Some((token, until)) = lock(&ACCESS).clone()
        && until > Instant::now() + EARLY
    {
        return Ok(token);
    }
    let _refresh = REFRESH.lock().await;
    if let Some((token, until)) = lock(&ACCESS).clone()
        && until > Instant::now() + EARLY
    {
        return Ok(token);
    }
    discover().await?;
    let c = Config::load()?;
    let refresh = crate::token_store::current().load().ok_or("Sign in with your company account to use Ant Code.")?;
    // A sign-in made through ant-queen is renewed there; an older one at the identity provider.
    let token_url = if load(home).is_some_and(|s| s.broker) {
        match &c.broker {
            Some(b) => b.token.clone(),
            None => return Err("ant-queen no longer offers this kind of sign-in. Sign in again.".to_owned()),
        }
    } else {
        c.endpoint("token")
    };
    let resp = http()?
        .post(token_url)
        .form(&[("grant_type", "refresh_token"), ("refresh_token", refresh.as_str()), ("client_id", c.client_id.as_str())])
        .send()
        .await
        .map_err(|e| unreachable("the company sign-in", &e))?;
    match oauth(resp).await {
        Ok(tokens) => {
            let access = keep_tokens(&tokens)?;
            if let (Some(mut saved), Some(exp)) = (load(home), refresh_expiry(&tokens)) {
                saved.expires_at = Some(exp);
                let _ = save(home, &saved);
            }
            Ok(access)
        }
        Err((code, said)) if code == "invalid_grant" || code == "unauthorized_client" => {
            sign_out(home);
            Err(format!("Your company sign-in ended ({said}). Sign in again."))
        }
        Err((_, said)) => Err(format!("could not renew the company sign-in: {said}")),
    }
}

const MODEL_AUTH_BACKOFF: Duration = Duration::from_secs(180);

struct ModelListResult {
    gateway: String,
    token: String,
    finished: Instant,
    rejected: bool,
    result: Result<Vec<String>, String>,
}

impl ModelListResult {
    fn for_request(&self, gateway: &str, token: &str, started: Instant) -> Option<Result<Vec<String>, String>> {
        if self.gateway == gateway && self.token == token
            && (started <= self.finished || (self.rejected && self.finished.elapsed() < MODEL_AUTH_BACKOFF))
        {
            return Some(self.result.clone());
        }
        None
    }
}

// Serialize discovery and renewal as well as the list request so simultaneous
// callers do not create competing refreshes for the same credential.
static MODEL_LIST_REFRESH: tokio::sync::Mutex<Option<ModelListResult>> = tokio::sync::Mutex::const_new(None);

/// Asks ant-queen which models this person may use. Its refusal (no policy for their groups) is the
/// message they see.
pub async fn refresh_models(home: &Path) -> Result<Vec<String>, String> {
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
    *previous = Some(ModelListResult {
        gateway: c.gateway,
        token,
        finished: Instant::now(),
        rejected,
        result: result.clone(),
    });
    result
}

async fn fetch_models(c: &Config, token: &str, rejected: &mut bool) -> Result<Vec<String>, String> {
    let resp = http()?
        .get(format!("{}/models", c.gateway))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status();
    *rejected = matches!(status, reqwest::StatusCode::UNAUTHORIZED | reqwest::StatusCode::FORBIDDEN);
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let said = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("no reason given");
        return Err(format!("ant-queen refused (HTTP {}): {said}", status.as_u16()));
    }
    let list: Vec<String> = body
        .get("data")
        .and_then(Value::as_array)
        .map(|d| d.iter().filter_map(|m| m.get("id").and_then(Value::as_str).map(str::to_owned)).collect())
        .unwrap_or_default();
    let info: Vec<(String, ModelInfo)> = body
        .get("data")
        .and_then(Value::as_array)
        .map(|d| d.iter().filter_map(read_model_info).collect())
        .unwrap_or_default();
    *lock(&MODEL_INFO) = info;
    *lock(&MODELS) = list.clone();
    // The company's settings for the app. A failure keeps the last ones; an older ant-queen has none.
    if let Ok(resp) = http()?.get(format!("{}/client-config", c.gateway)).bearer_auth(token).send().await
        && resp.status().is_success()
        && let Ok(cfg) = resp.json::<ClientConfig>().await
    {
        *lock(&CLIENT) = Some(cfg);
    }
    Ok(list)
}

/// The MCP server name the company's connectors appear under: their tools are
/// `mcp__ant-queen__<connector>__<tool>`.
pub const MCP_SERVER: &str = "ant-queen";

/// Adds the company's connectors (ant-queen's `/v1/mcp`) to `manager` when someone is signed in.
/// build and someone is signed in. Every request carries a fresh company access token, so the
/// connection keeps working as tokens are refreshed. Which connectors and tools appear is up to
/// ant-queen (the person's access policy); one that needs the person's own account offers a
/// `<connector>__connect_account` tool until they connect it.
pub async fn add_mcp(manager: &mut crate::McpManager, home: &Path) {
    if current(home).is_none() {
        return;
    }
    let Ok(c) = Config::load() else { return };
    let home = home.to_owned();
    let token: crate::mcp::TokenSource = Arc::new(move || {
        let home = home.clone();
        Box::pin(async move { access_token(&home).await })
    });
    manager.add_with_token(MCP_SERVER, &format!("{}/mcp", c.gateway), token).await;
}

/// The company connectors this person may use, from ant-queen's `/v1/connectors`:
/// `[{name, auth, connected, account?, connect_url?}]`. `connect_url` is a personal link, valid
/// for a few minutes, that connects the person's own account.
pub async fn connectors(home: &Path) -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let resp = http()?.get(format!("{}/connectors", c.gateway)).bearer_auth(&token).send().await.map_err(|e| unreachable("ant-queen", &e))?;
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let said = body.pointer("/error/message").and_then(Value::as_str).unwrap_or("no reason given");
        return Err(format!("ant-queen refused (HTTP {}): {said}", status.as_u16()));
    }
    Ok(body.get("connectors").cloned().unwrap_or_else(|| json!([])))
}

/// Forgets this person's account for a company connector (ant-queen keeps no token for it afterwards).
pub async fn disconnect_connector(home: &Path, name: &str) -> Result<(), String> {
    if name.is_empty() || !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_') {
        return Err("not a connector name".to_owned());
    }
    discover().await?;
    let c = Config::load()?;
    let token = access_token(home).await?;
    let resp = http()?
        .delete(format!("{}/connectors/{name}/connection", c.gateway))
        .bearer_auth(&token)
        .send()
        .await
        .map_err(|e| unreachable("ant-queen", &e))?;
    match resp.status().as_u16() {
        204 | 404 => Ok(()),
        s => Err(format!("ant-queen refused (HTTP {s})")),
    }
}

/// Starts a device sign-in: returns the code to show and the page to open.
pub async fn start_sign_in() -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    // Through ant-queen when it offers it: it decides who may sign in, and the person never needs to
    // know the identity provider's address. Otherwise at the identity provider, as before.
    let (device_url, token_url, broker) = match &c.broker {
        Some(b) => (b.device.clone(), b.token.clone(), true),
        None => (c.endpoint("auth/device"), c.endpoint("token"), false),
    };
    let resp = http()?
        .post(&device_url)
        .form(&[("client_id", c.client_id.as_str()), ("scope", "openid profile email")])
        .send()
        .await
        .map_err(|e| unreachable("the company sign-in", &e))?;
    let d = oauth(resp).await.map_err(|(code, said)| format!("the company sign-in refused ({code}): {said}"))?;
    let device_code = d.get("device_code").and_then(Value::as_str).ok_or("the company sign-in returned no device code")?;
    let user_code = d.get("user_code").and_then(Value::as_str).unwrap_or("");
    let uri = d.get("verification_uri").and_then(Value::as_str).unwrap_or("");
    let complete = d.get("verification_uri_complete").and_then(Value::as_str).unwrap_or(uri);
    // The page link carries the code in its query (`?user_code=...`); only its scheme and host matter.
    // It must be on the site that started the sign-in (ant-queen, or the identity provider).
    let expected = url::Url::parse(&device_url).ok().and_then(|p| p.host_str().map(str::to_owned));
    for u in [uri, complete] {
        let parsed = url::Url::parse(u).map_err(|_| "the company sign-in returned no valid page link".to_owned())?;
        let local = matches!(parsed.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
        if !(parsed.scheme() == "https" || (parsed.scheme() == "http" && local && broker)) || parsed.host_str().map(str::to_owned) != expected {
            return Err(format!("the company sign-in returned a page on another site ({u})"));
        }
    }
    *lock(&PENDING) = Some(Pending {
        device_code: device_code.to_owned(),
        interval: Duration::from_secs(secs(&d, "interval").unwrap_or(5).clamp(1, 60)),
        until: Instant::now() + Duration::from_secs(secs(&d, "expires_in").unwrap_or(600).min(1800)),
        token_url,
        broker,
    });
    Ok(json!({"userCode": user_code, "verificationUri": uri, "verificationUriComplete": complete}))
}

/// Waits for the person to finish the device sign-in, then keeps it. Returns [`status`].
pub async fn finish_sign_in(home: &Path) -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    let http = http()?;
    let (device_code, mut interval, until, token_url, broker) = {
        let p = lock(&PENDING);
        let p = p.as_ref().ok_or("no sign-in was started")?;
        (p.device_code.clone(), p.interval, p.until, p.token_url.clone(), p.broker)
    };
    let tokens = loop {
        if Instant::now() > until {
            return Err("the sign-in code expired; try again".to_owned());
        }
        tokio::time::sleep(interval).await;
        if lock(&PENDING).as_ref().is_none_or(|p| p.device_code != device_code) {
            return Err("the sign-in was cancelled".to_owned());
        }
        let resp = http
            .post(&token_url)
            .form(&[
                ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
                ("device_code", device_code.as_str()),
                ("client_id", c.client_id.as_str()),
            ])
            .send()
            .await
            .map_err(|e| unreachable("the company sign-in", &e))?;
        match oauth(resp).await {
            Ok(t) => break t,
            Err((code, _)) if code == "authorization_pending" => {}
            Err((code, _)) if code == "slow_down" => interval += Duration::from_secs(5),
            Err((code, said)) if code == "access_denied" => {
                return Err(if broker && !said.is_empty() { format!("the sign-in was refused: {said}") } else { "the sign-in was declined".to_owned() });
            }
            Err((code, _)) if code == "expired_token" => return Err("the sign-in code expired; try again".to_owned()),
            Err((code, said)) => return Err(format!("the company sign-in refused ({code}): {said}")),
        }
    };
    *lock(&PENDING) = None;
    keep_tokens(&tokens)?;
    // The access token carries the groups mapper; the ID token the person's details. Both came straight
    // from Keycloak over TLS, so they are read, not verified; ant-queen verifies what it is sent.
    let mut all = tokens.get("access_token").and_then(Value::as_str).map(claims).unwrap_or_default();
    for (k, v) in tokens.get("id_token").and_then(Value::as_str).map(claims).unwrap_or_default() {
        all.insert(k, v);
    }
    // ant-queen's tokens carry no claims; it sends what the identity provider said alongside them.
    if let Some(sent) = tokens.get("claims").and_then(Value::as_object) {
        for (k, v) in sent {
            all.insert(k.clone(), v.clone());
        }
    }
    let saved = Saved {
        issuer: c.issuer.clone(),
        client_id: c.client_id.clone(),
        subject: all.get("sub").and_then(text).unwrap_or_default(),
        profile: profile(&all),
        expires_at: refresh_expiry(&tokens),
        signed_in_at: chrono::Utc::now().to_rfc3339(),
        broker,
    };
    save(home, &saved)?;
    *MODEL_LIST_REFRESH.lock().await = None;
    with_models_error(home, refresh_models(home).await)
}

/// [`status`], plus why the models could not be listed. Not fatal: the person is signed in even if
/// ant-queen has no policy for their groups yet; the page says why.
fn with_models_error<T>(home: &Path, models: Result<T, String>) -> Result<Value, String> {
    let mut out = status(home);
    if let Err(e) = models {
        out["modelsError"] = json!(e);
    }
    Ok(out)
}

/// The model client: ant-queen's Chat Completions with a fresh access token on every request.
pub struct CompanyClient {
    home: PathBuf,
    gateway: String,
    /// The client for the current token; rebuilt when the token changes.
    inner: Mutex<Option<(String, Arc<OpenAiClient>)>>,
}

pub fn client(c: &Config, home: &Path) -> Arc<dyn ModelClient> {
    Arc::new(CompanyClient { home: home.to_owned(), gateway: c.gateway.clone(), inner: Mutex::new(None) })
}

#[async_trait]
impl ModelClient for CompanyClient {
    async fn send(&self, request: &ModelRequest<'_>, on_delta: DeltaSink<'_>) -> Result<ModelResponse, LlmError> {
        let token = access_token(&self.home)
            .await
            .map_err(|message| LlmError::Api { status: 401, kind: "company_sign_in".into(), message, request_id: None })?;
        let client = {
            let mut inner = lock(&self.inner);
            match inner.as_ref() {
                Some((t, c)) if *t == token => c.clone(),
                _ => {
                    let c = Arc::new(OpenAiClient::new(token.clone(), &self.gateway)?);
                    *inner = Some((token, c.clone()));
                    c
                }
            }
        };
        client.send(request, on_delta).await
    }
}

/// The claims of a JWT, without checking its signature (see [`finish_sign_in`]).
fn claims(token: &str) -> Map<String, Value> {
    token
        .split('.')
        .nth(1)
        .and_then(|p| B64.decode(p.trim_end_matches('=')).ok())
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

/// Claims that are about the token, not the person.
const TOKEN_CLAIMS: &[&str] = &[
    "exp", "iat", "auth_time", "jti", "iss", "aud", "sub", "typ", "azp", "nonce", "session_state", "sid", "at_hash", "c_hash", "acr",
    "allowed-origins", "scope", "realm_access", "resource_access", "email_verified",
];

fn text(v: &Value) -> Option<String> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(s.trim().chars().take(300).collect()),
        Value::Number(n) => Some(n.to_string()),
        Value::Array(a) => a.first().and_then(text),
        _ => None,
    }
}

fn list(v: Option<&Value>) -> Vec<String> {
    match v {
        Some(Value::Array(a)) => a.iter().filter_map(text).map(|g| g.trim_start_matches('/').to_owned()).take(100).collect(),
        Some(v) => text(v).into_iter().collect(),
        None => Vec::new(),
    }
}

const NAME: &[&str] = &["name", "display_name", "displayName", "full_name"];
const EMAIL: &[&str] = &["email", "mail"];
const USERNAME: &[&str] = &["preferred_username", "username"];
const EMPLOYEE: &[&str] = &["employee_id", "employeeId", "employee_number", "employeeNumber", "emp_id", "staff_id"];
const DEPARTMENT: &[&str] = &["department", "dept", "division", "org_unit", "organization"];
const TITLE: &[&str] = &["title", "job_title", "position"];

/// The person, from the tokens' claims.
fn profile(all: &Map<String, Value>) -> Profile {
    let pick = |keys: &[&str]| keys.iter().find_map(|k| all.get(*k).and_then(text));
    let mut out = Profile {
        name: pick(NAME).or_else(|| match (pick(&["given_name"]), pick(&["family_name"])) {
            (Some(g), Some(f)) => Some(format!("{g} {f}")),
            (g, f) => g.or(f),
        }),
        email: pick(EMAIL),
        username: pick(USERNAME),
        employee_id: pick(EMPLOYEE),
        department: pick(DEPARTMENT),
        title: pick(TITLE),
        groups: list(all.get("groups")),
        roles: list(all.get("realm_access").and_then(|r| r.get("roles"))),
        other: Map::new(),
    };
    out.roles.retain(|r| !r.starts_with("default-roles-") && r != "offline_access" && r != "uma_authorization");
    let used = |k: &str| {
        [NAME, EMAIL, USERNAME, EMPLOYEE, DEPARTMENT, TITLE].iter().any(|keys| keys.contains(&k))
            || matches!(k, "given_name" | "family_name" | "groups")
    };
    for (k, v) in all {
        if TOKEN_CLAIMS.contains(&k.as_str()) || used(k) || k.contains("token") || k.contains("key") || k.contains("secret") {
            continue;
        }
        if let Some(t) = text(v) {
            out.other.insert(k.clone(), Value::String(t));
        }
        if out.other.len() >= 30 {
            break;
        }
    }
    out
}

/// What the agent is told about the person it works for.
pub fn render_profile(p: &Profile) -> String {
    // Email stays: the agent uses it as the person's address (git author, "send as me").
    let lines: Vec<_> = [("Name", &p.name), ("Email", &p.email), ("Department", &p.department), ("Title", &p.title)]
        .into_iter()
        .filter_map(|(label, value)| {
            let value = value.as_deref()?.split_whitespace().collect::<Vec<_>>().join(" ");
            (!value.is_empty()).then(|| format!("- {label}: {value}"))
        })
        .collect();
    if lines.is_empty() {
        return String::new();
    }
    format!(
        "\n\n# Who you are working for\n\
         These details come from the company's directory. Use them when relevant to the user's work. \
         Permissions are checked separately.\n{}",
        lines.join("\n")
    )
}

/// Cancels the pending device sign-in.
pub fn cancel_sign_in() {
    *lock(&PENDING) = None;
}

/// Refreshes discovery and account models for any frontend.
pub async fn refresh_status(home: &Path) -> Result<Value, String> {
    let found = discover().await;
    if current(home).is_some() {
        return with_models_error(home, refresh_models(home).await);
    }
    let mut out = status(home);
    if let Err(e) = found {
        out["configError"] = json!(e);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {

    #[test]
    fn model_list_reuses_overlapping_results_and_backs_off_auth_rejections() {
        let finished = Instant::now();
        let after = finished + Duration::from_millis(1);
        let mut recent = ModelListResult {
            gateway: "https://gateway.example/v1".into(),
            token: "current".into(),
            finished,
            rejected: false,
            result: Ok(vec!["model".into()]),
        };
        let request = |recent: &ModelListResult, token, at| recent.for_request("https://gateway.example/v1", token, at);
        assert_eq!(request(&recent, "current", finished), Some(Ok(vec!["model".into()])));
        assert_eq!(request(&recent, "current", after), None);
        recent.rejected = true;
        recent.result = Err("HTTP 403".into());
        assert_eq!(request(&recent, "current", after), Some(Err("HTTP 403".into())));
        assert_eq!(request(&recent, "new", after), None);
        recent.finished -= MODEL_AUTH_BACKOFF;
        assert_eq!(request(&recent, "current", after), None);
    }
    use super::*;

    fn jwt(claims: Value) -> String {
        format!("x.{}.y", B64.encode(claims.to_string()))
    }

    #[test]
    fn client_config_carries_the_tool_set_and_older_queens_omit_it() {
        let c: ClientConfig = serde_json::from_str(r#"{"max_mode":"plan","tools":{"allow":["read_file","grep"],"deny":["shell"]}}"#).unwrap();
        assert_eq!((c.tools.allow.as_slice(), c.tools.deny.as_slice()), (&["read_file".to_owned(), "grep".to_owned()][..], &["shell".to_owned()][..]));
        let old: ClientConfig = serde_json::from_str(r#"{"max_mode":"plan"}"#).unwrap();
        assert!(old.tools.allow.is_empty() && old.tools.deny.is_empty(), "no tool set means every tool, as before");
    }

    #[tokio::test]
    async fn explains_why_a_request_never_arrived() {
        // Straight out, so a proxy set on the machine running the tests cannot change the error.
        let c = reqwest::Client::builder().no_proxy().timeout(Duration::from_secs(20)).build().unwrap();
        let refused = c.get("http://127.0.0.1:1/").send().await.unwrap_err();
        let msg = unreachable("ant-queen", &refused);
        assert!(msg.starts_with("could not reach ant-queen: "), "{msg}");
        assert!(msg.contains("refused the connection"), "{msg}");
        let missing = c.get("https://no-such-host.invalid/").send().await.unwrap_err();
        let msg = unreachable("ant-queen", &missing);
        assert!(msg.contains("cannot find no-such-host.invalid"), "{msg}");
    }

    #[test]
    fn reads_the_person_and_drops_token_claims() {
        let token = jwt(json!({
            "sub": "u1", "exp": 1, "iss": "https://sso", "name": "Somchai Jaidee", "email": "s@corp", "preferred_username": "015298",
            "groups": ["/digital/dev", "/all"], "realm_access": {"roles": ["default-roles-srt", "developer"]}, "department": "Digital",
            "employeeNumber": "015298", "access_token": "nope", "locale": "th",
        }));
        let p = profile(&claims(&token));
        assert_eq!(p.name.as_deref(), Some("Somchai Jaidee"));
        assert_eq!(p.employee_id.as_deref(), Some("015298"));
        assert_eq!(p.groups, ["digital/dev", "all"]);
        assert_eq!(p.roles, ["developer"]);
        assert_eq!(p.other.get("locale").and_then(Value::as_str), Some("th"));
        assert!(!p.other.contains_key("access_token") && !p.other.contains_key("exp") && !p.other.contains_key("sub"));
        let text = render_profile(&p);
        assert!(text.contains("Somchai Jaidee") && text.contains("Email: s@corp") && text.contains("Department: Digital"));
        for omitted in ["015298", "/digital/dev", "developer", "locale", "nope"] {
            assert!(!text.contains(omitted), "{text}");
        }
    }

    /// Live: ant's own requests through a running ant-queen.
    /// `ANT_QUEEN_TEST_URL=http://localhost:8080/v1 ANT_QUEEN_TEST_KEY=gw_... cargo test -p ant-core -- --ignored queen`
    #[tokio::test]
    #[ignore = "needs a running ant-queen"]
    async fn queen_takes_ant_requests() {
        use crate::types::{ContentBlock, Message, Role, ToolSpec};
        let url = std::env::var("ANT_QUEEN_TEST_URL").unwrap();
        let key = std::env::var("ANT_QUEEN_TEST_KEY").unwrap();
        let model = std::env::var("ANT_QUEEN_TEST_MODEL").unwrap_or_else(|_| "chat-fast".into());
        let client = OpenAiClient::new(key, &url).unwrap();
        let tools = vec![ToolSpec { name: "read_file".into(), description: "Read a file".into(), input_schema: json!({"type": "object", "properties": {"path": {"type": "string"}}}) }];
        let seen = Mutex::new(String::new());
        let sink = |d: crate::llm::StreamDelta<'_>| {
            if let crate::llm::StreamDelta::Text(t) = d {
                lock(&seen).push_str(t);
            }
        };
        let first = vec![Message { role: Role::User, content: vec![ContentBlock::Text { text: "read a.rs".into() }] }];
        let req = ModelRequest { model: &model, max_tokens: 256, system: "You are ant.", messages: &first, tools: &tools, thinking_budget: None };
        let r1 = client.send(&req, &sink).await.expect("first turn");
        println!("1: {:?} {:?}", r1.stop_reason, r1.content);
        // A tool call and its result, as the agent sends them on the next step.
        let mut convo = first.clone();
        convo.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse { id: "call_1".into(), name: "read_file".into(), input: json!({"path": "a.rs"}) }],
        });
        convo.push(Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult { tool_use_id: "call_1".into(), content: "fn main() {}".into(), is_error: false, attachments: vec![] }],
        });
        let req = ModelRequest { messages: &convo, ..req };
        let r2 = client.send(&req, &sink).await.expect("turn with a tool result");
        println!("2: {:?} {:?} usage={:?}", r2.stop_reason, r2.content, r2.usage);
    }

    #[test]
    fn reads_queens_own_sign_in_endpoints_only_on_its_host() {
        let ok = json!({
            "device_authorization_endpoint": "https://queen.example/auth/device",
            "token_endpoint": "https://queen.example/auth/token",
            "revocation_endpoint": "https://queen.example/auth/revoke",
        });
        let b = read_broker(&ok, "https://queen.example/v1").expect("endpoints on the gateway's host");
        assert_eq!(b.token, "https://queen.example/auth/token");
        assert_eq!(b.revoke.as_deref(), Some("https://queen.example/auth/revoke"));
        // Both the device and token endpoints are needed.
        assert!(read_broker(&json!({"token_endpoint": "https://queen.example/auth/token"}), "https://queen.example/v1").is_none());
        // Another host, or plain HTTP to a remote host, is ignored, so discovery cannot redirect the sign-in.
        let other = json!({"device_authorization_endpoint": "https://evil.example/d", "token_endpoint": "https://evil.example/t"});
        assert!(read_broker(&other, "https://queen.example/v1").is_none());
        let plain = json!({"device_authorization_endpoint": "http://queen.example/d", "token_endpoint": "http://queen.example/t"});
        assert!(read_broker(&plain, "https://queen.example/v1").is_none());
        // An unpublished revocation endpoint is fine.
        let no_revoke = json!({"device_authorization_endpoint": "https://queen.example/d", "token_endpoint": "https://queen.example/t"});
        assert!(read_broker(&no_revoke, "https://queen.example/v1").is_some_and(|b| b.revoke.is_none()));
    }

    #[test]
    fn only_https_or_a_local_gateway() {
        assert!(plain_url("g", "https://queen.corp/v1").is_ok());
        assert!(plain_url("g", "http://localhost:8080/v1").is_ok());
        assert!(plain_url("g", "http://queen.corp/v1").is_err());
        assert!(plain_url("g", "https://u:p@queen.corp/v1").is_err());
    }

    #[test]
    fn reads_model_info_and_company_limits() {
        let (id, info) = read_model_info(&json!({"id": "SRT-V1", "context_window": 32768, "images": false, "thinking": true, "thinking_budget": 500, "default_max_tokens": 800})).unwrap();
        assert_eq!(id, "SRT-V1");
        assert_eq!((info.context_window, info.images, info.pdf, info.thinking), (Some(32768), Some(false), None, Some(true)));
        assert_eq!((info.thinking_budget, info.default_max_tokens), (Some(500), Some(800)));

        // One test, because these read the shared company settings.
        *lock(&CLIENT) = None;
        assert_eq!(allowed_mode(PermissionMode::Auto), PermissionMode::Auto);
        assert_eq!(notice(), None);
        *lock(&CLIENT) = Some(ClientConfig { max_mode: "accept-edits".into(), retention_days: 30, capture_encryption: true, ..Default::default() });
        assert_eq!(allowed_mode(PermissionMode::Auto), PermissionMode::AcceptEdits);
        assert_eq!(allowed_mode(PermissionMode::Plan), PermissionMode::Plan);
        assert_eq!(notice().as_deref(), Some("Conversations through the company gateway are recorded, encrypted, and kept for 30 days."));
        *lock(&CLIENT) = Some(ClientConfig { max_mode: "plan".into(), notice: "Read the policy.".into(), ..Default::default() });
        assert_eq!(allowed_mode(PermissionMode::Default), PermissionMode::Plan);
        assert_eq!(notice().as_deref(), Some("Read the policy."));
        *lock(&CLIENT) = None;
    }

    #[test]
    fn only_ask_lets_a_command_leave_the_sandbox() {
        let said = |text: &str| serde_json::from_value::<ClientConfig>(json!({"sandbox_outside": text})).unwrap();
        assert!(said("ask").may_run_outside_sandbox());
        assert!(said(" Ask ").may_run_outside_sandbox());
        for text in ["never", "", "always", "yes"] {
            assert!(!said(text).may_run_outside_sandbox(), "{text:?} keeps commands inside");
        }
        let older_queen: ClientConfig = serde_json::from_value(json!({"sandbox": "low"})).unwrap();
        assert!(!older_queen.may_run_outside_sandbox(), "a queen that says nothing keeps commands inside");
    }
}
