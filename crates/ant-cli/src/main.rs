//! `ant` — terminal front-end for Ant Code.

mod dotenv;
mod logging;
mod paths;
mod repl;
mod ui;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::Parser;

#[derive(Debug, Parser)]
#[command(name = "ant", version, about = "Ant Code: a coding agent in your terminal")]
pub struct Args {
    /// Model to use.
    #[arg(long, env = "ANT_MODEL", default_value = "claude-sonnet-5-5")]
    pub model: String,

    /// Directory the agent works in. Defaults to the current directory.
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Maximum model requests per turn.
    #[arg(long, default_value_t = 50)]
    pub max_steps: usize,

    /// Maximum output tokens per model request.
    #[arg(long, default_value_t = 8192)]
    pub max_tokens: u32,

    /// Model context window in tokens; old tool output is pruned near this size.
    #[arg(long, env = "ANT_CONTEXT_WINDOW", default_value_t = 200_000)]
    pub context_window: u64,

    /// Resume a saved session by id (see /sessions).
    #[arg(long, value_name = "ID", conflicts_with = "continue_last")]
    pub resume: Option<String>,

    /// Resume the most recent session started in this directory.
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// Approve every tool call without asking. Dangerous.
    #[arg(long)]
    pub yes: bool,

    /// Run a single prompt and exit instead of starting the REPL.
    #[arg(short, long)]
    pub prompt: Option<String>,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Before parsing, so clap's `env = ...` defaults can come from .env.
    let dotenv = dotenv::load();
    let args = Args::parse();

    let log = match logging::init() {
        Ok(log) => Some(log),
        Err(err) => {
            eprintln!("warning: file logging is disabled: {err:#}");
            None
        }
    };
    dotenv.log();
    dotenv.print_errors();
    let log_dir = log.as_ref().map(|l| l.dir.clone());

    match repl::run(args, log_dir.as_deref()).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            tracing::error!(error = %format!("{err:#}"), "fatal error");
            ui::print_error(&err, log_dir.as_deref());
            ExitCode::FAILURE
        }
    }
}
