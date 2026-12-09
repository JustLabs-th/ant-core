//! One control connection to ant-queen's `GET /v1/link/control?worker=<id>`: dial with the person's token, say
//! hello, then carry frames both ways until it drops. What a frame means is `control`'s business; this file moves
//! bytes, matches answers to the requests that wait for them, and hands the rest to a listener.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use ant_link::frame::{Frame, kind};
use futures_util::{SinkExt, Stream, StreamExt};
use serde_json::Value;
use tokio::sync::{mpsc, oneshot};
use tokio::time::{Instant, interval, timeout};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{AUTHORIZATION, HeaderValue};
use tokio_tungstenite::tungstenite::{Error as SocketError, Message};

use super::control::{Control, Heard};

/// Queen pings every 20 s; a connection silent for 60 s is dead (`worker-link.md`, section 4).
const CHECK_EVERY: Duration = Duration::from_secs(20);
const DEAD_AFTER: Duration = Duration::from_secs(60);
const DIAL_WITHIN: Duration = Duration::from_secs(20);
const WELCOME_WITHIN: Duration = Duration::from_secs(10);
/// How long a request waits for the worker. Starting a turn answers at once; starting Codex can take a while.
const ANSWER_WITHIN: Duration = Duration::from_secs(120);

/// Where events, questions and ended sessions go: in the app, a window event.
pub type Listener = Arc<dyn Fn(Heard) + Send + Sync>;

type Answer = (String, Result<Value, String>);

enum Outgoing {
    Frame(Frame),
    HangUp,
}

pub struct Connection {
    control: Mutex<Control>,
    waiting: Mutex<HashMap<String, oneshot::Sender<Answer>>>,
    out: mpsc::UnboundedSender<Outgoing>,
    ended: AtomicBool,
    /// Whether queen said the worker was connected when this connection was made.
    pub worker_online: bool,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

impl Connection {
    /// Dials `url` (a `ws`/`wss` control URL) as the person `token` names, and starts carrying frames.
    pub async fn dial(url: &str, token: &str, listener: Listener) -> Result<Arc<Self>, String> {
        let mut request = url.into_client_request().map_err(|e| format!("the worker link URL is not valid: {e}"))?;
        let bearer = HeaderValue::from_str(&format!("Bearer {token}")).map_err(|_| "the company sign-in token cannot be sent")?;
        request.headers_mut().insert(AUTHORIZATION, bearer);
        let (mut socket, _) = timeout(DIAL_WITHIN, tokio_tungstenite::connect_async(request))
            .await
            .map_err(|_| "ant-queen did not answer in time".to_owned())?
            .map_err(refusal)?;
        socket.send(text(&Frame::control_hello())).await.map_err(|e| format!("cannot reach ant-queen: {e}"))?;
        let welcome = timeout(WELCOME_WITHIN, next_frame(&mut socket))
            .await
            .map_err(|_| "ant-queen did not answer the hello".to_owned())??;
        match welcome.t.as_str() {
            kind::WELCOME => {}
            kind::ERROR => return Err(format!("ant-queen refused: {}", welcome.error_parts().1)),
            other => return Err(format!("ant-queen answered the hello with a {other}")),
        }
        let (out, outgoing) = mpsc::unbounded_channel();
        let connection = Arc::new(Self {
            control: Mutex::default(),
            waiting: Mutex::default(),
            out,
            ended: AtomicBool::new(false),
            worker_online: welcome.body.pointer("/worker/online").and_then(Value::as_bool).unwrap_or(false),
        });
        tokio::spawn(connection.clone().carry(socket, outgoing, listener));
        Ok(connection)
    }

