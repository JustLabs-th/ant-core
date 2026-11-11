//! Checkpoints: before a tool changes a file, its original content is
//! kept, so a turn's edits can be undone ("rewind").
//!
//! Only files changed through tools that declare a write (write_file,
//! edit_file, multi_edit, notebook_edit, create_skill) are covered. Changes
//! made by shell commands are not; use git for those.
//!
//! Snapshots live in memory for the life of the agent.

use std::path::{Path, PathBuf};

use serde::Serialize;

/// Bigger files are not snapshotted (and so can't be restored).
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Oldest checkpoints are dropped past this many bytes of snapshots.
const MAX_TOTAL_BYTES: usize = 200 * 1024 * 1024;
const TITLE_CHARS: usize = 60;

#[derive(Debug)]
enum Original {
    /// The file did not exist; rewinding deletes it.
    Missing,
    Content(Vec<u8>),
    /// Too large or unreadable; rewinding leaves it alone and says so.
    NotSaved(String),
}

#[derive(Debug)]
struct FileSnapshot {
    path: PathBuf,
    original: Original,
}

#[derive(Debug)]
struct TurnCheckpoint {
    /// Messages in history before the turn. `None` once a compaction has
    /// rewritten that part of history, so only the files can be rewound.
    history_len: Option<usize>,
    title: String,
    files: Vec<FileSnapshot>,
}

/// One row for a rewind picker.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CheckpointInfo {
    /// Pass this to `Agent::rewind`. 1 is the oldest turn.
    pub index: usize,
    /// Start of the user's prompt for that turn.
    pub title: String,
    pub files_changed: usize,
    /// False when the conversation before this turn was compacted: files
    /// can be restored but the conversation stays as it is.
    pub restores_conversation: bool,
}

/// What a rewind did.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct RewindReport {
    pub turns: usize,
    pub restored: Vec<PathBuf>,
    pub deleted: Vec<PathBuf>,
    /// Files that could not be put back, with the reason.
    pub failed: Vec<(PathBuf, String)>,
    pub conversation_restored: bool,
}

#[derive(Debug, Default)]
pub(crate) struct Checkpoints {
    turns: Vec<TurnCheckpoint>,
    bytes: usize,
}

impl Checkpoints {
    pub fn clear(&mut self) {
        self.turns.clear();
        self.bytes = 0;
    }

    pub fn begin_turn(&mut self, history_len: usize, prompt: &str) {
        let mut title: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some((i, _)) = title.char_indices().nth(TITLE_CHARS) {
            title.truncate(i);
            title.push('…');
        }
        self.turns.push(TurnCheckpoint { history_len: Some(history_len), title, files: Vec::new() });
    }

