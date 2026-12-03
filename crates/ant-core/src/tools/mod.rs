//! Tool trait, registry and shared helpers.

mod edit_file;
mod glob;
mod grep;
mod html;
mod multi_edit;
mod notebook;
#[cfg(feature = "office")]
mod office;
#[cfg(not(feature = "office"))]
mod office {
    //! Without the `office` feature no file counts as a Word, PowerPoint or Excel one.
    #[derive(Clone, Copy)]
    pub(crate) enum Kind {}

    pub(crate) fn kind(_: &std::path::Path) -> Option<Kind> {
        None
    }

    pub(crate) fn to_text(_: &std::path::Path, kind: Kind) -> Result<String, String> {
        match kind {}
    }
}
mod read_file;
mod search;
mod ask_user;
mod background;
mod base64;
mod create_skill;
mod remember_lesson;
mod shell;
mod skill;
mod task;
mod todo;
mod tool_search;
mod web_fetch;
mod web_search;
mod write_file;
#[cfg(feature = "office")]
mod docx_edit;
#[cfg(feature = "office")]
mod ooxml;
#[cfg(feature = "office")]
mod xlsx_edit;

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::Value;

pub use edit_file::EditFile;
pub use glob::Glob;
pub use grep::Grep;
pub use multi_edit::MultiEdit;
pub use notebook::NotebookEdit;
pub use read_file::ReadFile;
pub use shell::{SHELL_NAME, Shell};
pub(crate) use shell::{HIDDEN_ENV, KillTreeOnDrop, command_for, no_window, read_capped};
pub use ask_user::AskUser;
pub(crate) use base64::encode as base64_encode;
pub use background::{Jobs, ShellKill, ShellOutput};
pub use create_skill::CreateSkill;
pub use remember_lesson::RememberLesson;
pub use skill::LoadSkill;
pub use task::Task;
pub(crate) use task::SubagentSpec;
pub use todo::TodoWrite;
pub use tool_search::{Deferred, TOOL_SEARCH_NAME, ToolSearch, is_deferrable};
pub use web_fetch::WebFetch;
pub use web_search::WebSearch;
pub use write_file::WriteFile;
#[cfg(feature = "office")]
pub use docx_edit::DocxEdit;
#[cfg(feature = "office")]
pub use xlsx_edit::XlsxEdit;

use crate::error::ToolError;
use crate::policy::Operation;
use crate::types::ToolSpec;

/// The path operation for a `path` input field, if present.
pub(crate) fn path_op(
    input: &Value,
    ctx: &ToolContext,
    key: &str,
    make: fn(PathBuf) -> Operation,
) -> Vec<Operation> {
    match input.get(key).and_then(Value::as_str) {
        Some(p) if !p.trim().is_empty() => vec![make(ctx.resolve(p))],
        _ => Vec::new(),
    }
}

/// For search tools: the optional `path`, defaulting to the working directory.
pub(crate) fn search_op(input: &Value, ctx: &ToolContext) -> Vec<Operation> {
    match input.get("path").and_then(Value::as_str) {
        Some(p) if !p.trim().is_empty() => vec![Operation::Read(ctx.resolve(p))],
        _ => vec![Operation::Read(ctx.cwd.clone())],
    }
}

/// Environment a tool runs in.
#[derive(Debug, Clone)]
pub struct ToolContext {
    /// Directory relative paths and commands are resolved against.
    pub cwd: PathBuf,
    /// What the model can view. `read_file` refuses the rest with an
    /// explanation instead of sending data the API would reject.
    pub media: MediaSupport,
    /// Where a running call reports progress; set by the agent per call.
    progress: Option<Progress>,
    /// What `read_file` has shown in this conversation, shared by clones.
    reads: ReadLog,
    /// The boundary shell commands run inside, when the person or the company asks for one.
    pub sandbox: crate::sandbox::SandboxConfig,
}

/// Files `read_file` returned, with how they looked then, so reading the same
/// unchanged range again can say so instead of sending it all again.
#[derive(Debug, Clone, Default)]
pub(crate) struct ReadLog(Arc<Mutex<HashMap<ReadKey, ReadStamp>>>);

/// The file and the range (offset, limit) that was returned.
type ReadKey = (PathBuf, usize, usize);
/// How the file looked then: modified time and size.
type ReadStamp = (Option<std::time::SystemTime>, u64);

impl ReadLog {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<ReadKey, ReadStamp>> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[derive(Debug, Clone)]
struct Progress {
    tool_use_id: String,
    events: crate::event::EventSender,
}

/// Which attachments the model accepts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaSupport {
    pub images: bool,
    pub pdf: bool,
}

