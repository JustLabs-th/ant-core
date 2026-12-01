use std::time::Duration;

use async_trait::async_trait;
use reqwest::Url;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

use super::html;
use super::{Tool, ToolContext, parse_input, read_http_body, schema_for, str_field, truncate_chars};
use crate::error::ToolError;
use crate::policy::Operation;

const TIMEOUT: Duration = Duration::from_secs(30);
/// Bytes downloaded at most; the rest of a huge page is ignored.
const MAX_BYTES: usize = 5 * 1024 * 1024;
const DEFAULT_CHARS: usize = 20_000;
const MAX_CHARS: usize = 28_000;

#[derive(Debug, Deserialize, JsonSchema)]
struct Input {
    /// Full http(s) URL.
    url: String,
    /// Skip this many characters of the converted text (to read further
    /// into a long page). Defaults to 0.
    #[serde(default)]
    start_char: usize,
    /// Characters to return, at most 28000. Defaults to 20000.
    #[serde(default)]
    max_chars: Option<usize>,
}

/// Downloads a web page and returns it as readable text.
#[derive(Debug, Default, Clone, Copy)]
pub struct WebFetch;

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::InvalidInput { tool: "web_fetch", message: message.into() }
}

fn parse_url(raw: &str) -> Result<Url, ToolError> {
    let url = Url::parse(raw.trim()).map_err(|e| invalid(format!("`{raw}` is not a valid URL: {e}")))?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(invalid(format!("only http and https URLs are supported, not `{}`", url.scheme())));
    }
    if url.host_str().is_none() {
        return Err(invalid("the URL has no host"));
    }
    Ok(url)
}

fn host_of(url: &Url) -> String {
    url.host_str().unwrap_or_default().to_ascii_lowercase()
}

