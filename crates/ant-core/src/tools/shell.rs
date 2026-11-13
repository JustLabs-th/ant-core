use std::fmt::Write as _;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;
use tokio::io::AsyncReadExt;
use tokio::process::Command;

use super::background::Jobs;
use super::{Tool, ToolContext, parse_input, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;

#[cfg(windows)]
const DESCRIPTION: &str = "Run a command in Windows PowerShell (powershell.exe -NoProfile -Command) \
    in the working directory and return its exit code, stdout and stderr. Use PowerShell syntax. \
    There is no interactive input or console; commands that wait for input fail or time out, so \
    pass options that skip prompts (e.g. `ssh -o BatchMode=yes`, `-y`, `--yes`). For servers and \
    watchers that keep running, set run_in_background and check them with shell_output.\n\n\
    This is Windows PowerShell 5.1, which mangles quotes in arguments to other programs:\n\
    - To run a script on another machine, send it on stdin instead of as an argument: \
    a here-string piped to ssh, i.e. `@'` alone on a line, the bash script, then \
    `'@ | ssh -o BatchMode=yes host bash -s` (the closing `'@` must start its line). Then quotes, `$`, `|` and \
    `2>/dev/null` reach the remote shell untouched. Never put `2>/dev/null` or nested quotes in \
    an ssh argument; PowerShell acts on them locally.\n\
    - Do not add `2>&1` to programs such as pip, git or python: PowerShell turns each stderr line \
    into an error and the exit code becomes 1 even on success. stdout and stderr are both \
    returned anyway.\n\
    - For multi-line Python, write a .py file and run it rather than `python -c \"...\"`.\n\
    - `&&` and `||` do not exist; use `;` or `if ($?) { ... }`.\n\
    - `[` `]` in a path are wildcards (e.g. Next.js routes like `app/[id]/page.tsx`): use \
    `-LiteralPath`, or read the file with read_file instead.";
#[cfg(not(windows))]
const DESCRIPTION: &str = "Run a command with `bash -c` in the working directory and return its \
    exit code, stdout and stderr. There is no interactive input; commands that wait for input \
    will time out. For servers and watchers that keep running, set run_in_background and check \
    them with shell_output.";

/// Name of the shell, for the system prompt.
pub const SHELL_NAME: &str = if cfg!(windows) { "PowerShell" } else { "bash" };

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// The command to run.
    command: String,
    /// Seconds before the command is killed. Defaults to 120, maximum 600.
    #[serde(default)]
    timeout_secs: Option<u64>,
    /// Start the command and return at once with an id, for commands that
    /// keep running (dev servers, watchers). Read its output with
    /// shell_output and stop it with shell_kill. No timeout applies.
    #[serde(default)]
    run_in_background: bool,
}

#[derive(Debug, Default, Clone)]
pub struct Shell {
    jobs: Arc<Jobs>,
}

impl Shell {
    /// A shell whose background commands live in `jobs` (shared with
    /// `shell_output` / `shell_kill`).
    pub fn new(jobs: Arc<Jobs>) -> Self {
        Self { jobs }
    }
}

/// Credentials for the agent itself; commands the model runs never see them.
pub(crate) const HIDDEN_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "BRAVE_API_KEY"];

pub(crate) fn command_for(script: &str) -> Command {
    let mut c = base_command(script);
    for key in HIDDEN_ENV {
        c.env_remove(key);
    }
    c
}

