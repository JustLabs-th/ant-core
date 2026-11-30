//! Model clients.
//!
//! ant-queen is the only backend, and it speaks the OpenAI chat-completions
//! protocol, so [`OpenAiClient`] is the one real client. [`company::client`]
//! wraps it with the signed-in person's access token.
//!
//! [`company::client`]: crate::company::client

mod http;
pub mod mock;
mod openai;
pub(crate) mod sse;

use async_trait::async_trait;

pub use openai::OpenAiClient;

use crate::error::LlmError;
use crate::types::{Message, ModelResponse, ToolSpec};

/// Everything needed for one model request.
#[derive(Debug, Clone, Copy)]
pub struct ModelRequest<'a> {
    pub model: &'a str,
    pub max_tokens: u32,
    pub system: &'a str,
    pub messages: &'a [Message],
    pub tools: &'a [ToolSpec],
    /// Tokens the model may spend reasoning before it answers; `None`
    /// leaves the provider's default.
    pub thinking_budget: Option<u32>,
}

/// A piece of streamed output.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamDelta<'a> {
    Text(&'a str),
    Thinking(&'a str),
    /// A piece of a tool call's JSON input as the model writes it. The
    /// first piece for a call may be empty (the call just started).
    ToolInput { id: &'a str, name: &'a str, json: &'a str },
}

/// Callback receiving streamed output as it arrives.
pub type DeltaSink<'a> = &'a (dyn Fn(StreamDelta<'_>) + Send + Sync);

/// A model backend. Implementations stream output through `on_delta` and
/// return the complete response once the stream ends.
#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn send(
        &self,
        request: &ModelRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ModelResponse, LlmError>;
}
