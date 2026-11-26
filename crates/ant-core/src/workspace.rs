//! The workspace boundary: which paths are "inside the project".
//!
//! Paths are compared after resolving symlinks and `..` the way the OS will,
//! so `src/../../secret` or a symlink pointing out of the project is
//! correctly seen as outside.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Workspace {
    /// Canonical root (on Windows this carries the `\\?\` prefix).
    root: PathBuf,
}

impl Workspace {
    pub fn new(root: &Path) -> Self {
        Self {
            root: real_path(root),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the resolved `real` path lies in the workspace.
    pub fn contains(&self, real: &Path) -> bool {
        real.starts_with(&self.root)
    }

    /// `real` relative to the root with `/` separators, if inside.
    pub fn relative(&self, real: &Path) -> Option<String> {
        real.strip_prefix(&self.root)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
    }
}

/// Resolves `path` like the OS will when it is opened: the longest existing
/// prefix is canonicalized (following symlinks), and the not-yet-existing
/// remainder is applied lexically (it cannot contain symlinks).
pub fn real_path(path: &Path) -> PathBuf {
    let mut existing = path.to_path_buf();
    let mut tail: Vec<OsString> = Vec::new();
    loop {
        if let Ok(canon) = existing.canonicalize() {
            let mut out = canon;
            for part in tail.iter().rev() {
                match Path::new(part).components().next() {
                    Some(Component::ParentDir) => {
                        out.pop();
                    }
                    Some(Component::CurDir) | None => {}
                    _ => out.push(part),
                }
            }
            return out;
        }
        let Some(name) = existing.components().next_back().map(|c| c.as_os_str().to_owned()) else {
            return path.to_path_buf();
        };
        if !existing.pop() {
            return path.to_path_buf();
        }
        tail.push(name);
    }
}

/// A path for messages: no `\\?\` prefix.
pub fn display_path(path: &Path) -> String {
    let s = path.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_owned()
}

/// Same as [`display_path`] with `/` separators, for glob matching.
pub(crate) fn slash_path(path: &Path) -> String {
    display_path(path).replace('\\', "/")
}

const SECRET_NAMES: &[&str] = &[
    ".env",
    ".netrc",
    ".npmrc",
    ".pypirc",
    ".git-credentials",
    "credentials",
    "id_rsa",
    "id_dsa",
    "id_ecdsa",
    "id_ed25519",
];
const SECRET_EXTENSIONS: &[&str] = &["pem", "key", "p12", "pfx", "jks", "keystore"];
const SECRET_DIRS: &[&str] = &[".ssh", ".gnupg", ".aws", ".azure", ".kube"];
const SAFE_ENV_SUFFIXES: &[&str] = &["example", "sample", "template", "dist"];

/// ant's own folder: `ANT_HOME`, else `.ant` in the user's home. It holds
/// `settings.json` (API keys), remembered approvals and sign-in details.
pub fn ant_home() -> Option<PathBuf> {
    if let Some(dir) = std::env::var_os("ANT_HOME").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .filter(|h| !h.is_empty())
        .map(|h| PathBuf::from(h).join(".ant"))
}

/// Files in ant's own folder that hold credentials or decide what the agent
/// may do. A project's `.ant/settings.json` is not one of them: it cannot hold keys.
pub(crate) const ANT_CREDENTIAL_FILES: &[&str] = &["settings.json", "grants.json", "trusted.json", "company.json"];

/// Whether `path` is one of ant's credential files inside `home`.
pub(crate) fn is_ant_credential_file(path: &Path, home: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else {
        return false;
    };
    if !ANT_CREDENTIAL_FILES.contains(&name.as_str()) {
        return false;
    }
    let Some(parent) = path.parent() else { return false };
    let (parent, home) = (display_path(&real_path(parent)), display_path(&real_path(home)));
    if cfg!(windows) { parent.eq_ignore_ascii_case(&home) } else { parent == home }
}

/// Files under `/proc` that give away what a process holds. `environ` is the
/// environment ant itself was started with, where `ANTHROPIC_API_KEY` sits when
/// it came from the shell: `HIDDEN_ENV` takes it out of the commands ant
/// starts, but not out of this process, which is what `read_file` runs in.
/// `cmdline` can carry passwords given as arguments; `mem` and `kcore` are memory.
pub(crate) const PROC_SECRET_FILES: &[&str] = &["environ", "cmdline", "mem", "kcore"];

fn is_proc_secret(path: &Path) -> bool {
    let mut parts = path.components();
    let under_proc = parts.next() == Some(Component::RootDir)
        && matches!(parts.next(), Some(Component::Normal(s)) if s.eq_ignore_ascii_case("proc"));
    under_proc
        && path
            .file_name()
            .is_some_and(|n| PROC_SECRET_FILES.contains(&n.to_string_lossy().to_ascii_lowercase().as_str()))
}

/// Whether a file probably holds secrets (keys, tokens, `.env`), including
/// ant's own settings and remembered approvals and what `/proc` shows of a process.
pub fn is_secret_path(path: &Path) -> bool {
    if is_proc_secret(path) {
        return true;
    }
    let in_secret_dir = path.components().any(|c| {
        let s = c.as_os_str().to_string_lossy().to_ascii_lowercase();
        SECRET_DIRS.contains(&s.as_str())
    });
    if in_secret_dir {
        return true;
    }
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_ascii_lowercase()) else {
        return false;
    };
    if SECRET_NAMES.contains(&name.as_str()) || ant_home().is_some_and(|home| is_ant_credential_file(path, &home)) {
        return true;
    }
    if let Some(rest) = name.strip_prefix(".env.") {
        return !SAFE_ENV_SUFFIXES.contains(&rest);
    }
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .is_some_and(|e| SECRET_EXTENSIONS.contains(&e.as_str()))
}

/// Whether writing here could break the repository itself.
pub fn is_protected_for_write(path: &Path) -> bool {
    path.components().any(|c| c.as_os_str() == ".git")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_proc_shows_of_a_process_is_secret() {
        for p in [
            "/proc/self/environ",
            "/proc/1234/environ",
            "/proc/self/task/77/environ",
            "/proc/self/cmdline",
            "/proc/self/mem",
            "/proc/kcore",
            "/PROC/self/ENVIRON",
        ] {
            assert!(is_secret_path(Path::new(p)), "{p}");
        }
        for p in ["/proc/cpuinfo", "/proc/self/status", "/proc/meminfo", "/home/u/proc/x/environ", "proc/self/environ", "/proc"] {
            assert!(!is_secret_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn ants_own_credential_files_are_secret_but_a_projects_are_not() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join(".ant");
        std::fs::create_dir_all(home.join("skills")).unwrap();
        for name in ["settings.json", "grants.json", "trusted.json", "company.json", "Settings.JSON"] {
            assert!(is_ant_credential_file(&home.join(name), &home), "{name}");
        }
        // A path spelled differently still resolves to the same folder.
        assert!(is_ant_credential_file(&home.join("skills").join("..").join("settings.json"), &home));
        assert!(!is_ant_credential_file(&home.join("skills").join("settings.json"), &home), "another folder");
        assert!(!is_ant_credential_file(&home.join("ANT.md"), &home));
        assert!(!is_ant_credential_file(&home.join("sessions.json"), &home));
        // A project's own `.ant/settings.json` cannot hold keys and stays readable.
        let project = dir.path().join("repo").join(".ant");
        std::fs::create_dir_all(&project).unwrap();
        assert!(!is_ant_credential_file(&project.join("settings.json"), &home));
    }

    #[test]
    fn dotdot_escape_is_outside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        std::fs::create_dir_all(root.join("src")).unwrap();
        let ws = Workspace::new(&root);

        assert!(ws.contains(&real_path(&root.join("src/new.rs"))));
        assert!(ws.contains(&real_path(&root.join("src/../new/deep/x.rs"))));
        assert!(!ws.contains(&real_path(&root.join("src/../../evil.txt"))));
        assert!(!ws.contains(&real_path(&root.join("missing/../../evil.txt"))));
        assert_eq!(ws.relative(&real_path(&root.join("src/a.rs"))).as_deref(), Some("src/a.rs"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_out_of_workspace_is_outside() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("proj");
        let outside = dir.path().join("outside");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        let ws = Workspace::new(&root);
        assert!(!ws.contains(&real_path(&root.join("link/x.txt"))));
    }

    #[test]
    fn secret_paths() {
        for p in [".env", ".env.local", "a/.ssh/config", "certs/server.PEM", "id_ed25519"] {
            assert!(is_secret_path(Path::new(p)), "{p}");
        }
        for p in [".env.example", "src/env.rs", "id_ed25519.pub", "keys.rs"] {
            assert!(!is_secret_path(Path::new(p)), "{p}");
        }
    }

    #[test]
    fn display_strips_verbatim_prefix() {
        assert_eq!(display_path(Path::new(r"\\?\C:\x")), r"C:\x");
    }
}
