//! Error types for ant-core.
//!
//! Design rules:
//! - Each layer has its own error enum (`LlmError`, `ToolError`, `AgentError`).
//! - `Display` describes *this* layer only; the underlying cause is exposed via
//!   `source()` so callers can print the full chain without duplicated text.
//! - User-facing advice lives in `hint()`, separate from the message itself.
//! - The library never logs an error it returns; the caller that handles the
//!   error decides whether to log it.

use std::error::Error as StdError;
use std::path::{Path, PathBuf};

use thiserror::Error;

/// Errors from talking to the model API.
#[derive(Debug, Error)]
pub enum LlmError {
    #[error("no API key found (not in settings.json `api.api_key`, the system credential store, nor ANTHROPIC_API_KEY)")]
    MissingApiKey,

    #[error("`api.provider` is `openai` but no `api.base_url` is set")]
    MissingBaseUrl,

    #[error("failed to build the HTTP client")]
    HttpClient(#[source] reqwest::Error),

    #[error("could not reach {url}")]
    Network {
        url: String,
        #[source]
        source: reqwest::Error,
    },

    #[error("API returned HTTP {status} ({kind}): {message}")]
    Api {
        status: u16,
        kind: String,
        message: String,
        request_id: Option<String>,
    },

    #[error("API reported an error mid-stream ({kind}): {message}")]
    StreamApi { kind: String, message: String },

    #[error("API stream sent nothing for {secs}s")]
    StreamTimeout { secs: u64 },

    #[error("API stream ended before the message was complete")]
    StreamIncomplete,

    #[error("could not build the API request")]
    EncodeRequest(#[source] serde_json::Error),

    #[error("could not decode {what} from the API response")]
    Decode {
        what: &'static str,
        #[source]
        source: serde_json::Error,
    },
}

impl LlmError {
    /// Whether retrying the same request may succeed.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Network { .. } | Self::StreamTimeout { .. } => true,
            Self::Api { status, .. } => matches!(status, 408 | 409 | 429 | 500..=599),
            Self::StreamApi { kind, .. } => kind == "overloaded_error" || kind == "api_error",
            _ => false,
        }
    }

    /// The `request-id` the API assigned, useful when reporting problems.
    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Api { request_id, .. } => request_id.as_deref(),
            _ => None,
        }
    }

    /// A short, actionable suggestion for the user.
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::MissingBaseUrl => Some(
                "set the API root in ~/.ant/settings.json, e.g. \"base_url\": \"http://localhost:11434/v1\"",
            ),
            Self::MissingApiKey => Some(
                "add {\"api\": {\"api_key\": \"sk-ant-...\"}} to ~/.ant/settings.json, or set ANTHROPIC_API_KEY in your shell",
            ),
            Self::Api { status: 400, .. } => {
                Some("the request was malformed; check the log file for the full request context")
            }
            Self::Api { status: 401, .. } => {
                Some("the API key was rejected; check ANTHROPIC_API_KEY is correct and not revoked")
            }
            Self::Api { status: 403, .. } => {
                Some("this key has no access to the model or resource; check --model")
            }
            Self::Api { status: 404, .. } => {
                Some("check the model name (--model) and ANTHROPIC_BASE_URL")
            }
            Self::Api { status: 413, .. } => {
                Some("the conversation is too large; start fresh with /clear")
            }
            Self::Api { status: 429, .. } => Some("rate limited; wait a moment and try again"),
            Self::Api { status: 529, .. } => Some("the API is overloaded; try again shortly"),
            Self::StreamApi { kind, .. } if kind == "overloaded_error" => {
                Some("the API is overloaded; try again shortly")
            }
            Self::Network { .. } => {
                Some("check your internet connection, proxy settings, or ANTHROPIC_BASE_URL")
            }
            Self::StreamTimeout { .. } | Self::StreamIncomplete => {
                Some("the connection dropped; try the request again")
            }
            Self::Decode { .. } => Some(
                "the model output could not be parsed (often a truncated tool call); try again or raise --max-tokens",
            ),
            _ => None,
        }
    }
}

/// Errors from running a tool. These are sent back to the model as an
/// `is_error` tool result so it can correct itself; they never abort the loop.
#[derive(Debug, Error)]
pub enum ToolError {
    #[error("invalid input for tool `{tool}`: {message}")]
    InvalidInput { tool: &'static str, message: String },

    #[error("unknown tool `{0}`")]
    UnknownTool(String),

    #[error("failed to {action} `{}`", path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("command timed out after {secs}s and was killed")]
    Timeout { secs: u64 },

    #[error("{0}")]
    Failed(String),
}

impl ToolError {
    pub fn io(action: &'static str, path: &Path, source: std::io::Error) -> Self {
        Self::Io {
            action,
            path: path.to_path_buf(),
            source,
        }
    }

    /// Full message including causes, for sending to the model.
    pub fn render(&self) -> String {
        error_chain(self)
    }
}

/// Errors that end an agent turn.
#[derive(Debug, Error)]
pub enum AgentError {
    #[error(transparent)]
    Llm(#[from] LlmError),

    #[error("stopped after {limit} steps without finishing")]
    MaxStepsExceeded { limit: usize },

    #[error("the turn was cancelled")]
    Cancelled,

    #[error("stopped because `{tool}` failed {attempts} times in a row with the same input")]
    RepeatedToolFailure { tool: String, attempts: usize },
}

impl AgentError {
    pub fn hint(&self) -> Option<&'static str> {
        match self {
            Self::Llm(e) => e.hint(),
            Self::MaxStepsExceeded { .. } => {
                Some("raise the limit with --max-steps, or split the task into smaller requests")
            }
            Self::RepeatedToolFailure { .. } => {
                Some("the model got stuck; rephrase the request or give it more specific guidance")
            }
            Self::Cancelled => None,
        }
    }

    pub fn request_id(&self) -> Option<&str> {
        match self {
            Self::Llm(e) => e.request_id(),
            Self::MaxStepsExceeded { .. } | Self::Cancelled | Self::RepeatedToolFailure { .. } => None,
        }
    }
}

/// Joins an error and all of its sources: `outer: middle: root`.
pub fn error_chain(err: &dyn StdError) -> String {
    let mut out = err.to_string();
    let mut source = err.source();
    while let Some(cause) = source {
        out.push_str(": ");
        out.push_str(&cause.to_string());
        source = cause.source();
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn io_error_renders_full_chain() {
        let err = ToolError::io(
            "read",
            Path::new("missing.txt"),
            std::io::Error::new(std::io::ErrorKind::NotFound, "no such file"),
        );
        assert_eq!(err.render(), "failed to read `missing.txt`: no such file");
    }

    #[test]
    fn retryable_statuses() {
        let api = |status| LlmError::Api {
            status,
            kind: String::new(),
            message: String::new(),
            request_id: None,
        };
        assert!(api(429).is_retryable());
        assert!(api(529).is_retryable());
        assert!(!api(400).is_retryable());
        assert!(!api(401).is_retryable());
    }
}