    /// True once the connection has dropped; open a new one to go on.
    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::SeqCst)
    }

    /// Opens a session on the worker; returns its id and the worker's answer (`{engine, server}`).
    pub async fn open(&self) -> Result<(String, Value), String> {
        let id = lock(&self.control).next_id();
        let answer = self.expect(&id);
        let frame = lock(&self.control).open(&id, Value::Object(Default::default()));
        let (session, result) = self.exchange(&id, frame, answer).await?;
        match result {
            Ok(started) => Ok((session, started)),
            Err(why) => {
                // Queen opened the session but the worker could not start Codex in it.
                self.close(&session);
                Err(why)
            }
        }
    }

    /// Sends a Codex request in `session` and waits for its result.
    pub async fn request(&self, session: &str, method: &str, params: Value) -> Result<Value, String> {
        let (id, frame) = {
            let mut control = lock(&self.control);
            let id = control.next_id();
            let frame = control.request(session, &id, method, params)?;
            (id, frame)
        };
        let answer = self.expect(&id);
        self.exchange(&id, frame, answer).await?.1
    }

    /// The person's answer to a question Codex asked in `session`.
    pub fn answer(&self, session: &str, question: Value, decision: &str, text: Option<&str>) -> Result<(), String> {
        let frame = lock(&self.control).answer(session, question, decision, text)?;
        self.send(frame)
    }

    /// Ends `session`. A session that already ended is left alone.
    pub fn close(&self, session: &str) {
        if let Ok(frame) = lock(&self.control).close(session, "closed by the person") {
            let _ = self.send(frame);
        }
    }

    /// Drops the connection; its sessions end.
    pub fn hang_up(&self) {
        let _ = self.out.send(Outgoing::HangUp);
    }

    fn expect(&self, id: &str) -> oneshot::Receiver<Answer> {
        let (tx, rx) = oneshot::channel();
        lock(&self.waiting).insert(id.to_owned(), tx);
        rx
    }

    async fn exchange(&self, id: &str, frame: Frame, answer: oneshot::Receiver<Answer>) -> Result<Answer, String> {
        if let Err(e) = self.send(frame) {
            lock(&self.waiting).remove(id);
            return Err(e);
        }
        match timeout(ANSWER_WITHIN, answer).await {
            Ok(Ok(answer)) => Ok(answer),
            Ok(Err(_)) => Err("The connection to ant-queen ended before the worker answered.".to_owned()),
            Err(_) => {
                lock(&self.waiting).remove(id);
                Err("The worker did not answer in time.".to_owned())
            }
        }
    }

    fn send(&self, frame: Frame) -> Result<(), String> {
        if self.has_ended() {
            return Err("The connection to ant-queen has ended; open the session again.".to_owned());
        }
        self.out.send(Outgoing::Frame(frame)).map_err(|_| "The connection to ant-queen has ended.".to_owned())
    }

    async fn carry<S>(self: Arc<Self>, socket: S, mut outgoing: mpsc::UnboundedReceiver<Outgoing>, listener: Listener)
    where
        S: Stream<Item = Result<Message, SocketError>> + futures_util::Sink<Message, Error = SocketError> + Unpin,
    {
        let (mut write, mut read) = socket.split();
        let mut heard = Instant::now();
        let mut check = interval(CHECK_EVERY);
        let why = loop {
            tokio::select! {
                incoming = next_frame(&mut read) => match incoming {
                    Err(e) => break e,
                    Ok(frame) => {
                        heard = Instant::now();
                        self.dispatch(frame, &listener);
                    }
                },
                Some(next) = outgoing.recv() => match next {
                    Outgoing::Frame(frame) => {
                        if let Err(e) = write.send(text(&frame)).await {
                            break format!("cannot send to ant-queen: {e}");
                        }
                    }
                    Outgoing::HangUp => {
                        let _ = write.send(Message::Close(None)).await;
                        break "the connection was closed".to_owned();
                    }
                },
                _ = check.tick() => {
                    if heard.elapsed() > DEAD_AFTER {
                        break "ant-queen has been silent too long".to_owned();
                    }
                }
            }
        };
        self.ended.store(true, Ordering::SeqCst);
        // Requests still waiting get "ended" when their senders drop here.
        lock(&self.waiting).clear();
        let sessions = lock(&self.control).sessions();
        for session in sessions {
            listener(Heard::Ended { session, reason: format!("The connection to ant-queen ended: {why}") });
        }
    }

    fn dispatch(&self, frame: Frame, listener: &Listener) {
        let heard = lock(&self.control).receive(frame);
        match heard {
            Heard::Reply(frame) => {
                let _ = self.out.send(Outgoing::Frame(frame));
            }
            Heard::Answered { id, session, result } => {
                if let Some(waiter) = lock(&self.waiting).remove(&id) {
                    let _ = waiter.send((session, result));
                }
            }
            Heard::Opened { .. } | Heard::Nothing => {}
            other => listener(other),
        }
    }
}

/// Why the dial failed, in words: queen's own refusal (`{error: {message}}`) when it gave one.
fn refusal(e: SocketError) -> String {
    match e {
        SocketError::Http(response) => {
            let said = response
                .body()
                .as_deref()
                .and_then(|b| serde_json::from_slice::<Value>(b).ok())
                .and_then(|v| v.pointer("/error/message").and_then(Value::as_str).map(str::to_owned))
                .unwrap_or_else(|| "no reason given".to_owned());
            format!("ant-queen refused (HTTP {}): {said}", response.status().as_u16())
        }
        other => format!("cannot reach ant-queen: {other}"),
    }
}

fn text(frame: &Frame) -> Message {
    // A frame is plain data, so it always serializes.
    Message::text(serde_json::to_string(frame).unwrap_or_default())
}

/// The next frame, skipping the socket's own ping/pong and anything that is not text.
async fn next_frame<R>(read: &mut R) -> Result<Frame, String>
where
    R: Stream<Item = Result<Message, SocketError>> + Unpin,
{
    loop {
        match read.next().await {
            None => return Err("the connection ended".to_owned()),
            Some(Err(e)) => return Err(format!("the connection broke: {e}")),
            Some(Ok(Message::Text(t))) => {
                return serde_json::from_str(t.as_str()).map_err(|_| "ant-queen sent something that is not a frame".to_owned());
            }
            Some(Ok(Message::Close(_))) => return Err("ant-queen closed the connection".to_owned()),
            Some(Ok(_)) => {}
        }
    }
}
