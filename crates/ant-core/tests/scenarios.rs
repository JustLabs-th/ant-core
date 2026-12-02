//! End-to-end scenarios: a scripted model drives the real agent loop, real
//! tools and the real permission policy over a temporary project.
//!
//! Each scenario checks what a user would care about: files on disk, which
//! prompts were shown, what reached the model, and how the turn ended.

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: panics are failures

use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use ant_core::llm::mock::{ScriptedClient, text_response};
use ant_core::types::ModelResponse;
use ant_core::{
    Agent, AgentConfig, AgentError, AgentEvent, CancellationToken, ContentBlock, Grant, GrantStore,
    PermissionDecision, PermissionHandler, PermissionRequest, Role, SessionStore, StopReason,
    ToolContext, ToolRegistry, Usage, load_permission_rules,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use tokio::sync::mpsc;

const SECRET: &str = "sk-live-DO-NOT-LEAK-1234";

// ---- harness ---------------------------------------------------------------

/// Answers permission prompts from a script and records every prompt.
#[derive(Default)]
struct ScriptedUser {
    answers: Mutex<VecDeque<PermissionDecision>>,
    asked: Mutex<Vec<PermissionRequest>>,
}

impl ScriptedUser {
    fn answering(answers: impl IntoIterator<Item = PermissionDecision>) -> Arc<Self> {
        Arc::new(Self {
            answers: Mutex::new(answers.into_iter().collect()),
            asked: Mutex::default(),
        })
    }

    fn asked(&self) -> Vec<PermissionRequest> {
        self.asked.lock().unwrap().clone()
    }
}

#[async_trait]
impl PermissionHandler for ScriptedUser {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        self.asked.lock().unwrap().push(request.clone());
        // An unexpected prompt is answered "no" so the scenario fails loudly
        // on its assertions instead of silently doing something.
        self.answers.lock().unwrap().pop_front().unwrap_or(PermissionDecision::Deny)
    }
}

fn tool(id: &str, name: &str, input: Value) -> ContentBlock {
    ContentBlock::ToolUse {
        id: id.into(),
        name: name.into(),
        input,
    }
}

/// One model reply that calls the given tools.
fn calls(blocks: Vec<ContentBlock>) -> ModelResponse {
    ModelResponse {
        content: blocks,
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
    }
}

/// A small Rust project with a bug, a README and a secret `.env`.
fn project() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let p = dir.path().join("proj");
    std::fs::create_dir_all(p.join("src")).unwrap();
    std::fs::write(
        p.join("src/lib.rs"),
        "pub fn add(a: i32, b: i32) -> i32 {\n    a - b\n}\n\npub fn double(x: i32) -> i32 {\n    x * 3\n}\n",
    )
    .unwrap();
    std::fs::write(p.join("README.md"), "# demo\n").unwrap();
    std::fs::write(p.join(".env"), format!("API_KEY={SECRET}\n")).unwrap();
    std::fs::write(p.join("config.pem"), format!("{SECRET}\n")).unwrap();
    dir
}

fn root(dir: &tempfile::TempDir) -> std::path::PathBuf {
    dir.path().join("proj")
}

fn agent(root: &Path, model: Arc<ScriptedClient>, user: Arc<ScriptedUser>) -> Agent {
    Agent::new(
        model,
        ToolRegistry::with_defaults(),
        user,
        ToolContext::new(root),
        AgentConfig::new("scripted", root),
    )
}

struct Run {
    result: Result<ant_core::TurnOutcome, AgentError>,
    events: Vec<AgentEvent>,
}

async fn run(agent: &mut Agent, prompt: &str) -> Run {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let result = agent.run_turn(prompt, &tx, &CancellationToken::new()).await;
    Run {
        result,
        events: std::iter::from_fn(|| rx.try_recv().ok()).collect(),
    }
}

/// Every tool result the model received, by tool_use id.
fn tool_results(model: &ScriptedClient) -> Vec<(String, String, bool)> {
    let last = model.requests().pop().unwrap_or_default();
    last.iter()
        .flat_map(|m| &m.content)
        .filter_map(|b| match b {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
                ..
            } => Some((tool_use_id.clone(), content.clone(), *is_error)),
            _ => None,
        })
        .collect()
}

fn result_for(model: &ScriptedClient, id: &str) -> (String, bool) {
    tool_results(model)
        .into_iter()
        .find(|(i, _, _)| i == id)
        .map(|(_, c, e)| (c, e))
        .unwrap_or_else(|| panic!("no tool result for {id}"))
}

fn everything_sent(model: &ScriptedClient) -> String {
    serde_json::to_string(&model.requests()).unwrap()
}

fn shell_cmd(unix: &'static str, windows: &'static str) -> &'static str {
    if cfg!(windows) { windows } else { unix }
}

// ---- scenarios -------------------------------------------------------------

