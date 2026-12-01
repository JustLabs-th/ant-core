use std::fmt::Write as _;
use std::io::Read;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use globset::GlobBuilder;
use regex::RegexBuilder;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::search::{blocking, display_relative, search_root, walk_files};
use super::{MAX_TOOL_OUTPUT_CHARS, Tool, ToolContext, search_op, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const DEFAULT_MAX_RESULTS: usize = 200;
const MAX_FILE_BYTES: u64 = 5 * 1024 * 1024;
const MAX_LINE_CHARS: usize = 300;
const MAX_RESULT_CHARS: usize = MAX_TOOL_OUTPUT_CHARS - 128;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
enum OutputMode {
    /// Only the paths of files that contain a match (default).
    #[default]
    FilesWithMatches,
    /// Matching lines as `path:line:text`.
    Content,
    /// Number of matching lines per file.
    Count,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Regular expression (Rust regex syntax) to search for.
    pattern: String,
    /// File or directory to search. Defaults to the working directory.
    #[serde(default)]
    path: Option<String>,
    /// Only search files whose path matches this glob, e.g. `*.rs` or `src/**/*.ts`.
    #[serde(default)]
    include: Option<String>,
    /// Match case-insensitively.
    #[serde(default)]
    case_insensitive: bool,
    /// What to return. Defaults to `files_with_matches`.
    #[serde(default)]
    output_mode: OutputMode,
    /// Maximum number of result lines. Defaults to 200.
    #[serde(default)]
    max_results: Option<usize>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Grep;

#[async_trait]
impl Tool for Grep {
    fn name(&self) -> &'static str {
        "grep"
    }

    fn description(&self) -> &'static str {
        "Search file contents with a regular expression. Respects .gitignore, skips hidden and \
         binary files. Use output_mode `content` to see matching lines with line numbers."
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
        let include = str_field(input, "include");
        if include.is_empty() {
            str_field(input, "pattern").to_owned()
        } else {
            format!("{} in {include}", str_field(input, "pattern"))
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let root = search_root(ctx, input.path.as_deref())?;
        let regex = RegexBuilder::new(&input.pattern)
            .case_insensitive(input.case_insensitive)
            .build()
            .map_err(|e| ToolError::InvalidInput {
                tool: "grep",
                message: format!("bad regex: {e}"),
            })?;
        let include = match input.include.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(g) => {
                let pattern = if g.contains('/') { g.to_owned() } else { format!("**/{g}") };
                Some(
                    GlobBuilder::new(&pattern)
                        .literal_separator(true)
                        .build()
                        .map_err(|e| ToolError::InvalidInput {
                            tool: "grep",
                            message: format!("bad include glob `{g}`: {e}"),
                        })?
                        .compile_matcher(),
                )
            }
            None => None,
        };
        let limit = input.max_results.unwrap_or(DEFAULT_MAX_RESULTS).max(1);
        let mode = input.output_mode;

        blocking(move || {
            // A file root is searched directly; display paths relative to its folder.
            let (files, base): (Box<dyn Iterator<Item = PathBuf>>, &Path) = if root.is_file() {
                (Box::new(std::iter::once(root.clone())), root.parent().unwrap_or(&root))
            } else {
                (Box::new(walk_files(&root)), &root)
            };

            let mut out = String::new();
            let mut lines_out = 0usize;
            let mut remaining = MAX_RESULT_CHARS;
            let mut truncation = None;
            let mut push = |row: String| {
                let chars = row.chars().count() + 1;
                if lines_out >= limit || chars > remaining {
                    truncation = Some(lines_out);
                    return false;
                }
                remaining -= chars;
                lines_out += 1;
                out.push_str(&row);
                out.push('\n');
                true
            };

            'files: for file in files {
                let rel = display_relative(&file, base);
                if include.as_ref().is_some_and(|m| !m.is_match(&rel)) {
                    continue;
                }
                let Some(text) = read_text(&file) else { continue };

                let mut count = 0usize;
                for (n, line) in text.lines().enumerate() {
                    if !regex.is_match(line) {
                        continue;
                    }
                    count += 1;
                    match mode {
                        OutputMode::Content => {
                            if !push(format!("{rel}:{}:{}", n + 1, truncate_chars(line, MAX_LINE_CHARS))) {
                                break 'files;
                            }
                        }
                        OutputMode::FilesWithMatches => break,
                        OutputMode::Count => {}
                    }
                }
                if count == 0 {
                    continue;
                }
                let row = match mode {
                    OutputMode::Content => continue,
                    OutputMode::FilesWithMatches => rel,
                    OutputMode::Count => format!("{rel}:{count}"),
                };
                if !push(row) {
                    break;
                }
            }

            if let Some(shown) = truncation {
                let _ = write!(
                    out,
                    "\n(results truncated at {shown}; narrow the pattern, path or include glob)"
                );
            } else if out.is_empty() {
                return Ok(format!("No matches for `{}`", regex.as_str()));
            }
            Ok(out)
        })
        .await
    }
}

