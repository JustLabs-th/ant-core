//! Events the agent emits while a turn runs. Front-ends (CLI, Tauri) render
//! these; they are `Serialize` so they can cross the Tauri IPC boundary as-is.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

use crate::types::Usage;

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentEvent {
    /// A chunk of streamed assistant text.
    TextDelta { text: String },
    /// A chunk of streamed model reasoning.
    ThinkingDelta { text: String },
    /// A tool call is about to run (permission may still be requested).
    ToolCallStarted {
        id: String,
        name: String,
        summary: String,
    },
    /// A tool call finished, successfully or not.
    ToolCallFinished {
        id: String,
        name: String,
        is_error: bool,
        /// Short excerpt of the output for display.
        preview: String,
        duration_ms: u64,
    },
    /// A tool call was not run: the user declined, or a rule blocked it.
    ToolCallDenied {
        id: String,
        name: String,
        reason: String,
    },
    /// Token usage of one model request.
    StepUsage { usage: Usage },
    /// Old tool results were removed to keep the conversation within the
    /// context window.
    ContextPruned {
        results: usize,
        tokens_before: u64,
        tokens_after: u64,
    },
    /// The older conversation was replaced by a summary.
    ContextCompacted {
        /// Messages that were summarized.
        messages: usize,
        tokens_before: u64,
        tokens_after: u64,
    },
    /// Something the user should know about that did not stop the turn.
    Warning { message: String },
    /// The model replaced its task list.
    TodosUpdated { items: Vec<TodoItem> },
    /// A piece of a tool call's JSON input while the model is still writing
    /// it (before `ToolCallStarted`). Concatenate per `id` to follow along.
    ToolInputDelta {
        id: String,
        name: String,
        partial_json: String,
    },
    /// Output a running tool printed (e.g. a shell command's stdout/stderr).
    ToolOutputDelta { id: String, text: String },
    /// Something a subagent did while running the `task` call `task_id`.
    SubagentEvent {
        task_id: String,
        event: Box<AgentEvent>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct TodoItem {
    /// What to do, in the imperative ("Add tests for the parser").
    pub content: String,
    pub status: TodoStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TodoStatus {
    Pending,
    InProgress,
    Completed,
}

pub type EventSender = UnboundedSender<AgentEvent>;

/// Sends an event, ignoring a closed receiver (the front-end went away;
/// there is nobody left to tell).
pub(crate) fn emit(tx: &EventSender, event: AgentEvent) {
    let _ = tx.send(event);
}
