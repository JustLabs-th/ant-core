//! Remembers "always allow" answers between sessions.
//!
//! Answering "always" normally lasts for one conversation. With this store
//! the answer is kept in `~/.ant/grants.json`, per project folder, so the
//! same question is not asked again next time. Turning the setting
//! `remember_approvals` off stops both reading and writing it.
//!
//! A missing or unreadable file only means "nothing remembered": ant asks
//! again, which is the safe direction. Secrets, writes outside the workspace
//! and destructive commands are never offered "always", so they never end up
//! here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::policy::{Grant, command_grant_is_too_broad};
use crate::workspace::{display_path, real_path};

#[derive(Debug, Default, Serialize, Deserialize)]
struct Data {
    /// Workspace key (see [`workspace_key`]) → what was allowed there.
    #[serde(default)]
    workspaces: BTreeMap<String, Vec<Grant>>,
}

/// The remembered answers of one workspace, as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct StoredGrants {
    pub workspace: String,
    pub grants: Vec<Grant>,
}

/// The same folder always gets the same key, however it was spelled.
pub fn workspace_key(root: &Path) -> String {
    let key = display_path(&real_path(root));
    if cfg!(windows) { key.to_lowercase() } else { key }
}

#[derive(Debug, Clone)]
pub struct GrantStore {
    path: PathBuf,
}

