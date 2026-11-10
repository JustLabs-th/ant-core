//! Ant Code core: the agent loop, model client and tools.
//!
//! This crate knows nothing about any UI. Front-ends drive an [`Agent`],
//! render the [`AgentEvent`]s it emits, and answer permission prompts by
//! implementing [`PermissionHandler`].

pub mod agent;
pub mod context;
pub mod error;
pub mod event;
pub mod llm;
pub mod permission;
pub mod policy;
pub mod project;
pub mod session;
pub mod tools;
pub mod types;
pub mod workspace;

pub use agent::{Agent, AgentConfig, TurnOutcome, default_system_prompt};
pub use context::{ContextLimits, ContextUsage};
pub use error::{AgentError, LlmError, ToolError, error_chain};
pub use event::{AgentEvent, EventSender, TodoItem, TodoStatus};
pub use llm::{AnthropicClient, ModelClient};
pub use permission::{PermissionDecision, PermissionHandler, PermissionRequest};
pub use policy::{PermissionRules, SettingsError, load_permission_rules};
pub use tokio_util::sync::CancellationToken;
pub use project::{ContextFile, PROJECT_FILE, load_context_files};
pub use session::{SessionError, SessionStore, SessionSummary};
pub use tools::{Tool, ToolContext, ToolRegistry};
pub use types::{ContentBlock, Message, Role, StopReason, Usage};
