use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, parse_input, schema_for};
use crate::error::ToolError;
use crate::event::{AgentEvent, TodoItem, TodoStatus};
use crate::policy::Operation;

const MAX_ITEMS: usize = 50;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// The complete task list. It replaces the previous list.
    todos: Vec<TodoItem>,
}

/// Lets the model keep a visible plan. The list lives in the conversation
/// (each call carries the whole list); front-ends get `TodosUpdated`.
#[derive(Debug, Default, Clone, Copy)]
pub struct TodoWrite;

fn validate(items: &[TodoItem]) -> Result<(), String> {
    if items.len() > MAX_ITEMS {
        return Err(format!("at most {MAX_ITEMS} items"));
    }
    if let Some(i) = items.iter().position(|t| t.content.trim().is_empty()) {
        return Err(format!("item {} has empty content", i + 1));
    }
    // Several in_progress items are accepted (a rejection only costs a step and leaves the
    // visible list stale); the result reminds the model to work on one at a time.
    Ok(())
}

#[async_trait]
impl Tool for TodoWrite {
    fn name(&self) -> &'static str {
        "todo_write"
    }

    fn description(&self) -> &'static str {
        "Create or update your task list for multi-step work. Send the whole list each time. Mark \
         one item in_progress before starting it and completed as soon as it is done. Use it for \
         tasks with 3 or more steps; skip it for simple requests."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new() // no side effects outside the conversation
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn success_event(&self, input: &Value) -> Option<AgentEvent> {
        let input: Input = serde_json::from_value(input.clone()).ok()?;
        Some(AgentEvent::TodosUpdated { items: input.todos })
    }

    fn summarize(&self, input: &Value) -> String {
        let n = input.get("todos").and_then(Value::as_array).map_or(0, Vec::len);
        format!("{n} item{}", if n == 1 { "" } else { "s" })
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        validate(&input.todos).map_err(|message| ToolError::InvalidInput {
            tool: "todo_write",
            message,
        })?;
        let count = |s| input.todos.iter().filter(|t| t.status == s).count();
        let active = count(TodoStatus::InProgress);
        let mut out = format!(
            "Task list updated: {} completed, {active} in progress, {} pending.",
            count(TodoStatus::Completed),
            count(TodoStatus::Pending)
        );
        if active > 1 {
            out.push_str(" Keep one item in_progress at a time: mark it completed before starting the next.");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn accepts_valid_list_and_emits_event() {
        let input = json!({"todos": [
            {"content": "Read code", "status": "completed"},
            {"content": "Fix bug", "status": "in_progress"},
            {"content": "Add test", "status": "pending"}
        ]});
        let out = TodoWrite.call(input.clone(), &ToolContext::new(".")).await.unwrap();
        assert_eq!(out, "Task list updated: 1 completed, 1 in progress, 1 pending.");
        assert!(matches!(
            TodoWrite.success_event(&input),
            Some(AgentEvent::TodosUpdated { items }) if items.len() == 3
        ));
    }

    #[tokio::test]
    async fn accepts_two_in_progress_with_a_reminder() {
        let input = json!({"todos": [
            {"content": "a", "status": "in_progress"},
            {"content": "b", "status": "in_progress"}
        ]});
        let out = TodoWrite.call(input, &ToolContext::new(".")).await.unwrap();
        assert!(out.starts_with("Task list updated: 0 completed, 2 in progress"), "{out}");
        assert!(out.contains("Keep one item in_progress at a time"), "{out}");
    }
}
