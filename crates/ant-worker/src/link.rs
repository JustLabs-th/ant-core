//! The connection to queen: dial, say hello, carry frames both ways, and dial again when it drops. Nothing
//! connects in to an edge machine.

use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio::time::{Instant, interval, timeout};
use tokio_tungstenite::tungstenite::Message;

use crate::credential::Credential;
use ant_link::frame::{Frame, kind, received_by_queen};
use crate::sessions::Sessions;

/// How often to ping, and how long silence may last before the link counts as dead (`worker-link.md`, section 4).
const PING_EVERY: Duration = Duration::from_secs(20);
const DEAD_AFTER: Duration = Duration::from_secs(60);
const WELCOME_WITHIN: Duration = Duration::from_secs(10);
const BACKOFF_FIRST: Duration = Duration::from_secs(1);
const BACKOFF_LONGEST: Duration = Duration::from_secs(60);

/// Why a connection ended.
enum Ended {
    /// Worth dialling again: the network dropped or queen went away.
    Dropped(String),
    /// Dialling again will not help: queen does not accept this worker or this protocol.
    Refused(String),
}

/// Keeps the worker connected until queen refuses it. Returns only with the reason.
pub async fn run(credential: Credential, sessions: Arc<Sessions>) -> Result<()> {
    let url = credential.link_url()?;
    let mut wait = BACKOFF_FIRST;
    loop {
        let mut welcomed = false;
        match connect_once(&url, &credential, &sessions, &mut welcomed).await {
            Ended::Refused(reason) => bail!("queen refused this worker: {reason}"),
            Ended::Dropped(reason) => tracing::warn!("link down: {reason}"),
        }
        if welcomed {
            wait = BACKOFF_FIRST;
        }
        tracing::info!("dialling again in {}s", wait.as_secs());
        tokio::time::sleep(wait).await;
        wait = (wait * 2).min(BACKOFF_LONGEST);
    }
}

async fn connect_once(url: &str, credential: &Credential, sessions: &Arc<Sessions>, welcomed: &mut bool) -> Ended {
    let (socket, _) = match tokio_tungstenite::connect_async(url).await {
        Ok(connected) => connected,
        Err(e) => return Ended::Dropped(format!("cannot connect to {url}: {e}")),
    };
    let (mut write, mut read) = socket.split();
    let hello = Frame::hello(&credential.worker_id, &credential.secret, &sessions.resume_points());
    if let Err(e) = write.send(text(&hello)).await {
        return Ended::Dropped(format!("cannot say hello: {e}"));
    }
    let welcome = match timeout(WELCOME_WITHIN, next_frame(&mut read)).await {
        Ok(Ok(frame)) => frame,
        Ok(Err(e)) => return Ended::Dropped(e.to_string()),
        Err(_) => return Ended::Dropped("queen did not answer the hello".to_string()),
    };
    match welcome.t.as_str() {
        kind::WELCOME => {}
        kind::ERROR => {
            let (code, message) = welcome.error_parts();
            return match code.as_str() {
                "unauthorized" | "version" | "forbidden" => Ended::Refused(format!("{code}: {message}")),
                _ => Ended::Dropped(format!("{code}: {message}")),
            };
        }
        other => return Ended::Dropped(format!("expected a welcome, got a {other}")),
    }
    *welcomed = true;
    tracing::info!("connected to queen");

    let (out, mut queued) = mpsc::unbounded_channel::<Frame>();
    sessions.attach(out.clone(), &received_by_queen(&welcome));
    let ended = carry(&mut write, &mut read, &mut queued, &out, sessions).await;
    sessions.detach();
    Ended::Dropped(ended)
}

/// Moves frames until the connection ends; returns why.
async fn carry<W, R>(
    write: &mut W,
    read: &mut R,
    queued: &mut mpsc::UnboundedReceiver<Frame>,
    out: &mpsc::UnboundedSender<Frame>,
    sessions: &Arc<Sessions>,
) -> String
where
    W: futures_util::Sink<Message> + Unpin,
    W::Error: std::fmt::Display,
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let mut heard = Instant::now();
    let mut ping = interval(PING_EVERY);
    loop {
        tokio::select! {
            incoming = next_frame(read) => match incoming {
                Err(e) => return e.to_string(),
                Ok(frame) => {
                    heard = Instant::now();
                    match frame.t.as_str() {
                        kind::PING => { let _ = out.send(Frame::bare(kind::PONG, serde_json::Value::Null)); }
                        kind::PONG => {}
                        _ => sessions.handle(frame).await,
                    }
                }
            },
            Some(frame) = queued.recv() => {
                if let Err(e) = write.send(text(&frame)).await {
                    return format!("cannot send: {e}");
                }
            }
            _ = ping.tick() => {
                if heard.elapsed() > DEAD_AFTER {
                    return "queen has been silent too long".to_string();
                }
                let _ = out.send(Frame::bare(kind::PING, serde_json::Value::Null));
            }
        }
    }
}

fn text(frame: &Frame) -> Message {
    // A frame is plain data, so it always serializes.
    Message::text(serde_json::to_string(frame).unwrap_or_default())
}

/// The next frame, skipping the socket's own ping/pong and anything that is not text.
async fn next_frame<R>(read: &mut R) -> Result<Frame>
where
    R: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    loop {
        match read.next().await {
            None => bail!("the connection ended"),
            Some(Err(e)) => return Err(e).context("the connection broke"),
            Some(Ok(Message::Text(t))) => {
                return serde_json::from_str(t.as_str()).context("queen sent something that is not a frame");
            }
            Some(Ok(Message::Close(_))) => bail!("queen closed the connection"),
            Some(Ok(_)) => {}
        }
    }
}
