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
pub mod settings;
pub mod skills;
pub mod tools;
pub mod types;
pub mod workspace;

pub use agent::{Agent, AgentConfig, TurnOutcome, default_system_prompt};
pub use context::{ContextLimits, ContextUsage};
pub use error::{AgentError, LlmError, ToolError, error_chain};
pub use event::{AgentEvent, EventSender, TodoItem, TodoStatus};
pub use llm::{AnthropicClient, CredentialSource, Credentials, ModelClient, resolve_credentials};
pub use permission::{
    PermissionDecision, PermissionHandler, PermissionRequest, Question, QuestionOption,
};
pub use policy::PermissionRules;
pub use skills::{
    SKILL_FILE, Skill, SkillLibrary, SkillProblem, SkillSet, SkillSource, load_skills, skill_prompt,
};
pub use settings::{ApiSettings, MediaSettings, WebSearchSettings, Settings, SettingsError, load_permission_rules, load_settings};
pub use tokio_util::sync::CancellationToken;
pub use project::{ContextFile, PROJECT_FILE, load_context_files};
pub use session::{SessionError, SessionStore, SessionSummary};
pub use tools::{CreateSkill, LoadSkill, MediaSupport, Task, Tool, ToolContext, ToolOutput, ToolRegistry, WebSearch};
pub use types::{Attachment, ContentBlock, Message, Role, StopReason, Usage};