impl Default for MediaSupport {
    fn default() -> Self {
        Self { images: true, pdf: true }
    }
}

impl ToolContext {
    pub fn new(cwd: impl Into<PathBuf>) -> Self {
        Self { cwd: cwd.into(), media: MediaSupport::default(), progress: None, reads: ReadLog::default(), sandbox: crate::sandbox::SandboxConfig::default() }
    }

    /// A copy with its own read log, for a subagent: it has not seen what this
    /// conversation read.
    pub(crate) fn with_fresh_reads(&self) -> Self {
        Self { reads: ReadLog::default(), ..self.clone() }
    }

    /// Forgets what was read, when the conversation that held it is gone
    /// (compaction, rewind, a new conversation).
    pub fn forget_reads(&self) {
        self.reads.lock().clear();
    }

    /// True when this exact range of the file was already returned and the
    /// file has not changed since; otherwise records it as read now.
    pub(crate) fn already_read(&self, path: &Path, offset: usize, limit: usize, meta: &std::fs::Metadata) -> bool {
        let stamp = (meta.modified().ok(), meta.len());
        let key = (path.to_path_buf(), offset, limit);
        let mut log = self.reads.lock();
        if log.get(&key) == Some(&stamp) {
            return true;
        }
        log.insert(key, stamp);
        false
    }

    /// Takes back a record made by `already_read` when the read then failed.
    pub(crate) fn unrecord_read(&self, path: &Path, offset: usize, limit: usize) {
        self.reads.lock().remove(&(path.to_path_buf(), offset, limit));
    }

    /// A copy that reports progress of call `tool_use_id` to `events`.
    pub(crate) fn with_progress(&self, tool_use_id: String, events: crate::event::EventSender) -> Self {
        Self { progress: Some(Progress { tool_use_id, events }), ..self.clone() }
    }

    /// Streams output of the running call to the front-end, if anyone listens.
    pub(crate) fn report_output(&self, text: &str) {
        if let Some(p) = &self.progress
            && !text.is_empty()
        {
            let _ = p.events.send(crate::event::AgentEvent::ToolOutputDelta {
                id: p.tool_use_id.clone(),
                text: text.to_owned(),
            });
        }
    }

    /// Passes on an event of a subagent run by the current call.
    pub(crate) fn forward(&self, event: crate::event::AgentEvent) {
        if let Some(p) = &self.progress {
            let _ = p.events.send(crate::event::AgentEvent::SubagentEvent {
                task_id: p.tool_use_id.clone(),
                event: Box::new(event),
            });
        }
    }

    pub fn with_media(mut self, media: MediaSupport) -> Self {
        self.media = media;
        self
    }

    /// Runs shell commands inside `sandbox` (see [`crate::sandbox`]). Subagents get the same one.
    pub fn with_sandbox(mut self, sandbox: crate::sandbox::SandboxConfig) -> Self {
        self.sandbox = sandbox;
        self
    }

    pub fn resolve(&self, path: &str) -> PathBuf {
        let p = Path::new(path);
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.cwd.join(p)
        };
        // Rebuild from components so separators are uniform ("C:\a\src/x.rs"
        // becomes "C:\a\src\x.rs" on Windows); `.`/`..` stay for real_path.
        joined.components().collect()
    }
}

/// What a tool returns: text, plus optional images or PDFs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolOutput {
    pub text: String,
    pub attachments: Vec<crate::types::Attachment>,
}

impl ToolOutput {
    pub fn text(text: String) -> Self {
        Self { text, attachments: Vec::new() }
    }
}

#[async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// JSON Schema of the input object.
    fn input_schema(&self) -> Value;
    /// What this call would read, write or execute. The permission policy
    /// checks these before `call` runs. Return nothing only for calls with
    /// no side effects; invalid input may return nothing (`call` rejects it).
    fn operations(&self, input: &Value, ctx: &ToolContext) -> Vec<Operation>;
    /// Read-only calls may run in parallel with each other.
    fn is_read_only(&self) -> bool {
        false
    }
    /// Per-call version of [`Tool::is_read_only`], for tools whose input
    /// decides it.
    fn is_read_only_call(&self, _input: &Value) -> bool {
        self.is_read_only()
    }
    /// An event to emit after a successful call (e.g. an updated todo list).
    fn success_event(&self, _input: &Value) -> Option<crate::event::AgentEvent> {
        None
    }
    /// One-line description of a call, shown in logs and permission prompts.
    fn summarize(&self, input: &Value) -> String;
    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError>;
    /// Forgets what the tool kept from earlier calls, when a new conversation starts.
    fn reset(&self) {}
    /// Like [`Tool::call`], for tools that can also return images or PDFs.
    async fn call_rich(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.call(input, ctx).await.map(ToolOutput::text)
    }
}

