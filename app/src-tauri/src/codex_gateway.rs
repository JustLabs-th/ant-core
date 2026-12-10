use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use crate::company;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, HeaderName, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{any, get, post},
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, task::JoinHandle};

pub const PROVIDER: &str = "ant-queen";

/// How long a streamed answer may go without a byte. A model can think, or read a long prompt, for minutes before
/// it says anything. Codex owns this limit (`stream_idle_timeout_ms`) and gives up first; the bridge waits a little
/// longer, so it never cuts a stream Codex is still waiting for. Ten minutes is ant-queen's default request
/// timeout, which no answer outlasts.
const STREAM_IDLE: Duration = Duration::from_secs(600);
pub const LOCAL_KEY: &str = "ANT_CODEX_BRIDGE_KEY";

/// Headers a request carries to queen besides the bridge's own authorization: the body's type, and what the MCP
/// streamable HTTP transport needs to keep a session (`Mcp-Session-Id`) and resume a stream (`Last-Event-ID`).
const REQUEST_HEADERS: [HeaderName; 5] = [
    header::CONTENT_TYPE,
    header::ACCEPT,
    HeaderName::from_static("mcp-session-id"),
    HeaderName::from_static("mcp-protocol-version"),
    HeaderName::from_static("last-event-id"),
];

/// Headers queen's answer brings back to Codex.
const RESPONSE_HEADERS: [HeaderName; 4] = [
    header::CONTENT_TYPE,
    header::RETRY_AFTER,
    HeaderName::from_static("x-request-id"),
    HeaderName::from_static("mcp-session-id"),
];

pub struct CompanyGateway {
    pub url: String,
    pub key: String,
    task: JoinHandle<()>,
    active: Arc<AtomicBool>,
}

impl Drop for CompanyGateway {
    fn drop(&mut self) {
        self.active.store(false, Ordering::Release);
        self.task.abort();
    }
}

struct Gateway {
    home: PathBuf,
    config: company::Config,
    key: String,
    client: reqwest::Client,
    active: Arc<AtomicBool>,
}

impl CompanyGateway {
    pub async fn start(home: PathBuf) -> Result<Self, String> {
        company::discover().await?;
        let config = company::Config::load()?;
        company::access_token(&home).await?;
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .await
            .map_err(|error| error.to_string())?;
        let address = listener.local_addr().map_err(|error| error.to_string())?;
        let key = uuid::Uuid::new_v4().to_string();
        let active = Arc::new(AtomicBool::new(true));
        let state = Arc::new(Gateway {
            active: active.clone(),
            home,
            config,
            key: format!("Bearer {key}"),
            client: reqwest::Client::builder()
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(STREAM_IDLE + Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| error.to_string())?,
        });
        let router = Router::new()
            .route("/v1/models", get(models))
            // Codex compacts a long conversation with an ordinary /responses request for this provider (tried with
            // Codex 0.175: no /responses/compact call), so there is no compaction route to offer.
            .route("/v1/responses", post(responses))
            // The company's connectors, as ant-queen offers them to this person (MCP streamable HTTP).
            .route("/v1/mcp", any(mcp))
            .layer(DefaultBodyLimit::max(16 * 1024 * 1024))
            .with_state(state);
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });
        Ok(Self {
            url: format!("http://{address}/v1"),
            key,
            task,
            active,
        })
    }

    /// The Codex settings that send its model requests and its company connectors through this bridge. Codex sends
    /// the bridge key from `LOCAL_KEY`; the bridge swaps it for a fresh company token on each request, so a session
    /// outlives the token it started with.
    pub fn codex_overrides(&self) -> Vec<(String, Value)> {
        let provider = |key: &str| format!("model_providers.{PROVIDER}.{key}");
        let connectors = |key: &str| format!("mcp_servers.{}.{key}", company::MCP_SERVER);
        vec![
            ("model_provider".to_owned(), json!(PROVIDER)),
            ("shell_environment_policy.exclude".to_owned(), json!([LOCAL_KEY])),
            (provider("name"), json!("Ant Queen")),
            (provider("base_url"), json!(self.url)),
            (provider("env_key"), json!(LOCAL_KEY)),
            (provider("wire_api"), json!("responses")),
            (provider("supports_websockets"), json!(false)),
            (provider("stream_idle_timeout_ms"), json!(STREAM_IDLE.as_millis())),
            (connectors("url"), json!(format!("{}/mcp", self.url))),
            (connectors("bearer_token_env_var"), json!(LOCAL_KEY)),
        ]
    }
}

async fn models(State(state): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    state.forward(Method::GET, &headers, "models", Bytes::new()).await
}

