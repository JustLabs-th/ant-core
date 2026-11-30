//! What the model client shares: reading an error response and backing off.

use std::time::{Duration, SystemTime};

use serde::Deserialize;

use crate::error::LlmError;

const MAX_RETRY_DELAY: Duration = Duration::from_secs(60);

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
    resp.headers().get(name).and_then(|v| v.to_str().ok()).map(str::to_owned)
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
    (LlmError::Api { status, kind, message, request_id }, retry_after)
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
