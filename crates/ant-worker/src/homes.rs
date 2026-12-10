//! Each person who drives this worker gets a Codex home of their own. Codex reads every rules file in its home, so a
//! shared home would apply one person's command rules to everyone; it also keeps one person's chats out of another's
//! `thread/list`. Queen is the model provider of every session (`launch`), so no `config.toml` is copied in: a
//! provider of the machine's own would bypass the person's models, limits and request log.

use std::path::{Path, PathBuf};

use ant_codex::policy::Policy;
use sha2::{Digest, Sha256};

/// Where `person`'s Codex home is, under the worker's home. The folder is named by a hash, so no person id (an
/// email, a `sub:` from the identity provider) can name a path of its own.
pub fn person_home(worker_home: &Path, person: &str) -> PathBuf {
    let name = hex::encode(&Sha256::digest(person.as_bytes())[..12]);
    worker_home.join("people").join(name)
}

/// Makes `person`'s Codex home ready for a session under `policy`: the policy's command rules.
pub async fn prepare(person_home: &Path, policy: &Policy) -> Result<(), String> {
    tokio::fs::create_dir_all(person_home)
        .await
        .map_err(|error| format!("cannot create {}: {error}", person_home.display()))?;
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
    async fn a_persons_home_gets_only_their_own_rules_and_no_provider_of_the_machines() {
        let worker = tempfile::tempdir().unwrap();
        tokio::fs::create_dir_all(worker.path().join("codex")).await.unwrap();
        tokio::fs::write(worker.path().join("codex/config.toml"), "model_provider = \"local\"\n").await.unwrap();
        let alice = person_home(worker.path(), "u_alice");
        let bob = person_home(worker.path(), "u_bob");
        prepare(&alice, &policy(json!([{"prefix": ["git", "push"], "decision": "forbidden"}]))).await.unwrap();
        prepare(&bob, &policy(json!([]))).await.unwrap();

        assert!(!alice.join("config.toml").exists(), "queen is the provider; the machine's own config is not copied");
        let alice_rules = tokio::fs::read_to_string(alice.join("rules/ant-company.rules")).await.unwrap();
        let bob_rules = tokio::fs::read_to_string(bob.join("rules/ant-company.rules")).await.unwrap();
        assert!(alice_rules.contains("git"), "{alice_rules}");
        assert!(!bob_rules.contains("git"), "Alice's rules must not bind Bob: {bob_rules}");
    }
}
