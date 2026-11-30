//! What the engine needs from whoever it works for.
//!
//! The engine runs agents, but it does not know where the model is, who is asking or what they may
//! use. A [`Backend`] answers that. ant-drones uses one that carries the signed-in person's token
//! to ant-queen; ant-worker uses one that carries the machine's own credential and the session's
//! grant from ant-queen; tests use one that replays a script.

use std::path::Path;
use std::sync::Arc;

use ant_core::company::{ClientConfig, ModelInfo};
use ant_core::{McpManager, ModelClient, PermissionMode};
use async_trait::async_trait;
use serde_json::{Value, json};

/// What one new agent works with.
pub struct Assignment {
    /// Sends the model requests, as the right person.
    pub client: Arc<dyn ModelClient>,
    /// The model alias to start with.
    pub model: String,
    /// What the backend says about that model (context window, limits, what it can read).
    pub model_info: ModelInfo,
    /// A context window fixed by the build or the operator, which wins over the model's own.
    pub context_window: Option<u64>,
    /// The company's rules for this person: default and most permissive mode, step limit,
    /// extra deny rules, instructions.
    pub rules: ClientConfig,
    /// A paragraph added to the system prompt about who the agent works for; empty for none.
    pub who: String,
}

#[async_trait]
pub trait Backend: Send + Sync {
    /// The client, model and rules for a new agent, or the sentence to show when there are none
    /// (not signed in, no model on offer).
    async fn assignment(&self, home: &Path) -> Result<Assignment, String>;

    /// The model aliases on offer, and the default one.
    fn models(&self) -> (Vec<String>, Option<String>);

    /// `wanted`, or the most permissive mode the backend allows when that is less.
    fn allowed_mode(&self, wanted: PermissionMode) -> PermissionMode {
        wanted
    }

    /// What `account/read` says about who the engine works for.
    fn account(&self) -> Value {
        json!({"type": "ant-queen"})
    }

    /// The name of the MCP server this backend adds connectors under, if any.
    fn connector_server(&self) -> Option<&'static str> {
        None
    }

    /// Adds the backend's connectors to `manager` (nothing when it has none, or nobody is signed in).
    async fn add_connectors(&self, _manager: &mut McpManager, _home: &Path) {}
}
