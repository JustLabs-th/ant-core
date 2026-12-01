//! Subagents: the `task` tool runs a fresh agent with its own context on a
//! self-contained job and returns only its final report. Searching a large
//! codebase this way keeps the file dumps out of the main conversation.

use std::sync::Arc;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::sync::mpsc;

use super::{
    EditFile, Glob, Grep, Jobs, MultiEdit, ReadFile, Shell, ShellKill, ShellOutput, Tool,
    ToolContext, ToolRegistry, WebFetch, WriteFile, parse_input, schema_for, str_field,
    truncate_chars,
};
use crate::agent::{Agent, AgentConfig};
use crate::context::ContextLimits;
use crate::error::{ToolError, error_chain};
use crate::event::AgentEvent;
use crate::llm::ModelClient;
use crate::permission::PermissionHandler;
use crate::policy::{Operation, PolicyConfig};
use crate::tools::TodoWrite;
use crate::types::StopReason;
use tokio_util::sync::CancellationToken;

const SUBAGENT_MAX_STEPS: usize = 40;

const SUBAGENT_PROMPT: &str = "\n\n# You are a subagent\n\
    Another agent gave you the task below. You cannot ask the user anything. Work on your own \
    until it is done, then reply with a concise report: what you found or did, with file paths \
    and line numbers, and anything left unresolved. Your final message is all the other agent \
    will see, so put every result in it.";

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// A short (3-6 word) label for the task.
    description: String,
    /// The full task. The subagent sees nothing of this conversation, so
    /// include every detail it needs and say what to report back.
    prompt: String,
    /// Let the subagent edit files and run commands (asks permission as
    /// usual). Default false: it can only read and search. Ignored when
    /// `agent` names a subagent with its own tool list.
    #[serde(default)]
    allow_edits: bool,
    /// Name of a subagent listed under "Subagents" in the system prompt,
    /// to use its instructions and tools.
    #[serde(default)]
    agent: Option<String>,
}

/// What a subagent is built from; copied from the parent agent.
#[derive(Clone)]
pub(crate) struct SubagentSpec {
    pub client: Arc<dyn ModelClient>,
    pub permissions: Arc<dyn PermissionHandler>,
    pub model: String,
    pub max_tokens: u32,
    pub context: ContextLimits,
    pub system_prompt: String,
    /// The parent's rules, extra folders and web hosts: a subagent is never less restricted than its parent.
    pub policy: PolicyConfig,
    pub auto_approve: bool,
    pub hooks: crate::hooks::Hooks,
    pub mode: crate::policy::PermissionMode,
    pub grants: crate::policy::SharedGrants,
    /// Tokens every subagent spent, added up for the parent's total.
    pub usage: Arc<std::sync::Mutex<crate::types::Usage>>,
    pub agents: Vec<crate::custom::AgentDefinition>,
    pub thinking_budget: Option<u32>,
    /// The parent's scratch folder, shared.
    pub scratch: Option<std::path::PathBuf>,
    /// The tools the person's role permits; a subagent never has more than its parent.
    pub tool_filter: super::ToolFilter,
}

/// Runs a self-contained task in a separate agent.
#[derive(Clone)]
pub struct Task {
    spec: SubagentSpec,
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task").field("model", &self.spec.model).finish_non_exhaustive()
    }
}

impl Task {
    pub(crate) fn new(spec: SubagentSpec) -> Self {
        Self { spec }
    }

    /// Only the named tools, from the full set a subagent can have.
    /// Unknown names are reported.
    fn registry_named(names: &[String]) -> Result<ToolRegistry, String> {
        let all = Self::registry(true);
        let mut r = ToolRegistry::new();
        for name in names {
            match all.get(name) {
                Some(tool) => r.register_arc(tool),
                None => {
                    let known: Vec<_> = all.names().collect();
                    return Err(format!("unknown tool `{name}`; subagents can use: {}", known.join(", ")));
                }
            }
        }
        Ok(r)
    }

    /// Tools for the subagent. Never `task` (no nesting) or `ask_user`.
    fn registry(allow_edits: bool) -> ToolRegistry {
        let mut r = ToolRegistry::new();
        r.register(ReadFile);
        r.register(Glob);
        r.register(Grep);
        r.register(WebFetch);
        if allow_edits {
            r.register(WriteFile);
            r.register(EditFile);
            r.register(MultiEdit);
            r.register(super::NotebookEdit);
            #[cfg(feature = "office")]
            {
                r.register(super::XlsxEdit);
                r.register(super::DocxEdit);
            }
            r.register(TodoWrite);
            let jobs = Arc::new(Jobs::default());
            r.register(Shell::new(jobs.clone()));
            r.register(ShellOutput::new(jobs.clone()));
            r.register(ShellKill::new(jobs));
        }
        r
    }
}

