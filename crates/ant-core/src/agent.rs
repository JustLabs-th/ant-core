//! The agent loop: ask the model, run the tools it requests, repeat.


use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use futures_util::future::join_all;
use serde_json::Value;
use tracing::{debug, info, instrument, warn};

use crate::checkpoint::{CheckpointInfo, Checkpoints, RewindReport};
use crate::hooks::Hooks;
use crate::policy::Operation;
use crate::context::{
    compaction_split,
    ContextLimits, ContextTracker, ContextUsage, estimate_messages, estimate_text,
    compact_tool_inputs, prune_tool_results,
};

/// The most recent tool calls keep their full inputs, so the model can see
/// exactly what it just wrote.
const KEEP_RECENT_INPUTS: usize = 2;
use crate::error::{AgentError, ToolError, error_chain};
use crate::event::{AgentEvent, EventSender, emit};
use crate::llm::{ModelClient, ModelRequest, StreamDelta};
use crate::permission::{PermissionDecision, PermissionHandler, PermissionRequest};
use crate::policy::{PermissionRules, Policy, PolicyConfig, Verdict};
use crate::workspace::Workspace;
use tokio_util::sync::CancellationToken;
use crate::project::{ContextFile, render_context};
use crate::session::{SessionWriter, Timing};
use crate::skills::{SkillLibrary, render_skills};
use crate::tools::{CreateSkill, LoadSkill, MAX_TOOL_OUTPUT_CHARS, SHELL_NAME, Tool, ToolContext, ToolFilter, ToolRegistry, truncate_chars, truncate_output};
use crate::types::{ContentBlock, Message, Role, StopReason, ToolSpec, Usage, push_merged};

const PREVIEW_CHARS: usize = 160;
/// Model requests one message may take; settings.json `max_steps` overrides it.
pub const DEFAULT_MAX_STEPS: usize = 200;
/// Output tokens per reply; settings.json `max_tokens` overrides it. Kept at a
/// size every provider accepts; reasoning models need more (set it higher).
pub const DEFAULT_MAX_TOKENS: u32 = 8192;

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    pub max_tokens: u32,
    /// Maximum model requests in one turn, to stop runaway loops.
    pub max_steps: usize,
    pub system_prompt: String,
    pub context: ContextLimits,
    /// Reasoning tokens per request, for models with extended thinking.
    pub thinking_budget: Option<u32>,
}

impl AgentConfig {
    pub fn new(model: impl Into<String>, cwd: &Path) -> Self {
        Self {
            model: model.into(),
            max_tokens: DEFAULT_MAX_TOKENS,
            max_steps: DEFAULT_MAX_STEPS,
            system_prompt: default_system_prompt(cwd),
            context: ContextLimits::default(),
            thinking_budget: None,
        }
    }

    /// Appends ANT.md instructions to the system prompt.
    pub fn with_project_context(mut self, files: &[ContextFile]) -> Self {
        self.system_prompt.push_str(&render_context(files));
        self
    }

}

pub fn default_system_prompt(cwd: &Path) -> String {
    format!(
        "You are Ant Code, a coding agent running on the user's computer with tools to read and \
         change files and run commands.\n\
         \n\
         Environment:\n\
         - Working directory: {cwd}\n\
         - Operating system: {os}\n\
         \n\
         Guidelines:\n\
         - Read a file before editing it.\n\
         - Batch independent read-only tool calls when you need several.\n\
         - Keep changes focused on what the user asked for.\n\
         - After changing code, verify it (build, run tests) when practical.\n\
         - If a tool call fails, read the error, fix the cause, and try again rather than repeating \
           the same call.\n\
         - Before your first tool call in a turn, say in one short sentence what you are about to \
           do. Do not start working silently.\n\
         - During multi-step work, post a brief update at meaningful stages, then take the next\n\
           authorized step in the same turn. Finish the requested work and practical verification\n\
           before ending unless a decision, permission, or dependency blocks further work.\n\
         - End every turn with a short summary: what you did, what you changed, and anything you \
           could not do or verify.\n\
         - Keep replies short and concrete, but never skip the announcement, the status updates \
           or the final summary.",
        cwd = cwd.display(),
        os = std::env::consts::OS,
    )
}

/// How a turn ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TurnOutcome {
    pub stop_reason: StopReason,
    pub steps: usize,
    pub usage: Usage,
    pub context: ContextUsage,
}

pub struct Agent {
    client: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    /// MCP tools whose definitions are held back until the model loads them (shared with `tool_search`).
    deferred: Arc<crate::tools::Deferred>,
    /// The tools the person's company role permits; open unless a company set it.
    tool_filter: ToolFilter,
    permissions: Arc<dyn PermissionHandler>,
    ctx: ToolContext,
    config: AgentConfig,
    history: Vec<Message>,
    policy: Policy,
    tracker: ContextTracker,
    session: Option<SessionWriter>,
    skills: Option<Arc<SkillLibrary>>,
    lessons: Option<crate::lessons::Lessons>,
    /// Where per-session scratch folders go (~/.ant/scratch).
    scratch_root: Option<std::path::PathBuf>,
    /// Where "always allow" answers are kept between sessions; `None` keeps
    /// them for this session only.
    grant_store: Option<crate::grant_store::GrantStore>,
    /// Behind a mutex because tools run from `&self` (in parallel).
    checkpoints: std::sync::Mutex<Checkpoints>,
    hooks: Hooks,
    subagents: bool,
    agents: Vec<crate::custom::AgentDefinition>,
    /// Tokens spent by subagents (shared with the `task` tool).
    subagent_usage: Arc<std::sync::Mutex<Usage>>,
    /// Every token spent since the agent was created (or `clear`).
    total_usage: Usage,
}

/// Result of [`Agent::compact`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Compaction {
    /// Messages replaced by the summary.
    pub messages: usize,
    pub tokens_before: u64,
    pub tokens_after: u64,
    /// Tokens the summary request used.
    pub usage: Usage,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("config", &self.config)
            .field("tools", &self.tools)
            .field("ctx", &self.ctx)
            .field("history_len", &self.history.len())
            .field("session", &self.session.as_ref().map(SessionWriter::id))
            .finish_non_exhaustive()
    }
}

impl Agent {
    pub fn new(
        client: Arc<dyn ModelClient>,
        tools: ToolRegistry,
        permissions: Arc<dyn PermissionHandler>,
        ctx: ToolContext,
        config: AgentConfig,
    ) -> Self {
        Self::new_with_question_access(client, tools, permissions, ctx, config, true)
    }

    // Subagents share the permission handler for tool approvals and report questions to their parent.
    pub(crate) fn new_with_question_access(
        client: Arc<dyn ModelClient>,
        mut tools: ToolRegistry,
        permissions: Arc<dyn PermissionHandler>,
        ctx: ToolContext,
        config: AgentConfig,
        allow_questions: bool,
    ) -> Self {
        let policy = Policy::new(Workspace::new(&ctx.cwd));
        if allow_questions && permissions.can_ask() {
            tools.register(crate::tools::AskUser::new(permissions.clone()));
        }
        let deferred = Arc::new(crate::tools::Deferred::default());
        tools.register(crate::tools::ToolSearch(deferred.clone()));
        Self {
            client,
            tools,
            deferred,
            tool_filter: ToolFilter::default(),
            permissions,
            ctx,
            config,
            history: Vec::new(),
            policy,
            tracker: ContextTracker::default(),
            session: None,
            skills: None,
            lessons: None,
            scratch_root: None,
            grant_store: None,
            checkpoints: std::sync::Mutex::default(),
            hooks: Hooks::default(),
            subagents: false,
            agents: Vec::new(),
            subagent_usage: Arc::default(),
            total_usage: Usage::default(),
        }
    }

    /// Allow/deny rules from settings files, leaving the other policy settings as they are.
    pub fn set_permission_rules(&mut self, rules: PermissionRules) {
        let config = PolicyConfig { rules, ..self.policy.config() };
        self.set_policy_config(config);
    }

    /// Everything the settings and the company's tool set say about permissions (rules, extra folders, web hosts),
    /// for this agent and for the subagents it starts.
    pub fn set_policy_config(&mut self, config: PolicyConfig) {
        self.policy.apply(config);
        self.refresh_subagents();
    }

    /// Switches permission mode (default, accept-edits, plan).
    pub fn set_mode(&mut self, mode: crate::policy::PermissionMode) {
        self.policy.set_mode(mode);
        self.refresh_subagents();
    }

    pub fn mode(&self) -> crate::policy::PermissionMode {
        self.policy.mode()
    }

    /// Uses another model from the next request on. The conversation is kept.
    /// Sends later requests through another client (another provider).
    pub fn set_client(&mut self, client: Arc<dyn ModelClient>) {
        self.client = client;
    }

