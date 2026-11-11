//! The API key in the operating system's credential store (Windows
//! Credential Manager, macOS Keychain, the Secret Service on Linux), so it
//! does not have to sit in `settings.json` as plain text.
//!
//! One key is kept, under the service `ant-code` and the account `api-key`.
//! It is used when `settings.json` has no `api.api_key` (see
//! [`crate::llm::resolve_credentials`]).

use thiserror::Error;

const SERVICE: &str = "ant-code";
const ACCOUNT: &str = "api-key";

#[derive(Debug, Error)]
#[error("the system credential store could not {action} the API key")]
pub struct KeychainError {
    action: &'static str,
    #[source]
    source: keyring::Error,
}

fn entry() -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(SERVICE, ACCOUNT)
}

/// A registered provider's key is kept under `api-key:<id>`.
fn provider_entry(id: &str) -> Result<keyring::Entry, keyring::Error> {
    keyring::Entry::new(SERVICE, &format!("{ACCOUNT}:{id}"))
}

fn read(entry: Result<keyring::Entry, keyring::Error>) -> Option<String> {
    match entry.and_then(|e| e.get_password()) {
        Ok(key) if !key.trim().is_empty() => Some(key.trim().to_owned()),
        Ok(_) | Err(keyring::Error::NoEntry) => None,
        Err(e) => {
            tracing::warn!(error = %e, "could not read the API key from the credential store");
            None
        }
    }
}

/// The key stored for provider `id`.
pub fn stored_provider_key(id: &str) -> Option<String> {
    read(provider_entry(id))
}

/// Saves (or replaces) provider `id`'s key.
pub fn store_provider_key(id: &str, key: &str) -> Result<(), KeychainError> {
    provider_entry(id)
        .and_then(|e| e.set_password(key.trim()))
        .map_err(|source| KeychainError { action: "save", source })
}

/// Removes provider `id`'s key. `Ok(false)` when there was none.
pub fn delete_provider_key(id: &str) -> Result<bool, KeychainError> {
    match provider_entry(id).and_then(|e| e.delete_credential()) {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(source) => Err(KeychainError { action: "remove", source }),
    }
}

/// The stored key, if there is one. Errors (no credential store, access
/// refused) count as "none"; they are logged.
pub fn stored_api_key() -> Option<String> {
    read(entry())
}

/// Saves (or replaces) the key.
pub fn store_api_key(key: &str) -> Result<(), KeychainError> {
    entry()
        .and_then(|e| e.set_password(key.trim()))
        .map_err(|source| KeychainError { action: "save", source })
}

/// Removes the key. `Ok(false)` when there was none.
pub fn delete_api_key() -> Result<bool, KeychainError> {
    match entry().and_then(|e| e.delete_credential()) {
        Ok(()) => Ok(true),
        Err(keyring::Error::NoEntry) => Ok(false),
        Err(source) => Err(KeychainError { action: "remove", source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_read_delete_round_trip() {
        // An in-memory store, so the test never touches the real one.
        keyring::set_default_credential_builder(keyring::mock::default_credential_builder());
        // The mock keeps nothing between entries, so exercise one entry.
        let e = entry().unwrap();
        e.set_password(" sk-test ").unwrap();
        assert_eq!(e.get_password().unwrap(), " sk-test ");
        e.delete_credential().unwrap();
        assert!(matches!(e.get_password(), Err(keyring::Error::NoEntry)));
    }
}
