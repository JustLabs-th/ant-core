//! Runs a command with less power than the program that started it.
//!
//! The shell tool starts commands the model wrote. This crate lets it start them inside a boundary the
//! operating system enforces, instead of relying on reading the command text (see `policy` in ant-core).
//!
//! On Windows there are two boundaries (`SandboxMode`):
//! - `Low`: the command runs at Low integrity. It cannot write to anything that is not labelled Low, which is
//!   everything of the person's except the folders prepared for it. It can still read the person's files and
//!   use the network, so it limits damage, not data leaving.
//! - `AppContainer`: the command runs in an AppContainer. It can touch only what was granted to it, has no
//!   network, and cannot read the person's other files. Programs installed under the person's own profile
//!   (cargo, python) are out of reach until their folders are listed as readable. PowerShell cannot make the
//!   workspace its working directory there (it cannot step through the folders above it, and giving the
//!   container an entry on those is slow and invasive), so a relative path in a PowerShell command is taken
//!   from the drive root; programs that use the process's own directory (git, cargo) are not affected.
//!
//! How it works: ant starts a small copy of itself (`--ant-sandbox`, see [`run_launcher_if_asked`]) with the
//! command's output pipes. The copy creates the restricted process with the same pipes, puts it in a job that
//! ends it if the copy dies, waits, and returns its exit code. So the caller reads output and kills the tree
//! exactly as for an ordinary command.
//!
//! [`prepare`] makes the folders a command may use reachable (a label for `Low`, an access entry for
//! `AppContainer`). It changes permissions on those folders, once per folder and mode, and remembers that it
//! did. Nothing is changed for `Off`. On other systems a sandbox is refused, never silently skipped.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

#[cfg(windows)]
mod windows;

/// The first argument of a program that was asked to start a sandboxed command instead of running normally.
pub const LAUNCHER_FLAG: &str = "--ant-sandbox";

const NOT_AVAILABLE: &str = "a sandbox is only available on Windows so far, so commands are not run here";

/// How much power a command keeps. Each mode is stricter than the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxMode {
    /// No boundary.
    #[default]
    Off,
    /// Low integrity: writes outside the prepared folders are refused.
    Low,
    /// AppContainer: only the prepared folders are reachable, and there is no network.
    #[serde(alias = "app-container")]
    AppContainer,
}

impl SandboxMode {
    /// `off`, `low` or `appcontainer`, in any case; empty means `off`.
    pub fn parse(text: &str) -> Option<Self> {
        match text.trim().to_ascii_lowercase().as_str() {
            "" | "off" => Some(Self::Off),
            "low" => Some(Self::Low),
            "appcontainer" | "app-container" => Some(Self::AppContainer),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Low => "low",
            Self::AppContainer => "appcontainer",
        }
    }

    /// The stricter of two modes: what the person chose and what the company requires.
    pub fn stricter(self, other: Self) -> Self {
        self.max(other)
    }
}

/// What a sandbox lets through.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SandboxConfig {
    pub mode: SandboxMode,
    /// Folders the command may change: the workspace and the extra folders.
    pub writable: Vec<PathBuf>,
    /// Folders it may read although they are outside the workspace (a toolchain). Only `AppContainer` needs
    /// them; `Low` can read anyway.
    pub readable: Vec<PathBuf>,
    /// A folder for the command's temporary files, which it may always change. Programs such as a linker write
    /// there, and the person's own temporary folder is outside the boundary. `TEMP` and `TMP` point to it, and
    /// npm's cache lives in it.
    pub temp: Option<PathBuf>,
}

impl SandboxConfig {
    pub fn is_on(&self) -> bool {
        self.mode != SandboxMode::Off
    }
}

