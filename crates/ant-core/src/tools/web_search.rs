use std::fmt;
use std::time::Duration;

use async_trait::async_trait;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::html::{decode_entities, to_text};
use super::{Tool, ToolContext, parse_input, read_http_body, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const BRAVE_ENDPOINT: &str = "https://api.search.brave.com/res/v1/web/search";
const BRAVE_HOST: &str = "api.search.brave.com";
const TIMEOUT: Duration = Duration::from_secs(20);
const DEFAULT_COUNT: u32 = 8;
const MAX_COUNT: u32 = 20;
const MAX_RESPONSE_BYTES: usize = 1024 * 1024;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// What to search for.
    query: String,
    /// Number of results, 1–20. Defaults to 8.
    #[serde(default)]
    count: Option<u32>,
}

/// Web search through the Brave Search API. Registered only when a key is
/// configured; the key is never shown by `Debug`.
#[derive(Clone)]
pub struct WebSearch {
    api_key: String,
    endpoint: String,
}

impl fmt::Debug for WebSearch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSearch").field("api_key", &"<redacted>").finish_non_exhaustive()
    }
}

impl WebSearch {
    pub fn brave(api_key: impl Into<String>) -> Self {
        Self { api_key: api_key.into(), endpoint: BRAVE_ENDPOINT.to_owned() }
    }

    #[cfg(test)]
    fn with_endpoint(mut self, url: String) -> Self {
        self.endpoint = url;
        self
    }
}

#[derive(Deserialize)]
struct BraveResponse {
    #[serde(default)]
    web: Option<BraveWeb>,
}

#[derive(Deserialize)]
struct BraveWeb {
    #[serde(default)]
    results: Vec<BraveResult>,
}

#[derive(Deserialize)]
struct BraveResult {
    #[serde(default)]
    title: String,
    url: String,
    #[serde(default)]
    description: String,
}

/// Brave marks matches with `<strong>`; turn snippets into plain text.
fn plain(s: &str) -> String {
    decode_entities(&to_text(s)).replace('\n', " ")
}

#[async_trait]
impl Tool for WebSearch {
    fn name(&self) -> &'static str {
        "web_search"
    }

    fn description(&self) -> &'static str {
        "Search the web. Returns titles, URLs and snippets; read a result with web_fetch. Use it \
         for current information, error messages, or docs you don't know the URL of."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, _input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        // The query leaves the machine, so the search host is confirmed
        // like any other web request.
        vec![Operation::Fetch(BRAVE_HOST.to_owned())]
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        truncate_chars(str_field(input, "query"), 200).to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let query = input.query.trim();
        if query.is_empty() {
            return Err(ToolError::InvalidInput { tool: "web_search", message: "query is empty".into() });
        }
        let count = input.count.unwrap_or(DEFAULT_COUNT).clamp(1, MAX_COUNT);
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| ToolError::Failed(format!("could not set up the HTTP client: {e}")))?;
        let resp = client
            .get(&self.endpoint)
            .query(&[("q", query), ("count", &count.to_string())])
            .header("Accept", "application/json")
            .header("X-Subscription-Token", &self.api_key)
            .send()
            .await
            .map_err(|e| ToolError::Failed(format!("search request failed: {}", crate::error::error_chain(&e))))?;
        let status = resp.status();
        if !status.is_success() {
            let hint = match status.as_u16() {
                401 | 403 => " (check web_search.api_key in ~/.ant/settings.json)",
                429 => " (rate limited; wait a little or search less often)",
                _ => "",
            };
            return Err(ToolError::Failed(format!("search failed with HTTP {status}{hint}")));
        }
        let (bytes, truncated) = read_http_body(resp, MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| ToolError::Failed(format!("could not read the search results: {e}")))?;
        if truncated {
            return Err(ToolError::Failed("search response exceeded the 1 MiB limit".to_owned()));
        }
        let body: BraveResponse = serde_json::from_slice(&bytes)
            .map_err(|e| ToolError::Failed(format!("could not read the search results: {e}")))?;
        let results = body.web.map(|w| w.results).unwrap_or_default();
        if results.is_empty() {
            return Ok(format!("No results for \"{query}\"."));
        }
        let mut out = format!("Results for \"{query}\":\n");
        for (i, r) in results.iter().take(count as usize).enumerate() {
            out.push_str(&format!("\n{}. {}\n   {}\n", i + 1, plain(&r.title), r.url));
            let snippet = plain(&r.description);
            if !snippet.is_empty() {
                out.push_str(&format!("   {snippet}\n"));
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn serve(status: &'static str, body: impl AsRef<str> + Send + 'static) -> (String, tokio::task::JoinHandle<String>) {
        let body = body.as_ref().to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let handle = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            sock.write_all(response.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (format!("http://{addr}/search"), handle)
    }

    #[tokio::test]
    async fn formats_results_and_sends_the_key_as_a_header() {
        let (url, req) = serve(
            "200 OK",
            r#"{"web":{"results":[{"title":"Serde &amp; you","url":"https://serde.rs","description":"A <strong>framework</strong> for serializing"}]}}"#,
        )
        .await;
        let tool = WebSearch::brave("test-key").with_endpoint(url);
        let out = tool.call(json!({"query": "rust serde", "count": 3}), &ToolContext::new(".")).await.unwrap();
        assert!(out.contains("1. Serde & you\n   https://serde.rs\n   A framework for serializing"), "{out}");
        let request = req.await.unwrap().to_ascii_lowercase();
        assert!(request.contains("x-subscription-token: test-key"));
        assert!(request.contains("q=rust+serde") && request.contains("count=3"), "{request}");
        assert!(!format!("{tool:?}").contains("test-key"));
    }

    #[tokio::test]
    async fn returns_only_the_requested_results() {
        let (url, request) = serve("200 OK",
            r#"{"web":{"results":[{"title":"first","url":"https://one.test"},{"title":"second","url":"https://two.test"}]}}"#
        ).await;
        let out = WebSearch::brave("test").with_endpoint(url)
            .call(json!({"query": "docs", "count": 1}), &ToolContext::new(".")).await.unwrap();
        assert!(out.contains("https://one.test") && !out.contains("https://two.test"));
        request.await.unwrap();
    }

    #[tokio::test]
    async fn rejects_an_oversized_response_before_parsing() {
        let body = format!(r#"{{"padding":"{}"}}"#, "x".repeat(MAX_RESPONSE_BYTES));
        let (url, request) = serve("200 OK", body).await;
        let err = WebSearch::brave("test").with_endpoint(url)
            .call(json!({"query": "docs"}), &ToolContext::new(".")).await.unwrap_err();
        assert!(err.to_string().contains("exceeded the 1 MiB limit"), "{err}");
        request.await.unwrap();
    }

    #[tokio::test]
    async fn explains_auth_failures() {
        let (url, _req) = serve("401 Unauthorized", "{}").await;
        let err = WebSearch::brave("bad").with_endpoint(url).call(json!({"query": "x"}), &ToolContext::new(".")).await.unwrap_err();
        assert!(format!("{err:?}").contains("web_search.api_key"), "{err:?}");
    }
}
