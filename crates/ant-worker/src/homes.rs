//! Each person who drives this worker gets a Codex home of their own. Codex reads every rules file in its home, so a
//! shared home would apply one person's command rules to everyone; it also keeps one person's chats out of another's
//! `thread/list`. The worker's own Codex home holds the `config.toml` that names the model provider; each person's
//! home gets a fresh copy of it at every session, so a change to it reaches everyone.

use std::path::{Path, PathBuf};

use ant_codex::policy::Policy;
use sha2::{Digest, Sha256};

/// Where `person`'s Codex home is, under the worker's home. The folder is named by a hash, so no person id (an
/// email, a `sub:` from the identity provider) can name a path of its own.
pub fn person_home(worker_home: &Path, person: &str) -> PathBuf {
    let name = hex::encode(&Sha256::digest(person.as_bytes())[..12]);
    worker_home.join("people").join(name)
}

/// Makes `person`'s Codex home ready for a session under `policy`: the worker's `config.toml` and the policy's
/// command rules.
pub async fn prepare(worker_codex_home: &Path, person_home: &Path, policy: &Policy) -> Result<(), String> {
    tokio::fs::create_dir_all(person_home)
        .await
        .map_err(|error| format!("cannot create {}: {error}", person_home.display()))?;
    let config = worker_codex_home.join("config.toml");
    if tokio::fs::try_exists(&config).await.unwrap_or(false) {
        tokio::fs::copy(&config, person_home.join("config.toml"))
            .await
            .map_err(|error| format!("cannot copy {} for this person: {error}", config.display()))?;
    }
    policy.write_rules(person_home).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use ant_codex::policy::NativePolicy;
    use serde_json::json;

    fn policy(rules: serde_json::Value) -> Policy {
        NativePolicy::decode(json!({
            "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": rules},
            "web_search": "disabled", "instructions": ""
        }))
        .unwrap()
        .compile()
        .unwrap()
    }

    #[test]
    fn each_person_has_a_home_of_their_own_that_no_id_can_steer() {
        let base = Path::new("/w");
        assert_eq!(person_home(base, "u_alice"), person_home(base, "u_alice"));
        assert_ne!(person_home(base, "u_alice"), person_home(base, "u_bob"));
        let odd = person_home(base, "../../etc");
        assert_eq!(odd.parent(), Some(Path::new("/w/people")));
    }

    #[tokio::test]
    async fn a_persons_home_gets_the_workers_provider_and_only_their_own_rules() {
        let worker = tempfile::tempdir().unwrap();
        tokio::fs::write(worker.path().join("config.toml"), "model_provider = \"queen\"\n").await.unwrap();
        let alice = person_home(worker.path(), "u_alice");
        let bob = person_home(worker.path(), "u_bob");
        prepare(worker.path(), &alice, &policy(json!([{"prefix": ["git", "push"], "decision": "forbidden"}]))).await.unwrap();
        prepare(worker.path(), &bob, &policy(json!([]))).await.unwrap();

        let config = tokio::fs::read_to_string(alice.join("config.toml")).await.unwrap();
        assert_eq!(config, "model_provider = \"queen\"\n");
        let alice_rules = tokio::fs::read_to_string(alice.join("rules/ant-company.rules")).await.unwrap();
        let bob_rules = tokio::fs::read_to_string(bob.join("rules/ant-company.rules")).await.unwrap();
        assert!(alice_rules.contains("git"), "{alice_rules}");
        assert!(!bob_rules.contains("git"), "Alice's rules must not bind Bob: {bob_rules}");
    }
}
