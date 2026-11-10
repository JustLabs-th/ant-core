//! Permission prompts. The core decides *whether* to ask (see `policy`);
//! the front-end decides *how* to ask the user.

use async_trait::async_trait;
use serde::Serialize;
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
}

#[async_trait]
pub trait PermissionHandler: Send + Sync {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision;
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
