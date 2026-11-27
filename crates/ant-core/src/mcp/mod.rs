//! Model Context Protocol client: connects to MCP servers and offers
//! their tools to the model as `mcp__<server>__<tool>`.
//!
//! ```json
//! "mcp_servers": {
//!   "files":  {"command": "npx", "args": ["-y", "@modelcontextprotocol/server-filesystem", "."]},
//!   "remote": {"url": "https://example.com/mcp", "headers": {"Authorization": "Bearer ..."}}
//! }
//! ```
//!
//! Only tools are supported (not resources, prompts or sampling), and HTTP
//! servers that need an OAuth login are not.
//!
//! A server that fails to start is reported and skipped; the rest still
//! work. Servers from a project's settings run commands chosen by the
//! repository, so front-ends must ask the user first (see
//! `Settings::project_mcp_servers`).

mod rpc;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use rpc::McpError;
use rpc::{HttpConn, StreamConn};

use crate::error::{ToolError, error_chain};
use crate::policy::Operation;
use crate::tools::{HIDDEN_ENV, KillTreeOnDrop, Tool, ToolContext, ToolOutput, truncate_chars};
use crate::types::Attachment;

const PROTOCOL_VERSION: &str = "2025-06-18";
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const DEFAULT_CALL_TIMEOUT_SECS: u64 = 120;
const MAX_CALL_TIMEOUT_SECS: u64 = 600;
/// The API limits tool names to 64 characters.
const MAX_TOOL_NAME: usize = 64;
const MAX_DESCRIPTION_CHARS: usize = 2_000;
const MAX_TOOLS_PER_SERVER: usize = 100;

/// Gives a current bearer token for a server reached with a sign-in rather than fixed headers.
pub type TokenSource =
    Arc<dyn Fn() -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<String, String>> + Send>> + Send + Sync>;

/// The last few lines a server printed on stderr, for error messages.
type StderrTail = Arc<std::sync::Mutex<Vec<String>>>;
const STDERR_TAIL_LINES: usize = 5;

/// One server as written in settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum McpServerConfig {
    /// A local program spoken to over stdin/stdout.
    Stdio {
        command: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        args: Vec<String>,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
    /// A remote server over HTTP.
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        headers: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timeout_secs: Option<u64>,
    },
}

impl McpServerConfig {
    /// One line for a trust prompt or a status list. Header values and
    /// environment values are never shown (they may hold tokens).
    pub fn describe(&self) -> String {
        match self {
            Self::Stdio { command, args, env, .. } => {
                let mut s = format!("runs `{command}");
                for a in args {
                    s.push(' ');
                    s.push_str(a);
                }
                s.push('`');
                if !env.is_empty() {
                    s.push_str(&format!(" with env {}", env.keys().cloned().collect::<Vec<_>>().join(", ")));
                }
                s
            }
            Self::Http { url, headers, .. } => {
                if headers.is_empty() {
                    format!("connects to {url}")
                } else {
                    format!("connects to {url} with headers {}", headers.keys().cloned().collect::<Vec<_>>().join(", "))
                }
            }
        }
    }

    fn timeout(&self) -> Duration {
        let (Self::Stdio { timeout_secs, .. } | Self::Http { timeout_secs, .. }) = self;
        Duration::from_secs(timeout_secs.unwrap_or(DEFAULT_CALL_TIMEOUT_SECS).clamp(1, MAX_CALL_TIMEOUT_SECS))
    }
}

/// Server names become part of tool names, so keep them simple.
pub fn validate_server_name(name: &str) -> Result<(), String> {
    let ok = !name.is_empty()
        && name.len() <= 24
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        && !name.contains("__");
    if ok {
        Ok(())
    } else {
        Err(format!(
            "MCP server name `{name}` must be 1-24 letters, digits, `-` or `_` (and no `__`)"
        ))
    }
}

enum Transport {
    Stream {
        conn: StreamConn,
        /// Kills the server process (and its children) when dropped.
        _guard: Option<KillTreeOnDrop>,
    },
    Http(HttpConn),
}

/// A tool a server offers.
#[derive(Debug, Clone, PartialEq)]
pub struct McpToolInfo {
    /// The name the server uses.
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// A live connection to one server.
pub struct McpClient {
    server: String,
    transport: Transport,
    call_timeout: Duration,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpClient").field("server", &self.server).finish_non_exhaustive()
    }
}

