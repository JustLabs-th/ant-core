//! Stress scenario against a real model: generate a ~5000-line Rust crate,
//! then change specific functions, and check it still builds and its tests
//! pass after each turn. Ignored by default (it costs tokens and minutes):
//!
//! ```text
//! cargo test -p ant-core --test live_large -- --ignored --nocapture
//! ```
//!
//! Needs `cargo` on PATH (and a linker). Credentials as in `live.rs`.

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: panics are failures

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use ant_core::{
    Agent, AgentConfig, AgentEvent, OpenAiClient, CancellationToken, ContextLimits,
    PermissionDecision, PermissionHandler, PermissionRequest, ToolContext, ToolRegistry, TurnOutcome,
    error_chain,
};
use async_trait::async_trait;
use tokio::sync::mpsc;

const TURN_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Approves everything that asks (the policy still blocks what it blocks).
struct Approver;

#[async_trait]
impl PermissionHandler for Approver {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::AllowAlways
    }
}

#[derive(Default, Debug)]
struct Stats {
    tool_calls: usize,
    tool_errors: usize,
    denied: usize,
    pruned: usize,
    warnings: Vec<String>,
}

fn setup() -> (Arc<OpenAiClient>, String) {
    // The repo's .env wins over the shell here, so a stray variable can't
    // send the key to another server.
    let env = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env");
    let _ = dotenvy::from_path_override(env);
    let key = std::env::var("ANT_GATEWAY_KEY").expect("live tests need ANT_GATEWAY_KEY (an ant-queen key)");
    let url = std::env::var("ANT_GATEWAY_URL").expect("live tests need ANT_GATEWAY_URL (ant-queen, up to /v1)");
    let client = OpenAiClient::new(key, &url).unwrap_or_else(|e| panic!("could not build the client: {}", error_chain(&e)));
    let model = std::env::var("ANT_MODEL").expect("live tests need ANT_MODEL (a model alias ant-queen allows)");
    (Arc::new(client), model)
}

async fn turn(agent: &mut Agent, label: &str, prompt: &str) -> (TurnOutcome, Stats) {
    println!("\n===== {label} =====");
    let (tx, mut rx) = mpsc::unbounded_channel();
    let started = Instant::now();
    let cancel = CancellationToken::new();
    let fut = agent.run_turn(prompt, &tx, &cancel);
    tokio::pin!(fut);

    // Print progress live, so a slow run can be watched.
    let mut stats = Stats::default();
    let result = loop {
        tokio::select! {
            Some(e) = rx.recv() => record(&e, &mut stats),
            r = &mut fut => break r,
            () = tokio::time::sleep(TURN_TIMEOUT.saturating_sub(started.elapsed())) => panic!("{label}: turn timed out"),
        }
    };
    while let Ok(e) = rx.try_recv() {
        record(&e, &mut stats);
    }
    let outcome = result.unwrap_or_else(|e| panic!("{label}: turn failed: {}", error_chain(&e)));
    println!(
        "--- {label}: {} steps, {:.0}s, tokens in/out {}/{}, context {}%, {:?}",
        outcome.steps,
        started.elapsed().as_secs_f64(),
        outcome.usage.input_tokens + outcome.usage.cache_read_input_tokens,
        outcome.usage.output_tokens,
        outcome.context.percent(),
        stats
    );
    (outcome, stats)
}

fn record(e: &AgentEvent, s: &mut Stats) {
    match e {
        AgentEvent::ToolCallStarted { name, summary, .. } => {
            s.tool_calls += 1;
            println!("● {name} {summary}");
        }
        AgentEvent::ToolCallFinished { name, is_error: true, preview, .. } => {
            s.tool_errors += 1;
            println!("  └ {name} ERROR {preview}");
        }
        AgentEvent::ToolCallDenied { name, reason, .. } => {
            s.denied += 1;
            println!("  └ {name} not run: {reason}");
        }
        AgentEvent::ContextPruned { results, tokens_before, tokens_after } => {
            s.pruned += results;
            println!("(pruned {results}: {tokens_before} → {tokens_after})");
        }
        AgentEvent::Warning { message } => {
            println!("warning: {message}");
            s.warnings.push(message.clone());
        }
        AgentEvent::TodosUpdated { items } => println!("(todo list: {} items)", items.len()),
        _ => {}
    }
}

fn count_lines(dir: &Path) -> usize {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).unwrap().flatten() {
        let p = entry.path();
        if p.is_dir() {
            total += count_lines(&p);
        } else if p.extension().is_some_and(|e| e == "rs") {
            total += std::fs::read_to_string(&p).map_or(0, |t| t.lines().count());
        }
    }
    total
}

