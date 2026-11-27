//! Checkpoints: before a tool changes a file, its original content is
//! kept, so a turn's edits can be undone ("rewind").
//!
//! Only files changed through tools that declare a write (write_file,
//! edit_file, multi_edit, notebook_edit, xlsx_edit, docx_edit, create_skill) are covered. Changes
//! made by shell commands are not; use git for those.
//!
//! Snapshots live in memory, or on disk once a folder is set with
//! [`Agent::set_checkpoint_dir`](crate::Agent::set_checkpoint_dir), so a
//! resumed session can still be rewound. On disk the folder holds
//! `index.json` and one file per saved original.

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use serde::{Deserialize, Serialize};

const INDEX_FILE: &str = "index.json";

/// Bigger files are not snapshotted (and so can't be restored).
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;
/// Oldest checkpoints are dropped past this many bytes of snapshots.
const MAX_TOTAL_BYTES: usize = 200 * 1024 * 1024;
const TITLE_CHARS: usize = 60;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Original {
    /// The file did not exist; rewinding deletes it.
    Missing,
    /// Held in memory (no folder set, or saving to it failed).
    #[serde(skip)]
    Content(Vec<u8>),
    /// Saved as `blob` in the checkpoint folder.
    Stored { blob: String, len: usize },
    /// Too large or unreadable; rewinding leaves it alone and says so.
    NotSaved { reason: String },
}

#[derive(Debug, Serialize, Deserialize)]
struct FileSnapshot {
    path: PathBuf,
    original: Original,
}

#[derive(Debug, Serialize, Deserialize)]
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

#[derive(Debug, Default, Serialize, Deserialize)]
struct Index {
    turns: Vec<TurnCheckpoint>,
    next_blob: u64,
}

#[derive(Debug, Default)]
pub(crate) struct Checkpoints {
    turns: Vec<TurnCheckpoint>,
    bytes: usize,
    dir: Option<PathBuf>,
    next_blob: u64,
}

impl Checkpoints {
    /// Forgets everything in memory. Files already saved in a folder stay
    /// there (the session they belong to may be resumed later).
    pub fn clear(&mut self) {
        self.turns.clear();
        self.bytes = 0;
        self.dir = None;
        self.next_blob = 0;
    }

    /// Saves to `dir` from now on. If the folder already holds checkpoints
    /// (a resumed session), they are loaded; turns whose position in the
    /// conversation is past `history_len` can only restore files.
    pub fn use_dir(&mut self, dir: PathBuf, history_len: usize) -> std::io::Result<()> {
        std::fs::create_dir_all(&dir)?;
        let index_path = dir.join(INDEX_FILE);
        match std::fs::read_to_string(&index_path) {
            Ok(text) => {
                let index: Index = serde_json::from_str(&text).map_err(std::io::Error::other)?;
                self.turns = index.turns;
                self.next_blob = index.next_blob;
                for t in &mut self.turns {
                    if t.history_len.is_some_and(|len| len > history_len) {
                        t.history_len = None;
                    }
                }
                self.bytes = self.turns.iter().flat_map(|t| &t.files).map(size).sum();
                self.dir = Some(dir);
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                self.dir = Some(dir);
                // Move what is in memory to disk.
                let mut turns = std::mem::take(&mut self.turns);
                for f in turns.iter_mut().flat_map(|t| t.files.iter_mut()) {
                    if let Original::Content(bytes) = &f.original {
                        let bytes = bytes.clone();
                        f.original = self.store(bytes);
                    }
                }
                self.turns = turns;
                self.save_index();
            }
            Err(e) => return Err(e),
        }
        Ok(())
    }

    /// Writes `bytes` as a new blob, or keeps them in memory if that fails.
    fn store(&mut self, bytes: Vec<u8>) -> Original {
        let Some(dir) = &self.dir else { return Original::Content(bytes) };
        let blob = format!("{:06}.bin", self.next_blob);
        self.next_blob += 1;
        match std::fs::write(dir.join(&blob), &bytes) {
            Ok(()) => Original::Stored { blob, len: bytes.len() },
            Err(e) => {
                tracing::warn!(error = %e, "could not save a checkpoint to disk; keeping it in memory");
                Original::Content(bytes)
            }
        }
    }

    fn save_index(&self) {
        let Some(dir) = &self.dir else { return };
        let index = IndexRef { turns: &self.turns, next_blob: self.next_blob };
        let result = serde_json::to_vec(&index)
            .map_err(std::io::Error::other)
            .and_then(|bytes| {
                // Write then rename, so a crash never leaves half an index.
                let tmp = dir.join("index.json.tmp");
                std::fs::write(&tmp, bytes)?;
                std::fs::rename(&tmp, dir.join(INDEX_FILE))
            });
        if let Err(e) = result {
            tracing::warn!(error = %e, "could not save the checkpoint index");
        }
    }

    fn remove_blob(&self, original: &Original) {
        if let (Some(dir), Original::Stored { blob, .. }) = (&self.dir, original) {
            let _ = std::fs::remove_file(dir.join(blob));
        }
    }

    fn read_original(&self, original: Original) -> Result<Option<Vec<u8>>, String> {
        match original {
            Original::Missing => Ok(None),
            Original::Content(bytes) => Ok(Some(bytes)),
            Original::Stored { blob, .. } => {
                let dir = self.dir.as_ref().ok_or("the checkpoint folder is not available")?;
                std::fs::read(dir.join(&blob)).map(Some).map_err(|e| format!("the saved copy could not be read: {e}"))
            }
            Original::NotSaved { reason } => Err(format!("no snapshot was kept: {reason}")),
        }
    }