async fn responses(State(state): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    state.forward(Method::POST, &headers, "responses", body).await
}

async fn mcp(State(state): State<Arc<Gateway>>, method: Method, headers: HeaderMap, body: Bytes) -> Response {
    state.forward(method, &headers, "mcp", body).await
}

impl Gateway {
    async fn forward(&self, method: Method, headers: &HeaderMap, route: &str, body: Bytes) -> Response {
        if !self.active.load(Ordering::Acquire)
            || headers.contains_key(header::ORIGIN)
            || headers
                .get(header::AUTHORIZATION)
                .and_then(|value| value.to_str().ok())
                != Some(self.key.as_str())
        {
            return failure(
                StatusCode::UNAUTHORIZED,
                "The Codex connection is no longer authorized.",
            );
        }
        if company::current(&self.home).is_none() {
            return failure(
                StatusCode::UNAUTHORIZED,
                "Sign in with your company account to use Codex.",
            );
        }
        let token = match company::access_token(&self.home).await {
            Ok(token) => token,
            Err(message) => return failure(StatusCode::UNAUTHORIZED, &message),
        };
        let url = format!("{}/{route}", self.config.gateway.trim_end_matches('/'));
        let mut request = self.client.request(method, url).bearer_auth(token).body(body);
        for name in REQUEST_HEADERS {
            if let Some(value) = headers.get(&name) {
                request = request.header(name, value);
            }
        }
        let upstream = match request.send().await {
            Ok(response) => response,
            Err(_) => return failure(StatusCode::BAD_GATEWAY, "Could not reach Ant Queen."),
        };
        let status = upstream.status();
        let forwarded = RESPONSE_HEADERS
            .into_iter()
            .filter_map(|name| upstream.headers().get(&name).cloned().map(|value| (name, value)))
            .collect::<HeaderMap>();
        let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
        *response.status_mut() = status;
        *response.headers_mut() = forwarded;
        response
    }
}

