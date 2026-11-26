//! Hooks: the user's own commands run before and after tool calls.
//!
//! ```json
//! "hooks": {
//!   "pre_tool":  [{"matcher": "shell", "command": "python check_cmd.py"}],
//!   "post_tool": [{"matcher": "write_file|edit_file|multi_edit", "command": "cargo fmt"}]
//! }
//! ```
//!
//! `matcher` is a regular expression matched against the whole tool name;
//! leave it out to match every tool. The command runs in the working
//! directory with the call as JSON on stdin (`tool`, `input`, `cwd`, and for
//! post hooks `output` and `is_error`), and `ANT_TOOL_NAME` set.
//!
//! Exit codes:
//! - `0`: carry on.
//! - `2`: a pre hook blocks the call; a post hook sends feedback. Either
//!   way the hook's stderr (or stdout) is given to the model.
//! - anything else, or a timeout: the hook itself failed. The user is
//!   warned and the call carries on.
//!
//! Hooks from a project's settings run arbitrary commands, so front-ends
//! must ask the user before trusting them (see `Settings::project_hooks`).

use std::process::Stdio;
use std::time::Duration;

use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;

use crate::tools::{KillTreeOnDrop, command_for, read_capped, truncate_output};

const DEFAULT_TIMEOUT_SECS: u64 = 60;
const MAX_TIMEOUT_SECS: u64 = 600;
const MAX_FEEDBACK_CHARS: usize = 4_000;

/// One hook as written in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSpec {
    /// Regex for the tool name (whole name). Omit to match all tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcher: Option<String>,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_secs: Option<u64>,
}

/// The `hooks` section of a settings file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HookSettings {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pre_tool: Vec<HookSpec>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub post_tool: Vec<HookSpec>,
}

impl HookSettings {
    pub fn is_empty(&self) -> bool {
        self.pre_tool.is_empty() && self.post_tool.is_empty()
    }

    pub fn extend(&mut self, other: HookSettings) {
        self.pre_tool.extend(other.pre_tool);
        self.post_tool.extend(other.post_tool);
    }

    /// Checks every matcher is a valid regex and every command non-empty.
    pub fn validate(&self) -> Result<(), String> {
        for h in self.pre_tool.iter().chain(&self.post_tool) {
            if h.command.trim().is_empty() {
                return Err("a hook has an empty `command`".to_owned());
            }
            if let Some(m) = &h.matcher {
                compile(m).map_err(|e| format!("hook matcher `{m}` is not a valid regex: {e}"))?;
            }
        }
        Ok(())
    }
}

fn compile(matcher: &str) -> Result<Regex, regex::Error> {
    Regex::new(&format!("^(?:{matcher})$"))
}

#[derive(Debug, Clone)]
struct Hook {
    matcher: Option<Regex>,
    command: String,
    timeout: Duration,
}

/// Ready-to-run hooks.
#[derive(Debug, Clone, Default)]
pub struct Hooks {
    pre: Vec<Hook>,
    post: Vec<Hook>,
}

/// What the pre hooks decided.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PreOutcome {
    /// Set when a hook blocked the call: the reason, for the model.
    pub blocked: Option<String>,
    /// Hooks that failed to run properly, for the user.
    pub warnings: Vec<String>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct PostOutcome {
    /// Text to append to the tool result for the model.
    pub feedback: Option<String>,
    pub warnings: Vec<String>,
}

enum Ran {
    Ok,
    /// Exit code 2 with the message to pass on.
    Signal(String),
    Broken(String),
}

