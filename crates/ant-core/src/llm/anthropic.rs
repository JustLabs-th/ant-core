//! Anthropic Messages API client with streaming and retries.

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::{debug, info, instrument, warn};

use super::sse::SseParser;
use super::{DeltaSink, ModelClient, ModelRequest, StreamDelta};
use crate::error::LlmError;
use crate::settings::ApiSettings;
use crate::types::{ContentBlock, Message, ModelResponse, StopReason, ToolSpec, Usage};

const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";
const API_VERSION: &str = "2023-06-01";
const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const DEFAULT_MAX_RETRIES: u32 = 3;
const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

pub struct AnthropicClient {
    http: reqwest::Client,
    api_key: String,
    base_url: String,
    max_retries: u32,
    prompt_cache: bool,
}

// Hand-written so the API key can never end up in logs.
impl fmt::Debug for AnthropicClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnthropicClient")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("max_retries", &self.max_retries)
            .field("prompt_cache", &self.prompt_cache)
            .finish_non_exhaustive()
    }
}

impl AnthropicClient {
    pub fn new(api_key: impl Into<String>) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(LlmError::HttpClient)?;
        Ok(Self {
            http,
            api_key: api_key.into(),
            base_url: DEFAULT_BASE_URL.to_owned(),
            max_retries: DEFAULT_MAX_RETRIES,
            prompt_cache: true,
        })
    }

    /// Reads `ANTHROPIC_API_KEY`, optional `ANTHROPIC_BASE_URL`, and
    /// `ANT_PROMPT_CACHE=0` to turn prompt caching off.
    pub fn from_env() -> Result<Self, LlmError> {
        let key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|k| !k.trim().is_empty())
            .ok_or(LlmError::MissingApiKey)?;
        let mut client = Self::new(key.trim())?;
        if let Some(url) = std::env::var("ANTHROPIC_BASE_URL")
            .ok()
            .filter(|u| !u.trim().is_empty())
        {
            client = client.with_base_url(url);
        }
        if std::env::var("ANT_PROMPT_CACHE").is_ok_and(|v| matches!(v.trim(), "0" | "false" | "off")) {
            client = client.with_prompt_cache(false);
        }
        Ok(client)
    }

    /// Builds a client from user settings, falling back to the shell.
    /// See [`resolve_credentials`] for the rules.
    pub fn from_settings(api: &ApiSettings) -> Result<(Self, Credentials), LlmError> {
        Self::from_credentials(resolve_credentials(api, crate::keychain::stored_api_key(), |k| std::env::var(k).ok())?)
    }

    /// A client for credentials already resolved.
    pub fn from_credentials(creds: Credentials) -> Result<(Self, Credentials), LlmError> {
        let mut client = Self::new(&creds.api_key)?;
        if let Some(url) = &creds.base_url {
            client = client.with_base_url(url);
        }
        if std::env::var("ANT_PROMPT_CACHE").is_ok_and(|v| matches!(v.trim(), "0" | "false" | "off")) {
            client = client.with_prompt_cache(false);
        }
        Ok((client, creds))
    }

    pub fn with_base_url(mut self, url: impl Into<String>) -> Self {
        self.base_url = url.into().trim().trim_end_matches('/').to_owned();
        self
    }

    /// Marks the stable prefix (system prompt, tools, history so far) with
    /// `cache_control` so repeated steps re-read it at a fraction of the cost.
    /// On by default; servers that don't support caching ignore the markers.
    pub fn with_prompt_cache(mut self, on: bool) -> Self {
        self.prompt_cache = on;
        self
    }

    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    fn endpoint(&self) -> String {
        // Accept a base URL given with or without the `/v1`.
        let base = self.base_url.strip_suffix("/v1").unwrap_or(&self.base_url);
        format!("{base}/v1/messages")
    }

    /// Sends the request, retrying transient failures, and returns the
    /// response once the stream has been opened successfully.
    async fn open_stream(&self, body: &Value) -> Result<reqwest::Response, LlmError> {
        let url = self.endpoint();
        let mut attempt = 0;
        loop {
            let sent = self
                .http
                .post(&url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", API_VERSION)
                .json(body)
                .send()
                .await;

            let (err, retry_after) = match sent {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => api_error(resp).await,
                Err(source) => (
                    LlmError::Network {
                        url: url.clone(),
                        source,
                    },
                    None,
                ),
            };

            if attempt >= self.max_retries || !err.is_retryable() {
                return Err(err);
            }
            let delay = retry_after.unwrap_or_else(|| backoff(attempt));
            attempt += 1;
            warn!(
                attempt,
                max_retries = self.max_retries,
                delay_ms = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
                error = %crate::error::error_chain(&err),
                "retrying API request"
            );
            tokio::time::sleep(delay).await;
        }
    }
}