/// Which tools a person's company role lets the agent use. A tool is permitted when no `deny` pattern
/// matches it and, if `allow` is not empty, one of its patterns does. A pattern is a tool name, `*`, or a
/// prefix ending in `*` (`github__*`). The same filter applies to subagents.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolFilter {
    pub allow: Vec<String>,
    pub deny: Vec<String>,
}

impl ToolFilter {
    pub fn new(allow: Vec<String>, deny: Vec<String>) -> Self {
        Self { allow, deny }
    }

    /// True when it permits everything: nothing is denied, and the allow list is empty or holds `*`.
    pub fn is_open(&self) -> bool {
        self.deny.is_empty() && (self.allow.is_empty() || self.allow.iter().any(|p| p == "*"))
    }

    pub fn permits(&self, tool: &str) -> bool {
        let hit = |p: &String| match p.strip_suffix('*') {
            Some(prefix) => tool.starts_with(prefix),
            None => p == tool,
        };
        !self.deny.iter().any(hit) && (self.allow.is_empty() || self.allow.iter().any(hit))
    }
}

/// Tools available to the agent, kept in name order so the tool list sent to
/// the model is stable between requests (good for prompt caching).
#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<&'static str, Arc<dyn Tool>>,
}

impl fmt::Debug for ToolRegistry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_set().entries(self.tools.keys()).finish()
    }
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    /// The built-in tools.
    pub fn with_defaults() -> Self {
        let mut r = Self::new();
        r.register(ReadFile);
        r.register(WriteFile);
        r.register(EditFile);
        let jobs = Arc::new(Jobs::default());
        r.register(Shell::new(jobs.clone()));
        r.register(ShellOutput::new(jobs.clone()));
        r.register(ShellKill::new(jobs));
        r.register(Glob);
        r.register(Grep);
        r.register(MultiEdit);
        r.register(TodoWrite);
        r.register(WebFetch);
        r.register(NotebookEdit);
        #[cfg(feature = "office")]
        {
            r.register(XlsxEdit);
            r.register(DocxEdit);
        }
        r
    }

    pub(crate) fn register_arc(&mut self, tool: Arc<dyn Tool>) {
        self.tools.insert(tool.name(), tool);
    }

    pub fn register(&mut self, tool: impl Tool + 'static) {
        self.tools.insert(tool.name(), Arc::new(tool));
    }

    pub fn get(&self, name: &str) -> Option<Arc<dyn Tool>> {
        self.tools.get(name).cloned()
    }

    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.tools.keys().copied()
    }

    /// Lets every tool forget what it kept from the last conversation (see [`Tool::reset`]).
    pub fn reset(&self) {
        for tool in self.tools.values() {
            tool.reset();
        }
    }

    /// Drops every tool the filter does not permit.
    pub fn retain_permitted(&mut self, filter: &ToolFilter) {
        if !filter.is_open() {
            self.tools.retain(|name, _| filter.permits(name));
        }
    }

    pub fn specs(&self) -> Vec<ToolSpec> {
        self.tools
            .values()
            .map(|t| ToolSpec {
                name: t.name().to_owned(),
                description: t.description().to_owned(),
                input_schema: t.input_schema(),
            })
            .collect()
    }
}

/// JSON Schema for `T`, without the meta fields the API does not need.
pub fn schema_for<T: JsonSchema>() -> Value {
    let mut v = serde_json::to_value(schemars::schema_for!(T))
        .unwrap_or_else(|_| serde_json::json!({ "type": "object" }));
    if let Some(obj) = v.as_object_mut() {
        obj.remove("$schema");
        obj.remove("title");
    }
    v
}

/// Deserializes tool input, turning serde's message into a model-readable error.
pub fn parse_input<T: DeserializeOwned>(tool: &'static str, input: Value) -> Result<T, ToolError> {
    serde_json::from_value(input).map_err(|e| ToolError::InvalidInput {
        tool,
        message: e.to_string(),
    })
}

pub(crate) fn str_field<'a>(input: &'a Value, key: &str) -> &'a str {
    input.get(key).and_then(Value::as_str).unwrap_or("")
}

