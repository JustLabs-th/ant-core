//! Where ant-queen is and how to sign in to it. The one address the app needs is the gateway: from the machine's
//! `queen.toml`, which IT deploys and ant-queen exports (`ant_link::queen_file`), else the one fixed when the app
//! was built (`ANT_COMPANY_GATEWAY`, see `scripts/company.env`). The sign-in settings (issuer, client, ant-queen's
//! own sign-in endpoints) are read from ant-queen's discovery document, so they are set in one place.
//! `ANT_COMPANY_*` variables at run time still override what the machine, the build and ant-queen say.

use std::sync::Mutex;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::lock;

/// What the build fixed, the gateway above all, and the address the machine's `queen.toml` gives. Environment
/// variables (`ANT_COMPANY_*`) still win at run time.
#[derive(Debug, Clone, Default)]
pub struct Defaults {
    /// Queen's address from this machine's `queen.toml`: `None` without one, an error for one that cannot be used.
    pub machine: Option<Result<String, String>>,
    /// `ANT_COMPANY_GATEWAY`: ant-queen, up to and including `/v1`.
    pub gateway: Option<&'static str>,
    /// `ANT_COMPANY_ISSUER`: overrides the sign-in server ant-queen names.
    pub issuer: Option<&'static str>,
    /// `ANT_COMPANY_CLIENT_ID`: overrides the sign-in client ant-queen names.
    pub client_id: Option<&'static str>,
    /// `ANT_COMPANY_MODEL`: the model alias to start with.
    pub model: Option<&'static str>,
}

impl Defaults {
    /// The `ANT_COMPANY_*` variables as they were when the app was built.
    pub fn from_build() -> Self {
        Self {
            gateway: option_env!("ANT_COMPANY_GATEWAY"),
            issuer: option_env!("ANT_COMPANY_ISSUER"),
            client_id: option_env!("ANT_COMPANY_CLIENT_ID"),
            model: option_env!("ANT_COMPANY_MODEL"),
            machine: None,
        }
    }

    /// What the build fixed and what this machine's `queen.toml` says.
    pub fn for_this_machine() -> Self {
        Self { machine: ant_link::queen_file::on_this_machine().transpose(), ..Self::from_build() }
    }
}

static DEFAULTS: Mutex<Defaults> = Mutex::new(Defaults { machine: None, gateway: None, issuer: None, client_id: None, model: None });

/// Sets what this build knows; call it once at start-up, before anything else here.
pub fn set_defaults(defaults: Defaults) {
    *lock(&DEFAULTS) = defaults;
}

/// The variable `name`, else the built-in value `built` picks from the defaults.
fn setting(name: &str, built: fn(&Defaults) -> Option<&'static str>) -> Option<String> {
    let fallback = built(&lock(&DEFAULTS));
    std::env::var(name).ok().or_else(|| fallback.map(str::to_owned)).map(|v| v.trim().to_owned()).filter(|v| !v.is_empty())
}

const NO_GATEWAY: &str = "this app does not know where Ant Queen is: ask IT to deploy queen.toml (exported from Ant Queen) on this machine";

/// Which gateway the app uses: `ANT_COMPANY_GATEWAY` at run time (a developer's override), else the machine's
/// `queen.toml` (IT), else the one the build fixed. A `queen.toml` that cannot be used is an error, not a reason to
/// fall back to the build's address, which may be the company's old one.
fn pick_gateway(run_time: Option<String>, machine: Option<Result<String, String>>, built: Option<&str>) -> Result<Option<String>, String> {
    if let Some(gateway) = run_time {
        return Ok(Some(gateway));
    }
    if let Some(queen) = machine {
        return queen.map(|queen| Some(format!("{queen}/v1")));
    }
    Ok(built.map(str::to_owned))
}

/// The gateway, up to and including `/v1`, without a trailing slash; `None` when nothing names one.
fn gateway() -> Result<Option<String>, String> {
    let (machine, built) = {
        let defaults = lock(&DEFAULTS);
        (defaults.machine.clone(), defaults.gateway)
    };
    let run_time = std::env::var("ANT_COMPANY_GATEWAY").ok().map(|v| v.trim().to_owned()).filter(|v| !v.is_empty());
    Ok(pick_gateway(run_time, machine, built)?.map(|g| g.trim_end_matches('/').to_owned()))
}

