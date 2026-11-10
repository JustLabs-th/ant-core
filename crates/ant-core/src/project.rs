//! Project instruction files (`ANT.md`), added to the system prompt.
//!
//! Loaded in order: the user-level file (e.g. `~/.ant/ANT.md`), then every
//! `ANT.md` from the filesystem root down to the working directory, so the
//! most specific instructions come last.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use tracing::{debug, warn};

pub const PROJECT_FILE: &str = "ANT.md";
const MAX_FILE_CHARS: usize = 40_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextFile {
    pub path: PathBuf,
    pub content: String,
    pub truncated: bool,
}

pub fn load_context_files(cwd: &Path, user_file: Option<&Path>) -> Vec<ContextFile> {
    let mut paths: Vec<PathBuf> = user_file.map(Path::to_path_buf).into_iter().collect();
    let mut ancestors: Vec<PathBuf> = cwd.ancestors().map(|d| d.join(PROJECT_FILE)).collect();
    ancestors.reverse();
    for p in ancestors {
        if !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths.iter().filter_map(|p| read_one(p)).collect()
}

fn read_one(path: &Path) -> Option<ContextFile> {
    match std::fs::read_to_string(path) {
        Ok(text) if text.trim().is_empty() => None,
        Ok(mut content) => {
            let truncated = match content.char_indices().nth(MAX_FILE_CHARS) {
                Some((i, _)) => {
                    content.truncate(i);
                    warn!(path = %path.display(), max_chars = MAX_FILE_CHARS, "instruction file truncated");
                    true
                }
                None => false,
            };
            debug!(path = %path.display(), chars = content.chars().count(), "loaded instruction file");
            Some(ContextFile {
                path: path.to_path_buf(),
                content,
                truncated,
            })
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => {
            warn!(path = %path.display(), error = %e, "could not read instruction file");
            None
        }
    }
}

/// Renders files as a system-prompt section. Empty input gives an empty string.
pub fn render_context(files: &[ContextFile]) -> String {
    if files.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\n\n# Project instructions\n\
         The user wrote these instructions in ANT.md files. Follow them; later files are more \
         specific and take precedence.\n",
    );
    for f in files {
        let _ = write!(out, "\n## {}\n\n{}\n", f.path.display(), f.content.trim_end());
        if f.truncated {
            out.push_str("\n(file truncated)\n");
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loads_user_then_outer_then_inner() {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("a/b");
        std::fs::create_dir_all(&inner).unwrap();
        std::fs::write(dir.path().join("ANT.md"), "outer").unwrap();
        std::fs::write(inner.join("ANT.md"), "inner").unwrap();
        std::fs::write(dir.path().join("a/ANT.md"), "   ").unwrap(); // blank: skipped
        let user = dir.path().join("user.md");
        std::fs::write(&user, "user").unwrap();

        let files = load_context_files(&inner, Some(&user));
        let contents: Vec<_> = files.iter().map(|f| f.content.as_str()).collect();
        assert_eq!(contents, ["user", "outer", "inner"]);

        let rendered = render_context(&files);
        assert!(rendered.contains("# Project instructions"));
        assert!(rendered.find("outer").unwrap() < rendered.find("inner").unwrap());
    }

    #[test]
    fn no_files_renders_nothing() {
        assert_eq!(render_context(&[]), "");
    }
}
