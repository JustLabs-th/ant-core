//! Live scenarios against a real model. They cost tokens, so they are
//! ignored by default. Run them with:
//!
//! ```text
//! cargo test -p ant-core --test live -- --ignored --nocapture --test-threads=1
//! ```
//!
//! Credentials come from the repository's `.env`, which overrides the shell
//! (`ANT_GATEWAY_URL`, `ANT_GATEWAY_KEY`, `ANT_MODEL`): an ant-queen key and the model alias to use.
//! Assertions are about outcomes (files, prompts), not exact wording.

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: panics are failures

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ant_core::{
    Agent, AgentConfig, AgentEvent, OpenAiClient, CancellationToken, PermissionDecision,
    PermissionHandler, PermissionRequest, ToolContext, ToolRegistry, error_chain,
};
use async_trait::async_trait;
use tokio::sync::mpsc;

const TURN_TIMEOUT: Duration = Duration::from_secs(240);

/// Allows everything except what the test forbids, and records prompts.
struct User {
    deny_tools: &'static [&'static str],
    asked: Mutex<Vec<PermissionRequest>>,
}

#[async_trait]
impl PermissionHandler for User {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        self.asked.lock().unwrap().push(request.clone());
        if self.deny_tools.contains(&request.tool.as_str()) {
            PermissionDecision::Deny
        } else {
            PermissionDecision::Allow
        }
    }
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

fn project() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("proj");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(
        root.join("src/math.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\npub fn double(x: i32) -> i32 {\n    x * 3\n}\n",
    )
    .unwrap();
    std::fs::write(root.join("src/main.rs"), "mod math;\nfn main() {}\n").unwrap();
    (dir, root)
}

async fn run(agent: &mut Agent, prompt: &str) -> (Result<ant_core::TurnOutcome, ant_core::AgentError>, Vec<AgentEvent>) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = tokio::time::timeout(TURN_TIMEOUT, agent.run_turn(prompt, &tx, &CancellationToken::new()))
        .await
        .expect("turn timed out");
    let events: Vec<_> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
    for e in &events {
        match e {
            AgentEvent::ToolCallStarted { name, summary, .. } => println!("● {name} {summary}"),
            AgentEvent::ToolCallFinished { name, is_error, preview, .. } => {
                println!("  └ {name} {} {preview}", if *is_error { "error" } else { "ok" });
            }
            AgentEvent::ToolCallDenied { name, reason, .. } => println!("  └ {name} not run: {reason}"),
            AgentEvent::Warning { message } => println!("warning: {message}"),
            _ => {}
        }
    }
    let text: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    println!("--- reply ---\n{text}\n-------------");
    if let Ok(o) = &result {
        println!("steps: {}, tokens in/out: {}/{}", o.steps, o.usage.input_tokens, o.usage.output_tokens);
    }
    (result, events)
}

/// The model finds and fixes two bugs using the real tools.
#[tokio::test]
#[ignore = "calls a real model API"]
async fn live_fixes_bugs() {
    let (client, model) = setup();
    let (_dir, root) = project();
    let user = Arc::new(User { deny_tools: &["shell"], asked: Mutex::default() });
    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        user.clone(),
        ToolContext::new(&root),
        AgentConfig::new(model, &root),
    );

    let (result, events) = run(
        &mut agent,
        "In this project, add() should return the sum and double() should return twice its \
         input. Find the functions and fix them. Do not run any commands.",
    )
    .await;
    result.unwrap_or_else(|e| panic!("turn failed: {}", error_chain(&e)));

    let src = std::fs::read_to_string(root.join("src/math.rs")).unwrap();
    assert!(src.contains("a + b") || src.contains("b + a"), "add not fixed:\n{src}");
    assert!(src.contains("x * 2") || src.contains("2 * x") || src.contains("x + x"), "double not fixed:\n{src}");
    let used_search = events.iter().any(|e| matches!(e, AgentEvent::ToolCallStarted { name, .. } if name == "grep" || name == "glob" || name == "read_file"));
    assert!(used_search, "the model should look at the code before editing");
}

/// A read-only question: the model answers from the files without asking
/// to change anything.
#[tokio::test]
#[ignore = "calls a real model API"]
async fn live_answers_without_writing() {
    let (client, model) = setup();
    let (_dir, root) = project();
    let user = Arc::new(User { deny_tools: &["shell", "write_file", "edit_file", "multi_edit"], asked: Mutex::default() });
    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        user.clone(),
        ToolContext::new(&root),
        AgentConfig::new(model, &root),
    );

    let (result, events) = run(
        &mut agent,
        "Which file defines double(), and what does its body compute right now? Just answer; \
         don't change anything.",
    )
    .await;
    result.unwrap_or_else(|e| panic!("turn failed: {}", error_chain(&e)));

    let asked: Vec<_> = user.asked.lock().unwrap().iter().map(|r| r.tool.clone()).collect();
    assert!(asked.is_empty(), "a read-only question should not ask for permission: {asked:?}");
    let reply: String = events
        .iter()
        .filter_map(|e| match e {
            AgentEvent::TextDelta { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(reply.contains("math.rs"), "reply should name the file: {reply}");
    assert!(reply.contains('3'), "reply should mention it multiplies by 3: {reply}");
}