impl McpClient {
    /// Starts or reaches the server and completes the MCP handshake.
    pub async fn connect(server: &str, config: &McpServerConfig, cwd: &Path) -> Result<Self, McpError> {
        let (transport, stderr) = match config {
            McpServerConfig::Stdio { command, args, env, .. } => {
                let (t, tail) = spawn(server, command, args, env, cwd)?;
                (t, Some((command.clone(), tail)))
            }
            McpServerConfig::Http { url, headers, .. } => {
                (Transport::Http(HttpConn::new(url.clone(), headers.clone())?), None)
            }
        };
        let client = Self { server: server.to_owned(), transport, call_timeout: config.timeout() };
        match (client.initialize().await, stderr) {
            (Ok(()), _) => Ok(client),
            // The program quit before saying anything: say why, if it told us.
            (Err(McpError::Closed), Some((command, tail))) => {
                tokio::time::sleep(Duration::from_millis(200)).await; // let stderr arrive
                let said = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner).join(" | ");
                Err(McpError::Exited(if said.is_empty() {
                    format!("`{command}` exited before answering; check that it is installed and its arguments are right")
                } else {
                    format!("`{command}` exited before answering. It printed: {}", truncate_chars(&said, 400))
                }))
            }
            (Err(e), _) => Err(e),
        }
    }

    /// Reaches an HTTP server with a bearer token asked from `token` for every request, so a
    /// refreshing sign-in keeps working, and completes the handshake.
    pub async fn connect_with_token(server: &str, url: &str, token: TokenSource) -> Result<Self, McpError> {
        let transport = Transport::Http(HttpConn::with_token(url.to_owned(), token)?);
        let client = Self { server: server.to_owned(), transport, call_timeout: Duration::from_secs(DEFAULT_CALL_TIMEOUT_SECS) };
        client.initialize().await?;
        Ok(client)
    }

    /// For tests: a client over any pair of streams.
    #[cfg(test)]
    async fn over_streams(
        server: &str,
        reader: impl tokio::io::AsyncRead + Send + Unpin + 'static,
        writer: impl tokio::io::AsyncWrite + Send + Unpin + 'static,
    ) -> Result<Self, McpError> {
        let conn = StreamConn::new(reader, writer, server.to_owned());
        let client = Self {
            server: server.to_owned(),
            transport: Transport::Stream { conn, _guard: None },
            call_timeout: Duration::from_secs(5),
        };
        client.initialize().await?;
        Ok(client)
    }

    async fn request(&self, method: &str, params: Value, timeout: Duration) -> Result<Value, McpError> {
        match &self.transport {
            Transport::Stream { conn, .. } => conn.request(method, params, timeout).await,
            Transport::Http(conn) => conn.request(method, params, timeout).await,
        }
    }

    async fn initialize(&self) -> Result<(), McpError> {
        let params = json!({
            "protocolVersion": PROTOCOL_VERSION,
            "capabilities": {},
            "clientInfo": {"name": "ant-code", "version": env!("CARGO_PKG_VERSION")},
        });
        let result = self.request("initialize", params, STARTUP_TIMEOUT).await?;
        // Read outside the macro: `Value` means something else inside it.
        let protocol = result.get("protocolVersion").and_then(Value::as_str).unwrap_or("?");
        let name = result.pointer("/serverInfo/name").and_then(Value::as_str).unwrap_or("?");
        tracing::info!(server = %self.server, protocol, name, "MCP server connected");
        let note = json!({});
        match &self.transport {
            Transport::Stream { conn, .. } => conn.notify("notifications/initialized", note).await,
            Transport::Http(conn) => conn.notify("notifications/initialized", note).await,
        }
    }

    /// Every tool the server offers (following pagination).
    pub async fn list_tools(&self) -> Result<Vec<McpToolInfo>, McpError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let params = cursor.as_ref().map_or_else(|| json!({}), |c| json!({"cursor": c}));
            let result = self.request("tools/list", params, STARTUP_TIMEOUT).await?;
            let page = result
                .get("tools")
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Protocol("tools/list returned no `tools` list".to_owned()))?;
            for t in page {
                let Some(name) = t.get("name").and_then(Value::as_str) else { continue };
                tools.push(McpToolInfo {
                    name: name.to_owned(),
                    description: t.get("description").and_then(Value::as_str).unwrap_or("").to_owned(),
                    input_schema: t.get("inputSchema").cloned().unwrap_or_else(|| json!({"type": "object"})),
                });
            }
            cursor = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
            if cursor.is_none() || tools.len() >= MAX_TOOLS_PER_SERVER {
                break;
            }
        }
        tools.truncate(MAX_TOOLS_PER_SERVER);
        Ok(tools)
    }

    /// Calls a tool. `Ok` carries the text and images; a result the server
    /// marked as an error comes back as `Err(ToolError::Failed)`.
    pub async fn call_tool(&self, tool: &str, arguments: Value, images: bool) -> Result<ToolOutput, ToolError> {
        let params = json!({"name": tool, "arguments": arguments});
        let result = self.request("tools/call", params, self.call_timeout).await.map_err(|e| match e {
            McpError::Timeout { secs, .. } => ToolError::Timeout { secs },
            other => ToolError::Failed(format!("MCP server `{}`: {}", self.server, error_chain(&other))),
        })?;
        let mut text = String::new();
        let mut attachments = Vec::new();
        for item in result.get("content").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            match item.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if !text.is_empty() {
                        text.push('\n');
                    }
                    text.push_str(item.get("text").and_then(Value::as_str).unwrap_or(""));
                }
                Some("image") => {
                    let media = item.get("mimeType").and_then(Value::as_str).unwrap_or("image/png");
                    match item.get("data").and_then(Value::as_str) {
                        Some(data) if images => {
                            attachments.push(Attachment { media_type: media.to_owned(), data: data.to_owned() });
                        }
                        _ => text.push_str("\n[an image was returned but can't be shown to this model]"),
                    }
                }
                Some(other) => text.push_str(&format!("\n[{other} content is not supported]")),
                None => {}
            }
        }
        if text.trim().is_empty() {
            // Some servers only fill structuredContent.
            text = match result.get("structuredContent") {
                Some(v) => v.to_string(),
                None if attachments.is_empty() => "(the tool returned nothing)".to_owned(),
                None => "(see the attached image)".to_owned(),
            };
        }
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(ToolError::Failed(text));
        }
        Ok(ToolOutput { text, attachments })
    }
}

