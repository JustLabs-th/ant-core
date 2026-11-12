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
