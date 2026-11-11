//! Client for OpenAI-compatible Chat Completions APIs (`/chat/completions`
//! with streaming): Ollama, LM Studio, llama.cpp, vLLM, OpenRouter, LiteLLM,
//! Bifrost and OpenAI itself.
//!
//! The agent works in Anthropic-style content blocks; this module converts
//! them to the Chat Completions shape on the way out and rebuilds blocks
//! from the stream on the way back:
//! - tool calls become `tool_calls` on the assistant message; their results
//!   become `role: "tool"` messages;
//! - images become `image_url` parts with data URLs (PDFs can't be sent);
//! - streamed `reasoning` / `reasoning_content` is shown as thinking but not
//!   sent back (these APIs don't take it as input).

use std::collections::BTreeMap;
use std::fmt;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use futures_util::StreamExt;
use serde_json::{Map, Value, json};
use tracing::{debug, info, instrument, warn};

use super::anthropic::{api_error, backoff, header_str};
use super::sse::SseParser;
use super::{DeltaSink, ModelClient, ModelRequest, StreamDelta};
use crate::error::LlmError;
use crate::types::{ContentBlock, Message, ModelResponse, Role, StopReason, Usage};

const STREAM_IDLE_TIMEOUT: Duration = Duration::from_secs(300);
const DEFAULT_MAX_RETRIES: u32 = 3;

pub struct OpenAiClient {
    http: reqwest::Client,
    api_key: String,
    /// Up to and including the version, e.g. `http://localhost:11434/v1`.
    base_url: String,
    max_retries: u32,
}

impl fmt::Debug for OpenAiClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OpenAiClient")
            .field("api_key", &"<redacted>")
            .field("base_url", &self.base_url)
            .finish_non_exhaustive()
    }
}

impl OpenAiClient {
    /// `base_url` is the API root that `/chat/completions` hangs off,
    /// usually ending in `/v1`. An empty key sends no Authorization header.
    pub fn new(api_key: impl Into<String>, base_url: &str) -> Result<Self, LlmError> {
        let http = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(15))
            .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(LlmError::HttpClient)?;
        Ok(Self {
            http,
            api_key: api_key.into(),
            base_url: base_url.trim().trim_end_matches('/').to_owned(),
            max_retries: DEFAULT_MAX_RETRIES,
        })
    }

    pub fn with_max_retries(mut self, retries: u32) -> Self {
        self.max_retries = retries;
        self
    }

    fn endpoint(&self) -> String {
        format!("{}/chat/completions", self.base_url)
    }

    async fn open_stream(&self, body: &Value) -> Result<reqwest::Response, LlmError> {
        let url = self.endpoint();
        let mut attempt = 0;
        loop {
            let mut req = self.http.post(&url).json(body);
            if !self.api_key.is_empty() {
                req = req.bearer_auth(&self.api_key);
            }
            let (err, retry_after) = match req.send().await {
                Ok(resp) if resp.status().is_success() => return Ok(resp),
                Ok(resp) => api_error(resp).await,
                Err(source) => (LlmError::Network { url: url.clone(), source }, None),
            };
            if attempt >= self.max_retries || !err.is_retryable() {
                return Err(err);
            }
            let delay = retry_after.unwrap_or_else(|| backoff(attempt));
            attempt += 1;
            warn!(attempt, error = %crate::error::error_chain(&err), "retrying API request");
            tokio::time::sleep(delay).await;
        }
    }
}

// ---- request ---------------------------------------------------------------

/// The Chat Completions body for `request`.
pub(crate) fn request_body(request: &ModelRequest<'_>) -> Value {
    let mut messages = Vec::new();
    if !request.system.is_empty() {
        messages.push(json!({"role": "system", "content": request.system}));
    }
    for m in request.messages {
        convert_message(m, &mut messages);
    }
    let mut body = json!({
        "model": request.model,
        "max_tokens": request.max_tokens,
        "messages": messages,
        "stream": true,
        "stream_options": {"include_usage": true},
    });
    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({"type": "function", "function": {
                    "name": t.name, "description": t.description, "parameters": t.input_schema,
                }})
            })
            .collect();
        body["tools"] = Value::Array(tools);
    }
    body
}

fn image_part(media_type: &str, data: &str) -> Value {
    json!({"type": "image_url", "image_url": {"url": format!("data:{media_type};base64,{data}")}})
}

