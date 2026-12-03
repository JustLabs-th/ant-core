use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock, Mutex};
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
use crate::workspace::{is_secret_path, real_path};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
const MAX_TIMEOUT_SECS: u64 = 600;

#[cfg(windows)]
const DESCRIPTION: &str = "Run a command in Windows PowerShell (powershell.exe -NoProfile -Command) \
    in the working directory and return its exit code, stdout and stderr. Directory changes carry over to later shell calls. Use PowerShell syntax. \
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
    exit code, stdout and stderr. Directory changes carry over to later shell calls. There is no interactive input; commands that wait for input \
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
    /// Run this command without the company's sandbox, with the user's full rights. Only for what the sandbox
    /// blocks: installing programs (winget, msiexec), Store apps, administrator rights, writing outside the
    /// project. The user approves every such command, and the company may not allow it. Ignored when no
    /// sandbox is on.
    #[serde(default)]
    outside_sandbox: bool,
}

impl Input {
    /// The sandbox this command runs in, if any: the company's, unless the command asks to leave it.
    fn sandbox<'a>(&self, ctx: &'a ToolContext) -> Option<&'a crate::sandbox::SandboxConfig> {
        Some(&ctx.sandbox).filter(|s| s.is_on() && !self.outside_sandbox)
    }
}

/// Added to a failed command's result inside the sandbox, so the model can tell a sandbox refusal from an
/// ordinary failure instead of retrying blind.
fn sandbox_failure_note(mode: crate::sandbox::SandboxMode) -> String {
    let network = if mode == crate::sandbox::SandboxMode::AppContainer { ", use the network" } else { "" };
    format!(
        "\n[ant] This command ran inside the company's sandbox ({}). There it cannot write outside the project's \
         folders, start Store apps (WindowsApps aliases such as winget), install programs or get administrator \
         rights{network}. If that is why it failed, run the same command again with outside_sandbox: true; the user \
         is asked to approve it.\n",
        mode.as_str()
    )
}

#[derive(Debug, Default, Clone)]
pub struct Shell {
    jobs: Arc<Jobs>,
    cwd: Arc<Mutex<Option<PathBuf>>>,
}

impl Shell {
    /// A shell whose background commands live in `jobs` (shared with
    /// `shell_output` / `shell_kill`).
    pub fn new(jobs: Arc<Jobs>) -> Self {
        Self { jobs, cwd: Arc::default() }
    }

    fn working_dir(&self, ctx: &ToolContext) -> PathBuf {
        self.cwd.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref().filter(|path| path.is_dir()).unwrap_or(&ctx.cwd).clone()
    }
}

/// Capture the final directory separately so it never enters streamed output.
fn track_directory(script: &str, path: Option<&Path>) -> String {
    if cfg!(windows) {
        // Without a path (inside a sandbox, which cannot write there) the directory is not carried over.
        let record = path.map_or_else(String::new, |p| {
            format!("[IO.File]::WriteAllText('{}', (Get-Location).ProviderPath)", p.to_string_lossy().replace('\'', "''"))
        });
        format!(
            // `exit` in a `-Command` script drops output the formatter still holds (tables from
            // Get-Location, Select-Object, ...) and everything printed after it, so the script's
            // output goes through Out-Default first (dot-sourced: `cd` and variables still apply)
            // and the exit comes last, outside the try.
            //
            // PowerShell 5.1 turns a native program's stderr into an error record when it is
            // redirected (`2>$null`, `2>&1`), so `$?` is false even though the program exited 0.
            // When that record is the last error and the exit code is 0, the command succeeded.
            "$global:LASTEXITCODE = 0\n$Error.Clear()\n$antExit = 1\ntry {{\n. {{\n{script}\n            $antOk = $?\n}} | Out-Default\n            $antExit = if ($antOk) {{ 0 }} elseif ($LASTEXITCODE -ne 0) {{ $LASTEXITCODE }} elseif ($Error.Count -gt 0 -and \"$($Error[0].FullyQualifiedErrorId)\" -like 'NativeCommandError*') {{ 0 }} else {{ 1 }}\n            }} finally {{\n            {record}\n}}\nexit $antExit"
        )
    } else if let Some(path) = path {
        let path = path.to_string_lossy().replace('\'', "'\\''");
        format!("trap 'pwd -P > \"$ANT_SHELL_CWD_FILE\"' EXIT\nANT_SHELL_CWD_FILE='{path}'\n{script}")
    } else {
        script.to_owned()
    }
}