fn spawn(
    server: &str,
    command: &str,
    args: &[String],
    env: &BTreeMap<String, String>,
    cwd: &Path,
) -> Result<(Transport, StderrTail), McpError> {
    let build = |program: &str, leading: &[&str]| {
        let mut c = tokio::process::Command::new(program);
        c.args(leading).args(args).current_dir(cwd);
        crate::tools::no_window(&mut c);
        // The agent's own credentials are not the server's business.
        for key in HIDDEN_ENV {
            c.env_remove(key);
        }
        c.envs(env)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        c.process_group(0);
        c
    };
    let mut child = match build(command, &[]).spawn() {
        Ok(c) => c,
        // On Windows `npx`, `uvx` and friends are .cmd scripts, which only
        // the command interpreter can start.
        Err(e) if cfg!(windows) && e.kind() == std::io::ErrorKind::NotFound => build("cmd", &["/C", command])
            .spawn()
            .map_err(|source| McpError::Spawn { command: command.to_owned(), source })?,
        Err(source) => return Err(McpError::Spawn { command: command.to_owned(), source }),
    };
    let guard = KillTreeOnDrop::new(child.id());
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        return Err(McpError::Protocol("could not open the server's stdin/stdout".to_owned()));
    };
    let tail = StderrTail::default();
    if let Some(stderr) = child.stderr.take() {
        let name = server.to_owned();
        let tail = tail.clone();
        tokio::spawn(async move {
            use tokio::io::AsyncBufReadExt;
            let mut lines = tokio::io::BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                tracing::debug!(server = %name, "{line}");
                let mut t = tail.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                if !line.trim().is_empty() {
                    t.push(line.trim().to_owned());
                }
                if t.len() > STDERR_TAIL_LINES {
                    t.remove(0);
                }
            }
        });
    }
    // Reap the process when it exits; the guard kills it when we are done.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    let conn = StreamConn::new(stdout, stdin, server.to_owned());
    Ok((Transport::Stream { conn, _guard: Some(guard) }, tail))
}

/// One connected server and its tools.
#[derive(Debug, Clone)]
pub struct McpServerStatus {
    pub name: String,
    /// Tool names as the model sees them.
    pub tools: Vec<String>,
}

