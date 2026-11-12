//! Context window accounting and pruning.
//!
//! There is no local tokenizer, so sizes are estimated and then calibrated
//! against the real token counts the API reports after every response.

use serde::Serialize;

use crate::types::{ContentBlock, Message, Usage};

/// Replaces the content of old tool results that were pruned.
pub const PRUNED_PLACEHOLDER: &str =
    "[tool output removed to save context; run the tool again if you need it]";

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ContextLimits {
    /// Model context window in tokens.
    pub window: u64,
    /// Start pruning when usage passes this fraction of the window.
    pub prune_at: f64,
    /// Prune down to this fraction of the window.
    pub prune_to: f64,
    /// Warn when usage is still above this fraction after pruning.
    pub warn_at: f64,
    /// The most recent tool results are never pruned.
    pub keep_recent_results: usize,
    /// When pruning is not enough, summarize the older conversation.
    pub auto_compact: bool,
}

impl Default for ContextLimits {
    fn default() -> Self {
        Self {
            window: 200_000,
            prune_at: 0.80,
            prune_to: 0.60,
            warn_at: 0.90,
            keep_recent_results: 4,
            auto_compact: true,
        }
    }
}

impl ContextLimits {
    pub(crate) fn tokens_at(&self, fraction: f64) -> u64 {
        // window is far below 2^52, so the f64 round-trip is exact enough.
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
        let t = (self.window as f64 * fraction) as u64;
        t
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ContextUsage {
    pub tokens: u64,
    pub window: u64,
}

impl ContextUsage {
    pub fn percent(&self) -> u64 {
        self.tokens
            .saturating_mul(100)
            .checked_div(self.window)
            .unwrap_or(0)
    }
}

/// Rough token count: ~4 ASCII bytes per token, one token per non-ASCII
/// character (Thai, CJK, emoji). Errs on the high side for non-English text.
pub fn estimate_text(s: &str) -> u64 {
    let (ascii, other) = s.chars().fold((0u64, 0u64), |(a, o), c| {
        if c.is_ascii() { (a + 1, o) } else { (a, o + 1) }
    });
    ascii.div_ceil(4) + other
}

const BLOCK_OVERHEAD: u64 = 8;

pub fn estimate_block(block: &ContentBlock) -> u64 {
    BLOCK_OVERHEAD
        + match block {
            ContentBlock::Text { text } => estimate_text(text),
            ContentBlock::ToolUse { name, input, .. } => {
                estimate_text(name) + estimate_text(&input.to_string())
            }
            ContentBlock::ToolResult { content, attachments, .. } => {
                estimate_text(content) + attachments.iter().map(estimate_attachment).sum::<u64>()
            }
            ContentBlock::Thinking { thinking, signature } => {
                estimate_text(thinking) + estimate_text(signature)
            }
            ContentBlock::RedactedThinking { data } => estimate_text(data),
            ContentBlock::Image { .. } => 1_600,
            ContentBlock::Document { source } => (source.data.len() as u64 * 3 / 4 / 50_000 + 1) * 1_500,
        }
}

/// Images cost about 1.6k tokens; a PDF about 1.5k per page, guessed from
/// its size (~50 KB per page).
fn estimate_attachment(a: &crate::types::Attachment) -> u64 {
    if a.is_pdf() {
        let bytes = a.data.len() as u64 * 3 / 4;
        (bytes / 50_000 + 1) * 1_500
    } else {
        1_600
    }
}

pub fn estimate_messages(messages: &[Message]) -> u64 {
    messages
        .iter()
        .flat_map(|m| m.content.iter())
        .map(estimate_block)
        .sum()
}

/// Calibrates estimates with real usage: remembers the real token total and
/// the estimate at that moment, then applies only the estimated *change*.
#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct ContextTracker {
    anchor: Option<(u64, u64)>, // (real tokens, estimate at that time)
}

impl ContextTracker {
    /// `usage` is from the latest response; `estimate` covers everything that
    /// request sent plus the response itself.
    pub fn record(&mut self, usage: &Usage, estimate: u64) {
        let real = usage.input_tokens
            + usage.cache_read_input_tokens
            + usage.cache_creation_input_tokens
            + usage.output_tokens;
        if real > 0 {
            self.anchor = Some((real, estimate));
        }
    }

    pub fn current(&self, estimate: u64) -> u64 {
        match self.anchor {
            Some((real, at)) => (real + estimate).saturating_sub(at),
            None => estimate,
        }
    }