/// Credentials for the agent itself; commands the model runs never see them.
///
/// `ANTHROPIC_API_KEY` and `ANTHROPIC_BASE_URL` are the variables ant reads
/// (see `resolve_credentials`); the other two are names a key for the same
/// services commonly goes under. Variables of the user's own tools (a
/// `GITHUB_TOKEN` for `gh`, AWS keys) stay: hiding them would break the
/// commands the user asks for. Windows matches names without regard to case.
/// The keys kept in files are guarded by `is_secret_path` and the command
/// check in the policy instead.
pub(crate) const HIDDEN_ENV: &[&str] = &["ANTHROPIC_API_KEY", "ANTHROPIC_AUTH_TOKEN", "ANTHROPIC_BASE_URL", "BRAVE_API_KEY"];

pub(crate) fn command_for(script: &str) -> Command {
    let mut c = base_command(script);
    for key in HIDDEN_ENV {
        c.env_remove(key);
    }
    c
}

/// Starts a PowerShell script with the PATH Windows keeps in the registry (the machine's, then the person's),
/// followed by the one ant was started with, without repeats. A program installed while ant is open (Node,
/// Python) is then found, as in a new terminal. If the registry cannot be read (an AppContainer may not), the
/// PATH stays as it was.
fn with_registry_path(script: &str) -> String {
    format!(
        "try {{ $env:Path = ((@([Environment]::GetEnvironmentVariable('Path', 'Machine'), \
         [Environment]::GetEnvironmentVariable('Path', 'User'), $env:Path) -join ';') -split ';' | \
         Where-Object {{ $_ }} | Select-Object -Unique) -join ';' }} catch {{ }}\n{script}"
    )
}