#[async_trait]
impl ModelClient for AnthropicClient {
    #[instrument(skip_all, fields(model = request.model, messages = request.messages.len()))]
    async fn send(
        &self,
        request: &ModelRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ModelResponse, LlmError> {
        let body = RequestBody {
            model: request.model,
            max_tokens: request.max_tokens,
            system: request.system,
            messages: request.messages,
            tools: request.tools,
            stream: true,
            thinking: request.thinking_budget.map(|budget_tokens| Thinking { kind: "enabled", budget_tokens }),
        };
        let body = request_json(&body, self.prompt_cache)?;
        let started = Instant::now();
        let resp = self.open_stream(&body).await?;
        let request_id = header_str(&resp, "request-id");
        debug!(request_id = request_id.as_deref(), "stream opened");

        let mut stream = resp.bytes_stream();
        let mut parser = SseParser::default();
        let mut acc = Accumulator::default();

        while let Some(chunk) = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next())
            .await
            .map_err(|_| LlmError::StreamTimeout {
                secs: STREAM_IDLE_TIMEOUT.as_secs(),
            })?
        {
            let chunk = chunk.map_err(|source| LlmError::Network {
                url: self.endpoint(),
                source,
            })?;
            for event in parser.push(&chunk) {
                acc.apply(&event.data, on_delta)?;
            }
        }
        if let Some(event) = parser.finish() {
            acc.apply(&event.data, on_delta)?;
        }

        let response = acc.finish()?;
        info!(
            request_id = request_id.as_deref(),
            elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            input_tokens = response.usage.input_tokens,
            output_tokens = response.usage.output_tokens,
            stop_reason = ?response.stop_reason,
            "model response complete"
        );
        Ok(response)
    }
}

/// Where the API key came from, for a startup notice. The key itself is
/// never shown by `Debug`.
pub struct Credentials {
    api_key: String,
    pub base_url: Option<String>,
    pub source: CredentialSource,
    /// The shell had an `ANTHROPIC_BASE_URL` that was not used.
    pub ignored_env_base_url: bool,
}

impl Credentials {
    pub(crate) fn api_key(&self) -> &str {
        &self.api_key
    }

    /// For a server that takes no key.
    pub(crate) fn keyless(base_url: String) -> Self {
        Self { api_key: String::new(), base_url: Some(base_url), source: CredentialSource::None, ignored_env_base_url: false }
    }
}