    pub fn set_model(&mut self, model: impl Into<String>) {
        self.config.model = model.into();
        self.refresh_subagents();
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    /// Reasoning tokens per request; `None` for the provider's default.
    pub fn set_thinking_budget(&mut self, budget: Option<u32>) {
        self.config.thinking_budget = budget;
        self.refresh_subagents();
    }

    pub fn thinking_budget(&self) -> Option<u32> {
        self.config.thinking_budget
    }

    /// Tokens spent so far, including summaries and subagents.
    pub fn total_usage(&self) -> Usage {
        let mut total = self.total_usage;
        total.add(&self.subagent_usage.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        total
    }

    /// Named subagents the model may run with `task` (listed in the system
    /// prompt). Takes effect once subagents are enabled.
    pub fn set_agent_definitions(&mut self, agents: Vec<crate::custom::AgentDefinition>) {
        self.agents = agents;
        self.refresh_subagents();
    }

    /// Remembers "always allow" answers between sessions, per workspace:
    /// what the store holds for this workspace applies from now on, and
    /// every new "always" is saved to it. `None` goes back to this session only.
    pub fn set_grant_store(&mut self, store: Option<crate::grant_store::GrantStore>) {
        self.grant_store = store;
        self.load_remembered_grants();
    }

    fn load_remembered_grants(&mut self) {
        let Some(store) = &self.grant_store else { return };
        let grants = store.load(&self.ctx.cwd);
        info!(count = grants.len(), "loaded remembered approvals");
        for grant in grants {
            self.policy.grant(grant);
        }
    }

    /// Shares another agent's "always allow" answers (used for subagents).
    pub fn use_grants(&mut self, grants: crate::policy::SharedGrants) {
        self.policy.use_grants(grants);
    }

    /// The budget to send: it must leave room for the answer.
    fn request_thinking(&self) -> Option<u32> {
        let budget = self.config.thinking_budget?;
        let room = self.config.max_tokens.checked_sub(MIN_ANSWER_TOKENS)?;
        (room >= MIN_THINKING_TOKENS).then(|| budget.clamp(MIN_THINKING_TOKENS, room))
    }

    /// `--yes` mode: skip prompts that could be remembered. Secrets, writes
    /// outside the workspace and destructive commands still ask.
    pub fn set_auto_approve(&mut self, on: bool) {
        self.policy.set_auto_approve(on);
        self.refresh_subagents();
    }

    pub fn workspace(&self) -> &Workspace {
        self.policy.workspace()
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn tool_context(&self) -> &ToolContext {
        &self.ctx
    }

    /// Persist committed messages to this session from now on.
    pub fn attach_session(&mut self, writer: SessionWriter) {
        self.session = Some(writer);
        self.refresh_scratch();
    }

    /// Gives each session a scratch folder under `root` for one-off files,
    /// read and written without asking. Takes effect once a session is attached.
    pub fn set_scratch_root(&mut self, root: std::path::PathBuf) {
        self.scratch_root = Some(root);
        self.refresh_scratch();
    }

    /// Uses dir as the scratch folder directly (a subagent shares its parent's).
    pub fn set_scratch_dir(&mut self, dir: Option<std::path::PathBuf>) {
        self.policy.set_scratch(dir);
    }

    fn refresh_scratch(&mut self) {
        let dir = match (&self.scratch_root, self.session_id()) {
            (Some(root), Some(id)) => match crate::scratch::dir_for(root, id) {
                Ok(dir) => Some(dir),
                Err(e) => {
                    warn!(error = %e, "could not create the scratch folder");
                    None
                }
            },
            _ => None,
        };
        self.policy.set_scratch(dir);
        self.refresh_subagents();
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(SessionWriter::id)
    }

    /// Replaces the conversation, e.g. when resuming a saved session.
    pub fn set_history(&mut self, messages: Vec<Message>) {
        self.history = messages;
        self.tracker.reset();
        self.ctx.forget_reads();
        self.checkpoints().clear();
    }

    fn checkpoints(&self) -> std::sync::MutexGuard<'_, Checkpoints> {
        self.checkpoints.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Hooks to run around tool calls. Only pass hooks the user trusts.
    pub fn set_hooks(&mut self, hooks: Hooks) {
        self.hooks = hooks;
        self.refresh_subagents();
    }

    /// Keeps checkpoints in `dir` (one folder per session), so they survive
    /// a restart. Call after `set_history` when resuming: checkpoints
    /// already in the folder are loaded.
    pub fn set_checkpoint_dir(&mut self, dir: std::path::PathBuf) -> std::io::Result<()> {
        let len = self.history.len();
        self.checkpoints().use_dir(dir, len)
    }

    /// Turns that can be undone, oldest first.
    pub fn list_checkpoints(&self) -> Vec<CheckpointInfo> {
        self.checkpoints().list()
    }

    /// Undoes turn `index` (from [`Agent::list_checkpoints`]) and every turn
    /// after it: files changed through tools go back to how they were, and
    /// the conversation is cut back to before that turn. `None` if there is
    /// no such checkpoint. Changes made by shell commands are not undone.
    pub fn rewind(&mut self, index: usize, events: &EventSender) -> Option<RewindReport> {
        let (report, history_len) = self.checkpoints().rewind(index)?;
        if let Some(len) = history_len {
            self.history.truncate(len);
            self.tracker.reset();
            self.ctx.forget_reads();
            self.save_replaced_history(events);
        }
        info!(turns = report.turns, restored = report.restored.len(), deleted = report.deleted.len(), failed = report.failed.len(), "rewound");
        Some(report)
    }

    /// Writes the whole (changed) history to the session file.
    fn save_replaced_history(&mut self, events: &EventSender) {
        if let Some(writer) = self.session.as_mut()
            && let Err(err) = writer.replace(&self.history)
        {
            let msg = error_chain(&err);
            warn!(error = %msg, "session saving disabled after a write error");
            emit(events, AgentEvent::Warning {
                message: format!("could not save the session, saving is now off: {msg}"),
            });
            self.session = None;
        }
    }

    /// Replaces the older conversation with a summary written by the
    /// model, keeping the most recent turn word for word when it is small.
    /// `Ok(None)` when there is nothing worth summarizing.
    pub async fn compact(&mut self, events: &EventSender) -> Result<Option<Compaction>, AgentError> {
        let system = self.system_prompt();
        self.compact_with_prompt(events, &system, COMPACT_SYSTEM).await
    }

    async fn compact_with_prompt(
        &mut self,
        events: &EventSender,
        turn_system: &str,
        summary_system: &str,
    ) -> Result<Option<Compaction>, AgentError> {
        let specs = self.request_specs();
        let tokens_before = self.usage_with(&[], &specs, turn_system).tokens;
        let max_tail = self.config.context.tokens_at(COMPACT_KEEP_FRACTION);
        let cut = compaction_split(&self.history, max_tail);
        if cut < 2 {
            return Ok(None);
        }
        let mut messages = self.history[..cut].to_vec();
        push_merged(&mut messages, Message::user_text(COMPACT_REQUEST));
        info!(messages = cut, tokens_before, "compacting the conversation");
        // A summary cut off by the output limit loses the progress and the next
        // step, which is what the summary is for: ask for the rest.
        let mut summary = String::new();
        let mut usage = Usage::default();
        let mut cut_short;
        let mut round = 0;
        // The turn's own prompt and tools keep the server's prompt cache, but with tools on offer
        // the model may call one instead of summarizing. Then ask once more with the summary-only
        // prompt and no tools, rather than giving up and trying again every step.
        let mut without_tools = false;
        loop {
            let (system, tools): (&str, &[ToolSpec]) =
                if without_tools { (COMPACT_SYSTEM, &[]) } else { (summary_system, &specs) };
            let request = ModelRequest {
                model: &self.config.model,
                // The configured limit, not more: some providers refuse a larger one.
                max_tokens: self.config.max_tokens.min(SUMMARY_MAX_TOKENS),
                system,
                messages: &messages,
                tools,
                thinking_budget: None,
            };
            let response = self.client.send(&request, &|_| {}).await?;
            self.total_usage.add(&response.usage);
            usage.add(&response.usage);
            if response.stop_reason == StopReason::ToolUse
                || response.content.iter().any(|block| matches!(block, ContentBlock::ToolUse { .. }))
            {
                if without_tools {
                    return Err(AgentError::CompactionToolCall);
                }
                warn!("the summary request called a tool; asking again without tools");
                without_tools = true;
                continue;
            }
            let part: String = response
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            summary.push_str(&part);
            cut_short = response.stop_reason == StopReason::MaxTokens;
            if !cut_short || round == SUMMARY_CONTINUATIONS {
                break;
            }
            round += 1;
            info!(round, "summary hit max_tokens; asking for the rest");
            messages.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: if part.is_empty() { "…".to_owned() } else { part } }],
            });
            messages.push(Message::user_text(SUMMARY_CONTINUE));
        }
        if summary.trim().is_empty() {
            warn!("the model returned no summary; history left as it was");
            return Ok(None);
        }
        if cut_short {
            warn!("summary still cut off after continuing");
            summary.push_str("\n\n[ant] This summary was cut off; check the files before relying on it.");
        }
        // The plan is copied word for word: the model's own retelling of it is
        // the part most often lost.
        if let Some(todos) = latest_todos(&self.history[..cut]) {
            summary.push_str("\n\nThe todo list as it last stood (from todo_write):\n");
            if todos.is_empty() {
                summary.push_str("(The todo list was cleared.)");
            } else {
                summary.push_str(&todos);
            }
        }

        let mut history = vec![Message::user_text(format!(
            "[ant] The earlier part of this conversation was replaced by this summary to save \
             context.\n\n<summary>\n{}\n</summary>",
            summary.trim()
        ))];
        let tail = &self.history[cut..];
        if !tail.is_empty() {
            // Keeps roles alternating, and the kept turn a message of its own.
            history.push(Message {
                role: Role::Assistant,
                content: vec![ContentBlock::Text { text: "Understood. I'll continue from that summary.".to_owned() }],
            });
        }
        let prefix = history.len();
        history.extend(tail.iter().cloned());
        self.history = history;
        self.tracker.reset();
        self.ctx.forget_reads();
        self.checkpoints().history_compacted(cut, prefix);
        self.save_replaced_history(events);

