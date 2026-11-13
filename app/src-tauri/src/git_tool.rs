//! The Git that Liam uses. Company PCs usually have none, and the people using Liam are not expected to install
//! one, so the installer carries MinGit (Git for Windows' minimal build) next to the app. A development build,
//! or a PC that already has Git, falls back to whatever `git` is on the PATH.

use std::path::PathBuf;

/// The folder holding `git.exe` inside the bundled copy, when this install has one.
pub fn bundled_cmd_dir() -> Option<PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.join("git").join("cmd");
    dir.join(if cfg!(windows) { "git.exe" } else { "git" }).is_file().then_some(dir)
}

/// What to run for `git`.
pub fn exe() -> PathBuf {
    bundled_cmd_dir()
        .map(|dir| dir.join(if cfg!(windows) { "git.exe" } else { "git" }))
        .unwrap_or_else(|| PathBuf::from("git"))
}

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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_git_on_the_path_without_a_bundled_copy() {
        // The test binary has no `git` folder beside it.
        assert_eq!(exe(), PathBuf::from("git"));
    }
}
