//! A scripted model client for tests and offline UI development.

use std::collections::VecDeque;
use std::sync::{Mutex, PoisonError};

use async_trait::async_trait;
use serde_json::Value;

use super::{DeltaSink, ModelClient, ModelRequest, StreamDelta};
use crate::error::LlmError;
use crate::types::{ContentBlock, Message, ModelResponse, StopReason, Usage};

/// Returns pre-recorded responses in order and records every request.
#[derive(Debug, Default)]
pub struct ScriptedClient {
    responses: Mutex<VecDeque<ModelResponse>>,
    requests: Mutex<Vec<Vec<Message>>>,
    /// The system prompt and tool names of every request, in the same order as `requests`.
    sent: Mutex<Vec<(String, Vec<String>)>>,
}

impl ScriptedClient {
    pub fn new(responses: impl IntoIterator<Item = ModelResponse>) -> Self {
        Self {
            responses: Mutex::new(responses.into_iter().collect()),
            requests: Mutex::default(),
            sent: Mutex::default(),
        }
    }

    /// The names of the tools every request carried.
    pub fn tool_names(&self) -> Vec<Vec<String>> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, t)| t.clone()).collect()
    }

    /// The system prompt of every request.
    pub fn systems(&self) -> Vec<String> {
        self.sent.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(s, _)| s.clone()).collect()
    }

    /// The `messages` of every request received so far.
    pub fn requests(&self) -> Vec<Vec<Message>> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

#[async_trait]
impl ModelClient for ScriptedClient {
    async fn send(
        &self,
        request: &ModelRequest<'_>,
        on_delta: DeltaSink<'_>,
    ) -> Result<ModelResponse, LlmError> {
        self.requests
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(request.messages.to_vec());
        self.sent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((request.system.to_owned(), request.tools.iter().map(|t| t.name.clone()).collect()));
        let response = self
            .responses
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .ok_or(LlmError::StreamIncomplete)?;
        for block in &response.content {
            if let ContentBlock::Text { text } = block {
                on_delta(StreamDelta::Text(text));
            }
        }
        Ok(response)
    }
}

/// A final text answer.
pub fn text_response(text: &str) -> ModelResponse {
    ModelResponse {
        content: vec![ContentBlock::Text { text: text.into() }],
        stop_reason: StopReason::EndTurn,
        usage: Usage::default(),
    }
}

/// A response asking to call one tool.
pub fn tool_response(id: &str, name: &str, input: Value) -> ModelResponse {
    ModelResponse {
        content: vec![ContentBlock::ToolUse {
            id: id.into(),
            name: name.into(),
            input,
        }],
        stop_reason: StopReason::ToolUse,
        usage: Usage::default(),
    }
}