/// Runs `cargo test` independently of the agent, as the judge.
fn cargo_test(root: &Path) -> (bool, String) {
    let out = Command::new("cargo")
        .args(["test", "--quiet"])
        .current_dir(root)
        .env("CARGO_TARGET_DIR", root.join("target"))
        .output()
        .expect("cargo must be on PATH");
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), text)
}

fn tail(s: &str, n: usize) -> String {
    let lines: Vec<_> = s.lines().collect();
    lines[lines.len().saturating_sub(n)..].join("\n")
}

fn find_fn(root: &Path, signature_start: &str) -> Option<(PathBuf, String)> {
    let src = root.join("src");
    let mut stack = vec![src];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).ok()?.flatten() {
            let p = entry.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Ok(text) = std::fs::read_to_string(&p)
                && text.contains(signature_start)
            {
                return Some((p, text));
            }
        }
    }
    None
}

#[tokio::test]
#[ignore = "calls a real model API for many minutes"]
async fn live_generate_5000_lines_then_edit() {
    let (client, model) = setup();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("bigcalc");
    std::fs::create_dir_all(&root).unwrap();

    let mut config = AgentConfig::new(model, &root);
    config.max_steps = 150;
    config.context = ContextLimits {
        window: 128_000,
        ..ContextLimits::default()
    };
    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        Arc::new(Approver),
        ToolContext::new(&root),
        config,
    );

    // ---- turn 1: generate ------------------------------------------------
    let (_, gen_stats) = turn(
        &mut agent,
        "generate",
        "Create a Rust library crate named `bigcalc` in the current directory (write Cargo.toml \
         yourself, edition 2021, no dependencies). It must total about 5000 lines of Rust across \
         10 modules src/m01.rs .. src/m10.rs (about 500 lines each) plus src/lib.rs that declares \
         them. Fill the modules with many small, real, pure functions (math, strings, parsing, \
         collections) and #[cfg(test)] unit tests for them. Requirements:\n\
         - src/m03.rs must contain `pub fn fizzbuzz(n: u32) -> String` (classic Fizz/Buzz/FizzBuzz).\n\
         - src/m07.rs must contain `pub fn clamp_add(a: i32, b: i32, max: i32) -> i32` that adds \
           and caps the result at max.\n\
         Write one module per write_file call. When done, run `cargo test --quiet` and fix any \
         failures until it passes.",
    )
    .await;

    let lines = count_lines(&root.join("src"));
    let (ok, out) = cargo_test(&root);
    println!("after generate: {lines} lines of Rust, cargo test ok = {ok}");
    assert!(ok, "generated crate does not pass cargo test:\n{}", tail(&out, 40));
    assert!(lines >= 3500, "expected about 5000 lines, got {lines}");
    assert!(find_fn(&root, "pub fn fizzbuzz(").is_some(), "fizzbuzz missing");
    assert!(find_fn(&root, "pub fn clamp_add(").is_some(), "clamp_add missing");

    // ---- turn 2: targeted edits ----------------------------------------
    let (_, edit_stats) = turn(
        &mut agent,
        "edit",
        "Change two functions, keeping everything else as it is:\n\
         1. fizzbuzz: use \"Ping\" instead of \"Fizz\" and \"Pong\" instead of \"Buzz\" \
            (so 15 gives \"PingPong\"). Update its tests.\n\
         2. clamp_add: add a `min: i32` parameter as the last argument and clamp the result to \
            [min, max]. Update every caller and its tests.\n\
         Then run `cargo test --quiet` and fix anything that fails.",
    )
    .await;

    let (ok, out) = cargo_test(&root);
    println!("after edit: cargo test ok = {ok}");
    assert!(ok, "crate broken after edits:\n{}", tail(&out, 40));

    let (_, fb) = find_fn(&root, "pub fn fizzbuzz(").expect("fizzbuzz gone");
    assert!(fb.contains("Ping") && fb.contains("Pong"), "fizzbuzz not changed");
    let (_, ca) = find_fn(&root, "pub fn clamp_add(").expect("clamp_add gone");
    assert!(ca.contains("min: i32"), "clamp_add has no min parameter");
    let after_lines = count_lines(&root.join("src"));
    assert!(after_lines + 300 >= lines, "edits should not delete code: {lines} → {after_lines}");

    println!(
        "\nSUMMARY: {lines} → {after_lines} lines; generate {gen_stats:?}; edit {edit_stats:?}"
    );
}