fn convert_message(m: &Message, out: &mut Vec<Value>) {
    match m.role {
        Role::Assistant => {
            let text: String = m
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let calls: Vec<Value> = m
                .content
                .iter()
                .filter_map(|b| match b {
                    ContentBlock::ToolUse { id, name, input } => Some(json!({
                        "id": id, "type": "function",
                        "function": {"name": name, "arguments": input.to_string()},
                    })),
                    _ => None,
                })
                .collect();
            let mut msg = Map::new();
            msg.insert("role".into(), json!("assistant"));
            msg.insert("content".into(), if text.is_empty() && !calls.is_empty() { Value::Null } else { json!(text) });
            if !calls.is_empty() {
                msg.insert("tool_calls".into(), Value::Array(calls));
            }
            out.push(Value::Object(msg));
        }
        Role::User => {
            // Tool results are messages of their own and must come first,
            // right after the assistant message that called the tools.
            let mut parts = Vec::new();
            let mut images_from_tools = Vec::new();
            for b in &m.content {
                match b {
                    ContentBlock::ToolResult { tool_use_id, content, is_error, attachments } => {
                        let content = if *is_error { format!("Error: {content}") } else { content.clone() };
                        out.push(json!({"role": "tool", "tool_call_id": tool_use_id, "content": content}));
                        for a in attachments.iter().filter(|a| !a.is_pdf()) {
                            images_from_tools.push(image_part(&a.media_type, &a.data));
                        }
                    }
                    ContentBlock::Text { text } => parts.push(json!({"type": "text", "text": text})),
                    ContentBlock::Image { source } => parts.push(image_part(&source.media_type, &source.data)),
                    ContentBlock::Document { .. } => {
                        parts.push(json!({"type": "text", "text": "[a PDF was attached, but this API can't take PDFs]"}));
                    }
                    _ => {}
                }
            }
            if !images_from_tools.is_empty() {
                // Tool messages can't hold images here: pass them as a user turn.
                let mut v = vec![json!({"type": "text", "text": "[images returned by the tool calls above]"})];
                v.extend(images_from_tools);
                parts.splice(0..0, v);
            }
            match parts.as_slice() {
                [] => {}
                [only] if only["type"] == "text" => out.push(json!({"role": "user", "content": only["text"]})),
                _ => out.push(json!({"role": "user", "content": parts})),
            }
        }
    }
}

// ---- response --------------------------------------------------------------

#[derive(Default)]
struct PartialCall {
    id: String,
    name: String,
    arguments: String,
}

#[derive(Default)]
struct Accumulator {
    text: String,
    reasoning: String,
    calls: BTreeMap<u64, PartialCall>,
    finish: Option<String>,
    usage: Usage,
}

