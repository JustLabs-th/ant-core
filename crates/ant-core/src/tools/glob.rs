use std::cmp::Reverse;
use std::collections::BinaryHeap;
use std::fmt::Write as _;
use std::time::SystemTime;

use async_trait::async_trait;
use globset::GlobBuilder;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::search::{blocking, display_relative, search_root, walk_files};
use super::{Tool, ToolContext, search_op, parse_input, schema_for, str_field};
use crate::error::ToolError;
use crate::policy::Operation;

const MAX_RESULTS: usize = 200;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Glob pattern such as `**/*.rs` or `src/**/mod.rs`. A pattern without `/`
    /// matches at any depth (`*.toml` is treated as `**/*.toml`).
    pattern: String,
    /// Directory to search in. Defaults to the working directory.
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Glob;

#[async_trait]
impl Tool for Glob {
    fn name(&self) -> &'static str {
        "glob"
    }

    fn description(&self) -> &'static str {
        "Find files by name pattern. Returns paths relative to the search directory, most recently \
         modified first. Respects .gitignore and skips hidden files."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        search_op(input, ctx)
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        str_field(input, "pattern").to_owned()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let root = search_root(ctx, input.path.as_deref())?;
        let pattern = if input.pattern.contains('/') {
            input.pattern.clone()
        } else {
            format!("**/{}", input.pattern)
        };
        let matcher = GlobBuilder::new(&pattern)
            .literal_separator(true)
            .build()
            .map_err(|e| ToolError::InvalidInput {
                tool: "glob",
                message: format!("bad glob pattern `{}`: {e}", input.pattern),
            })?
            .compile_matcher();

        blocking(move || {
            // The heap keeps the worst retained hit at the top.
            let mut hits = BinaryHeap::with_capacity(MAX_RESULTS + 1);
            let mut total = 0;
            for path in walk_files(&root) {
                let rel = display_relative(&path, &root);
                if !matcher.is_match(&rel) {
                    continue;
                }
                total += 1;
                let modified = path.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH);
                hits.push((Reverse(modified), rel));
                if hits.len() > MAX_RESULTS {
                    hits.pop();
                }
            }
            if total == 0 {
                return Ok(format!("No files match `{}`", input.pattern));
            }
            let mut out = String::new();
            for (_, path) in hits.into_sorted_vec() {
                let _ = writeln!(out, "{path}");
            }
            if total > MAX_RESULTS {
                let _ = write!(
                    out,
                    "\n({total} files matched; showing the {MAX_RESULTS} most recent. Narrow the pattern to see others.)"
                );
            }
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src/a")).unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("src/main.rs"), "").unwrap();
        std::fs::write(dir.path().join("src/a/mod.rs"), "").unwrap();
        std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
        std::fs::write(dir.path().join("target/junk.rs"), "").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        dir
    }

    #[tokio::test]
    async fn bare_pattern_matches_any_depth_and_respects_gitignore() {
        let dir = tree();
        let out = Glob
            .call(json!({"pattern": "*.rs"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        let mut lines: Vec<_> = out.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["src/a/mod.rs", "src/main.rs"]);
    }

    #[tokio::test]
    async fn star_does_not_cross_directories() {
        let dir = tree();
        let out = Glob
            .call(json!({"pattern": "src/*.rs"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        assert_eq!(out.trim(), "src/main.rs");
    }

    #[tokio::test]
    async fn keeps_only_the_newest_matches_and_breaks_ties_by_path() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..=MAX_RESULTS + 1 {
            let file = std::fs::File::create(dir.path().join(format!("{n:03}.txt"))).unwrap();
            let seconds = if n == MAX_RESULTS + 1 { 120 } else { 60 };
            file.set_times(std::fs::FileTimes::new().set_modified(
                SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(seconds)
            )).unwrap();
        }
        let out = Glob.call(json!({"pattern": "*.txt"}), &ToolContext::new(dir.path())).await.unwrap();
        let paths: Vec<_> = out.lines().filter(|line| line.ends_with(".txt")).collect();
        assert_eq!(paths.len(), MAX_RESULTS);
        assert_eq!(&paths[..2], ["201.txt", "000.txt"]);
        assert_eq!(paths[MAX_RESULTS - 1], "198.txt");
        assert!(out.contains("202 files matched"));
    }

    #[tokio::test]
    async fn no_match_is_not_an_error() {
        let dir = tree();
        let out = Glob
            .call(json!({"pattern": "*.py"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        assert!(out.starts_with("No files match"));
    }
}
