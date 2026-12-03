//! Turning a one-time enrollment token into a worker: the worker makes its own secret and sends queen only
//! its hash, so queen never holds the secret itself.

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::credential::Credential;

/// A fresh secret: 32 random bytes as 64 hex digits.
pub fn new_secret() -> Result<String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| anyhow::anyhow!("no source of randomness: {e}"))?;
    Ok(hex::encode(bytes))
}

/// What queen stores and compares: the SHA-256 of the secret text, as hex.
pub fn secret_hash(secret: &str) -> String {
    hex::encode(Sha256::digest(secret.as_bytes()))
}

#[derive(Deserialize)]
struct Enrolled {
    worker_id: String,
}

/// Enrolls with the queen at `server` and returns the credential to keep.
pub async fn enroll(server: &str, token: &str) -> Result<Credential> {
    let server = server.trim_end_matches('/').to_string();
    let secret = new_secret()?;
    let answer = reqwest::Client::new()
        .post(format!("{server}/v1/link/enroll"))
        .json(&json!({"token": token, "secret_hash": secret_hash(&secret)}))
        .send()
        .await
        .with_context(|| format!("cannot reach {server}"))?;
    if !answer.status().is_success() {
        let status = answer.status();
        let text = answer.text().await.unwrap_or_default();
        bail!("queen refused the enrollment ({status}): {text}");
    }
    let enrolled: Enrolled = answer.json().await.context("queen's answer to the enrollment was not understood")?;
    Ok(Credential { server, worker_id: enrolled.worker_id, secret })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_secret_is_64_hex_digits_and_never_repeats() {
        let a = new_secret().unwrap();
        assert_eq!(a.len(), 64);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_ne!(a, new_secret().unwrap());
    }

    #[test]
    fn the_hash_is_sha256_of_the_text() {
        // `printf abc | sha256sum`
        assert_eq!(secret_hash("abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
    }
}
