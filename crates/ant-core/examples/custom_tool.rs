//! Add a tool of your own and watch the agent use it. Runs offline: a scripted model stands in for
//! ant-queen, so this needs no account and no network.
//!
//! ```text
//! cargo run -p ant-core --example custom_tool
//! ```

use std::sync::Arc;

use ant_core::llm::mock::{ScriptedClient, text_response, tool_response};
use ant_core::permission::AllowAll;
use ant_core::policy::Operation;
use ant_core::tools::schema_for;
use ant_core::{Agent, AgentConfig, AgentEvent, CancellationToken, Tool, ToolContext, ToolError, ToolRegistry};
use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::mpsc;

/// What the model sends to the tool.
#[derive(Deserialize, JsonSchema)]
struct Input {
    /// The text to count the words of.
    text: String,
}

struct WordCount;

#[async_trait]
impl Tool for WordCount {
    fn name(&self) -> &'static str {
        "word_count"
    }

    fn description(&self) -> &'static str {
        "Counts the words in a piece of text."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    /// This tool touches nothing: no file, no command. Say so, and the permission policy lets it
    /// through. A tool that writes a file would return `Operation::Write(path)` here instead.
    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        Vec::new()
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        format!("count the words of {} characters", input["text"].as_str().map_or(0, str::len))
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = ant_core::tools::parse_input("word_count", input)?;
        Ok(input.text.split_whitespace().count().to_string())
    }
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // The model's side of the conversation: ask for the tool, then answer with what it returned.
    let model = ScriptedClient::new([
        tool_response("call-1", "word_count", json!({"text": "ant code talks to ant queen"})),
        text_response("That sentence has 6 words."),
    ]);

    let mut tools = ToolRegistry::new();
    tools.register(WordCount);

    let cwd = std::env::current_dir()?;
    let mut agent = Agent::new(Arc::new(model), tools, Arc::new(AllowAll), ToolContext::new(&cwd), AgentConfig::new("any-model", &cwd));

    // The agent reports what it does as events; a front-end draws them.
    let (events, mut rx) = mpsc::unbounded_channel();
    let printer = tokio::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                AgentEvent::ToolCallStarted { name, summary, .. } => println!("tool   {name}: {summary}"),
                AgentEvent::ToolCallFinished { name, preview, is_error, .. } => println!("result {name}: {preview} (error: {is_error})"),
                AgentEvent::TextDelta { text } => println!("model  {text}"),
                _ => {}
            }
        }
    });

    let outcome = agent.run_turn("How many words are in \"ant code talks to ant queen\"?", &events, &CancellationToken::new()).await?;
    drop(events);
    printer.await?;
    println!("done in {} steps", outcome.steps);
    Ok(())
}
