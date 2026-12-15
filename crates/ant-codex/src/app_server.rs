//! A Codex app-server process and its JSON-RPC over stdio: one JSON message per line each way.

use std::collections::HashMap;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex as AsyncMutex, mpsc, oneshot};

/// How long Codex has to answer a request. Requests answer at once; a turn's work arrives later as notifications.
const ANSWER_WITHIN: Duration = Duration::from_secs(30);

/// How to start Codex.
pub struct Launch {
    pub binary: PathBuf,
    /// `CODEX_HOME`: where Codex keeps its config, threads and `AGENTS.md`.
    pub home: PathBuf,
    /// Config overrides (`codex -c key=value`); they outrank the home's own `config.toml`.
    pub config: Vec<(String, Value)>,
    pub env: Vec<(OsString, OsString)>,
    /// The folder Codex runs in, which a thread started without a `cwd` works in; `None` keeps the caller's.
    pub folder: Option<PathBuf>,
    /// Who is connecting, as Codex's `initialize` asks.
    pub client: &'static str,
    pub version: &'static str,
}

type Reply = oneshot::Sender<Result<Value, String>>;

/// What Codex says unasked, in order: notifications, and requests that wait on a person. It closes when Codex exits.
pub type Unasked = mpsc::UnboundedReceiver<Value>;

/// A running app-server. What Codex says that is not an answer to a request (notifications, and requests that wait
/// on a person) arrives on the receiver [`AppServer::start`] returns.
pub struct AppServer {
    next: AtomicU64,
    closed: AtomicBool,
    /// The process, when this server started one.
    child: AsyncMutex<Option<Child>>,
    to_codex: AsyncMutex<Box<dyn AsyncWrite + Send + Unpin>>,
    replies: Mutex<HashMap<u64, Reply>>,
}

/// The overrides as `codex` arguments. A value is written as JSON, which TOML reads the same for strings (with
/// their escaped backslashes), numbers, booleans and arrays.
pub fn config_args(config: &[(String, Value)]) -> Vec<String> {
    config.iter().flat_map(|(key, value)| ["-c".to_owned(), format!("{key}={value}")]).collect()
}

impl AppServer {
    /// Starts Codex and completes the handshake. Returns the server, what Codex says unasked and Codex's answer to
    /// `initialize`.
    pub async fn start(launch: Launch) -> Result<(Arc<Self>, Unasked, Value), String> {
        let mut command = Command::new(&launch.binary);
        command
            .args(["app-server", "--stdio"])
            .args(config_args(&launch.config))
            .env("CODEX_HOME", &launch.home)
            .envs(launch.env.iter().map(|(key, value)| (key, value)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        if let Some(folder) = &launch.folder {
            command.current_dir(folder);
        }
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = command
            .spawn()
            .map_err(|error| format!("Could not start Codex app-server ({}): {error}", launch.binary.display()))?;
        let stdout = child.stdout.take().ok_or("Codex stdout is unavailable")?;
        let stdin = child.stdin.take().ok_or("Codex stdin is unavailable")?;
        Self::over(stdout, stdin, Some(child), launch.client, launch.version).await
    }

    /// Talks to a Codex that reads `to_codex` and writes `from_codex`, and completes the handshake. `child` is
    /// stopped with the server.
    pub async fn over(
        from_codex: impl AsyncRead + Send + Unpin + 'static,
        to_codex: impl AsyncWrite + Send + Unpin + 'static,
        child: Option<Child>,
        client: &str,
        version: &str,
    ) -> Result<(Arc<Self>, Unasked, Value), String> {
        let server = Arc::new(Self {
            next: AtomicU64::new(1),
            closed: AtomicBool::new(false),
            child: AsyncMutex::new(child),
            to_codex: AsyncMutex::new(Box::new(to_codex)),
            replies: Mutex::new(HashMap::new()),
        });
        let (unasked, incoming) = mpsc::unbounded_channel();
        let reader = server.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(from_codex).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let Ok(message) = serde_json::from_str::<Value>(&line) else { continue };
                if let Some(message) = reader.settle(message) {
                    let _ = unasked.send(message);
                }
            }
            reader.close();
        });
        let hello = json!({"clientInfo": {"name": client, "version": version}});
        let handshake = async {
            let init = server.request("initialize", hello).await?;
            server.write(&json!({"method": "initialized"})).await?;
            Ok::<_, String>(init)
        };
        match handshake.await {
            Ok(init) => Ok((server, incoming, init)),
            Err(error) => {
                server.stop().await;
                Err(error)
            }
        }
    }

    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Sends one message as is: an answer to a request from Codex, or a notification.
    pub async fn write(&self, message: &Value) -> Result<(), String> {
        let mut line = serde_json::to_vec(message).map_err(|error| error.to_string())?;
        line.push(b'\n');
        let mut to_codex = self.to_codex.lock().await;
        to_codex.write_all(&line).await.map_err(|error| format!("Could not send a message to Codex: {error}"))?;
        to_codex
            .flush()
            .await
            .map_err(|error| format!("Could not send a message to Codex: {error}"))
    }

    /// Asks Codex and waits for its answer: the result, or Codex's error message.
    pub async fn request(&self, method: &str, params: Value) -> Result<Value, String> {
        if self.is_closed() {
            return Err("Codex app-server is disconnected.".into());
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let (send, receive) = oneshot::channel();
        lock(&self.replies).insert(id, send);
        let result = match self.write(&json!({"id": id, "method": method, "params": params})).await {
            Ok(()) => match tokio::time::timeout(ANSWER_WITHIN, receive).await {
                Ok(Ok(reply)) => reply,
                Ok(Err(_)) => Err("Codex app-server disconnected.".into()),
                Err(_) => Err(format!("Codex did not answer {method} within {} seconds.", ANSWER_WITHIN.as_secs())),
            },
            Err(error) => Err(error),
        };
        lock(&self.replies).remove(&id);
        result
    }

    pub async fn stop(&self) {
        self.close();
        if let Some(child) = self.child.lock().await.as_mut() {
            let _ = child.kill().await;
        }
    }

    fn close(&self) {
        self.closed.store(true, Ordering::Release);
        lock(&self.replies).clear();
    }

    /// Hands an answer to the request waiting for it; anything else is returned for the receiver.
    fn settle(&self, message: Value) -> Option<Value> {
        if message.get("method").is_some() {
            return Some(message);
        }
        let waiting = message["id"].as_u64().and_then(|id| lock(&self.replies).remove(&id))?;
        let answer = match message.pointer("/error/message").and_then(Value::as_str) {
            Some(error) => Err(error.to_owned()),
            None => Ok(message["result"].clone()),
        };
        let _ = waiting.send(answer);
        None
    }
}