#[async_trait]
impl Tool for WebFetch {
    fn name(&self) -> &'static str {
        "web_fetch"
    }

    fn description(&self) -> &'static str {
        "Download a web page (docs, an issue, an API reference) and return it as text, with \
         headings, lists, links and code blocks kept. HTML is converted; plain text and JSON are \
         returned as they are. Long pages are cut: use start_char to read further. Redirects to \
         another host are not followed; the result names the new URL so you can fetch it."
    }

    fn input_schema(&self) -> Value {
        schema_for::<Input>()
    }

    fn operations(&self, input: &Value, _ctx: &ToolContext) -> Vec<Operation> {
        match parse_url(str_field(input, "url")) {
            Ok(url) => vec![Operation::Fetch(host_of(&url))],
            Err(_) => Vec::new(), // call() reports the bad URL
        }
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        truncate_chars(str_field(input, "url"), 200).to_owned()
    }

    async fn call(&self, input: Value, _ctx: &ToolContext) -> Result<String, ToolError> {
        let input: Input = parse_input(self.name(), input)?;
        let url = parse_url(&input.url)?;
        let host = host_of(&url);

        // Permission was given for this host only, so don't follow a
        // redirect elsewhere.
        let same_host = host.clone();
        let client = reqwest::Client::builder()
            .timeout(TIMEOUT)
            .user_agent(concat!("ant-code/", env!("CARGO_PKG_VERSION")))
            .redirect(reqwest::redirect::Policy::custom(move |attempt| {
                let next = attempt.url().host_str().unwrap_or_default().to_ascii_lowercase();
                if next != same_host || attempt.previous().len() >= 5 {
                    attempt.stop()
                } else {
                    attempt.follow()
                }
            }))
            .build()
            .map_err(|e| ToolError::Failed(format!("could not set up the HTTP client: {e}")))?;

        let resp = client
            .get(url.clone())
            .header(reqwest::header::ACCEPT, "text/html,text/plain,application/json;q=0.9,*/*;q=0.5")
            .send()
            .await
            .map_err(|e| ToolError::Failed(format!("request to {url} failed: {}", crate::error::error_chain(&e))))?;

        let status = resp.status();
        let final_url = resp.url().clone();
        if status.is_redirection() {
            let to = resp
                .headers()
                .get(reqwest::header::LOCATION)
                .and_then(|v| v.to_str().ok())
                .and_then(|l| final_url.join(l).ok())
                .map_or_else(|| "an unknown location".to_owned(), |u| u.to_string());
            return Ok(format!("{url} redirects to {to}. Fetch that URL if you need it."));
        }
        let content_type = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();

        let (bytes, truncated_download) = read_http_body(resp, MAX_BYTES)
            .await
            .map_err(|e| ToolError::Failed(format!("download from {url} failed: {e}")))?;

        let is_html = content_type.contains("html")
            || (content_type.is_empty() && bytes.iter().take(512).any(|&b| b == b'<'));
        let is_text = is_html
            || content_type.starts_with("text/")
            || content_type.contains("json")
            || content_type.contains("xml")
            || content_type.contains("javascript");
        if !is_text {
            return Err(ToolError::Failed(format!(
                "{url} returned `{content_type}`, which is not text; web_fetch only reads pages"
            )));
        }
        let raw = String::from_utf8_lossy(&bytes);
        let (title, text) = if is_html {
            (html::title(&raw), html::to_text(&raw))
        } else {
            (None, raw.into_owned())
        };

        let total = text.chars().count();
        let want = input.max_chars.unwrap_or(DEFAULT_CHARS).clamp(1, MAX_CHARS);
        let part: String = text.chars().skip(input.start_char).take(want).collect();
        let end = input.start_char + part.chars().count();

        let mut out = format!("URL: {final_url}\nStatus: {status}\n");
        if let Some(t) = title {
            out.push_str(&format!("Title: {t}\n"));
        }
        if truncated_download {
            out.push_str("(only the first 5 MB were downloaded)\n");
        }
        if input.start_char >= total && total > 0 {
            out.push_str(&format!("\n(start_char {} is past the end; the text has {total} characters)\n", input.start_char));
        } else {
            out.push('\n');
            out.push_str(if part.trim().is_empty() { "(the page has no readable text)" } else { &part });
            if end < total {
                out.push_str(&format!(
                    "\n\n[showing characters {}..{end} of {total}; call again with start_char: {end} for more]",
                    input.start_char
                ));
            }
        }
        if !status.is_success() {
            return Err(ToolError::Failed(out));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn urls_are_checked_and_hosts_become_operations() {
        let ctx = ToolContext::new(".");
        let ops = WebFetch.operations(&json!({"url": "https://Docs.rs/serde/latest"}), &ctx);
        assert_eq!(ops, vec![Operation::Fetch("docs.rs".into())]);
        assert!(WebFetch.operations(&json!({"url": "file:///etc/passwd"}), &ctx).is_empty());
        assert!(parse_url("file:///etc/passwd").is_err());
        assert!(parse_url("not a url").is_err());
    }

    /// A tiny one-shot HTTP server on localhost.
    async fn serve(response: impl AsRef<[u8]> + Send + 'static) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut sock, _)) = listener.accept().await {
                let mut buf = [0u8; 2048];
                let _ = sock.read(&mut buf).await;
                let _ = sock.write_all(response.as_ref()).await;
            }
        });
        format!("http://{addr}/page")
    }

    #[tokio::test]
    async fn fetches_and_converts_html() {
        let url = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
             <html><head><title>T</title></head><body><h2>Hello</h2><p>world</p></body></html>",
        )
        .await;
        let out = WebFetch.call(json!({"url": url}), &ToolContext::new(".")).await.unwrap();
        assert!(out.contains("Title: T") && out.contains("## Hello") && out.contains("world"), "{out}");
    }

    #[tokio::test]
    async fn does_not_follow_redirects_to_other_hosts() {
        let url = serve(
            "HTTP/1.1 302 Found\r\nLocation: https://elsewhere.example/x\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await;
        let out = WebFetch.call(json!({"url": url}), &ToolContext::new(".")).await.unwrap();
        assert!(out.contains("redirects to https://elsewhere.example/x"), "{out}");
    }

    #[tokio::test]
    async fn an_out_of_range_offset_does_not_hide_http_failure() {
        let url = serve("HTTP/1.1 404 Not Found\r\nContent-Type: text/plain\r\nContent-Length: 7\r\n\r\nmissing").await;
        let err = WebFetch.call(json!({"url": url, "start_char": 100}), &ToolContext::new(".")).await.unwrap_err();
        let message = err.to_string();
        assert!(message.contains("404") && message.contains("past the end"), "{message}");
    }

    #[tokio::test]
    async fn only_bytes_beyond_the_download_cap_mark_it_truncated() {
        for (length, truncated) in [(MAX_BYTES, false), (MAX_BYTES + 1, true)] {
            let url = serve(format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: {length}\r\n\r\n{}",
                "x".repeat(length)
            )).await;
            let out = WebFetch.call(json!({"url": url, "max_chars": 1}), &ToolContext::new(".")).await.unwrap();
            assert_eq!(out.contains("only the first 5 MB"), truncated, "{out}");
        }
    }

    #[tokio::test]
    async fn pages_long_text() {
        let url = serve(
            "HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nConnection: close\r\n\r\n0123456789",
        )
        .await;
        let out = WebFetch
            .call(json!({"url": url, "start_char": 2, "max_chars": 3}), &ToolContext::new("."))
            .await
            .unwrap();
        assert!(out.contains("\n234\n") && out.contains("start_char: 5"), "{out}");
    }
}
