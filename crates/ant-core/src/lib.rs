//! Ant Code core: the agent loop, model client and tools.
//!
//! This crate knows nothing about any UI. Front-ends drive an [`Agent`],
//! render the [`AgentEvent`]s it emits, and answer permission prompts by
//! implementing [`PermissionHandler`].

pub mod agent;
pub mod checkpoint;
pub mod company;
pub mod context;
pub mod custom;
pub mod error;
pub mod event;
pub mod grant_store;
pub mod hooks;
pub mod llm;
pub mod mcp;
pub mod mentions;
#[cfg(feature = "os-keychain")]
pub mod os_keychain;
pub mod permission;
pub mod policy;
pub mod project;
pub mod lessons;
pub mod recipes;
pub mod scratch;
pub mod session;
pub mod settings;
pub mod skills;
pub mod token_store;
pub mod tools;
pub mod trust;
pub mod types;
pub mod workspace;

/// Running commands inside an operating-system boundary (see the crate's docs).
pub use ant_sandbox as sandbox;
pub use agent::{Agent, AgentConfig, Compaction, TurnOutcome, default_system_prompt};
pub use context::{ContextLimits, ContextUsage};
pub use error::{AgentError, LlmError, ToolError, error_chain};
pub use event::{AgentEvent, EventSender, TodoItem, TodoStatus};
pub use llm::{ModelClient, OpenAiClient};
pub use permission::{
    PermissionDecision, PermissionHandler, PermissionRequest, Question, QuestionOption,
};
pub use custom::{AgentDefinition, CustomCommand, CustomDefinitions, load_custom};
pub use mcp::{McpError, McpManager, McpServerConfig, McpServerStatus, McpTool};
pub use mentions::{Expanded, expand_mentions};
pub use grant_store::{GrantStore, StoredGrants};
pub use policy::{Grant, PermissionMode, PermissionRules, PolicyConfig, SharedGrants};
pub use skills::{
    SKILL_FILE, Skill, SkillLibrary, SkillProblem, SkillSet, SkillSource, load_skills, skill_prompt,
};
pub use settings::{MediaSettings, Pricing, WebSearchSettings, Settings, SettingsError, load_permission_rules, load_settings, load_settings_files};
pub use tokio_util::sync::CancellationToken;
pub use checkpoint::{CheckpointInfo, RewindReport, prune_checkpoint_dirs};
pub use hooks::{HookSettings, HookSpec, Hooks};
pub use project::{ContextFile, PROJECT_FILE, load_context_files};
pub use session::{SessionError, SessionStore, SessionSummary};
pub use tools::{CreateSkill, LoadSkill, MediaSupport, Task, Tool, ToolContext, ToolFilter, ToolOutput, ToolRegistry, WebSearch};
#[cfg(feature = "os-keychain")]
pub use os_keychain::OsTokenStore;
pub use token_store::{MemoryTokenStore, TokenStore, use_token_store};
pub use types::{Attachment, ContentBlock, MediaSource, Message, Role, StopReason, Usage};
