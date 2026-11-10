use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, path_op, parse_input, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the file, absolute or relative to the working directory.
    path: String,
    /// Exact text to replace, including whitespace and indentation.
    old_string: String,
    /// Text to put in its place.
    new_string: String,
    /// Replace every occurrence instead of requiring exactly one.
    #[serde(default)]
    replace_all: bool,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct EditFile;

#[async_trait]
impl Tool for EditFile {
    fn name(&self) -> &'static str {
        "edit_file"
    }

    fn description(&self) -> &'static str {
        "Replace exact text in a file. old_string must match the file exactly and appear once \
         (unless replace_all is true). Read the file first so the text matches."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Write)
    }

    fn summarize(&self, input: &Value) -> String {
        str_field(input, "path").to_owned()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        if input.old_string.is_empty() {
            return Err(ToolError::InvalidInput {
                tool: self.name(),
                message: "old_string must not be empty; use write_file to create a file".into(),
            });
        }
        if input.old_string == input.new_string {
            return Err(ToolError::InvalidInput {
                tool: self.name(),
                message: "old_string and new_string are identical; nothing to change".into(),
            });
        }

        let path = ctx.resolve(&input.path);
        let text = tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| ToolError::io("read", &path, e))?;

        let (mut old, mut new) = (input.old_string, input.new_string);
        let mut count = text.matches(old.as_str()).count();
        // Models usually write `\n`; fall back to CRLF for Windows files.
        if count == 0 && text.contains("\r\n") && !old.contains('\r') {
            old = old.replace('\n', "\r\n");
            new = new.replace('\n', "\r\n");
            count = text.matches(old.as_str()).count();
        }

        match count {
            0 => {
                return Err(ToolError::Failed(format!(
                    "old_string was not found in `{}`. Read the file again and copy the exact text, \
                     including whitespace and indentation.",
                    path.display()
                )));
            }
            n if n > 1 && !input.replace_all => {
                return Err(ToolError::Failed(format!(
                    "old_string appears {n} times in `{}`. Include more surrounding lines so it is \
                     unique, or set replace_all to true.",
                    path.display()
                )));
            }
            _ => {}
        }

        let updated = if input.replace_all {
            text.replace(&old, &new)
        } else {
            text.replacen(&old, &new, 1)
        };
        tokio::fs::write(&path, updated)
            .await
            .map_err(|e| ToolError::io("write", &path, e))?;

        let replaced = if input.replace_all { count } else { 1 };
        Ok(format!(
            "Edited `{}`: replaced {replaced} occurrence{}",
            path.display(),
            if replaced == 1 { "" } else { "s" }
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    async fn edit(content: &str, input: Value) -> (Result<String, ToolError>, String) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("f.txt");
        std::fs::write(&file, content).unwrap();
        let mut input = input;
        input["path"] = json!("f.txt");
        let result = EditFile.call(input, &ToolContext::new(dir.path())).await;
        (result, std::fs::read_to_string(&file).unwrap())
    }

    #[tokio::test]
    async fn replaces_unique_match() {
        let (r, after) = edit("a b c", json!({"old_string": "b", "new_string": "X"})).await;
        r.unwrap();
        assert_eq!(after, "a X c");
    }

    #[tokio::test]
    async fn rejects_ambiguous_match() {
        let (r, after) = edit("x x", json!({"old_string": "x", "new_string": "y"})).await;
        assert!(r.unwrap_err().render().contains("appears 2 times"));
        assert_eq!(after, "x x");
    }

    #[tokio::test]
    async fn replace_all() {
        let (r, after) = edit(
            "x x",
            json!({"old_string": "x", "new_string": "y", "replace_all": true}),
        )
        .await;
        assert!(r.unwrap().contains("2 occurrences"));
        assert_eq!(after, "y y");
    }

    #[tokio::test]
    async fn matches_crlf_files() {
        let (r, after) = edit(
            "fn a() {\r\n    1\r\n}\r\n",
            json!({"old_string": "{\n    1\n}", "new_string": "{\n    2\n}"}),
        )
        .await;
        r.unwrap();
        assert_eq!(after, "fn a() {\r\n    2\r\n}\r\n");
    }

    #[tokio::test]
    async fn not_found_gives_guidance() {
        let (r, _) = edit("abc", json!({"old_string": "zzz", "new_string": "y"})).await;
        assert!(r.unwrap_err().render().contains("Read the file again"));
    }
}