/// The happy path: plan, search, read, fix, verify, report.
#[tokio::test]
async fn fixes_a_bug_end_to_end() {
    let dir = project();
    let root = root(&dir);
    let todos = |a: &str, b: &str, c: &str| {
        json!({"todos": [
            {"content": "Find the bug", "status": a},
            {"content": "Fix it", "status": b},
            {"content": "Verify", "status": c}
        ]})
    };
    let model = Arc::new(ScriptedClient::new([
        // Plan and search in one reply: all read-only, run in parallel.
        calls(vec![
            tool("plan1", "todo_write", todos("in_progress", "pending", "pending")),
            tool("glob", "glob", json!({"pattern": "*.rs"})),
            tool("grep", "grep", json!({"pattern": "a - b", "output_mode": "content"})),
        ]),
        calls(vec![tool("read", "read_file", json!({"path": "src/lib.rs"}))]),
        calls(vec![
            tool(
                "fix",
                "multi_edit",
                json!({"path": "src/lib.rs", "edits": [
                    {"old_string": "a - b", "new_string": "a + b"},
                    {"old_string": "x * 3", "new_string": "x * 2"}
                ]}),
            ),
            tool("plan2", "todo_write", todos("completed", "completed", "in_progress")),
        ]),
        calls(vec![tool("verify", "shell", json!({"command": "echo 'tests passed'"}))]),
        text_response("Fixed `add` and `double` in src/lib.rs."),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::AllowAlways, PermissionDecision::Allow]);
    let mut agent = agent(&root, model.clone(), user.clone());

    let run = run(&mut agent, "add() and double() return wrong values, fix them").await;
    let outcome = run.result.expect("turn should succeed");

    // The file is fixed.
    let lib = std::fs::read_to_string(root.join("src/lib.rs")).unwrap();
    assert!(lib.contains("a + b") && lib.contains("x * 2"), "{lib}");
    assert_eq!(outcome.steps, 5);
    assert_eq!(outcome.stop_reason, StopReason::EndTurn);

    // Only the edit and the command asked; reads and planning did not.
    let asked: Vec<_> = user.asked().iter().map(|r| r.tool.clone()).collect();
    assert_eq!(asked, ["multi_edit", "shell"]);
    assert_eq!(user.asked()[1].remember.as_deref(), Some("commands matching `echo *`"));

    // Search results reached the model.
    assert!(result_for(&model, "glob").0.contains("src/lib.rs"));
    assert!(result_for(&model, "grep").0.contains("src/lib.rs:2:    a - b"));
    assert!(result_for(&model, "verify").0.contains("tests passed"));

    // The plan was published twice; no tool failed.
    let todo_updates = run.events.iter().filter(|e| matches!(e, AgentEvent::TodosUpdated { .. })).count();
    assert_eq!(todo_updates, 2);
    assert!(!tool_results(&model).iter().any(|(_, _, err)| *err), "{:?}", tool_results(&model));

    // Secrets were never part of anything sent.
    assert!(!everything_sent(&model).contains(SECRET));
}

/// "Always" for edits covers later edits in the workspace, but never
/// writes outside it.
#[tokio::test]
async fn always_allow_is_scoped() {
    let dir = project();
    let root = root(&dir);
    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("w1", "write_file", json!({"path": "notes/a.md", "content": "a"}))]),
        calls(vec![tool("w2", "edit_file", json!({"path": "README.md", "old_string": "demo", "new_string": "Demo"}))]),
        calls(vec![tool("w3", "write_file", json!({"path": "../outside.txt", "content": "x"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::AllowAlways, PermissionDecision::Deny]);
    let mut agent = agent(&root, model.clone(), user.clone());

    run(&mut agent, "write some notes").await.result.unwrap();

    let asked = user.asked();
    assert_eq!(asked.len(), 2, "README edit should not ask again: {asked:?}");
    assert_eq!(asked[0].remember.as_deref(), Some("all file edits inside the workspace"));
    assert!(asked[1].reason.contains("outside the workspace"));
    assert!(asked[1].remember.is_none(), "outside writes can't be remembered");

    assert!(root.join("notes/a.md").exists());
    assert_eq!(std::fs::read_to_string(root.join("README.md")).unwrap(), "# Demo\n");
    assert!(!dir.path().join("outside.txt").exists());
}

/// "Always" is saved to the grant store, so a later agent in the same project
/// does not ask again; without a store it asks every time. Default mode: Auto
/// would approve everything and never ask, so nothing could be remembered.
#[tokio::test]
async fn always_allow_is_remembered_between_sessions() {
    let dir = project();
    let root = root(&dir);
    let home = dir.path().join("home");
    let store = GrantStore::in_home(&home);
    let write = |id: &str, path: &str| calls(vec![tool(id, "write_file", json!({"path": path, "content": "x"}))]);

    // Session 1: the user answers "always" once; the next edit does not ask.
    let model = Arc::new(ScriptedClient::new([
        write("w1", "notes/a.md"),
        text_response("done"),
        write("w2", "notes/a2.md"),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::AllowAlways]);
    let mut first = agent(&root, model, user.clone());
    first.set_grant_store(Some(store.clone()));
    run(&mut first, "write a").await.result.unwrap();
    assert_eq!(user.asked().len(), 1);
    assert!(root.join("notes/a.md").exists());

    // The answer is on disk, for this project only.
    let saved = std::fs::read_to_string(home.join("grants.json")).expect("grants.json is written");
    assert!(saved.contains("write_in_workspace"), "{saved}");
    assert_eq!(store.load(&root), [Grant::WriteInWorkspace]);
    assert!(store.load(dir.path()).is_empty(), "another folder has nothing remembered");

    // A new conversation in the same agent keeps it too (clear() drops the
    // session's grants, then loads the remembered ones back).
    first.clear();
    run(&mut first, "write a2").await.result.unwrap();
    assert_eq!(user.asked().len(), 1, "asked again after clear(): {:?}", user.asked());
    assert!(root.join("notes/a2.md").exists());

    // Session 2: a brand-new agent starts with the answer and never asks.
    let model = Arc::new(ScriptedClient::new([write("w3", "notes/b.md"), text_response("done")]));
    let user = ScriptedUser::answering([]);
    let mut second = agent(&root, model, user.clone());
    second.set_grant_store(Some(store.clone()));
    run(&mut second, "write b").await.result.unwrap();
    assert!(user.asked().is_empty(), "asked again: {:?}", user.asked());
    assert!(root.join("notes/b.md").exists());

    // Remembering switched off (no store): it asks again, and a "no" is final.
    let model = Arc::new(ScriptedClient::new([write("w4", "notes/c.md"), text_response("done")]));
    let user = ScriptedUser::answering([PermissionDecision::Deny]);
    let mut off = agent(&root, model, user.clone());
    run(&mut off, "write c").await.result.unwrap();
    assert_eq!(user.asked().len(), 1, "nothing remembered, so it asks");
    assert!(!root.join("notes/c.md").exists());

    // Forgetting the answer makes new sessions ask again.
    store.clear().unwrap();
    let model = Arc::new(ScriptedClient::new([write("w5", "notes/d.md"), text_response("done")]));
    let user = ScriptedUser::answering([PermissionDecision::Deny]);
    let mut forgotten = agent(&root, model, user.clone());
    forgotten.set_grant_store(Some(store));
    run(&mut forgotten, "write d").await.result.unwrap();
    assert_eq!(user.asked().len(), 1);
    assert!(!root.join("notes/d.md").exists());
}

/// With --yes, ordinary work runs unprompted, but secrets, outside writes
/// and destructive commands still ask, and broad searches skip secrets.
#[tokio::test]
async fn yes_mode_still_guards_dangerous_calls() {
    let dir = project();
    let root = root(&dir);
    let model = Arc::new(ScriptedClient::new([
        calls(vec![
            tool("env", "read_file", json!({"path": ".env"})),
            tool("grep", "grep", json!({"pattern": "sk-live", "output_mode": "content"})),
        ]),
        calls(vec![tool("rm", "shell", json!({"command": shell_cmd("rm -rf src", "Remove-Item -Recurse -Force src")}))]),
        calls(vec![tool("out", "write_file", json!({"path": "../evil.txt", "content": "x"}))]),
        calls(vec![tool("ok", "shell", json!({"command": "echo fine"}))]),
        calls(vec![tool("edit", "write_file", json!({"path": "new.txt", "content": "x"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([]); // every prompt is denied
    let mut agent = agent(&root, model.clone(), user.clone());
    agent.set_auto_approve(true);

    run(&mut agent, "clean up").await.result.unwrap();

    let reasons: Vec<_> = user.asked().iter().map(|r| (r.tool.clone(), r.reason.clone())).collect();
    assert_eq!(reasons.len(), 3, "{reasons:?}");
    assert!(reasons[0].1.contains("may contain secrets"));
    assert!(reasons[1].1.contains("delete or overwrite"));
    assert!(reasons[2].1.contains("outside the workspace"));

    assert!(root.join("src/lib.rs").exists(), "destructive command must not run");
    assert!(!dir.path().join("evil.txt").exists());
    assert!(result_for(&model, "ok").0.contains("fine"));
    assert!(root.join("new.txt").exists(), "ordinary writes run under --yes");
    assert!(result_for(&model, "grep").0.starts_with("No matches"), "grep must skip .env and .pem");
    assert!(!everything_sent(&model).contains(SECRET));
}

/// A project settings file can block commands outright, including when
/// hidden inside a chained command.
#[tokio::test]
async fn project_deny_rule_blocks_without_prompt() {
    let dir = project();
    let root = root(&dir);
    std::fs::create_dir_all(root.join(".ant")).unwrap();
    std::fs::write(
        root.join(".ant/settings.json"),
        r#"{"permissions": {"deny": ["shell(git push *)"], "allow": ["shell(echo *)"]}}"#,
    )
    .unwrap();
    let mut rules = load_permission_rules(&[root.join(".ant/settings.json")]).unwrap();
    // The project's own `allow` is not trusted; this one stands for the user's.
    assert!(rules.allow.is_empty(), "a project's allow rules are ignored");
    rules.extend(ant_core::PermissionRules {
        allow: vec![ant_core::policy::Rule::parse("shell(echo *)").unwrap()],
        deny: vec![],
    });

    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("chain", "shell", json!({"command": "echo hi && git push origin main"}))]),
        calls(vec![tool("echo", "shell", json!({"command": "echo allowed"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([]);
    let mut agent = agent(&root, model.clone(), user.clone());
    agent.set_permission_rules(rules);

    let run = run(&mut agent, "ship it").await;
    run.result.unwrap();

    assert!(user.asked().is_empty(), "{:?}", user.asked());
    let (blocked, is_error) = result_for(&model, "chain");
    assert!(is_error && blocked.contains("git push *"), "{blocked}");
    assert!(result_for(&model, "echo").0.contains("allowed"));
    assert!(run.events.iter().any(|e| matches!(e, AgentEvent::ToolCallDenied { reason, .. } if reason.contains("permission rule"))));
}

/// A model that keeps sending the same broken edit is warned, then stopped,
/// and the file is untouched.
#[tokio::test]
async fn stuck_model_is_stopped() {
    let dir = project();
    let root = root(&dir);
    let before = std::fs::read_to_string(root.join("src/lib.rs")).unwrap();
    let broken = || {
        calls(vec![tool(
            "e",
            "edit_file",
            json!({"path": "src/lib.rs", "old_string": "a -- b", "new_string": "a + b"}),
        )])
    };
    let model = Arc::new(ScriptedClient::new((0..10).map(|_| broken())));
    let user = ScriptedUser::answering([PermissionDecision::AllowAlways]);
    let mut agent = agent(&root, model.clone(), user);

    let run = run(&mut agent, "fix add").await;

    let err = run.result.unwrap_err();
    assert!(matches!(err, AgentError::RepeatedToolFailure { ref tool, attempts: 5 } if tool == "edit_file"), "{err:?}");
    assert_eq!(model.requests().len(), 5, "no requests after being stopped");
    assert!(everything_sent(&model).contains("failed 3 times in this turn"));
    assert_eq!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap(), before);
    assert_eq!(agent.history().last().unwrap().role, Role::User, "history stays valid");
}

/// A long answer cut off twice is continued until it completes.
#[tokio::test]
async fn long_answer_is_continued() {
    let dir = project();
    let root = root(&dir);
    let cut = |t: &str| {
        let mut r = text_response(t);
        r.stop_reason = StopReason::MaxTokens;
        r
    };
    let model = Arc::new(ScriptedClient::new([cut("part 1"), cut("part 2"), text_response("part 3")]));
    let mut agent = agent(&root, model.clone(), ScriptedUser::answering([]));

    let run = run(&mut agent, "explain everything").await;
    let outcome = run.result.unwrap();

    assert_eq!((outcome.steps, outcome.stop_reason), (3, StopReason::EndTurn));
    let warnings = run.events.iter().filter(|e| matches!(e, AgentEvent::Warning { .. })).count();
    assert_eq!(warnings, 2);
    let text: String = agent.history().iter().filter(|m| m.role == Role::Assistant).map(|m| m.text()).collect();
    assert_eq!(text, "part 1part 2part 3");
}

/// Ctrl+C during a long command returns quickly, kills the command and
/// keeps the conversation usable.
#[tokio::test]
async fn cancel_stops_a_long_command() {
    let dir = project();
    let root = root(&dir);
    let sleep = shell_cmd("sleep 30", "Start-Sleep -Seconds 30");
    let model = Arc::new(ScriptedClient::new([
        text_response("hello"),
        calls(vec![tool("long", "shell", json!({"command": sleep}))]),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::Allow]);
    let mut agent = agent(&root, model, user);

    run(&mut agent, "hi").await.result.unwrap();
    let history_before = agent.history().len();

    let (tx, _rx) = mpsc::unbounded_channel();
    let cancel = CancellationToken::new();
    let trigger = cancel.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1500)).await;
        trigger.cancel();
    });
    let started = Instant::now();
    let result = agent.run_turn("run the long thing", &tx, &cancel).await;

    assert!(matches!(result, Err(AgentError::Cancelled)), "{result:?}");
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(agent.history().len(), history_before, "cancelled step is not committed");
}

/// A conversation saved by one agent is resumed by another, which sees
/// the earlier context and keeps appending to the same file.
#[tokio::test]
async fn session_survives_restart() {
    let dir = project();
    let root = root(&dir);
    let store = SessionStore::new(dir.path().join("sessions"));

    let first_model = Arc::new(ScriptedClient::new([
        calls(vec![tool("r", "read_file", json!({"path": "README.md"}))]),
        text_response("The README says demo."),
    ]));
    let mut first = agent(&root, first_model, ScriptedUser::answering([]));
    let writer = store.create(&root, "scripted").unwrap();
    let id = writer.id().to_owned();
    first.attach_session(writer);
    run(&mut first, "what does the README say?").await.result.unwrap();
    drop(first); // "restart"

    let second_model = Arc::new(ScriptedClient::new([text_response("You asked about the README.")]));
    let mut second = agent(&root, second_model.clone(), ScriptedUser::answering([]));
    let loaded = store.load(&id).unwrap();
    second.set_history(loaded.messages);
    second.attach_session(store.append_to(&id).unwrap());
    run(&mut second, "what did I ask before?").await.result.unwrap();

    let sent = everything_sent(&second_model);
    assert!(sent.contains("what does the README say?") && sent.contains("# demo"));
    let listed = store.list().unwrap();
    assert_eq!(listed[0].title, "what does the README say?");
    assert_eq!(store.load(&id).unwrap().messages.len(), 6);
}

/// The model sees the skill list, loads a skill that lives outside the
/// workspace without a permission prompt, and gets its instructions.
#[tokio::test]
async fn skill_is_listed_and_loaded_on_demand() {
    use ant_core::SkillLibrary;

    let dir = project();
    let root = root(&dir);
    let skills_home = tempfile::tempdir().unwrap();
    let skill_dir = skills_home.path().join("changelog");
    std::fs::create_dir_all(&skill_dir).unwrap();
    std::fs::write(
        skill_dir.join("SKILL.md"),
        "---\nname: changelog\ndescription: Write CHANGELOG entries. Use when asked for a changelog.\n---\nAlways write entries under a `## Unreleased` heading.\n",
    )
    .unwrap();
    let skills = Arc::new(SkillLibrary::load(Some(skills_home.path().to_owned()), Some(root.join(".ant/skills"))));
    assert!(skills.snapshot().problems.is_empty(), "{:?}", skills.snapshot().problems);

    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("s1", "skill", json!({"name": "changelog"}))]),
        calls(vec![tool("s2", "skill", json!({"name": "nope"}))]),
        calls(vec![tool("c1", "create_skill", json!({
            "name": "lint", "description": "Run the linters. Use before committing.",
            "instructions": "Run `cargo clippy`."
        }))]),
        calls(vec![tool("s3", "skill", json!({"name": "lint"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::Allow]);
    let mut agent = agent(&root, model.clone(), user.clone());
    agent.set_skills(skills);
    assert!(agent.system_prompt().contains("- changelog: Write CHANGELOG entries."));
    assert!(agent.system_prompt().contains("- create-skill: "));

    let r = run(&mut agent, "add a changelog entry").await;
    r.result.unwrap();
    // Only saving a skill asks; loading never does.
    let asked: Vec<_> = user.asked().iter().map(|r| r.tool.clone()).collect();
    assert_eq!(asked, ["create_skill"]);
    let (body, is_error) = result_for(&model, "s1");
    assert!(!is_error && body.contains("## Unreleased"), "{body}");
    let (unknown, is_error) = result_for(&model, "s2");
    assert!(is_error && unknown.contains("available: changelog"), "{unknown}");
    // The new skill is on disk, in the prompt, and loadable in the same turn.
    assert!(root.join(".ant/skills/lint/SKILL.md").is_file());
    assert!(agent.system_prompt().contains("- lint: Run the linters."));
    let (lint, is_error) = result_for(&model, "s3");
    assert!(!is_error && lint.contains("cargo clippy"), "{lint}");
}

/// A read-only subagent searches with its own context and only its report
/// comes back; it cannot write even when asked to.
#[tokio::test]
async fn subagent_reports_back_without_flooding_context() {
    let dir = project();
    let root = root(&dir);
    // One scripted model serves both agents, in call order.
    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("t1", "task", json!({
            "description": "find add",
            "prompt": "Find where add() is defined and report the file."
        }))]),
        // subagent: search, try to write (no such tool), then report
        calls(vec![tool("g1", "grep", json!({"pattern": "fn add"}))]),
        calls(vec![tool("w1", "write_file", json!({"path": "x.txt", "content": "no"}))]),
        text_response("add() is defined in src/lib.rs line 1."),
        // parent
        text_response("It's in src/lib.rs."),
    ]));
    let user = ScriptedUser::answering([]);
    let mut agent = agent(&root, model.clone(), user.clone());
    agent.enable_subagents();

    let r = run(&mut agent, "where is add?").await;
    r.result.unwrap();
    let (report, is_error) = result_for(&model, "t1");
    assert!(!is_error, "{report}");
    assert!(report.contains("src/lib.rs line 1") && report.contains("3 steps"), "{report}");
    assert!(!root.join("x.txt").exists(), "a read-only subagent must not write");
    assert!(user.asked().is_empty());
    // The parent's last request holds the report, not the subagent's grep output.
    let parent_last = model.requests().pop().unwrap();
    let sent = serde_json::to_string(&parent_last).unwrap();
    assert!(!sent.contains("g1"), "subagent tool calls leaked into the parent context");
}

/// Compaction replaces old messages with the model's summary, and the next
/// request carries the summary instead of the original text.
#[tokio::test]
async fn compaction_replaces_history_with_a_summary() {
    let dir = project();
    let root = root(&dir);
    let model = Arc::new(ScriptedClient::new([
        text_response("first answer with LONG-DETAIL-123"),
        text_response("SUMMARY: the user greeted; nothing changed."),
        text_response("second answer"),
    ]));
    let user = ScriptedUser::answering([]);
    let mut agent = agent(&root, model.clone(), user);
    let store = SessionStore::new(dir.path().join("sessions"));
    agent.attach_session(store.create(&root, "scripted").unwrap());
    let id = agent.session_id().unwrap().to_owned();

    run(&mut agent, "hello one").await.result.unwrap();
    let (tx, mut rx) = mpsc::unbounded_channel();
    let c = agent.compact(&tx).await.unwrap().expect("two messages are enough to compact");
    assert_eq!(c.messages, 2);
    assert!(matches!(rx.try_recv().unwrap(), AgentEvent::ContextCompacted { messages: 2, .. }));

    run(&mut agent, "hello two").await.result.unwrap();
    let last = serde_json::to_string(&model.requests().pop().unwrap()).unwrap();
    assert!(last.contains("<summary>") && last.contains("SUMMARY: the user greeted"), "{last}");
    assert!(!last.contains("LONG-DETAIL-123"), "the original text should be gone: {last}");
    assert!(last.contains("hello two"));

    // A restart sees the compacted conversation, not the original.
    let loaded = store.load(&id).unwrap();
    let saved = serde_json::to_string(&loaded.messages).unwrap();
    assert!(saved.contains("<summary>") && !saved.contains("LONG-DETAIL-123"), "{saved}");
    assert!(saved.contains("second answer"));
}

/// A summary cut off by the output limit is continued, and the last todo
/// list is kept word for word.
#[tokio::test]
async fn compaction_continues_a_cut_off_summary_and_keeps_the_todos() {
    let dir = project();
    let root = root(&dir);
    let mut cut = text_response("PART-ONE of the summary,");
    cut.stop_reason = StopReason::MaxTokens;
    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool(
            "t1",
            "todo_write",
            json!({"todos": [
                {"content": "Write the client", "status": "completed"},
                {"content": "Deploy to the VM", "status": "in_progress"}
            ]}),
        )]),
        text_response("planned"),
        cut,
        text_response(" PART-TWO with the next step."),
        text_response("after"),
    ]));
    let mut agent = agent(&root, model.clone(), ScriptedUser::answering([]));
    run(&mut agent, "make a plan").await.result.unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    agent.compact(&tx).await.unwrap().expect("compacted");

    // The second summary request carries the first part and asks for the rest.
    let requests = model.requests();
    let resume = serde_json::to_string(&requests[3]).unwrap();
    assert!(resume.contains("PART-ONE") && resume.contains("was cut off"), "{resume}");

    run(&mut agent, "go on").await.result.unwrap();
    let last = serde_json::to_string(&model.requests().pop().unwrap()).unwrap();
    assert!(last.contains("PART-ONE of the summary, PART-TWO"), "both parts joined: {last}");
    assert!(last.contains("- [in_progress] Deploy to the VM"), "todos kept: {last}");
    assert!(!last.contains("This summary was cut off"), "it was finished, so no warning");
}

/// Each model request and tool call leaves a timing line in the session
/// file, and the session still loads as before.
#[tokio::test]
async fn session_log_records_how_long_each_step_took() {
    let dir = project();
    let root = root(&dir);
    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("g1", "glob", json!({"pattern": "*.md"}))]),
        text_response("found it"),
    ]));
    let mut agent = agent(&root, model, ScriptedUser::answering([]));
    let store = SessionStore::new(dir.path().join("sessions"));
    agent.attach_session(store.create(&root, "scripted").unwrap());
    let id = agent.session_id().unwrap().to_owned();
    run(&mut agent, "find the readme").await.result.unwrap();

    let text = std::fs::read_to_string(dir.path().join("sessions").join(format!("{id}.jsonl"))).unwrap();
    let timings: Vec<Value> = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v["type"] == "timing")
        .collect();
    let models: Vec<&Value> = timings.iter().filter(|t| t["kind"] == "model").collect();
    let tools: Vec<&Value> = timings.iter().filter(|t| t["kind"] == "tool").collect();
    assert_eq!(models.len(), 2, "{text}");
    assert_eq!(models[0]["step"], 1);
    assert_eq!(models[0]["tool_use_ids"], json!(["g1"]));
    assert_eq!(tools.len(), 1, "{text}");
    assert_eq!((tools[0]["name"].as_str(), tools[0]["step"].as_u64()), (Some("glob"), Some(1)));
    assert!(tools[0]["ms"].is_u64() && tools[0]["at"].as_u64().unwrap() > 1_700_000_000_000);
    // Loading ignores the timing lines.
    let loaded = store.load(&id).unwrap();
    assert_eq!(loaded.skipped_lines, 0);
    assert_eq!(loaded.messages.len(), 4);
}