    /// Keeps `path` as it is now, unless this turn already has it.
    pub fn snapshot(&mut self, path: &Path) {
        let Some(turn) = self.turns.last_mut() else { return };
        if turn.files.iter().any(|f| f.path == path) {
            return;
        }
        let original = match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Original::Missing,
            Err(e) => Original::NotSaved(e.to_string()),
            Ok(m) if m.is_dir() => Original::NotSaved("it is a directory".to_owned()),
            Ok(m) if m.len() > MAX_FILE_BYTES => {
                Original::NotSaved(format!("it was larger than {MAX_FILE_BYTES} bytes"))
            }
            Ok(_) => match std::fs::read(path) {
                Ok(bytes) => {
                    self.bytes += bytes.len();
                    Original::Content(bytes)
                }
                Err(e) => Original::NotSaved(e.to_string()),
            },
        };
        turn.files.push(FileSnapshot { path: path.to_owned(), original });
        self.trim();
    }

    /// Drops the oldest checkpoints while over the memory budget.
    fn trim(&mut self) {
        while self.bytes > MAX_TOTAL_BYTES && self.turns.len() > 1 {
            let old = self.turns.remove(0);
            self.bytes -= old.files.iter().map(size).sum::<usize>();
        }
    }

    /// History before `cut` was replaced by `new_prefix` messages.
    pub fn history_compacted(&mut self, cut: usize, new_prefix: usize) {
        for t in &mut self.turns {
            t.history_len = match t.history_len {
                Some(len) if len >= cut => Some(len - cut + new_prefix),
                _ => None,
            };
        }
    }

    pub fn list(&self) -> Vec<CheckpointInfo> {
        self.turns
            .iter()
            .enumerate()
            .map(|(i, t)| CheckpointInfo {
                index: i + 1,
                title: t.title.clone(),
                files_changed: t.files.len(),
                restores_conversation: t.history_len.is_some(),
            })
            .collect()
    }

    /// Undoes turn `index` and every later one, newest first. Returns the
    /// report and the history length to truncate to, if known.
    pub fn rewind(&mut self, index: usize) -> Option<(RewindReport, Option<usize>)> {
        if index == 0 || index > self.turns.len() {
            return None;
        }
        let undone: Vec<TurnCheckpoint> = self.turns.drain(index - 1..).collect();
        let history_len = undone.first().and_then(|t| t.history_len);
        let mut report = RewindReport {
            turns: undone.len(),
            conversation_restored: history_len.is_some(),
            ..RewindReport::default()
        };
        for turn in undone.into_iter().rev() {
            for file in turn.files.into_iter().rev() {
                self.bytes = self.bytes.saturating_sub(size(&file));
                // An earlier turn in this rewind may restore the same path
                // again; the oldest state wins because it is applied last.
                report.restored.retain(|p| *p != file.path);
                report.deleted.retain(|p| *p != file.path);
                match file.original {
                    Original::Content(bytes) => match std::fs::write(&file.path, bytes) {
                        Ok(()) => report.restored.push(file.path),
                        Err(e) => report.failed.push((file.path, e.to_string())),
                    },
                    Original::Missing => match std::fs::remove_file(&file.path) {
                        Ok(()) => report.deleted.push(file.path),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => report.failed.push((file.path, e.to_string())),
                    },
                    Original::NotSaved(why) => {
                        report.failed.push((file.path, format!("no snapshot was kept: {why}")));
                    }
                }
            }
        }
        Some((report, history_len))
    }
}

fn size(f: &FileSnapshot) -> usize {
    match &f.original {
        Original::Content(b) => b.len(),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewinds_edits_and_new_files_across_turns() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (dir.path().join("a.txt"), dir.path().join("b.txt"));
        std::fs::write(&a, "v0").unwrap();
        let mut cp = Checkpoints::default();

        cp.begin_turn(0, "first   turn");
        cp.snapshot(&a);
        std::fs::write(&a, "v1").unwrap();
        cp.snapshot(&a); // second edit in the same turn keeps the first snapshot
        std::fs::write(&a, "v1b").unwrap();

        cp.begin_turn(2, "second turn");
        cp.snapshot(&a);
        std::fs::write(&a, "v2").unwrap();
        cp.snapshot(&b);
        std::fs::write(&b, "new").unwrap();

        let list = cp.list();
        assert_eq!((list.len(), list[0].title.as_str(), list[1].files_changed), (2, "first turn", 2));

        // Undo only the second turn.
        let (report, len) = cp.rewind(2).unwrap();
        assert_eq!(len, Some(2));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "v1b");
        assert!(!b.exists());
        assert_eq!((report.turns, report.restored.len(), report.deleted.len()), (1, 1, 1));

        // Then the first.
        let (_, len) = cp.rewind(1).unwrap();
        assert_eq!(len, Some(0));
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "v0");
        assert!(cp.list().is_empty());
        assert!(cp.rewind(1).is_none());
    }

    #[test]
    fn rewinding_several_turns_ends_at_the_oldest_state() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.txt");
        let mut cp = Checkpoints::default();
        cp.begin_turn(0, "one");
        cp.snapshot(&a); // missing
        std::fs::write(&a, "v1").unwrap();
        cp.begin_turn(2, "two");
        cp.snapshot(&a);
        std::fs::write(&a, "v2").unwrap();
        let (report, _) = cp.rewind(1).unwrap();
        assert!(!a.exists());
        assert_eq!((report.restored.len(), report.deleted.len()), (0, 1));
    }

    #[test]
    fn compaction_keeps_file_rewind_but_not_conversation() {
        let mut cp = Checkpoints::default();
        cp.begin_turn(0, "old");
        cp.begin_turn(6, "recent");
        cp.history_compacted(4, 1);
        let list = cp.list();
        assert!(!list[0].restores_conversation);
        assert!(list[1].restores_conversation);
        assert_eq!(cp.rewind(2).unwrap().1, Some(3));
    }
}