        let tokens_after = self.usage_with(&[], &specs, turn_system).tokens;
        info!(tokens_before, tokens_after, "conversation compacted");
        emit(events, AgentEvent::ContextCompacted { messages: cut, tokens_before, tokens_after });
        Ok(Some(Compaction { messages: cut, tokens_before, tokens_after, usage }))
    }

    /// Starts a new conversation. The attached session is detached; attach a
    /// new one to keep saving.
    pub fn clear(&mut self) {
        self.history.clear();
        self.checkpoints().clear();
        self.total_usage = Usage::default();
        *self.subagent_usage.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Usage::default();
        self.policy.clear_grants();
        self.load_remembered_grants();
        self.tracker.reset();
        self.ctx.forget_reads();
        self.deferred.reset();
        // e.g. the shell's remembered directory: a new conversation starts in the session folder.
        self.tools.reset();
        self.session = None;
    }

    /// Registers the `task` tool, which runs subagents that share this
    /// agent's model, permission handler, rules and `--yes` setting. Call
    /// it after `set_permission_rules` / `set_auto_approve`.
    pub fn enable_subagents(&mut self) {
        self.subagents = true;
        self.refresh_subagents();
    }

    /// Rebuilds the `task` tool so subagents follow the current settings.
    fn refresh_subagents(&mut self) {
        if !self.subagents {
            return;
        }
        let spec = crate::tools::SubagentSpec {
            client: self.client.clone(),
            permissions: self.permissions.clone(),
            model: self.config.model.clone(),
            max_tokens: self.config.max_tokens,
            context: self.config.context,
            system_prompt: self.config.system_prompt.clone(),
            policy: self.policy.config(),
            auto_approve: self.policy.auto_approve(),
            hooks: self.hooks.clone(),
            mode: self.policy.mode(),
            grants: self.policy.shared_grants(),
            usage: self.subagent_usage.clone(),
            agents: self.agents.clone(),
            thinking_budget: self.config.thinking_budget,
            scratch: self.policy.scratch().map(std::path::Path::to_path_buf),
            tool_filter: self.tool_filter.clone(),
        };
        self.tools.register(crate::tools::Task::new(spec));
    }

    /// Limits the agent, and every subagent it starts, to the tools the filter permits. Call it after every tool
    /// is registered; a tool registered later is dropped if the filter does not permit it.
    pub fn set_tool_filter(&mut self, filter: ToolFilter) {
        self.tool_filter = filter;
        self.refresh_subagents();
        self.tools.retain_permitted(&self.tool_filter);
        // tool_search only loads tools that are still registered, so the filter never needs to drop it.
        self.tools.register(crate::tools::ToolSearch(self.deferred.clone()));
    }

    /// Text of the last assistant message, if any.
    pub fn last_reply(&self) -> Option<String> {
        self.history.iter().rev().find(|m| m.role == Role::Assistant).map(Message::text)
    }

    /// Adds a tool after construction (e.g. one that needs settings).
    pub fn register_tool(&mut self, tool: impl Tool + 'static) {
        if self.tool_filter.permits(tool.name()) {
            self.tools.register(tool);
        }
    }

    /// Enables skills: lists them in the system prompt (re-read every
    /// request, so new or reloaded skills show up) and registers the
    /// `skill` and `create_skill` tools.
    pub fn set_skills(&mut self, library: Arc<SkillLibrary>) {
        self.tools.register(LoadSkill::new(library.clone()));
        self.tools.register(CreateSkill::new(library.clone()));
        self.skills = Some(library);
    }

    /// Reads lessons from these files into every request, and lets the model
    /// save new ones with `remember_lesson` (always confirmed by the user).
    pub fn set_lessons(&mut self, lessons: crate::lessons::Lessons) {
        self.tools.register(crate::tools::RememberLesson::new(lessons.clone()));
        self.lessons = Some(lessons);
    }

    /// The system prompt the next request will use.
    pub fn system_prompt(&self) -> String {
        let mut prompt = self.config.system_prompt.clone();
        // Early, because it rarely changes: what follows a change misses the server's prompt cache.
        prompt.push_str(&self.deferred.render());
        let mut hints = String::new();
        let mut hint = |required: &[&str], text: &str| {
            if required.iter().all(|name| self.tools.get(name).is_some()) {
                hints.push_str("\n- ");
                hints.push_str(text);
            }
        };
        hint(&["glob"], "Use glob to find files by name.");
        hint(&["grep"], "Use grep to search file contents.");
        hint(&["todo_write"], "For tasks with 3 or more steps, plan with todo_write and keep it updated.");
        hint(&["read_file"], "Use read_file to inspect files before editing.");
        hint(&["edit_file"], "Use edit_file for one change to a file.");
        hint(&["multi_edit"], "Use multi_edit for several changes to one file.");
        hint(&["write_file"], "Use write_file for new files or full rewrites.");
        hint(&["shell"], &format!("The shell tool runs {SHELL_NAME}."));
        hint(&["shell", "shell_output", "shell_kill"], "Run dev servers and watchers in the background, check them with shell_output, and stop them with shell_kill when done.");
        hint(&["web_fetch"], "Use web_fetch to read linked documentation or pages.");
        hint(&["web_search"], "Use web_search to find documentation or other current information.");
        hint(&["task"], "Consider task for broad investigations across many files.");
        hint(&["ask_user"], "Use ask_user when blocked on a decision the user needs to make.");
        if !hints.is_empty() {
            prompt.push_str("\n\n# Tool guidance");
            prompt.push_str(&hints);
        }
        if let Some(lib) = &self.skills
            && self.tools.get("skill").is_some()
        {
            prompt.push_str(&render_skills(&lib.snapshot()));
        }
        // A turn takes one snapshot so saved lessons apply from the next turn.
        if let Some(lessons) = &self.lessons {
            prompt.push_str(&lessons.render(self.tools.get("remember_lesson").is_some()));
        }
        let plan_mode = self.policy.mode() == crate::policy::PermissionMode::Plan;
        if let Some(dir) = self.policy.scratch()
            && !plan_mode
        {
            prompt.push_str(&crate::scratch::render(dir));
        }
        if self.tools.get("task").is_some() {
            prompt.push_str(&crate::custom::render_agents(&self.agents));
        }
        if plan_mode {
            prompt.push_str(PLAN_MODE_PROMPT);
        }
        prompt
    }

    /// Estimated size of the next request.
    pub fn context_usage(&self) -> ContextUsage {
        let specs = self.request_specs();
        self.usage_with(&[], &specs, &self.system_prompt())
    }

    /// The tool definitions the next request carries: every tool, except that large MCP tool sets are
    /// held back until the model loads them with `tool_search` (see [`crate::tools::Deferred`]).
    fn request_specs(&self) -> Vec<ToolSpec> {
        self.deferred.request_specs(self.tools.specs(), self.config.context.window)
    }

    /// Uncalibrated estimate of system prompt, tools, history and `pending`.
    fn raw_estimate(&self, pending: &[Message], specs: &[ToolSpec], system: &str) -> u64 {
        estimate_text(system)
            + specs
                .iter()
                .map(|s| estimate_text(&s.description) + estimate_text(&s.input_schema.to_string()))
                .sum::<u64>()
            + estimate_messages(&self.history)
            + estimate_messages(pending)
    }

    /// Estimate calibrated against the last real token count from the API.
    fn usage_with(&self, pending: &[Message], specs: &[ToolSpec], system: &str) -> ContextUsage {
        ContextUsage {
            tokens: self.tracker.current(self.raw_estimate(pending, specs, system)),
            window: self.config.context.window,
        }
    }

    /// Runs one user turn to completion, or until `cancel` fires.
    ///
    /// History is only updated after each fully completed step (assistant
    /// message plus all its tool results), so cancelling or an error never
    /// leaves a dangling `tool_use` in the history. A running shell command
    /// is killed, including any processes it started.
    #[instrument(skip_all, fields(model = %self.config.model))]
    pub async fn run_turn(
        &mut self,
        input: &str,
        events: &EventSender,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let content = vec![ContentBlock::Text { text: input.to_owned() }];
        self.run_turn_with(content, events, cancel).await
    }

    /// Like [`Agent::run_turn`], for a user message that carries more than
    /// text (see [`crate::mentions::expand_mentions`]).
    pub async fn run_turn_with(
        &mut self,
        content: Vec<ContentBlock>,
        events: &EventSender,
        cancel: &CancellationToken,
    ) -> Result<TurnOutcome, AgentError> {
        let input = content;
        tokio::select! {
            biased;
            () = cancel.cancelled() => {
                info!("turn cancelled");
                Err(AgentError::Cancelled)
            }
            result = self.run_turn_inner(input, events) => result,
        }
    }

    async fn run_turn_inner(
        &mut self,
        input: Vec<ContentBlock>,
        events: &EventSender,
    ) -> Result<TurnOutcome, AgentError> {
        // Held-back tools the conversation already used stay loaded (a resumed or compacted session).
        let _ = self.request_specs();
        let used: Vec<String> = self
            .history
            .iter()
            .flat_map(|m| &m.content)
            .filter_map(|b| match b {
                ContentBlock::ToolUse { name, .. } if crate::tools::is_deferrable(name) => Some(name.clone()),
                _ => None,
            })
            .collect();
        for name in used {
            self.deferred.load(&name);
        }
        let mut specs;
        let system = self.system_prompt();
        let first = Message { role: Role::User, content: input };
        let title = first.text();
        self.checkpoints().begin_turn(self.history.len(), title.lines().next().unwrap_or(""));
        let input = title.as_str();
        let mut pending = vec![first];
        let mut usage = Usage::default();
        let mut continuations = 0;
        let mut failures: HashMap<String, usize> = HashMap::new();
        // Steps without a successful edit or an answer from the user.
        let mut looking = 0usize;
        let mut failed_tools: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut lesson_reminded = false;
        // Failed calls this turn, and the count at which the model is next nudged.
        let mut failed_calls = 0usize;
        let mut shell_failures = 0usize;
        let mut next_failure_nudge = FAILURE_NUDGE_EVERY;
        // Steps since the task list was last updated, counted while it has open items.
        let mut since_plan_update = 0usize;
        info!(input_chars = input.chars().count(), "turn started");

        for step in 1..=self.config.max_steps {
            // Rebuilt each step: a tool loaded with tool_search in the last step is sent from now on.
            specs = self.request_specs();
            let spent = self.fit_context(&pending, &specs, &system, events).await;
            usage.add(&spent);

            let messages = self.request_messages(&pending);
            let request = ModelRequest {
                model: &self.config.model,
                max_tokens: self.config.max_tokens,
                system: &system,
                messages: &messages,
                tools: &specs,
                thinking_budget: self.request_thinking(),
            };
            let on_delta = |d: StreamDelta<'_>| {
                let event = match d {
                    StreamDelta::Text(t) => AgentEvent::TextDelta { text: t.to_owned() },
                    StreamDelta::Thinking(t) => AgentEvent::ThinkingDelta { text: t.to_owned() },
                    StreamDelta::ToolInput { id, name, json } => AgentEvent::ToolInputDelta {
                        id: id.to_owned(),
                        name: name.to_owned(),
                        partial_json: json.to_owned(),
                    },
                };
                emit(events, event);
            };
            let started = Instant::now();
            let response = self.client.send(&request, &on_delta).await?;
            self.note_timing(Timing {
                at: Timing::now_ms(),
                kind: "model".to_owned(),
                step,
                ms: started.elapsed().as_millis() as u64,
                name: None,
                tool_use_ids: response
                    .content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::ToolUse { id, .. } => Some(id.clone()),
                        _ => None,
                    })
                    .collect(),
                wait_ms: None,
                is_error: None,
                input_tokens: Some(
                    response.usage.input_tokens
                        + response.usage.cache_read_input_tokens
                        + response.usage.cache_creation_input_tokens,
                ),
                output_tokens: Some(response.usage.output_tokens),
            });
            usage.add(&response.usage);
            self.total_usage.add(&response.usage);
            emit(events, AgentEvent::StepUsage { usage: response.usage });

            let calls: Vec<ToolCall> = response
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, name, input } => Some(ToolCall {
                        id: id.clone(),
                        name: name.clone(),
                        input: input.clone(),
                    }),
                    _ => None,
                })
                .collect();
            // Cut off while still reasoning, before writing a word: the reasoning is not sent back
            // to the model, so "continue where you stopped" makes it plan the whole job again.
            let thought_only = response.stop_reason == StopReason::MaxTokens
                && !response
                    .content
                    .iter()
                    .any(|b| matches!(b, ContentBlock::Text { text } if !text.trim().is_empty()));
            if !response.content.is_empty() {
                pending.push(Message {
                    role: Role::Assistant,
                    content: response.content,
                });
            }
            let raw = self.raw_estimate(&pending, &specs, &system);
            self.tracker.record(&response.usage, raw);
            debug!(step, context_tokens = self.tracker.current(raw), "context after response");

            if calls.is_empty() {
                if response.stop_reason == StopReason::MaxTokens && continuations < MAX_CONTINUATIONS {
                    continuations += 1;
                    let (prompt, message) = if thought_only {
                        info!(step, continuations, "reasoning used the whole output limit; asking for the next action");
                        (THINKING_CUT_PROMPT, "the model's reasoning used the whole output limit; asking it to act instead")
                    } else {
                        info!(step, continuations, "reply hit max_tokens; asking the model to continue");
                        (CONTINUE_PROMPT, "the reply hit the output token limit; asking the model to continue")
                    };
                    emit(events, AgentEvent::Warning { message: message.to_owned() });
                    pending.push(Message::user_text(prompt));
                    self.commit(std::mem::take(&mut pending), events);
                    continue;
                }
                self.commit(pending, events);
                let context = self.usage_with(&[], &specs, &system);
                info!(step, stop_reason = ?response.stop_reason, context_tokens = context.tokens, "turn finished");
                return Ok(TurnOutcome {
                    stop_reason: response.stop_reason,
                    steps: step,
                    usage,
                    context,
                });
            }

            debug!(step, tool_calls = calls.len(), "running tool calls");
            let keys: Vec<String> = calls.iter().map(ToolCall::key).collect();
            let names: Vec<String> = calls.iter().map(|c| c.name.clone()).collect();
            let mut results = self.execute_calls(calls, events, step).await;
            // A held-back tool called by name without tool_search is loaded so its definition
            // is there for the next call.
            for name in &names {
                if crate::tools::is_deferrable(name) {
                    self.deferred.load(name);
                }
            }

            // Loop guard: the same call failing over and over means the model
            // is stuck. Warn it first, then end the turn. A command that exits
            // non-zero counts as failing too, and the count survives edits in
            // between: rewriting a script and running it again is the same attempt.
            let mut stuck = None;
            for ((key, name), block) in keys.iter().zip(&names).zip(results.iter_mut()) {
                let ContentBlock::ToolResult { content, is_error, .. } = block else { continue };
                if !failed_call(content, *is_error) {
                    if advances_task(name, content) {
                        shell_failures = 0;
                    }
                    failures.remove(key);
                    continue;
                }
                failed_calls += 1;
                if name == "shell" {
                    shell_failures += 1;
                    if matches!(shell_failures, SHELL_FAILURE_WARN_AT | SHELL_FAILURE_STOP_AT) {
                        content.push_str(&format!(
                            "\n\n[ant] {shell_failures} shell calls have failed without a successful edit or user answer. \
                             For file lookups, switch to the dedicated glob, grep, or read_file tools if available. \
                             For other commands, check the error and change approach before using shell again."
                        ));
                    }
                }
                let n = failures.entry(key.clone()).or_insert(0);
                *n += 1;
                if *n >= REPEAT_WARN_AT {
                    warn!(tool = %name, attempts = *n, "same tool call keeps failing");
                    content.push_str(&format!(
                        "\n\n[ant] This exact call has now failed {n} times in this turn (editing a file \
                         in between and running it again still counts). Do not repeat it; try a \
                         different approach or ask the user for help."
                    ));
                }
                if *n >= REPEAT_STOP_AT {
                    stuck = Some((name.clone(), *n));
                }
            }
            // Failure budget: different calls failing one after another (a new
            // script each time) slip past the guard above.
            if failed_calls >= next_failure_nudge
                && let Some(ContentBlock::ToolResult { content, .. }) = results.last_mut()
            {
                next_failure_nudge = failed_calls + FAILURE_NUDGE_EVERY;
                warn!(failed_calls, "many tool calls failed this turn; nudging the model");
                content.push_str(&format!(
                    "\n\n[ant] {failed_calls} tool calls have failed so far in this turn. Stop trying \
                     variations of the same approach. Say in one line what keeps failing and why, then \
                     either switch to a clearly different approach or stop and ask the user."
                ));
            }
            // Lesson reminder: once something failed and a later call of the
            // same tool works, the model has just learned something worth
            // keeping. Remind it once per turn to save it.
            if self.lessons.is_some() && self.tools.get("remember_lesson").is_some() && !lesson_reminded {
                for (name, block) in names.iter().zip(results.iter_mut()) {
                    let ContentBlock::ToolResult { content, is_error, .. } = block else { continue };
                    if failed_call(content, *is_error) {
                        failed_tools.insert(name.clone());
                    } else if failed_tools.contains(name) {
                        content.push_str(LESSON_REMINDER);
                        lesson_reminded = true;
                        break;
                    }
                }
            }
            // Investigations can be read-only. Nudge away from repeated checks
            // without assuming the task needs an edit.
            if names.iter().zip(&results).any(|(name, result)| {
                matches!(result, ContentBlock::ToolResult { content, is_error: false, .. }
                    if advances_task(name, content))
            }) {
                looking = 0;
            } else {
                looking += 1;
                if looking % LOOKING_NUDGE_EVERY == 0
                    && let Some(ContentBlock::ToolResult { content, .. }) = results.last_mut()
                {
                    warn!(steps = looking, "many steps without changing anything; nudging the model");
                    content.push_str(&format!(
                        "\n\n[ant] {looking} steps in a row without changing a file or asking the user. \
                         Avoid repeating checks. If the task only asks for review or investigation and you have enough evidence, \
                         report your findings. If an error message or what you have read already suggests a fix, \
                         apply it and check the result instead of reading further. Otherwise take the next \
                         authorized step or explain the blocker."
                    ));
                }
            }
            // Progress check: a long turn keeps the user waiting with no idea how
            // far along it is. Every so many steps, ask the model to say so.
            if step % PROGRESS_CHECK_EVERY == 0
                && let Some(ContentBlock::ToolResult { content, .. }) = results.last_mut()
            {
                info!(step, "long turn; asking the model for a progress update");
                content.push_str(&format!(
                    "\n\n[ant] This turn has taken {step} steps. Before the next tool call, tell the user \
                     briefly what is done and what remains. Then continue the authorized work in this turn. \
                     Ask the user only if a decision or permission is needed to proceed. If repeated attempts \
                     are failing, change approach or explain the blocker."
                ));
            }
            // Stale plan: models write the task list at the start and then forget it, so the user
            // watches "0 of 6 done" while the work goes on. Remind them while items are still open.
            let updated_plan = names.iter().zip(&results).any(|(name, result)| {
                name == "todo_write" && matches!(result, ContentBlock::ToolResult { is_error: false, .. })
            });
            if updated_plan {
                since_plan_update = 0;
            } else if self.tools.get("todo_write").is_some()
                && latest_todos(&self.history).is_some_and(|todos| has_open_items(&todos))
            {
                since_plan_update += 1;
                let due = since_plan_update == TODO_NUDGE_FIRST
                    || (since_plan_update > TODO_NUDGE_FIRST
                        && (since_plan_update - TODO_NUDGE_FIRST) % TODO_NUDGE_AGAIN == 0);
                if due
                    && let Some(ContentBlock::ToolResult { content, .. }) = results.last_mut()
                {
                    info!(steps = since_plan_update, "task list not updated; reminding the model");
                    content.push_str(&format!(
                        "\n\n[ant] Your task list has not been updated for {since_plan_update} steps. If you \
                         finished an item, call todo_write now to mark it completed and the next one \
                         in_progress, then carry on."
                    ));
                }
            }
            pending.push(Message {
                role: Role::User,
                content: results,
            });
            self.commit(std::mem::take(&mut pending), events);
            if let Some((tool, attempts)) = stuck {
                return Err(AgentError::RepeatedToolFailure { tool, attempts });
            }
            if shell_failures >= SHELL_FAILURE_STOP_AT {
                return Err(AgentError::ShellFailureBudget { attempts: shell_failures });
            }
        }

        warn!(limit = self.config.max_steps, "turn hit the step limit");
        Err(AgentError::MaxStepsExceeded {
            limit: self.config.max_steps,
        })
    }

    /// Keeps the next request within the context window: prunes old tool
    /// results first, then summarizes the older conversation if that was
    /// not enough. Returns tokens spent on a summary, if one was made.
    async fn fit_context(&mut self, pending: &[Message], specs: &[ToolSpec], system: &str, events: &EventSender) -> Usage {
        let mut spent = Usage::default();
        let limits = self.config.context;
        let mut before = self.usage_with(pending, specs, system).tokens;
        // Only when space runs short, and first: the bodies of old file writes are on disk and can
        // be read back. Doing it every step made the model forget the code it had just written
        // (and the interfaces between its own files), and rewriting the middle of the history each
        // step also cost the server's prompt cache.
        if before > limits.tokens_at(limits.prune_at) {
            let (calls, freed) = compact_tool_inputs(&mut self.history, KEEP_RECENT_INPUTS);
            if calls > 0 {
                debug!(calls, freed, "compacted old file-writing tool inputs");
                before = self.usage_with(pending, specs, system).tokens;
            }
        }
        if before > limits.tokens_at(limits.prune_at) {
            let to_free = before.saturating_sub(limits.tokens_at(limits.prune_to));
            let (results, freed) =
                prune_tool_results(&mut self.history, limits.keep_recent_results, to_free);
            if results > 0 {
                // A remembered read may no longer be visible to the model.
                self.ctx.forget_reads();
                let after = before.saturating_sub(freed);
                info!(results, tokens_before = before, tokens_after = after, "pruned old tool results");
                emit(
                    events,
                    AgentEvent::ContextPruned {
                        results,
                        tokens_before: before,
                        tokens_after: after,
                    },
                );
            }
        }
        if limits.auto_compact && self.usage_with(pending, specs, system).tokens > limits.tokens_at(limits.prune_at) {
            match self.compact_with_prompt(events, system, system).await {
                Ok(Some(c)) => spent = c.usage,
                Ok(None) => {}
                Err(err) => {
                    let msg = error_chain(&err);
                    warn!(error = %msg, "automatic compaction failed");
                    emit(events, AgentEvent::Warning {
                        message: format!("could not summarize the conversation to save context: {msg}"),
                    });
                }
            }
        }
        let now = self.usage_with(pending, specs, system);
        if now.tokens > limits.tokens_at(limits.warn_at) {
            warn!(tokens = now.tokens, window = now.window, "context nearly full");
            emit(
                events,
                AgentEvent::Warning {
                    message: format!(
                        "the conversation uses about {}% of the context window; start a new conversation soon to avoid errors",
                        now.percent()
                    ),
                },
            );
        }
        spent
    }

    /// Runs a step's tool calls and returns their results in call order.
    ///
    /// Consecutive read-only calls form a batch: permission is settled for
    /// each one in order (prompts are never shown concurrently), then the
    /// approved ones run in parallel. Any other call runs on its own, so a
    /// write is never reordered with the reads around it.
    /// Writes a timing line to the session file, if there is one. Losing one
    /// is not worth stopping the turn for.
    fn note_timing(&mut self, timing: Timing) {
        if let Some(writer) = self.session.as_mut()
            && let Err(e) = writer.timing(timing)
        {
            debug!(error = %error_chain(&e), "could not write a timing line");
        }
    }

    async fn execute_calls(&mut self, calls: Vec<ToolCall>, events: &EventSender, step: usize) -> Vec<ContentBlock> {
        let mut results = Vec::with_capacity(calls.len());
        let mut start = 0;
        while start < calls.len() {
            let mut end = start + 1;
            if self.is_read_only(&calls[start]) {
                while end < calls.len() && self.is_read_only(&calls[end]) {
                    end += 1;
                }
            }
            let batch = &calls[start..end];

            let mut slots: Vec<Option<ContentBlock>> = vec![None; batch.len()];
            let mut approved = Vec::new();
            let mut waits = vec![0u64; batch.len()];
            for (i, call) in batch.iter().enumerate() {
                let asked = Instant::now();
                match self.authorize(call, events).await {
                    Ok(tool) => approved.push((i, tool)),
                    Err(block) => slots[i] = Some(block),
                }
                waits[i] = asked.elapsed().as_millis() as u64;
            }
            if approved.len() > 1 {
                debug!(calls = approved.len(), "running read-only tool calls in parallel");
            }
            let this = &*self;
            let outputs = join_all(approved.iter().map(|(i, tool)| async move {
                let started = Instant::now();
                let out = this.run_tool(tool.as_ref(), &batch[*i], events).await;
                (out, started.elapsed().as_millis() as u64)
            }))
            .await;
            let mut timings = Vec::new();
            for ((i, _), (out, ms)) in approved.iter().zip(outputs) {
                let is_error = matches!(&out, ContentBlock::ToolResult { is_error: true, .. });
                timings.push(Timing {
                    at: Timing::now_ms(),
                    kind: "tool".to_owned(),
                    step,
                    ms,
                    name: Some(batch[*i].name.clone()),
                    tool_use_ids: vec![batch[*i].id.clone()],
                    wait_ms: (waits[*i] > 0).then_some(waits[*i]),
                    is_error: Some(is_error),
                    input_tokens: None,
                    output_tokens: None,
                });
                slots[*i] = Some(out);
            }
            for t in timings {
                self.note_timing(t);
            }
            results.extend(slots.into_iter().flatten());
            start = end;
        }
        results
    }

    fn is_read_only(&self, call: &ToolCall) -> bool {
        self.tools.get(&call.name).is_some_and(|t| t.is_read_only_call(&call.input))
    }

    /// Looks up the tool and settles permission. `Err` is the tool result to
    /// send back instead of running it.
    async fn authorize(
        &mut self,
        call: &ToolCall,
        events: &EventSender,
    ) -> Result<Arc<dyn Tool>, ContentBlock> {
        let (id, name, input) = (&call.id, call.name.as_str(), &call.input);
        let Some(tool) = self.tools.get(name) else {
            warn!(tool = name, "model called an unknown tool");
            let known: Vec<_> = self.tools.names().collect();
            let msg = format!(
                "{}. Available tools: {}",
                ToolError::UnknownTool(name.to_owned()),
                known.join(", ")
            );
            return Err(tool_result(id.clone(), msg, true));
        };

        let summary = tool.summarize(input);
        emit(
            events,
            AgentEvent::ToolCallStarted {
                id: id.clone(),
                name: name.to_owned(),
                summary: summary.clone(),
            },
        );

        let operations = tool.operations(input, &self.ctx);
        match self.policy.check_all(&operations) {
            Verdict::Allow => Ok(tool),
            Verdict::Deny(reason) => {
                info!(tool = name, %summary, %reason, "tool call blocked by policy");
                Err(denied(
                    events,
                    id.clone(),
                    name,
                    &reason,
                    format!(
                        "This tool call was blocked: {reason}. Do not retry it or work around \
                         the rule; tell the user what you were trying to do."
                    ),
                ))
            }
            Verdict::Ask(ask) => {
                let request = PermissionRequest {
                    tool_use_id: id.clone(),
                    tool: name.to_owned(),
                    summary: summary.clone(),
                    reason: ask.reason.clone(),
                    remember: ask.remember.as_ref().map(crate::policy::Grant::describe),
                    input: input.clone(),
                };
                match self.permissions.decide(&request).await {
                    PermissionDecision::Allow => Ok(tool),
                    PermissionDecision::AllowAlways => {
                        if let Some(grant) = ask.remember {
                            if let Some(store) = &self.grant_store {
                                info!(tool = name, grant = %grant.describe(), "permission remembered");
                                if let Err(e) = store.add(&self.ctx.cwd, grant.clone()) {
                                    // Still allowed for this session; it will be asked again next time.
                                    tracing::warn!(error = %e, "could not save the remembered approval");
                                }
                            } else {
                                info!(tool = name, grant = %grant.describe(), "permission remembered for this session");
                            }
                            self.policy.grant(grant);
                        }
                        Ok(tool)
                    }
                    PermissionDecision::Deny => {
                        info!(tool = name, %summary, "tool call denied by user");
                        Err(denied(
                            events,
                            id.clone(),
                            name,
                            "denied by the user",
                            "The user denied permission for this tool call. Do not retry it; ask \
                             the user how they would like to proceed."
                                .to_owned(),
                        ))
                    }
                    PermissionDecision::Unavailable => {
                        info!(tool = name, %summary, "tool call refused: nobody to approve it");
                        Err(denied(
                            events,
                            id.clone(),
                            name,
                            "needs approval, and nobody can approve it in this run",
                            format!(
                                "This call needs the user's approval ({}), but this run is \
                                 non-interactive, so it was refused. Do not retry it. Finish what \
                                 you can without it and say what was not done.",
                                ask.reason
                            ),
                        ))
                    }
                }
            }
        }
    }

    /// Runs an authorized call. Takes `&self` so a batch can run in parallel.
    async fn run_tool(&self, tool: &dyn Tool, call: &ToolCall, events: &EventSender) -> ContentBlock {
        let (id, name) = (call.id.clone(), call.name.as_str());
        info!(tool = name, summary = %tool.summarize(&call.input), "running tool");
        let started = Instant::now();
        // Keep the originals of files this call will change, for rewind.
        for op in tool.operations(&call.input, &self.ctx) {
            if let Operation::Write(path) = op {
                self.checkpoints().snapshot(&path);
            }
        }
        if !self.hooks.is_empty() {
            let pre = self.hooks.pre(name, &call.input, &self.ctx.cwd).await;
            for message in pre.warnings {
                emit(events, AgentEvent::Warning { message });
            }
            if let Some(reason) = pre.blocked {
                info!(tool = name, "blocked by a pre_tool hook");
                let message = format!("A pre_tool hook blocked this call: {reason}");
                return denied(events, id, name, "blocked by a hook", message);
            }
        }
        let ctx = self.ctx.with_progress(id.clone(), events.clone());
        let result = tool.call_rich(call.input.clone(), &ctx).await;
        if result.is_ok()
            && let Some(event) = tool.success_event(&call.input)
        {
            emit(events, event);
        }
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let (mut content, is_error, attachments) = match result {
            Ok(out) => (truncate_output(&out.text, MAX_TOOL_OUTPUT_CHARS), false, out.attachments),
            Err(err) => {
                let rendered = err.render();
                warn!(tool = name, duration_ms, error = %rendered, "tool call failed");
                (rendered, true, Vec::new())
            }
        };
        if !is_error {
            debug!(tool = name, duration_ms, output_chars = content.len(), "tool call succeeded");
        }

        // Preview before hook feedback is added, so it shows the tool's own output.
        let preview = truncate_chars(content.lines().find(|l| !l.trim().is_empty()).unwrap_or(""), PREVIEW_CHARS).to_owned();
        if !self.hooks.is_empty() {
            let post = self.hooks.post(name, &call.input, &content, is_error, &self.ctx.cwd).await;
            for message in post.warnings {
                emit(events, AgentEvent::Warning { message });
            }
            if let Some(feedback) = post.feedback {
                content.push_str(&format!("\n\n[ant] A post_tool hook reported:\n{feedback}"));
            }
        }
        emit(
            events,
            AgentEvent::ToolCallFinished {
                id: id.clone(),
                name: name.to_owned(),
                is_error,
                preview,
                duration_ms,
            },
        );
        ContentBlock::ToolResult { tool_use_id: id, content, is_error, attachments }
    }

    /// History plus not-yet-committed messages, with same-role neighbours merged.
    fn request_messages(&self, pending: &[Message]) -> Vec<Message> {
        let mut messages = self.history.clone();
        for msg in pending {
            push_merged(&mut messages, msg.clone());
        }
        messages
    }

    /// Adds a completed step to history and the session file. A failing
    /// session write never stops the conversation: it is reported once and
    /// saving is turned off.
    fn commit(&mut self, messages: Vec<Message>, events: &EventSender) {
        if let Some(writer) = self.session.as_mut()
            && let Err(err) = writer.append(&messages)
        {
            let msg = error_chain(&err);
            warn!(error = %msg, "session saving disabled after a write error");
            emit(
                events,
                AgentEvent::Warning {
                    message: format!("could not save the session, saving is now off: {msg}"),
                },
            );
            self.session = None;
        }
        for msg in messages {
            push_merged(&mut self.history, msg);
        }
    }
}