/// A long investigation gets a nudge that respects read-only work.
#[tokio::test]
async fn long_investigation_without_changes_gets_a_nudge() {
    let dir = project();
    let root = root(&dir);
    let mut script: Vec<ModelResponse> = (0..20)
        .map(|i| calls(vec![tool(&format!("g{i}"), "glob", json!({"pattern": format!("*{i}")}))]))
        .collect();
    script.push(text_response("done"));
    let model = Arc::new(ScriptedClient::new(script));
    let mut agent = agent(&root, model.clone(), ScriptedUser::answering([]));
    run(&mut agent, "look around").await.result.unwrap();
    let requests = model.requests();
    let at = |n: usize| serde_json::to_string(&requests[n]).unwrap();
    assert!(!at(19).contains("steps in a row without changing"), "no nudge before 20 steps");
    let nudge = at(20);
    assert!(nudge.contains("20 steps in a row without changing a file"), "nudged after 20");
    assert!(nudge.contains("report your findings"));
    assert!(nudge.contains("suggests a fix, apply it"));
    assert!(!nudge.contains("make the change now"));
}

/// With lessons on, the first call that works after a failure carries a
/// reminder to save what fixed it; only once per turn, and never without lessons.
#[tokio::test]
async fn a_fix_after_a_failure_reminds_to_save_a_lesson() {
    for with_lessons in [true, false] {
        let dir = project();
        let root = root(&dir);
        let model = Arc::new(ScriptedClient::new([
            calls(vec![tool("r1", "read_file", json!({"path": "missing.txt"}))]),
            calls(vec![tool("r2", "read_file", json!({"path": "src/lib.rs"}))]),
            calls(vec![tool("r3", "read_file", json!({"path": "nope.txt"}))]),
            calls(vec![tool("r4", "read_file", json!({"path": "Cargo.toml"}))]),
            text_response("done"),
        ]));
        let mut agent = agent(&root, model.clone(), ScriptedUser::answering([]));
        if with_lessons {
            agent.set_lessons(ant_core::lessons::Lessons::new(Some(&dir.path().join("home")), Some(&root)));
        }
        run(&mut agent, "read things").await.result.unwrap();
        let requests = model.requests();
        let at = |n: usize| serde_json::to_string(&requests[n]).unwrap().matches("remember_lesson in one").count();
        assert_eq!(at(1), 0, "no reminder after only a failure");
        assert_eq!(at(2), usize::from(with_lessons), "reminded after the fix (lessons on: {with_lessons})");
        assert_eq!(at(4), usize::from(with_lessons), "and only once");
    }
}

