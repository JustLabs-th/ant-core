use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;

#[cfg(windows)]
const DESCRIPTION: &str = "Run a command in Windows PowerShell (powershell.exe -NoProfile -Command) \
    in the working directory and return its exit code, stdout and stderr. Use PowerShell syntax. \
    There is no interactive input; commands that wait for input will time out.";
#[cfg(not(windows))]
const DESCRIPTION: &str = "Run a command with `bash -c` in the working directory and return its \
    exit code, stdout and stderr. There is no interactive input; commands that wait for input \
    will time out.";

/// Name of the shell, for the system prompt.
pub const SHELL_NAME: &str = if cfg!(windows) { "PowerShell" } else { "bash" };

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// The command to run.
    command: String,
    /// Seconds before the command is killed. Defaults to 120, maximum 600.
    #[serde(default)]
    timeout_secs: Option<u64>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct Shell;

fn command_for(script: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        c
    } else {
        let mut c = Command::new("bash");
        c.args(["-c", script]);
        c
    }
}

#[async_trait]
impl Tool for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        DESCRIPTION
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn summarize(&self, input: &Value) -> String {
        let cmd = str_field(input, "command");
        let first = cmd.lines().next().unwrap_or("");
        let short = truncate_chars(first, 200);
        if short.len() < cmd.len() {
            format!("{short} …")
        } else {
            short.to_owned()
        }
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        if input.command.trim().is_empty() {
            return Err(ToolError::InvalidInput {
                tool: self.name(),
                message: "command must not be empty".into(),
            });
        }
        let secs = input
            .timeout_secs
            .unwrap_or(DEFAULT_TIMEOUT_SECS)
            .clamp(1, MAX_TIMEOUT_SECS);

        let child = command_for(&input.command)
            .current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| ToolError::io("start the shell in", &ctx.cwd, e))?;

        // On timeout the future is dropped, which drops and kills the child.
        let output = tokio::time::timeout(Duration::from_secs(secs), child.wait_with_output())
            .await
            .map_err(|_| ToolError::Timeout { secs })?
            .map_err(|e| ToolError::io("wait for the command in", &ctx.cwd, e))?;

        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let mut out = match output.status.code() {
            Some(code) => format!("exit code: {code}\n"),
            None => "exit code: none (terminated by a signal)\n".to_owned(),
        };
        if !stdout.trim().is_empty() {
            let _ = write!(out, "--- stdout ---\n{}\n", stdout.trim_end());
        }
        if !stderr.trim().is_empty() {
            let _ = write!(out, "--- stderr ---\n{}\n", stderr.trim_end());
        }
        if stdout.trim().is_empty() && stderr.trim().is_empty() {
            out.push_str("(no output)\n");
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn runs_command_and_reports_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        let out = Shell
            .call(json!({"command": "echo hello"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 0"), "{out}");
        assert!(out.contains("hello"), "{out}");
    }

    #[tokio::test]
    async fn times_out() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = if cfg!(windows) { "Start-Sleep -Seconds 10" } else { "sleep 10" };
        let err = Shell
            .call(
                json!({"command": cmd, "timeout_secs": 1}),
                &ToolContext::new(dir.path()),
            )
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Timeout { secs: 1 }));
    }
}