impl fmt::Debug for Credentials {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Credentials")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .field("source", &self.source)
            .field("ignored_env_base_url", &self.ignored_env_base_url)
            .finish()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialSource {
    Settings,
    /// The operating system's credential store (see [`crate::keychain`]).
    Keychain,
    Environment,
    /// No key: a local OpenAI-compatible server (Ollama, LM Studio) that needs none.
    None,
}

/// The key and base URL always come from the same place, so a stray
/// `ANTHROPIC_BASE_URL` in the shell can never send a key from settings to
/// another server:
/// - `api.api_key` in settings → use it with `api.base_url` (or the default).
/// - otherwise a key in the credential store (`stored`) → the same, with
///   `api.base_url` from settings.
/// - otherwise `ANTHROPIC_API_KEY` → use it with `ANTHROPIC_BASE_URL`
///   (or `api.base_url`, or the default).
pub fn resolve_credentials(
    api: &ApiSettings,
    stored: Option<String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<Credentials, LlmError> {
    let nonempty = |v: Option<String>| v.map(|s| s.trim().to_owned()).filter(|s| !s.is_empty());
    let env_url = nonempty(env("ANTHROPIC_BASE_URL"));
    let from_settings = nonempty(api.api_key.clone()).map(|k| (k, CredentialSource::Settings));
    if let Some((key, source)) = from_settings.or_else(|| nonempty(stored).map(|k| (k, CredentialSource::Keychain))) {
        let base_url = nonempty(api.base_url.clone());
        let ignored = env_url.is_some() && env_url != base_url;
        return Ok(Credentials {
            api_key: key,
            base_url,
            source,
            ignored_env_base_url: ignored,
        });
    }
    let key = nonempty(env("ANTHROPIC_API_KEY")).ok_or(LlmError::MissingApiKey)?;
    Ok(Credentials {
        api_key: key,
        base_url: env_url.or_else(|| nonempty(api.base_url.clone())),
        source: CredentialSource::Environment,
        ignored_env_base_url: false,
    })
}

#[derive(Serialize)]
struct RequestBody<'a> {
    model: &'a str,
    max_tokens: u32,
    #[serde(skip_serializing_if = "str::is_empty")]
    system: &'a str,
    messages: &'a [Message],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    tools: &'a [ToolSpec],
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<Thinking>,
}

#[derive(Serialize)]
struct Thinking {
    #[serde(rename = "type")]
    kind: &'static str,
    budget_tokens: u32,
}

/// Serializes the body and, when caching, adds up to three breakpoints:
/// end of tools, end of system prompt, and the last cacheable block of the
/// last message (the API allows four).
fn request_json(body: &RequestBody<'_>, cache: bool) -> Result<Value, LlmError> {
    let mut v = serde_json::to_value(body).map_err(LlmError::EncodeRequest)?;
    expand_attachments(&mut v);
    if cache {
        add_cache_breakpoints(&mut v);
    }
    Ok(v)
}

/// Our tool results keep images/PDFs in `attachments`; the API wants them
/// as content blocks after the text.
fn expand_attachments(v: &mut Value) {
    let Some(messages) = v.get_mut("messages").and_then(Value::as_array_mut) else { return };
    for block in messages
        .iter_mut()
        .filter_map(|m| m.get_mut("content").and_then(Value::as_array_mut))
        .flatten()
    {
        let Some(obj) = block.as_object_mut() else { continue };
        let Some(Value::Array(atts)) = obj.remove("attachments") else { continue };
        let text = obj.get("content").cloned().unwrap_or(Value::String(String::new()));
        let mut parts = vec![serde_json::json!({"type": "text", "text": text})];
        for a in atts {
            let media = a.get("media_type").cloned().unwrap_or_default();
            let kind = if media == "application/pdf" { "document" } else { "image" };
            parts.push(serde_json::json!({
                "type": kind,
                "source": {"type": "base64", "media_type": media, "data": a.get("data").cloned().unwrap_or_default()}
            }));
        }
        obj.insert("content".to_owned(), Value::Array(parts));
    }
}

fn add_cache_breakpoints(v: &mut Value) {
    let mark = || serde_json::json!({"type": "ephemeral"});
    if let Some(last) = v.get_mut("tools").and_then(Value::as_array_mut).and_then(|t| t.last_mut()) {
        last["cache_control"] = mark();
    }
    if let Some(text) = v.get("system").and_then(Value::as_str).map(str::to_owned) {
        v["system"] = serde_json::json!([{"type": "text", "text": text, "cache_control": mark()}]);
    }
    let last_block = v
        .get_mut("messages")
        .and_then(Value::as_array_mut)
        .and_then(|m| m.last_mut())
        .and_then(|m| m.get_mut("content"))
        .and_then(Value::as_array_mut)
        .and_then(|blocks| {
            // Thinking blocks can't carry cache_control.
            blocks.iter_mut().rev().find(|b| {
                !matches!(b.get("type").and_then(Value::as_str), Some("thinking" | "redacted_thinking"))
            })
        });
    if let Some(block) = last_block {
        block["cache_control"] = mark();
    }
}

#[derive(Deserialize)]
struct ApiErrorEnvelope {
    error: ApiErrorBody,
}

#[derive(Deserialize)]
struct ApiErrorBody {
    #[serde(rename = "type")]
    kind: String,
    message: String,
}

pub(super) fn header_str(resp: &reqwest::Response, name: &str) -> Option<String> {
    resp.headers()
        .get(name)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned)
}

