use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::edit_file::apply_edit;
use super::{Tool, ToolContext, parse_input, path_op, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;

#[derive(Debug, Deserialize, JsonSchema)]
struct Edit {
    /// Exact text to replace, including whitespace and indentation.
    old_string: String,
    /// Text to put in its place.
    new_string: String,
    /// Replace every occurrence instead of requiring exactly one.
    #[serde(default)]
    replace_all: bool,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the file, absolute or relative to the working directory.
    path: String,
    /// Edits applied in order; each one sees the result of the previous.
    edits: Vec<Edit>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct MultiEdit;

#[async_trait]
impl Tool for MultiEdit {
    fn name(&self) -> &'static str {
        "multi_edit"
    }

    fn description(&self) -> &'static str {
        "Make several exact-text replacements in one file in a single call. Edits apply in order, \
         and either all succeed or the file is left unchanged. Same matching rules as edit_file."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Write)
    }

    fn summarize(&self, input: &Value) -> String {
        let n = input.get("edits").and_then(Value::as_array).map_or(0, Vec::len);
        format!("{} ({n} edit{})", str_field(input, "path"), if n == 1 { "" } else { "s" })
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        if crate::context::holds_history_marker(&input.to_string()) {
            return Err(ToolError::Failed(crate::context::HISTORY_MARKER_REFUSAL.to_owned()));
        }
        let input: Input = parse_input(self.name(), input)?;
        if input.edits.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: self.name(),
                message: "edits must contain at least one edit".into(),
            });
        }
        let path = ctx.resolve(&input.path);
        let mut text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| ToolError::io("read", &path, e))?;

        let mut replaced = 0;
        for (i, edit) in input.edits.iter().enumerate() {
            let (next, n) = apply_edit(
                self.name(),
                &text,
                &edit.old_string,
                &edit.new_string,
                edit.replace_all,
                &path,
            )
            .map_err(|e| {
                ToolError::Failed(format!(
                    "edit {} of {} failed, so no changes were written: {}",
                    i + 1,
                    input.edits.len(),
                    e.render()
                ))
            })?;
            text = next;
            replaced += n;
        }

        tokio::fs::write(&path, text)
            .await
            .map_err(|e| ToolError::io("write", &path, e))?;
        Ok(format!(
            "Edited `{}`: applied {} edits ({replaced} replacements)",
            path.display(),
            input.edits.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn applies_in_order_or_not_at_all() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.rs");
        std::fs::write(&file, "let a = 1;\nlet b = 2;\n").unwrap();
        let ctx = ToolContext::new(dir.path());

        let out = MultiEdit
            .call(
                json!({"path": "f.rs", "edits": [
                    {"old_string": "a = 1", "new_string": "a = 10"},
                    {"old_string": "a = 10;\nlet b", "new_string": "a = 10;\nlet c"}
                ]}),
                &ctx,
            )
            .await
            .unwrap();
        assert!(out.contains("applied 2 edits"));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "let a = 10;\nlet c = 2;\n");

        let err = MultiEdit
            .call(
                json!({"path": "f.rs", "edits": [
                    {"old_string": "c = 2", "new_string": "c = 3"},
                    {"old_string": "missing", "new_string": "x"}
                ]}),
                &ctx,
            )
            .await
            .unwrap_err();
        assert!(err.render().starts_with("edit 2 of 2 failed"), "{}", err.render());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "let a = 10;\nlet c = 2;\n");
    }
}