/// The command that runs `script` for the shell tool: an ordinary one, or one inside `sandbox`. If the sandbox
/// cannot be used there is no command at all: running without it would defeat the company's setting.
fn shell_command(script: &str, cwd: &Path, sandbox: Option<&crate::sandbox::SandboxConfig>) -> Result<Command, ToolError> {
    let script = &if cfg!(windows) { with_registry_path(script) } else { script.to_owned() };
    let Some(sandbox) = sandbox else {
        return Ok(command_for(script));
    };
    let args = ["-NoProfile", "-NonInteractive", "-Command", script].map(str::to_owned);
    let launcher = crate::sandbox::launcher_command(sandbox, cwd, "powershell.exe", &args)
        .map_err(|e| ToolError::Failed(format!("the shell is off: {e}")))?;
    let mut command = Command::from(launcher);
    for key in HIDDEN_ENV {
        command.env_remove(key);
    }
    no_window(&mut command);
    Ok(command)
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

    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation> {
        // Literal path arguments are enough to route common shell reads through
        // the same approval rules as read_file.
        static WORDS: LazyLock<Option<regex::Regex>> = LazyLock::new(|| {
            regex::Regex::new(r#"[^\s'";|&<>(){},=]+|'([^']*)'|"([^"]*)""#).ok()
        });
        let command = str_field(input, "command");
        let cwd = self.working_dir(ctx);
        let mut operations = vec![Operation::Execute(command.to_owned())];
        if ctx.sandbox.is_on() && input.get("outside_sandbox").and_then(Value::as_bool) == Some(true) {
            operations.push(Operation::OutsideSandbox(command.to_owned()));
        }
        let Some(words) = WORDS.as_ref() else { return operations };
        for word in words.captures_iter(command) {
            let Some(word) = word.get(1).or_else(|| word.get(2)).or_else(|| word.get(0)) else { continue };
            let path = word.as_str().replace('\\', "/");
            let path = if let Some(relative) = path.strip_prefix("~/")
                && let Some(home) = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME"))
            {
                PathBuf::from(home).join(relative)
            } else {
                cwd.join(path)
            };
            let path = real_path(&path);
            if is_secret_path(&path) {
                let op = Operation::Read(path);
                if !operations.contains(&op) {
                    operations.push(op);
                }
            }
        }
        operations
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
        if input.get("outside_sandbox").and_then(Value::as_bool) == Some(true) {
            s.push_str(" (outside the sandbox)");
        }
        s
    }

    fn reset(&self) {
        *self.cwd.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = None;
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

        let cwd = self.working_dir(ctx);
        let working_dir_note = |out: &mut String, path: &Path| {
            if path != ctx.cwd {
                let _ = writeln!(out, "(working directory: {})", path.display());
            }
        };
        let sandbox = input.sandbox(ctx);
        if input.run_in_background {
            let mut command = shell_command(&input.command, &cwd, sandbox)?;
            command
                .current_dir(&cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .kill_on_drop(true);
            #[cfg(unix)]
            command.process_group(0);
            let id = self.jobs.spawn(&input.command, || {
                command.spawn().map_err(|e| ToolError::io("start the shell in", &cwd, e))
            })?;
            let mut out = format!(
                "started in the background as {id}. Use shell_output with id \"{id}\" to see its \
                 output (pass wait_seconds and until, e.g. \"Ready\", to wait for it in one call), \
                 and shell_kill to stop it.\n"
            );
            working_dir_note(&mut out, &cwd);
            return Ok(out);

        }
        // Where the command writes the directory it ended in. A sandboxed command cannot write there, so a
        // directory change does not carry over to the next call.
        let location_dir = if sandbox.is_some() {
            None
        } else {
            Some(tempfile::tempdir().map_err(|e| ToolError::io("create a shell location directory in", &std::env::temp_dir(), e))?)
        };
        let location = location_dir.as_ref().map(|dir| dir.path().join("cwd"));
        let mut command = shell_command(&track_directory(&input.command, location.as_deref()), &cwd, sandbox)?;
        command
            .current_dir(&cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0); // so the whole group can be killed
        let mut child = command
            .spawn()
            .map_err(|e| ToolError::io("start the shell in", &cwd, e))?;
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
        let status = status.map_err(|e| ToolError::io("wait for the command in", &cwd, e))?;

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
        let end_dir = location.as_deref().and_then(|file| std::fs::read_to_string(file).ok())
            .map(|path| PathBuf::from(path.trim_end_matches(['\r', '\n'])))
            .filter(|path| path.is_absolute() && path.is_dir());
        if let Some(path) = &end_dir {
            *self.cwd.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some(path.clone());
        }
        working_dir_note(&mut out, end_dir.as_deref().unwrap_or(&cwd));
        if let Some(sandbox) = sandbox
            && status.code() != Some(0)
        {
            out.push_str(&sandbox_failure_note(sandbox.mode));
        }
        Ok(out)
    }
}

/// What is kept of one stream: the first and the last part of long output,
/// which is where the command line, the first error and the final result are.
/// The model sees at most ~30,000 characters anyway (`truncate_output`).
const KEEP_HEAD_BYTES: usize = 64 * 1024;
const KEEP_TAIL_BYTES: usize = 192 * 1024;
/// Most that is streamed live to the front-end per stream.
const LIVE_BYTES: usize = 256 * 1024;

/// Output of a command, bounded: a command that prints without end (`yes`,
/// a runaway log) must not fill the computer's memory before its timeout.
#[derive(Debug, Default)]
pub(crate) struct Capture {
    head: Vec<u8>,
    tail: Vec<u8>,
    omitted: usize,
}

impl Capture {
    pub(crate) fn push(&mut self, bytes: &[u8]) {
        let room = KEEP_HEAD_BYTES.saturating_sub(self.head.len()).min(bytes.len());
        let (head, rest) = bytes.split_at(room);
        self.head.extend_from_slice(head);
        self.tail.extend_from_slice(rest);
        // Trim in big steps, so the cost stays small however much arrives.
        if self.tail.len() > 2 * KEEP_TAIL_BYTES {
            self.trim_tail();
        }
    }

    fn trim_tail(&mut self) {
        let cut = self.tail.len().saturating_sub(KEEP_TAIL_BYTES);
        self.tail.drain(..cut);
        self.omitted += cut;
    }

    /// Everything kept, with a note where the middle was left out.
    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.trim_tail();
        let mut out = self.head;
        if self.omitted > 0 {
            out.extend_from_slice(format!("\n... [{} bytes of output omitted] ...\n", self.omitted).as_bytes());
        }
        out.extend_from_slice(&self.tail);
        out
    }
}

/// Reads a pipe to the end, keeping a bounded part of it (see [`Capture`]) and
/// passing each piece to `live` as it arrives (only whole UTF-8 characters,
/// and only the first [`LIVE_BYTES`]). The pipe is read to the end even when
/// nothing more is kept, so the command never blocks on a full pipe.
pub(crate) async fn read_capped<R: tokio::io::AsyncRead + Unpin>(pipe: &mut Option<R>, mut live: impl FnMut(&str)) -> Vec<u8> {
    let mut capture = Capture::default();
    let Some(p) = pipe.as_mut() else { return capture.finish() };
    let mut chunk = vec![0u8; 8192];
    let mut incomplete: Vec<u8> = Vec::new();
    let mut shown = 0usize;
    let mut told = false;
    loop {
        match p.read(&mut chunk).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                capture.push(&chunk[..n]);
                let allowed = n.min(LIVE_BYTES - shown);
                shown += allowed;
                incomplete.extend_from_slice(&chunk[..allowed]);
                let valid = match std::str::from_utf8(&incomplete) {
                    Ok(_) => incomplete.len(),
                    Err(e) if e.error_len().is_none() => e.valid_up_to(),
                    Err(_) => incomplete.len(),
                };
                if valid > 0 {
                    live(&String::from_utf8_lossy(&incomplete[..valid]));
                    incomplete.drain(..valid);
                }
                if allowed < n && !told {
                    told = true;
                    live("\n[... a lot of output: the rest is not shown live; the result keeps its start and end ...]\n");
                }
            }
        }
    }
    if !incomplete.is_empty() && shown < LIVE_BYTES {
        live(&String::from_utf8_lossy(&incomplete));
    }
    capture.finish()
}

