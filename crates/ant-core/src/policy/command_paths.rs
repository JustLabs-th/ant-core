//! Which places a shell command names, for the question "does it reach outside the folders?".
//!
//! This reads the command's text. It sees an absolute path, the home folder, or a climb out with `..`; it does
//! not see a path built some other way (`cd ..; ...`, a variable). It is a guard against slips, not a sandbox.

use std::path::{Path, PathBuf};

use super::split_command;

/// A place a command names: the text as written, and the path it stands for.
pub(super) struct NamedPath {
    pub token: String,
    pub path: PathBuf,
}

/// The places named by the arguments of each piece of `cmd` (a chain is split into its pieces). The program
/// being run is not an argument. Relative paths are taken from `root`, where commands run.
pub(super) fn named_by(cmd: &str, root: &Path) -> Vec<NamedPath> {
    let mut out = Vec::new();
    for piece in split_command(cmd) {
        for word in words(&piece).iter().skip(1) {
            // `--file=/etc/hosts` names `/etc/hosts`; the word itself is checked too.
            for part in std::iter::once(word.as_str()).chain(word.split_once('=').map(|(_, value)| value)) {
                let token = part.trim_matches(['"', '\'', '(', ')', ';', ',', '`']);
                if let Some(path) = word_path(token, root) {
                    out.push(NamedPath { token: token.to_owned(), path });
                }
            }
        }
    }
    out
}

/// The words of one piece of a command, with quotes removed: `"C:\Program Files\x"` is one word, not two. A quote
/// left open runs to the end of the piece; that happens when the command was split on an operator inside quotes
/// (`$env:Path = "C:\x;" + $env:Path` splits at the `;`).
fn words(piece: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut word = String::new();
    let mut quote = None;
    for c in piece.chars() {
        match (quote, c) {
            (Some(q), c) if c == q => quote = None,
            (Some(_), c) => word.push(c),
            (None, '"' | '\'') => quote = Some(c),
            (None, c) if c.is_whitespace() => {
                if !word.is_empty() {
                    out.push(std::mem::take(&mut word));
                }
            }
            (None, c) => word.push(c),
        }
    }
    if !word.is_empty() {
        out.push(word);
    }
    out
}

/// The path a word of a command names, when it looks like one that could lead outside the workspace: a Windows
/// drive or UNC path, a Unix absolute path (a lone `/c` or `/s` is a flag), the home folder, or a relative path
/// that climbs with `..`. `None` for everything else, including `/dev/null` and URLs.
fn word_path(word: &str, root: &Path) -> Option<PathBuf> {
    if word.is_empty() || word.contains("://") {
        return None;
    }
    let lower = word.to_ascii_lowercase();
    if matches!(lower.as_str(), "/dev/null" | "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/tty") {
        return None;
    }
    let bytes = word.as_bytes();
    let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
    if drive || word.starts_with("\\\\") {
        return Some(PathBuf::from(word));
    }
    const HOME: &[&str] = &["~", "$home", "${home}", "%userprofile%", "$env:userprofile", "$env:appdata", "$env:localappdata", "$env:temp"];
    if HOME.iter().any(|h| lower == *h || lower.strip_prefix(h).is_some_and(|r| r.starts_with(['/', '\\']))) {
        // Where it leads depends on the person's machine: it is outside the project folder either way.
        return Some(PathBuf::from("/~outside-the-workspace"));
    }
    if let Some(rest) = word.strip_prefix('/') {
        const ROOTS: &[&str] = &["etc", "tmp", "usr", "var", "home", "root", "opt", "mnt", "proc", "sys", "bin", "lib", "srv", "boot"];
        let first = rest.split('/').next().unwrap_or("");
        if (rest.contains('/') && !first.is_empty()) || ROOTS.contains(&first) {
            return Some(PathBuf::from(word));
        }
        return None;
    }
    let climbs = word.split(['/', '\\']).any(|seg| seg == "..");
    climbs.then(|| root.join(word))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tokens(cmd: &str) -> Vec<String> {
        named_by(cmd, Path::new("/work")).into_iter().map(|n| n.token).collect()
    }

    #[test]
    fn names_the_places_that_could_lead_outside() {
        assert_eq!(tokens("cat /etc/hosts"), ["/etc/hosts"]);
        assert_eq!(tokens(r"type C:\Windows\win.ini"), [r"C:\Windows\win.ini"]);
        assert_eq!(tokens(r"copy x \\server\share\y"), [r"\\server\share\y"]);
        assert_eq!(tokens("cat ~/notes.txt"), ["~/notes.txt"]);
        assert_eq!(tokens("cat $HOME/x"), ["$HOME/x"]);
        assert_eq!(tokens("cat ../secret.txt"), ["../secret.txt"]);
        assert_eq!(tokens("cat --file=/etc/hosts"), ["/etc/hosts"]);
        assert_eq!(tokens("cat \"/etc/hosts\""), ["/etc/hosts"], "quotes are not part of the path");
    }

    #[test]
    fn ignores_what_is_not_a_place() {
        for cmd in [
            "cargo build --release",
            "cat src/a.rs",
            "curl https://docs.rs/x",
            "dir /s /b",
            "cmd /c dir",
            "cargo test 2>/dev/null",
            "/usr/bin/git status",
            "git log --format=%H",
        ] {
            assert!(tokens(cmd).is_empty(), "{cmd}: {:?}", tokens(cmd));
        }
    }

    #[test]
    fn looks_at_each_piece_of_a_chain() {
        assert_eq!(tokens("cargo build && cat /etc/hosts | head"), ["/etc/hosts"]);
        assert_eq!(tokens("/usr/bin/git status; /bin/ls /tmp/x"), ["/tmp/x"], "each piece's program is skipped, its arguments are not");
    }

    #[test]
    fn a_quoted_path_with_spaces_is_one_place() {
        let program_files = r"C:\Program Files\nodejs\node_modules\npm\bin\npm-cli.js";
        assert_eq!(
            tokens(&format!(r#"& "C:\Program Files\nodejs\node.exe" "{program_files}" --version"#)),
            [program_files],
            "the program PowerShell's `&` calls is not an argument; the quoted path is whole"
        );
        assert_eq!(tokens(r#"$env:PATH = "C:\Program Files\nodejs;" + $env:PATH"#), [r"C:\Program Files\nodejs"]);
        assert_eq!(tokens(r"cat 'D:\My Data\x.txt'"), [r"D:\My Data\x.txt"]);
    }

    #[test]
    fn a_climb_is_taken_from_the_root_the_command_runs_in() {
        let named = named_by("cat src/../../x", Path::new("/work"));
        assert_eq!(named.len(), 1);
        assert_eq!(named[0].path, Path::new("/work").join("src/../../x"));
    }

    #[test]
    fn the_standard_streams_are_not_places() {
        assert!(tokens("cat x > /dev/null").is_empty());
        assert!(tokens("cmd 2>/dev/stderr").is_empty());
    }
}
