//! Where the app keeps its files: the person's home folder, and Ant's folder in it (`~/.ant`, or `ANT_HOME`).

use std::path::PathBuf;

/// The person's home folder.
pub fn user_home() -> Result<PathBuf, String> {
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .ok_or_else(|| "could not find the home folder; set ANT_HOME to choose where Ant Code keeps its files".to_owned())
}

/// Ant's own folder: `ANT_HOME` when set, else `~/.ant`.
pub fn ant_home() -> Result<PathBuf, String> {
    if let Some(dir) = std::env::var_os("ANT_HOME").filter(|dir| !dir.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    Ok(user_home()?.join(".ant"))
}
