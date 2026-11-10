//! Model clients.

mod anthropic;
pub mod mock;
mod sse;

use async_trait::async_trait;

pub use anthropic::AnthropicClient;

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
}

/// Callback receiving streamed text as it arrives.
pub type TextSink<'a> = &'a (dyn Fn(&str) + Send + Sync);

/// A model backend. Implementations stream text through `on_text` and return
/// the complete response once the stream ends.
#[async_trait]
pub trait ModelClient: Send + Sync {
    async fn send(
        &self,
        request: &ModelRequest<'_>,
        on_text: TextSink<'_>,
    ) -> Result<ModelResponse, LlmError>;
}