/// Reads a bounded response body and reports whether there is more data.
async fn read_http_body(response: reqwest::Response, limit: usize) -> Result<(Vec<u8>, bool), reqwest::Error> {
    use futures_util::StreamExt as _;

    let mut bytes = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk?;
        let remaining = limit - bytes.len();
        if chunk.len() > remaining {
            bytes.extend_from_slice(&chunk[..remaining]);
            return Ok((bytes, true));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok((bytes, false))
}

/// Maximum text sent back to the model for one tool result before agent annotations.
pub(crate) const MAX_TOOL_OUTPUT_CHARS: usize = 30_000;

/// Cuts `s` to at most `max` characters (on a char boundary).
pub(crate) fn truncate_chars(s: &str, max: usize) -> &str {
    match s.char_indices().nth(max) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// Keeps the head and tail of long output, which is where errors usually are.
pub(crate) fn truncate_output(s: &str, max_chars: usize) -> String {
    let total = s.chars().count();
    if total <= max_chars {
        return s.to_owned();
    }
    let half = max_chars / 2;
    let head_end = s.char_indices().nth(half).map_or(s.len(), |(i, _)| i);
    let tail_start = s.char_indices().nth(total - half).map_or(s.len(), |(i, _)| i);
    format!(
        "{}\n\n... [{} characters truncated] ...\n\n{}",
        &s[..head_end],
        total - 2 * half,
        &s[tail_start..]
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn filter(allow: &[&str], deny: &[&str]) -> ToolFilter {
        ToolFilter::new(allow.iter().map(|s| (*s).to_owned()).collect(), deny.iter().map(|s| (*s).to_owned()).collect())
    }

    #[test]
    fn a_tool_filter_follows_the_tool_set() {
        assert!(ToolFilter::default().is_open() && ToolFilter::default().permits("anything"));
        assert!(filter(&["*"], &[]).is_open(), "allowing `*` with no deny is everything");
        assert!(!filter(&["*"], &["shell"]).is_open() && !filter(&["read_file"], &[]).is_open());
        let reader = filter(&["read_file", "grep"], &["shell"]);
        assert!(reader.permits("read_file") && reader.permits("grep"));
        assert!(!reader.permits("shell"), "not in the allow list");
        assert!(!reader.permits("write_file"));
        // A deny wins over an allow, and `*` and prefixes match.
        let dev = filter(&["*"], &["create_skill", "github__delete*"]);
        assert!(dev.permits("shell") && dev.permits("github__list"));
        assert!(!dev.permits("create_skill") && !dev.permits("github__delete_repo"));
        // Only denies: everything else stays.
        assert!(filter(&[], &["shell"]).permits("read_file"));
    }

    #[test]
    fn retaining_permitted_tools_drops_the_rest() {
        let mut r = ToolRegistry::with_defaults();
        r.retain_permitted(&filter(&["read_file", "glob", "grep"], &[]));
        assert_eq!(r.names().collect::<Vec<_>>(), ["glob", "grep", "read_file"]);
        let mut open = ToolRegistry::with_defaults();
        let before = open.names().count();
        open.retain_permitted(&ToolFilter::default());
        assert_eq!(open.names().count(), before);
    }

    #[test]
    fn registry_lists_tools_in_name_order() {
        let r = ToolRegistry::with_defaults();
        let names: Vec<_> = r.names().collect();
        let mut expected = vec!["edit_file", "glob", "grep", "multi_edit", "notebook_edit", "read_file", "shell", "shell_kill", "shell_output", "todo_write", "web_fetch", "write_file"];
        if cfg!(feature = "office") {
            expected.extend(["docx_edit", "xlsx_edit"]);
            expected.sort_unstable();
        }
        assert_eq!(names, expected);
        for spec in r.specs() {
            assert_eq!(spec.input_schema["type"], "object", "{}", spec.name);
            assert!(spec.input_schema.get("$schema").is_none());
        }
    }

    #[test]
    fn truncate_output_keeps_head_and_tail() {
        let s = "a".repeat(50) + &"b".repeat(50);
        let out = truncate_output(&s, 20);
        assert!(out.starts_with("aaaaaaaaaa\n"));
        assert!(out.ends_with("\nbbbbbbbbbb"));
        assert!(out.contains("[80 characters truncated]"));
    }

    #[test]
    fn invalid_input_names_the_tool() {
        #[derive(serde::Deserialize, Debug)]
        #[allow(dead_code)]
        struct In {
            path: String,
        }
        let err = parse_input::<In>("read_file", serde_json::json!({})).unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid input for tool `read_file`: missing field `path`"
        );
    }
}
