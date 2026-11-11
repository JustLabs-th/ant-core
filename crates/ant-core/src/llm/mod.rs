//! Model clients.

mod anthropic;
pub mod mock;
mod openai;
pub(crate) mod sse;

use async_trait::async_trait;

pub use anthropic::{AnthropicClient, CredentialSource, Credentials, resolve_credentials};
pub use openai::OpenAiClient;

use std::sync::Arc;

use crate::settings::{ApiProvider, ApiSettings, ProviderEntry, Settings};

/// Builds the client `api.provider` asks for. Credentials come from
/// settings or the shell as described in [`resolve_credentials`].
pub fn client_from_settings(api: &ApiSettings) -> Result<(Arc<dyn ModelClient>, Credentials), LlmError> {
    build_client(api, crate::keychain::stored_api_key(), |k| std::env::var(k).ok())
}

/// The client for a registered provider: its key from settings, else the
/// credential store under its id. The shell's variables are not used, so
/// one provider's key never goes to another.
pub fn provider_client(p: &ProviderEntry) -> Result<(Arc<dyn ModelClient>, Credentials), LlmError> {
    build_client(&p.api(), crate::keychain::stored_provider_key(&p.id), |_| None)
}

/// The client new sessions use, and the model they start with: the active
/// registered provider (see [`Settings::active_provider`]), else `api`.
pub fn default_client(s: &Settings) -> Result<DefaultClient, LlmError> {
    match s.active_provider() {
        Some(p) => {
            let (client, credentials) = provider_client(p)?;
            // The saved model if it belongs to this provider, else its first one.
            let model = s.model.clone().filter(|m| p.models.is_empty() || p.models.contains(m)).or_else(|| p.models.first().cloned());
            Ok(DefaultClient { client, credentials, model, provider_id: Some(p.id.clone()) })
        }
        None => {
            let (client, credentials) = client_from_settings(&s.api)?;
            Ok(DefaultClient { client, credentials, model: s.model.clone(), provider_id: None })
        }
    }
}

/// What [`default_client`] picked.
pub struct DefaultClient {
    pub client: Arc<dyn ModelClient>,
    pub credentials: Credentials,
    /// The model to start with; `None` leaves the caller's default.
    pub model: Option<String>,
    /// The registered provider, or `None` for the `api` section.
    pub provider_id: Option<String>,
}

fn build_client(
    api: &ApiSettings,
    stored: Option<String>,
    env: impl Fn(&str) -> Option<String>,
) -> Result<(Arc<dyn ModelClient>, Credentials), LlmError> {
    match api.provider {
        ApiProvider::Anthropic => {
            let (client, creds) = AnthropicClient::from_credentials(resolve_credentials(api, stored, env)?)?;
            Ok((Arc::new(client), creds))
        }
        ApiProvider::Openai => {
            let creds = match resolve_credentials(api, stored, env) {
                Ok(c) => c,
                // Local servers (Ollama, LM Studio) need no key: go without one.
                Err(LlmError::MissingApiKey) => {
                    let base = api.base_url.clone().filter(|u| !u.trim().is_empty()).ok_or(LlmError::MissingBaseUrl)?;
                    Credentials::keyless(base)
                }
                Err(e) => return Err(e),
            };
            let base = creds.base_url.clone().ok_or(LlmError::MissingBaseUrl)?;
            Ok((Arc::new(OpenAiClient::new(creds.api_key(), &base)?), creds))
        }
    }
}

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
