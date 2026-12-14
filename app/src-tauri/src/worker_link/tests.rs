use serde_json::json;

use super::*;

#[test]
fn the_control_url_is_the_gateway_as_a_websocket_naming_the_worker() {
    assert_eq!(control_url("https://queen.example/v1", "wk_1").unwrap(), "wss://queen.example/v1/link/control?worker=wk_1");
    assert_eq!(control_url("http://127.0.0.1:8080/v1/", "wk_1").unwrap(), "ws://127.0.0.1:8080/v1/link/control?worker=wk_1");
    assert_eq!(control_url("https://q/v1", "a&b=c").unwrap(), "wss://q/v1/link/control?worker=a%26b%3Dc");
    assert!(control_url("ftp://q/v1", "wk_1").is_err());
}

#[test]
fn a_thread_gets_only_the_folder_the_person_named() {
    assert_eq!(thread_params(Some(" /srv/app ")), json!({"cwd": "/srv/app"}));
    assert_eq!(thread_params(Some("  ")), json!({}));
    assert_eq!(thread_params(None), json!({}));
}

#[test]
fn a_turn_carries_the_text_in_the_sessions_thread() {
    assert_eq!(
        turn_params("t1", "hello"),
        json!({"threadId": "t1", "input": [{"type": "text", "text": "hello", "text_elements": []}]})
    );
}

#[test]
fn the_window_hears_events_questions_and_endings_only() {
    let ended = Heard::Ended { session: "s".into(), reason: "gone".into() };
    assert_eq!(commands::notice(&ended), Some(json!({"session": "s", "kind": "ended", "reason": "gone"})));
    assert_eq!(commands::notice(&Heard::Nothing), None);
}

/// A fake ant-queen with a fake worker behind it, over a real WebSocket. It plays one session: open, thread/start,
/// a turn that streams a delta and asks a question, the person's answer, then the close. It returns the frames the
/// app sent, so a test can check what reached "the worker".
mod fake_queen {
    use ant_link::frame::{Frame, kind};
    use futures_util::{SinkExt, StreamExt};
    use serde_json::json;
    use tokio::net::TcpListener;
    use tokio::sync::mpsc;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
    use tokio_tungstenite::tungstenite::http::StatusCode;

    pub const TOKEN: &str = "tok-alice";

    fn frame(text: &str) -> Message {
        Message::text(text.to_owned())
    }

    /// Starts the fake; returns its control URL and where the frames the app sent arrive.
    pub async fn start() -> (String, mpsc::UnboundedReceiver<Frame>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("ws://{}/v1/link/control?worker=wk_1", listener.local_addr().unwrap());
        let (seen, received) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                let seen = seen.clone();
                tokio::spawn(async move {
                    // tungstenite fixes the callback's error type; its size is not ours to choose.
                    #[allow(clippy::result_large_err)]
                    let check = |req: &Request, resp: Response| -> Result<Response, ErrorResponse> {
                        let bearer = req.headers().get("authorization").and_then(|v| v.to_str().ok());
                        if bearer == Some(&format!("Bearer {TOKEN}")) {
                            return Ok(resp);
                        }
                        let mut refused = ErrorResponse::new(Some(r#"{"error":{"code":"unauthorized","message":"this token is not valid"}}"#.to_owned()));
                        *refused.status_mut() = StatusCode::UNAUTHORIZED;
                        Err(refused)
                    };
                    let Ok(mut ws) = tokio_tungstenite::accept_hdr_async(tcp, check).await else { return };
                    while let Some(Ok(Message::Text(text))) = ws.next().await {
                        let f: Frame = serde_json::from_str(text.as_str()).unwrap();
                        let _ = seen.send(f.clone());
                        let replies: Vec<String> = match (f.t.as_str(), f.body["method"].as_str()) {
                            (kind::HELLO, _) => vec![r#"{"v":1,"t":"welcome","body":{"version":1,"worker":{"id":"wk_1","label":"build","online":true}}}"#.into()],
                            (kind::OPEN, _) => vec![
                                json!({"v":1,"t":"welcome","s":"ses_1","id":f.id,"body":{"session":"ses_1"}}).to_string(),
                                json!({"v":1,"t":"response","s":"ses_1","n":1,"id":f.id,"body":{"result":{"engine":"codex","server":{"userAgent":"fake-codex/1"}}}}).to_string(),
                            ],
                            (kind::REQUEST, Some("thread/start")) => vec![
                                json!({"v":1,"t":"response","s":"ses_1","n":2,"id":f.id,"body":{"result":{"thread":{"id":"t1"}}}}).to_string(),
                            ],
                            (kind::REQUEST, Some("turn/start")) => vec![
                                r#"{"v":1,"t":"ping"}"#.into(),
                                json!({"v":1,"t":"response","s":"ses_1","n":3,"id":f.id,"body":{"result":{"turn":{"id":"u1"}}}}).to_string(),
                                r#"{"v":1,"t":"event","s":"ses_1","n":4,"body":{"method":"item/agentMessage/delta","params":{"threadId":"t1","turnId":"u1","itemId":"m","delta":"Hello!"}}}"#.into(),
                                r#"{"v":1,"t":"question","s":"ses_1","n":5,"body":{"id":50,"method":"item/commandExecution/requestApproval","params":{"threadId":"t1","turnId":"u1","command":"ls"}}}"#.into(),
                            ],
                            (kind::ANSWER, _) => vec![
                                r#"{"v":1,"t":"event","s":"ses_1","n":6,"body":{"method":"turn/completed","params":{"threadId":"t1","turn":{"id":"u1","status":"completed"}}}}"#.into(),
                            ],
                            _ => vec![],
                        };
                        for reply in replies {
                            if ws.send(frame(&reply)).await.is_err() {
                                return;
                            }
                        }
                    }
                });
            }
        });
        (url, received)
    }