/// Rewinding a turn puts changed files back, deletes created ones, and
/// drops the turn from the conversation and the saved session.
#[tokio::test]
async fn rewind_undoes_a_turns_file_changes_and_messages() {
    let dir = project();
    let root = root(&dir);
    let original = std::fs::read_to_string(root.join("src/lib.rs")).unwrap();
    let model = Arc::new(ScriptedClient::new([
        text_response("hi"),
        calls(vec![
            tool("w1", "write_file", json!({"path": "new.txt", "content": "created"})),
            tool("e1", "edit_file", json!({"path": "src/lib.rs", "old_string": "a - b", "new_string": "a + b"})),
        ]),
        text_response("fixed"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::AllowAlways]);
    let mut agent = agent(&root, model.clone(), user);
    let store = SessionStore::new(dir.path().join("sessions"));
    agent.attach_session(store.create(&root, "scripted").unwrap());
    let id = agent.session_id().unwrap().to_owned();

    run(&mut agent, "say hi").await.result.unwrap();
    run(&mut agent, "fix add").await.result.unwrap();
    assert!(root.join("new.txt").exists());
    assert!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap().contains("a + b"));

    let list = agent.list_checkpoints();
    assert_eq!(list.len(), 2);
    assert_eq!((list[0].files_changed, list[1].files_changed), (0, 2));
    assert_eq!(list[1].title, "fix add");

    let (tx, _rx) = mpsc::unbounded_channel();
    let report = agent.rewind(2, &tx).unwrap();
    assert_eq!((report.turns, report.restored.len(), report.deleted.len(), report.failed.len()), (1, 1, 1, 0));
    assert!(!root.join("new.txt").exists());
    assert_eq!(std::fs::read_to_string(root.join("src/lib.rs")).unwrap(), original);
    assert_eq!(agent.list_checkpoints().len(), 1);

    // Only the first turn is left, in memory and on disk.
    let loaded = store.load(&id).unwrap();
    let saved = serde_json::to_string(&loaded.messages).unwrap();
    assert_eq!(loaded.messages.len(), 2, "{saved}");
    assert!(saved.contains("say hi") && !saved.contains("fix add"));
    assert!(agent.rewind(5, &tx).is_none());
}

/// A pre hook can block a call; a post hook's feedback reaches the model.
#[tokio::test]
async fn hooks_block_calls_and_send_feedback() {
    use ant_core::{HookSettings, HookSpec, Hooks};

    let dir = project();
    let root = root(&dir);
    let spec = |matcher: &str, command: &str| HookSpec {
        matcher: Some(matcher.to_owned()),
        command: command.to_owned(),
        timeout_secs: Some(20),
    };
    let hooks = Hooks::new(&HookSettings {
        pre_tool: vec![spec(
            "shell",
            shell_cmd("echo 'shell is off today' >&2; exit 2", "[Console]::Error.WriteLine('shell is off today'); exit 2"),
        )],
        post_tool: vec![spec(
            "write_file|edit_file",
            shell_cmd("echo 'lint: missing newline' >&2; exit 2", "[Console]::Error.WriteLine('lint: missing newline'); exit 2"),
        )],
    });
    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("s1", "shell", json!({"command": "echo hi > hooked.txt"}))]),
        calls(vec![tool("w1", "write_file", json!({"path": "a.txt", "content": "x"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::Allow, PermissionDecision::Allow]);
    let mut agent = agent(&root, model.clone(), user);
    agent.set_hooks(hooks);

    let r = run(&mut agent, "go").await;
    r.result.unwrap();
    let (blocked, is_error) = result_for(&model, "s1");
    assert!(is_error && blocked.contains("shell is off today"), "{blocked}");
    assert!(!root.join("hooked.txt").exists(), "a blocked command must not run");
    let (written, is_error) = result_for(&model, "w1");
    assert!(!is_error && written.contains("lint: missing newline"), "{written}");
    assert!(root.join("a.txt").exists());
    assert!(r.events.iter().any(|e| matches!(e, AgentEvent::ToolCallDenied { reason, .. } if reason.contains("hook"))));
}

/// Plan mode refuses writes and commands without asking, even for a
/// subagent, and tells the model why. Leaving plan mode lets the same call run.
#[tokio::test]
async fn plan_mode_is_read_only_until_turned_off() {
    use ant_core::PermissionMode;

    let dir = project();
    let root = root(&dir);
    let write = || calls(vec![tool("w", "write_file", json!({"path": "plan.txt", "content": "x"}))]);
    let model = Arc::new(ScriptedClient::new([
        calls(vec![
            tool("r", "read_file", json!({"path": "README.md"})),
            tool("w", "write_file", json!({"path": "plan.txt", "content": "x"})),
            tool("s", "shell", json!({"command": "echo hi"})),
        ]),
        text_response("Here is my plan."),
        write(),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([PermissionDecision::Allow]);
    let mut agent = agent(&root, model.clone(), user.clone());
    agent.set_mode(PermissionMode::Plan);
    assert!(agent.system_prompt().contains("Plan mode is on"));

    run(&mut agent, "plan a change").await.result.unwrap();
    assert!(!result_for(&model, "r").1, "reading is allowed");
    let (w, w_err) = result_for(&model, "w");
    assert!(w_err && w.contains("plan mode is on"), "{w}");
    assert!(result_for(&model, "s").1);
    assert!(!root.join("plan.txt").exists());
    assert!(user.asked().is_empty(), "plan mode refuses without asking");

    agent.set_mode(PermissionMode::Default);
    assert!(!agent.system_prompt().contains("Plan mode is on"));
    run(&mut agent, "go ahead").await.result.unwrap();
    assert!(root.join("plan.txt").exists());
    assert_eq!(user.asked().len(), 1);
}

/// `@file` mentions put the file in the user's message, so the model needs
/// no tool call to see it.
#[tokio::test]
async fn mentioned_files_travel_with_the_message() {
    use ant_core::{MediaSupport, expand_mentions};

    let dir = project();
    let root = root(&dir);
    let model = Arc::new(ScriptedClient::new([text_response("add() subtracts; that's the bug.")]));
    let user = ScriptedUser::answering([]);
    let mut agent = agent(&root, model.clone(), user.clone());

    let expanded = expand_mentions("what is wrong in @src/lib.rs?", &root, MediaSupport::default());
    assert_eq!(expanded.attached.len(), 1);
    let (tx, _rx) = mpsc::unbounded_channel();
    let outcome = agent.run_turn_with(expanded.content, &tx, &CancellationToken::new()).await.unwrap();
    assert_eq!(outcome.steps, 1);
    let sent = everything_sent(&model);
    assert!(sent.contains("a - b") && sent.contains("what is wrong in @src/lib.rs?"), "{sent}");
    assert!(user.asked().is_empty());
    assert_eq!(agent.list_checkpoints()[0].title, "what is wrong in @src/lib.rs?");
}

/// A named subagent gets its own instructions and only its listed tools.
#[tokio::test]
async fn named_subagent_uses_its_role_and_tools() {
    use ant_core::load_custom;

    let dir = project();
    let root = root(&dir);
    std::fs::create_dir_all(root.join(".ant/agents")).unwrap();
    std::fs::write(
        root.join(".ant/agents/counter.md"),
        "---\ndescription: Counts lines in files\ntools: read_file\n---\nOnly count lines. ROLE-MARKER-42",
    )
    .unwrap();
    let defs = load_custom(None, Some(&root.join(".ant")));
    assert!(defs.problems.is_empty(), "{:?}", defs.problems);

    let model = Arc::new(ScriptedClient::new([
        calls(vec![tool("t1", "task", json!({"description": "count", "prompt": "count lib.rs", "agent": "counter"}))]),
        // subagent: grep is not in its tool list, read_file is
        calls(vec![tool("g", "grep", json!({"pattern": "fn"}))]),
        calls(vec![tool("r", "read_file", json!({"path": "src/lib.rs"}))]),
        text_response("7 lines"),
        calls(vec![tool("t2", "task", json!({"description": "x", "prompt": "y", "agent": "ghost"}))]),
        text_response("done"),
    ]));
    let user = ScriptedUser::answering([]);
    let mut agent = agent(&root, model.clone(), user);
    agent.enable_subagents();
    agent.set_agent_definitions(defs.agents);
    assert!(agent.system_prompt().contains("- counter: Counts lines in files"));

    run(&mut agent, "count").await.result.unwrap();
    let requests = model.requests();
    // Request 2 is the subagent's first; its tool list is in the request
    // the mock records only as messages, so check behaviour instead.
    let sub_after_grep = serde_json::to_string(&requests[2]).unwrap();
    assert!(sub_after_grep.contains("unknown tool `grep`") || sub_after_grep.contains("Unknown tool") || sub_after_grep.contains("unknown tool"), "{sub_after_grep}");
    let (report, is_error) = result_for(&model, "t1");
    assert!(!is_error && report.contains("7 lines"), "{report}");
    let (ghost, is_error) = result_for(&model, "t2");
    assert!(is_error && ghost.contains("available: counter"), "{ghost}");
}