impl Accumulator {
    fn apply(&mut self, data: &str, on_delta: DeltaSink<'_>) -> Result<(), LlmError> {
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            return Ok(());
        }
        let v: Value = serde_json::from_str(data).map_err(|e| LlmError::Decode { what: "stream chunk", source: e })?;
        if let Some(err) = v.get("error") {
            return Err(LlmError::StreamApi {
                kind: err.get("type").or_else(|| err.get("code")).map_or_else(|| "error".to_owned(), |k| k.as_str().map_or_else(|| k.to_string(), str::to_owned)),
                message: err.get("message").and_then(Value::as_str).unwrap_or("unknown error").to_owned(),
            });
        }
        if let Some(u) = v.get("usage").filter(|u| u.is_object()) {
            let n = |k: &str| u.get(k).and_then(Value::as_u64).unwrap_or(0);
            let cached = u.pointer("/prompt_tokens_details/cached_tokens").and_then(Value::as_u64).unwrap_or(0);
            self.usage = Usage {
                input_tokens: n("prompt_tokens").saturating_sub(cached),
                output_tokens: n("completion_tokens"),
                cache_read_input_tokens: cached,
                cache_creation_input_tokens: 0,
            };
        }
        let Some(choice) = v.get("choices").and_then(|c| c.get(0)) else { return Ok(()) };
        if let Some(reason) = choice.get("finish_reason").and_then(Value::as_str) {
            self.finish = Some(reason.to_owned());
        }
        let Some(delta) = choice.get("delta") else { return Ok(()) };
        if let Some(t) = delta.get("content").and_then(Value::as_str).filter(|t| !t.is_empty()) {
            on_delta(StreamDelta::Text(t));
            self.text.push_str(t);
        }
        for key in ["reasoning_content", "reasoning"] {
            if let Some(t) = delta.get(key).and_then(Value::as_str).filter(|t| !t.is_empty()) {
                on_delta(StreamDelta::Thinking(t));
                self.reasoning.push_str(t);
                break;
            }
        }
        for tc in delta.get("tool_calls").and_then(Value::as_array).map(Vec::as_slice).unwrap_or_default() {
            let index = tc.get("index").and_then(Value::as_u64).unwrap_or(self.calls.len() as u64);
            let call = self.calls.entry(index).or_default();
            if let Some(id) = tc.get("id").and_then(Value::as_str).filter(|s| !s.is_empty()) {
                call.id = id.to_owned();
            }
            let f = tc.get("function");
            if let Some(name) = f.and_then(|f| f.get("name")).and_then(Value::as_str).filter(|s| !s.is_empty()) {
                call.name.push_str(name);
            }
            let args = f.and_then(|f| f.get("arguments")).and_then(Value::as_str).unwrap_or("");
            call.arguments.push_str(args);
            if !call.name.is_empty() {
                let id = if call.id.is_empty() { format!("call_{index}") } else { call.id.clone() };
                on_delta(StreamDelta::ToolInput { id: &id, name: &call.name, json: args });
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<ModelResponse, LlmError> {
        let truncated = self.finish.as_deref() == Some("length");
        let mut content = Vec::new();
        if !self.reasoning.is_empty() {
            content.push(ContentBlock::Thinking { thinking: self.reasoning, signature: String::new() });
        }
        if !self.text.is_empty() {
            content.push(ContentBlock::Text { text: self.text });
        }
        let mut has_calls = false;
        for (index, call) in self.calls {
            if call.name.is_empty() {
                continue;
            }
            let args = call.arguments.trim();
            let input = if args.is_empty() {
                Ok(json!({}))
            } else {
                serde_json::from_str::<Value>(args)
            };
            match input {
                Ok(input) => {
                    let id = if call.id.is_empty() { format!("call_{index}") } else { call.id };
                    content.push(ContentBlock::ToolUse { id, name: call.name, input });
                    has_calls = true;
                }
                // Cut off by the token limit mid-call: drop it, the agent asks to continue.
                Err(_) if truncated => warn!(tool = %call.name, "dropping a tool call cut off by max_tokens"),
                Err(e) => {
                    return Err(LlmError::StreamApi {
                        kind: "invalid_tool_call".into(),
                        message: format!("the model sent arguments for `{}` that are not valid JSON: {e}", call.name),
                    });
                }
            }
        }
        let stop_reason = match self.finish.as_deref() {
            _ if has_calls => StopReason::ToolUse,
            Some("length") => StopReason::MaxTokens,
            Some("content_filter") => StopReason::Refusal,
            Some(_) => StopReason::EndTurn,
            None if content.is_empty() => return Err(LlmError::StreamIncomplete),
            None => StopReason::EndTurn,
        };
        Ok(ModelResponse { content, stop_reason, usage: self.usage })
    }
}

#[async_trait]
impl ModelClient for OpenAiClient {
    #[instrument(skip_all, fields(model = request.model, messages = request.messages.len()))]
    async fn send(&self, request: &ModelRequest<'_>, on_delta: DeltaSink<'_>) -> Result<ModelResponse, LlmError> {
        let body = request_body(request);
        let started = Instant::now();
        let resp = self.open_stream(&body).await?;
        let request_id = header_str(&resp, "x-request-id");
        debug!(request_id = request_id.as_deref(), "stream opened");

        let mut stream = resp.bytes_stream();
        let mut parser = SseParser::default();
        let mut acc = Accumulator::default();
        while let Some(chunk) = tokio::time::timeout(STREAM_IDLE_TIMEOUT, stream.next())
            .await
            .map_err(|_| LlmError::StreamTimeout { secs: STREAM_IDLE_TIMEOUT.as_secs() })?
        {
            let chunk = chunk.map_err(|source| LlmError::Network { url: self.endpoint(), source })?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Attachment, MediaSource, ToolSpec};
    use std::sync::Mutex;

    #[test]
    fn converts_history_to_chat_messages() {
        let messages = vec![
            Message::user_text("fix it"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking { thinking: "hmm".into(), signature: String::new() },
                    ContentBlock::Text { text: "Reading.".into() },
                    ContentBlock::ToolUse { id: "c1".into(), name: "read_file".into(), input: json!({"path": "a.rs"}) },
                    ContentBlock::ToolUse { id: "c2".into(), name: "grep".into(), input: json!({"pattern": "x"}) },
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::ToolResult { tool_use_id: "c1".into(), content: "fn a()".into(), is_error: false, attachments: vec![] },
                    ContentBlock::ToolResult {
                        tool_use_id: "c2".into(),
                        content: "bad regex".into(),
                        is_error: true,
                        attachments: vec![Attachment { media_type: "image/png".into(), data: "AAA=".into() }],
                    },
                ],
            },
            Message {
                role: Role::User,
                content: vec![
                    ContentBlock::Text { text: "see".into() },
                    ContentBlock::Image { source: MediaSource::base64("image/jpeg", "BBB=".into()) },
                ],
            },
        ];
        let tools = vec![ToolSpec { name: "read_file".into(), description: "Read".into(), input_schema: json!({"type": "object"}) }];
        let req = ModelRequest { model: "m", max_tokens: 100, system: "sys", messages: &messages, tools: &tools, thinking_budget: None };
        let body = request_body(&req);
        let m = body["messages"].as_array().unwrap();
        assert_eq!(m[0], json!({"role": "system", "content": "sys"}));
        assert_eq!(m[1], json!({"role": "user", "content": "fix it"}));
        assert_eq!(m[2]["content"], "Reading.");
        assert_eq!(m[2]["tool_calls"][0]["function"], json!({"name": "read_file", "arguments": "{\"path\":\"a.rs\"}"}));
        assert_eq!(m[3], json!({"role": "tool", "tool_call_id": "c1", "content": "fn a()"}));
        assert_eq!(m[4], json!({"role": "tool", "tool_call_id": "c2", "content": "Error: bad regex"}));
        assert_eq!(m[5]["role"], "user");
        assert_eq!(m[5]["content"][1]["image_url"]["url"], "data:image/png;base64,AAA=");
        assert_eq!(m[6]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,BBB=");
        assert_eq!(body["tools"][0]["function"]["parameters"], json!({"type": "object"}));
        assert!(!body.to_string().contains("hmm"), "reasoning is not sent back");
    }

    fn run(chunks: &[Value]) -> (Result<ModelResponse, LlmError>, Vec<String>) {
        let seen = Mutex::new(Vec::new());
        let sink = |d: StreamDelta<'_>| {
            let s = match d {
                StreamDelta::Text(t) => format!("text:{t}"),
                StreamDelta::Thinking(t) => format!("think:{t}"),
                StreamDelta::ToolInput { id, name, json } => format!("tool:{id}/{name}/{json}"),
            };
            seen.lock().unwrap().push(s);
        };
        let mut acc = Accumulator::default();
        for c in chunks {
            acc.apply(&c.to_string(), &sink).unwrap();
        }
        acc.apply("[DONE]", &sink).unwrap();
        (acc.finish(), seen.into_inner().unwrap())
    }

    #[test]
    fn rebuilds_text_reasoning_and_tool_calls_from_the_stream() {
        let (resp, seen) = run(&[
            json!({"choices": [{"index": 0, "delta": {"role": "assistant", "reasoning": "think "}}]}),
            json!({"choices": [{"index": 0, "delta": {"content": "Let me look."}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "call_a", "type": "function", "function": {"name": "read_file", "arguments": ""}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"path\":"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"a.rs\"}"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "tool_calls"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 100, "completion_tokens": 20, "prompt_tokens_details": {"cached_tokens": 60}}}),
        ]);
        let resp = resp.unwrap();
        assert_eq!(resp.stop_reason, StopReason::ToolUse);
        assert_eq!(resp.usage.input_tokens, 40);
        assert_eq!(resp.usage.cache_read_input_tokens, 60);
        assert!(matches!(&resp.content[0], ContentBlock::Thinking { thinking, .. } if thinking == "think "));
        assert!(matches!(&resp.content[1], ContentBlock::Text { text } if text == "Let me look."));
        assert!(matches!(&resp.content[2], ContentBlock::ToolUse { id, name, input }
            if id == "call_a" && name == "read_file" && input == &json!({"path": "a.rs"})));
        assert_eq!(seen[0], "think:think ");
        assert!(seen.contains(&"tool:call_a/read_file/\"a.rs\"}".to_owned()), "{seen:?}");
    }

    #[test]
    fn handles_length_errors_and_empty_streams() {
        let (resp, _) = run(&[
            json!({"choices": [{"index": 0, "delta": {"tool_calls": [{"index": 0, "id": "c", "function": {"name": "write_file", "arguments": "{\"path\": \"a"}}]}}]}),
            json!({"choices": [{"index": 0, "delta": {}, "finish_reason": "length"}]}),
        ]);
        let resp = resp.unwrap();
        assert_eq!(resp.stop_reason, StopReason::MaxTokens);
        assert!(resp.content.is_empty(), "the cut-off call is dropped");

        let (resp, _) = run(&[]);
        assert!(matches!(resp, Err(LlmError::StreamIncomplete)));

        let mut acc = Accumulator::default();
        let err = acc.apply(r#"{"error": {"message": "model not loaded", "type": "server_error"}}"#, &|_| {}).unwrap_err();
        assert!(err.to_string().contains("model not loaded"), "{err}");
    }
}
