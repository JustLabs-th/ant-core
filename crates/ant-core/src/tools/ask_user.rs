use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;

use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::permission::{PermissionHandler, Question};
use crate::policy::Operation;

const MAX_OPTIONS: usize = 4;

/// Lets the model ask the user a question mid-turn.
#[derive(Clone)]
pub struct AskUser {
    handler: Arc<dyn PermissionHandler>,
}

impl std::fmt::Debug for AskUser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AskUser").finish_non_exhaustive()
    }
}

impl AskUser {
    pub fn new(handler: Arc<dyn PermissionHandler>) -> Self {
        Self { handler }
    }
}

fn invalid(message: &str) -> ToolError {
    ToolError::InvalidInput { tool: "ask_user", message: message.to_owned() }
}

#[async_trait]
impl Tool for AskUser {
    fn name(&self) -> &'static str {
        "ask_user"
    }

    fn description(&self) -> &'static str {
        "Ask the user a question and wait for the answer. Use it only when you are blocked on a \
         decision that is the user's to make (a choice between approaches, missing requirements) \
         and you cannot resolve it from the code or sensible defaults. Offer 2-4 options when \
         there are clear choices, recommended first; the user can also answer freely."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Question>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new()
    }

    fn summarize(&self, input: &Value) -> String {
        truncate_chars(str_field(input, "question"), 200).to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let q: Question = parse_input(self.name(), input)?;
        if q.question.trim().is_empty() {
            return Err(invalid("question is empty"));
        }
        if q.options.len() > MAX_OPTIONS {
            return Err(invalid("offer at most 4 options"));
        }
        if q.options.iter().any(|o| o.label.trim().is_empty()) {
            return Err(invalid("every option needs a label"));
        }
        Ok(match self.handler.ask(&q).await {
            Some(answer) if !answer.trim().is_empty() => format!("The user answered: {}", answer.trim()),
            _ => "The user skipped the question. Use your best judgement, or end your turn and \
                  explain what you need."
                .to_owned(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::permission::PermissionDecision;
    use serde_json::json;

    struct Answers(&'static str);

    #[async_trait]
    impl PermissionHandler for Answers {
        async fn decide(&self, _r: &crate::permission::PermissionRequest) -> PermissionDecision {
            PermissionDecision::Deny
        }
        fn can_ask(&self) -> bool {
            true
        }
        async fn ask(&self, q: &Question) -> Option<String> {
            assert_eq!(q.options.len(), 2);
            Some(self.0.to_owned())
        }
    }

    #[tokio::test]
    async fn relays_the_answer_and_validates() {
        let tool = AskUser::new(Arc::new(Answers("Postgres")));
        let ctx = ToolContext::new(".");
        let q = json!({"question": "Which DB?", "options": [{"label": "Postgres"}, {"label": "SQLite"}]});
        assert_eq!(tool.call(q, &ctx).await.unwrap(), "The user answered: Postgres");
        let too_many = json!({"question": "?", "options": [{"label":"a"},{"label":"b"},{"label":"c"},{"label":"d"},{"label":"e"}]});
        assert!(tool.call(too_many, &ctx).await.is_err());
        let skipped = AskUser::new(Arc::new(Answers(" ")));
        let q = json!({"question": "Which DB?", "options": [{"label": "a"}, {"label": "b"}]});
        assert!(skipped.call(q, &ctx).await.unwrap().contains("skipped"));
    }
}
