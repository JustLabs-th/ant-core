//! JSON-RPC 2.0 transports for MCP: newline-delimited JSON over a pair of
//! streams (a child process's stdin/stdout), and HTTP POST with JSON or
//! SSE replies ("Streamable HTTP").

use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::StreamExt;
use serde_json::{Value, json};
use thiserror::Error;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::oneshot;

use crate::llm::sse::SseParser;

#[derive(Debug, Error)]
pub enum McpError {
    #[error("could not start `{command}`")]
    Spawn {
        command: String,
        #[source]
        source: std::io::Error,
    },
    #[error("the server closed the connection")]
    Closed,
    /// The server program quit before the handshake; the text says why.
    #[error("{0}")]
    Exited(String),
    #[error("the server did not answer `{method}` within {secs}s")]
    Timeout { method: String, secs: u64 },
    #[error("the server returned an error for `{method}`: {message} (code {code})")]
    Rpc { method: String, code: i64, message: String },
    #[error("unexpected reply from the server: {0}")]
    Protocol(String),
    #[error("HTTP request to the server failed: {0}")]
    Http(String),
}

type Pending = Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value, (i64, String)>>>>>;
type Writer = Arc<tokio::sync::Mutex<Box<dyn AsyncWrite + Send + Unpin>>>;

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One request/response connection over a reader and a writer.
pub(crate) struct StreamConn {
    writer: Writer,
    pending: Pending,
    next_id: AtomicU64,
    reader: tokio::task::JoinHandle<()>,
}

impl Drop for StreamConn {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl StreamConn {
    pub fn new(
        reader: impl AsyncRead + Send + Unpin + 'static,
        writer: impl AsyncWrite + Send + Unpin + 'static,
        server: String,
    ) -> Self {
        let writer: Writer = Arc::new(tokio::sync::Mutex::new(Box::new(writer)));
        let pending: Pending = Arc::default();
        let task = tokio::spawn(read_loop(reader, writer.clone(), pending.clone(), server));
        Self { writer, pending, next_id: AtomicU64::new(1), reader: task }
    }

    async fn send(&self, message: &Value) -> Result<(), McpError> {
        let mut line = message.to_string();
        line.push('\n');
        let mut w = self.writer.lock().await;
        w.write_all(line.as_bytes()).await.map_err(|_| McpError::Closed)?;
        w.flush().await.map_err(|_| McpError::Closed)
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        let sent = self.send(&json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params})).await;
        if let Err(e) = sent {
            lock(&self.pending).remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(result))) => Ok(result),
            Ok(Ok(Err((code, message)))) => Err(McpError::Rpc { method: method.to_owned(), code, message }),
            Ok(Err(_)) => Err(McpError::Closed),
            Err(_) => {
                lock(&self.pending).remove(&id);
                Err(McpError::Timeout { method: method.to_owned(), secs: timeout.as_secs() })
            }
        }
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        self.send(&json!({"jsonrpc": "2.0", "method": method, "params": params})).await
    }
}

/// Routes replies to waiting requests and answers the server's own requests.
async fn read_loop(
    reader: impl AsyncRead + Send + Unpin,
    writer: Writer,
    pending: Pending,
    server: String,
) {
    let mut lines = BufReader::new(reader).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Value>(line) else {
            // Some servers print logs on stdout; ignore what isn't JSON.
            tracing::debug!(server, line, "ignoring non-JSON output from MCP server");
            continue;
        };
        let id = msg.get("id").cloned();
        match (msg.get("method").and_then(Value::as_str), id) {
            (Some(method), Some(id)) => {
                // A request from the server. We offer no client features.
                let reply = if method == "ping" {
                    json!({"jsonrpc": "2.0", "id": id, "result": {}})
                } else {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": format!("`{method}` is not supported by this client")}})
                };
                let mut w = writer.lock().await;
                let _ = w.write_all(format!("{reply}\n").as_bytes()).await;
                let _ = w.flush().await;
            }
            (Some(method), None) => tracing::debug!(server, method, "MCP notification"),
            (None, Some(id)) => {
                let Some(tx) = id.as_u64().and_then(|id| lock(&pending).remove(&id)) else { continue };
                let _ = tx.send(parse_reply(&msg));
            }
            (None, None) => {}
        }
    }
    // The stream ended: nobody will answer what is still waiting.
    lock(&pending).clear();
    tracing::debug!(server, "MCP connection closed");
}

fn parse_reply(msg: &Value) -> Result<Value, (i64, String)> {
    match msg.get("error") {
        Some(err) => Err((
            err.get("code").and_then(Value::as_i64).unwrap_or(0),
            err.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned(),
        )),
        None => Ok(msg.get("result").cloned().unwrap_or(Value::Null)),
    }
}

/// Streamable HTTP: every message is a POST; the reply is JSON or an SSE
/// stream that contains it.
pub(crate) struct HttpConn {
    http: reqwest::Client,
    url: String,
    headers: BTreeMap<String, String>,
    /// Where a bearer token comes from when it changes over time (a sign-in that refreshes); asked
    /// before every request.
    token: Option<super::TokenSource>,
    session: Mutex<Option<String>>,
    next_id: AtomicU64,
}