impl GrantStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// The store in ant's home folder (`~/.ant/grants.json`).
    pub fn in_home(home: &Path) -> Self {
        Self::new(home.join("grants.json"))
    }

    /// The file's contents, without command answers that cover too much.
    ///
    /// Older versions saved `python *` for `python x.py` and `git *` for
    /// `git -C x status`, which allow far more than was approved. They are
    /// removed here, and from the file, so the user is asked again and the
    /// settings list does not show approvals that no longer apply.
    fn read(&self) -> Data {
        let mut data = self.read_file();
        let mut dropped = Vec::new();
        for (workspace, list) in &mut data.workspaces {
            list.retain(|g| {
                let broad = matches!(g, Grant::Command(p) if command_grant_is_too_broad(p));
                if broad {
                    dropped.push(format!("{workspace}: {}", g.describe()));
                }
                !broad
            });
        }
        if !dropped.is_empty() {
            data.workspaces.retain(|_, list| !list.is_empty());
            tracing::warn!(removed = ?dropped, "dropped remembered approvals that were too broad; they will be asked again");
            if let Err(e) = self.write(&data) {
                tracing::warn!(error = %e, "could not update the remembered approvals file");
            }
        }
        data
    }

    fn read_file(&self) -> Data {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => serde_json::from_str(text.trim_start_matches('\u{feff}')).unwrap_or_else(|e| {
                tracing::warn!(path = %self.path.display(), error = %e, "remembered approvals are unreadable; ignoring them");
                Data::default()
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Data::default(),
            Err(e) => {
                tracing::warn!(path = %self.path.display(), error = %e, "could not read remembered approvals");
                Data::default()
            }
        }
    }

    fn write(&self, data: &Data) -> std::io::Result<()> {
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = serde_json::to_string_pretty(data).map_err(std::io::Error::other)?;
        let tmp = self.path.with_extension("json.tmp");
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, &self.path)
    }

    /// What was allowed for this workspace before.
    pub fn load(&self, root: &Path) -> Vec<Grant> {
        self.read().workspaces.remove(&workspace_key(root)).unwrap_or_default()
    }

    /// Remembers one more answer for this workspace.
    pub fn add(&self, root: &Path, grant: Grant) -> std::io::Result<()> {
        let mut data = self.read();
        let list = data.workspaces.entry(workspace_key(root)).or_default();
        if list.contains(&grant) {
            return Ok(());
        }
        list.push(grant);
        self.write(&data)
    }

    /// Everything remembered, workspace by workspace.
    pub fn all(&self) -> Vec<StoredGrants> {
        self.read()
            .workspaces
            .into_iter()
            .filter(|(_, g)| !g.is_empty())
            .map(|(workspace, grants)| StoredGrants { workspace, grants })
            .collect()
    }

    /// Forgets one answer. `workspace` is a key from [`StoredGrants`].
    pub fn remove(&self, workspace: &str, grant: &Grant) -> std::io::Result<()> {
        let mut data = self.read();
        if let Some(list) = data.workspaces.get_mut(workspace) {
            list.retain(|g| g != grant);
            if list.is_empty() {
                data.workspaces.remove(workspace);
            }
        }
        self.write(&data)
    }

    /// Forgets everything.
    pub fn clear(&self) -> std::io::Result<()> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_are_kept_per_workspace_and_can_be_forgotten() {
        let dir = tempfile::tempdir().unwrap();
        let store = GrantStore::in_home(dir.path());
        let (a, b) = (dir.path().join("a"), dir.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        assert!(store.load(&a).is_empty());
        store.add(&a, Grant::WriteInWorkspace).unwrap();
        store.add(&a, Grant::Command("cargo build *".into())).unwrap();
        store.add(&a, Grant::WriteInWorkspace).unwrap();
        assert_eq!(store.load(&a), [Grant::WriteInWorkspace, Grant::Command("cargo build *".into())]);
        assert!(store.load(&b).is_empty(), "another folder is a separate answer");

        let all = store.all();
        assert_eq!(all.len(), 1);
        store.remove(&all[0].workspace, &Grant::WriteInWorkspace).unwrap();
        assert_eq!(store.load(&a), [Grant::Command("cargo build *".into())]);

        store.clear().unwrap();
        assert!(store.all().is_empty());
        store.clear().unwrap();
    }

    #[test]
    fn every_kind_of_grant_survives_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = GrantStore::in_home(dir.path());
        let root = dir.path().join("p");
        std::fs::create_dir_all(&root).unwrap();
        let grants = [
            Grant::WriteInWorkspace,
            Grant::ReadUnder(dir.path().join("docs")),
            Grant::Command("git status *".into()),
            Grant::Domain("docs.rs".into()),
            Grant::McpTool("mcp__files__read".into()),
        ];
        for g in &grants {
            store.add(&root, g.clone()).unwrap();
        }
        assert_eq!(store.load(&root), grants);
    }

    #[test]
    fn answers_that_cover_too_much_are_dropped_and_removed_from_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = GrantStore::in_home(dir.path());
        let root = dir.path().join("p");
        std::fs::create_dir_all(&root).unwrap();
        let key = workspace_key(&root);
        let keep = [
            Grant::WriteInWorkspace,
            Grant::Command("cargo build *".into()),
            Grant::Command("git status *".into()),
            Grant::Command("python build.py".into()),
            Grant::Command("git -C x status".into()),
            Grant::Command("ls *".into()),
        ];
        let drop = [
            Grant::Command("python *".into()),
            Grant::Command("python3 *".into()),
            Grant::Command("bash -c *".into()),
            Grant::Command("npx *".into()),
            Grant::Command("git *".into()),
            Grant::Command("cargo *".into()),
            Grant::Command("*".into()),
        ];
        // What an older version wrote, in the file's own format.
        let mut all: Vec<&Grant> = keep.iter().collect();
        all.extend(drop.iter());
        let json = serde_json::json!({ "workspaces": { key.clone(): all } });
        std::fs::write(dir.path().join("grants.json"), json.to_string()).unwrap();

        assert_eq!(store.load(&root), keep);
        let on_disk = std::fs::read_to_string(dir.path().join("grants.json")).unwrap();
        assert!(!on_disk.contains("python *") && !on_disk.contains("\"git *\""), "{on_disk}");
        assert_eq!(store.all()[0].grants, keep);
    }

    #[test]
    fn a_workspace_with_only_broad_answers_disappears() {
        let dir = tempfile::tempdir().unwrap();
        let store = GrantStore::in_home(dir.path());
        let root = dir.path().join("p");
        std::fs::create_dir_all(&root).unwrap();
        store.add(&root, Grant::Command("python *".into())).unwrap();
        assert!(store.load(&root).is_empty());
        assert!(store.all().is_empty());
    }

    #[test]
    fn a_broken_file_means_nothing_is_remembered() {
        let dir = tempfile::tempdir().unwrap();
        let store = GrantStore::in_home(dir.path());
        std::fs::write(dir.path().join("grants.json"), "{ not json").unwrap();
        assert!(store.load(dir.path()).is_empty());
        store.add(dir.path(), Grant::WriteInWorkspace).unwrap();
        assert_eq!(store.load(dir.path()), [Grant::WriteInWorkspace]);
    }
}
