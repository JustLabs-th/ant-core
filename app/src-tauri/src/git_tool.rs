//! Putting the bundled Git on the PATH when the PC has none. Where the bundled copy is, and what to
//! run for `git`, is in `ant_engine::git_tool`.

use std::path::PathBuf;

use ant_engine::git_tool::bundled_cmd_dir;

/// Whether a `git` on the PATH runs.
fn system_git() -> bool {
    let mut command = std::process::Command::new("git");
    command.arg("--version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    command.status().is_ok_and(|s| s.success())
}

/// When the PC has no Git of its own, puts the bundled one at the end of PATH, so the commands
/// ant runs (which inherit the app's environment) find `git` too. A Git the PC already has wins.
pub fn add_bundled_to_path() {
    let Some(dir) = bundled_cmd_dir() else { return };
    if system_git() {
        return;
    }
    let mut paths: Vec<PathBuf> = std::env::var_os("PATH").map(|p| std::env::split_paths(&p).collect()).unwrap_or_default();
    paths.push(dir);
    if let Ok(joined) = std::env::join_paths(paths) {
        // SAFETY: called first thing in main, before any other thread exists.
        unsafe { std::env::set_var("PATH", joined) };
    }
}
