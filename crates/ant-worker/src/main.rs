use std::path::PathBuf;
use std::sync::Arc;

use anyhow::{Context, Result};
use ant_worker::credential::Credential;
use ant_worker::launch::{self, Setup};
use ant_worker::sessions::{Sessions, Start};
use ant_worker::{enroll, link};
use clap::{Parser, Subcommand};

#[derive(Parser)]
#[command(name = "ant-worker", version, about = "Runs Codex on an edge machine, driven through ant-queen")]
struct Cli {
    /// Where the worker keeps its credential and each person's Codex home, `people/<hash>` (default: ~/.ant-worker,
    /// or ANT_WORKER_HOME). The model provider, sandbox, approvals and command rules come from queen with each session.
    #[arg(long, global = true, env = "ANT_WORKER_HOME")]
    home: Option<PathBuf>,
    /// The Codex binary (default: `codex` on the PATH).
    #[arg(long, global = true, env = "ANT_CODEX_BIN", default_value = "codex")]
    codex: PathBuf,
    /// Codex's model catalog, `models.json` for the Codex version in use (default: codex/models.json in the home).
    /// Each person's catalog of queen's models is built from it.
    #[arg(long, global = true, env = "ANT_CODEX_CATALOG")]
    catalog: Option<PathBuf>,
    /// The worker's own folder, where a session works when the person names no folder on this machine (default:
    /// `work` in the home). Created if missing. Several people's sessions share it.
    #[arg(long, global = true, env = "ANT_WORKER_FOLDER")]
    folder: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Turn an enrollment token from the Admin UI (Workers → Add) into this machine's credential.
    Enroll {
        /// Queen's address, for example https://ant-queen.example (default: the machine's queen.toml, which IT
        /// deploys and Ant Queen exports).
        #[arg(long)]
        server: Option<String>,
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

/// Each session gets its own Codex app-server, started by `launch` for the person who opened it.
fn start_codex(setup: Setup) -> Start {
    let setup = Arc::new(setup);
    Box::new(move |opening| Box::pin(launch::start(setup.clone(), opening)))
}

/// Queen's address from this machine's `queen.toml`, when IT deployed one.
fn machine_queen() -> Result<Option<String>> {
    ant_link::queen_file::on_this_machine().map_err(anyhow::Error::msg)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env().add_directive("ant_worker=info".parse()?)).init();
    let cli = Cli::parse();
    let home = home(cli.home)?;
    match cli.command {
        Command::Enroll { server, token } => {
            let server = match server {
                Some(server) => server,
                None => machine_queen()?.context("pass --server, or deploy queen.toml (exported from Ant Queen) on this machine")?,
            };
            let credential = enroll::enroll(&server, &token).await?;
            credential.save(&home)?;
            println!("Enrolled as {}. Run `ant-worker run` to connect.", credential.worker_id);
            Ok(())
        }
        Command::Run => {
            let credential = Credential::load(&home)?.reaching(machine_queen()?);
            tracing::info!(server = %credential.server, "reaching queen");
            let catalog = cli.catalog.unwrap_or_else(|| home.join("codex").join("models.json"));
            let folder = cli.folder.unwrap_or_else(|| home.join("work"));
            std::fs::create_dir_all(&folder).with_context(|| format!("cannot create the worker's folder {}", folder.display()))?;
            let setup = Setup { binary: cli.codex, home: home.clone(), catalog, server: credential.server.clone(), folder };
            let sessions = Sessions::new(start_codex(setup));
            link::run(credential, sessions).await
        }
    }
}