pub(super) async fn api_error(resp: reqwest::Response) -> (LlmError, Option<Duration>) {
    let status = resp.status().as_u16();
    let request_id = header_str(&resp, "request-id");
    let retry_after = header_str(&resp, "retry-after")
        .and_then(|s| s.trim().parse::<u64>().ok())
        .map(|secs| Duration::from_secs(secs).min(MAX_RETRY_DELAY));
    let body = resp.text().await.unwrap_or_default();
    let (kind, message) = match serde_json::from_str::<ApiErrorEnvelope>(&body) {
        Ok(env) => (env.error.kind, env.error.message),
        Err(_) if body.trim().is_empty() => ("http_error".into(), "<empty response body>".into()),
        Err(_) => ("http_error".into(), truncate(&body, 500)),
    };
    (
        LlmError::Api {
            status,
            kind,
            message,
            request_id,
        },
        retry_after,
    )
}

/// Exponential backoff (0.5s, 1s, 2s, ... capped at 8s) with a little jitter.
pub(super) fn backoff(attempt: u32) -> Duration {
    let base = 500u64.saturating_mul(1 << attempt.min(4));
    let jitter = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| u64::from(d.subsec_millis()) % 250);
    Duration::from_millis(base + jitter)
}

fn truncate(s: &str, max_chars: usize) -> String {
    match s.char_indices().nth(max_chars) {
        Some((i, _)) => format!("{}…", &s[..i]),
        None => s.to_owned(),
    }
}

// ---- stream decoding -------------------------------------------------------

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StreamEvent {
    MessageStart {
        message: MessageStartBody,
    },
    ContentBlockStart {
        index: usize,
        content_block: StartBlock,
    },
    ContentBlockDelta {
        index: usize,
        delta: Delta,
    },
    ContentBlockStop {},
    MessageDelta {
        delta: MessageDeltaBody,
        #[serde(default)]
        usage: Option<OutputUsage>,
    },
    MessageStop,
    Ping,
    Error {
        error: ApiErrorBody,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Deserialize)]
