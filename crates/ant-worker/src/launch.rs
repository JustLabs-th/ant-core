//! How one session's Codex starts: in the Codex home of the person who opened it, under the policy queen sent, with
//! queen as its model provider reached with the session's token, and the person's models as its catalog
//! (ant-queen's `docs/worker-codex.md`). The calls are then queen's to judge as that person's.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use ant_codex::catalog::{ModelInfo, queen_catalog};
use ant_codex::policy::Policy;
use ant_codex::{AppServer, Launch, provider};
use serde_json::{Value, json};

use crate::homes;
use crate::sessions::{Opening, Started};

/// The environment variable Codex reads the session's token from. Commands Codex runs do not see it.
pub const TOKEN_ENV: &str = "ANT_SESSION_TOKEN";
/// The company's connectors, as one MCP server, under the name ant-drones gives it too.
const MCP_SERVER: &str = "ant-queen";

/// What every session on this worker starts from.
pub struct Setup {
    /// The Codex binary.
    pub binary: PathBuf,
    /// The worker's home; each person's Codex home is under it.
    pub home: PathBuf,
    /// Codex's own model catalog (`models.json` for this Codex version), which the person's catalog is built from.
    pub catalog: PathBuf,
    /// Queen's address, as enrolled.
    pub server: String,
    /// The worker's own folder: where a session works when the person does not name a folder on this machine.
    pub folder: PathBuf,
}

/// Starts the Codex of a session `opening` describes. A person queen gives no model, a missing catalog, or a machine
/// whose Codex requirements refuse the policy, start nothing, and the reason goes back to the person.
pub async fn start(setup: Arc<Setup>, opening: Opening) -> Started {
    let home = homes::person_home(&setup.home, &opening.person);
    homes::prepare(&home, &opening.policy).await?;
    let models = person_models(&setup.server, &opening.token).await?;
    let model = models.first().map(|(name, _)| name.clone()).ok_or("Queen gives you no model you may use on this worker. Ask your Queen administrator.")?;
    let catalog = write_catalog(&setup.catalog, &home, &models).await?;
    let launch = Launch {
        binary: setup.binary.clone(),
        config: session_config(&opening.policy, &setup.server, &model, &catalog),
        home,
        env: vec![(OsString::from(TOKEN_ENV), OsString::from(&opening.token))],
        folder: Some(setup.folder.clone()),
        client: "ant-worker",
        version: env!("CARGO_PKG_VERSION"),
    };
    let (server, unasked, init) = AppServer::start(launch).await?;
    opening.policy.check_machine(&server).await?;
    Ok((server, unasked, init))
}

/// A session's config overrides: the policy's, queen as the model provider and connectors, the person's catalog and
/// the model to start with. Codex's bundled skills are off: they need OpenAI's service, which a worker on queen has
/// not got.
pub fn session_config(policy: &Policy, server: &str, model: &str, catalog: &Path) -> Vec<(String, Value)> {
    let mut config = policy.overrides.clone();
    config.extend(provider::queen(&format!("{server}/v1"), TOKEN_ENV, MCP_SERVER));
    config.extend([
        ("model".to_owned(), json!(model)),
        ("model_catalog_json".to_owned(), json!(catalog)),
        ("skills.bundled.enabled".to_owned(), json!(false)),
    ]);
    config
}

/// The models the person who opened the session may use, as queen lists them for the session's token.
async fn person_models(server: &str, token: &str) -> Result<Vec<(String, ModelInfo)>, String> {
    let answer = reqwest::Client::new()
        .get(format!("{server}/v1/models"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|error| format!("Could not ask Queen for your models: {error}"))?;
    let status = answer.status();
    if !status.is_success() {
        return Err(format!("Queen refused the list of your models (HTTP {}). Open the worker again.", status.as_u16()));
    }
    let body: Value = answer.json().await.map_err(|_| "Queen sent an unreadable list of models.".to_owned())?;
    Ok(body["data"].as_array().into_iter().flatten().filter_map(ModelInfo::read).collect())
}

/// Builds the person's catalog from Codex's own and writes it into their Codex home.
async fn write_catalog(source: &Path, home: &Path, models: &[(String, ModelInfo)]) -> Result<PathBuf, String> {
    let raw = tokio::fs::read(source).await.map_err(|error| {
        format!(
            "ant-worker needs Codex's model catalog at {} ({error}). Put models.json for this Codex version there, or name it with --catalog.",
            source.display()
        )
    })?;
    let source: Value = serde_json::from_slice(&raw).map_err(|error| format!("Codex's model catalog at {} is not JSON: {error}", source.display()))?;
    let catalog = queen_catalog(&source, models)?;
    let path = home.join("queen-models.json");
    tokio::fs::write(&path, catalog.to_string()).await.map_err(|error| format!("Could not write your model catalog: {error}"))?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ant_codex::policy::NativePolicy;

    #[test]
    fn a_session_runs_its_policy_on_queen_with_the_persons_model() {
        let policy = NativePolicy::decode(json!({
            "version": 1, "sandbox": "read-only", "approvals": "on-request",
            "writable_roots": [], "network": {"enabled": false},
            "commands": {"enabled": true, "rules": []},
            "web_search": "disabled", "instructions": ""
        }))
        .unwrap()
        .compile()
        .unwrap();
        let config = session_config(&policy, "https://queen.example", "fast", Path::new("/w/people/x/queen-models.json"));
        let set = |key: &str| config.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(set("sandbox_mode"), Some(json!("read-only")), "the policy's overrides stay");
        assert_eq!(set("model_providers.ant-queen.base_url"), Some(json!("https://queen.example/v1")));
        assert_eq!(set("model_providers.ant-queen.env_key"), Some(json!(TOKEN_ENV)));
        assert_eq!(set("mcp_servers.ant-queen.bearer_token_env_var"), Some(json!(TOKEN_ENV)));
        assert_eq!(set("model"), Some(json!("fast")));
        assert_eq!(set("model_catalog_json"), Some(json!("/w/people/x/queen-models.json")));
    }

    #[tokio::test]
    async fn a_worker_without_codexs_catalog_says_where_to_put_it() {
        let home = tempfile::tempdir().unwrap();
        let missing = home.path().join("models.json");
        let error = write_catalog(&missing, home.path(), &[]).await.unwrap_err();
        assert!(error.contains("models.json") && error.contains("--catalog"), "{error}");
    }
}
