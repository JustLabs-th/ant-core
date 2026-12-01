//! A scratch folder per session (`~/.ant/scratch/<session id>/`) for one-off
//! scripts, dumps and queries, so they stay out of the project: no clutter, no
//! accidental commits, nothing picked up by its build or linters. The agent may
//! read and write there without asking; folders unused for a week are deleted.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// Folders not touched for this long are removed by [`clean_old`].
pub const KEEP_FOR: Duration = Duration::from_secs(7 * 24 * 60 * 60);

/// The session's scratch folder under `root`, created if missing.
pub fn dir_for(root: &Path, session_id: &str) -> std::io::Result<PathBuf> {
    let dir = root.join(session_id);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// What the model is told about it.
pub fn render(dir: &Path) -> String {
    format!(
        "\n\n# Scratch folder\n\
         Put one-off files there, not in the project: scripts that dump or inspect data, test \
         queries, probes, temporary output. Folder: `{}`. It is yours: reading and writing there \
         needs no permission, and it is deleted after a week. Use the full path. Scripts there can \
         only use what is installed globally: Node and Python look for imports next to the script, \
         so a script that imports the project's packages (node_modules, its venv) or its own code \
         will not run from scratch. Put such a script in the project with `.tmp` in its name \
         (e.g. `inspect.tmp.ts`), run it there, and delete it when you are done. Save deliverables \
         where the user requested, or in the project if no destination was given.\n",
        crate::workspace::display_path(dir)
    )
}

/// Deletes scratch folders under `root` not modified for [`KEEP_FOR`].
/// Returns how many were removed. Errors are skipped: this is housekeeping.
pub fn clean_old(root: &Path) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    let now = SystemTime::now();
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age > KEEP_FOR);
        if path.is_dir() && old && std::fs::remove_dir_all(&path).is_ok() {
            removed += 1;
        }
    }
    if removed > 0 {
        tracing::info!(removed, "deleted old scratch folders");
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn makes_per_session_folders_and_keeps_recent_ones() {
        let root = tempfile::tempdir().unwrap();
        let dir = dir_for(root.path(), "123-abcd").unwrap();
        assert!(dir.is_dir() && dir.ends_with("123-abcd"));
        assert_eq!(clean_old(root.path()), 0, "a new folder stays");
        let text = render(&dir);
        assert!(text.contains("123-abcd"));
        assert!(text.contains("node_modules") && text.contains(".tmp"), "says where scripts needing project packages go");
    }
}