impl HttpConn {
    pub fn new(url: String, headers: BTreeMap<String, String>) -> Result<Self, McpError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| McpError::Http(e.to_string()))?;
        Ok(Self { http, url, headers, token: None, session: Mutex::new(None), next_id: AtomicU64::new(1) })
    }

    /// A connection that sends `Authorization: Bearer <token>` with a token fetched for each request.
    pub fn with_token(url: String, token: super::TokenSource) -> Result<Self, McpError> {
        let mut conn = Self::new(url, BTreeMap::new())?;
        conn.token = Some(token);
        Ok(conn)
    }

    async fn post(&self, body: &Value, timeout: Duration) -> Result<reqwest::Response, McpError> {
        let mut req = self
            .http
            .post(&self.url)
            .timeout(timeout)
            .header("Accept", "application/json, text/event-stream")
            .json(body);
        for (k, v) in &self.headers {
            req = req.header(k, v);
        }
        if let Some(token) = &self.token {
            let t = token().await.map_err(McpError::Http)?;
            req = req.bearer_auth(t);
        }
        if let Some(session) = lock(&self.session).clone() {
            req = req.header("Mcp-Session-Id", session);
        }
        let resp = req.send().await.map_err(|e| McpError::Http(crate::error::error_chain(&e)))?;
        if let Some(id) = resp.headers().get("mcp-session-id").and_then(|v| v.to_str().ok()) {
            *lock(&self.session) = Some(id.to_owned());
        }
        if !resp.status().is_success() {
            let status = resp.status();
            let hint = match status.as_u16() {
                401 | 403 if self.token.is_some() => " (sign in again)",
                401 | 403 => " (check the `headers` for this server in settings.json)",
                _ => "",
            };
            return Err(McpError::Http(format!("HTTP {status}{hint}")));
        }
        Ok(resp)
    }

    pub async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let body = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        let timed_out = || McpError::Timeout { method: method.to_owned(), secs: timeout.as_secs() };
        let resp = self.post(&body, timeout).await.map_err(|e| match e {
            McpError::Http(m) if m.contains("timed out") => timed_out(),
            other => other,
        })?;
        let is_sse = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|t| t.contains("text/event-stream"));
        let reply = if is_sse {
            let mut parser = SseParser::default();
            let mut stream = resp.bytes_stream();
            let mut found = None;
            'read: while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(|e| McpError::Http(e.to_string()))?;
                for event in parser.push(&chunk) {
                    if let Ok(msg) = serde_json::from_str::<Value>(&event.data)
                        && msg.get("id").and_then(Value::as_u64) == Some(id)
                    {
                        found = Some(msg);
                        break 'read;
                    }
                }
            }
            found.ok_or(McpError::Closed)?
        } else {
            resp.json::<Value>().await.map_err(|e| McpError::Protocol(e.to_string()))?
        };
        parse_reply(&reply).map_err(|(code, message)| McpError::Rpc { method: method.to_owned(), code, message })
    }

    pub async fn notify(&self, method: &str, params: Value) -> Result<(), McpError> {
        let body = json!({"jsonrpc": "2.0", "method": method, "params": params});
        self.post(&body, Duration::from_secs(30)).await.map(drop)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::duplex;

    /// A fake server on the other end of an in-memory pipe.
    fn fake_server(
        handle: impl Fn(&Value) -> Option<Value> + Send + 'static,
    ) -> (StreamConn, tokio::task::JoinHandle<()>) {
        let (client_side, server_side) = duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_side);
        let (sr, mut sw) = tokio::io::split(server_side);
        let task = tokio::spawn(async move {
            let mut lines = BufReader::new(sr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let msg: Value = serde_json::from_str(&line).unwrap();
                if let Some(reply) = handle(&msg) {
                    sw.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
                }
            }
        });
        (StreamConn::new(cr, cw, "fake".into()), task)
    }

    #[tokio::test]
    async fn requests_get_their_own_replies_and_errors() {
        let (conn, _server) = fake_server(|msg| {
            let id = msg.get("id")?.clone();
            Some(match msg["method"].as_str()? {
                "echo" => json!({"jsonrpc": "2.0", "id": id, "result": msg["params"]}),
                "noise" => json!("not a reply"),
                _ => json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32601, "message": "nope"}}),
            })
        });
        let t = Duration::from_secs(5);
        let (a, b) = tokio::join!(conn.request("echo", json!({"n": 1}), t), conn.request("echo", json!({"n": 2}), t));
        assert_eq!((a.unwrap()["n"].clone(), b.unwrap()["n"].clone()), (json!(1), json!(2)));
        let err = conn.request("missing", json!({}), t).await.unwrap_err();
        assert!(matches!(err, McpError::Rpc { code: -32601, .. }), "{err}");
        conn.notify("notifications/initialized", json!({})).await.unwrap();
        let timeout = conn.request("noise", json!({}), Duration::from_millis(200)).await.unwrap_err();
        assert!(matches!(timeout, McpError::Timeout { .. }), "{timeout}");
    }

    #[tokio::test]
    async fn a_closed_server_fails_waiting_requests() {
        let (client_side, server_side) = duplex(1024);
        let (cr, cw) = tokio::io::split(client_side);
        let conn = StreamConn::new(cr, cw, "gone".into());
        drop(server_side);
        let err = conn.request("x", json!({}), Duration::from_secs(5)).await.unwrap_err();
        assert!(matches!(err, McpError::Closed), "{err}");
    }

    #[tokio::test]
    async fn answers_pings_from_the_server() {
        let (client_side, server_side) = duplex(4096);
        let (cr, cw) = tokio::io::split(client_side);
        let _conn = StreamConn::new(cr, cw, "p".into());
        let (sr, mut sw) = tokio::io::split(server_side);
        sw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"ping\"}\n").await.unwrap();
        sw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":8,\"method\":\"sampling/createMessage\"}\n").await.unwrap();
        let mut lines = BufReader::new(sr).lines();
        let pong: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(pong, json!({"jsonrpc": "2.0", "id": 7, "result": {}}));
        let refused: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(refused["error"]["code"], -32601);
    }
}
