//! Permission prompts. The core decides *whether* to ask (see `policy`);
//! the front-end decides *how* to ask the user.

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PermissionRequest {
    pub tool_use_id: String,
    pub tool: String,
    /// Human-readable description, e.g. the shell command.
    pub summary: String,
    /// Why confirmation is needed, e.g. "writes outside the workspace".
    pub reason: String,
    /// What "always allow" would cover, e.g. "commands matching `cargo *`".
    /// `None`: this call must be confirmed every time; don't offer "always".
    pub remember: Option<String>,
    pub input: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    /// Allow, and remember the request's `remember` scope for this session.
    /// Treated as `Allow` when the request offered nothing to remember.
    AllowAlways,
    Deny,
    /// Nobody can answer (a non-interactive run): refused, and the model
    /// is told it can't be approved here rather than that the user said no.
    Unavailable,
}

/// A question the model asks the user (the `ask_user` tool).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Question {
    /// The question, ending with a question mark.
    pub question: String,
    /// 2–4 choices. The user can always answer in their own words instead.
    #[serde(default)]
    pub options: Vec<QuestionOption>,
    /// Allow picking more than one option.
    #[serde(default)]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct QuestionOption {
    /// Short label, 1–5 words.
    pub label: String,
    /// What choosing it means.
    #[serde(default)]
    pub description: String,
}

/// How the front-end talks to the user: permission prompts and questions.
#[async_trait]
pub trait PermissionHandler: Send + Sync {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision;

    /// Whether [`PermissionHandler::ask`] reaches a person. When false the
    /// `ask_user` tool is not offered to the model.
    fn can_ask(&self) -> bool {
        false
    }

    /// Shows a question and returns the answer (chosen labels, or the
    /// user's own words). `None` if the user skipped it.
    async fn ask(&self, _question: &Question) -> Option<String> {
        None
    }
}

/// Approves everything that asks. For tests only; real front-ends should
/// ask, and use `Agent::set_auto_approve` for a `--yes` mode.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAll;

#[async_trait]
impl PermissionHandler for AllowAll {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Allow
    }
}

/// Denies everything that asks. Useful for read-only runs and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAll;

#[async_trait]
impl PermissionHandler for DenyAll {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny
    }
}
