//! File walking shared by `glob` and `grep`.
//!
//! Uses the `ignore` crate (the walker behind ripgrep): respects `.gitignore`,
//! `.ignore` and skips hidden files such as `.git/`.

use std::path::{Path, PathBuf};

use ignore::WalkBuilder;

use crate::error::ToolError;
use crate::workspace::is_secret_path;

/// Every regular file under `root` that is not ignored. Files that probably
/// hold secrets (`.env`, keys) are skipped so a broad search never leaks them.
pub(crate) fn walk_files(root: &Path) -> impl Iterator<Item = PathBuf> {
    WalkBuilder::new(root)
        .require_git(false)
        .build()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_some_and(|t| t.is_file()))
        .map(ignore::DirEntry::into_path)
        .filter(|p| !is_secret_path(p))
}

/// `path` relative to `root` with `/` separators, for stable model-facing output.
pub(crate) fn display_relative(path: &Path, root: &Path) -> String {
    let rel = path.strip_prefix(root).unwrap_or(path);
    rel.to_string_lossy().replace('\\', "/")
}

/// Resolves the optional search root and checks that it exists.
pub(crate) fn search_root(ctx: &super::ToolContext, path: Option<&str>) -> Result<PathBuf, ToolError> {
    let root = match path {
        Some(p) if !p.trim().is_empty() => ctx.resolve(p),
        _ => ctx.cwd.clone(),
    };
    if !root.exists() {
        return Err(ToolError::Failed(format!(
            "search path `{}` does not exist",
            root.display()
        )));
    }
    Ok(root)
}

/// Runs CPU/disk-heavy work off the async runtime.
pub(crate) async fn blocking<T, F>(f: F) -> Result<T, ToolError>
where
    F: FnOnce() -> Result<T, ToolError> + Send + 'static,
    T: Send + 'static,
{
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|e| ToolError::Failed(format!("search task failed: {e}")))?
}