    pub fn reset(&mut self) {
        self.anchor = None;
    }
}

/// Replaces old tool results with a placeholder, oldest first, until about
/// `to_free` tokens are freed. Returns (results pruned, tokens freed).
pub(crate) fn prune_tool_results(
    messages: &mut [Message],
    keep_recent: usize,
    to_free: u64,
) -> (usize, u64) {
    let total_results = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter(|b| matches!(b, ContentBlock::ToolResult { .. }))
        .count();
    let prunable = total_results.saturating_sub(keep_recent);
    let placeholder_cost = estimate_text(PRUNED_PLACEHOLDER);

    let (mut pruned, mut freed, mut seen) = (0, 0, 0);
    for block in messages.iter_mut().flat_map(|m| m.content.iter_mut()) {
        if freed >= to_free || seen >= prunable {
            break;
        }
        let ContentBlock::ToolResult { content, attachments, .. } = block else {
            continue;
        };
        seen += 1;
        let cost = estimate_text(content) + attachments.iter().map(estimate_attachment).sum::<u64>();
        if (content == PRUNED_PLACEHOLDER && attachments.is_empty()) || cost <= placeholder_cost {
            continue;
        }
        *content = PRUNED_PLACEHOLDER.to_owned();
        attachments.clear();
        freed += cost - placeholder_cost;
        pruned += 1;
    }
    (pruned, freed)
}

/// A message the user typed (not tool results).
fn is_user_prompt(m: &Message) -> bool {
    m.role == crate::types::Role::User
        && m.content.iter().any(|b| matches!(b, ContentBlock::Text { .. }))
        && !m.content.iter().any(|b| matches!(b, ContentBlock::ToolResult { .. }))
}

/// Where to cut history for compaction: everything before the returned
/// index is summarized, the rest is kept word for word. The kept part
/// starts at the last user prompt when that fits in `max_tail` tokens;
/// otherwise everything is summarized.
pub(crate) fn compaction_split(messages: &[Message], max_tail: u64) -> usize {
    match messages.iter().rposition(is_user_prompt) {
        Some(i) if i > 0 && estimate_messages(&messages[i..]) <= max_tail => i,
        _ => messages.len(),
    }
}

/// Tools whose inputs carry file contents that are already on disk once the
/// call succeeded, so keeping them in history only costs tokens.
const COMPACTABLE_TOOLS: &[&str] = &["write_file", "edit_file", "multi_edit"];

/// Strings in a compactable input shorter than this are kept as they are.
const COMPACT_MIN_CHARS: usize = 400;

fn compacted_marker(s: &str) -> String {
    format!(
        "[{} lines omitted from history; the change was applied — read the file to see it]",
        s.lines().count().max(1)
    )
}

fn is_compacted(s: &str) -> bool {
    s.starts_with('[') && s.ends_with("read the file to see it]")
}

/// Whether a write's text holds the history placeholder. Models sometimes copy
/// it from an earlier, compacted call instead of writing the real content,
/// which would put the placeholder on disk.
pub(crate) fn holds_history_marker(s: &str) -> bool {
    s.contains("lines omitted from history; the change was applied")
}

/// The refusal for such a write.
pub(crate) const HISTORY_MARKER_REFUSAL: &str = "the text contains `[N lines omitted from \
    history; the change was applied — read the file to see it]`. That is a placeholder ant puts \
    in the conversation for old writes, not file content, and nothing was written. Write the \
    real, complete content.";

/// Replaces long strings in `v` with a marker. Returns tokens freed.
fn compact_value(v: &mut serde_json::Value) -> u64 {
    match v {
        serde_json::Value::String(s) if s.chars().count() >= COMPACT_MIN_CHARS && !is_compacted(s) => {
            let marker = compacted_marker(s);
            let freed = estimate_text(s).saturating_sub(estimate_text(&marker));
            *s = marker;
            freed
        }
        serde_json::Value::Array(items) => items.iter_mut().map(compact_value).sum(),
        serde_json::Value::Object(map) => map.values_mut().map(compact_value).sum(),
        _ => 0,
    }
}

/// Shrinks the inputs of old, successful file-writing tool calls (the file
/// contents are on disk; the model can read them back). The most recent
/// `keep_recent` tool calls are left alone. Returns (calls compacted, tokens freed).
pub(crate) fn compact_tool_inputs(messages: &mut [Message], keep_recent: usize) -> (usize, u64) {
    use std::collections::HashSet;
    let succeeded: HashSet<String> = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter_map(|b| match b {
            ContentBlock::ToolResult { tool_use_id, is_error: false, .. } => Some(tool_use_id.clone()),
            _ => None,
        })
        .collect();
    let total_uses = messages
        .iter()
        .flat_map(|m| m.content.iter())
        .filter(|b| matches!(b, ContentBlock::ToolUse { .. }))
        .count();
    let eligible = total_uses.saturating_sub(keep_recent);

    let (mut calls, mut freed, mut seen) = (0, 0, 0);
    for block in messages.iter_mut().flat_map(|m| m.content.iter_mut()) {
        let ContentBlock::ToolUse { id, name, input } = block else {
            continue;
        };
        seen += 1;
        if seen > eligible {
            break;
        }
        if !COMPACTABLE_TOOLS.contains(&name.as_str()) || !succeeded.contains(id.as_str()) {
            continue;
        }
        let f = compact_value(input);
        if f > 0 {
            calls += 1;
            freed += f;
        }
    }
    (calls, freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Role;

    fn use_and_result(id: &str, name: &str, input: serde_json::Value, is_error: bool) -> [Message; 2] {
        [
            Message {
                role: Role::Assistant,
                content: vec![ContentBlock::ToolUse { id: id.into(), name: name.into(), input }],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: id.into(),
                    content: "ok".into(),
                    is_error,
                    attachments: Vec::new(),
                }],
            },
        ]
    }

