//! One prompt against ant-queen, no UI: the agent works in the current folder and the answer is
//! printed as it streams. Calls that would need a person's approval are refused, since nobody is
//! here to give it; read-only calls go through.
//!
//! ```text
//! $env:ANT_GATEWAY_URL = "https://queen.example/v1"   # ant-queen, up to /v1
//! $env:ANT_GATEWAY_KEY = "..."                         # an ant-queen key
//! $env:ANT_MODEL = "alias"                             # a model alias it allows
//! cargo run -p ant-core --example headless -- "what does this crate do?"
//! ```

use std::io::Write as _;
use std::sync::Arc;

use ant_core::{
    Agent, AgentConfig, AgentEvent, CancellationToken, OpenAiClient, PermissionDecision, PermissionHandler, PermissionRequest,
    ToolContext, ToolRegistry, error_chain,
};
use async_trait::async_trait;
use tokio::sync::mpsc;

/// There is nobody to ask, so anything that needs asking is refused (the model is told why).
struct Nobody;

#[async_trait]
impl PermissionHandler for Nobody {
    async fn decide(&self, _request: &PermissionRequest) -> PermissionDecision {
        PermissionDecision::Unavailable
    }
}

fn need(name: &str) -> String {
    std::env::var(name).unwrap_or_else(|_| {
        eprintln!("set {name} (see the top of this file)");
        std::process::exit(2);
    })
}

#[tokio::main]
async fn main() {
    let prompt = std::env::args().skip(1).collect::<Vec<_>>().join(" ");
    if prompt.trim().is_empty() {
        eprintln!("usage: headless <prompt>");
        std::process::exit(2);
    }
    let client = OpenAiClient::new(need("ANT_GATEWAY_KEY"), &need("ANT_GATEWAY_URL")).unwrap_or_else(|e| {
        eprintln!("could not set up the client: {}", error_chain(&e));
        std::process::exit(1);
    });
    let Ok(cwd) = std::env::current_dir() else {
        eprintln!("could not read the current folder");
        std::process::exit(1);
    };
    let mut agent = Agent::new(
        Arc::new(client),
        ToolRegistry::with_defaults(),
        Arc::new(Nobody),
        ToolContext::new(&cwd),
        AgentConfig::new(need("ANT_MODEL"), &cwd),
    );

    let (events, mut rx) = mpsc::unbounded_channel();
    let printer = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::TextDelta { text } => {
                    print!("{text}");
                    let _ = std::io::stdout().flush();
                }
                AgentEvent::ToolCallStarted { name, summary, .. } => eprintln!("\n[{name}] {summary}"),
                AgentEvent::ToolCallDenied { name, reason, .. } => eprintln!("\n[{name}] not run: {reason}"),
                _ => {}
            }
        }
    });

    let result = agent.run_turn(&prompt, &events, &CancellationToken::new()).await;
    drop(events);
    let _ = printer.await;
    println!();
    if let Err(e) = result {
        eprintln!("{}", error_chain(&e));
        std::process::exit(1);
    }
}