struct MessageStartBody {
    #[serde(default)]
    usage: Usage,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum StartBlock {
    Text {
        #[serde(default)]
        text: String,
    },
    ToolUse {
        id: String,
        name: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
        #[serde(default)]
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct MessageDeltaBody {
    #[serde(default)]
    stop_reason: Option<StopReason>,
}

#[derive(Deserialize)]
struct OutputUsage {
    #[serde(default)]
    output_tokens: u64,
}

enum PartialBlock {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        json: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking(String),
    Ignored,
}

/// Rebuilds a complete response from stream events.
#[derive(Default)]
struct Accumulator {
    blocks: BTreeMap<usize, PartialBlock>,
    stop_reason: Option<StopReason>,
    usage: Usage,
    finished: bool,
}

impl Accumulator {
    fn apply(&mut self, data: &str, on_delta: DeltaSink<'_>) -> Result<(), LlmError> {
        let event: StreamEvent = serde_json::from_str(data).map_err(|source| LlmError::Decode {
            what: "stream event",
            source,
        })?;
        match event {
            StreamEvent::MessageStart { message } => self.usage = message.usage,
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let block = match content_block {
                    StartBlock::Text { text } => {
                        if !text.is_empty() {
                            on_delta(StreamDelta::Text(&text));
                        }
                        PartialBlock::Text(text)
                    }
                    StartBlock::ToolUse { id, name } => {
                        on_delta(StreamDelta::ToolInput { id: &id, name: &name, json: "" });
                        PartialBlock::ToolUse { id, name, json: String::new() }
                    }
                    StartBlock::Thinking {
                        thinking,
                        signature,
                    } => {
                        if !thinking.is_empty() {
                            on_delta(StreamDelta::Thinking(&thinking));
                        }
                        PartialBlock::Thinking {
                            thinking,
                            signature,
                        }
                    }
                    StartBlock::RedactedThinking { data } => PartialBlock::RedactedThinking(data),
                    StartBlock::Other => PartialBlock::Ignored,
                };
                self.blocks.insert(index, block);
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                match (self.blocks.get_mut(&index), delta) {
                    (Some(PartialBlock::Text(buf)), Delta::Text { text }) => {
                        on_delta(StreamDelta::Text(&text));
                        buf.push_str(&text);
                    }
                    (Some(PartialBlock::ToolUse { id, name, json }), Delta::InputJson { partial_json }) => {
                        on_delta(StreamDelta::ToolInput { id, name, json: &partial_json });
                        json.push_str(&partial_json);
                    }
                    (Some(PartialBlock::Thinking { thinking: buf, .. }), Delta::Thinking { thinking }) => {
                        on_delta(StreamDelta::Thinking(&thinking));
                        buf.push_str(&thinking);
                    }
                    (Some(PartialBlock::Thinking { signature: buf, .. }), Delta::Signature { signature }) => {
                        buf.push_str(&signature);
                    }
                    (None, _) => warn!(index, "delta for a content block that never started"),
                    _ => {}
                }
            }
            StreamEvent::MessageDelta { delta, usage } => {
                if let Some(reason) = delta.stop_reason {
                    self.stop_reason = Some(reason);
                }
                if let Some(u) = usage {
                    self.usage.output_tokens = u.output_tokens;
                }
            }
            StreamEvent::MessageStop => self.finished = true,
            StreamEvent::Error { error } => {
                return Err(LlmError::StreamApi {
                    kind: error.kind,
                    message: error.message,
                });
            }
            StreamEvent::ContentBlockStop {} | StreamEvent::Ping | StreamEvent::Unknown => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<ModelResponse, LlmError> {
        if !self.finished {
            return Err(LlmError::StreamIncomplete);
        }
        let truncated = self.stop_reason == Some(StopReason::MaxTokens);
        let mut content = Vec::with_capacity(self.blocks.len());
        for block in self.blocks.into_values() {
            match block {
                PartialBlock::Text(text) if !text.is_empty() => {
                    content.push(ContentBlock::Text { text });
                }
                PartialBlock::ToolUse { id, name, json } => {
                    let input = if json.trim().is_empty() {
                        Value::Object(serde_json::Map::new())
                    } else {
                        match serde_json::from_str(&json) {
                            Ok(v) => v,
                            // Cut off by max_tokens: drop the half-written call;
                            // the agent asks the model to continue.
                            Err(e) if truncated => {
                                warn!(tool = %name, error = %e, "dropping tool call truncated by max_tokens");
                                continue;
                            }
                            Err(source) => {
                                return Err(LlmError::Decode {
                                    what: "tool input JSON",
                                    source,
                                });
                            }
                        }
                    };
                    content.push(ContentBlock::ToolUse { id, name, input });
                }
                // Thinking must be sent back unchanged on later requests.
                PartialBlock::Thinking {
                    thinking,
                    signature,
                } => content.push(ContentBlock::Thinking {
                    thinking,
                    signature,
                }),
                PartialBlock::RedactedThinking(data) => {
                    content.push(ContentBlock::RedactedThinking { data });
                }
                PartialBlock::Text(_) | PartialBlock::Ignored => {}
            }
        }
        Ok(ModelResponse {
            content,
            stop_reason: self.stop_reason.unwrap_or(StopReason::Unknown),
            usage: self.usage,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Mutex;

    #[test]
    fn tool_input_is_streamed() {
        let seen = Mutex::new(Vec::new());
        let sink = |d: StreamDelta<'_>| {
            if let StreamDelta::ToolInput { id, name, json } = d {
                seen.lock().unwrap().push(format!("{id}/{name}/{json}"));
            }
        };
        let mut acc = Accumulator::default();
        for e in [
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t1","name":"write_file","input":{}}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"path\":"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"a.rs\"}"}}),
        ] {
            acc.apply(&e.to_string(), &sink).unwrap();
        }
        assert_eq!(*seen.lock().unwrap(), ["t1/write_file/", "t1/write_file/{\"path\":", "t1/write_file/\"a.rs\"}"]);
    }

    #[test]
    fn attachments_become_content_blocks() {
        let messages = vec![Message {
            role: crate::types::Role::User,
            content: vec![ContentBlock::ToolResult {
                tool_use_id: "t".into(),
                content: "img attached".into(),
                is_error: false,
                attachments: vec![
                    crate::types::Attachment { media_type: "image/png".into(), data: "AAA=".into() },
                    crate::types::Attachment { media_type: "application/pdf".into(), data: "BBB=".into() },
                ],
            }],
        }];
        let body = RequestBody { model: "m", max_tokens: 1, system: "", messages: &messages, tools: &[], stream: true, thinking: Some(Thinking { kind: "enabled", budget_tokens: 2000 }) };
        let v = request_json(&body, false).unwrap();
        let c = &v["messages"][0]["content"][0];
        assert!(c.get("attachments").is_none());
        assert_eq!(c["content"][0], json!({"type": "text", "text": "img attached"}));
        assert_eq!(c["content"][1]["type"], "image");
        assert_eq!(c["content"][1]["source"]["data"], "AAA=");
        assert_eq!(c["content"][2]["type"], "document");
        assert_eq!(v["thinking"], json!({"type": "enabled", "budget_tokens": 2000}));
    }

    #[test]
    fn credentials_never_mix_sources() {
        let env = |k: &str| match k {
            "ANTHROPIC_API_KEY" => Some("env-key".to_owned()),
            "ANTHROPIC_BASE_URL" => Some("https://shell".to_owned()),
            _ => None,
        };
        let from_settings = ApiSettings { api_key: Some("set-key".into()), base_url: None, ..ApiSettings::default() };
        let c = resolve_credentials(&from_settings, Some("stored".into()), env).unwrap();
        assert_eq!((c.api_key.as_str(), c.base_url.as_deref(), c.source), ("set-key", None, CredentialSource::Settings));
        assert!(c.ignored_env_base_url);
        assert!(!format!("{c:?}").contains("set-key"));

        // A stored key beats the shell, and keeps the base URL from settings.
        let stored = resolve_credentials(&ApiSettings::default(), Some("stored".into()), env).unwrap();
        assert_eq!((stored.api_key.as_str(), stored.base_url.as_deref(), stored.source), ("stored", None, CredentialSource::Keychain));
        assert!(stored.ignored_env_base_url);

        let c = resolve_credentials(&ApiSettings::default(), None, env).unwrap();
        assert_eq!((c.api_key.as_str(), c.base_url.as_deref()), ("env-key", Some("https://shell")));

        let none = resolve_credentials(&ApiSettings::default(), None, |_| None);
        assert!(matches!(none, Err(LlmError::MissingApiKey)));
    }

    #[test]
    fn cache_breakpoints_mark_tools_system_and_last_block() {
        let messages = vec![
            Message::user_text("hi"),
            Message {
                role: crate::types::Role::Assistant,
                content: vec![
                    ContentBlock::Text { text: "a".into() },
                    ContentBlock::Thinking { thinking: "t".into(), signature: "s".into() },
                ],
            },
        ];
        let tools = vec![
            ToolSpec { name: "a".into(), description: "d".into(), input_schema: json!({}) },
            ToolSpec { name: "b".into(), description: "d".into(), input_schema: json!({}) },
        ];
        let body = RequestBody { model: "m", max_tokens: 1, system: "sys", messages: &messages, tools: &tools, stream: true, thinking: None };
        let v = request_json(&body, true).unwrap();
        let eph = json!({"type": "ephemeral"});
        assert_eq!(v["tools"][1]["cache_control"], eph);
        assert!(v["tools"][0].get("cache_control").is_none());
        assert_eq!(v["system"][0]["text"], "sys");
        assert_eq!(v["system"][0]["cache_control"], eph);
        assert_eq!(v["messages"][1]["content"][0]["cache_control"], eph);
        assert!(v["messages"][1]["content"][1].get("cache_control").is_none());
        assert!(v["messages"][0]["content"][0].get("cache_control").is_none());

        let plain = request_json(&body, false).unwrap();
        assert_eq!(plain["system"], "sys");
        assert!(!plain.to_string().contains("cache_control"));
    }

    fn run(events: &[Value]) -> (Result<ModelResponse, LlmError>, String) {
        let streamed = Mutex::new(String::new());
        let sink = |d: StreamDelta<'_>| {
            if let StreamDelta::Text(t) = d {
                streamed.lock().unwrap().push_str(t);
            }
        };
        let mut acc = Accumulator::default();
        for e in events {
            if let Err(err) = acc.apply(&e.to_string(), &sink) {
                return (Err(err), streamed.into_inner().unwrap());
            }
        }
        (acc.finish(), streamed.into_inner().unwrap())
    }

    #[test]
    fn assembles_text_and_split_tool_json() {
        let (resp, streamed) = run(&[
            json!({"type":"message_start","message":{"usage":{"input_tokens":10,"output_tokens":1}}}),
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Hel"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"lo"}}),
            json!({"type":"content_block_stop","index":0}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"tool_use","id":"t1","name":"read_file","input":{}}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"{\"pa"}}),
            json!({"type":"content_block_delta","index":1,"delta":{"type":"input_json_delta","partial_json":"th\":\"a.rs\"}"}}),
            json!({"type":"content_block_stop","index":1}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":42}}),
            json!({"type":"message_stop"}),
        ]);
        let resp = resp.unwrap();
        assert_eq!(streamed, "Hello");
        assert_eq!(resp.stop_reason, StopReason::ToolUse);
        assert_eq!(resp.usage.input_tokens, 10);
        assert_eq!(resp.usage.output_tokens, 42);
        assert_eq!(
            resp.content,
            vec![
                ContentBlock::Text { text: "Hello".into() },
                ContentBlock::ToolUse {
                    id: "t1".into(),
                    name: "read_file".into(),
                    input: json!({"path": "a.rs"})
                },
            ]
        );
    }

