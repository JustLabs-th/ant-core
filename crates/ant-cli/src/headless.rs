//! `--output json`: one JSON object per line on stdout, for scripts.
//!
//! Every agent event is printed as it happens (`{"type": "text_delta", ...}`,
//! `{"type": "tool_call_started", ...}` and so on), then one final line:
//!
//! ```json
//! {"type": "result", "ok": true, "reply": "...", "stop_reason": "end_turn",
//!  "steps": 3, "usage": {...}, "cost": 0.0012, "session_id": "..."}
//! ```
//!
//! or `{"type": "result", "ok": false, "error": "..."}`, with exit code 1.
//! Notes and warnings go to stderr, so stdout is always valid JSON lines.

use std::io::Write;

use anyhow::Result;
use ant_core::{Agent, AgentEvent, CancellationToken, Pricing, error_chain, expand_mentions};
use serde_json::json;
use tokio::sync::mpsc;

fn line(value: &serde_json::Value) {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{value}");
    let _ = out.flush();
}

fn event(e: &AgentEvent) {
    match serde_json::to_value(e) {
        Ok(v) => line(&v),
        Err(err) => tracing::warn!(error = %err, "could not encode an event"),
    }
}

pub async fn run(agent: &mut Agent, prompt: &str, pricing: Option<&Pricing>) -> Result<()> {
    let ctx = agent.tool_context();
    let expanded = expand_mentions(prompt, &ctx.cwd, ctx.media);
    for note in &expanded.notes {
        eprintln!("note: {note}");
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let result = {
        let turn = agent.run_turn_with(expanded.content, &tx, &cancel);
        tokio::pin!(turn);
        loop {
            tokio::select! {
                biased;
                Some(e) = rx.recv() => event(&e),
                r = &mut turn => break r,
                _ = tokio::signal::ctrl_c(), if !cancel.is_cancelled() => cancel.cancel(),
            }
        }
    };
    while let Ok(e) = rx.try_recv() {
        event(&e);
    }

    match result {
        Ok(outcome) => {
            line(&json!({
                "type": "result",
                "ok": true,
                "reply": agent.last_reply().unwrap_or_default(),
                "stop_reason": outcome.stop_reason,
                "steps": outcome.steps,
                "usage": outcome.usage,
                "cost": pricing.map(|p| p.cost(&outcome.usage)),
                "context_percent": outcome.context.percent(),
                "session_id": agent.session_id(),
            }));
            Ok(())
        }
        Err(err) => {
            let message = error_chain(&err);
            line(&json!({"type": "result", "ok": false, "error": message, "session_id": agent.session_id()}));
            Err(err.into())
        }
    }
}
