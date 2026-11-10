//! The agent loop: ask the model, run the tools it requests, repeat.

use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use serde_json::Value;
use tracing::{debug, info, instrument, warn};

use crate::error::{AgentError, ToolError};
use crate::event::{AgentEvent, EventSender, emit};
use crate::llm::{ModelClient, ModelRequest};
use crate::permission::{PermissionDecision, PermissionHandler, PermissionRequest};
use crate::tools::{SHELL_NAME, ToolContext, ToolRegistry, truncate_chars, truncate_output};
use crate::types::{ContentBlock, Message, Role, StopReason, Usage};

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
}

impl AgentConfig {
    pub fn new(model: impl Into<String>, cwd: &Path) -> Self {
        Self {
            model: model.into(),
            max_tokens: 8192,
            max_steps: 50,
            system_prompt: default_system_prompt(cwd),
        }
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
         - Read a file before editing it. Use edit_file for targeted changes and write_file for new \
           files or full rewrites.\n\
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
}

pub struct Agent {
    client: Arc<dyn ModelClient>,
    tools: ToolRegistry,
    permissions: Arc<dyn PermissionHandler>,
    ctx: ToolContext,
    config: AgentConfig,
    history: Vec<Message>,
    always_allowed: HashSet<String>,
}

impl std::fmt::Debug for Agent {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Agent")
            .field("config", &self.config)
            .field("tools", &self.tools)
            .field("ctx", &self.ctx)
            .field("history_len", &self.history.len())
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
        Self {
            client,
            tools,
            permissions,
            ctx,
            config,
            history: Vec::new(),
            always_allowed: HashSet::new(),
        }
    }

    pub fn config(&self) -> &AgentConfig {
        &self.config
    }

    pub fn history(&self) -> &[Message] {
        &self.history
    }

    pub fn clear(&mut self) {
        self.history.clear();
        self.always_allowed.clear();
    }

    /// Runs one user turn to completion.
    ///
    /// History is only updated after each fully completed step (assistant
    /// message plus all its tool results), so cancelling the future (e.g. on
    /// Ctrl+C) or an error never leaves a dangling `tool_use` in the history.
    #[instrument(skip_all, fields(model = %self.config.model))]
    pub async fn run_turn(
        &mut self,
        input: &str,
        events: &EventSender,
    ) -> Result<TurnOutcome, AgentError> {
        let specs = self.tools.specs();
        let mut pending = vec![Message::user_text(input)];
        let mut usage = Usage::default();
        info!(input_chars = input.chars().count(), "turn started");

        for step in 1..=self.config.max_steps {
            let messages = self.request_messages(&pending);
            let request = ModelRequest {
                model: &self.config.model,
                max_tokens: self.config.max_tokens,
                system: &self.config.system_prompt,
                messages: &messages,
                tools: &specs,
            };
            let on_text = |t: &str| {
                emit(
                    events,
                    AgentEvent::TextDelta {
                        text: t.to_owned(),
                    },
                );
            };
            let response = self.client.send(&request, &on_text).await?;
            usage.add(&response.usage);
            emit(events, AgentEvent::StepUsage { usage: response.usage });

            let calls: Vec<(String, String, Value)> = response
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, name, input } => {
                        Some((id.clone(), name.clone(), input.clone()))
                    }
                    _ => None,
                })
                .collect();
            if !response.content.is_empty() {
                pending.push(Message {
                    role: Role::Assistant,
                    content: response.content,
                });
            }

            if calls.is_empty() {
                self.commit(pending);
                info!(step, stop_reason = ?response.stop_reason, "turn finished");
                return Ok(TurnOutcome {
                    stop_reason: response.stop_reason,
                    steps: step,
                    usage,
                });
            }

            debug!(step, tool_calls = calls.len(), "running tool calls");
            let mut results = Vec::with_capacity(calls.len());
            for (id, name, input) in calls {
                results.push(self.execute_tool(id, &name, input, events).await);
            }
            pending.push(Message {
                role: Role::User,
                content: results,
            });
            self.commit(std::mem::take(&mut pending));
        }

        warn!(limit = self.config.max_steps, "turn hit the step limit");
        Err(AgentError::MaxStepsExceeded {
            limit: self.config.max_steps,
        })
    }

    async fn execute_tool(
        &mut self,
        id: String,
        name: &str,
        input: Value,
        events: &EventSender,
    ) -> ContentBlock {
        let Some(tool) = self.tools.get(name) else {
            warn!(tool = name, "model called an unknown tool");
            let known: Vec<_> = self.tools.names().collect();
            let msg = format!(
                "{}. Available tools: {}",
                ToolError::UnknownTool(name.to_owned()),
                known.join(", ")
            );
            return tool_result(id, msg, true);
        };

        let summary = tool.summarize(&input);
        emit(
            events,
            AgentEvent::ToolCallStarted {
                id: id.clone(),
                name: name.to_owned(),
                summary: summary.clone(),
            },
        );

        if tool.needs_permission() && !self.always_allowed.contains(name) {
            let request = PermissionRequest {
                tool_use_id: id.clone(),
                tool: name.to_owned(),
                summary: summary.clone(),
                input: input.clone(),
            };
            match self.permissions.decide(&request).await {
                PermissionDecision::Allow => {}
                PermissionDecision::AlwaysAllowTool => {
                    info!(tool = name, "tool allowed for the rest of the session");
                    self.always_allowed.insert(name.to_owned());
                }
                PermissionDecision::Deny => {
                    info!(tool = name, %summary, "tool call denied by user");
                    emit(
                        events,
                        AgentEvent::ToolCallDenied {
                            id: id.clone(),
                            name: name.to_owned(),
                        },
                    );
                    return tool_result(
                        id,
                        "The user denied permission for this tool call. Do not retry it; ask the \
                         user how they would like to proceed."
                            .to_owned(),
                        true,
                    );
                }
            }
        }

        info!(tool = name, %summary, "running tool");
        let started = Instant::now();
        let result = tool.call(input, &self.ctx).await;
        let duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);

        let (content, is_error) = match result {
            Ok(out) => (truncate_output(&out, MAX_TOOL_OUTPUT_CHARS), false),
            Err(err) => {
                let rendered = err.render();
                warn!(tool = name, duration_ms, error = %rendered, "tool call failed");
                (rendered, true)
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
        tool_result(id, content, is_error)
    }

    /// History plus not-yet-committed messages, with same-role neighbours merged.
    fn request_messages(&self, pending: &[Message]) -> Vec<Message> {
        let mut messages = self.history.clone();
        for msg in pending {
            push_merged(&mut messages, msg.clone());
        }
        messages
    }

    fn commit(&mut self, messages: Vec<Message>) {
        for msg in messages {
            push_merged(&mut self.history, msg);
        }
    }
}