/// The command that runs `program` with `args` in `cwd` inside the sandbox: this program again, started with
/// [`LAUNCHER_FLAG`]. Its output pipes are the ones of the command. Fails when the sandbox is not available
/// here; the caller must then refuse to run the command, not run it without a boundary.
pub fn launcher_command(config: &SandboxConfig, cwd: &Path, program: &str, args: &[String]) -> Result<Command, String> {
    if !cfg!(windows) {
        return Err(NOT_AVAILABLE.to_owned());
    }
    let exe = std::env::current_exe().map_err(|e| format!("cannot find this program to start the sandbox: {e}"))?;
    let mut command = Command::new(exe);
    command.arg(LAUNCHER_FLAG).arg(config.mode.as_str()).arg("--cwd").arg(cwd).arg("--").arg(program).args(args);
    if let Some(temp) = &config.temp {
        command.env("TEMP", temp).env("TMP", temp);
        // npm keeps its cache under the person's AppData, which the sandbox cannot write (EPERM).
        command.env("npm_config_cache", temp.join("npm-cache"));
    }
    Ok(command)
}

/// Call first in `main`. When this program was started as the launcher, runs the command and exits with its
/// exit code; otherwise returns at once and the program starts normally.
pub fn run_launcher_if_asked() {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) != Some(LAUNCHER_FLAG) {
        return;
    }
    std::process::exit(run_launcher(&args[2..]));
}

/// 125 when the sandbox could not be set up, as the exit code of `env` and `timeout` do: the command did not run.
const LAUNCH_FAILED: i32 = 125;

