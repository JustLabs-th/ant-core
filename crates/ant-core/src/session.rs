//! Session persistence as append-only JSONL.
//!
//! File layout (`<dir>/<id>.jsonl`): the first line is a `meta` record, every
//! following line is one committed `message`, or a `replace` record holding
//! the whole conversation as it is from that point (written when history is
//! compacted into a summary or rewound). Lines are appended after each
//! completed agent step, so a crash loses at most the step in progress. A
//! truncated last line is skipped on load.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;
use tracing::{debug, warn};

use crate::types::{ContentBlock, Message, Role, push_merged};

const TITLE_CHARS: usize = 80;

#[derive(Debug, Error)]
pub enum SessionError {
    #[error("failed to {action} `{}`", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("could not encode a session record")]
    Encode(#[source] serde_json::Error),
    #[error("session `{0}` was not found")]
    NotFound(String),
    #[error("`{0}` is not a valid session id")]
    InvalidId(String),
    #[error("session file `{}` has no valid header line", path.display())]
    MissingHeader { path: PathBuf },
}

impl SessionError {
    fn io(action: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionMeta {
    pub id: String,
    /// Unix seconds.
    pub created_at: u64,
    pub cwd: PathBuf,
    pub model: String,
    pub version: String,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Record {
    Meta(SessionMeta),
    Message { message: Message },
    /// Everything before this line is superseded by `messages`.
    Replace { messages: Vec<Message> },
    /// How long a model request or a tool call took; for reading the log,
    /// not part of the conversation.
    Timing(Timing),
}

/// One timed piece of a turn, written as a `{"type":"timing",...}` line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timing {
    /// Unix milliseconds when it finished.
    pub at: u64,
    /// `model` or `tool`.
    pub kind: String,
    /// Step of the turn (model requests are numbered from 1).
    pub step: usize,
    /// Wall time it took, in milliseconds.
    pub ms: u64,
    /// The tool's name (tool lines).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Which tool call (tool lines), or the calls the reply asked for (model lines).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_use_ids: Vec<String>,
    /// Time spent waiting for the user's approval before a tool ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wait_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    /// Model lines: tokens read (input, including cached) and written.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_tokens: Option<u64>,
}

impl Timing {
    pub fn now_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64)
    }
}

/// A row for session pickers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SessionSummary {
    pub id: String,
    pub created_at: u64,
    /// Unix seconds of the last write.
    pub updated_at: u64,
    pub cwd: PathBuf,
    pub model: String,
    /// First user prompt, shortened.
    pub title: String,
    pub message_count: usize,
}

#[derive(Debug, Clone)]
pub struct LoadedSession {
    pub meta: SessionMeta,
    pub messages: Vec<Message>,
    /// Lines that could not be parsed (e.g. cut off by a crash).
    pub skipped_lines: usize,
}

#[derive(Debug, Clone)]
pub struct SessionStore {
    dir: PathBuf,
}

impl SessionStore {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn path_for(&self, id: &str) -> Result<PathBuf, SessionError> {
        let valid = !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
        if !valid {
            return Err(SessionError::InvalidId(id.to_owned()));
        }
        Ok(self.dir.join(format!("{id}.jsonl")))
    }

