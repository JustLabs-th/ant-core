//! Permission prompts. The core asks; the front-end decides how to ask the user.

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PermissionRequest {
    pub tool_use_id: String,
    pub tool: String,
    /// Human-readable description, e.g. the shell command.
    pub summary: String,
    pub input: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    /// Allow, and stop asking for this tool for the rest of the session.
    AlwaysAllowTool,
    Deny,
}

#[async_trait]
pub trait PermissionHandler: Send + Sync {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision;
}

/// Approves everything. For tests and explicit `--yes` mode only.
#[derive(Debug, Default, Clone, Copy)]
pub struct AllowAll;

#[async_trait]
impl PermissionHandler for AllowAll {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Allow
    }
}

/// Denies everything. Useful for read-only runs and tests.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAll;

#[async_trait]
impl PermissionHandler for DenyAll {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Deny
    }
}