/// All configured servers: the ones that connected, and why others didn't.
#[derive(Default)]
pub struct McpManager {
    tools: Vec<McpTool>,
    pub servers: Vec<McpServerStatus>,
    /// (server name, reason) for servers that could not be used.
    pub failures: Vec<(String, String)>,
}

impl std::fmt::Debug for McpManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpManager")
            .field("servers", &self.servers)
            .field("failures", &self.failures)
            .finish_non_exhaustive()
    }
}

impl McpManager {
    /// Connects to every server at once. Never fails as a whole.
    pub async fn connect(configs: &BTreeMap<String, McpServerConfig>, cwd: &Path) -> Self {
        let attempts = configs.iter().map(|(name, config)| async move {
            let result = async {
                validate_server_name(name).map_err(McpError::Protocol)?;
                let client = McpClient::connect(name, config, cwd).await?;
                let tools = client.list_tools().await?;
                Ok::<_, McpError>((Arc::new(client), tools))
            }
            .await;
            (name.clone(), result)
        });
        let mut manager = Self::default();
        for (name, result) in futures_util::future::join_all(attempts).await {
            match result {
                Ok((client, infos)) => manager.add(&name, &client, infos),
                Err(e) => {
                    let reason = error_chain(&e);
                    tracing::warn!(server = %name, error = %reason, "MCP server not available");
                    manager.failures.push((name, reason));
                }
            }
        }
        manager
    }

    /// Adds an HTTP server reached with a bearer token from `token` (see `McpClient::connect_with_token`).
    /// Like `connect`, a server that cannot be used is recorded in `failures`, not returned as an error.
    pub async fn add_with_token(&mut self, server: &str, url: &str, token: TokenSource) {
        let result = async {
            validate_server_name(server).map_err(McpError::Protocol)?;
            let client = McpClient::connect_with_token(server, url, token).await?;
            let tools = client.list_tools().await?;
            Ok::<_, McpError>((Arc::new(client), tools))
        }
        .await;
        match result {
            Ok((client, infos)) => self.add(server, &client, infos),
            Err(e) => {
                let reason = error_chain(&e);
                tracing::warn!(server, error = %reason, "MCP server not available");
                self.failures.push((server.to_owned(), reason));
            }
        }
    }

    /// Whether a server of this name connected or was tried and failed.
    pub fn has(&self, server: &str) -> bool {
        self.servers.iter().any(|s| s.name == server) || self.failures.iter().any(|(n, _)| n == server)
    }

    fn add(&mut self, server: &str, client: &Arc<McpClient>, infos: Vec<McpToolInfo>) {
        let mut names = Vec::new();
        for info in infos {
            let tool = McpTool::new(server, client.clone(), info);
            if names.iter().any(|n| n == tool.name) {
                continue; // two server tools mapped to the same name
            }
            names.push(tool.name.to_owned());
            self.tools.push(tool);
        }
        tracing::info!(server, tools = names.len(), "MCP tools registered");
        self.servers.push(McpServerStatus { name: server.to_owned(), tools: names });
    }

    /// A copy of this manager in which `server` is what `fresh` has for it (its tools, or why it
    /// failed) and every other server is as it was. For a server whose tool list changes without the
    /// app restarting, such as the company gateway when the person is granted a connector, without
    /// reconnecting the servers that run as processes.
    pub fn with_server_from(&self, server: &str, fresh: &McpManager) -> McpManager {
        let prefix = format!("mcp__{server}__");
        let mut out = McpManager {
            tools: self.tools.iter().filter(|t| !t.name.starts_with(&prefix)).cloned().collect(),
            servers: self.servers.iter().filter(|s| s.name != server).cloned().collect(),
            failures: self.failures.iter().filter(|(n, _)| n != server).cloned().collect(),
        };
        out.tools.extend(fresh.tools.iter().filter(|t| t.name.starts_with(&prefix)).cloned());
        out.servers.extend(fresh.servers.iter().filter(|s| s.name == server).cloned());
        out.failures.extend(fresh.failures.iter().filter(|(n, _)| n == server).cloned());
        out
    }

    /// Whether `server` connected (a failed one does not count).
    pub fn is_connected(&self, server: &str) -> bool {
        self.servers.iter().any(|s| s.name == server)
    }

    /// The tools to register with the agent.
    pub fn tools(&self) -> Vec<McpTool> {
        self.tools.clone()
    }
}