    #[test]
    fn compacts_old_successful_writes_only() {
        let body = "fn f() {}\n".repeat(100);
        let mut msgs: Vec<Message> = [
            use_and_result("a", "write_file", serde_json::json!({"path": "a.rs", "content": body}), false),
            use_and_result("b", "write_file", serde_json::json!({"path": "b.rs", "content": body}), true),
            use_and_result("c", "read_file", serde_json::json!({"path": body}), false),
            use_and_result("d", "multi_edit", serde_json::json!({"path": "d.rs", "edits": [{"old_string": body, "new_string": "x"}]}), false),
            use_and_result("e", "write_file", serde_json::json!({"path": "e.rs", "content": body}), false),
        ]
        .into_iter()
        .flatten()
        .collect();
        let (n, freed) = compact_tool_inputs(&mut msgs, 1);
        assert_eq!(n, 2); // a and d; b failed, c is not a write, e is recent
        assert!(freed > 400);
        let input = |i: usize| match &msgs[i].content[0] {
            ContentBlock::ToolUse { input, .. } => input.clone(),
            _ => unreachable!(),
        };
        assert_eq!(input(0)["path"], "a.rs");
        assert!(input(0)["content"].as_str().unwrap().starts_with("[100 lines omitted"));
        assert_eq!(input(2)["content"].as_str().unwrap(), body);
        assert_eq!(input(6)["edits"][0]["new_string"], "x");
        assert_eq!(input(8)["content"].as_str().unwrap(), body);
        // Running again changes nothing.
        assert_eq!(compact_tool_inputs(&mut msgs, 1), (0, 0));
    }

    fn result(content: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t".into(),
                content: content.into(),
                is_error: false,
                attachments: Vec::new(),
            }],
        }
    }

    #[test]
    fn compaction_keeps_the_last_turn_when_it_fits() {
        let user = |t: &str| Message::user_text(t);
        let asst = |t: &str| Message { role: Role::Assistant, content: vec![ContentBlock::Text { text: t.into() }] };
        let msgs = vec![user("one"), asst("a"), result("r"), asst("b"), user("two"), asst("c")];
        assert_eq!(compaction_split(&msgs, 1000), 4);
        assert_eq!(compaction_split(&msgs, 1), 6, "tail too big: summarize everything");
        // One long turn: no later prompt to keep.
        assert_eq!(compaction_split(&msgs[..4], 1000), 4);
    }

    #[test]
    fn estimates_ascii_and_thai() {
        assert_eq!(estimate_text("abcdefgh"), 2);
        assert_eq!(estimate_text("สวัสดี"), 6);
    }

    #[test]
    fn tracker_applies_estimated_change_to_real_count() {
        let mut t = ContextTracker::default();
        assert_eq!(t.current(100), 100);
        let usage = Usage { input_tokens: 900, output_tokens: 100, ..Usage::default() };
        t.record(&usage, 500);
        assert_eq!(t.current(500), 1000);
        assert_eq!(t.current(700), 1200);
        assert_eq!(t.current(300), 800); // after pruning
    }

    #[test]
    fn prunes_oldest_results_and_keeps_recent() {
        let big = "x".repeat(4000);
        let mut msgs = vec![result(&big), result(&big), result(&big)];
        let (n, freed) = prune_tool_results(&mut msgs, 1, u64::MAX);
        assert_eq!(n, 2);
        assert!(freed > 1500);
        let contents: Vec<_> = msgs
            .iter()
            .map(|m| match &m.content[0] {
                ContentBlock::ToolResult { content, .. } => content.len(),
                _ => 0,
            })
            .collect();
        assert_eq!(contents, [PRUNED_PLACEHOLDER.len(), PRUNED_PLACEHOLDER.len(), 4000]);
    }

    #[test]
    fn prune_stops_once_enough_is_freed() {
        let big = "x".repeat(4000);
        let mut msgs = vec![result(&big), result(&big), result(&big)];
        let (n, _) = prune_tool_results(&mut msgs, 0, 10);
        assert_eq!(n, 1);
    }
}
