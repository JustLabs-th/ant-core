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
            let mut hits: Vec<(SystemTime, String)> = walk_files(&root)
                .filter_map(|p| {
                    let rel = display_relative(&p, &root);
                    matcher.is_match(&rel).then(|| {
                        let modified = p
                            .metadata()
                            .and_then(|m| m.modified())
                            .unwrap_or(SystemTime::UNIX_EPOCH);
                        (modified, rel)
                    })
                })
                .collect();
            if hits.is_empty() {
                return Ok(format!("No files match `{}`", input.pattern));
            }
            hits.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));

            let total = hits.len();
            let mut out = String::new();
            for (_, path) in hits.iter().take(MAX_RESULTS) {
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
    async fn no_match_is_not_an_error() {
        let dir = tree();
        let out = Glob
            .call(json!({"pattern": "*.py"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        assert!(out.starts_with("No files match"));
    }
}