    /// Starts a new session file and writes its header.
    pub fn create(&self, cwd: &Path, model: &str) -> Result<SessionWriter, SessionError> {
        std::fs::create_dir_all(&self.dir)
            .map_err(|e| SessionError::io("create session directory", &self.dir, e))?;
        let created_at = unix_now();
        let id = new_id(created_at);
        let path = self.path_for(&id)?;
        let file = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)
            .map_err(|e| SessionError::io("create session file", &path, e))?;
        let mut writer = SessionWriter { id, path, file };
        let meta = SessionMeta {
            id: writer.id.clone(),
            created_at,
            cwd: cwd.to_path_buf(),
            model: model.to_owned(),
            version: env!("CARGO_PKG_VERSION").to_owned(),
        };
        writer.write_records(&[Record::Meta(meta)])?;
        debug!(id = %writer.id, "session created");
        Ok(writer)
    }

    /// Opens an existing session to continue appending to it.
    pub fn append_to(&self, id: &str) -> Result<SessionWriter, SessionError> {
        let path = self.path_for(id)?;
        if !path.exists() {
            return Err(SessionError::NotFound(id.to_owned()));
        }
        let file = OpenOptions::new()
            .append(true)
            .open(&path)
            .map_err(|e| SessionError::io("open session file", &path, e))?;
        Ok(SessionWriter {
            id: id.to_owned(),
            path,
            file,
        })
    }

    pub fn load(&self, id: &str) -> Result<LoadedSession, SessionError> {
        let path = self.path_for(id)?;
        let file = File::open(&path).map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SessionError::NotFound(id.to_owned()),
            _ => SessionError::io("open session file", &path, e),
        })?;

        let mut meta = None;
        let mut messages = Vec::new();
        let mut skipped_lines = 0;
        for (n, line) in BufReader::new(file).lines().enumerate() {
            let line = line.map_err(|e| SessionError::io("read session file", &path, e))?;
            if line.trim().is_empty() {
                continue;
            }
            match serde_json::from_str::<Record>(&line) {
                Ok(Record::Meta(m)) => meta = Some(m),
                Ok(Record::Message { message }) => push_merged(&mut messages, message),
                Ok(Record::Replace { messages: all }) => messages = all,
                Ok(Record::Timing(_)) => {}
                Err(e) => {
                    warn!(path = %path.display(), line = n + 1, error = %e, "skipping unreadable session line");
                    skipped_lines += 1;
                }
            }
        }
        let meta = meta.ok_or(SessionError::MissingHeader { path })?;
        repair_history(&mut messages);
        Ok(LoadedSession {
            meta,
            messages,
            skipped_lines,
        })
    }

    /// All sessions, most recently updated first. Unreadable files are skipped.
    pub fn list(&self) -> Result<Vec<SessionSummary>, SessionError> {
        let entries = match std::fs::read_dir(&self.dir) {
            Ok(e) => e,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(SessionError::io("read session directory", &self.dir, e)),
        };
        let mut out: Vec<SessionSummary> = entries
            .filter_map(Result::ok)
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "jsonl"))
            .filter_map(|p| match summarize(&p) {
                Ok(s) => Some(s),
                Err(e) => {
                    warn!(path = %p.display(), error = %crate::error::error_chain(&e), "skipping session file");
                    None
                }
            })
            .collect();
        out.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then_with(|| b.id.cmp(&a.id)));
        Ok(out)
    }

    /// The most recent session started in `cwd`.
    pub fn latest_for(&self, cwd: &Path) -> Result<Option<SessionSummary>, SessionError> {
        Ok(self.list()?.into_iter().find(|s| s.cwd == cwd))
    }
}

/// Appends committed messages to one session file.
#[derive(Debug)]
pub struct SessionWriter {
    id: String,
    path: PathBuf,
    file: File,
}

impl SessionWriter {
    pub fn id(&self) -> &str {
        &self.id
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn append(&mut self, messages: &[Message]) -> Result<(), SessionError> {
        let records: Vec<Record> = messages
            .iter()
            .map(|m| Record::Message { message: m.clone() })
            .collect();
        self.write_records(&records)
    }

    /// Records that the conversation is now exactly `messages` (after a
    /// compaction or a rewind). Earlier lines stay in the file as history.
    pub fn replace(&mut self, messages: &[Message]) -> Result<(), SessionError> {
        self.write_records(&[Record::Replace { messages: messages.to_vec() }])
    }

    /// Notes how long a model request or tool call took.
    pub fn timing(&mut self, timing: Timing) -> Result<(), SessionError> {
        self.write_records(&[Record::Timing(timing)])
    }

    /// Writes all records with a single `write_all` so a step lands whole.
    fn write_records(&mut self, records: &[Record]) -> Result<(), SessionError> {
        let mut buf = Vec::new();
        for r in records {
            serde_json::to_writer(&mut buf, r).map_err(SessionError::Encode)?;
            buf.push(b'\n');
        }
        self.file
            .write_all(&buf)
            .and_then(|()| self.file.flush())
            .map_err(|e| SessionError::io("write session file", &self.path, e))
    }
}

/// Drops a trailing assistant message whose tool calls never got results,
/// which the API would reject.
fn repair_history(messages: &mut Vec<Message>) {
    let dangling = messages.last().is_some_and(|m| {
        m.role == Role::Assistant
            && m.content.iter().any(|b| matches!(b, ContentBlock::ToolUse { .. }))
    });
    if dangling {
        warn!("dropping a trailing tool call without results from the loaded session");
        messages.pop();
    }
}

fn summarize(path: &Path) -> Result<SessionSummary, SessionError> {
    let file = File::open(path).map_err(|e| SessionError::io("open session file", path, e))?;
    let updated_at = file
        .metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs());

