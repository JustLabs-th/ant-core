//! Measures prompt caching against a real model: the same multi-step task
//! with caching on and off, printing the token breakdown. Ignored by default:
//!
//! ```text
//! cargo test -p ant-core --test live_cache -- --ignored --nocapture
//! ```

#![allow(clippy::unwrap_used, clippy::expect_used)] // test code: panics are failures

use std::path::Path;
use std::sync::Arc;

use ant_core::permission::AllowAll;
use ant_core::{
    Agent, AgentConfig, AnthropicClient, CancellationToken, ToolContext, ToolRegistry,
    Usage, error_chain,
};
use tokio::sync::mpsc;

fn client(cache: bool) -> (Arc<AnthropicClient>, String) {
    let env = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../.env");
    let _ = dotenvy::from_path_override(env);
    let c = AnthropicClient::from_env()
        .unwrap_or_else(|e| panic!("live tests need credentials: {}", error_chain(&e)))
        .with_prompt_cache(cache);
    let model = std::env::var("ANT_MODEL").unwrap_or_else(|_| "claude-sonnet-5-5".to_owned());
    (Arc::new(c), model)
}

async fn run(cache: bool) -> (usize, Usage) {
    let (client, model) = client(cache);
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("p");
    std::fs::create_dir_all(root.join("src")).unwrap();
    for i in 0..6 {
        let body: String = (0..80).map(|j| format!("pub fn f{i}_{j}(x: i32) -> i32 {{ x + {j} }}\n")).collect();
        std::fs::write(root.join(format!("src/m{i}.rs")), body).unwrap();
    }
    let mut agent = Agent::new(
        client,
        ToolRegistry::with_defaults(),
        Arc::new(AllowAll),
        ToolContext::new(&root),
        AgentConfig::new(model, &root),
    );
    let (tx, _rx) = mpsc::unbounded_channel();
    let o = agent
        .run_turn(
            "Read src/m0.rs through src/m5.rs one file at a time (one read_file call per \
             step, in order), then tell me how many functions there are in total. Don't change anything.",
            &tx,
            &CancellationToken::new(),
        )
        .await
        .unwrap_or_else(|e| panic!("turn failed: {}", error_chain(&e)));
    (o.steps, o.usage)
}

#[tokio::test]
#[ignore = "calls a real model API"]
async fn live_measure_prompt_cache() {
    for cache in [false, true] {
        let (steps, u) = run(cache).await;
        let total = u.input_tokens + u.cache_read_input_tokens + u.cache_creation_input_tokens;
        let hit = u.cache_read_input_tokens * 100 / total.max(1);
        println!(
            "cache={cache:<5} steps={steps:<2} input(uncached)={:<7} cache_read={:<7} cache_write={:<6} total_in={total:<7} hit={hit}% out={}",
            u.input_tokens, u.cache_read_input_tokens, u.cache_creation_input_tokens, u.output_tokens
        );
    }
}
