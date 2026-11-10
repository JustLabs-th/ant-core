//! Where Ant Code keeps its files: `ANT_HOME`, or `~/.ant`.

use std::path::PathBuf;

use anyhow::{Context, Result};

pub fn ant_home() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("ANT_HOME").filter(|d| !d.is_empty()) {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|d| !d.is_empty())
        .context("neither USERPROFILE nor HOME is set; set ANT_HOME to choose where Ant Code keeps its files")?;
    Ok(PathBuf::from(home).join(".ant"))
}