    let mut meta = None;
    let mut title = String::new();
    let mut message_count = 0;
    for line in BufReader::new(file).lines() {
        let line = line.map_err(|e| SessionError::io("read session file", path, e))?;
        match serde_json::from_str::<Record>(&line) {
            Ok(Record::Meta(m)) => meta = Some(m),
            Ok(Record::Replace { messages }) => message_count = messages.len(),
            Ok(Record::Timing(_)) => {}
            Ok(Record::Message { message }) => {
                message_count += 1;
                if title.is_empty() && message.role == Role::User {
                    title = message.text().split_whitespace().collect::<Vec<_>>().join(" ");
                }
            }
            Err(_) => {}
        }
    }
    let meta = meta.ok_or_else(|| SessionError::MissingHeader {
        path: path.to_path_buf(),
    })?;
    if let Some((i, _)) = title.char_indices().nth(TITLE_CHARS) {
        title.truncate(i);
        title.push('…');
    }
    Ok(SessionSummary {
        id: meta.id,
        created_at: meta.created_at,
        updated_at,
        cwd: meta.cwd,
        model: meta.model,
        title,
        message_count,
    })
}

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// `<unix seconds>-<4 hex chars>`: sorts by time, unlikely to collide.
fn new_id(secs: u64) -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    let mix = nanos ^ std::process::id().rotate_left(16);
    format!("{secs}-{:04x}", mix & 0xffff)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tool_use() -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::ToolUse {
                id: "t1".into(),
                name: "read_file".into(),
                input: json!({}),
            }],
        }
    }

    #[test]
    fn create_append_load_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let mut w = store.create(Path::new("/proj"), "m").unwrap();
        w.append(&[Message::user_text("hello  world"), Message {
            role: Role::Assistant,
            content: vec![ContentBlock::Text { text: "hi".into() }],
        }])
        .unwrap();

        let loaded = store.load(w.id()).unwrap();
        assert_eq!(loaded.meta.cwd, Path::new("/proj"));
        assert_eq!(loaded.messages.len(), 2);
        assert_eq!(loaded.skipped_lines, 0);

        let list = store.list().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "hello world");
        assert_eq!(list[0].message_count, 2);
        assert_eq!(store.latest_for(Path::new("/proj")).unwrap().unwrap().id, w.id());
    }

    #[test]
    fn tolerates_truncated_line_and_dangling_tool_call() {
        let dir = tempfile::tempdir().unwrap();
        let store = SessionStore::new(dir.path());
        let mut w = store.create(Path::new("/p"), "m").unwrap();
        w.append(&[Message::user_text("go"), tool_use()]).unwrap();
        let mut f = OpenOptions::new().append(true).open(w.path()).unwrap();
        f.write_all(b"{\"type\":\"message\",\"mess").unwrap();

        let loaded = store.load(w.id()).unwrap();
        assert_eq!(loaded.skipped_lines, 1);
        assert_eq!(loaded.messages.len(), 1, "dangling tool_use dropped");
    }

    #[test]
    fn rejects_path_like_ids() {
        let store = SessionStore::new("x");
        assert!(matches!(store.load("../etc"), Err(SessionError::InvalidId(_))));
    }

    #[test]
    fn missing_dir_lists_empty() {
        let dir = tempfile::tempdir().unwrap();
        assert!(SessionStore::new(dir.path().join("none")).list().unwrap().is_empty());
    }
}
