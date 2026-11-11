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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_to_git_on_the_path_without_a_bundled_copy() {
        // The test binary has no `git` folder beside it.
        assert_eq!(exe(), PathBuf::from("git"));
    }
}