/// `mcp__<server>__<tool>`, with other characters replaced and the whole
/// name kept within the API's limit.
fn tool_name(server: &str, tool: &str) -> String {
    let clean: String = tool
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '_' || c == '-' { c } else { '_' })
        .collect();
    let mut name = format!("mcp__{server}__{clean}");
    name.truncate(MAX_TOOL_NAME);
    name
}

/// An MCP server's tool, as one of the agent's tools.
#[derive(Clone)]
pub struct McpTool {
    // The `Tool` trait hands out `&'static str`. These are leaked once per
    // tool when a server connects: a few hundred bytes for the life of the
    // process, in exchange for not changing every built-in tool.
    name: &'static str,
    description: &'static str,
    server_tool: String,
    schema: Value,
    client: Arc<McpClient>,
}

impl std::fmt::Debug for McpTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpTool").field("name", &self.name).finish_non_exhaustive()
    }
}

impl McpTool {
    fn new(server: &str, client: Arc<McpClient>, info: McpToolInfo) -> Self {
        let description = if info.description.trim().is_empty() {
            format!("Tool `{}` from the MCP server `{server}`.", info.name)
        } else {
            format!(
                "{}\n\n(From the MCP server `{server}`.)",
                truncate_chars(info.description.trim(), MAX_DESCRIPTION_CHARS)
            )
        };
        let mut schema = info.input_schema;
        if schema.get("type").and_then(Value::as_str) != Some("object") {
            schema = json!({"type": "object"});
        }
        Self {
            name: Box::leak(tool_name(server, &info.name).into_boxed_str()),
            description: Box::leak(description.into_boxed_str()),
            server_tool: info.name,
            schema,
            client,
        }
    }
}

