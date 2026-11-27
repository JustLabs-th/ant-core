//! Terminal rendering of agent events and errors.

use std::collections::HashMap;
use std::io::{self, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use ant_core::{
    AgentError, AgentEvent, CheckpointInfo, ContextUsage, CustomDefinitions, McpManager, Pricing, Usage, RewindReport, LlmError, SessionSummary, SkillSet, StopReason, TodoStatus,
    TurnOutcome,
};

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
    in_thinking: bool,
    /// Id of the tool call whose `●` line was printed last. Parallel calls
    /// can finish in any order; a result for another call names its tool.
    last_started: Option<String>,
    /// A step finished; the next step's text starts on a new line.
    step_ended: bool,
    /// Tool input being streamed, per call id: (json so far, announced).
    inputs: HashMap<String, (String, bool)>,
    /// Live output per running call.
    outputs: HashMap<String, LiveOutput>,
}

/// Live tool output: only the first lines are shown, the rest counted.
#[derive(Debug, Default)]
struct LiveOutput {
    partial: String,
    shown: usize,
    hidden: usize,
}

/// Lines of live output shown per tool call.
const LIVE_LINES: usize = 12;
/// Tools whose streamed input names a file being written.
const WRITING_TOOLS: &[&str] = &["write_file", "edit_file", "multi_edit", "notebook_edit", "xlsx_edit", "docx_edit"];

/// The `path` value once it is complete in partial JSON.
fn partial_path(json: &str) -> Option<String> {
    let at = json.find("\"path\"")?;
    let rest = json[at + 6..].trim_start().strip_prefix(':')?.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    Some(rest[..end].replace("\\\\", "\\"))
}

impl Renderer {
    pub fn render(&mut self, event: AgentEvent) {
        let s = style();
        let mut out = io::stdout().lock();
        if let AgentEvent::ThinkingDelta { text } = &event {
            if !self.in_thinking {
                self.break_line(&mut out);
                let _ = write!(out, "{}✻ ", s.dim);
                self.in_thinking = true;
            }
            let _ = out.write_all(text.as_bytes());
            self.mid_line = !text.ends_with('\n');
            let _ = out.flush();
            return;
        }
        self.end_thinking(&mut out);
        let _ = match event {
            AgentEvent::ThinkingDelta { .. } => Ok(()),
            AgentEvent::TextDelta { text } => {
                if std::mem::take(&mut self.step_ended) {
                    self.break_line(&mut out);
                }
                self.mid_line = !text.ends_with('\n');
                out.write_all(text.as_bytes())
            }
            AgentEvent::ToolInputDelta { id, name, partial_json } => {
                let entry = self.inputs.entry(id).or_default();
                entry.0.push_str(&partial_json);
                if !entry.1 && WRITING_TOOLS.contains(&name.as_str()) {
                    if let Some(path) = partial_path(&entry.0) {
                        entry.1 = true;
                        self.break_line(&mut out);
                        let _ = writeln!(out, "{}  … writing {path}{}", s.dim, s.reset);
                    }
                }
                Ok(())
            }
            AgentEvent::ToolOutputDelta { id, text } => {
                self.break_line(&mut out);
                let live = self.outputs.entry(id).or_default();
                live.partial.push_str(&text);
                let mut printed = String::new();
                while let Some(nl) = live.partial.find('\n') {
                    let line: String = live.partial.drain(..=nl).collect();
                    if live.shown < LIVE_LINES {
                        live.shown += 1;
                        printed.push_str(&format!("{}  │ {}{}\n", s.dim, line.trim_end(), s.reset));
                    } else {
                        live.hidden += 1;
                    }
                }
                out.write_all(printed.as_bytes())
            }
            AgentEvent::SubagentEvent { event, .. } => {
                let line = match *event {
                    AgentEvent::ToolCallStarted { name, summary, .. } => Some(format!("{}  ↳ {name} {summary}{}", s.dim, s.reset)),
                    AgentEvent::ToolCallFinished { name, is_error: true, preview, .. } => {
                        Some(format!("{}  ↳ {name} error: {preview}{}", s.red, s.reset))
                    }
                    AgentEvent::ToolCallDenied { name, reason, .. } => {
                        Some(format!("{}  ↳ {name} not run: {reason}{}", s.yellow, s.reset))
                    }
                    _ => None,
                };
                match line {
                    Some(l) => {
                        self.break_line(&mut out);
                        writeln!(out, "{l}")
                    }
                    None => Ok(()),
                }
            }
            AgentEvent::ToolCallStarted { id, name, summary } => {
                self.inputs.remove(&id);
                self.break_line(&mut out);
                self.last_started = Some(id);
                writeln!(out, "{}● {}{}{} {summary}", s.cyan, s.bold, name, s.reset)
            }
            AgentEvent::ToolCallFinished {
                id,
                name,
                is_error,
                preview,
                duration_ms,
            } => {
                if let Some(live) = self.outputs.remove(&id) {
                    let rest = live.partial.trim_end();
                    let mut hidden = live.hidden;
                    if !rest.is_empty() {
                        if live.shown < LIVE_LINES {
                            let _ = writeln!(out, "{}  │ {rest}{}", s.dim, s.reset);
                        } else {
                            hidden += 1;
                        }
                    }
                    if hidden > 0 {
                        let _ = writeln!(out, "{}  │ … {hidden} more line{}{}", s.dim, if hidden == 1 { "" } else { "s" }, s.reset);
                    }
                }
                let (color, label) = if is_error { (s.red, "error") } else { (s.dim, "ok") };
                let who = if self.last_started.as_deref() == Some(id.as_str()) {
                    String::new()
                } else {
                    format!("{name} ")
                };
                self.last_started = None;
                writeln!(
                    out,
                    "  {color}└ {who}{label}{} {}({duration_ms} ms) {preview}{}",
                    s.reset, s.dim, s.reset
                )
            }
            AgentEvent::TodosUpdated { items } => {
                self.break_line(&mut out);
                let mut text = String::new();
                for item in &items {
                    let (mark, color) = match item.status {
                        TodoStatus::Completed => ("☑", s.dim),
                        TodoStatus::InProgress => ("◐", s.bold),
                        TodoStatus::Pending => ("☐", ""),
                    };
                    text.push_str(&format!("  {color}{mark} {}{}\n", item.content, s.reset));
                }
                out.write_all(text.as_bytes())
            }
            AgentEvent::ToolCallDenied { reason, .. } => {
                writeln!(out, "  {}└ not run: {reason}{}", s.yellow, s.reset)
            }
            AgentEvent::StepUsage { .. } => {
                self.step_ended = true;
                Ok(())
            }
            AgentEvent::ContextPruned {
                results,
                tokens_before,
                tokens_after,
            } => {
                self.break_line(&mut out);
                writeln!(
                    out,
                    "{}(removed {results} old tool output{} to save context: ~{} → ~{} tokens){}",
                    s.dim,
                    if results == 1 { "" } else { "s" },
                    tokens_before,
                    tokens_after,
                    s.reset
                )
            }
            AgentEvent::ContextCompacted { messages, tokens_before, tokens_after } => {
                self.break_line(&mut out);
                writeln!(
                    out,
                    "{}(summarized {messages} earlier messages to save context: ~{tokens_before} → ~{tokens_after} tokens){}",
                    s.dim, s.reset
                )
            }
            AgentEvent::Warning { message } => {
                self.break_line(&mut out);
                writeln!(out, "{}warning:{} {message}", s.yellow, s.reset)
            }
        };
        let _ = out.flush();
    }

