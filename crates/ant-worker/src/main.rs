use std::path::PathBuf;

use anyhow::{Context, Result};
use ant_codex::{AppServer, Launch};
use ant_worker::credential::Credential;
use ant_worker::sessions::{Sessions, Start};
use ant_worker::{enroll, link};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "ant-worker", version, about = "Runs Codex on an edge machine, driven through ant-queen")]
struct Cli {
    /// Where the worker keeps its credential and Codex's home, `codex` (default: ~/.ant-worker, or ANT_WORKER_HOME).
    /// Codex's own config.toml there names its model provider and sandbox.
    #[arg(long, global = true, env = "ANT_WORKER_HOME")]
    home: Option<PathBuf>,
    /// The Codex binary (default: `codex` on the PATH).
    #[arg(long, global = true, env = "ANT_CODEX_BIN", default_value = "codex")]
    codex: PathBuf,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn an enrollment token from the Admin UI (Workers → Add) into this machine's credential.
    Enroll {
        /// Queen's address, for example https://ant-queen.example
        #[arg(long)]
        server: String,
        #[arg(long)]
        token: String,
    },
    /// Connect to queen and stay connected.
    Run,
}

fn home(given: Option<PathBuf>) -> Result<PathBuf> {
    if let Some(home) = given {
        return Ok(home);
    }
    let user = std::env::var_os("USERPROFILE").or_else(|| std::env::var_os("HOME")).context("cannot find the home folder; pass --home")?;
    Ok(PathBuf::from(user).join(".ant-worker"))
}

/// Each session gets its own Codex app-server, all sharing one Codex home.
fn start_codex(binary: PathBuf, codex_home: PathBuf) -> Start {
    Box::new(move || {
        let launch = Launch {
            binary: binary.clone(),
            home: codex_home.clone(),
            config: Vec::new(),
            env: Vec::new(),
            client: "ant-worker",
            version: env!("CARGO_PKG_VERSION"),
        };
        Box::pin(async move {
            tokio::fs::create_dir_all(&launch.home)
                .await
                .map_err(|error| format!("cannot create {}: {error}", launch.home.display()))?;
            AppServer::start(launch).await
        })
    })
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive("ant_worker=info".parse()?)).init();
    let cli = Cli::parse();
    let home = home(cli.home)?;
    match cli.command {
        Command::Enroll { server, token } => {
            let credential = enroll::enroll(&server, &token).await?;
            credential.save(&home)?;
            println!("Enrolled as {}. Run `ant-worker run` to connect.", credential.worker_id);
            Ok(())
        }
        Command::Run => {
            let credential = Credential::load(&home)?;
            let sessions = Sessions::new(start_codex(cli.codex, home.join("codex")));
            link::run(credential, sessions).await
        }
    }
}