/// A lock that a panic in another holder does not poison for good.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overrides_become_codex_arguments_that_toml_reads() {
        // A Windows path survives as a TOML string: JSON's escaped backslash is TOML's too.
        let args = config_args(&[
            ("sandbox_workspace_write.writable_roots".into(), json!([r"D:\shared\libs"])),
            ("features.x".into(), json!(true)),
        ]);
        assert_eq!(
            args,
            ["-c", r#"sandbox_workspace_write.writable_roots=["D:\\shared\\libs"]"#, "-c", "features.x=true"]
        );
    }

    #[test]
    fn a_missing_binary_says_what_could_not_start() {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let launch = Launch {
            binary: "Z:/no/such/codex".into(),
            home: std::env::temp_dir(),
            config: Vec::new(),
            env: Vec::new(),
            folder: None,
            client: "test",
            version: "0",
        };
        let error = runtime.block_on(AppServer::start(launch)).err().unwrap();
        assert!(error.starts_with("Could not start Codex app-server"), "{error}");
    }

    /// A Codex that answers `initialize`, says `turn/started` before answering `turn/start`, and refuses the rest.
    async fn fake_codex(from_client: tokio::io::DuplexStream, mut to_client: tokio::io::DuplexStream) {
        let mut lines = BufReader::new(from_client).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let message: Value = serde_json::from_str(&line).unwrap();
            let id = message["id"].clone();
            let out = match message["method"].as_str() {
                Some("initialize") => vec![json!({"id": id, "result": {"userAgent": "fake/1"}})],
                Some("turn/start") => vec![
                    json!({"method": "turn/started", "params": {"turn": {"id": "u1"}}}),
                    json!({"id": id, "result": {"turn": {"id": "u1"}}}),
                ],
                Some(method) if !id.is_null() => vec![json!({"id": id, "error": {"code": -1, "message": format!("no {method}")}})],
                _ => vec![],
            };
            for message in out {
                to_client.write_all(format!("{message}
").as_bytes()).await.unwrap();
            }
        }
    }

    #[tokio::test]
    async fn concurrent_requests_keep_their_own_responses_and_events() {
        let (client_side, codex_in) = tokio::io::duplex(4096);
        let (mut codex_out, client_reads) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut lines = BufReader::new(codex_in).lines();
            let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let send = json!({"id": hello["id"], "result": {"userAgent": "fixture/1"}});
            codex_out.write_all(format!("{send}\n").as_bytes()).await.unwrap();
            let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let first: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let second: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            for message in [
                json!({"method":"item/agentMessage/delta","params":{"delta":"test"}}),
                json!({"id":second["id"],"result":{"method":second["method"]}}),
                json!({"id":first["id"],"result":{"method":first["method"]}}),
            ] {
                codex_out.write_all(format!("{message}\n").as_bytes()).await.unwrap();
            }
        });
        let (server, mut events, _) = AppServer::over(client_reads, client_side, None, "test", "0").await.unwrap();
        let (a, b) = tokio::join!(server.request("model/list", json!({})), server.request("thread/list", json!({})));
        assert_eq!(a.unwrap()["method"], "model/list");
        assert_eq!(b.unwrap()["method"], "thread/list");
        assert_eq!(events.recv().await.unwrap()["params"]["delta"], "test");
        server.stop().await;
    }

    #[tokio::test]
    async fn eof_releases_a_waiting_request_without_retry() {
        let (client_side, codex_in) = tokio::io::duplex(4096);
        let (mut codex_out, client_reads) = tokio::io::duplex(4096);
        tokio::spawn(async move {
            let mut lines = BufReader::new(codex_in).lines();
            let hello: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let send = json!({"id": hello["id"], "result": {}});
            codex_out.write_all(format!("{send}\n").as_bytes()).await.unwrap();
            let _: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            let request: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            assert_eq!(request["method"], "turn/start");
            // Deliberately close stdout before acknowledging the turn.
        });
        let (server, _events, _) = AppServer::over(client_reads, client_side, None, "test", "0").await.unwrap();
        let result = tokio::time::timeout(Duration::from_secs(5), server.request("turn/start", json!({}))).await.unwrap();
        assert!(result.is_err());
        assert!(server.is_closed());
        assert!(server.request("turn/start", json!({})).await.is_err());
    }

    // Measurements only: no inference requests or timing-dependent pass thresholds.
    #[tokio::test]
    #[ignore = "requires the pinned Codex binary; run explicitly for performance measurements"]
    async fn benchmark_real_codex_rpc() {
        let home = tempfile::tempdir().unwrap();
        let binary = std::env::var_os("ANT_CODEX_SMOKE_BIN").expect("set ANT_CODEX_SMOKE_BIN to the staged Codex executable");
        let mut startup = Vec::new();
        let mut rpc = Vec::new();
        for _ in 0..3 {
            let start = std::time::Instant::now();
            let (server, _events, _) = AppServer::start(Launch {
                binary: binary.clone().into(),
                home: home.path().to_owned(),
                config: vec![("features.daemon_auto_start".into(), json!(false))],
                env: vec![],
                folder: Some(home.path().to_owned()),
                client: "ant-perf",
                version: env!("CARGO_PKG_VERSION"),
            }).await.unwrap();
            startup.push(start.elapsed().as_secs_f64() * 1000.0);
            let warm = server.request("model/list", json!({"limit":1})).await.unwrap();
            assert!(warm["data"].is_array());
            for _ in 0..50 {
                let start = std::time::Instant::now();
                let reply = server.request("model/list", json!({"limit":1})).await.unwrap();
                rpc.push(start.elapsed().as_secs_f64() * 1000.0);
                assert!(reply["data"].is_array());
            }
            server.stop().await;
        }
        println!("ANT_BENCHMARK {}", json!({"kind":"real_codex_rpc","unit":"ms","startup_samples":startup,"model_list_samples":rpc,"model_turns":0}));
    }

    #[tokio::test]
    async fn answers_reach_their_request_and_the_rest_arrives_unasked() {
        let (client_side, codex_in) = tokio::io::duplex(4096);
        let (codex_out, client_reads) = tokio::io::duplex(4096);
        tokio::spawn(fake_codex(codex_in, codex_out));
        let (server, mut unasked, init) = AppServer::over(client_reads, client_side, None, "test", "0").await.unwrap();
        assert_eq!(init["userAgent"], "fake/1");
        let turn = server.request("turn/start", json!({"threadId": "t"})).await.unwrap();
        assert_eq!(turn["turn"]["id"], "u1");
        assert_eq!(unasked.recv().await.unwrap()["method"], "turn/started");
        assert_eq!(server.request("thread/nothing", json!({})).await.unwrap_err(), "no thread/nothing");
        server.stop().await;
        assert!(server.is_closed());
        assert!(server.request("turn/start", json!({})).await.is_err(), "a stopped server asks nothing");
    }
}
