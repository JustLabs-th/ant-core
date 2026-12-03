//! The "Changes" panel for a Codex chat: what its patches did to the chat's folder, from the patches Codex keeps
//! with the conversation (they survive a resume). Reads the thread as a value only.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use serde_json::{Value, json};

/// What one file's patches add up to, compared with the file before the chat touched it.
#[derive(Default)]
struct Tally {
    added: usize,
    removed: usize,
    /// The chat made this file.
    created: bool,
}

/// `{added, removed, files, names, created}`, the shape the Ant engine's `thread/changes` answers with.
///
/// Each file is counted once however many patches touched it: a made file counts the lines it holds, one made and
/// later deleted drops out, and a deleted file counts the lines it had before the chat. Two patches to a file that
/// was already there are summed, so an edit a later patch undoes still counts; telling those apart needs the file
/// itself, which a patch does not carry.
pub fn from_thread(thread: &Value) -> Value {
    let Some(cwd) = thread["cwd"].as_str().map(Path::new) else {
        return summary(BTreeMap::new());
    };
    let mut files: BTreeMap<String, Tally> = BTreeMap::new();
    let completed_patches = thread["turns"]
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|turn| turn["items"].as_array().into_iter().flatten())
        .filter(|item| item["type"] == "fileChange" && item["status"] == "completed");
    for item in completed_patches {
        for change in item["changes"].as_array().into_iter().flatten() {
            let Some(name) = change["path"].as_str().and_then(|path| relative(cwd, path)) else {
                continue;
            };
            // Codex gives a new or deleted file's whole text, and a unified diff for an update.
            let text = change["diff"].as_str().unwrap_or_default();
            let kind = &change["kind"];
            match kind["type"].as_str() {
                Some("add") => {
                    files.insert(name, Tally { added: text.lines().count(), removed: 0, created: true });
                }
                Some("delete") => delete(&mut files, name, text.lines().count()),
                _ => {
                    let plus = text.lines().filter(|l| l.starts_with('+') && !l.starts_with("+++")).count();
                    let minus = text.lines().filter(|l| l.starts_with('-') && !l.starts_with("---")).count();
                    let tally = files.entry(name.clone()).or_default();
                    if tally.created {
                        // A made file had nothing before: all it holds is added, and nothing is removed.
                        tally.added = (tally.added + plus).saturating_sub(minus);
                    } else {
                        tally.added += plus;
                        tally.removed += minus;
                    }
                    let moved_to = kind["move_path"].as_str().or_else(|| kind["movePath"].as_str());
                    if let Some(to) = moved_to.and_then(|path| relative(cwd, path)) {
                        rename(&mut files, name, to);
                    }
                }
            }
        }
    }
    summary(files)
}

/// A file deleted holding `lines` lines. One the chat made leaves nothing behind; one that was there before counts
/// the lines it had then: what it holds now, less what the chat added, plus what the chat removed.
fn delete(files: &mut BTreeMap<String, Tally>, name: String, lines: usize) {
    let before = files.remove(&name).unwrap_or_default();
    if before.created {
        return;
    }
    let original = (lines + before.removed).saturating_sub(before.added);
    files.insert(name, Tally { added: 0, removed: original, created: false });
}

/// A moved file is the old name removed and the new one made with the same lines; the counts follow the new name.
fn rename(files: &mut BTreeMap<String, Tally>, from: String, to: String) {
    if let Some(tally) = files.remove(&from) {
        files.insert(to, tally);
    }
}

fn relative(cwd: &Path, path: &str) -> Option<String> {
    let relative = Path::new(path).strip_prefix(cwd).ok()?;
    Some(relative.to_string_lossy().replace('\\', "/"))
}

fn summary(files: BTreeMap<String, Tally>) -> Value {
    let added: usize = files.values().map(|t| t.added).sum();
    let removed: usize = files.values().map(|t| t.removed).sum();
    let created: BTreeSet<&String> = files.iter().filter(|(_, t)| t.created).map(|(name, _)| name).collect();
    let names: Vec<&String> = files.keys().collect();
    json!({"added": added, "removed": removed, "files": names.len(), "names": names, "created": created})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn change(path: &str, kind: Value, diff: &str) -> Value {
        json!({"path": format!("/work/{path}"), "kind": kind, "diff": diff})
    }

    fn thread(patches: Vec<(Value, &str)>) -> Value {
        let items: Vec<Value> = patches
            .into_iter()
            .map(|(change, status)| json!({"type": "fileChange", "status": status, "changes": [change]}))
            .collect();
        json!({"cwd": "/work", "turns": [{"items": items}]})
    }

    const UPDATE: &str = "--- a\n+++ b\n@@ -1,2 +1,2 @@\n-old\n+new\n+more\n keep";

    #[test]
    fn an_update_counts_its_lines_once_per_file() {
        let t = thread(vec![
            (change("src/a.rs", json!({"type": "update"}), UPDATE), "completed"),
            (change("src/a.rs", json!({"type": "update"}), "-x\n+y"), "completed"),
        ]);
        assert_eq!(
            from_thread(&t),
            json!({"added": 3, "removed": 2, "files": 1, "names": ["src/a.rs"], "created": []})
        );
    }

    #[test]
    fn a_file_made_and_deleted_in_the_chat_leaves_nothing() {
        let t = thread(vec![
            (change("tmp.txt", json!({"type": "add"}), "one\ntwo"), "completed"),
            (change("tmp.txt", json!({"type": "update"}), "+three"), "completed"),
            (change("tmp.txt", json!({"type": "delete"}), "one\ntwo\nthree"), "completed"),
        ]);
        assert_eq!(from_thread(&t), json!({"added": 0, "removed": 0, "files": 0, "names": [], "created": []}));
    }

    #[test]
    fn a_made_file_counts_what_it_holds_and_is_listed_as_created() {
        let t = thread(vec![
            (change("new.md", json!({"type": "add"}), "a\nb"), "completed"),
            (change("new.md", json!({"type": "update"}), "-b\n+c\n+d"), "completed"),
        ]);
        let got = from_thread(&t);
        assert_eq!((got["added"].as_u64(), got["removed"].as_u64()), (Some(3), Some(0)), "it holds a, c and d");
        assert_eq!(got["created"], json!(["new.md"]));
    }

    #[test]
    fn a_deleted_file_counts_the_lines_it_had_before_the_chat() {
        // Three lines before; the chat added two and removed one, so it held four when deleted.
        let t = thread(vec![
            (change("old.txt", json!({"type": "update"}), "-x\n+y\n+z"), "completed"),
            (change("old.txt", json!({"type": "delete"}), "1\n2\n3\n4"), "completed"),
        ]);
        assert_eq!(from_thread(&t), json!({"added": 0, "removed": 3, "files": 1, "names": ["old.txt"], "created": []}));
    }

    #[test]
    fn a_moved_file_is_listed_under_its_new_name() {
        let t = thread(vec![(change("a.txt", json!({"type": "update", "move_path": "/work/b.txt"}), "+x"), "completed")]);
        assert_eq!(from_thread(&t)["names"], json!(["b.txt"]));
    }

    #[test]
    fn failed_patches_and_files_outside_the_folder_are_left_out() {
        let t = thread(vec![
            (change("a.txt", json!({"type": "update"}), "+x"), "failed"),
            (json!({"path": "/elsewhere/b.txt", "kind": {"type": "add"}, "diff": "x"}), "completed"),
        ]);
        assert_eq!(from_thread(&t)["files"], 0);
        assert_eq!(from_thread(&json!({}))["files"], 0, "a thread without a folder has no changes");
    }
}
