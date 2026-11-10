use std::fmt::Write as _;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::{Tool, ToolContext, path_op, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const DEFAULT_LIMIT: usize = 2000;
const MAX_LINE_CHARS: usize = 2000;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Path to the file, absolute or relative to the working directory.
    path: String,
    /// 1-based line number to start reading from. Defaults to 1.
    #[serde(default)]
    offset: Option<usize>,
    /// Maximum number of lines to return. Defaults to 2000.
    #[serde(default)]
    limit: Option<usize>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ReadFile;

#[async_trait]
impl Tool for ReadFile {
    fn name(&self) -> &'static str {
        "read_file"
    }

    fn description(&self) -> &'static str {
        "Read a UTF-8 text file. Each output line is prefixed with its 1-based line number and a tab \
         (the prefix is not part of the file). Use offset and limit to page through large files."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        path_op(input, ctx, "path", Operation::Read)
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        str_field(input, "path").to_owned()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let path = ctx.resolve(&input.path);

        let meta = tokio::fs::metadata(&path)
            .await
            .map_err(|e| ToolError::io("read", &path, e))?;
        if meta.is_dir() {
            return Err(ToolError::Failed(format!(
                "`{}` is a directory, not a file",
                path.display()
            )));
        }
        if meta.len() > MAX_FILE_BYTES {
            return Err(ToolError::Failed(format!(
                "`{}` is {} bytes, over the {MAX_FILE_BYTES} byte limit; use the shell tool to inspect parts of it",
                path.display(),
                meta.len()
            )));
        }

        let bytes = tokio::fs::read(&path)
            .await
            .map_err(|e| ToolError::io("read", &path, e))?;
        let text = String::from_utf8(bytes).map_err(|_| {
            ToolError::Failed(format!(
                "`{}` is not valid UTF-8 text (it may be a binary file)",
                path.display()
            ))
        })?;
        if text.is_empty() {
            return Ok("(file is empty)".to_owned());
        }

        let lines: Vec<&str> = text.lines().collect();
        let total = lines.len();
        let start = input.offset.unwrap_or(1).max(1);
        if start > total {
            return Err(ToolError::Failed(format!(
                "offset {start} is past the end of the file ({total} lines)"
            )));
        }
        let limit = input.limit.unwrap_or(DEFAULT_LIMIT).max(1);
        let end = (start - 1 + limit).min(total);

        let mut out = String::new();
        for (i, line) in lines[start - 1..end].iter().enumerate() {
            let _ = writeln!(out, "{:>6}\t{}", start + i, truncate_chars(line, MAX_LINE_CHARS));
        }
        if start > 1 || end < total {
            let _ = write!(out, "\n(showing lines {start}-{end} of {total})");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn reads_with_line_numbers_and_paging() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "one\r\ntwo\nthree\n").unwrap();
        let ctx = ToolContext::new(dir.path());

        let out = ReadFile.call(json!({"path": "a.txt"}), &ctx).await.unwrap();
        assert_eq!(out, "     1\tone\n     2\ttwo\n     3\tthree\n");

        let out = ReadFile
            .call(json!({"path": "a.txt", "offset": 2, "limit": 1}), &ctx)
            .await
            .unwrap();
        assert_eq!(out, "     2\ttwo\n\n(showing lines 2-2 of 3)");
    }

    #[tokio::test]
    async fn missing_file_error_mentions_path() {
        let dir = tempfile::tempdir().unwrap();
        let err = ReadFile
            .call(json!({"path": "nope.txt"}), &ToolContext::new(dir.path()))
            .await
            .unwrap_err();
        assert!(err.render().starts_with("failed to read `"), "{}", err.render());
        assert!(err.render().contains("nope.txt"));
    }
}