#[derive(Debug, Clone)]
pub struct Config {
    pub issuer: String,
    pub client_id: String,
    /// Where to sign in when ant-queen does it for us (its own device-code endpoints); `None` for a queen that
    /// publishes none, which is signed in to through the identity provider directly.
    pub broker: Option<Broker>,
    /// ant-queen, up to and including `/v1`.
    pub gateway: String,
    /// The model alias to start with; else the first one ant-queen allows.
    pub model: Option<String>,
}

/// ant-queen's own sign-in endpoints, from its discovery document (docs/login-broker.md in ant-queen).
#[derive(Debug, Clone, PartialEq)]
pub struct Broker {
    pub device: String,
    pub token: String,
    pub revoke: Option<String>,
}

/// Reads the broker endpoints from ant-queen's discovery document: `None` when it publishes none (an older queen,
/// signed in to through the identity provider). Published endpoints must be plain HTTPS on the gateway's own host,
/// so a discovery document cannot send the sign-in elsewhere; ones that are not are an error, not a reason to
/// fall back to the identity provider, which would skip ant-queen's own sign-in rules without anyone noticing.
fn read_broker(body: &Value, gateway: &str) -> Result<Option<Broker>, String> {
    let named = |key: &str| body.get(key).and_then(Value::as_str).filter(|u| !u.is_empty());
    let (Some(device), Some(token)) = (named("device_authorization_endpoint"), named("token_endpoint")) else {
        return Ok(None);
    };
    let host = url::Url::parse(gateway).ok().and_then(|u| u.host_str().map(str::to_owned)).ok_or("the gateway URL has no host")?;
    let check = |u: &str| -> Result<String, String> {
        let elsewhere = url::Url::parse(u).ok().and_then(|p| p.host_str().map(str::to_owned)).unwrap_or_default();
        if plain_url("sign-in", u).is_err() || elsewhere != host {
            return Err(format!(
                "ant-queen names its sign-in at {u}, but this app reaches ant-queen at {host}. Ask the ant-queen administrator to set public_url to https://{host}."
            ));
        }
        Ok(u.to_owned())
    };
    let revoke = named("revocation_endpoint").map(check).transpose()?;
    Ok(Some(Broker { device: check(device)?, token: check(token)?, revoke }))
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
            gateway: gateway()?.ok_or(NO_GATEWAY)?,
            model: setting("ANT_COMPANY_MODEL", |d| d.model),
        };
        plain_url("sign-in", &c.issuer)?;
        plain_url("gateway", &c.gateway)?;
        Ok(c)
    }

    /// An OpenID Connect endpoint of the identity provider.
    pub fn endpoint(&self, route: &str) -> String {
        format!("{}/protocol/openid-connect/{route}", self.issuer)
    }
}

/// What ant-queen says about signing in, from its discovery document.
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

/// The broker's revocation endpoint, when ant-queen published one.
pub(super) fn revoke_endpoint() -> Option<String> {
    lock(&FOUND).as_ref().and_then(|f| f.broker.as_ref()).and_then(|b| b.revoke.clone())
}

/// Reads the sign-in settings from ant-queen when the build does not carry them. Cheap once done, so every entry
/// point calls it first.
pub async fn discover() -> Result<(), String> {
    if lock(&FOUND).as_ref().is_some_and(|f| f.broker.is_some() || f.checked.elapsed() < RECHECK) {
        return Ok(());
    }
    // A build that carries the issuer and client still asks ant-queen for its sign-in endpoints, but an answer it
    // cannot get is not an error: it signs in through the identity provider as before.
    let baked = setting("ANT_COMPANY_ISSUER", |d| d.issuer).zip(setting("ANT_COMPANY_CLIENT_ID", |d| d.client_id));
    let gateway = match (gateway()?, &baked) {
        (Some(g), _) => g,
        (None, Some(_)) => return Ok(()),
        (None, None) => return Err(NO_GATEWAY.to_owned()),
    };
    let gateway = gateway.as_str();
    plain_url("gateway", gateway)?;
    let base = gateway.strip_suffix("/v1").unwrap_or(gateway);
    // `<gateway>/discovery` first: proxies in front of ant-queen often forward only /v1/*. Then the well-known
    // path, which older ant-queen versions serve alone.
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
    let broker = read_broker(&body, gateway)?;
    *lock(&FOUND) = Some(Found { issuer, client_id, broker, checked: Instant::now() });
    Ok(())
}