fn failure(status: StatusCode, message: &str) -> Response {
    (
        status,
        axum::Json(json!({"error": {"type": "ant_company_gateway", "message": message}})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Json;
    use std::collections::HashMap;

    #[tokio::test]
    async fn forwards_sso_and_refreshes_on_the_same_codex_connection() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let gateway = format!("{base}/v1");
        company::set_defaults(company::Defaults {
            gateway: Some(Box::leak(gateway.into_boxed_str())),
            ..Default::default()
        });
        company::use_token_store(Arc::new(company::MemoryTokenStore::default()));
        let discovery = json!({
            "issuer": base, "client_id": "ant-code",
            "device_authorization_endpoint": format!("{base}/auth/device"),
            "token_endpoint": format!("{base}/auth/token"),
            "revocation_endpoint": format!("{base}/auth/revoke"),
        });
        let device = json!({
            "device_code": "fixture", "user_code": "FIXTURE",
            "verification_uri": format!("{base}/verify"), "interval": 1,
        });
        let fixture = Router::new()
            .route("/v1/discovery", get(move || async move { Json(discovery) }))
            .route("/auth/device", post(move || async move { Json(device) }))
            .route("/auth/token", post(|body: Bytes| async move {
                    let form: HashMap<_, _> = url::form_urlencoded::parse(&body).into_owned().collect();
                if form.get("grant_type").is_some_and(|grant| grant == "refresh_token") {
                    assert_eq!(form["refresh_token"], "fixture-refresh");
                    Json(json!({"access_token":"fixture-new", "refresh_token":"fixture-rotated", "expires_in":3600}))
                } else {
                    Json(json!({"access_token":"fixture-old", "refresh_token":"fixture-refresh", "expires_in":62, "claims":{"sub":"fixture-user"}}))
                }
            }))
            .route("/auth/revoke", post(|| async { StatusCode::OK }))
            // Answers with what reached it, and a session id as an MCP server does.
            .route("/v1/mcp", any(|method: Method, headers: HeaderMap, body: Bytes| async move {
                let said = |name: &str| headers.get(name).and_then(|v| v.to_str().ok()).unwrap_or("").to_owned();
                let seen = json!({
                    "method": method.as_str(), "auth": said("authorization"), "session": said("mcp-session-id"),
                    "accept": said("accept"), "body": String::from_utf8_lossy(&body),
                });
                ([(header::CONTENT_TYPE, "application/json"), (HeaderName::from_static("mcp-session-id"), "fixture-session")], seen.to_string())
            }))
            .route("/v1/models", get(|| async { Json(json!({"data":[{"id":"fixture-model"}]})) }))
            .route("/v1/client-config", get(|| async {
                Json(json!({"codex": {
                    "version": 1, "sandbox": "workspace-write", "approvals": "on-request",
                    "writable_roots": [], "network": {"enabled": false},
                    "commands": {"enabled": true, "rules": []},
                    "web_search": "disabled", "instructions": ""
                }}))
            }))
            .route("/v1/responses", post(|headers: HeaderMap, Json(body): Json<serde_json::Value>| async move {
                if body["model"] == "blocked" {
                    return (StatusCode::FORBIDDEN, "model denied").into_response();
                }
                if body["model"] == "limited" {
                    return (StatusCode::TOO_MANY_REQUESTS, [(header::RETRY_AFTER, "7")], "quota").into_response();
                }
                ([(header::CONTENT_TYPE, "text/event-stream")], format!("data: {}\n\n", headers[header::AUTHORIZATION].to_str().unwrap())).into_response()
            }));
        let server = tokio::spawn(async move {
            let _ = axum::serve(listener, fixture).await;
        });
        let home = tempfile::tempdir().unwrap();
        company::start_sign_in().await.unwrap();
        company::finish_sign_in(home.path()).await.unwrap();
        let bridge = CompanyGateway::start(home.path().to_path_buf())
            .await
            .unwrap();
        let (models, config) = company::refresh_catalog(home.path()).await.unwrap();
        assert_eq!(models, ["fixture-model"]);
        let policy = config.policy().unwrap();
        let mut thread = json!({});
        policy.apply("thread/start", &mut thread).unwrap();
        assert_eq!(thread["sandbox"], "workspace-write");
        assert_eq!(thread["approvalPolicy"], "on-request");
        let client = reqwest::Client::new();
        let ask = |model: &str| {
            client
                .post(format!("{}/responses", bridge.url))
                .bearer_auth(&bridge.key)
                .json(&json!({"model":model}))
        };
        let denied = client
            .post(format!("{}/responses", bridge.url))
            .bearer_auth("wrong")
            .send()
            .await
            .unwrap();
        assert_eq!(denied.status(), StatusCode::UNAUTHORIZED);
        let before = ask("fixture-model").send().await.unwrap();
        assert_eq!(before.headers()[header::CONTENT_TYPE], "text/event-stream");
        assert_eq!(before.text().await.unwrap(), "data: Bearer fixture-old\n\n");
        tokio::time::sleep(Duration::from_millis(2200)).await;
        let (one, two) = tokio::join!(ask("fixture-model").send(), ask("fixture-model").send());
        for response in [one, two] {
            assert_eq!(
                response.unwrap().text().await.unwrap(),
                "data: Bearer fixture-new\n\n"
            );
        }
        assert_eq!(
            ask("blocked").send().await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
        let limited = ask("limited").send().await.unwrap();
        assert_eq!(limited.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(limited.headers()[header::RETRY_AFTER], "7");
        // The company's connectors: MCP requests reach queen with the person's token and keep their session.
        let mcp = format!("{}/mcp", bridge.url);
        let call = client
            .post(&mcp)
            .bearer_auth(&bridge.key)
            .header(header::ACCEPT, "application/json, text/event-stream")
            .header("mcp-session-id", "fixture-session")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)
            .send()
            .await
            .unwrap();
        assert_eq!(call.headers()["mcp-session-id"], "fixture-session");
        let seen: Value = call.json().await.unwrap();
        assert_eq!(seen["method"], "POST");
        assert_eq!(seen["auth"], "Bearer fixture-new", "the company token, never the bridge key");
        assert_eq!(seen["session"], "fixture-session");
        assert_eq!(seen["accept"], "application/json, text/event-stream");
        assert_eq!(seen["body"], r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#);
        for method in [Method::GET, Method::DELETE] {
            let seen: Value = client.request(method.clone(), &mcp).bearer_auth(&bridge.key).send().await.unwrap().json().await.unwrap();
            assert_eq!(seen["method"], method.as_str());
        }
        let config = bridge.codex_overrides();
        let set = |key: &str| config.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone());
        assert_eq!(set("mcp_servers.ant-queen.url"), Some(json!(mcp)));
        assert_eq!(set("mcp_servers.ant-queen.bearer_token_env_var"), Some(json!(LOCAL_KEY)));
        // Codex, not the bridge, decides when a silent stream has gone on too long.
        assert_eq!(set("model_providers.ant-queen.stream_idle_timeout_ms"), Some(json!(600_000)));
        company::sign_out_remote(home.path()).await;
        assert_eq!(
            ask("fixture-model").send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        server.abort();
    }
}