/// The API requires alternating roles; merge consecutive messages of the same
/// role (e.g. tool results followed by a new user prompt after an error).
fn push_merged(messages: &mut Vec<Message>, msg: Message) {
    match messages.last_mut() {
        Some(last) if last.role == msg.role => last.content.extend(msg.content),
        _ => messages.push(msg),
    }
}

fn tool_result(tool_use_id: String, content: String, is_error: bool) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id,
        content,
        is_error,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::llm::mock::{ScriptedClient, text_response, tool_response};
    use crate::permission::{AllowAll, DenyAll};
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

        let outcome = agent.run_turn("make hi.txt", &tx).await.unwrap();

        assert_eq!(outcome.steps, 2);
        assert_eq!(outcome.stop_reason, StopReason::EndTurn);
        assert_eq!(std::fs::read_to_string(dir.path().join("hi.txt")).unwrap(), "hi");

        let roles: Vec<_> = agent.history().iter().map(|m| m.role).collect();
        assert_eq!(roles, [Role::User, Role::Assistant, Role::User, Role::Assistant]);

        // Second request carries the tool result back to the model.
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

        agent.run_turn("go", &tx).await.unwrap();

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

        agent.run_turn("go", &tx).await.unwrap();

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

        let err = agent.run_turn("loop", &tx).await.unwrap_err();
        assert!(matches!(err, AgentError::MaxStepsExceeded { limit: 2 }));
        // Every tool_use in history has its result.
        assert_eq!(agent.history().last().unwrap().role, Role::User);
    }

    #[tokio::test]
    async fn failed_request_keeps_history_valid_for_next_turn() {
        let dir = tempfile::tempdir().unwrap();
        // Only one response: the second turn's request fails.
        let client = Arc::new(ScriptedClient::new([text_response("first")]));
        let mut agent = agent(dir.path(), client, Arc::new(AllowAll));
        let (tx, _rx) = mpsc::unbounded_channel();

        agent.run_turn("one", &tx).await.unwrap();
        assert!(agent.run_turn("two", &tx).await.is_err());
        // The failed turn's prompt is not committed.
        assert_eq!(agent.history().len(), 2);
    }
}
