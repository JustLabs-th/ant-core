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
    /// The full new contents of the file.
    content: String,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct WriteFile;

#[async_trait]
impl Tool for WriteFile {
    fn name(&self) -> &'static str {
        "write_file"
    }

    fn description(&self) -> &'static str {
        "Create a file or replace its entire contents. Parent directories are created as needed. \
         Prefer edit_file for changing part of an existing file."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Write)
    }

    fn summarize(&self, input: &Value) -> String {
        format!(
            "{} ({} bytes)",
            str_field(input, "path"),
            str_field(input, "content").len()
        )
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        if crate::context::holds_history_marker(&input.to_string()) {
            return Err(ToolError::Failed(crate::context::HISTORY_MARKER_REFUSAL.to_owned()));
        }
        let input: Input = parse_input(self.name(), input)?;
        let path = ctx.resolve(&input.path);

        let existed = tokio::fs::try_exists(&path).await.unwrap_or(false);
        if let Some(parent) = path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| ToolError::io("create directory", parent, e))?;
        }
        tokio::fs::write(&path, &input.content)
            .await
            .map_err(|e| ToolError::io("write", &path, e))?;

        Ok(format!(
            "{} `{}` ({} bytes)",
            if existed { "Overwrote" } else { "Created" },
            path.display(),
            input.content.len()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn refuses_the_history_placeholder_as_content() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let marker = "[8 lines omitted from history; the change was applied — read the file to see it]";
        let err = WriteFile.call(json!({"path": "route.ts", "content": marker}), &ctx).await.unwrap_err();
        assert!(format!("{err:?}").contains("placeholder"), "{err:?}");
        assert!(!dir.path().join("route.ts").exists(), "nothing written");
        let ok = WriteFile.call(json!({"path": "route.ts", "content": "export {}\n"}), &ctx).await;
        assert!(ok.is_ok());
    }

    #[tokio::test]
    async fn creates_parent_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let out = WriteFile
            .call(json!({"path": "src/new/x.rs", "content": "fn main() {}"}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("Created"));
        let written = std::fs::read_to_string(dir.path().join("src/new/x.rs")).unwrap();
        assert_eq!(written, "fn main() {}");
    }
}