impl Hooks {
    /// Invalid matchers are rejected by [`HookSettings::validate`] when
    /// settings load; here they simply never match.
    pub fn new(settings: &HookSettings) -> Self {
        let build = |specs: &[HookSpec]| {
            specs
                .iter()
                .map(|s| Hook {
                    matcher: s.matcher.as_deref().and_then(|m| compile(m).ok()),
                    command: s.command.clone(),
                    timeout: Duration::from_secs(
                        s.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS).clamp(1, MAX_TIMEOUT_SECS),
                    ),
                })
                .collect()
        };
        Self { pre: build(&settings.pre_tool), post: build(&settings.post_tool) }
    }

    pub fn is_empty(&self) -> bool {
        self.pre.is_empty() && self.post.is_empty()
    }

    fn matching<'a>(hooks: &'a [Hook], tool: &'a str) -> impl Iterator<Item = &'a Hook> {
        hooks.iter().filter(move |h| h.matcher.as_ref().is_none_or(|m| m.is_match(tool)))
    }

    pub(crate) async fn pre(&self, tool: &str, input: &Value, cwd: &std::path::Path) -> PreOutcome {
        let mut out = PreOutcome::default();
        let payload = json!({"event": "pre_tool", "tool": tool, "input": input, "cwd": cwd});
        for hook in Self::matching(&self.pre, tool) {
            match run(hook, tool, &payload, cwd).await {
                Ran::Ok => {}
                Ran::Signal(reason) => {
                    out.blocked = Some(reason);
                    break;
                }
                Ran::Broken(why) => out.warnings.push(format!("pre_tool hook `{}` {why}", hook.command)),
            }
        }
        out
    }

    pub(crate) async fn post(
        &self,
        tool: &str,
        input: &Value,
        output: &str,
        is_error: bool,
        cwd: &std::path::Path,
    ) -> PostOutcome {
        let mut out = PostOutcome::default();
        let payload = json!({
            "event": "post_tool", "tool": tool, "input": input, "cwd": cwd,
            "output": output, "is_error": is_error,
        });
        let mut feedback = Vec::new();
        for hook in Self::matching(&self.post, tool) {
            match run(hook, tool, &payload, cwd).await {
                Ran::Ok => {}
                Ran::Signal(text) => feedback.push(text),
                Ran::Broken(why) => out.warnings.push(format!("post_tool hook `{}` {why}", hook.command)),
            }
        }
        if !feedback.is_empty() {
            out.feedback = Some(feedback.join("\n"));
        }
        out
    }
}

