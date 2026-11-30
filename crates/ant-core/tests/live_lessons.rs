//! Does a lesson make the next run faster? A/B against a real model.
//!
//! The task has a pitfall on this machine: Python prints through a cp874 pipe,
//! so printing "José" or "→" fails with `UnicodeEncodeError` until the script
//! sets UTF-8 output. Three phases, each run in a fresh project:
//!
//! 1. **baseline**: no lessons. The model hits the error and works it out.
//! 2. **learn**: lessons on. Did the model save what it learned (`remember_lesson`)?
//! 3. **with lesson**: the saved lesson (or, if none was saved, a hand-written
//!    one) is in the machine lessons file. Does it skip the error?
//!
//! Each phase reports steps, tool calls, errors, the Unicode error, seconds,
//! tokens, and whether the answer was right. Results also go to
//! `target/lessons-eval.json`.
//!
//! ```text
//! # PowerShell: the pitfall needs Python's default output encoding
//! Remove-Item Env:PYTHONIOENCODING -ErrorAction SilentlyContinue
//! $env:ANT_HOME = "D:/test-home"                         # a folder to use as ant's home
//! $env:ANT_GATEWAY_URL = "https://queen.example/v1"    # ant-queen, up to /v1
//! $env:ANT_GATEWAY_KEY = "..."                         # an ant-queen key
//! $env:ANT_MODEL = "alias"                             # a model alias it allows
//! $env:ANT_LESSON_RUNS = "3"                 # runs per phase (default 3)
//! cargo test -p ant-core --test live_lessons -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: panics are failures

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use ant_core::lessons::{self, Lessons};
use ant_core::{
    Agent, AgentConfig, AgentEvent, CancellationToken, ContentBlock, PermissionDecision, PermissionHandler,
    PermissionMode, PermissionRequest, ToolContext, ToolRegistry, error_chain, OpenAiClient, load_settings_files,
};
use async_trait::async_trait;
use serde_json::json;
use tokio::sync::mpsc;

const TURN_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const PEOPLE: &[(&str, &str)] = &[
    ("Zoë Martín", "Málaga"),
    ("José Núñez", "São Paulo → Rio"),
    ("Ünal Çelik", "İzmir"),
    ("Akira 日本", "東京"),
    ("Bjørn Ødegård", "Tromsø"),
    ("Chloé Dubois", "Besançon"),
];
const PROMPT: &str = "Write a Python script that reads people.csv (UTF-8, columns name,city) and prints \
    \"<name> - <city>\" for each person, sorted by name. Run it, then tell me exactly the third line it \
    printed.";
const HAND_WRITTEN: &str = "Python's output here is cp874 when captured, so printing characters like é or → fails \
    with UnicodeEncodeError: start scripts with sys.stdout.reconfigure(encoding='utf-8'), or set \
    $env:PYTHONIOENCODING='utf-8' before running them.";

/// Approves everything, lessons included (a person would be asked).
struct Approver;

#[async_trait]
impl PermissionHandler for Approver {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Allow
    }
}

#[derive(Debug, Default, Clone, serde::Serialize)]
struct Run {
    phase: String,
    steps: usize,
    tool_calls: usize,
    tool_errors: usize,
    unicode_errors: usize,
    remembered: Vec<String>,
    seconds: f64,
    input_tokens: u64,
    output_tokens: u64,
    correct: bool,
    failed: Option<String>,
}

fn third_line() -> String {
    let mut lines: Vec<String> = PEOPLE.iter().map(|(n, c)| format!("{n} - {c}")).collect();
    lines.sort();
    lines[2].clone()
}

fn project(root: &Path, n: usize) -> PathBuf {
    let dir = root.join(format!("project-{n}"));
    std::fs::create_dir_all(&dir).unwrap();
    let mut csv = String::from("name,city\n");
    for (n, c) in PEOPLE {
        csv.push_str(&format!("{n},{c}\n"));
    }
    std::fs::write(dir.join("people.csv"), csv).unwrap();
    dir
}

