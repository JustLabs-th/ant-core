//! Interactive loop: read a prompt, drive the agent, render events.

use std::io::Write;
use std::path::Path;
use std::sync::Arc;

use anyhow::{Context, Result, bail};
use ant_core::permission::AllowAll;
use ant_core::{
    Agent, AgentConfig, AgentError, AnthropicClient, PermissionDecision, PermissionHandler,
    PermissionRequest, ToolContext, ToolRegistry, TurnOutcome,
};
use async_trait::async_trait;
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};
use tokio::sync::{mpsc, oneshot};

use crate::Args;
use crate::ui::{self, Renderer};

type StdinLines = Lines<BufReader<Stdin>>;

pub async fn run(args: Args, log_dir: Option<&Path>) -> Result<()> {
    let cwd = match &args.cwd {
        Some(p) => std::path::absolute(p)
            .with_context(|| format!("invalid --cwd path {}", p.display()))?,
        None => std::env::current_dir().context("could not read the current directory")?,
    };
    if !cwd.is_dir() {
        bail!("working directory {} does not exist or is not a folder", cwd.display());
    }

    let client = AnthropicClient::from_env()?;

    // Permission prompts travel to this task, which owns stdin.
    let (prompt_tx, mut prompt_rx) = mpsc::channel::<PermissionPrompt>(1);
    let permissions: Arc<dyn PermissionHandler> = if args.yes {
        Arc::new(AllowAll)
    } else {
        Arc::new(CliPermissions { tx: prompt_tx })
    };

    let mut config = AgentConfig::new(args.model.clone(), &cwd);
    config.max_steps = args.max_steps;
    config.max_tokens = args.max_tokens;
    tracing::info!(model = %config.model, cwd = %cwd.display(), auto_approve = args.yes, "session started");

    let mut agent = Agent::new(
        Arc::new(client),
        ToolRegistry::with_defaults(),
        permissions,
        ToolContext::new(&cwd),
        config,
    );
    let mut stdin = BufReader::new(tokio::io::stdin()).lines();

    if let Some(prompt) = &args.prompt {
        let outcome = drive_turn(&mut agent, prompt, &mut prompt_rx, &mut stdin).await?;
        if let Some(outcome) = outcome {
            ui::print_outcome(&outcome);
        }
        return Ok(());
    }

    println!("Ant Code · {} · {}", args.model, cwd.display());
    if args.yes {
        println!("warning: --yes is on; tool calls run without asking");
    }
    println!("Type /help for commands, /exit to quit.\n");

    loop {
        print!("> ");
        std::io::stdout().flush().context("could not write to the terminal")?;
        let Some(line) = stdin.next_line().await.context("could not read from stdin")? else {
            break; // EOF (Ctrl+D / Ctrl+Z)
        };
        let input = line.trim();
        match input {
            "" => continue,
            "/exit" | "/quit" => break,
            "/clear" => {
                agent.clear();
                println!("conversation cleared");
                continue;
            }
            "/help" => {
                println!("/clear  start a new conversation\n/exit   quit\nCtrl+C  stop the current turn");
                continue;
            }
            _ => {}
        }

        match drive_turn(&mut agent, input, &mut prompt_rx, &mut stdin).await {
            Ok(Some(outcome)) => ui::print_outcome(&outcome),
            Ok(None) => println!("(interrupted; the unfinished step was discarded)"),
            Err(err) => {
                tracing::error!(error = %ant_core::error_chain(&err), "turn failed");
                ui::print_error(&err.into(), log_dir);
            }
        }
        println!();
    }
    Ok(())
}

/// Runs one turn while rendering events and answering permission prompts.
/// Returns `Ok(None)` if the user pressed Ctrl+C.
async fn drive_turn(
    agent: &mut Agent,
    input: &str,
    prompts: &mut mpsc::Receiver<PermissionPrompt>,
    stdin: &mut StdinLines,
) -> Result<Option<TurnOutcome>, AgentError> {
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut renderer = Renderer::default();
    let turn = agent.run_turn(input, &tx);
    tokio::pin!(turn);

    let result = loop {
        tokio::select! {
            // Render queued events before showing a prompt or finishing.
            biased;
            Some(event) = rx.recv() => renderer.render(event),
            Some(prompt) = prompts.recv() => {
                while let Ok(event) = rx.try_recv() {
                    renderer.render(event);
                }
                renderer.finish();
                let decision = ask_permission(&prompt.request, stdin).await;
                let _ = prompt.reply.send(decision);
            }
            result = &mut turn => break Some(result),
            _ = tokio::signal::ctrl_c() => {
                tracing::info!("turn interrupted by user");
                break None;
            }
        }
    };

    while let Ok(event) = rx.try_recv() {
        renderer.render(event);
    }
    renderer.finish();
    result.transpose()
}

async fn ask_permission(request: &PermissionRequest, stdin: &mut StdinLines) -> PermissionDecision {
    loop {
        print!(
            "  allow {} `{}`? [y]es / [n]o / [a]lways for {}: ",
            request.tool, request.summary, request.tool
        );
        let _ = std::io::stdout().flush();
        let answer = match stdin.next_line().await {
            Ok(Some(line)) => line.trim().to_ascii_lowercase(),
            Ok(None) | Err(_) => return PermissionDecision::Deny,
        };
        match answer.as_str() {
            "y" | "yes" => return PermissionDecision::Allow,
            "n" | "no" => return PermissionDecision::Deny,
            "a" | "always" => return PermissionDecision::AlwaysAllowTool,
            _ => println!("  please answer y, n or a"),
        }
    }
}

struct PermissionPrompt {
    request: PermissionRequest,
    reply: oneshot::Sender<PermissionDecision>,
}

/// Forwards permission requests to the REPL task, which owns the terminal.
struct CliPermissions {
    tx: mpsc::Sender<PermissionPrompt>,
}

#[async_trait]
impl PermissionHandler for CliPermissions {
    async fn decide(&self, request: &PermissionRequest) -> PermissionDecision {
        let (reply, answer) = oneshot::channel();
        let prompt = PermissionPrompt {
            request: request.clone(),
            reply,
        };
        if self.tx.send(prompt).await.is_err() {
            return PermissionDecision::Deny;
        }
        answer.await.unwrap_or(PermissionDecision::Deny)
    }
}