async fn read_all<R: tokio::io::AsyncRead + Unpin>(pipe: &mut Option<R>, ctx: &ToolContext) -> Vec<u8> {
    read_capped(pipe, |text| ctx.report_output(text)).await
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

    fn sandboxed(dir: &Path, mode: crate::sandbox::SandboxMode) -> ToolContext {
        ToolContext::new(dir).with_sandbox(crate::sandbox::SandboxConfig { mode, ..Default::default() })
    }

    #[test]
    fn leaving_the_sandbox_is_declared_only_when_there_is_one_to_leave() {
        let dir = tempfile::tempdir().unwrap();
        let leave = json!({"command": "winget install x", "outside_sandbox": true});
        let outside = |ctx: &ToolContext, input: &Value| {
            Shell::default().operations(input, ctx).contains(&Operation::OutsideSandbox("winget install x".into()))
        };
        let low = sandboxed(dir.path(), crate::sandbox::SandboxMode::Low);
        assert!(outside(&low, &leave));
        assert!(!outside(&low, &json!({"command": "winget install x"})), "only when asked");
        assert!(!outside(&ToolContext::new(dir.path()), &leave), "no sandbox, nothing to leave");
        assert!(Shell::default().summarize(&leave).ends_with("(outside the sandbox)"));
    }

    #[test]
    fn a_failure_in_the_sandbox_says_what_the_sandbox_blocks_and_how_to_leave_it() {
        let low = sandbox_failure_note(crate::sandbox::SandboxMode::Low);
        assert!(low.contains("sandbox (low)") && low.contains("winget") && low.contains("outside_sandbox: true"), "{low}");
        assert!(!low.contains("network"), "low keeps the network: {low}");
        assert!(sandbox_failure_note(crate::sandbox::SandboxMode::AppContainer).contains("use the network"));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_program_installed_after_ant_started_is_on_the_path() {
        // Stands in for ant started before an install: its PATH lacks what the registry has now.
        let registry = std::process::Command::new("powershell.exe")
            .args(["-NoProfile", "-Command", "[Environment]::GetEnvironmentVariable('Path', 'Machine')"])
            .output()
            .unwrap();
        let first = String::from_utf8_lossy(&registry.stdout).split(';').next().unwrap_or("").trim().to_owned();
        assert!(!first.is_empty(), "the machine PATH has entries");
        let system = std::env::var("SystemRoot").unwrap();
        let out = Command::new(format!(r"{system}\System32\WindowsPowerShell\v1.0\powershell.exe"))
            .args(["-NoProfile", "-NonInteractive", "-Command", &with_registry_path("$env:Path")])
            .env("Path", r"C:\ant-only-on-its-own-path")
            .output()
            .await
            .unwrap();
        let path = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        assert!(path.split(';').any(|p| p.eq_ignore_ascii_case(&first)), "the registry's entries: {path}");
        assert!(path.ends_with(r"C:\ant-only-on-its-own-path"), "ant's own come after: {path}");
        assert_eq!(path.split(';').count(), path.split(';').collect::<std::collections::HashSet<_>>().len(), "no repeats");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_command_that_leaves_the_sandbox_runs_as_an_ordinary_one() {
        let dir = tempfile::tempdir().unwrap();
        // Inside the sandbox this would go through the launcher (`ant --ant-sandbox`), which a test binary is not.
        let ctx = sandboxed(dir.path(), crate::sandbox::SandboxMode::Low);
        let out = Shell::default()
            .call(json!({"command": "echo outside; exit 3", "outside_sandbox": true}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 3") && out.contains("outside"), "{out}");
        assert!(!out.contains("inside the company's sandbox"), "the note is for sandboxed commands only: {out}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn redirected_stderr_of_a_successful_program_is_not_a_failure() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let shell = Shell::default();
        // PowerShell 5.1 sets $? to false here although cmd exits 0.
        let out = shell
            .call(json!({"command": "cmd /c \"echo out & echo err 1>&2 & exit 0\" 2>$null"}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 0"), "{out}");
        // A failing cmdlet after a successful program still fails.
        let out = shell
            .call(json!({"command": "cmd /c \"echo err 1>&2\" 2>$null; Get-Item C:\\no-such-path-ant"}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 1"), "{out}");
        // A real non-zero exit is kept.
        let out = shell.call(json!({"command": "cmd /c \"echo err 1>&2 & exit 3\" 2>$null"}), &ctx).await.unwrap();
        assert!(out.starts_with("exit code: 3"), "{out}");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn formatted_output_and_what_follows_it_are_not_lost() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let ctx = ToolContext::new(dir.path());
        let shell = Shell::default();
        // Tables are buffered by the formatter; an early `exit` used to drop them and the
        // lines after them, leaving "(no output)".
        let out = shell
            .call(json!({"command": "Get-ChildItem -Directory | Select-Object Name; echo after-table"}), &ctx)
            .await
            .unwrap();
        assert!(out.starts_with("exit code: 0"), "{out}");
        assert!(out.contains("sub") && out.contains("after-table"), "{out}");
        // Variables and directory changes still apply in the command's own scope.
        let out = shell.call(json!({"command": "$v = 5; cd sub; \"v=$v\"; Get-Location"}), &ctx).await.unwrap();
        assert!(out.contains("v=5") && out.contains("sub"), "{out}");
    }

    #[test]
    fn literal_secret_paths_require_approval_even_in_yes_mode() {
        let dir = tempfile::tempdir().unwrap();
        let ctx = ToolContext::new(dir.path());
        let shell = Shell::default();
        let mut policy = crate::policy::Policy::new(crate::workspace::Workspace::new(dir.path()));
        policy.set_auto_approve(true);
        for command in ["Get-Content .env", "cat ./config/.env", r"type C:\x\.env", r#"cat "my folder/.env.local""#] {
            let ops = shell.operations(&json!({"command": command}), &ctx);
            assert!(matches!(policy.check_all(&ops), crate::policy::Verdict::Ask(_)), "{command}");
        }
        for command in ["git status", "cat README.md", "cat .env.example", "cat .env.sample"] {
            let ops = shell.operations(&json!({"command": command}), &ctx);
            assert_eq!(policy.check_all(&ops), crate::policy::Verdict::Allow, "{command}");
        }
    }

    #[tokio::test]
    async fn remembers_directory_and_preserves_the_exit_code() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("subdir")).unwrap();
        let ctx = ToolContext::new(dir.path());
        let shell = Shell::default();
        let out = shell.call(json!({"command": "cd subdir; exit 7"}), &ctx).await.unwrap();
        assert!(out.starts_with("exit code: 7\n(no output)\n"), "{out}");
        assert!(out.contains("(working directory: "), "{out}");
        let command = if cfg!(windows) { "(Get-Location).ProviderPath" } else { "pwd -P" };
        let out = shell.call(json!({"command": command}), &ctx).await.unwrap();
        let (_, stdout) = out.split_once("--- stdout ---\n").unwrap();
        assert!(stdout.lines().next().unwrap().ends_with("subdir"), "{out}");

        // A new conversation starts in the session folder again.
        shell.reset();
        let out = shell.call(json!({"command": command}), &ctx).await.unwrap();
        assert!(!out.contains("(working directory: "), "{out}");
        let (_, stdout) = out.split_once("--- stdout ---\n").unwrap();
        assert!(!stdout.lines().next().unwrap().ends_with("subdir"), "{out}");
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

    #[test]
    fn the_agents_own_credentials_are_removed_from_every_command() {
        // Hooks, MCP servers and background commands are all built with `command_for`.
        let command = command_for("echo hi");
        let envs: Vec<_> = command.as_std().get_envs().collect();
        for name in HIDDEN_ENV {
            assert!(
                envs.iter().any(|(k, v)| k.eq_ignore_ascii_case(name) && v.is_none()),
                "{name} must be removed from the child's environment"
            );
        }
    }

    #[test]
    fn capture_keeps_small_output_exactly() {
        let mut c = Capture::default();
        c.push(b"hello ");
        c.push(b"world");
        assert_eq!(c.finish(), b"hello world");
        let mut c = Capture::default();
        let all: Vec<u8> = (0..KEEP_HEAD_BYTES + KEEP_TAIL_BYTES).map(|i| (i % 251) as u8).collect();
        for part in all.chunks(7000) {
            c.push(part);
        }
        assert_eq!(c.finish(), all, "output that fits is not touched");
    }

    #[test]
    fn capture_keeps_the_start_and_the_end_of_endless_output() {
        let mut c = Capture::default();
        let total: usize = 40 * 1024 * 1024;
        let mut sent = 0;
        c.push(b"START");
        sent += 5;
        let block = vec![b'x'; 8192];
        while sent < total {
            c.push(&block);
            sent += block.len();
            assert!(c.head.len() + c.tail.len() <= KEEP_HEAD_BYTES + 2 * KEEP_TAIL_BYTES + 8192, "memory stays bounded");
        }
        c.push(b"END");
        sent += 3;
        let out = c.finish();
        assert!(out.len() < KEEP_HEAD_BYTES + KEEP_TAIL_BYTES + 100, "{}", out.len());
        assert!(out.starts_with(b"START") && out.ends_with(b"END"));
        let text = String::from_utf8_lossy(&out);
        let omitted = sent - KEEP_HEAD_BYTES - KEEP_TAIL_BYTES;
        assert!(text.contains(&format!("[{omitted} bytes of output omitted]")), "expected {omitted} omitted");
    }

    #[tokio::test]
    async fn a_command_that_prints_endlessly_is_bounded_and_streamed_briefly() {
        let dir = tempfile::tempdir().unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ctx = ToolContext::new(dir.path()).with_progress("t1".into(), tx);
        // ~20 MB of output, ending with a marker.
        let cmd = if cfg!(windows) {
            "$s = 'x' * 1000000; 1..20 | ForEach-Object { $s }; Write-Output FINISHED"
        } else {
            "head -c 20000000 /dev/zero | tr '\\0' x; echo; echo FINISHED"
        };
        let out = Shell::default().call(json!({"command": cmd, "timeout_secs": 120}), &ctx).await.unwrap();
        assert!(out.starts_with("exit code: 0"), "{}", &out[..60.min(out.len())]);
        assert!(out.len() < 2 * (KEEP_HEAD_BYTES + KEEP_TAIL_BYTES), "{} bytes returned", out.len());
        assert!(out.contains("bytes of output omitted") && out.trim_end().ends_with("FINISHED"));

        let mut live = 0;
        let mut told = false;
        while let Ok(e) = rx.try_recv() {
            if let crate::event::AgentEvent::ToolOutputDelta { text, .. } = e {
                live += text.len();
                told |= text.contains("not shown live");
            }
        }
        assert!(live < LIVE_BYTES + 4096, "{live} bytes streamed");
        assert!(told, "the front-end is told that the rest is not shown");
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