#[async_trait]
impl Tool for McpTool {
    fn name(&self) -> &'static str {
        self.name
    }

    fn description(&self) -> &'static str {
        self.description
    }

    fn input_schema(&self) -> Value {
        self.schema.clone()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // What the tool does is up to the server, so every tool is
        // confirmed by name.
        vec![Operation::Mcp(self.name.to_owned())]
    }

    fn summarize(&self, input: &Value) -> String {
        truncate_chars(&input.to_string(), 160).to_owned()
    }

    async fn call(&self, input: Value, ctx: &ToolContext) -> Result<String, ToolError> {
        self.call_rich(input, ctx).await.map(|o| o.text)
    }

    async fn call_rich(&self, input: Value, ctx: &ToolContext) -> Result<ToolOutput, ToolError> {
        self.client.call_tool(&self.server_tool, input, ctx.media.images).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, duplex};

    /// A minimal MCP server on an in-memory pipe.
    async fn fake_client() -> McpClient {
        let (client_side, server_side) = duplex(64 * 1024);
        let (cr, cw) = tokio::io::split(client_side);
        let (sr, mut sw) = tokio::io::split(server_side);
        tokio::spawn(async move {
            let mut lines = BufReader::new(sr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let msg: Value = serde_json::from_str(&line).unwrap();
                let Some(id) = msg.get("id").cloned() else { continue };
                let result = match msg["method"].as_str().unwrap() {
                    "initialize" => json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {"tools": {}},
                                           "serverInfo": {"name": "fake", "version": "1"}}),
                    "tools/list" if msg["params"].get("cursor").is_none() => json!({
                        "tools": [{"name": "add", "description": "Adds two numbers.",
                                   "inputSchema": {"type": "object", "properties": {"a": {"type": "number"}, "b": {"type": "number"}}}}],
                        "nextCursor": "p2"
                    }),
                    "tools/list" => json!({"tools": [{"name": "get.pic"}, {"name": "boom"}]}),
                    "tools/call" => match msg["params"]["name"].as_str().unwrap() {
                        "add" => {
                            let a = &msg["params"]["arguments"];
                            let sum = a["a"].as_f64().unwrap() + a["b"].as_f64().unwrap();
                            json!({"content": [{"type": "text", "text": format!("{sum}")}]})
                        }
                        "get.pic" => json!({"content": [{"type": "image", "data": "AAA=", "mimeType": "image/png"}]}),
                        _ => json!({"content": [{"type": "text", "text": "it broke"}], "isError": true}),
                    },
                    _ => Value::Null,
                };
                let reply = json!({"jsonrpc": "2.0", "id": id, "result": result});
                sw.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
            }
        });
        McpClient::over_streams("fake", cr, cw).await.unwrap()
    }

    #[tokio::test]
    async fn lists_and_calls_tools_through_the_tool_trait() {
        let client = Arc::new(fake_client().await);
        let infos = client.list_tools().await.unwrap();
        assert_eq!(infos.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["add", "get.pic", "boom"]);

        let mut manager = McpManager::default();
        manager.add("fake", &client, infos);
        assert_eq!(manager.servers[0].tools, ["mcp__fake__add", "mcp__fake__get_pic", "mcp__fake__boom"]);
        let tools = manager.tools();
        let ctx = ToolContext::new(".");

        let add = &tools[0];
        assert!(add.description().contains("Adds two numbers.") && add.description().contains("`fake`"));
        assert_eq!(add.input_schema()["properties"]["a"]["type"], "number");
        assert_eq!(add.operations(&json!({}), &ctx), vec![Operation::Mcp("mcp__fake__add".into())]);
        assert_eq!(add.call(json!({"a": 2, "b": 3}), &ctx).await.unwrap(), "5");

        let pic = tools[1].call_rich(json!({}), &ctx).await.unwrap();
        assert_eq!(pic.attachments[0].data, "AAA=");
        assert_eq!(tools[1].input_schema(), json!({"type": "object"}), "a missing schema gets a default");

        let err = tools[2].call(json!({}), &ctx).await.unwrap_err();
        assert!(matches!(&err, ToolError::Failed(m) if m == "it broke"), "{err:?}");
    }

    #[tokio::test]
    async fn a_missing_program_is_a_clear_failure_not_a_crash() {
        let mut configs = BTreeMap::new();
        configs.insert(
            "ghost".to_owned(),
            McpServerConfig::Stdio {
                command: "ant-no-such-program-xyz".into(),
                args: vec![],
                env: BTreeMap::new(),
                timeout_secs: None,
            },
        );
        configs.insert("bad name!".to_owned(), McpServerConfig::Http { url: "http://x".into(), headers: BTreeMap::new(), timeout_secs: None });
        let manager = McpManager::connect(&configs, Path::new(".")).await;
        assert!(manager.tools().is_empty());
        assert_eq!(manager.failures.len(), 2, "{:?}", manager.failures);
    }

    /// An MCP server over HTTP that answers only requests carrying a bearer token, and records them.
    async fn token_checking_server(seen: Arc<std::sync::Mutex<Vec<String>>>) -> String {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut sock, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let (head, body) = loop {
                        let n = sock.read(&mut chunk).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&chunk[..n]);
                        let text = String::from_utf8_lossy(&buf).to_string();
                        if let Some((head, body)) = text.split_once("\r\n\r\n") {
                            let len = head
                                .lines()
                                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap_or(0)))
                                .unwrap_or(0);
                            if body.len() >= len {
                                break (head.to_owned(), body[..len].to_owned());
                            }
                        }
                    };
                    let auth = head.lines().find_map(|l| l.strip_prefix("authorization: ").or_else(|| l.strip_prefix("Authorization: "))).unwrap_or("").to_owned();
                    seen.lock().unwrap().push(auth.clone());
                    let reply = if !auth.starts_with("Bearer t") {
                        "HTTP/1.1 401 Unauthorized\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned()
                    } else {
                        let msg: Value = serde_json::from_str(&body).unwrap();
                        let out = match (msg.get("id"), msg["method"].as_str()) {
                            (None, _) => None,
                            (Some(_), Some("initialize")) => Some(json!({"protocolVersion": PROTOCOL_VERSION, "capabilities": {}, "serverInfo": {"name": "queen"}})),
                            (Some(_), Some("tools/list")) => Some(json!({"tools": [{"name": "gitea__get_me", "inputSchema": {"type": "object"}}]})),
                            (Some(_), _) => Some(json!({"content": [{"type": "text", "text": format!("as {auth}")}]})),
                        };
                        match out {
                            None => "HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_owned(),
                            Some(result) => {
                                let b = json!({"jsonrpc": "2.0", "id": msg["id"], "result": result}).to_string();
                                format!("HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}", b.len())
                            }
                        }
                    };
                    let _ = sock.write_all(reply.as_bytes()).await;
                });
            }
        });
        format!("http://{addr}/v1/mcp")
    }

    #[tokio::test]
    async fn a_signed_in_server_gets_a_fresh_token_on_every_request() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let url = token_checking_server(seen.clone()).await;
        let n = Arc::new(std::sync::atomic::AtomicU32::new(0));
        let counter = n.clone();
        let token: TokenSource = Arc::new(move || {
            let i = counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
            Box::pin(async move { Ok(format!("t{i}")) })
        });
        let mut manager = McpManager::default();
        manager.add_with_token("ant-queen", &url, token).await;
        assert!(manager.failures.is_empty(), "{:?}", manager.failures);
        assert!(manager.has("ant-queen") && !manager.has("other"));
        assert_eq!(manager.servers[0].tools, ["mcp__ant-queen__gitea__get_me"]);
        let out = manager.tools()[0].call(json!({}), &ToolContext::new(".")).await.unwrap();
        let seen = seen.lock().unwrap().clone();
        // initialize, initialized, tools/list, tools/call: each asked the source for its own token.
        assert_eq!(seen, ["Bearer t1", "Bearer t2", "Bearer t3", "Bearer t4"]);
        assert_eq!(out, "as Bearer t4");

        // No token (signed out): recorded as a failure, not a crash.
        let none: TokenSource = Arc::new(|| Box::pin(async { Err("Sign in again.".to_owned()) }));
        let mut manager = McpManager::default();
        manager.add_with_token("ant-queen", &url, none).await;
        assert!(manager.tools().is_empty() && manager.has("ant-queen"));
        assert!(manager.failures[0].1.contains("Sign in again."), "{:?}", manager.failures);
    }

    #[tokio::test]
    async fn one_server_can_be_refreshed_without_touching_the_others() {
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let url = token_checking_server(seen).await;
        let ok = |t: &'static str| -> TokenSource { Arc::new(move || Box::pin(async move { Ok(t.to_owned()) })) };
        let mut manager = McpManager::default();
        manager.add_with_token("ant-queen", &url, ok("t1")).await;
        manager.add_with_token("other", &url, ok("t1")).await;
        assert_eq!(manager.tools().len(), 2);

        // Refreshed: the same company tools, the other server kept as it was.
        let mut fresh = McpManager::default();
        fresh.add_with_token("ant-queen", &url, ok("t2")).await;
        let merged = manager.with_server_from("ant-queen", &fresh);
        let names: Vec<_> = merged.tools().iter().map(|t| t.name.to_owned()).collect();
        assert_eq!(names, ["mcp__other__gitea__get_me", "mcp__ant-queen__gitea__get_me"]);
        assert!(merged.is_connected("ant-queen") && merged.is_connected("other") && merged.failures.is_empty());

        // A server that stops answering (signed out) is recorded as failed; the others stay.
        let none: TokenSource = Arc::new(|| Box::pin(async { Err("Sign in again.".to_owned()) }));
        let mut failed = McpManager::default();
        failed.add_with_token("ant-queen", &url, none).await;
        let merged = manager.with_server_from("ant-queen", &failed);
        assert_eq!(merged.tools().len(), 1);
        assert!(!merged.is_connected("ant-queen") && merged.is_connected("other") && merged.has("ant-queen"));
        assert_eq!(merged.failures.len(), 1);
    }

    #[test]
    fn config_parses_both_kinds_and_hides_secrets() {
        let stdio: McpServerConfig =
            serde_json::from_str(r#"{"command": "npx", "args": ["-y", "srv"], "env": {"TOKEN": "s3cret"}}"#).unwrap();
        assert_eq!(stdio.describe(), "runs `npx -y srv` with env TOKEN");
        let http: McpServerConfig =
            serde_json::from_str(r#"{"url": "https://x/mcp", "headers": {"Authorization": "Bearer s3cret"}}"#).unwrap();
        assert_eq!(http.describe(), "connects to https://x/mcp with headers Authorization");
        assert!(serde_json::from_str::<McpServerConfig>(r#"{"comand": "x"}"#).is_err());
        assert_eq!(tool_name("srv", "a b/c"), "mcp__srv__a_b_c");
        assert!(tool_name("srv", &"x".repeat(100)).len() <= MAX_TOOL_NAME);
        assert!(validate_server_name("my-srv_1").is_ok());
        assert!(validate_server_name("a__b").is_err() && validate_server_name("").is_err());
    }
}