/// The HTTP client for ant-queen and the sign-in: no redirects, so nothing is sent where it was not addressed.
pub(super) fn http() -> Result<reqwest::Client, String> {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| e.to_string())
}

/// Why a request never got an answer, in words a person can act on. reqwest's own text is only "error sending
/// request for url (...)"; the real cause (DNS, certificate, proxy, refused) sits in its `source()` chain.
pub(super) fn unreachable(what: &str, e: &reqwest::Error) -> String {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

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
    fn reads_queens_own_sign_in_endpoints_only_on_its_host() {
        let ok = json!({
            "device_authorization_endpoint": "https://queen.example/auth/device",
            "token_endpoint": "https://queen.example/auth/token",
            "revocation_endpoint": "https://queen.example/auth/revoke",
        });
        let b = read_broker(&ok, "https://queen.example/v1").unwrap().expect("endpoints on the gateway's host");
        assert_eq!(b.token, "https://queen.example/auth/token");
        assert_eq!(b.revoke.as_deref(), Some("https://queen.example/auth/revoke"));
        // Without both the device and token endpoints there is no broker: an older queen, signed in to elsewhere.
        assert_eq!(read_broker(&json!({"token_endpoint": "https://queen.example/auth/token"}), "https://queen.example/v1"), Ok(None));
        assert_eq!(read_broker(&json!({"issuer": "https://sso.example"}), "https://queen.example/v1"), Ok(None));
        // Another host, or plain HTTP to a remote host, is refused, never followed nor silently skipped.
        let other = json!({"device_authorization_endpoint": "https://evil.example/d", "token_endpoint": "https://evil.example/t"});
        let said = read_broker(&other, "https://queen.example/v1").unwrap_err();
        assert!(said.contains("evil.example") && said.contains("public_url to https://queen.example"), "{said}");
        let plain = json!({"device_authorization_endpoint": "http://queen.example/d", "token_endpoint": "http://queen.example/t"});
        assert!(read_broker(&plain, "https://queen.example/v1").is_err());
        let wrong_revoke = json!({"device_authorization_endpoint": "https://queen.example/d", "token_endpoint": "https://queen.example/t", "revocation_endpoint": "https://evil.example/r"});
        assert!(read_broker(&wrong_revoke, "https://queen.example/v1").is_err());
        // An unpublished revocation endpoint is fine.
        let no_revoke = json!({"device_authorization_endpoint": "https://queen.example/d", "token_endpoint": "https://queen.example/t"});
        assert!(read_broker(&no_revoke, "https://queen.example/v1").unwrap().is_some_and(|b| b.revoke.is_none()));
    }

    #[test]
    fn the_machines_queen_file_beats_the_build_and_a_developers_variable_beats_both() {
        let it = Some(Ok("https://queen.new".to_owned()));
        let built = Some("https://queen.old/v1");
        assert_eq!(pick_gateway(None, it.clone(), built), Ok(Some("https://queen.new/v1".to_owned())));
        assert_eq!(pick_gateway(Some("http://localhost:8080/v1".into()), it, built), Ok(Some("http://localhost:8080/v1".to_owned())));
        assert_eq!(pick_gateway(None, None, built), Ok(Some("https://queen.old/v1".to_owned())));
        assert_eq!(pick_gateway(None, None, None), Ok(None));
    }

    #[test]
    fn a_broken_queen_file_is_not_passed_over_for_the_builds_address() {
        let broken = Some(Err("queen.toml cannot be used".to_owned()));
        assert_eq!(pick_gateway(None, broken, Some("https://queen.old/v1")), Err("queen.toml cannot be used".to_owned()));
    }

    #[test]
    fn only_https_or_a_local_gateway() {
        assert!(plain_url("g", "https://queen.corp/v1").is_ok());
        assert!(plain_url("g", "http://localhost:8080/v1").is_ok());
        assert!(plain_url("g", "http://queen.corp/v1").is_err());
        assert!(plain_url("g", "https://u:p@queen.corp/v1").is_err());
    }
}
