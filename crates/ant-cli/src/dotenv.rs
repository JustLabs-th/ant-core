//! Loads `.env` files before argument parsing, so `ANTHROPIC_API_KEY`,
//! `ANT_MODEL` and friends can live in a file instead of the shell.
//!
//! Precedence (highest first): real environment variables, `./.env`, then
//! `~/.ant/.env`. Existing variables are never overwritten.

use std::path::PathBuf;

/// What happened while loading, reported once logging is up. Values are
/// never recorded, only file paths.
#[derive(Debug, Default)]
pub struct DotenvReport {
    pub loaded: Vec<PathBuf>,
    pub errors: Vec<(PathBuf, String)>,
}

pub fn load() -> DotenvReport {
    let mut report = DotenvReport::default();
    let mut candidates = vec![PathBuf::from(".env")];
    if let Ok(home) = crate::paths::ant_home() {
        candidates.push(home.join(".env"));
    }
    for path in candidates {
        if !path.is_file() {
            continue;
        }
        match dotenvy::from_path(&path) {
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
    }

    /// Warnings worth showing in the terminal.
    pub fn print_errors(&self) {
        for (path, error) in &self.errors {
            eprintln!("warning: could not load {}: {error}", path.display());
        }
    }
}
