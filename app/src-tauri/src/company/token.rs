//! The sign-in's tokens. The refresh token is kept in a [`TokenStore`] (the system credential store in the app, a
//! memory one in tests); access tokens live only in memory and are renewed shortly before they expire. Neither goes
//! into a file, a session or the model's context.

use std::path::Path;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::account::{load, save, sign_out};
use super::lock;
use super::settings::{Config, discover, http, unreachable};

/// Renew an access token this long before it expires.
const EARLY: Duration = Duration::from_secs(60);

/// Keeps one secret: the refresh token ant-queen's sign-in returned.
pub trait TokenStore: Send + Sync {
    /// The saved token, or `None` when there is none (or it cannot be read).
    fn load(&self) -> Option<String>;
    /// Saves, or replaces, the token.
    fn save(&self, token: &str) -> Result<(), String>;
    /// Removes the token. Removing one that is not there is not an error.
    fn clear(&self) -> Result<(), String>;
}

/// A store that keeps the token in memory only.
#[derive(Debug, Default)]
pub struct MemoryTokenStore(Mutex<Option<String>>);

impl TokenStore for MemoryTokenStore {
    fn load(&self) -> Option<String> {
        lock(&self.0).clone()
    }

    fn save(&self, token: &str) -> Result<(), String> {
        *lock(&self.0) = Some(token.to_owned());
        Ok(())
    }

    fn clear(&self) -> Result<(), String> {
        *lock(&self.0) = None;
        Ok(())
    }
}

/// The refresh token in the operating system's credential store (Windows Credential Manager, macOS Keychain, the
/// Secret Service on Linux), so it never sits in a file as plain text.
#[derive(Debug, Default, Clone, Copy)]
pub struct OsTokenStore;

const SERVICE: &str = "ant-code";
const ACCOUNT: &str = "company-refresh";

fn entry() -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(SERVICE, ACCOUNT)
}

impl TokenStore for OsTokenStore {
    fn load(&self) -> Option<String> {
        match entry().and_then(|e| e.get_password()) {
            Ok(t) if !t.trim().is_empty() => Some(t.trim().to_owned()),
            Ok(_) | Err(keyring::Error::NoEntry) => None,
            Err(e) => {
                eprintln!("could not read the sign-in from the credential store: {e}");
                None
            }
        }
    }

    fn save(&self, token: &str) -> Result<(), String> {
        entry().and_then(|e| e.set_password(token.trim())).map_err(|e| format!("the system credential store could not save it: {e}"))
    }

    fn clear(&self) -> Result<(), String> {
        match entry().and_then(|e| e.delete_credential()) {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("the system credential store could not remove it: {e}")),
        }
    }
}

static STORE: RwLock<Option<Arc<dyn TokenStore>>> = RwLock::new(None);

/// Makes `store` the place the refresh token is kept, from now on. Call it once at start-up, before signing in.
pub fn use_token_store(store: Arc<dyn TokenStore>) {
    *STORE.write().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(store);
}

/// The store in use: the one given to [`use_token_store`], else a memory one.
pub(super) fn store() -> Arc<dyn TokenStore> {
    if let Some(s) = STORE.read().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref() {
        return s.clone();
    }
    let mut w = STORE.write().unwrap_or_else(std::sync::PoisonError::into_inner);
    w.get_or_insert_with(|| Arc::new(MemoryTokenStore::default())).clone()
}

/// The access token in memory and when it stops working.
static ACCESS: Mutex<Option<(String, Instant)>> = Mutex::new(None);
/// Held while a refresh token is being used, so simultaneous callers renew once and signing out waits for it.
pub(super) static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// Forgets the access token in memory.
pub(super) fn forget_access() {
    *lock(&ACCESS) = None;
}

/// A token endpoint's answer: the JSON, or the OAuth error code and its description.
pub(super) async fn oauth(resp: reqwest::Response) -> Result<Value, (String, String)> {
    let status = resp.status();
    let body: Value = resp.json().await.unwrap_or(Value::Null);
    if status.is_success() {
        return Ok(body);
    }
    let code = body.get("error").and_then(Value::as_str).unwrap_or("http_error").to_owned();
    let said = body.get("error_description").and_then(Value::as_str).map_or_else(|| format!("HTTP {}", status.as_u16()), str::to_owned);
    Err((code, said))
}

pub(super) fn secs(v: &Value, key: &str) -> Option<u64> {
    v.get(key).and_then(Value::as_u64)
}

/// Keeps what a token response gave: the refresh token (the token store), the access token (memory).
pub(super) fn keep_tokens(tokens: &Value) -> Result<String, String> {
    let access = tokens.get("access_token").and_then(Value::as_str).filter(|t| !t.is_empty()).ok_or("the sign-in returned no access token")?;
    if let Some(refresh) = tokens.get("refresh_token").and_then(Value::as_str).filter(|t| !t.is_empty()) {
        store().save(refresh).map_err(|e| format!("could not keep the sign-in: {e}"))?;
    }
    let life = Duration::from_secs(secs(tokens, "expires_in").unwrap_or(300));
    *lock(&ACCESS) = Some((access.to_owned(), Instant::now() + life));
    Ok(access.to_owned())
}

/// When the refresh token runs out, from a token response (RFC 3339); 0 means an offline token that does not.
pub(super) fn refresh_expiry(tokens: &Value) -> Option<String> {
    secs(tokens, "refresh_expires_in")
        .filter(|s| *s > 0)
        .and_then(|s| i64::try_from(s).ok())
        .map(|s| (chrono::Utc::now() + chrono::Duration::seconds(s)).to_rfc3339())
}

fn fresh() -> Option<String> {
    lock(&ACCESS).clone().filter(|(_, until)| *until > Instant::now() + EARLY).map(|(token, _)| token)
}

/// A working access token: the one in memory, else a fresh one from the refresh token. A refused refresh (signed
/// out elsewhere, session ended, account disabled) signs out here too.
pub async fn access_token(home: &Path) -> Result<String, String> {
    if let Some(token) = fresh() {
        return Ok(token);
    }
    let _refresh = REFRESH.lock().await;
    if let Some(token) = fresh() {
        return Ok(token);
    }
    discover().await?;
    let c = Config::load()?;
    let refresh = store().load().ok_or("Sign in with your company account to use Ant Code.")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_store_round_trip() {
        let s = MemoryTokenStore::default();
        assert_eq!(s.load(), None);
        s.save("a").unwrap();
        s.save("b").unwrap();
        assert_eq!(s.load().as_deref(), Some("b"));
        s.clear().unwrap();
        s.clear().unwrap();
        assert_eq!(s.load(), None);
    }
}