    #[test]
    fn empty_tool_input_becomes_empty_object() {
        let (resp, _) = run(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"t","name":"x"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            json!({"type":"message_stop"}),
        ]);
        let resp = resp.unwrap();
        assert!(matches!(&resp.content[0], ContentBlock::ToolUse { input, .. } if input == &json!({})));
    }

    #[test]
    fn unknown_events_and_blocks_are_ignored() {
        let (resp, _) = run(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"future_block"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"future_delta","x":1}}),
            json!({"type":"some_future_event"}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]);
        assert!(resp.unwrap().content.is_empty());
    }

    #[test]
    fn stream_error_event_is_reported() {
        let (resp, _) = run(&[
            json!({"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}),
        ]);
        let err = resp.unwrap_err();
        assert!(matches!(err, LlmError::StreamApi { ref kind, .. } if kind == "overloaded_error"));
        assert!(err.is_retryable());
    }

    #[test]
    fn keeps_thinking_blocks_with_signature() {
        let (resp, _) = run(&[
            json!({"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":""}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"let me "}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"think"}}),
            json!({"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"sig123"}}),
            json!({"type":"content_block_start","index":1,"content_block":{"type":"redacted_thinking","data":"abc"}}),
            json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
            json!({"type":"message_stop"}),
        ]);
        assert_eq!(
            resp.unwrap().content,
            vec![
                ContentBlock::Thinking { thinking: "let me think".into(), signature: "sig123".into() },
                ContentBlock::RedactedThinking { data: "abc".into() },
            ]
        );
    }

    #[test]
    fn missing_message_stop_is_incomplete() {
        let (resp, _) = run(&[json!({"type":"ping"})]);
        assert!(matches!(resp, Err(LlmError::StreamIncomplete)));
    }

    #[test]
    fn debug_output_redacts_key() {
        let client = AnthropicClient::new("sk-ant-secret").unwrap();
        assert!(!format!("{client:?}").contains("secret"));
    }
}