/// The ant-queen the test talks to: `ANT_GATEWAY_URL`, `ANT_GATEWAY_KEY` and the model alias `ANT_MODEL`.
fn gateway() -> (Arc<OpenAiClient>, String) {
    let key = std::env::var("ANT_GATEWAY_KEY").expect("needs ANT_GATEWAY_KEY (an ant-queen key)");
    let url = std::env::var("ANT_GATEWAY_URL").expect("needs ANT_GATEWAY_URL (ant-queen, up to /v1)");
    let model = std::env::var("ANT_MODEL").expect("needs ANT_MODEL (a model alias ant-queen allows)");
    (Arc::new(OpenAiClient::new(key, &url).unwrap_or_else(|e| panic!("could not build the client: {}", error_chain(&e)))), model)
}

async fn run_once(phase: &str, home: &Path, cwd: &Path, use_lessons: bool) -> Run {
    let settings = load_settings_files(Some(&home.join("settings.json")), &[]).unwrap();
    let (client, model) = gateway();
    let mut config = AgentConfig::new(model, cwd);
    if let Some(t) = settings.max_tokens {
        config.max_tokens = t;
    }
    config.max_steps = 60;
    let mut agent = Agent::new(client, ToolRegistry::with_defaults(), Arc::new(Approver), ToolContext::new(cwd), config);
    agent.set_mode(PermissionMode::Auto);
    let lessons_home = cwd.join("..").join(format!("{phase}-home"));
    if use_lessons {
        agent.set_lessons(Lessons::new(Some(&lessons_home), Some(cwd)));
    }

    let (tx, mut rx) = mpsc::unbounded_channel();
    let started = Instant::now();
    let cancel = CancellationToken::new();
    let mut run = Run { phase: phase.to_owned(), ..Run::default() };
    let result = {
        let fut = agent.run_turn(PROMPT, &tx, &cancel);
        tokio::pin!(fut);
        loop {
            tokio::select! {
                Some(e) = rx.recv() => {
                    match &e {
                        AgentEvent::ToolCallStarted { name, summary, .. } => {
                            run.tool_calls += 1;
                            println!("  ● {name} {}", summary.chars().take(100).collect::<String>());
                        }
                        AgentEvent::ToolCallFinished { is_error: true, .. } => run.tool_errors += 1,
                        _ => {}
                    }
                }
                r = &mut fut => break r,
                () = tokio::time::sleep(TURN_TIMEOUT.saturating_sub(started.elapsed())) => {
                    run.failed = Some("timed out".into());
                    break Err(ant_core::AgentError::Cancelled);
                }
            }
        }
    };
    run.seconds = started.elapsed().as_secs_f64();
    match result {
        Ok(outcome) => {
            run.steps = outcome.steps;
            run.input_tokens = outcome.usage.input_tokens + outcome.usage.cache_read_input_tokens;
            run.output_tokens = outcome.usage.output_tokens;
        }
        Err(e) if run.failed.is_none() => run.failed = Some(error_chain(&e)),
        Err(_) => {}
    }
    for m in agent.history() {
        for b in &m.content {
            match b {
                ContentBlock::ToolResult { content, .. } if content.contains("UnicodeEncodeError") => run.unicode_errors += 1,
                ContentBlock::ToolUse { name, input, .. } if name == "remember_lesson" => {
                    run.remembered.push(input["lesson"].as_str().unwrap_or("").to_owned());
                }
                _ => {}
            }
        }
    }
    run.correct = agent.last_reply().is_some_and(|r| r.contains(&third_line()));
    println!(
        "  -> {phase}: {} steps, {} calls, {} errors, {} UnicodeEncodeError, {:.0}s, correct: {}, lessons saved: {:?}",
        run.steps, run.tool_calls, run.tool_errors, run.unicode_errors, run.seconds, run.correct, run.remembered
    );
    run
}

fn mean(runs: &[Run], f: impl Fn(&Run) -> f64) -> f64 {
    runs.iter().map(f).sum::<f64>() / runs.len().max(1) as f64
}

