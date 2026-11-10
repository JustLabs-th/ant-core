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
}

impl Default for ContextLimits {
    fn default() -> Self {
        Self {
            window: 200_000,
            prune_at: 0.80,
            prune_to: 0.60,
            warn_at: 0.90,
            keep_recent_results: 4,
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
            ContentBlock::ToolResult { content, .. } => estimate_text(content),
            ContentBlock::Thinking { thinking, signature } => {
                estimate_text(thinking) + estimate_text(signature)
            }
            ContentBlock::RedactedThinking { data } => estimate_text(data),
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
        let ContentBlock::ToolResult { content, .. } = block else {
            continue;
        };
        seen += 1;
        let cost = estimate_text(content);
        if content == PRUNED_PLACEHOLDER || cost <= placeholder_cost {
            continue;
        }
        *content = PRUNED_PLACEHOLDER.to_owned();
        freed += cost - placeholder_cost;
        pruned += 1;
    }
    (pruned, freed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Role;

    fn result(content: &str) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t".into(),
                content: content.into(),
                is_error: false,
            }],
        }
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
