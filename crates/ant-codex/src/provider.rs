//! Queen as Codex's model provider and its company connectors as an MCP server: the config overrides ant-drones and
//! ant-worker both start Codex with. Values in, values out.

use std::time::Duration;

use serde_json::{Value, json};

/// The provider's name in Codex's config, and what the app's model list says the models come from.
pub const PROVIDER: &str = "ant-queen";

/// How long a streamed answer may go without a byte. A model can think, or read a long prompt, for minutes before
/// it says anything. Codex owns this limit (`stream_idle_timeout_ms`) and gives up first; anything between Codex and
/// queen waits a little longer, so it never cuts a stream Codex is still waiting for. Ten minutes is ant-queen's
/// default request timeout, which no answer outlasts.
pub const STREAM_IDLE: Duration = Duration::from_secs(600);

/// The overrides that send Codex's model requests to `base_url` (queen's `/v1`, or a bridge in front of it) and its
/// company connectors to `{base_url}/mcp` as the MCP server `mcp_server`. Codex reads the bearer from the environment
/// variable `key_env`, which commands it runs do not see.
pub fn queen(base_url: &str, key_env: &str, mcp_server: &str) -> Vec<(String, Value)> {
    let provider = |key: &str| format!("model_providers.{PROVIDER}.{key}");
    let connectors = |key: &str| format!("mcp_servers.{mcp_server}.{key}");
    vec![
        ("model_provider".to_owned(), json!(PROVIDER)),
        ("shell_environment_policy.exclude".to_owned(), json!([key_env])),
        (provider("name"), json!("Ant Queen")),
        (provider("base_url"), json!(base_url)),
        (provider("env_key"), json!(key_env)),
        (provider("wire_api"), json!("responses")),
        (provider("supports_websockets"), json!(false)),
        (provider("stream_idle_timeout_ms"), json!(STREAM_IDLE.as_millis())),
        (connectors("url"), json!(format!("{base_url}/mcp"))),
        (connectors("bearer_token_env_var"), json!(key_env)),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_reaches_queen_and_its_connectors_with_a_bearer_commands_do_not_see() {
        let config = queen("https://queen.example/v1", "ANT_TOKEN", "ant-queen");
        let set = |key: &str| config.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(set("model_provider"), Some(json!(PROVIDER)));
        assert_eq!(set("model_providers.ant-queen.base_url"), Some(json!("https://queen.example/v1")));
        assert_eq!(set("model_providers.ant-queen.env_key"), Some(json!("ANT_TOKEN")));
        assert_eq!(set("model_providers.ant-queen.wire_api"), Some(json!("responses")));
        assert_eq!(set("mcp_servers.ant-queen.url"), Some(json!("https://queen.example/v1/mcp")));
        assert_eq!(set("mcp_servers.ant-queen.bearer_token_env_var"), Some(json!("ANT_TOKEN")));
        assert_eq!(set("shell_environment_policy.exclude"), Some(json!(["ANT_TOKEN"])));
    }
}
