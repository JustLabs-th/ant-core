//! What a worker keeps after enrolling: where queen is, who the worker is, and its secret. The file is the
//! worker's own; a server has no OS keychain to rely on, so it is readable by the owning user only where the
//! system lets us say so.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Credential {
    /// Queen's address as given at enrollment, without a trailing slash. The machine's `queen.toml` moves it
    /// (`reaching`).
    pub server: String,
    pub worker_id: String,
    pub secret: String,
}

fn path(home: &Path) -> PathBuf {
    home.join("worker.json")
}

impl Credential {
    pub fn load(home: &Path) -> Result<Self> {
        let file = path(home);
        let text = fs::read_to_string(&file)
            .with_context(|| format!("{} is missing: run `ant-worker enroll` first", file.display()))?;
        serde_json::from_str(&text).with_context(|| format!("{} is not a worker credential", file.display()))
    }

    pub fn save(&self, home: &Path) -> Result<()> {
        fs::create_dir_all(home).with_context(|| format!("cannot create {}", home.display()))?;
        let mut options = fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
        let file = path(home);
        let mut out = options.open(&file).with_context(|| format!("cannot write {}", file.display()))?;
        out.write_all(serde_json::to_string_pretty(self)?.as_bytes())?;
        Ok(())
    }

    /// The credential, reaching queen where the machine's `queen.toml` says, when IT deployed one: queen moved
    /// (a new domain), and the worker keeps its identity without enrolling again.
    pub fn reaching(self, machine: Option<String>) -> Self {
        match machine {
            Some(server) => Self { server, ..self },
            None => self,
        }
    }

    /// The WebSocket address of the worker endpoint (`https` becomes `wss`, `http` becomes `ws`).
    pub fn link_url(&self) -> Result<String> {
        let rest = self
            .server
            .strip_prefix("https://")
            .map(|r| ("wss://", r))
            .or_else(|| self.server.strip_prefix("http://").map(|r| ("ws://", r)))
            .with_context(|| format!("the server address must start with http:// or https://: {}", self.server))?;
        Ok(format!("{}{}/v1/link/worker", rest.0, rest.1.trim_end_matches('/')))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(server: &str) -> Credential {
        Credential { server: server.into(), worker_id: "wk_1".into(), secret: "abc".into() }
    }

    #[test]
    fn a_saved_credential_loads_back() {
        let dir = tempfile::tempdir().unwrap();
        sample("https://queen.example").save(dir.path()).unwrap();
        assert_eq!(Credential::load(dir.path()).unwrap(), sample("https://queen.example"));
    }

    #[test]
    fn loading_without_enrolling_says_what_to_do() {
        let dir = tempfile::tempdir().unwrap();
        let message = format!("{:#}", Credential::load(dir.path()).unwrap_err());
        assert!(message.contains("ant-worker enroll"), "{message}");
    }

    #[test]
    fn the_link_address_follows_the_server_scheme() {
        assert_eq!(sample("https://queen.example/").link_url().unwrap(), "wss://queen.example/v1/link/worker");
        assert_eq!(sample("http://127.0.0.1:8080").link_url().unwrap(), "ws://127.0.0.1:8080/v1/link/worker");
        assert!(sample("queen.example").link_url().is_err());
    }

    #[test]
    fn the_machines_queen_file_moves_the_worker_without_a_new_enrollment() {
        let enrolled = sample("https://queen.old");
        let moved = enrolled.clone().reaching(Some("https://queen.new".into()));
        assert_eq!((moved.server.as_str(), moved.worker_id.as_str(), moved.secret.as_str()), ("https://queen.new", enrolled.worker_id.as_str(), enrolled.secret.as_str()));
        assert_eq!(enrolled.clone().reaching(None), enrolled);
    }
}