fn run_launcher(args: &[String]) -> i32 {
    let launch = match parse_launcher_args(args) {
        Ok(l) => l,
        Err(e) => {
            eprintln!("ant sandbox: {e}");
            return LAUNCH_FAILED;
        }
    };
    #[cfg(windows)]
    {
        windows::launch(launch.mode, &launch.cwd, &launch.program, &launch.args)
    }
    #[cfg(not(windows))]
    {
        let _ = launch;
        eprintln!("ant sandbox: {NOT_AVAILABLE}");
        LAUNCH_FAILED
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Launch {
    mode: SandboxMode,
    cwd: PathBuf,
    program: String,
    args: Vec<String>,
}

/// `<mode> --cwd <dir> -- <program> <args...>`
fn parse_launcher_args(args: &[String]) -> Result<Launch, String> {
    let [mode, flag, cwd, dashes, program, rest @ ..] = args else {
        return Err("expected: <mode> --cwd <dir> -- <program> [args...]".to_owned());
    };
    let mode = SandboxMode::parse(mode).filter(|m| *m != SandboxMode::Off).ok_or_else(|| format!("`{mode}` is not a sandbox mode"))?;
    if flag != "--cwd" || dashes != "--" {
        return Err("expected: <mode> --cwd <dir> -- <program> [args...]".to_owned());
    }
    Ok(Launch { mode, cwd: PathBuf::from(cwd), program: program.clone(), args: rest.to_vec() })
}

/// A Windows command line for `program` and `args`, quoted the way `CommandLineToArgvW` (and so PowerShell,
/// `git` and most programs) reads it back into the same arguments.
pub(crate) fn command_line(program: &str, args: &[String]) -> String {
    let mut out = String::new();
    for (i, arg) in std::iter::once(program).chain(args.iter().map(String::as_str)).enumerate() {
        if i > 0 {
            out.push(' ');
        }
        push_quoted(&mut out, arg);
    }
    out
}

fn push_quoted(out: &mut String, arg: &str) {
    if !arg.is_empty() && !arg.contains([' ', '\t', '\n', '\u{b}', '"']) {
        out.push_str(arg);
        return;
    }
    out.push('"');
    let mut backslashes = 0;
    for c in arg.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                // Backslashes before a quote are doubled, and the quote itself is escaped.
                out.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat_n('\\', backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    // Backslashes before the closing quote are doubled so they do not escape it.
    out.extend(std::iter::repeat_n('\\', backslashes * 2));
    out.push('"');
}

/// Which folders were already prepared, and for which mode, so it is done once.
#[derive(Debug, Default, Deserialize, Serialize)]
struct Prepared {
    done: BTreeSet<String>,
}

const STATE_FILE: &str = "sandbox-prepared.json";

/// Makes the folders in `config` usable by commands in its mode (see the crate docs). `state_dir` is where
/// it keeps its record, normally ant's own folder. Does nothing for `Off`. A folder that does not exist yet is
/// skipped, and prepared when it does.
pub fn prepare(config: &SandboxConfig, state_dir: &Path) -> Result<(), String> {
    if !config.is_on() {
        return Ok(());
    }
    if !cfg!(windows) {
        return Err(NOT_AVAILABLE.to_owned());
    }
    let state_path = state_dir.join(STATE_FILE);
    let mut prepared: Prepared = std::fs::read_to_string(&state_path).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default();
    let mut changed = false;
    if let Some(temp) = &config.temp {
        std::fs::create_dir_all(temp).map_err(|e| format!("cannot create {}: {e}", temp.display()))?;
    }
    let writable = config.writable.iter().chain(config.temp.iter()).map(|p| (p, Access::Write));
    let readable = config.readable.iter().map(|p| (p, Access::Read));
    for (dir, access) in writable.chain(readable) {
        if access == Access::Read && config.mode != SandboxMode::AppContainer {
            continue; // Low integrity can read without help.
        }
        if !dir.is_dir() {
            continue;
        }
        let key = format!("{}|{:?}|{}", config.mode.as_str(), access, dir.display());
        if prepared.done.contains(&key) {
            continue;
        }
        grant(config.mode, dir, access)?;
        prepared.done.insert(key);
        changed = true;
    }
    if changed {
        let text = serde_json::to_string_pretty(&prepared).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(state_dir).map_err(|e| format!("cannot create {}: {e}", state_dir.display()))?;
        std::fs::write(&state_path, text).map_err(|e| format!("cannot write {}: {e}", state_path.display()))?;
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Access {
    Write,
    Read,
}

#[cfg(windows)]
fn grant(mode: SandboxMode, dir: &Path, access: Access) -> Result<(), String> {
    use std::os::windows::process::CommandExt;
    let mut icacls = Command::new("icacls");
    icacls.arg(dir);
    match (mode, access) {
        (SandboxMode::Low, _) => {
            icacls.args(["/setintegritylevel", "(OI)(CI)Low"]);
        }
        (SandboxMode::AppContainer, access) => {
            let sid = windows::appcontainer_sid_string()?;
            let rights = if access == Access::Write { "F" } else { "RX" };
            icacls.arg("/grant").arg(format!("*{sid}:(OI)(CI){rights}"));
        }
        (SandboxMode::Off, _) => return Ok(()),
    }
    // `/T`: the files that are already there, not only new ones. `/C`: go on past a file that is in use.
    icacls.args(["/T", "/C", "/Q"]).creation_flags(0x0800_0000);
    let output = icacls.output().map_err(|e| format!("cannot run icacls: {e}"))?;
    // `/C` makes icacls go on but still report failure; a few locked files are not worth refusing for.
    let text = String::from_utf8_lossy(&output.stdout);
    let failed_everything = !output.status.success() && text.contains("Successfully processed 0 files");
    if failed_everything {
        return Err(format!("could not prepare {} for the sandbox: {}", dir.display(), text.trim()));
    }
    Ok(())
}

#[cfg(not(windows))]
fn grant(_: SandboxMode, _: &Path, _: Access) -> Result<(), String> {
    Err(NOT_AVAILABLE.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn modes_parse_and_the_stricter_wins() {
        assert_eq!(SandboxMode::parse("Low"), Some(SandboxMode::Low));
        assert_eq!(SandboxMode::parse(" AppContainer "), Some(SandboxMode::AppContainer));
        assert_eq!(SandboxMode::parse("app-container"), Some(SandboxMode::AppContainer));
        assert_eq!(SandboxMode::parse(""), Some(SandboxMode::Off));
        assert_eq!(SandboxMode::parse("strict"), None);
        assert_eq!(SandboxMode::Off.stricter(SandboxMode::Low), SandboxMode::Low);
        assert_eq!(SandboxMode::AppContainer.stricter(SandboxMode::Low), SandboxMode::AppContainer);
        assert_eq!(SandboxMode::Low.stricter(SandboxMode::Off), SandboxMode::Low);
        for m in [SandboxMode::Off, SandboxMode::Low, SandboxMode::AppContainer] {
            assert_eq!(SandboxMode::parse(m.as_str()), Some(m));
        }
    }

    #[test]
    fn modes_read_from_json() {
        let m: SandboxMode = serde_json::from_str("\"appcontainer\"").unwrap();
        assert_eq!(m, SandboxMode::AppContainer);
        assert!(serde_json::from_str::<SandboxMode>("\"strict\"").is_err());
    }

    #[test]
    fn launcher_arguments_round_trip() {
        let args = strings(&["low", "--cwd", r"C:\work space", "--", "powershell.exe", "-Command", "echo \"hi\""]);
        let launch = parse_launcher_args(&args).unwrap();
        assert_eq!(launch.mode, SandboxMode::Low);
        assert_eq!(launch.cwd, PathBuf::from(r"C:\work space"));
        assert_eq!(launch.program, "powershell.exe");
        assert_eq!(launch.args, strings(&["-Command", "echo \"hi\""]));
    }

    #[test]
    fn launcher_arguments_refuse_nonsense() {
        assert!(parse_launcher_args(&strings(&["low"])).is_err());
        assert!(parse_launcher_args(&strings(&["off", "--cwd", "x", "--", "p"])).is_err(), "off is not a sandbox");
        assert!(parse_launcher_args(&strings(&["strict", "--cwd", "x", "--", "p"])).is_err());
        assert!(parse_launcher_args(&strings(&["low", "--dir", "x", "--", "p"])).is_err());
    }

    #[test]
    fn a_command_line_quotes_like_windows_reads_it() {
        let line = |program: &str, args: &[&str]| command_line(program, &strings(args));
        assert_eq!(line("git", &["status", "--short"]), "git status --short");
        assert_eq!(line("git", &["commit", "-m", "two words"]), r#"git commit -m "two words""#);
        assert_eq!(line("p", &[""]), r#"p """#, "an empty argument stays one argument");
        assert_eq!(line("p", &[r#"say "hi""#]), r#"p "say \"hi\"""#);
        assert_eq!(line("p", &[r"C:\a b\"]), r#"p "C:\a b\\""#, "a trailing backslash must not escape the closing quote");
        assert_eq!(line("p", &[r#"a\"b"#]), r#"p "a\\\"b""#, "backslashes before a quote are doubled");
        assert_eq!(line("p", &["line1\nline2"]), "p \"line1\nline2\"");
        assert_eq!(line("p", &[r"C:\plain\path"]), r"p C:\plain\path");
    }

    #[test]
    fn nothing_is_prepared_or_written_when_off() {
        let dir = tempfile::tempdir().unwrap();
        let config = SandboxConfig { writable: vec![dir.path().to_path_buf()], ..SandboxConfig::default() };
        prepare(&config, &dir.path().join("state")).unwrap();
        assert!(!dir.path().join("state").exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_sandboxed_command_keeps_its_temporary_files_and_npm_cache_where_it_may_write() {
        let temp = PathBuf::from(r"C:\ant\sandbox-temp");
        let config = SandboxConfig { mode: SandboxMode::Low, temp: Some(temp.clone()), ..SandboxConfig::default() };
        let command = launcher_command(&config, Path::new(r"C:\work"), "powershell.exe", &[]).unwrap();
        let env: Vec<_> = command.get_envs().map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(PathBuf::from))).collect();
        for (key, want) in [("TEMP", temp.clone()), ("TMP", temp.clone()), ("npm_config_cache", temp.join("npm-cache"))] {
            assert!(env.contains(&(key.to_owned(), Some(want.clone()))), "{key}: {env:?}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn a_sandbox_is_refused_where_it_does_not_exist() {
        let config = SandboxConfig { mode: SandboxMode::Low, ..SandboxConfig::default() };
        assert!(launcher_command(&config, Path::new("/"), "bash", &[]).is_err());
        assert!(prepare(&config, Path::new("/tmp")).is_err());
    }
}