    pub fn begin_turn(&mut self, history_len: usize, prompt: &str) {
        let mut title: String = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
        if let Some((i, _)) = title.char_indices().nth(TITLE_CHARS) {
            title.truncate(i);
            title.push('…');
        }
        self.turns.push(TurnCheckpoint { history_len: Some(history_len), title, files: Vec::new() });
        self.save_index();
    }

    /// Keeps `path` as it is now, unless this turn already has it.
    pub fn snapshot(&mut self, path: &Path) {
        let Some(turn) = self.turns.last() else { return };
        if turn.files.iter().any(|f| f.path == path) {
            return;
        }
        let not_saved = |reason: String| Original::NotSaved { reason };
        let original = match std::fs::metadata(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Original::Missing,
            Err(e) => not_saved(e.to_string()),
            Ok(m) if m.is_dir() => not_saved("it is a directory".to_owned()),
            Ok(m) if m.len() > MAX_FILE_BYTES => not_saved(format!("it was larger than {MAX_FILE_BYTES} bytes")),
            Ok(_) => match std::fs::read(path) {
                Ok(bytes) => {
                    self.bytes += bytes.len();
                    self.store(bytes)
                }
                Err(e) => not_saved(e.to_string()),
            },
        };
        if let Some(turn) = self.turns.last_mut() {
            turn.files.push(FileSnapshot { path: path.to_owned(), original });
        }
        self.trim();
        self.save_index();
    }

    /// Drops the oldest checkpoints while over the memory budget.
    fn trim(&mut self) {
        while self.bytes > MAX_TOTAL_BYTES && self.turns.len() > 1 {
            let old = self.turns.remove(0);
            self.bytes -= old.files.iter().map(size).sum::<usize>();
            for f in &old.files {
                self.remove_blob(&f.original);
            }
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
        self.save_index();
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
                report.failed.retain(|(p, _)| *p != file.path);
                let blob = match &file.original {
                    Original::Stored { blob, .. } => Some(blob.clone()),
                    _ => None,
                };
                match self.read_original(file.original) {
                    Ok(Some(bytes)) => match std::fs::write(&file.path, bytes) {
                        Ok(()) => report.restored.push(file.path),
                        Err(e) => report.failed.push((file.path, e.to_string())),
                    },
                    Ok(None) => match std::fs::remove_file(&file.path) {
                        Ok(()) => report.deleted.push(file.path),
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => report.failed.push((file.path, e.to_string())),
                    },
                    Err(why) => report.failed.push((file.path, why)),
                }
                if let (Some(dir), Some(blob)) = (&self.dir, blob) {
                    let _ = std::fs::remove_file(dir.join(blob));
                }
            }
        }
        self.save_index();
        Some((report, history_len))
    }
}

/// Borrowing twin of [`Index`] for saving.
#[derive(Serialize)]
struct IndexRef<'a> {
    turns: &'a [TurnCheckpoint],
    next_blob: u64,
}

fn size(f: &FileSnapshot) -> usize {
    match &f.original {
        Original::Content(b) => b.len(),
        Original::Stored { len, .. } => *len,
        _ => 0,
    }
}

/// Deletes checkpoint folders under `root` not touched for `max_age`.
/// Returns how many were removed.
pub fn prune_checkpoint_dirs(root: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(root) else { return 0 };
    let now = SystemTime::now();
    let mut removed = 0;
    for dir in entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()) {
        let touched = std::fs::metadata(dir.join(INDEX_FILE))
            .or_else(|_| std::fs::metadata(&dir))
            .and_then(|m| m.modified())
            .ok();
        let old = touched.and_then(|t| now.duration_since(t).ok()).is_some_and(|age| age > max_age);
        if old && std::fs::remove_dir_all(&dir).is_ok() {
            removed += 1;
        }
    }
    removed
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
    fn checkpoints_on_disk_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("cp");
        let a = dir.path().join("a.txt");
        std::fs::write(&a, "v0").unwrap();

        let mut cp = Checkpoints::default();
        cp.begin_turn(0, "kept in memory first");
        cp.snapshot(&a);
        std::fs::write(&a, "v1").unwrap();
        cp.use_dir(store.clone(), 2).unwrap(); // moves the snapshot to disk
        cp.begin_turn(2, "second");
        cp.snapshot(&a);
        std::fs::write(&a, "v2").unwrap();
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 3, "index + 2 blobs");
        drop(cp);

        // A new process: load from disk. Turn 2 started at message 2, past
        // the 1 message this conversation now has, so it restores files only.
        let mut again = Checkpoints::default();
        again.use_dir(store.clone(), 1).unwrap();
        let list = again.list();
        assert_eq!((list.len(), list[0].files_changed), (2, 1));
        assert!(list[0].restores_conversation && !list[1].restores_conversation);
        let (report, _) = again.rewind(1).unwrap();
        assert_eq!(std::fs::read_to_string(&a).unwrap(), "v0");
        assert_eq!((report.restored.len(), report.failed.len()), (1, 0), "{report:?}");
        assert_eq!(std::fs::read_dir(&store).unwrap().count(), 1, "blobs are removed after use");
    }

    #[test]
    fn old_checkpoint_folders_are_pruned() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("s1")).unwrap();
        assert_eq!(prune_checkpoint_dirs(root.path(), Duration::from_secs(3600)), 0);
        assert_eq!(prune_checkpoint_dirs(root.path(), Duration::ZERO), 1);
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
