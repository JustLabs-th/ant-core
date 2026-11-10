//! Ant Code core: the agent loop, model client and tools.
//!
//! This crate knows nothing about any UI. Front-ends drive an [`Agent`],
//! render the [`AgentEvent`]s it emits, and answer permission prompts by
//! implementing [`PermissionHandler`].

pub mod agent;
pub mod error;
pub mod event;
pub mod llm;
pub mod permission;
pub mod tools;
pub mod types;

pub use agent::{Agent, AgentConfig, TurnOutcome, default_system_prompt};
pub use error::{AgentError, LlmError, ToolError, error_chain};
pub use event::{AgentEvent, EventSender};
pub use llm::{AnthropicClient, ModelClient};
pub use permission::{PermissionDecision, PermissionHandler, PermissionRequest};
pub use tools::{Tool, ToolContext, ToolRegistry};
pub use types::{ContentBlock, Message, Role, StopReason, Usage};
