//! Loads `.env` files before argument parsing, so `ANTHROPIC_API_KEY`,
//! `ANT_MODEL` and friends can live in a file instead of the shell.
//!
//! Precedence (highest first): `./.env`, `~/.ant/.env`, then the shell.
//! Files win so a stray shell variable (say an `ANTHROPIC_BASE_URL` left by
//! another tool) can't send this project's key to the wrong server. When a
//! file replaces a different shell value, the variable *name* is reported.

use std::path::PathBuf;

/// What happened while loading, reported once logging is up. Values are
/// never recorded, only file paths and variable names.
#[derive(Debug, Default)]
pub struct DotenvReport {
    pub loaded: Vec<PathBuf>,
    pub errors: Vec<(PathBuf, String)>,
    /// Shell variables replaced by a different value from a file.
    pub overridden: Vec<(String, PathBuf)>,
}

pub fn load() -> DotenvReport {
    let mut report = DotenvReport::default();
    // Lowest precedence first: later files override earlier ones.
    let mut candidates = Vec::new();
    if let Ok(home) = crate::paths::ant_home() {
        candidates.push(home.join(".env"));
    }
    candidates.push(PathBuf::from(".env"));

    let shell: std::collections::HashMap<String, String> = std::env::vars().collect();
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        // Read first to find what would change, then apply.
        match dotenvy::from_path_iter(&path).and_then(|it| it.collect::<Result<Vec<_>, _>>()) {
            Ok(pairs) => {
                for (key, value) in pairs {
                    if shell.get(&key).is_some_and(|v| *v != value) {
                        report.overridden.retain(|(k, _)| *k != key);
                        report.overridden.push((key, path.clone()));
                    }
                }
            }
            Err(e) => {
                report.errors.push((path, e.to_string()));
                continue;
            }
        }
        match dotenvy::from_path_override(&path) {
            Ok(()) => report.loaded.push(path),
            Err(e) => report.errors.push((path, e.to_string())),
        }
    }
    report
}

impl DotenvReport {
    pub fn log(&self) {
        for path in &self.loaded {
            tracing::info!(path = %path.display(), "loaded .env file");
        }
        for (path, error) in &self.errors {
            tracing::warn!(path = %path.display(), %error, "could not load .env file");
        }
        for (key, path) in &self.overridden {
            tracing::info!(key, path = %path.display(), ".env replaced a shell variable");
        }
    }

    /// Notices worth showing in the terminal.
    pub fn print_errors(&self) {
        for (path, error) in &self.errors {
            eprintln!("warning: could not load {}: {error}", path.display());
        }
        for (key, path) in &self.overridden {
            eprintln!("note: {key} from {} replaces the value set in your shell", path.display());
        }
    }
}