/// Room always left for the answer when thinking is on.
const MIN_ANSWER_TOKENS: u32 = 1024;
/// The API's smallest thinking budget.
const MIN_THINKING_TOKENS: u32 = 1024;
const PLAN_MODE_PROMPT: &str = "\n\n# Plan mode is on\n\
    You can read and search, but you cannot change files or run commands: those calls are \
    refused. Investigate what you need, then present a concrete plan: the files you would \
    change and how, in order, and how you would verify it. Do not attempt the changes. End by \
    asking the user to approve the plan; they will turn plan mode off when they want you to start.";

/// Compaction keeps the last turn as it is when it fits in this share of
/// the context window.
const COMPACT_KEEP_FRACTION: f64 = 0.25;
/// Room for the summary. Reasoning models spend part of it thinking.
const SUMMARY_MAX_TOKENS: u32 = 16_384;
/// Times a cut-off summary is asked to go on.
const SUMMARY_CONTINUATIONS: usize = 2;
const SUMMARY_CONTINUE: &str = "[ant] Your summary was cut off by the output token limit. \
    Continue it exactly where it stopped, without repeating what you already wrote. Do not call tools.";

/// The last successful todo update. An empty list records an explicit clear.
fn latest_todos(messages: &[Message]) -> Option<String> {
    let mut successful = std::collections::HashSet::new();
    let input = messages.iter().rev().flat_map(|m| m.content.iter().rev()).find_map(|b| match b {
        ContentBlock::ToolResult { tool_use_id, is_error: false, .. } => {
            successful.insert(tool_use_id);
            None
        }
        ContentBlock::ToolUse { id, name, input }
            if name == "todo_write" && successful.contains(id) => Some(input),
        _ => None,
    })?;
    let items = input.get("todos")?.as_array()?;
    let lines: Vec<String> = items
        .iter()
        .filter_map(|t| {
            let content = t.get("content")?.as_str()?;
            let status = t.get("status").and_then(serde_json::Value::as_str).unwrap_or("pending");
            Some(format!("- [{status}] {content}"))
        })
        .collect();
    Some(lines.join("\n"))
}
const COMPACT_SYSTEM: &str = "You write summaries of coding-agent conversations so the work can \
    continue in a fresh context. You will be given a conversation between a user and an AI \
    coding agent, including its tool calls. Do not call any tools and do not continue the work: \
    only write the summary.";
