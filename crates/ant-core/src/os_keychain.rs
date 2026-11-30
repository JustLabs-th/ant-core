//! The sign-in's refresh token in the operating system's credential store (Windows Credential
//! Manager, macOS Keychain, the Secret Service on Linux), so it never sits in a file as plain text.
//! Front-ends that run on a person's own machine pass it to [`use_token_store`](crate::use_token_store).

use crate::token_store::TokenStore;

const SERVICE: &str = "ant-code";
const ACCOUNT: &str = "company-refresh";

#[derive(Debug, Default, Clone, Copy)]
pub struct OsTokenStore;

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