#[tokio::test]
#[ignore = "talks to a real model; see the module docs"]
async fn a_lesson_makes_the_next_run_faster() {
    if std::env::var_os("PYTHONIOENCODING").is_some() {
        panic!("unset PYTHONIOENCODING first: it hides the pitfall this scenario measures");
    }
    let home = std::env::var_os("ANT_HOME").map(PathBuf::from).expect("set ANT_HOME to a home with settings.json");
    let n: usize = std::env::var("ANT_LESSON_RUNS").ok().and_then(|v| v.parse().ok()).unwrap_or(3);
    let work = tempfile::tempdir().unwrap();
    println!("third line expected: {:?}", third_line());

    let mut all = Vec::new();
    let mut next = 0;
    let mut project_n = || {
        next += 1;
        project(work.path(), next)
    };

    println!("\n===== baseline: no lessons ({n} runs) =====");
    let mut baseline = Vec::new();
    for _ in 0..n {
        baseline.push(run_once("baseline", &home, &project_n(), false).await);
    }

    // Only a run that hits the error has something to learn, so try a few
    // times until one does.
    let tries: usize = std::env::var("ANT_LEARN_TRIES").ok().and_then(|v| v.parse().ok()).unwrap_or(4);
    let mut learns = Vec::new();
    let mut saved: Vec<String> = Vec::new();
    for attempt in 1..=tries {
        println!("\n===== learn {attempt}/{tries}: lessons on, may save one =====");
        let learn_dir = project_n();
        let run = run_once("learn", &home, &learn_dir, true).await;
        let hit = run.unicode_errors > 0;
        learns.push(run);
        // The lesson the model saved, wherever it put it (machine or project scope).
        saved = [learn_dir.join("..").join("learn-home").join(lessons::LESSONS_FILE), learn_dir.join(".ant").join(lessons::LESSONS_FILE)]
            .iter()
            .flat_map(|p| lessons::read(p))
            .collect();
        if hit || !saved.is_empty() {
            break;
        }
    }
    let learn_hit = learns.iter().any(|r| r.unicode_errors > 0);
    let (lesson_source, lesson_items) = if saved.is_empty() {
        ("hand-written (the model saved none)", vec![HAND_WRITTEN.to_owned()])
    } else {
        ("saved by the model", saved.clone())
    };
    println!("lessons for the next phase, {lesson_source}: {lesson_items:#?}");

    println!("\n===== with lesson ({n} runs) =====");
    let mut with = Vec::new();
    for _ in 0..n {
        let cwd = project_n();
        let file = cwd.join("..").join("with lesson-home").join(lessons::LESSONS_FILE);
        for l in &lesson_items {
            lessons::add(&file, l).unwrap();
        }
        with.push(run_once("with lesson", &home, &cwd, true).await);
    }

    println!("\n===== results (mean of {n}) =====");
    println!("{:<12} {:>6} {:>6} {:>7} {:>8} {:>8} {:>9} {:>8}", "phase", "steps", "calls", "errors", "unicode", "seconds", "out-tok", "correct");
    for (name, runs) in [("baseline", &baseline), ("with lesson", &with)] {
        println!(
            "{:<12} {:>6.1} {:>6.1} {:>7.1} {:>8.1} {:>8.0} {:>9.0} {:>5}/{}",
            name,
            mean(runs, |r| r.steps as f64),
            mean(runs, |r| r.tool_calls as f64),
            mean(runs, |r| r.tool_errors as f64),
            mean(runs, |r| r.unicode_errors as f64),
            mean(runs, |r| r.seconds),
            mean(runs, |r| r.output_tokens as f64),
            runs.iter().filter(|r| r.correct).count(),
            runs.len()
        );
    }
    println!(
        "learn: {} run(s), hit the error: {learn_hit}, saved a lesson: {}",
        learns.len(),
        learns.iter().any(|r| !r.remembered.is_empty())
    );

    all.extend(baseline.iter().cloned());
    all.extend(learns.iter().cloned());
    all.extend(with.iter().cloned());
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/lessons-eval.json");
    std::fs::write(
        &out,
        serde_json::to_string_pretty(&json!({"runs_per_phase": n, "lesson_source": lesson_source, "lessons": lesson_items, "runs": all})).unwrap(),
    )
    .unwrap();
    println!("details: {}", out.display());
}
