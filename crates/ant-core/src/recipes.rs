//! Finds work that repeats across a project's sessions, to suggest as skills.
//!
//! Every user message starts a turn; each tool call in it becomes a coarse
//! step ("write .py", "run python", "HTTP request"). A run of 3–6 steps seen
//! in two or more turns is a candidate: doing it from a skill skips the
//! trial and error of working it out again. Timing lines (ant 0.3.2+) give
//! how long it took.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use serde::Serialize;
use serde_json::Value;

const MIN_LEN: usize = 2;
const MAX_LEN: usize = 6;
const MAX_SUGGESTIONS: usize = 6;
/// Steps that say nothing about the work itself.
const IGNORED_TOOLS: &[&str] = &["todo_write", "ask_user", "skill", "remember_lesson"];

/// A run of steps done in several turns.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Suggestion {
    /// The steps, e.g. `["write .py", "run python", "read .txt"]`.
    pub steps: Vec<String>,
    /// Turns it appeared in.
    pub times: usize,
    /// The user's message of each of those turns (shortened).
    pub prompts: Vec<String>,
    /// The calls of the first time it appeared, as `tool: what` (secrets masked).
    pub example: Vec<String>,
    /// Average tool calls one occurrence took, including repeats squeezed out of `steps`.
    pub calls: f64,
    /// Average seconds one occurrence took (model and tools), when timing lines exist.
    pub seconds: Option<f64>,
}

#[derive(Debug, Default)]
struct Turn {
    prompt: String,
    /// (step, original call summary, tool_use_id)
    calls: Vec<(String, String, String)>,
}

/// Masks passwords in command lines before they are shown.
fn mask(s: &str) -> String {
    static RE: std::sync::LazyLock<Option<regex::Regex>> =
        std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)((?:^|\s)-p\s+|password\s*=\s*|pwd\s*=\s*)[^\s;'\x22]+").ok());
    match RE.as_ref() {
        Some(re) => re.replace_all(s, "$1***").into_owned(),
        None => s.to_owned(),
    }
}

/// The coarse step a call stands for, or None for calls that are not work.
fn step_of(name: &str, input: &Value) -> Option<String> {
    if IGNORED_TOOLS.contains(&name) {
        return None;
    }
    let file_kind = |key: &str| {
        let p = input.get(key).and_then(Value::as_str).unwrap_or("");
        Path::new(p)
            .extension()
            .and_then(|e| e.to_str())
            .map_or_else(|| "file".to_owned(), |e| format!(".{}", e.to_lowercase()))
    };
    if name == "shell" && is_looking(input.get("command").and_then(Value::as_str).unwrap_or("")) {
        return None;
    }
    Some(match name {
        "read_file" => format!("read {}", file_kind("path")),
        "write_file" => format!("write {}", file_kind("path")),
        "edit_file" | "multi_edit" => format!("edit {}", file_kind("path")),
        "shell" => format!("run {}", command_kind(input.get("command").and_then(Value::as_str).unwrap_or(""))),
        "shell_output" => "check background command".to_owned(),
        other => other.to_owned(),
    })
}

/// Commands that only show files or folders; like reading, they are not a procedure step.
fn is_looking(cmd: &str) -> bool {
    let c = cmd.to_lowercase();
    // The first piece that is not `cd x` / `Start-Sleep n`.
    let first = c
        .split(';')
        .map(str::trim)
        .find(|p| !p.is_empty() && !p.starts_with("cd ") && !p.starts_with("start-sleep"))
        .unwrap_or("");
    ["get-content", "get-item", "get-childitem", "select-string", "test-path", "type ", "cat ", "ls", "dir", "write-host"]
        .iter()
        .any(|w| first.starts_with(w))
}

/// What a shell command does, roughly: its program, ignoring paths and arguments.
fn command_kind(cmd: &str) -> String {
    let c = cmd.trim().to_lowercase();
    // Leading `cd x;` / `Start-Sleep n;` / `$x = ` say nothing about the work.
    let mut rest = c.as_str();
    loop {
        let t = rest.trim_start();
        if let Some(r) = t.strip_prefix("cd ").or_else(|| t.strip_prefix("start-sleep ")) {
            rest = r.split_once(';').map_or("", |(_, after)| after);
        } else {
            rest = t;
            break;
        }
    }
    for (needle, kind) in [
        ("invoke-webrequest", "HTTP request"),
        ("invoke-restmethod", "HTTP request"),
        ("curl ", "HTTP request"),
        ("sqlcmd", "sqlcmd"),
        ("ssh ", "ssh"),
    ] {
        if rest.contains(needle) {
            return kind.to_owned();
        }
    }
    // PowerShell's call operator `& prog` runs `prog`.
    let rest = rest.trim_start().strip_prefix('&').unwrap_or(rest);
    let words: Vec<&str> = rest.split_whitespace().collect();
    match words.as_slice() {
        ["npx", "--yes", p, ..] | ["npx", "-y", p, ..] | ["npx", p, ..] => format!("npx {p}"),
        ["npm", "run", s, ..] => format!("npm run {s}"),
        ["npm", s, ..] => format!("npm {s}"),
        [first, ..] => first.trim_start_matches('&').trim_matches('"').rsplit(['\\', '/']).next().unwrap_or(first).to_owned(),
        [] => "command".to_owned(),
    }
}