#[async_trait]
impl Tool for Task {
    fn name(&self) -> &'static str {
        "task"
    }

    fn description(&self) -> &'static str {
        "Hand a self-contained task to a subagent with its own fresh context, and get back only \
         its final report. Use it for broad searches across many files (\"find every place that \
         ...\"), investigations, or independent pieces of work, so the details don't fill your \
         context. The subagent sees none of this conversation: write a complete prompt. Several \
         read-only tasks in one reply run in parallel. Don't use it for a single file read or \
         grep; do those yourself."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // The subagent's own tool calls go through the policy one by one.
        Vec::new()
    }

    fn is_read_only_call(&self, input: &Value) -> bool {
        // Read-only subagents may run side by side. A named agent may have
        // any tools, so it runs on its own.
        input.get("allow_edits").and_then(Value::as_bool) != Some(true)
            && input.get("agent").and_then(Value::as_str).is_none_or(str::is_empty)
    }

    fn summarize(&self, input: &Value) -> String {
        let who = input.get("agent").and_then(Value::as_str).map(|a| format!("[{a}] ")).unwrap_or_default();
        let edits = if input.get("allow_edits").and_then(Value::as_bool) == Some(true) { " (may edit)" } else { "" };
        format!("{who}{}{edits}", truncate_chars(str_field(input, "description"), 100))
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        if input.prompt.trim().is_empty() {
            return Err(ToolError::InvalidInput { tool: "task", message: "prompt is empty".into() });
        }
        let spec = &self.spec;
        let def = match input.agent.as_deref().map(str::trim).filter(|n| !n.is_empty()) {
            None => None,
            Some(name) => Some(spec.agents.iter().find(|a| a.name == name).ok_or_else(|| {
                let known: Vec<_> = spec.agents.iter().map(|a| a.name.as_str()).collect();
                ToolError::InvalidInput {
                    tool: "task",
                    message: if known.is_empty() {
                        format!("no subagent named `{name}`; none are defined")
                    } else {
                        format!("no subagent named `{name}`; available: {}", known.join(", "))
                    },
                }
            })?),
        };
        let model = def.and_then(|d| d.model.clone()).unwrap_or_else(|| spec.model.clone());
        let mut context = spec.context;
        if model != spec.model {
            context.window = crate::company::model_info(&model).context_window
                .filter(|window| *window > 0)
                .unwrap_or(context.window);
        }
        let mut config = AgentConfig::new(model, &ctx.cwd);
        config.context = context;
        config.system_prompt = match def {
            Some(d) => format!(
                "{}{SUBAGENT_PROMPT}\n\n# Your role: {}\n{}",
                spec.system_prompt, d.name, d.instructions
            ),
            None => format!("{}{SUBAGENT_PROMPT}", spec.system_prompt),
        };
        config.max_steps = SUBAGENT_MAX_STEPS;
        config.max_tokens = spec.max_tokens;
        config.thinking_budget = spec.thinking_budget;
        let mut tools = match def.and_then(|d| d.tools.as_ref()) {
            Some(names) => Self::registry_named(names).map_err(|message| ToolError::Failed(format!(
                "subagent `{}` can't start: {message}",
                def.map_or("", |d| d.name.as_str())
            )))?,
            None => Self::registry(input.allow_edits),
        };
        tools.retain_permitted(&spec.tool_filter);
        let mut agent = Agent::new_with_question_access(
            spec.client.clone(),
            tools,
            spec.permissions.clone(),
            ctx.with_fresh_reads(),
            config,
            false,
        );
        agent.set_policy_config(spec.policy.clone());
        agent.set_auto_approve(spec.auto_approve);
        agent.set_hooks(spec.hooks.clone());
        agent.set_mode(spec.mode);
        agent.set_scratch_dir(spec.scratch.clone());
        agent.use_grants(spec.grants.clone());

        // Count what the subagent does; its events are not shown directly.
        let (tx, mut rx) = mpsc::unbounded_channel();
        tracing::info!(task = %input.description, allow_edits = input.allow_edits, "subagent started");
        // Dropping this future (the parent turn was cancelled) drops the
        // subagent and kills anything it is running.
        let (mut calls, mut errors, mut denied) = (0, 0, 0);
        let mut count = |e: &AgentEvent| match e {
            AgentEvent::ToolCallStarted { .. } => calls += 1,
            AgentEvent::ToolCallFinished { is_error: true, .. } => errors += 1,
            AgentEvent::ToolCallDenied { .. } => denied += 1,
            _ => {}
        };
        let cancel = CancellationToken::new();
        let result = {
            let turn = agent.run_turn(&input.prompt, &tx, &cancel);
            tokio::pin!(turn);
            // Pass the subagent's events on live, so the user can follow it.
            loop {
                tokio::select! {
                    biased;
                    Some(e) = rx.recv() => {
                        count(&e);
                        ctx.forward(e);
                    }
                    r = &mut turn => break r,
                }
            }
        };
        while let Ok(e) = rx.try_recv() {
            count(&e);
            ctx.forward(e);
        }
        spec.usage
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .add(&agent.total_usage());
        let outcome = result.map_err(|e| ToolError::Failed(format!("the subagent failed: {}", error_chain(&e))))?;
        let report = agent.last_reply().unwrap_or_default();
        tracing::info!(task = %input.description, steps = outcome.steps, calls, "subagent finished");

        let mut out = format!(
            "Subagent report ({} step{}, {calls} tool call{}{}{}):\n\n",
            outcome.steps,
            if outcome.steps == 1 { "" } else { "s" },
            if calls == 1 { "" } else { "s" },
            if errors > 0 { format!(", {errors} failed") } else { String::new() },
            if denied > 0 { format!(", {denied} denied") } else { String::new() },
        );
        out.push_str(if report.trim().is_empty() { "(the subagent gave no report)" } else { report.trim() });
        if outcome.stop_reason == StopReason::MaxTokens {
            out.push_str("\n\n(the report was cut off at the output limit)");
        }
        Ok(out)
    }
}
