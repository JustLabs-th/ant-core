use std::fmt::Write as _;
use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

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

/// Credentials for the agent itself; commands the model runs never see them.
const HIDDEN_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL"];

fn command_for(script: &str) -> Command {
    let mut c = base_command(script);
    for key in HIDDEN_ENV {
        c.env_remove(key);
    }
    c
}

fn base_command(script: &str) -> Command {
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

    fn operations(&self, input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        vec![Operation::Execute(str_field(input, "command").to_owned())]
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

        let mut command = command_for(&input.command);
        command
            .current_dir(&ctx.cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0); // so the whole group can be killed
        let mut child = command
            .spawn()
            .map_err(|e| ToolError::io("start the shell in", &ctx.cwd, e))?;
        // Declared after `child` so it drops first: the tree is killed while
        // the parent is still alive and its children can still be found.
        // Covers timeouts and the turn being cancelled.
        let mut guard = KillTreeOnDrop(child.id());

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let run = async {
            let (status, stdout, stderr) =
                tokio::join!(child.wait(), read_all(&mut stdout_pipe), read_all(&mut stderr_pipe));
            (status, stdout, stderr)
        };
        let Ok((status, stdout, stderr)) = tokio::time::timeout(Duration::from_secs(secs), run).await
        else {
            return Err(ToolError::Timeout { secs });
        };
        guard.disarm();
        let status = status.map_err(|e| ToolError::io("wait for the command in", &ctx.cwd, e))?;

        let stdout = String::from_utf8_lossy(&stdout);
        let stderr = String::from_utf8_lossy(&stderr);
        let mut out = match status.code() {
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

async fn read_all<R: tokio::io::AsyncRead + Unpin>(pipe: &mut Option<R>) -> Vec<u8> {
    let mut buf = Vec::new();
    if let Some(p) = pipe.as_mut() {
        let _ = p.read_to_end(&mut buf).await;
    }
    buf
}

/// Kills a process and everything it started when dropped, unless disarmed.
/// `kill_on_drop` alone only kills the shell itself, leaving e.g. a dev
/// server it launched running forever.
struct KillTreeOnDrop(Option<u32>);

impl KillTreeOnDrop {
    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for KillTreeOnDrop {
    fn drop(&mut self) {
        let Some(pid) = self.0 else { return };
        let result = if cfg!(windows) {
            std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        } else {
            std::process::Command::new("kill")
                .args(["-KILL", "--", &format!("-{pid}")])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        };
        match result {
            Ok(s) => tracing::debug!(pid, status = %s, "killed command process tree"),
            Err(e) => tracing::warn!(pid, error = %e, "could not kill command process tree"),
        }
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

    #[tokio::test]
    async fn timeout_kills_grandchildren_too() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = if cfg!(windows) {
            "Start-Process -NoNewWindow powershell -ArgumentList '-NoProfile','-Command','Start-Sleep 3; Set-Content done.txt x'; Start-Sleep 20"
        } else {
            "(sleep 3; touch done.txt) & sleep 20"
        };
        let err = Shell
            .call(json!({"command": cmd, "timeout_secs": 1}), &ToolContext::new(dir.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Timeout { .. }));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!dir.path().join("done.txt").exists(), "grandchild survived the timeout");
    }
}
