//! The agent loop: ask the model, run the tools it requests, repeat.


use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use futures_util::future::join_all;
use serde_json::Value;
use tracing::{debug, info, instrument, warn};

use crate::context::{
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
use crate::policy::{PermissionRules, Policy, Verdict};
use crate::workspace::Workspace;
use tokio_util::sync::CancellationToken;
use crate::project::{ContextFile, render_context};
use crate::session::SessionWriter;
use crate::skills::{SkillLibrary, render_skills};
use crate::tools::{CreateSkill, LoadSkill, SHELL_NAME, Tool, ToolContext, ToolRegistry, truncate_chars, truncate_output};
use crate::types::{ContentBlock, Message, Role, StopReason, ToolSpec, Usage, push_merged};

/// Tool output sent back to the model is capped to protect the context window.
const MAX_TOOL_OUTPUT_CHARS: usize = 30_000;
const PREVIEW_CHARS: usize = 160;

#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    pub max_tokens: u32,
    /// Maximum model requests in one turn, to stop runaway loops.
    pub max_steps: usize,
    pub system_prompt: String,
    pub context: ContextLimits,
}

impl AgentConfig {
    pub fn new(model: impl Into<String>, cwd: &Path) -> Self {
        Self {
            model: model.into(),
            max_tokens: 8192,
            max_steps: 50,
            system_prompt: default_system_prompt(cwd),
            context: ContextLimits::default(),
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
         - The shell tool runs {shell}\n\
         \n\
         Guidelines:\n\
         - Use glob to find files by name and grep to search contents; prefer them over the shell.\n\
         - For tasks with 3 or more steps, plan with todo_write and keep it updated as you go.\n\
         - Read a file before editing it. Use edit_file for one change, multi_edit for several \
           changes to one file, and write_file for new files or full rewrites.\n\
         - Independent read-only calls (read_file, grep, glob) in one reply run in parallel; \
           batch them when you need several.\n\
         - Start dev servers and watchers with shell run_in_background, check them with \
           shell_output, and stop them with shell_kill when done.\n\
         - Use web_fetch to read documentation or pages the user links (and web_search, when \
           available, to find them).\n\
         - For broad searches or investigations across many files, hand the work to a subagent \
           with task so the details stay out of this conversation.\n\
         - When you are blocked on a decision that is the user's to make, ask with ask_user (if \
           available) instead of guessing.\n\
         - Keep changes focused on what the user asked for.\n\
         - After changing code, verify it (build, run tests) when practical.\n\
         - If a tool call fails, read the error, fix the cause, and try again rather than repeating \
           the same call.\n\
         - Keep replies short and concrete.",
        cwd = cwd.display(),
        os = std::env::consts::OS,
        shell = SHELL_NAME,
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
    permissions: Arc<dyn PermissionHandler>,
    ctx: ToolContext,
    config: AgentConfig,
    history: Vec<Message>,
    policy: Policy,
    tracker: ContextTracker,
    session: Option<SessionWriter>,
    skills: Option<Arc<SkillLibrary>>,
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
        let policy = Policy::new(Workspace::new(&ctx.cwd));
        let mut tools = tools;
        if permissions.can_ask() {
            tools.register(crate::tools::AskUser::new(permissions.clone()));
        }
        Self {
            client,
            tools,
            permissions,
            ctx,
            config,
            history: Vec::new(),
            policy,
            tracker: ContextTracker::default(),
            session: None,
            skills: None,
        }
    }

    /// Allow/deny rules from settings files.
    pub fn set_permission_rules(&mut self, rules: PermissionRules) {
        self.policy.set_rules(rules);
    }

    /// `--yes` mode: skip prompts that could be remembered. Secrets, writes
    /// outside the workspace and destructive commands still ask.
    pub fn set_auto_approve(&mut self, on: bool) {
        self.policy.set_auto_approve(on);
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
    }

    pub fn session_id(&self) -> Option<&str> {
        self.session.as_ref().map(SessionWriter::id)
    }

    /// Replaces the conversation, e.g. when resuming a saved session.
    pub fn set_history(&mut self, messages: Vec<Message>) {
        self.history = messages;
        self.tracker.reset();
    }

    /// Starts a new conversation. The attached session is detached; attach a
    /// new one to keep saving.
    pub fn clear(&mut self) {
        self.history.clear();
        self.policy.clear_grants();
        self.tracker.reset();
        self.session = None;
    }

    /// Registers the `task` tool, which runs subagents that share this
    /// agent's model, permission handler, rules and `--yes` setting. Call
    /// it after `set_permission_rules` / `set_auto_approve`.
    pub fn enable_subagents(&mut self) {
        let spec = crate::tools::SubagentSpec {
            client: self.client.clone(),
            permissions: self.permissions.clone(),
            model: self.config.model.clone(),
            max_tokens: self.config.max_tokens,
            system_prompt: self.config.system_prompt.clone(),
            rules: self.policy.rules().clone(),
            auto_approve: self.policy.auto_approve(),
        };
        self.tools.register(crate::tools::Task::new(spec));
    }

    /// Text of the last assistant message, if any.
    pub fn last_reply(&self) -> Option<String> {
        self.history.iter().rev().find(|m| m.role == Role::Assistant).map(Message::text)
    }

    /// Adds a tool after construction (e.g. one that needs settings).
    pub fn register_tool(&mut self, tool: impl Tool + 'static) {
        self.tools.register(tool);
    }

    /// Enables skills: lists them in the system prompt (re-read every
    /// request, so new or reloaded skills show up) and registers the
    /// `skill` and `create_skill` tools.
    pub fn set_skills(&mut self, library: Arc<SkillLibrary>) {
        self.tools.register(LoadSkill::new(library.clone()));
        self.tools.register(CreateSkill::new(library.clone()));
        self.skills = Some(library);
    }

    /// The system prompt the next request will use.
    pub fn system_prompt(&self) -> String {
        match &self.skills {
            Some(lib) => format!("{}{}", self.config.system_prompt, render_skills(&lib.snapshot())),
            None => self.config.system_prompt.clone(),
        }
    }

    /// Estimated size of the next request.
    pub fn context_usage(&self) -> ContextUsage {
        self.usage_with(&[], &self.tools.specs())
    }

    /// Uncalibrated estimate of system prompt, tools, history and `pending`.
    fn raw_estimate(&self, pending: &[Message], specs: &[ToolSpec]) -> u64 {
        estimate_text(&self.system_prompt())
            + specs
                .iter()
                .map(|s| estimate_text(&s.description) + estimate_text(&s.input_schema.to_string()))
                .sum::<u64>()
            + estimate_messages(&self.history)
            + estimate_messages(pending)
    }

    /// Estimate calibrated against the last real token count from the API.
    fn usage_with(&self, pending: &[Message], specs: &[ToolSpec]) -> ContextUsage {
        ContextUsage {
            tokens: self.tracker.current(self.raw_estimate(pending, specs)),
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
        input: &str,
        events: &EventSender,
    ) -> Result<TurnOutcome, AgentError> {
        let specs = self.tools.specs();
        let mut pending = vec![Message::user_text(input)];
        let mut usage = Usage::default();
        let mut continuations = 0;
        let mut failures: HashMap<String, usize> = HashMap::new();
        info!(input_chars = input.chars().count(), "turn started");

        for step in 1..=self.config.max_steps {
            self.fit_context(&pending, &specs, events);

            let messages = self.request_messages(&pending);
            let system = self.system_prompt();
            let request = ModelRequest {
                model: &self.config.model,
                max_tokens: self.config.max_tokens,
                system: &system,
                messages: &messages,
                tools: &specs,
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
            let response = self.client.send(&request, &on_delta).await?;
            usage.add(&response.usage);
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
            if !response.content.is_empty() {
                pending.push(Message {
                    role: Role::Assistant,
                    content: response.content,
                });
            }
            let raw = self.raw_estimate(&pending, &specs);
            self.tracker.record(&response.usage, raw);
            debug!(step, context_tokens = self.tracker.current(raw), "context after response");

            if calls.is_empty() {
                if response.stop_reason == StopReason::MaxTokens && continuations < MAX_CONTINUATIONS {
                    continuations += 1;
                    info!(step, continuations, "reply hit max_tokens; asking the model to continue");
                    emit(
                        events,
                        AgentEvent::Warning {
                            message: "the reply hit the output token limit; asking the model to continue".to_owned(),
                        },
                    );
                    pending.push(Message::user_text(CONTINUE_PROMPT));
                    self.commit(std::mem::take(&mut pending), events);
                    continue;
                }
                self.commit(pending, events);
                let context = self.usage_with(&[], &specs);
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
            let mut results = self.execute_calls(calls, events).await;

            // Loop guard: the same call failing over and over means the model
            // is stuck. Warn it first, then end the turn.
            let mut stuck = None;
            for ((key, name), block) in keys.iter().zip(&names).zip(results.iter_mut()) {
                let ContentBlock::ToolResult { content, is_error, .. } = block else { continue };
                if !*is_error {
                    failures.remove(key);
                    continue;
                }
                let n = failures.entry(key.clone()).or_insert(0);
                *n += 1;
                if *n >= REPEAT_WARN_AT {
                    warn!(tool = %name, attempts = *n, "same tool call keeps failing");
                    content.push_str(&format!(
                        "\n\n[ant] This exact call has now failed {n} times in a row. Do not repeat \
                         it; try a different approach or ask the user for help."
                    ));
                }
                if *n >= REPEAT_STOP_AT {
                    stuck = Some((name.clone(), *n));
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
        }

        warn!(limit = self.config.max_steps, "turn hit the step limit");
        Err(AgentError::MaxStepsExceeded {
            limit: self.config.max_steps,
        })
    }

    /// Prunes old tool results when the next request would be too large.
    fn fit_context(&mut self, pending: &[Message], specs: &[ToolSpec], events: &EventSender) {
        let limits = self.config.context;
        // Always: file contents already written to disk don't need resending.
        let (calls, freed) = compact_tool_inputs(&mut self.history, KEEP_RECENT_INPUTS);
        if calls > 0 {
            debug!(calls, freed, "compacted old file-writing tool inputs");
        }
        let before = self.usage_with(pending, specs).tokens;
        if before > limits.tokens_at(limits.prune_at) {
            let to_free = before.saturating_sub(limits.tokens_at(limits.prune_to));
            let (results, freed) =
                prune_tool_results(&mut self.history, limits.keep_recent_results, to_free);
            if results > 0 {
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
        let now = self.usage_with(pending, specs);
        if now.tokens > limits.tokens_at(limits.warn_at) {
            warn!(tokens = now.tokens, window = now.window, "context nearly full");
            emit(
                events,
                AgentEvent::Warning {
                    message: format!(
                        "the conversation uses about {}% of the context window; use /clear soon to avoid errors",
                        now.percent()
                    ),
                },
            );
        }
    }

    /// Runs a step's tool calls and returns their results in call order.
    ///
    /// Consecutive read-only calls form a batch: permission is settled for
    /// each one in order (prompts are never shown concurrently), then the
    /// approved ones run in parallel. Any other call runs on its own, so a
    /// write is never reordered with the reads around it.
    async fn execute_calls(&mut self, calls: Vec<ToolCall>, events: &EventSender) -> Vec<ContentBlock> {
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
            for (i, call) in batch.iter().enumerate() {
                match self.authorize(call, events).await {
                    Ok(tool) => approved.push((i, tool)),
                    Err(block) => slots[i] = Some(block),
                }
            }
            if approved.len() > 1 {
                debug!(calls = approved.len(), "running read-only tool calls in parallel");
            }
            let outputs = join_all(
                approved
                    .iter()
                    .map(|(i, tool)| self.run_tool(tool.as_ref(), &batch[*i], events)),
            )
            .await;
            for ((i, _), out) in approved.iter().zip(outputs) {
                slots[*i] = Some(out);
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
                            info!(tool = name, grant = %grant.describe(), "permission remembered for this session");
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
                }
            }
        }
    }

    /// Runs an authorized call. Takes `&self` so a batch can run in parallel.
    async fn run_tool(&self, tool: &dyn Tool, call: &ToolCall, events: &EventSender) -> ContentBlock {
        let (id, name) = (call.id.clone(), call.name.as_str());
        info!(tool = name, summary = %tool.summarize(&call.input), "running tool");
        let started = Instant::now();
        let ctx = self.ctx.with_progress(id.clone(), events.clone());
        let result = tool.call_rich(call.input.clone(), &ctx).await;
        if result.is_ok()
            && let Some(event) = tool.success_event(&call.input)
        {
            emit(events, event);
        }
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let (content, is_error, attachments) = match result {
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

        let preview = content.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        emit(
            events,
            AgentEvent::ToolCallFinished {
                id: id.clone(),
                name: name.to_owned(),
                is_error,
                preview: truncate_chars(preview, PREVIEW_CHARS).to_owned(),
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

const MAX_CONTINUATIONS: usize = 3;
const REPEAT_WARN_AT: usize = 3;
const REPEAT_STOP_AT: usize = 5;
const CONTINUE_PROMPT: &str = "[ant] Your previous reply was cut off by the output token limit. \
    Continue exactly where you stopped. If you were writing a large tool call, split it into \
    smaller calls.";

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
        let read = || json!({"path": "big.txt"});
        let client = Arc::new(ScriptedClient::new([
            tool_response("t1", "read_file", read()),
            tool_response("t2", "read_file", read()),
            tool_response("t3", "read_file", read()),
            text_response("done"),
        ]));
        let mut agent = agent(dir.path(), client.clone(), Arc::new(AllowAll));
        agent.config.context = ContextLimits {
            window: 12_000,
            keep_recent_results: 1,
            ..ContextLimits::default()
        };
        let (tx, mut rx) = mpsc::unbounded_channel();

        agent.run_turn("read it three times", &tx, &CancellationToken::new()).await.unwrap();

        assert!(drain(&mut rx).iter().any(|e| matches!(e, AgentEvent::ContextPruned { .. })));
        let last_request = client.requests().pop().unwrap();
        let pruned = last_request
            .iter()
            .flat_map(|m| &m.content)
            .filter(|b| matches!(b, ContentBlock::ToolResult { content, .. } if content == PRUNED_PLACEHOLDER))
            .count();
        assert!(pruned >= 1);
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
        assert!(third.contains("failed 3 times in a row"));
        assert_eq!(agent.history().last().unwrap().role, Role::User);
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