    pub fn finish(&mut self) {
        let mut out = io::stdout().lock();
        self.end_thinking(&mut out);
        self.break_line(&mut out);
        let _ = out.flush();
    }

    fn end_thinking(&mut self, out: &mut impl Write) {
        if self.in_thinking {
            let _ = write!(out, "{}", style().reset);
            self.in_thinking = false;
            self.break_line(out);
        }
    }

    fn break_line(&mut self, out: &mut impl Write) {
        if self.mid_line {
            let _ = writeln!(out);
            self.mid_line = false;
        }
    }
}

/// `1.2345` for small amounts, `12.35` for larger ones.
fn money(amount: f64) -> String {
    if amount < 1.0 { format!("{amount:.4}") } else { format!("{amount:.2}") }
}

pub fn print_outcome(outcome: &TurnOutcome, pricing: Option<&Pricing>) {
    let s = style();
    let u = &outcome.usage;
    let cost = pricing.map(|p| format!(" · cost {}", money(p.cost(u)))).unwrap_or_default();
    println!(
        "{}[{} step{} · {} in / {} out tokens{cost} · context {}%]{}",
        s.dim,
        outcome.steps,
        if outcome.steps == 1 { "" } else { "s" },
        u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens,
        u.output_tokens,
        outcome.context.percent(),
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

pub fn print_context(usage: ContextUsage) {
    println!(
        "context: ~{} of {} tokens ({}%)",
        usage.tokens,
        usage.window,
        usage.percent()
    );
}

pub fn print_cost(u: &Usage, pricing: Option<&Pricing>) {
    println!(
        "tokens: {} input ({} from cache, {} written to cache) · {} output",
        u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens,
        u.cache_read_input_tokens,
        u.cache_creation_input_tokens,
        u.output_tokens
    );
    match pricing {
        Some(p) => println!("cost: {} (from the prices in settings.json, subagents included)", money(p.cost(u))),
        None => println!(
            "cost: unknown. Add your provider's prices per million tokens to ~/.ant/settings.json, e.g. \
             \"pricing\": {{\"input\": 3.0, \"output\": 15.0, \"cache_read\": 0.3}}"
        ),
    }
}

pub fn print_custom(custom: &CustomDefinitions) {
    let s = style();
    if custom.commands.is_empty() && custom.agents.is_empty() {
        println!(
            "no custom commands or subagents. Add Markdown files to ~/.ant/commands/ or .ant/commands/ \
             (use $ARGUMENTS for the text after the command), and to ~/.ant/agents/ or .ant/agents/ \
             (with a `description:` in frontmatter)"
        );
    }
    for c in &custom.commands {
        let d = if c.description.is_empty() { c.body.lines().next().unwrap_or("") } else { &c.description };
        println!("{}/{}{}  {}({}){}  {d}", s.bold, c.name, s.reset, s.dim, c.source, s.reset);
    }
    for a in &custom.agents {
        let tools = a.tools.as_ref().map_or_else(|| "default tools".to_owned(), |t| t.join(", "));
        println!("{}{}{} {}(subagent, {}; {tools}){}  {}", s.bold, a.name, s.reset, s.dim, a.source, s.reset, a.description);
    }
    for p in &custom.problems {
        println!("{}warning:{} {p}", s.yellow, s.reset);
    }
}

pub fn print_mcp(mcp: &McpManager) {
    let s = style();
    if mcp.servers.is_empty() && mcp.failures.is_empty() {
        println!(
            "no MCP servers. Add them to ~/.ant/settings.json, e.g. \
             \"mcp_servers\": {{\"files\": {{\"command\": \"npx\", \"args\": [\"-y\", \"@modelcontextprotocol/server-filesystem\", \".\"]}}}}"
        );
        return;
    }
    for server in &mcp.servers {
        println!("{}{}{}  {}({} tools){}", s.bold, server.name, s.reset, s.dim, server.tools.len(), s.reset);
        for tool in &server.tools {
            println!("  {tool}");
        }
    }
    for (name, reason) in &mcp.failures {
        println!("{}{name}{}  {}not available:{} {reason}", s.bold, s.reset, s.red, s.reset);
    }
}

pub fn print_checkpoints(list: &[CheckpointInfo]) {
    if list.is_empty() {
        println!("nothing to rewind yet");
        return;
    }
    let s = style();
    for c in list {
        let files = match c.files_changed {
            0 => "no files changed".to_owned(),
            1 => "1 file changed".to_owned(),
            n => format!("{n} files changed"),
        };
        let note = if c.restores_conversation { "" } else { " · files only (conversation was summarized)" };
        println!("{}{:>3}{}  {}  {}({files}{note}){}", s.bold, c.index, s.reset, c.title, s.dim, s.reset);
    }
    println!(
        "{}/rewind <n> undoes turn n and every turn after it (files changed by tools, and the conversation). \
         Changes made by shell commands are not undone.{}",
        s.dim, s.reset
    );
}

pub fn print_rewind(r: &RewindReport) {
    let s = style();
    println!("rewound {} turn{}", r.turns, if r.turns == 1 { "" } else { "s" });
    for p in &r.restored {
        println!("  {}restored{} {}", s.dim, s.reset, p.display());
    }
    for p in &r.deleted {
        println!("  {}deleted{}  {}", s.dim, s.reset, p.display());
    }
    for (p, why) in &r.failed {
        println!("  {}not restored{} {}: {why}", s.red, s.reset, p.display());
    }
    if !r.conversation_restored {
        println!(
            "  {}the conversation was left as it is (that part was summarized earlier){}",
            s.yellow, s.reset
        );
    }
}

pub fn print_skills(skills: &SkillSet) {
    let s = style();
    if skills.is_empty() {
        println!("no skills installed; add folders with a SKILL.md to ~/.ant/skills/ or .ant/skills/");
        return;
    }
    for skill in &skills.skills {
        println!(
            "{}/{}{}  {}({}){}  {}",
            s.bold, skill.name, s.reset, s.dim, skill.source, s.reset, skill.description
        );
    }
    for problem in &skills.problems {
        println!("{}warning:{} {problem}", s.yellow, s.reset);
    }
}

pub fn print_sessions(sessions: &[SessionSummary], current: Option<&str>) {
    if sessions.is_empty() {
        println!("no saved sessions yet");
        return;
    }
    let s = style();
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs());
    for summary in sessions.iter().take(15) {
        let marker = if Some(summary.id.as_str()) == current { "*" } else { " " };
        let title = if summary.title.is_empty() { "(empty)" } else { &summary.title };
        println!(
            "{marker} {}{}{}  {}{:>8} · {:>3} msgs{}  {title}",
            s.bold,
            summary.id,
            s.reset,
            s.dim,
            ago(now.saturating_sub(summary.updated_at)),
            summary.message_count,
            s.reset
        );
    }
    if sessions.len() > 15 {
        println!("{}… and {} older{}", s.dim, sessions.len() - 15, s.reset);
    }
    println!("{}resume with /resume <id>{}", s.dim, s.reset);
}

fn ago(secs: u64) -> String {
    match secs {
        0..60 => "just now".to_owned(),
        60..3600 => format!("{}m ago", secs / 60),
        3600..86_400 => format!("{}h ago", secs / 3600),
        _ => format!("{}d ago", secs / 86_400),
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

#[cfg(test)]
mod tests {
    use super::partial_path;

    #[test]
    fn finds_the_path_once_it_is_complete() {
        assert_eq!(partial_path(r#"{"path": "src/a"#), None);
        assert_eq!(partial_path(r#"{"path": "src/a.rs", "con"#).as_deref(), Some("src/a.rs"));
        assert_eq!(partial_path(r#"{"path":"C:\\x\\y.rs""#).as_deref(), Some(r"C:\x\y.rs"));
    }
}