    pub async fn next<T>(rx: &mut mpsc::UnboundedReceiver<T>) -> T {
        tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv()).await.expect("nothing arrived in time").expect("channel closed")
    }
}

#[tokio::test]
async fn a_person_runs_a_turn_on_a_worker_through_queen() {
    let (url, mut sent) = fake_queen::start().await;
    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let listener: Listener = std::sync::Arc::new(move |h| {
        let _ = heard_tx.send(h);
    });
    let links = WorkerLinks::default();

    let opened = links.open(&url, fake_queen::TOKEN, "wk_1", Some("/srv/app"), listener).await.unwrap();
    assert_eq!(opened["session"], "ses_1");
    assert_eq!(opened["online"], true);
    assert_eq!(opened["thread"]["id"], "t1");
    assert_eq!(opened["server"]["userAgent"], "fake-codex/1");
    let hello = fake_queen::next(&mut sent).await;
    assert_eq!(hello.body, json!({"versions": {"min": 1, "max": 1}}));
    assert_eq!(fake_queen::next(&mut sent).await.t, "open");
    let thread = fake_queen::next(&mut sent).await;
    assert_eq!((thread.n, thread.a), (1, 1));
    assert_eq!(thread.body["params"], json!({"cwd": "/srv/app"}));

    let turn = links.turn("ses_1", "Say hello").await.unwrap();
    assert_eq!(turn["turn"]["id"], "u1");
    let request = fake_queen::next(&mut sent).await;
    assert_eq!((request.n, request.a), (2, 2));
    assert_eq!(request.body["params"], turn_params("t1", "Say hello"));
    assert_eq!(fake_queen::next(&mut sent).await.t, "pong", "queen's ping is answered");

    match fake_queen::next(&mut heard).await {
        Heard::Event { session, body } => assert_eq!((session.as_str(), body["params"]["delta"].as_str()), ("ses_1", Some("Hello!"))),
        other => panic!("expected the delta, got {other:?}"),
    }
    match fake_queen::next(&mut heard).await {
        Heard::Question { body, .. } => assert_eq!(body["id"], 50),
        other => panic!("expected the question, got {other:?}"),
    }

    links.answer("ses_1", json!(50), "accept", None).unwrap();
    let answer = fake_queen::next(&mut sent).await;
    assert_eq!((answer.t.as_str(), answer.n, answer.a), ("answer", 3, 5));
    assert_eq!(answer.body, json!({"id": 50, "decision": "accept"}));
    match fake_queen::next(&mut heard).await {
        Heard::Event { body, .. } => assert_eq!(body["method"], "turn/completed"),
        other => panic!("expected the end of the turn, got {other:?}"),
    }

    links.close("ses_1");
    let close = fake_queen::next(&mut sent).await;
    assert_eq!((close.t.as_str(), close.n), ("close", 4));
    assert!(links.turn("ses_1", "again").await.is_err(), "a closed session takes no more turns");
}