/// Runs a child without a console window. From the desktop app (which has no
/// console) Windows would otherwise open one for every console program, and
/// programs such as ssh then prompt in it. Without a console they get none,
/// so prompts fail at once instead of waiting in a window.
#[cfg(windows)]
pub(crate) fn no_window(c: &mut Command) {
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    c.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(crate) fn no_window(_: &mut Command) {}

fn base_command(script: &str) -> Command {
    if cfg!(windows) {
        let mut c = Command::new("powershell.exe");
        c.args(["-NoProfile", "-NonInteractive", "-Command", script]);
        no_window(&mut c);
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
        let mut s = if short.len() < cmd.len() {
            format!("{short} …")
        } else {
            short.to_owned()
        };
        if input.get("run_in_background").and_then(Value::as_bool) == Some(true) {
            s.push_str(" (background)");
        }
        s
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
        if input.run_in_background {
            command
                .current_dir(&ctx.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(unix)]
            command.process_group(0);
            let child = command
                .spawn()
                .map_err(|e| ToolError::io("start the shell in", &ctx.cwd, e))?;
            let id = self.jobs.add(&input.command, child)?;
            return Ok(format!(
                "started in the background as {id}. Use shell_output with id \"{id}\" to see its \
                 output (pass wait_seconds and until, e.g. \"Ready\", to wait for it in one call), \
                 and shell_kill to stop it."
            ));
        }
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
        let mut guard = KillTreeOnDrop::new(child.id());

        let mut stdout_pipe = child.stdout.take();
        let mut stderr_pipe = child.stderr.take();
        let run = async {
            let (status, stdout, stderr) = tokio::join!(
                child.wait(),
                read_all(&mut stdout_pipe, ctx),
                read_all(&mut stderr_pipe, ctx)
            );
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

/// Reads a pipe to the end, streaming each piece to the front-end as it
/// arrives (only whole UTF-8 characters are reported).
async fn read_all<R: tokio::io::AsyncRead + Unpin>(pipe: &mut Option<R>, ctx: &ToolContext) -> Vec<u8> {
    let mut buf = Vec::new();
    let Some(p) = pipe.as_mut() else { return buf };
    let mut chunk = vec![0u8; 8192];
    let mut reported = 0;
    loop {
        match p.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                buf.extend_from_slice(&chunk[..n]);
                let pending = &buf[reported..];
                let valid = match std::str::from_utf8(pending) {
                    Ok(_) => pending.len(),
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    Err(_) => pending.len(),
                };
                ctx.report_output(&String::from_utf8_lossy(&pending[..valid]));
                reported += valid;
            }
        }
    }
    if reported < buf.len() {
        ctx.report_output(&String::from_utf8_lossy(&buf[reported..]));
    }
    buf
}

/// Kills a process and everything it started when dropped, unless disarmed.
/// `kill_on_drop` alone only kills the shell itself, leaving e.g. a dev
/// server it launched running forever.
pub(crate) struct KillTreeOnDrop(Option<u32>);

impl KillTreeOnDrop {
    pub(crate) fn new(pid: Option<u32>) -> Self {
        Self(pid)
    }

    pub(crate) fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for KillTreeOnDrop {
    fn drop(&mut self) {
        let Some(pid) = self.0 else { return };
        let result = if cfg!(windows) {
            let mut kill = std::process::Command::new("taskkill");
            #[cfg(windows)]
            std::os::windows::process::CommandExt::creation_flags(&mut kill, 0x0800_0000);
            kill.args(["/T", "/F", "/PID", &pid.to_string()])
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
        let out = Shell::default()
            .call(json!({"command": "echo hello"}), &ToolContext::new(dir.path()))
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 0"), "{out}");
        assert!(out.contains("hello"), "{out}");
    }

    #[tokio::test]
    async fn background_command_streams_output_and_can_be_killed() {
        use super::super::background::{ShellKill, ShellOutput};
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let jobs = Arc::new(Jobs::default());
        let shell = Shell::new(jobs.clone());
        let cmd = if cfg!(windows) {
            "Write-Output first; Start-Sleep 1; Write-Output second; Start-Sleep 30"
        } else {
            "echo first; sleep 1; echo second; sleep 30"
        };
        let started = shell
            .call(json!({"command": cmd, "run_in_background": true}), &ctx)
            .await
            .unwrap();
        assert!(started.contains("bg1"), "{started}");

        let output = ShellOutput::new(jobs.clone());
        let mut seen = String::new();
        for _ in 0..50 {
            tokio::time::sleep(Duration::from_millis(200)).await;
            seen.push_str(&output.call(json!({"id": "bg1"}), &ctx).await.unwrap());
            if seen.contains("second") {
                break;
            }
        }
        assert!(seen.contains("first") && seen.contains("second") && seen.contains("running"), "{seen}");
        // Already-returned output is not repeated.
        let again = output.call(json!({"id": "bg1"}), &ctx).await.unwrap();
        assert!(again.contains("(no new output)"), "{again}");

        let killed = ShellKill::new(jobs.clone()).call(json!({"id": "bg1"}), &ctx).await.unwrap();
        assert!(killed.contains("stopped"), "{killed}");
        let gone = output.call(json!({"id": "bg1"}), &ctx).await.unwrap_err();
        assert!(format!("{gone:?}").contains("none are running"), "{gone:?}");
    }

    #[tokio::test]
    async fn shell_output_can_wait_for_a_line_in_one_call() {
        use super::super::background::ShellOutput;
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let jobs = Arc::new(Jobs::default());
        let cmd = if cfg!(windows) {
            "Write-Output starting; Start-Sleep 2; Write-Output 'Ready in 2s'; Start-Sleep 30"
        } else {
            "echo starting; sleep 2; echo 'Ready in 2s'; sleep 30"
        };
        Shell::new(jobs.clone()).call(json!({"command": cmd, "run_in_background": true}), &ctx).await.unwrap();
        let output = ShellOutput::new(jobs.clone());
        // One call waits past "starting" until the ready line shows up.
        let out = output.call(json!({"id": "bg1", "wait_seconds": 30, "until": "Ready"}), &ctx).await.unwrap();
        assert!(out.contains("Ready in 2s"), "{out}");
        // A text that never comes: returns after the wait, saying so.
        let late = output.call(json!({"id": "bg1", "wait_seconds": 1, "until": "never"}), &ctx).await.unwrap();
        assert!(late.contains("did not appear within 1s"), "{late}");
        // Nothing running: says to start it again rather than keep checking.
        let gone = output.call(json!({"id": "bg9"}), &ToolContext::new(dir.path())).await;
        let none = ShellOutput::new(Arc::new(Jobs::default())).call(json!({"id": "bg1"}), &ctx).await.unwrap_err();
        assert!(gone.is_err() && format!("{none:?}").contains("start it again"), "{none:?}");
    }

    #[tokio::test]
    async fn foreground_output_is_streamed_as_it_arrives() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ToolContext::new(dir.path()).with_progress("t9".into(), tx);
        let cmd = if cfg!(windows) { "Write-Output one; Write-Output two" } else { "echo one; echo two" };
        Shell::default().call(json!({"command": cmd}), &ctx).await.unwrap();
        let mut streamed = String::new();
        while let Ok(e) = rx.try_recv() {
            match e {
                crate::event::AgentEvent::ToolOutputDelta { id, text } => {
                    assert_eq!(id, "t9");
                    streamed.push_str(&text);
                }
                other => panic!("unexpected {other:?}"),
            }
        }
        assert!(streamed.contains("one") && streamed.contains("two"), "{streamed:?}");
    }

    #[tokio::test]
    async fn times_out() {
        let dir = tempfile::tempdir().unwrap();
        let cmd = if cfg!(windows) { "Start-Sleep -Seconds 10" } else { "sleep 10" };
        let err = Shell::default()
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
        let err = Shell::default()
            .call(json!({"command": cmd, "timeout_secs": 1}), &ToolContext::new(dir.path()))
            .await
            .unwrap_err();
        assert!(matches!(err, ToolError::Timeout { .. }));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!dir.path().join("done.txt").exists(), "grandchild survived the timeout");
    }
}