async fn run(hook: &Hook, tool: &str, payload: &Value, cwd: &std::path::Path) -> Ran {
    let mut command = command_for(&hook.command);
    command
        .current_dir(cwd)
        .env("ANT_TOOL_NAME", tool)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut child = match command.spawn() {
        Ok(c) => c,
        Err(e) => return Ran::Broken(format!("could not start: {e}")),
    };
    let mut guard = KillTreeOnDrop::new(child.id());
    if let Some(mut stdin) = child.stdin.take() {
        // A hook that doesn't read stdin closes the pipe; that's fine.
        let _ = stdin.write_all(payload.to_string().as_bytes()).await;
    }
    // Not `wait_with_output`: a hook that prints without end must not fill the memory.
    let (mut stdout_pipe, mut stderr_pipe) = (child.stdout.take(), child.stderr.take());
    let waiting = async { tokio::join!(child.wait(), read_capped(&mut stdout_pipe, |_| {}), read_capped(&mut stderr_pipe, |_| {})) };
    let Ok((status, stdout, stderr)) = tokio::time::timeout(hook.timeout, waiting).await else {
        return Ran::Broken(format!("timed out after {}s", hook.timeout.as_secs()));
    };
    guard.disarm();
    let status = match status {
        Ok(s) => s,
        Err(e) => return Ran::Broken(format!("failed: {e}")),
    };
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim().to_owned();
    let (stdout, stderr) = (text(&stdout), text(&stderr));
    match status.code() {
        Some(0) => Ran::Ok,
        Some(2) => {
            let message = if stderr.is_empty() { stdout } else { stderr };
            Ran::Signal(if message.is_empty() {
                format!("hook `{}` exited with code 2 and gave no reason", hook.command)
            } else {
                truncate_output(&message, MAX_FEEDBACK_CHARS)
            })
        }
        code => {
            let detail = if stderr.is_empty() { stdout } else { stderr };
            let code = code.map_or_else(|| "a signal".to_owned(), |c| format!("code {c}"));
            Ran::Broken(format!("exited with {code}: {}", truncate_output(&detail, 300)))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hooks(pre: &[(&str, &str)], post: &[(&str, &str)]) -> Hooks {
        let spec = |(m, c): &(&str, &str)| HookSpec {
            matcher: (!m.is_empty()).then(|| (*m).to_owned()),
            command: (*c).to_owned(),
            timeout_secs: Some(20),
        };
        Hooks::new(&HookSettings {
            pre_tool: pre.iter().map(spec).collect(),
            post_tool: post.iter().map(spec).collect(),
        })
    }

    fn sh(unix: &'static str, windows: &'static str) -> &'static str {
        if cfg!(windows) { windows } else { unix }
    }

    #[tokio::test]
    async fn pre_hook_blocks_with_exit_2_and_only_for_matching_tools() {
        let dir = tempfile::tempdir().unwrap();
        let block = sh("echo 'no pushes' >&2; exit 2", "[Console]::Error.WriteLine('no pushes'); exit 2");
        let h = hooks(&[("shell|write_.*", block)], &[]);
        let out = h.pre("shell", &json!({"command": "git push"}), dir.path()).await;
        assert_eq!(out.blocked.as_deref(), Some("no pushes"));
        assert_eq!(h.pre("write_file", &json!({}), dir.path()).await.blocked.as_deref(), Some("no pushes"));
        assert_eq!(h.pre("read_file", &json!({}), dir.path()).await, PreOutcome::default());
        // "shell" must match the whole name.
        assert_eq!(h.pre("shell_output", &json!({}), dir.path()).await, PreOutcome::default());
    }

    #[tokio::test]
    async fn hook_reads_the_call_from_stdin() {
        let dir = tempfile::tempdir().unwrap();
        let save = sh("cat > seen.json", "$input | Set-Content seen.json");
        let h = hooks(&[], &[("", save)]);
        let out = h.post("edit_file", &json!({"path": "a.rs"}), "done", false, dir.path()).await;
        assert_eq!(out, PostOutcome::default());
        let seen: Value = serde_json::from_str(
            std::fs::read_to_string(dir.path().join("seen.json")).unwrap().trim_start_matches('\u{feff}').trim(),
        )
        .unwrap();
        assert_eq!(seen["tool"], "edit_file");
        assert_eq!(seen["input"]["path"], "a.rs");
        assert_eq!(seen["output"], "done");
    }

    #[tokio::test]
    async fn post_feedback_and_broken_hooks() {
        let dir = tempfile::tempdir().unwrap();
        let feedback = sh("echo 'lint: unused import' >&2; exit 2", "[Console]::Error.WriteLine('lint: unused import'); exit 2");
        let broken = sh("exit 7", "exit 7");
        let h = hooks(&[("", broken)], &[("", feedback), ("", broken)]);
        let pre = h.pre("shell", &json!({}), dir.path()).await;
        assert!(pre.blocked.is_none(), "a failing hook must not block");
        assert!(pre.warnings[0].contains("code 7"), "{:?}", pre.warnings);
        let post = h.post("shell", &json!({}), "", false, dir.path()).await;
        assert_eq!(post.feedback.as_deref(), Some("lint: unused import"));
        assert_eq!(post.warnings.len(), 1);
    }

    #[tokio::test]
    async fn a_hook_that_prints_a_lot_is_bounded() {
        let dir = tempfile::tempdir().unwrap();
        // ~20 MB on stderr, then "block".
        let noisy = sh(
            "head -c 20000000 /dev/zero | tr '\\0' x >&2; echo; echo done >&2; exit 2",
            "$s = 'x' * 1000000; 1..20 | ForEach-Object { [Console]::Error.WriteLine($s) }; [Console]::Error.WriteLine('done'); exit 2",
        );
        let h = hooks(&[("", noisy)], &[]);
        let out = h.pre("shell", &json!({}), dir.path()).await;
        let reason = out.blocked.expect("exit code 2 still blocks");
        assert!(reason.chars().count() < 5_000, "{} chars", reason.chars().count());
        assert!(reason.contains("characters truncated") && reason.ends_with("done"), "{}", &reason[reason.len().saturating_sub(80)..]);
    }

    #[test]
    fn validates_settings() {
        let bad = HookSettings {
            pre_tool: vec![HookSpec { matcher: Some("(".into()), command: "x".into(), timeout_secs: None }],
            post_tool: vec![],
        };
        assert!(bad.validate().unwrap_err().contains("not a valid regex"));
        let empty = HookSettings {
            pre_tool: vec![],
            post_tool: vec![HookSpec { matcher: None, command: " ".into(), timeout_secs: None }],
        };
        assert!(empty.validate().is_err());
    }
}