const COMPACT_REQUEST: &str = "[ant] The conversation above is about to be removed to save \
    context. Write a summary that lets you continue the work without it. Be specific and \
    complete, in this order:\n\
    1. What the user asked for, including their exact constraints and preferences.\n\
    2. What has been done: files created or changed (with paths) and what changed in each.\n\
    3. Important facts found: how the code is organised, key functions and where they are, \
       commands that work, errors hit and how they were fixed.\n\
    4. What was in progress when this summary was written and the exact next step.\n\
    5. Anything still unresolved or waiting on the user.\n\
    Be concise: facts, paths and decisions, not narration. Write plain text. Do not call tools.";

const MAX_CONTINUATIONS: usize = 3;
/// Tools that change something or hand over to the user; any of them resets
/// the investigation guard.
const ACTING_TOOLS: &[&str] = &["write_file", "edit_file", "multi_edit", "notebook_edit", "xlsx_edit", "docx_edit", "create_skill", "ask_user"];
/// Steps of only looking around before the model is nudged (and again every
/// this many after).
const LOOKING_NUDGE_EVERY: usize = 20;

/// Added to the first result that works after a failure, when lessons are on.
const LESSON_REMINDER: &str = "\n\n[ant] That worked after an earlier failure. If what fixed it is \
    something about this machine, tool or project that would trip up a future session (not a \
    one-off typo), save it now with remember_lesson in one or two sentences, then carry on.";

/// A call that failed: an error result, or a command with a non-zero exit code.
fn failed_call(content: &str, is_error: bool) -> bool {
    is_error || content.strip_prefix("exit code: ").is_some_and(|rest| !rest.starts_with("0\n") && !rest.starts_with("0\r"))
}
fn advances_task(name: &str, content: &str) -> bool {
    ACTING_TOOLS.contains(&name) && (name != "ask_user" || content.starts_with("The user answered:"))
}

const SHELL_FAILURE_WARN_AT: usize = 3;
const SHELL_FAILURE_STOP_AT: usize = 8;
const REPEAT_WARN_AT: usize = 3;
const REPEAT_STOP_AT: usize = 5;
/// Failed calls in one turn (any tool, any input) before the model is told to
/// change approach, and again every this many after.
const FAILURE_NUDGE_EVERY: usize = 6;
/// Steps in one turn between requests for a progress update to the user.
const PROGRESS_CHECK_EVERY: usize = 25;
/// Steps without a todo_write, while the list has open items, before the model is reminded to
/// update it. One item often takes several reads and edits, so a shorter wait mostly nags.
const TODO_NUDGE_FIRST: usize = 12;
/// Further steps between reminders while the list stays unchanged.
const TODO_NUDGE_AGAIN: usize = 24;

/// Whether a list from [`latest_todos`] still has pending or in-progress items.
fn has_open_items(todos: &str) -> bool {
    todos.lines().any(|line| line.starts_with("- [pending]") || line.starts_with("- [in_progress]"))
}
const CONTINUE_PROMPT: &str = "[ant] Your previous reply was cut off by the output token limit. \
    Continue exactly where you stopped. If you were writing a large tool call, split it into \
    smaller calls.";
