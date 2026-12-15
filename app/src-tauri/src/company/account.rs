//! Who is signed in. The person signs in with the company's identity provider through an OAuth device code (the
//! app shows a short code, the browser does the sign-in), through ant-queen when it offers its own endpoints.
//! `~/.ant/company.json` keeps who signed in (name, email, employee id, department, groups, roles...), never a token.

use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::catalog::{self, models, notice, refresh_models};
use super::lock;
use super::settings::{Config, discover, http, revoke_endpoint, unreachable};
use super::token::{self, REFRESH, keep_tokens, oauth, refresh_expiry, secs};

const FILE: &str = "company.json";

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
    /// When the refresh token runs out (RFC 3339); `None` when the identity provider did not say.
    #[serde(default)]
    pub expires_at: Option<String>,
    pub signed_in_at: String,
    /// Signed in through ant-queen's own endpoints, so the refresh token is ant-queen's. Older sign-ins (through
    /// the identity provider directly) keep refreshing there until they end.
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

pub(super) fn load(home: &Path) -> Option<Saved> {
    serde_json::from_str(&std::fs::read_to_string(path(home)).ok()?).ok()
}

pub(super) fn save(home: &Path, saved: &Saved) -> Result<(), String> {
    let body = serde_json::to_string_pretty(saved).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(home).map_err(|e| e.to_string())?;
    let tmp = path(home).with_extension("json.tmp");
    std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, path(home))).map_err(|e| format!("could not save the sign-in: {e}"))
}

/// The signed-in person, when their sign-in is for this build's identity provider and has not run out.
pub fn current(home: &Path) -> Option<Saved> {
    let config = Config::load().ok()?;
    let saved = load(home)?;
    if saved.expired() || saved.issuer != config.issuer || saved.client_id != config.client_id {
        return None;
    }
    token::store().load()?;
    Some(saved)
}

/// For the window: who is signed in, and what ant-queen allows them.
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
    })
}

/// Signs out here: the profile, the refresh token and what ant-queen said are forgotten.
pub fn sign_out(home: &Path) {
    let _ = std::fs::remove_file(path(home));
    let _ = token::store().clear();
    token::forget_access();
    catalog::forget();
}

/// Signs out here and, when the sign-in was made through ant-queen, ends it there too, so the token stops working
/// at once. A failure to reach ant-queen does not stop signing out here.
pub async fn sign_out_remote(home: &Path) {
    cancel_sign_in();
    let _refresh = REFRESH.lock().await;
    let revoke = load(home).filter(|s| s.broker).and_then(|_| revoke_endpoint());
    let refresh = token::store().load();
    if let (Some(url), Some(token), Ok(c)) = (revoke, refresh, http()) {
        let _ = c.post(url).form(&[("token", token.as_str())]).send().await;
    }
    sign_out(home);
}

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

/// Starts a device sign-in: returns the code to show and the page to open.
pub async fn start_sign_in() -> Result<Value, String> {
    discover().await?;
    let c = Config::load()?;
    // Through ant-queen when it offers it: it decides who may sign in, and the person never needs to know the
    // identity provider's address. Otherwise at the identity provider, as before.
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
    // The page link carries the code in its query (`?user_code=...`); only its scheme and host matter. It must be
    // on the site that started the sign-in (ant-queen, or the identity provider).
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
    let refresh_guard = REFRESH.lock().await;
    {
        let mut pending = lock(&PENDING);
        if pending.as_ref().is_none_or(|p| p.device_code != device_code) {
            return Err("the sign-in was cancelled".to_owned());
        }
        *pending = None;
    }
    if !tokens.get("refresh_token").and_then(Value::as_str).is_some_and(|token| !token.trim().is_empty()) {
        return Err("The company sign-in returned no refresh token. Sign in again.".into());
    }
    keep_tokens(&tokens)?;
    // The access token carries the groups mapper; the ID token the person's details. Both came straight from the
    // identity provider over TLS, so they are read, not verified; ant-queen verifies what it is sent.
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
    if let Err(error) = save(home, &saved) {
        sign_out(home);
        return Err(error);
    }
    drop(refresh_guard);
    catalog::forget_recent_list().await;
    with_models_error(home, refresh_models(home).await)
}

/// Cancels the pending device sign-in.
pub fn cancel_sign_in() {
    *lock(&PENDING) = None;
}

/// Refreshes discovery and the models this person may use, for the window.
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

/// [`status`], plus why the models could not be listed. Not fatal: the person is signed in even if ant-queen has no
/// policy for their groups yet; the window says why.
fn with_models_error<T>(home: &Path, models: Result<T, String>) -> Result<Value, String> {
    let mut out = status(home);
    if let Err(e) = models {
        out["modelsError"] = json!(e);
    }
    Ok(out)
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

#[cfg(test)]
mod tests {
    use super::*;

    fn jwt(claims: Value) -> String {
        format!("x.{}.y", B64.encode(claims.to_string()))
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
    }
}