#[tokio::test]
async fn the_chat_opens_a_session_and_sends_its_own_requests() {
    let (url, mut sent) = fake_queen::start().await;
    let listener: Listener = std::sync::Arc::new(|_| {});
    let links = WorkerLinks::default();

    let opened = links.connect(&url, fake_queen::TOKEN, "wk_1", listener).await.unwrap();
    assert_eq!(opened, json!({"session": "ses_1", "worker": "wk_1", "online": true, "server": {"userAgent": "fake-codex/1"}}));
    fake_queen::next(&mut sent).await;
    assert_eq!(fake_queen::next(&mut sent).await.t, "open", "a session opens, and no thread starts by itself");

    let started = links.request("ses_1", "thread/start", json!({"cwd": "/srv"})).await.unwrap();
    assert_eq!(started["thread"]["id"], "t1");
    let request = fake_queen::next(&mut sent).await;
    assert_eq!((request.body["method"].as_str(), request.body["params"].clone()), (Some("thread/start"), json!({"cwd": "/srv"})));
    assert!(links.turn("ses_1", "hi").await.unwrap_err().contains("no thread of its own"), "the chat's session has no thread of the page's kind");

    // A question Codex asks in the chat's session is answered like any other: the answer needs no thread of its own.
    links.answer("ses_1", json!(7), "accept", None).unwrap();
    let answer = fake_queen::next(&mut sent).await;
    assert_eq!((answer.t.as_str(), answer.body), ("answer", json!({"id": 7, "decision": "accept"})));

    links.close("ses_1");
    assert!(links.request("ses_1", "thread/list", json!({})).await.unwrap_err().contains("ended"));
}

#[tokio::test]
async fn queen_refusing_the_token_says_why() {
    let (url, _sent) = fake_queen::start().await;
    let listener: Listener = std::sync::Arc::new(|_| {});
    let refused = WorkerLinks::default().open(&url, "tok-wrong", "wk_1", None, listener).await.unwrap_err();
    assert_eq!(refused, "ant-queen refused (HTTP 401): this token is not valid");
}

/// Against a running ant-queen with a live worker behind it (its fake Codex answers a turn with "Hello!"). Run with
/// `ANT_LINK_TEST_GATEWAY=http://127.0.0.1:…/v1 ANT_LINK_TEST_TOKEN=… ANT_LINK_TEST_WORKER=wk_… cargo test -p ant-app
/// -- --ignored real_queen`.
#[tokio::test]
#[ignore = "needs a running ant-queen and ant-worker"]
async fn real_queen_relays_a_turn_from_this_app_to_a_worker() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("set {name}"));
    let (gateway, token, worker) = (var("ANT_LINK_TEST_GATEWAY"), var("ANT_LINK_TEST_TOKEN"), var("ANT_LINK_TEST_WORKER"));

    let listed: serde_json::Value =
        reqwest::Client::new().get(format!("{gateway}/link/workers")).bearer_auth(&token).send().await.unwrap().json().await.unwrap();
    let mine = listed["workers"].as_array().unwrap().iter().find(|w| w["id"] == worker.as_str()).expect("the worker is listed");
    assert_eq!(mine["online"], true);

    let (heard_tx, mut heard) = tokio::sync::mpsc::unbounded_channel();
    let listener: Listener = std::sync::Arc::new(move |h| {
        let _ = heard_tx.send(h);
    });
    let links = WorkerLinks::default();
    let opened = links.open(&control_url(&gateway, &worker).unwrap(), &token, &worker, None, listener).await.unwrap();
    let session = opened["session"].as_str().unwrap().to_owned();
    assert_eq!(opened["online"], true);
    assert_eq!(opened["server"]["userAgent"], "test-app-server/1");
    assert_eq!(opened["thread"]["id"], "test-thread");

    assert_eq!(links.turn(&session, "Say hello").await.unwrap()["turn"]["id"], "test-turn");
    let (mut said, mut completed) = (String::new(), false);
    while !completed {
        match fake_queen::next(&mut heard).await {
            Heard::Event { body, .. } if body["method"] == "item/agentMessage/delta" => said.push_str(body["params"]["delta"].as_str().unwrap()),
            Heard::Event { body, .. } if body["method"] == "turn/completed" => completed = true,
            other => panic!("unexpected: {other:?}"),
        }
    }
    assert_eq!(said, "Hello!");
    links.close(&session);
    assert!(links.turn(&session, "again").await.is_err());
}
