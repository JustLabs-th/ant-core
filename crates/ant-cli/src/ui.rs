//! Terminal rendering of agent events and errors.

use std::io::{self, Write};
use std::path::Path;

use ant_core::{AgentError, AgentEvent, LlmError, StopReason, TurnOutcome};

struct Style {
    dim: &'static str,
    bold: &'static str,
    cyan: &'static str,
    red: &'static str,
    yellow: &'static str,
    reset: &'static str,
}

const COLOR: Style = Style {
    dim: "\x1b[2m",
    bold: "\x1b[1m",
    cyan: "\x1b[36m",
    red: "\x1b[31m",
    yellow: "\x1b[33m",
    reset: "\x1b[0m",
};
const PLAIN: Style = Style {
    dim: "",
    bold: "",
    cyan: "",
    red: "",
    yellow: "",
    reset: "",
};

fn style() -> &'static Style {
    if std::env::var_os("NO_COLOR").is_some() {
        &PLAIN
    } else {
        &COLOR
    }
}

/// Prints events for one turn, keeping track of the cursor so tool lines
/// always start on a fresh line.
#[derive(Debug, Default)]
pub struct Renderer {
    mid_line: bool,
}

impl Renderer {
    pub fn render(&mut self, event: AgentEvent) {
        let s = style();
        let mut out = io::stdout().lock();
        let _ = match event {
            AgentEvent::TextDelta { text } => {
                self.mid_line = !text.ends_with('\n');
                out.write_all(text.as_bytes())
            }
            AgentEvent::ToolCallStarted { name, summary, .. } => {
                self.break_line(&mut out);
                writeln!(out, "{}● {}{}{} {summary}", s.cyan, s.bold, name, s.reset)
            }
            AgentEvent::ToolCallFinished {
                is_error,
                preview,
                duration_ms,
                ..
            } => {
                let (color, label) = if is_error { (s.red, "error") } else { (s.dim, "ok") };
                writeln!(
                    out,
                    "  {color}└ {label}{} {}({duration_ms} ms) {preview}{}",
                    s.reset, s.dim, s.reset
                )
            }
            AgentEvent::ToolCallDenied { .. } => {
                writeln!(out, "  {}└ denied{}", s.yellow, s.reset)
            }
            AgentEvent::StepUsage { .. } => Ok(()),
        };
        let _ = out.flush();
    }

    pub fn finish(&mut self) {
        let mut out = io::stdout().lock();
        self.break_line(&mut out);
        let _ = out.flush();
    }

    fn break_line(&mut self, out: &mut impl Write) {
        if self.mid_line {
            let _ = writeln!(out);
            self.mid_line = false;
        }
    }
}

pub fn print_outcome(outcome: &TurnOutcome) {
    let s = style();
    let u = &outcome.usage;
    println!(
        "{}[{} step{} · {} in / {} out tokens]{}",
        s.dim,
        outcome.steps,
        if outcome.steps == 1 { "" } else { "s" },
        u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens,
        u.output_tokens,
        s.reset
    );
    match outcome.stop_reason {
        StopReason::MaxTokens => println!(
            "{}warning: the reply was cut off at the output token limit; raise --max-tokens or ask it to continue{}",
            s.yellow, s.reset
        ),
        StopReason::Refusal => println!("{}note: the model declined this request{}", s.yellow, s.reset),
        _ => {}
    }
}

/// Prints an error as: message, each cause, a hint, and where to look next.
pub fn print_error(err: &anyhow::Error, log_dir: Option<&Path>) {
    let s = style();
    eprintln!("{}{}error:{} {err}", s.red, s.bold, s.reset);
    for cause in err.chain().skip(1) {
        eprintln!("  {}caused by:{} {cause}", s.dim, s.reset);
    }
    if let Some(hint) = hint(err) {
        eprintln!("  {}hint:{} {hint}", s.yellow, s.reset);
    }
    if let Some(id) = request_id(err) {
        eprintln!("  {}request id: {id}{}", s.dim, s.reset);
    }
    if let Some(dir) = log_dir {
        eprintln!("  {}details: {}{}", s.dim, dir.display(), s.reset);
    }
}

fn hint(err: &anyhow::Error) -> Option<&'static str> {
    err.chain().find_map(|e| {
        e.downcast_ref::<AgentError>()
            .and_then(AgentError::hint)
            .or_else(|| e.downcast_ref::<LlmError>().and_then(LlmError::hint))
    })
}

fn request_id(err: &anyhow::Error) -> Option<&str> {
    err.chain().find_map(|e| {
        e.downcast_ref::<AgentError>()
            .and_then(AgentError::request_id)
            .or_else(|| e.downcast_ref::<LlmError>().and_then(LlmError::request_id))
    })
}