/// Reads a file as UTF-8 text, skipping large, binary or non-UTF-8 files.
fn read_text(path: &Path) -> Option<String> {
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    read_text_capped(std::fs::File::open(path).ok()?, MAX_FILE_BYTES)
}

fn read_text_capped(reader: impl Read, limit: u64) -> Option<String> {
    let mut bytes = Vec::new();
    reader.take(limit + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > limit || bytes.iter().take(8192).any(|&b| b == 0) {
        return None;
    }
    String::from_utf8(bytes).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tree() -> tempfile::TempDir {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(dir.path().join("src/a.rs"), "fn alpha() {}\nfn beta() {}\n").unwrap();
        std::fs::write(dir.path().join("src/b.rs"), "// nothing\n").unwrap();
        std::fs::write(dir.path().join("notes.md"), "Alpha notes\n").unwrap();
        std::fs::write(dir.path().join("bin.dat"), b"alpha\0\x01\x02").unwrap();
        dir
    }

    async fn grep(dir: &Path, input: Value) -> String {
        Grep.call(input, &ToolContext::new(dir)).await.unwrap()
    }

    #[test]
    fn search_stops_reading_at_the_byte_limit() {
        assert_eq!(read_text_capped(std::io::repeat(b'x'), 8), None);
        assert_eq!(read_text_capped(&b"12345678"[..], 8).as_deref(), Some("12345678"));
    }

    #[tokio::test]
    async fn content_mode_shows_line_numbers() {
        let dir = tree();
        let out = grep(dir.path(), json!({"pattern": "fn b", "output_mode": "content"})).await;
        assert_eq!(out.trim(), "src/a.rs:2:fn beta() {}");
    }

    #[tokio::test]
    async fn files_mode_skips_binary_and_honours_case_flag() {
        let dir = tree();
        let out = grep(dir.path(), json!({"pattern": "alpha", "case_insensitive": true})).await;
        let mut lines: Vec<_> = out.lines().collect();
        lines.sort_unstable();
        assert_eq!(lines, ["notes.md", "src/a.rs"]);
    }

    #[tokio::test]
    async fn include_filters_files() {
        let dir = tree();
        let out = grep(
            dir.path(),
            json!({"pattern": "(?i)alpha", "include": "*.md", "output_mode": "count"}),
        )
        .await;
        assert_eq!(out.trim(), "notes.md:1");
    }

    #[tokio::test]
    async fn bad_regex_is_invalid_input() {
        let dir = tree();
        let err = Grep
            .call(json!({"pattern": "("}), &ToolContext::new(dir.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput { tool: "grep", .. }));
    }

    #[tokio::test]
    async fn large_result_limit_still_respects_the_output_budget() {
        let dir = tree();
        let line = format!("match {}\n", "x".repeat(500));
        std::fs::write(dir.path().join("large.txt"), line.repeat(200)).unwrap();
        let out = grep(dir.path(), json!({
            "pattern": "^match", "output_mode": "content", "max_results": usize::MAX
        })).await;
        assert!(out.chars().count() <= MAX_TOOL_OUTPUT_CHARS);
        let rows = out.lines().filter(|line| line.starts_with("large.txt:")).count();
        assert!((1..200).contains(&rows));
        assert!(out.contains(&format!("results truncated at {rows}")));
    }

    #[tokio::test]
    async fn truncates_results() {
        let dir = tree();
        let out = grep(dir.path(), json!({"pattern": "fn", "output_mode": "content", "max_results": 1})).await;
        assert!(out.contains("results truncated at 1"), "{out}");
    }
}
