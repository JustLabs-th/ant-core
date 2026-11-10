//! File logging. Logs never go to the terminal, so they don't mix with the
//! conversation. Level is controlled by `ANT_LOG` (same syntax as `RUST_LOG`),
//! location by `ANT_LOG_DIR`.

use std::path::PathBuf;

use anyhow::{Context, Result, anyhow};
use tracing_appender::non_blocking::WorkerGuard;
use tracing_subscriber::EnvFilter;

const DEFAULT_FILTER: &str = "info,ant_core=debug,ant_cli=debug";

#[derive(Debug)]
pub struct LogHandle {
    pub dir: PathBuf,
    /// Flushes buffered log lines when dropped; keep it alive until exit.
    _guard: WorkerGuard,
}

pub fn init() -> Result<LogHandle> {
    let dir = log_dir()?;
    std::fs::create_dir_all(&dir)
        .with_context(|| format!("could not create log directory {}", dir.display()))?;

    let appender = tracing_appender::rolling::daily(&dir, "ant.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);

    let filter = match EnvFilter::try_from_env("ANT_LOG") {
        Ok(f) => f,
        Err(_) => EnvFilter::new(DEFAULT_FILTER),
    };
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .try_init()
        .map_err(|e| anyhow!("could not install the log subscriber: {e}"))?;

    install_panic_hook();
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "ant started");
    Ok(LogHandle { dir, _guard: guard })
}

fn log_dir() -> Result<PathBuf> {
    if let Some(dir) = std::env::var_os("ANT_LOG_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var_os("USERPROFILE")
        .or_else(|| std::env::var_os("HOME"))
        .context("neither USERPROFILE nor HOME is set; set ANT_LOG_DIR to choose a log folder")?;
    Ok(PathBuf::from(home).join(".ant").join("logs"))
}

/// Records panics in the log file as well as on stderr.
fn install_panic_hook() {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        tracing::error!(panic = %info, "panic");
        default(info);
    }));
}