fn summary_of(name: &str, input: &Value) -> String {
    let what = input
        .get("command")
        .or_else(|| input.get("path"))
        .or_else(|| input.get("pattern"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let what: String = what.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(120).collect();
    format!("{name}: {}", mask(&what))
}

/// Reads the turns of every session started in `cwd`, and the time of each call.
fn read_turns(sessions: &Path, cwd: &Path) -> (Vec<Turn>, HashMap<String, f64>) {
    let mut turns = Vec::new();
    let mut ms: HashMap<String, f64> = HashMap::new();
    let Ok(entries) = std::fs::read_dir(sessions) else { return (turns, ms) };
    let mut files: Vec<_> = entries.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "jsonl")).collect();
    files.sort();
    for file in files {
        let Ok(text) = std::fs::read_to_string(&file) else { continue };
        let mut lines = text.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok());
        let Some(meta) = lines.next() else { continue };
        let same_dir = meta.get("cwd").and_then(Value::as_str).is_some_and(|c| {
            crate::workspace::display_path(Path::new(c)).to_lowercase() == crate::workspace::display_path(cwd).to_lowercase()
        });
        if !same_dir {
            continue;
        }
        for line in lines {
            match line.get("type").and_then(Value::as_str) {
                Some("timing") => {
                    let ids: Vec<&str> = line["tool_use_ids"].as_array().map(|a| a.iter().filter_map(Value::as_str).collect()).unwrap_or_default();
                    let t = line["ms"].as_f64().unwrap_or(0.0);
                    let share = if line["kind"] == "model" { t / ids.len().max(1) as f64 } else { t };
                    for id in ids {
                        *ms.entry(id.to_owned()).or_default() += share;
                    }
                }
                Some("message") => {
                    let m = &line["message"];
                    let Some(blocks) = m["content"].as_array() else { continue };
                    for b in blocks {
                        match b["type"].as_str() {
                            Some("text") if m["role"] == "user" => {
                                let p = b["text"].as_str().unwrap_or("");
                                // Messages ant writes itself are not the user starting new work.
                                if !p.starts_with("[ant]") {
                                    turns.push(Turn { prompt: mask(&p.chars().take(80).collect::<String>()), calls: Vec::new() });
                                }
                            }
                            Some("tool_use") => {
                                let (name, input) = (b["name"].as_str().unwrap_or(""), &b["input"]);
                                if let (Some(step), Some(turn)) = (step_of(name, input), turns.last_mut()) {
                                    let id = b["id"].as_str().unwrap_or("").to_owned();
                                    turn.calls.push((step, summary_of(name, input), id));
                                }
                            }
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }
    (turns, ms)
}

/// Each turn's steps with immediate repeats collapsed, and where each step starts in `calls`.
fn collapsed(turn: &Turn) -> (Vec<&str>, Vec<usize>) {
    let mut steps: Vec<&str> = Vec::new();
    let mut starts = Vec::new();
    for (i, (s, _, _)) in turn.calls.iter().enumerate() {
        if steps.last() != Some(&s.as_str()) {
            steps.push(s);
            starts.push(i);
        }
    }
    starts.push(turn.calls.len());
    (steps, starts)
}

/// A run of steps and where it was seen: (turn, start in the collapsed steps).
type Run<'a> = (Vec<&'a str>, Vec<(usize, usize)>);

/// Runs of steps repeated in two or more turns of this project, best first.
pub fn suggest(sessions: &Path, cwd: &Path) -> Vec<Suggestion> {
    let (turns, ms) = read_turns(sessions, cwd);
    let collapsed: Vec<_> = turns.iter().map(collapsed).collect();
    // run -> (turn, first index in the collapsed steps), once per turn
    let mut seen: HashMap<Vec<&str>, Vec<(usize, usize)>> = HashMap::new();
    for (t, (steps, _)) in collapsed.iter().enumerate() {
        for len in MIN_LEN..=MAX_LEN.min(steps.len()) {
            for start in 0..=steps.len() - len {
                let run = steps[start..start + len].to_vec();
                // A run of one kind of step (reading, reading, reading) is not a procedure.
                if run.iter().collect::<BTreeSet<_>>().len() < 2 {
                    continue;
                }
                // Reading and editing code is everyday work; a procedure runs something.
                if !run.iter().any(|s| s.starts_with("run ")) {
                    continue;
                }
                let at = seen.entry(run).or_default();
                if !at.iter().any(|&(tt, _)| tt == t) {
                    at.push((t, start));
                }
            }
        }
    }
    let mut runs: Vec<Run<'_>> = seen.into_iter().filter(|(_, at)| at.len() >= 2).collect();
    // Longest and most frequent first; drop runs inside a longer one seen as often.
    runs.sort_by(|a, b| (b.1.len() * b.0.len()).cmp(&(a.1.len() * a.0.len())).then(b.0.len().cmp(&a.0.len())).then(a.0.cmp(&b.0)));
    let mut kept: Vec<Run<'_>> = Vec::new();
    for (run, at) in runs {
        let inside = kept.iter().any(|(k, kat)| kat.len() >= at.len() && k.windows(run.len()).any(|w| w == run.as_slice()));
        if !inside {
            kept.push((run, at));
        }
        if kept.len() == MAX_SUGGESTIONS {
            break;
        }
    }
    kept.into_iter()
        .map(|(run, at)| {
            let spans: Vec<&[(String, String, String)]> = at
                .iter()
                .map(|&(t, start)| {
                    let starts = &collapsed[t].1;
                    &turns[t].calls[starts[start]..starts[start + run.len()]]
                })
                .collect();
            let calls = spans.iter().map(|s| s.len()).sum::<usize>() as f64 / spans.len() as f64;
            let timed: Vec<f64> = spans
                .iter()
                .filter(|s| s.iter().all(|(_, _, id)| ms.contains_key(id)))
                .map(|s| s.iter().map(|(_, _, id)| ms[id]).sum::<f64>() / 1000.0)
                .collect();
            Suggestion {
                steps: run.iter().map(|s| (*s).to_owned()).collect(),
                times: at.len(),
                prompts: at.iter().map(|&(t, _)| turns[t].prompt.clone()).collect(),
                example: spans[0].iter().map(|(_, s, _)| s.clone()).collect(),
                calls,
                seconds: (!timed.is_empty()).then(|| timed.iter().sum::<f64>() / timed.len() as f64),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn session(dir: &Path, name: &str, cwd: &str, turns: &[(&str, &[(&str, Value)])]) {
        let mut lines = vec![json!({"type": "meta", "id": name, "created_at": 1, "cwd": cwd, "model": "m", "version": "0"}).to_string()];
        let mut n = 0;
        for (prompt, calls) in turns {
            lines.push(json!({"type": "message", "message": {"role": "user", "content": [{"type": "text", "text": prompt}]}}).to_string());
            for (tool, input) in *calls {
                n += 1;
                let id = format!("{name}-{n}");
                lines.push(json!({"type": "message", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": id, "name": tool, "input": input}]}}).to_string());
                lines.push(json!({"type": "timing", "at": 1, "kind": "model", "step": n, "ms": 2000, "tool_use_ids": [id]}).to_string());
                lines.push(json!({"type": "timing", "at": 1, "kind": "tool", "step": n, "ms": 500, "tool_use_ids": [id], "name": tool}).to_string());
            }
        }
        std::fs::write(dir.join(format!("{name}.jsonl")), lines.join("\n")).unwrap();
    }

    #[test]
    fn finds_a_procedure_repeated_across_turns() {
        let dir = tempfile::tempdir().unwrap();
        let excel: &[(&str, Value)] = &[
            ("write_file", json!({"path": "dump.py"})),
            ("shell", json!({"command": "cd E:\\p; python dump.py"})),
            ("shell", json!({"command": "python dump.py"})),
            ("read_file", json!({"path": "out.txt"})),
        ];
        session(dir.path(), "a", "E:\\p", &[("read the excel", excel), ("hello", &[("glob", json!({"pattern": "*"}))])]);
        session(dir.path(), "b", "E:\\p", &[("read IP Reserved.xlsx", excel)]);
        session(dir.path(), "c", "E:\\other", &[("read the excel", excel)]);
        let found = suggest(dir.path(), Path::new("E:\\p"));
        let first = &found[0];
        assert_eq!(first.steps, ["write .py", "run python", "read .txt"]);
        assert_eq!(first.times, 2, "only this project's sessions");
        assert_eq!(first.prompts, ["read the excel", "read IP Reserved.xlsx"]);
        assert_eq!(first.calls, 4.0, "the repeated run counts");
        assert_eq!(first.seconds, Some(10.0));
        assert_eq!(first.example[1], "shell: cd E:\\p; python dump.py");
    }

    #[test]
    fn command_kinds_and_masking() {
        assert_eq!(command_kind("cd ip-register; npx tsx scripts/seed.ts --reset"), "npx tsx");
        assert_eq!(command_kind("Start-Sleep 2; $r = Invoke-WebRequest http://x"), "HTTP request");
        assert_eq!(command_kind("npm run dev"), "npm run dev");
        assert_eq!(command_kind("& E:\\p\\.venv\\Scripts\\python.exe -c x"), "python.exe");
        assert_eq!(mask("sqlcmd -S h -U sa -P secret1 -d db"), "sqlcmd -S h -U sa -P *** -d db");
        assert_eq!(mask("Data Source=h;Password =hunter2;"), "Data Source=h;Password =***;");
        assert!(is_looking("cd ip-register; Get-Content src/a.ts"));
        assert!(!is_looking("cd ip-register; npx tsx scripts/seed.ts"));
        assert_eq!(step_of("shell", &json!({"command": "Get-Item x | Select-Object Length"})), None);
        assert_eq!(step_of("shell", &json!({"command": "python dump.py"})).as_deref(), Some("run python"));
    }
}
