use std::{
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ant_core::company;
use axum::{
    Router,
    body::{Body, Bytes},
    extract::{DefaultBodyLimit, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde_json::json;
use tokio::{net::TcpListener, task::JoinHandle};

pub const PROVIDER: &str = "ant-queen";
pub const LOCAL_KEY: &str = "ANT_CODEX_BRIDGE_KEY";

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
                .read_timeout(Duration::from_secs(120))
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .map_err(|error| error.to_string())?,
        });
        let router = Router::new()
            .route("/v1/models", get(models))
            .route("/v1/responses", post(responses))
            .route("/v1/responses/compact", post(compact))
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
}

async fn models(State(state): State<Arc<Gateway>>, headers: HeaderMap) -> Response {
    state.forward(&headers, "models", None).await
}

async fn responses(State(state): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    state.forward(&headers, "responses", Some(body)).await
}

async fn compact(State(state): State<Arc<Gateway>>, headers: HeaderMap, body: Bytes) -> Response {
    state
        .forward(&headers, "responses/compact", Some(body))
        .await
}

impl Gateway {
    async fn forward(&self, headers: &HeaderMap, route: &str, body: Option<Bytes>) -> Response {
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
        let request = match body {
            Some(body) => self
                .client
                .post(url)
                .header(header::CONTENT_TYPE, "application/json")
                .body(body),
            None => self.client.get(url),
        };
        let upstream = match request.bearer_auth(token).send().await {
            Ok(response) => response,
            Err(_) => return failure(StatusCode::BAD_GATEWAY, "Could not reach Ant Queen."),
        };
        let status = upstream.status();
        let forwarded = [
            header::CONTENT_TYPE,
            header::RETRY_AFTER,
            header::HeaderName::from_static("x-request-id"),
        ]
        .into_iter()
        .filter_map(|name| {
            upstream
                .headers()
                .get(&name)
                .cloned()
                .map(|value| (name, value))
        })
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
        ant_core::use_token_store(Arc::new(ant_core::MemoryTokenStore::new()));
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
            .route("/v1/models", get(|| async { Json(json!({"data":[{"id":"fixture-model"}]})) }))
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
        company::sign_out_remote(home.path()).await;
        assert_eq!(
            ask("fixture-model").send().await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        server.abort();
    }
}
