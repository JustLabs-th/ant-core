//! `ant` — terminal front-end for Ant Code.

mod auth;
mod headless;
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
    /// Model alias to use [default: settings.json `model`, else the first ant-queen allows you].
    #[arg(long, env = "ANT_MODEL")]
    pub model: Option<String>,

    /// Directory the agent works in. Defaults to the current directory.
    #[arg(long)]
    pub cwd: Option<PathBuf>,

    /// Maximum model requests per turn (default: settings.json `max_steps`, else 200; 0 is no limit).
    #[arg(long)]
    pub max_steps: Option<usize>,

    /// Maximum output tokens per model request (default: settings.json `max_tokens`, else 8192).
    #[arg(long)]
    pub max_tokens: Option<u32>,

    /// Model context window in tokens; old tool output is pruned near this size.
    /// [default: settings.json `context_window`, else 200000]
    #[arg(long, env = "ANT_CONTEXT_WINDOW")]
    pub context_window: Option<u64>,

    /// Resume a saved session by id (see /sessions).
    #[arg(long, value_name = "ID", conflicts_with = "continue_last")]
    pub resume: Option<String>,

    /// Resume the most recent session started in this directory.
    #[arg(short = 'c', long = "continue")]
    pub continue_last: bool,

    /// Permission mode: default, accept-edits, plan or auto.
    #[arg(long, value_name = "MODE")]
    pub mode: Option<String>,

    /// Reasoning tokens per request, for models with extended thinking.
    #[arg(long, value_name = "TOKENS")]
    pub thinking: Option<u32>,

    /// Approve every tool call without asking. Dangerous.
    #[arg(long)]
    pub yes: bool,

    /// With --prompt: `text` (default) or `json`, which prints one JSON
    /// event per line and a final `result` line, for scripts and CI.
    /// Nothing asks in json mode: calls that would ask are refused, so use
    /// --yes or allow rules for what the run needs.
    #[arg(long, value_name = "FORMAT", default_value = "text", requires = "prompt")]
    pub output: String,

    /// Run a single prompt and exit instead of starting the REPL.
    #[arg(short, long)]
    pub prompt: Option<String>,

    /// Sign in to ant-queen with your company account, then exit.
    #[arg(long, conflicts_with_all = ["logout", "prompt"])]
    pub login: bool,

    /// Sign out of ant-queen, then exit.
    #[arg(long, conflicts_with = "prompt")]
    pub logout: bool,
}

#[tokio::main]
async fn main() -> ExitCode {
    // Started to run one sandboxed command for the shell tool? Do that and exit, before anything else.
    ant_core::sandbox::run_launcher_if_asked();
    let args = Args::parse();
    auth::setup();

    let log = match logging::init() {
        Ok(log) => Some(log),
        Err(err) => {
            eprintln!("warning: file logging is disabled: {err:#}");
            None
        }
    };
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