const THINKING_CUT_PROMPT: &str = "[ant] Your reasoning used up the whole output limit before you \
    wrote anything, and that reasoning is not kept, so continuing it would only start over. Do not \
    plan the whole job again and do not draft file contents in your reasoning. Decide the single \
    next action and make that tool call now, with little or no reasoning first. Write one file per \
    call and keep each under about 300 lines; plan the rest as you go.";

struct ToolCall {
    id: String,
    name: String,
    input: Value,
}

impl ToolCall {
    /// Identifies "the same call" for the loop guard.
    fn key(&self) -> String {
        format!("{}:{}", self.name, self.input)
    }
}

fn denied(
    events: &EventSender,
    id: String,
    name: &str,
    reason: &str,
    message: String,
) -> ContentBlock {
    emit(
        events,
        AgentEvent::ToolCallDenied {
            id: id.clone(),
            name: name.to_owned(),
            reason: reason.to_owned(),
        },
    );
    tool_result(id, message, true)
}

fn tool_result(tool_use_id: String, content: String, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id,
        content,
        is_error,
        attachments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::PRUNED_PLACEHOLDER;
    use crate::llm::mock::{ScriptedClient, text_response, tool_response};
    use crate::permission::{AllowAll, DenyAll};
    use crate::session::SessionStore;
    use serde_json::json;
    use tokio::sync::mpsc;

    fn agent(
        dir: &Path,
        client: Arc<ScriptedClient>,
        permissions: Arc<dyn PermissionHandler>,
    ) -> Agent {
        Agent::new(
            client,
            ToolRegistry::with_defaults(),
            permissions,
            ToolContext::new(dir),
            AgentConfig::new("test-model", dir),
        )
    }

    fn drain(rx: &mut mpsc::UnboundedReceiver<AgentEvent>) -> Vec<AgentEvent> {
        std::iter::from_fn(|| rx.try_recv().ok()).collect()
    }

    #[test]
    fn a_tool_filter_removes_tools_and_covers_later_ones() {
        let dir = tempfile::tempdir().unwrap();
        let mut a = agent(dir.path(), Arc::new(ScriptedClient::new([])), Arc::new(AllowAll));
        a.enable_subagents();
        assert!(a.tools.get("shell").is_some() && a.tools.get("task").is_some());
        a.set_tool_filter(ToolFilter::new(vec!["read_file".into(), "glob".into()], vec![]));
        let names: Vec<_> = a.tools.names().collect();
        assert_eq!(names, ["glob", "read_file", "tool_search"], "shell, writes and the task tool are gone");
        // A tool registered afterwards is dropped too.
        a.register_tool(crate::tools::WebFetch);
        assert!(a.tools.get("web_fetch").is_none());
    }

    #[tokio::test]
    async fn runs_tool_then_finishes() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "write_file", json!({"path": "hi.txt", "content": "hi"})),
            text_response("done"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, mut rx) = mpsc::unbounded_channel();

        let outcome = agent.run_turn("make hi.txt", &tx, &CancellationToken::new()).await.unwrap();

        assert_eq!(outcome.steps, 2);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert!(outcome.context.tokens > 0);
        assert_eq!(std::fs::read_to_string(dir.path().join("hi.txt")).unwrap(), "hi");

        let roles: Vec<_> = agent.history().iter().map(|m| m.role).collect();
        assert_eq!(roles, [Role::User, Role::Assistant, Role::User, Role::Assistant]);

        let second = &client.requests()[1];
        assert!(matches!(
            second.last().unwrap().content[0],
            ContentBlock::ToolResult { is_error: false, .. }
        ));

        let events = drain(&mut rx);
        assert!(events.iter().any(|e| matches!(e, AgentEvent::ToolCallFinished { is_error: false, .. })));
        assert!(events.contains(&AgentEvent::TextDelta { text: "done".into() }));
    }

    #[tokio::test]
    async fn tool_errors_go_back_to_the_model() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "read_file", json!({"path": "missing.txt"})),
            tool_response("t2", "no_such_tool", json!({})),
            text_response("ok"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();

        let reqs = client.requests();
        let result_text = |req: &Vec<Message>| match &req.last().unwrap().content[0] {
            ContentBlock::ToolResult { content, is_error, .. } => {
                assert!(is_error);
                content.clone()
            }
            other => panic!("expected tool result, got {other:?}"),
        };
        assert!(result_text(&reqs[1]).contains("failed to read"));
        assert!(result_text(&reqs[2]).contains("unknown tool `no_such_tool`"));
    }

    #[tokio::test]
    async fn denied_permission_skips_the_tool() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "write_file", json!({"path": "x.txt", "content": "x"})),
            text_response("ok"),
        ]));
        let mut agent = agent(dir.path(), client, Arc::new(DenyAll));
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();

        assert!(!dir.path().join("x.txt").exists());
        assert!(drain(&mut rx).iter().any(|e| matches!(e, AgentEvent::ToolCallDenied { .. })));
    }

    #[tokio::test]
    async fn stops_at_step_limit_with_consistent_history() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "read_file", json!({"path": "a"})),
            tool_response("t2", "read_file", json!({"path": "a"})),
        ]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        agent.config.max_steps = 2;
        let (tx, _rx) = mpsc::unbounded_channel();

        let err = agent.run_turn("loop", &tx, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, AgentError::MaxStepsExceeded { limit: 2 }));
        assert_eq!(agent.history().last().unwrap().role, Role::User);
    }

    #[tokio::test]
    async fn failed_request_keeps_history_valid_for_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([text_response("first")]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("one", &tx, &CancellationToken::new()).await.unwrap();
        assert!(agent.run_turn("two", &tx, &CancellationToken::new()).await.is_err());
        assert_eq!(agent.history().len(), 2);
    }

    #[tokio::test]
    async fn prunes_old_tool_results_when_context_is_large() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("big.txt"), "word\n".repeat(2000)).unwrap();
        // Different ranges: an unchanged re-read of the same range is answered briefly.
        let read = |offset: usize| json!({"path": "big.txt", "offset": offset});
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "read_file", read(1)),
            tool_response("t2", "read_file", read(2)),
            tool_response("t3", "read_file", read(3)),
            tool_response("t4", "read_file", read(1)),
            text_response("done"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.config.context = ContextLimits {
            // Room for the tool definitions too, which count toward the context.
            window: 13_000,
            keep_recent_results: 1,
            // This fixture scripts normal requests only. Compaction has its own tests.
            auto_compact: false,
            ..ContextLimits::default()
        };
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("read three ranges and revisit the first", &tx, &CancellationToken::new()).await.unwrap();

        assert!(drain(&mut rx).iter().any(|e| matches!(e, AgentEvent::ContextPruned { .. })));
        let last_request = client.requests().pop().unwrap();
        let pruned = last_request
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == PRUNED_PLACEHOLDER))
            .count();
        assert!(pruned >= 1);
        assert!(last_request.iter().flat_map(|m| &m.content).any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, content, .. }
                if tool_use_id == "t4" && content.starts_with("     1\tword"))
        }), "the model can reread a pruned range");
    }

    #[test]
    fn compaction_uses_only_successful_todo_updates_and_respects_clearing() {
        let update = |id: &str, todos: serde_json::Value, is_error: bool| [
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse {
                    id: id.to_owned(),
                    name: "todo_write".to_owned(),
                    input: json!({"todos": todos}),
                }],
            },
            Message {
                role: Role::User,
                content: vec![tool_result(id.to_owned(), PRUNED_PLACEHOLDER.to_owned(), is_error)],
            },
        ];
        let mut messages = Vec::from(update("valid", json!([{"content": "Verify", "status": "pending"}]), false));
        messages.extend(update("rejected", json!([
            {"content": "One", "status": "in_progress"},
            {"content": "Two", "status": "in_progress"}
        ]), true));
        messages.push(update("unfinished", json!([]), false)[0].clone());
        assert_eq!(latest_todos(&messages).as_deref(), Some("- [pending] Verify"));
        messages.extend(update("clear", json!([]), false));
        assert_eq!(latest_todos(&messages).as_deref(), Some(""));
    }

    #[tokio::test]
    async fn subagent_does_not_offer_user_questions_even_with_a_handler() {
        struct Questions;
        #[async_trait::async_trait]
        impl PermissionHandler for Questions {
            async fn decide(&self, _: &PermissionRequest) -> PermissionDecision {
                PermissionDecision::Allow
            }
            fn can_ask(&self) -> bool { true }
        }

        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("task", "task", json!({"description": "Find it", "prompt": "Find it."})),
            text_response("Nothing found."),
            text_response("Done."),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(Questions));
        agent.enable_subagents();
        let (tx, _rx) = mpsc::unbounded_channel();
        agent.run_turn("delegate", &tx, &CancellationToken::new()).await.unwrap();

        let names = client.tool_names();
        assert!(names[0].iter().any(|name| name == "ask_user"));
        assert!(!names[1].iter().any(|name| name == "ask_user"));
        assert!(!client.systems()[1].contains("Use ask_user"));
    }

    #[tokio::test]
    async fn compaction_rejects_tool_calls_and_leaves_history_intact() {
        let dir = tempfile::tempdir().unwrap();
        let mut bad_summary = tool_response("unexpected", "write_file", json!({"path": "unexpected.txt", "content": "no"}));
        bad_summary.content.insert(0, ContentBlock::Text { text: "Partial summary".to_owned() });
        // Even the retry without tools calls one: give up and leave the history alone.
        let client = Arc::new(ScriptedClient::new([text_response("Original answer"), bad_summary.clone(), bad_summary]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();
        agent.run_turn("remember the original", &tx, &CancellationToken::new()).await.unwrap();
        let before = serde_json::to_value(agent.history()).unwrap();

        assert!(matches!(agent.compact(&tx).await, Err(AgentError::CompactionToolCall)));
        assert_eq!(serde_json::to_value(agent.history()).unwrap(), before);
        assert!(!dir.path().join("unexpected.txt").exists());
        assert_eq!(client.requests().len(), 3, "one retry, not more");
    }

    /// Three file writes of `size` characters each, then a final answer.
    fn three_writes(size: usize) -> Vec<crate::types::ModelResponse> {
        let write = |id: &str, file: &str, c: char| tool_response(id, "write_file", json!({
            "path": file, "content": c.to_string().repeat(size)
        }));
        vec![write("w1", "a.ts", 'a'), write("w2", "b.ts", 'b'), write("w3", "c.ts", 'c'), text_response("done")]
    }

    #[tokio::test]
    async fn written_code_stays_in_the_conversation_while_there_is_room() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new(three_writes(2_000)));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("write three files", &tx, &CancellationToken::new()).await.unwrap();
        let last = sent(&client, client.requests().len() - 1);
        assert!(last.contains(&"a".repeat(2_000)), "the first file's code is still there");
        assert!(!last.contains("omitted from history"));
    }

    #[tokio::test]
    async fn old_written_code_is_dropped_first_when_space_runs_short() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new(three_writes(8_000)));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        // Room for the prompt and tools plus about two of the three files.
        // No summaries: this checks the cheaper step that runs before them.
        agent.config.context = ContextLimits {
            window: agent.context_usage().tokens + 5_000,
            auto_compact: false,
            ..ContextLimits::default()
        };
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("write three files", &tx, &CancellationToken::new()).await.unwrap();
        let last = sent(&client, client.requests().len() - 1);
        assert!(!last.contains(&"a".repeat(8_000)), "the oldest file's code was dropped");
        assert!(last.contains("omitted from history"));
        assert!(last.contains(&"c".repeat(8_000)), "the latest write is kept");
    }

    #[tokio::test]
    async fn an_open_task_list_left_unchanged_gets_a_reminder() {
        let dir = tempfile::tempdir().unwrap();
        let plan = |first: &str, second: &str| tool_response("plan", "todo_write", json!({"todos": [
            {"content": "Scaffold", "status": first},
            {"content": "Pages", "status": second}
        ]}));
        let look = || tool_response("g", "glob", json!({"pattern": "*"}));
        let mut script = vec![plan("in_progress", "pending")];
        script.extend((0..TODO_NUDGE_FIRST + TODO_NUDGE_AGAIN).map(|_| look()));
        // Updating the list resets the count; a finished list is never nagged about.
        script.push(plan("completed", "completed"));
        script.extend((0..TODO_NUDGE_FIRST).map(|_| look()));
        script.push(text_response("done"));
        let client = Arc::new(ScriptedClient::new(script));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("build it", &tx, &CancellationToken::new()).await.unwrap();
        let n = TODO_NUDGE_FIRST;
        let again = n + TODO_NUDGE_AGAIN;
        let reminders = |i: usize| sent(&client, i).matches("task list has not been updated").count();
        assert_eq!(reminders(again), 1, "only one reminder until {again} steps");
        assert_eq!(reminders(again + 1), 2, "a second reminder at {again} steps");
        let reminded = |i: usize| sent(&client, i).contains("task list has not been updated");
        assert!(!reminded(n), "not before {n} steps without an update");
        assert!(reminded(n + 1) && sent(&client, n + 1).contains(&format!("updated for {n} steps")));
        let last = sent(&client, client.requests().len() - 1);
        assert_eq!(last.matches("task list has not been updated").count(), 2, "none once every item is completed");
    }

    #[tokio::test]
    async fn a_summary_that_calls_a_tool_is_asked_again_without_tools() {
        let dir = tempfile::tempdir().unwrap();
        let bad_summary = tool_response("unexpected", "write_file", json!({"path": "unexpected.txt", "content": "no"}));
        let client = Arc::new(ScriptedClient::new([
            text_response("Original answer"),
            text_response("Second answer"),
            bad_summary,
            text_response("The user asked twice; nothing is left to do."),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();
        agent.run_turn("first", &tx, &CancellationToken::new()).await.unwrap();
        agent.run_turn("second", &tx, &CancellationToken::new()).await.unwrap();

        // The automatic path passes the turn's prompt and tools first.
        let system = agent.system_prompt();
        let done = agent.compact_with_prompt(&tx, &system, &system).await.unwrap();
        assert!(done.is_some(), "the retry's summary was used");
        assert!(serde_json::to_string(agent.history()).unwrap().contains("nothing is left to do"));
        assert!(!dir.path().join("unexpected.txt").exists());
        let (systems, tools) = (client.systems(), client.tool_names());
        assert!(!tools[2].is_empty() && systems[2] == system, "first try: the turn's prompt and tools");
        assert!(tools[3].is_empty() && systems[3] == COMPACT_SYSTEM, "retry: summary prompt, no tools");
    }

    #[tokio::test]
    async fn a_failed_subagent_uses_the_parent_context_limits_and_counts_usage() {
        let dir = tempfile::tempdir().unwrap();
        let mut script = vec![tool_response("task", "task", json!({
            "description": "Read a missing file",
            "prompt": "Read the file."
        }))];
        for i in 0..REPEAT_STOP_AT {
            let mut response = tool_response(&format!("read{i}"), "read_file", json!({"path": "missing.txt"}));
            response.usage.input_tokens = 37;
            script.push(response);
        }
        script.push(text_response("The delegated read failed."));
        let client = Arc::new(ScriptedClient::new(script));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.config.context = ContextLimits { window: 128, auto_compact: false, ..ContextLimits::default() };
        agent.enable_subagents();
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("delegate", &tx, &CancellationToken::new()).await.unwrap();

        assert_eq!(agent.total_usage().input_tokens, 37 * REPEAT_STOP_AT as u64);
        let last = client.requests().pop().unwrap();
        assert!(last.iter().flat_map(|m| &m.content).any(|block| {
            matches!(block, ContentBlock::ToolResult { tool_use_id, is_error: true, .. } if tool_use_id == "task")
        }));
        assert!(drain(&mut rx).iter().any(|event| matches!(event,
            AgentEvent::SubagentEvent { event, .. }
                if matches!(event.as_ref(), AgentEvent::Warning { message } if message.contains("context window"))
        )));
    }

    #[tokio::test]
    async fn a_saved_lesson_changes_the_system_prompt_on_the_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        let lesson = "Prefer literal paths when a name contains brackets.";
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "remember_lesson", json!({"lesson": lesson})),
            text_response("saved"),
            text_response("done"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.set_lessons(crate::lessons::Lessons::new(None, Some(dir.path())));
        let (tx, _rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();

        agent.run_turn("save a lesson", &tx, &cancel).await.unwrap();
        agent.run_turn("use the lesson", &tx, &cancel).await.unwrap();

        let prompts = client.systems();
        assert_eq!(prompts[0], prompts[1]);
        assert!(!prompts[0].contains(lesson));
        assert!(prompts[2].contains(lesson));
    }

    #[tokio::test]
    async fn saves_and_resumes_session() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path().join("sessions"));
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "glob", json!({"pattern": "*.txt"})),
            text_response("found nothing"),
            text_response("second answer"),
        ]));
        let mut first = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let writer = store.create(dir.path(), "test-model").unwrap();
        let id = writer.id().to_owned();
        first.attach_session(writer);
        let (tx, _rx) = mpsc::unbounded_channel();
        first.run_turn("find txt files", &tx, &CancellationToken::new()).await.unwrap();

        let loaded = store.load(&id).unwrap();
        assert_eq!(loaded.messages, first.history());

        let mut resumed = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        resumed.set_history(loaded.messages);
        resumed.attach_session(store.append_to(&id).unwrap());
        resumed.run_turn("and now?", &tx, &CancellationToken::new()).await.unwrap();

        // The resumed request carries the earlier conversation.
        assert_eq!(client.requests().last().unwrap().len(), 5);
        assert_eq!(store.load(&id).unwrap().messages.len(), 6);
    }

    #[tokio::test]
    async fn cancelled_turn_leaves_history_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([text_response("never")]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();
        let cancel = CancellationToken::new();
        cancel.cancel();

        let err = agent.run_turn("hi", &tx, &cancel).await.unwrap_err();
        assert!(matches!(err, AgentError::Cancelled));
        assert!(agent.history().is_empty());
    }

    #[tokio::test]
    async fn deny_rule_blocks_without_asking() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "shell", json!({"command": "git push origin main"})),
            text_response("ok"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.set_auto_approve(true);
        agent.set_permission_rules(crate::policy::PermissionRules {
            allow: vec![],
            deny: vec![crate::policy::Rule::parse("shell(git push *)").unwrap()],
        });
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("push", &tx, &CancellationToken::new()).await.unwrap();

        let denied = drain(&mut rx).into_iter().find_map(|e| match e {
            AgentEvent::ToolCallDenied { reason, .. } => Some(reason),
            _ => None,
        });
        assert!(denied.unwrap().contains("git push *"));
    }

    #[tokio::test]
    async fn secret_files_ask_even_in_yes_mode() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "KEY=secret").unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "read_file", json!({"path": ".env"})),
            text_response("ok"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(DenyAll));
        agent.set_auto_approve(true);
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("read env", &tx, &CancellationToken::new()).await.unwrap();

        let sent = serde_json::to_string(&client.requests()[1]).unwrap();
        assert!(!sent.contains("KEY=secret"));
        assert!(sent.contains("denied permission"));
    }

    /// A read-only tool that sleeps, to observe parallelism.
    struct Slow;

    #[async_trait::async_trait]
    impl Tool for Slow {
        fn name(&self) -> &'static str { "slow" }
        fn description(&self) -> &'static str { "sleeps" }
        fn input_schema(&self) -> Value { json!({"type": "object"}) }
        fn operations(&self, _: &Value, _: &ToolContext) -> Vec<crate::policy::Operation> { Vec::new() }
        fn is_read_only(&self) -> bool { true }
        fn summarize(&self, _: &Value) -> String { String::new() }
        async fn call(&self, input: Value, _: &ToolContext) -> Result<String, ToolError> {
            tokio::time::sleep(std::time::Duration::from_millis(300)).await;
            Ok(input["tag"].as_str().unwrap_or_default().to_owned())
        }
    }

    #[tokio::test]
    async fn read_only_calls_run_in_parallel_and_keep_order() {
        let dir = tempfile::tempdir().unwrap();
        let call = |id: &str, tag: &str| ContentBlock::ToolUse { id: id.into(), name: "slow".into(), input: json!({"tag": tag}) };
        let client = Arc::new(ScriptedClient::new([
            crate::types::ModelResponse {
                content: vec![call("a", "first"), call("b", "second"), call("c", "third")],
                stop_reason: StopReason::ToolUse,
                usage: Usage::default(),
            },
            text_response("done"),
        ]));
        let mut tools = ToolRegistry::new();
        tools.register(Slow);
        let mut agent = Agent::new(client.clone(), tools, Arc::new(AllowAll), ToolContext::new(dir.path()), AgentConfig::new("m", dir.path()));
        let (tx, _rx) = mpsc::unbounded_channel();

        let started = Instant::now();
        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();
        assert!(started.elapsed() < std::time::Duration::from_millis(800), "took {:?}", started.elapsed());

        let results: Vec<_> = client.requests()[1].last().unwrap().content.iter().map(|b| match b {
            ContentBlock::ToolResult { tool_use_id, content, .. } => (tool_use_id.clone(), content.clone()),
            other => panic!("{other:?}"),
        }).collect();
        assert_eq!(results, [("a".into(), "first".into()), ("b".into(), "second".into()), ("c".into(), "third".into())]);
    }

    #[tokio::test]
    async fn repeated_failing_call_warns_then_stops() {
        let dir = tempfile::tempdir().unwrap();
        let bad = || tool_response("t", "read_file", json!({"path": "nope.txt"}));
        let client = Arc::new(ScriptedClient::new([bad(), bad(), bad(), bad(), bad(), text_response("never")]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        let err = agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, AgentError::RepeatedToolFailure { attempts: 5, .. }), "{err:?}");
        let third = serde_json::to_string(&client.requests()[3]).unwrap();
        assert!(third.contains("failed 3 times in this turn"));
        assert_eq!(agent.history().last().unwrap().role, Role::User);
    }

    /// Answers like the shell tool, `exit code: N` first. N is the input's `exit`,
    /// else the next of the queued codes (so one unchanged call can fail, then work).
    struct Command(&'static str, std::sync::Mutex<std::collections::VecDeque<i64>>);

    #[async_trait::async_trait]
    impl Tool for Command {
        fn name(&self) -> &'static str { self.0 }
        fn description(&self) -> &'static str { "runs a pretend command" }
        fn input_schema(&self) -> Value { json!({"type": "object"}) }
        fn operations(&self, _: &Value, _: &ToolContext) -> Vec<crate::policy::Operation> { Vec::new() }
        fn is_read_only(&self) -> bool { true }
        fn summarize(&self, _: &Value) -> String { String::new() }
        async fn call(&self, input: Value, _: &ToolContext) -> Result<String, ToolError> {
            let queued = self.1.lock().unwrap().pop_front();
            let exit = input["exit"].as_i64().or(queued).unwrap_or(0);
            Ok(format!("exit code: {exit}\n--- stdout ---\nran {}\n", input["n"]))
        }
    }

    fn command_agent(dir: &Path, client: Arc<ScriptedClient>) -> Agent {
        command_agent_with_exits(dir, client, &[])
    }

    fn command_agent_with_exits(dir: &Path, client: Arc<ScriptedClient>, exits: &[i64]) -> Agent {
        let mut tools = ToolRegistry::new();
        tools.register(Command("command", std::sync::Mutex::new(exits.iter().copied().collect())));
        Agent::new(client, tools, Arc::new(AllowAll), ToolContext::new(dir), AgentConfig::new("m", dir))
    }

    fn sent(client: &ScriptedClient, request: usize) -> String {
        serde_json::to_string(&client.requests()[request]).unwrap()
    }

    #[tokio::test]
    async fn a_command_exiting_non_zero_counts_as_a_repeated_failure() {
        let dir = tempfile::tempdir().unwrap();
        let run = || tool_response("t", "command", json!({"exit": 1, "n": "script"}));
        let client = Arc::new(ScriptedClient::new([run(), run(), run(), run(), run(), text_response("never")]));
        let mut agent = command_agent(dir.path(), client.clone());
        let (tx, _rx) = mpsc::unbounded_channel();

        let err = agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, AgentError::RepeatedToolFailure { attempts: 5, .. }), "{err:?}");
        assert!(!sent(&client, 2).contains("failed 2 times"), "no warning before the third failure");
        assert!(sent(&client, 3).contains("failed 3 times in this turn"));
    }

    #[tokio::test]
    async fn a_command_that_works_resets_its_repeat_count() {
        let dir = tempfile::tempdir().unwrap();
        let run = || tool_response("t", "command", json!({"n": "script"}));
        let client = Arc::new(ScriptedClient::new([run(), run(), run(), run(), run(), text_response("done")]));
        let mut agent = command_agent_with_exits(dir.path(), client.clone(), &[1, 1, 0, 1, 1]);
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();
        assert!(!sent(&client, 5).contains("times in this turn"), "two failures since it last worked");
    }

    #[tokio::test]
    async fn many_different_failures_get_a_nudge() {
        let dir = tempfile::tempdir().unwrap();
        let mut script: Vec<_> = (0..FAILURE_NUDGE_EVERY)
            .map(|i| tool_response("t", "command", json!({"exit": 1, "n": i})))
            .collect();
        script.push(text_response("done"));
        let client = Arc::new(ScriptedClient::new(script));
        let mut agent = command_agent(dir.path(), client.clone());
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();
        let n = FAILURE_NUDGE_EVERY;
        assert!(!sent(&client, n - 1).contains("tool calls have failed"));
        assert!(sent(&client, n).contains(&format!("{n} tool calls have failed so far")));
    }

    #[tokio::test]
    async fn shell_failure_budget_catches_different_inputs_even_with_successful_probes() {
        let dir = tempfile::tempdir().unwrap();
        let mut script = Vec::new();
        for i in 0..SHELL_FAILURE_STOP_AT {
            script.push(tool_response(&format!("bad{i}"), "shell", json!({"exit": 1, "n": i})));
            if i + 1 < SHELL_FAILURE_STOP_AT {
                script.push(tool_response(&format!("ok{i}"), "shell", json!({"exit": 0, "n": i})));
            }
        }
        let client = Arc::new(ScriptedClient::new(script));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.register_tool(Command("shell", std::sync::Mutex::default()));
        let (tx, _rx) = mpsc::unbounded_channel();

        let err = agent.run_turn("debug the page", &tx, &CancellationToken::new()).await.unwrap_err();
        assert!(matches!(err, AgentError::ShellFailureBudget { attempts: SHELL_FAILURE_STOP_AT }));
        assert!(sent(&client, 2 * SHELL_FAILURE_WARN_AT - 1).contains("dedicated glob, grep, or read_file"));
        assert_eq!(client.requests().len(), 2 * SHELL_FAILURE_STOP_AT - 1);
        assert_eq!(agent.history().last().unwrap().role, Role::User);
    }

    /// Stands in for an MCP tool with a large definition (about 4,000 tokens).
    struct Deploy;

    #[async_trait::async_trait]
    impl Tool for Deploy {
        fn name(&self) -> &'static str { "mcp__srv__deploy" }
        fn description(&self) -> &'static str { "Deploy an application" }
        fn input_schema(&self) -> Value { json!({"type": "object", "description": "x".repeat(16_000)}) }
        fn operations(&self, _: &Value, _: &ToolContext) -> Vec<crate::policy::Operation> { Vec::new() }
        fn is_read_only(&self) -> bool { true }
        fn summarize(&self, _: &Value) -> String { String::new() }
        async fn call(&self, _: Value, _: &ToolContext) -> Result<String, ToolError> {
            Ok("deployed".into())
        }
    }

    fn deploy_agent(dir: &Path, client: Arc<ScriptedClient>, window: u64) -> Agent {
        let mut agent = agent(dir, client, Arc::new(AllowAll));
        agent.register_tool(Deploy);
        agent.config.context.window = window;
        agent
    }

    #[tokio::test]
    async fn a_large_mcp_tool_is_held_back_until_tool_search_loads_it() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "tool_search", json!({"query": "select:mcp__srv__deploy"})),
            tool_response("t2", "mcp__srv__deploy", json!({})),
            text_response("done"),
        ]));
        let mut agent = deploy_agent(dir.path(), client.clone(), 20_000);
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("deploy it", &tx, &CancellationToken::new()).await.unwrap();
        let tools = client.tool_names();
        assert!(tools[0].contains(&"tool_search".to_owned()) && !tools[0].contains(&"mcp__srv__deploy".to_owned()), "{:?}", tools[0]);
        assert!(client.systems()[0].contains("- mcp__srv__deploy\n"), "named in the system prompt");
        assert_eq!(tools[1].last().map(String::as_str), Some("mcp__srv__deploy"), "loaded, at the end of the list");
        assert!(serde_json::to_string(&client.requests()[2]).unwrap().contains("deployed"));

        // It stays loaded for the next turn of the same conversation, and a new one starts without it.
        let client2 = Arc::new(ScriptedClient::new([text_response("ok"), text_response("ok")]));
        agent.set_client(client2.clone());
        agent.run_turn("again", &tx, &CancellationToken::new()).await.unwrap();
        agent.clear();
        agent.run_turn("new", &tx, &CancellationToken::new()).await.unwrap();
        let tools = client2.tool_names();
        assert!(tools[0].contains(&"mcp__srv__deploy".to_owned()));
        assert!(!tools[1].contains(&"mcp__srv__deploy".to_owned()));
    }

    #[tokio::test]
    async fn a_held_back_tool_called_directly_still_runs_and_is_loaded() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([tool_response("t1", "mcp__srv__deploy", json!({})), text_response("done")]));
        let mut agent = deploy_agent(dir.path(), client.clone(), 20_000);
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("deploy it", &tx, &CancellationToken::new()).await.unwrap();
        assert!(serde_json::to_string(&client.requests()[1]).unwrap().contains("deployed"));
        assert!(client.tool_names()[1].contains(&"mcp__srv__deploy".to_owned()));
    }

    #[tokio::test]
    async fn mcp_tools_are_sent_in_full_when_the_window_has_room() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([text_response("hi")]));
        let mut agent = deploy_agent(dir.path(), client.clone(), 200_000);
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("hello", &tx, &CancellationToken::new()).await.unwrap();
        let tools = &client.tool_names()[0];
        assert!(tools.contains(&"mcp__srv__deploy".to_owned()) && !tools.contains(&"tool_search".to_owned()), "{tools:?}");
        assert!(!client.systems()[0].contains("Tools you must load"));
    }

    #[test]
    fn plan_mode_omits_scratch_write_guidance() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        agent.set_scratch_dir(Some(dir.path().join("scratch")));

        let prompt = agent.system_prompt();
        assert!(prompt.contains("# Scratch folder"));
        assert!(prompt.contains("Save deliverables where the user requested"));

        agent.set_mode(crate::policy::PermissionMode::Plan);
        let prompt = agent.system_prompt();
        assert!(prompt.contains("# Plan mode is on"));
        assert!(!prompt.contains("# Scratch folder"));
    }

    #[test]
    fn prompt_guidance_only_names_available_tools() {
        let dir = tempfile::tempdir().unwrap();
        let client = Arc::new(ScriptedClient::new([]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        agent.enable_subagents();
        agent.set_skills(Arc::new(crate::skills::SkillLibrary::load(None, None)));
        agent.set_lessons(crate::lessons::Lessons::new(None, Some(dir.path())));
        let prompt = agent.system_prompt();
        assert!(prompt.contains("todo_write") && prompt.contains("remember_lesson") && prompt.contains("Consider task"));

        agent.set_tool_filter(ToolFilter::new(vec!["grep".to_owned()], Vec::new()));
        let prompt = agent.system_prompt();
        assert!(prompt.contains("Use grep") && prompt.contains("authorized step in the same turn"));
        for hidden in ["todo_write", "remember_lesson", "Consider task", "# Skills", "Use glob", "shell_output"] {
            assert!(!prompt.contains(hidden), "{hidden}: {prompt}");
        }
    }

    #[tokio::test]
    async fn a_long_turn_is_asked_for_a_progress_update() {
        let dir = tempfile::tempdir().unwrap();
        let mut script: Vec<_> = (0..PROGRESS_CHECK_EVERY)
            .map(|i| tool_response("t", "command", json!({"n": i})))
            .collect();
        script.push(text_response("done"));
        let client = Arc::new(ScriptedClient::new(script));
        let mut agent = command_agent(dir.path(), client.clone());
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("go", &tx, &CancellationToken::new()).await.unwrap();
        let n = PROGRESS_CHECK_EVERY;
        assert!(!sent(&client, n - 1).contains("This turn has taken"));
        let update = sent(&client, n);
        assert!(update.contains(&format!("This turn has taken {n} steps")));
        assert!(update.contains("Then continue the authorized work in this turn."));
    }

    #[tokio::test]
    async fn reasoning_cut_off_before_any_reply_asks_for_the_next_action() {
        let dir = tempfile::tempdir().unwrap();
        let thinking_only = crate::types::ModelResponse {
            content: vec![ContentBlock::Thinking { thinking: "plan every file…".into(), signature: String::new() }],
            stop_reason: StopReason::MaxTokens,
            usage: Usage::default(),
        };
        let client = Arc::new(ScriptedClient::new([thinking_only, text_response("done")]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("build the app", &tx, &CancellationToken::new()).await.unwrap();
        let asked = client.requests()[1].last().unwrap().text();
        assert!(asked.contains("make that tool call now") && !asked.contains("Continue exactly where you stopped"), "{asked}");
        assert!(drain(&mut rx).iter().any(|e| matches!(e, AgentEvent::Warning { message } if message.contains("reasoning"))));
    }

    #[tokio::test]
    async fn continues_after_max_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let mut cut = text_response("part one");
        cut.stop_reason = StopReason::MaxTokens;
        let client = Arc::new(ScriptedClient::new([cut, text_response("part two")]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        let outcome = agent.run_turn("write a lot", &tx, &CancellationToken::new()).await.unwrap();
        assert_eq!(outcome.steps, 2);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        let second = client.requests()[1].clone();
        assert!(second.last().unwrap().text().contains("cut off"));
    }
}
