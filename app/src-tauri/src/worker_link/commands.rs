//! The window's commands for driving a worker, and the `worker-link` event that carries what the worker says.

use std::sync::Arc;

use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager, State};

use super::{Heard, Listener, WorkerLinks, control_url};
use crate::company::{Config, access_token, discover, drivable_workers};

/// The event the window listens to.
const EVENT: &str = "worker-link";

/// What the window gets for one thing the worker or queen said: `{session, kind, body?, reason?, message?}`.
pub(super) fn notice(heard: &Heard) -> Option<Value> {
    Some(match heard {
        Heard::Event { session, body } => json!({"session": session, "kind": "event", "body": body}),
        Heard::Question { session, body } => json!({"session": session, "kind": "question", "body": body}),
        Heard::Ended { session, reason } => json!({"session": session, "kind": "ended", "reason": reason}),
        Heard::Refused { session, message } => json!({"session": session, "kind": "refused", "message": message}),
        Heard::Reply(_) | Heard::Opened { .. } | Heard::Answered { .. } | Heard::Nothing => return None,
    })
}

fn to_window(app: AppHandle) -> Listener {
    Arc::new(move |heard| {
        if let Heard::Ended { session, .. } = &heard {
            app.state::<WorkerLinks>().forget(session);
        }
        if let Some(notice) = notice(&heard) {
            let _ = app.emit(EVENT, notice);
        }
    })
}

/// The workers this person may drive: `[{id, label, online}]`.
#[tauri::command]
pub async fn worker_list() -> Result<Value, String> {
    drivable_workers(&crate::home::ant_home()?).await
}

/// Opens a session on `worker` for the chat, which sends its own requests into it (`worker_request`).
#[tauri::command]
pub async fn worker_connect(app: AppHandle, links: State<'_, WorkerLinks>, worker: String) -> Result<Value, String> {
    discover().await?;
    let gateway = Config::load()?.gateway;
    let token = access_token(&crate::home::ant_home()?).await?;
    let url = control_url(&gateway, &worker)?;
    links.connect(&url, &token, &worker, to_window(app)).await
}

/// Sends a Codex request into a worker session the chat opened.
#[tauri::command]
pub async fn worker_request(links: State<'_, WorkerLinks>, session: String, method: String, params: Value) -> Result<Value, String> {
    links.request(&session, &method, params).await
}

/// Opens a session on `worker`, in the folder `cwd` on that machine when given.
#[tauri::command]
pub async fn worker_open(app: AppHandle, links: State<'_, WorkerLinks>, worker: String, cwd: Option<String>) -> Result<Value, String> {
    discover().await?;
    let gateway = Config::load()?.gateway;
    let token = access_token(&crate::home::ant_home()?).await?;
    let url = control_url(&gateway, &worker)?;
    links.open(&url, &token, &worker, cwd.as_deref(), to_window(app)).await
}

#[tauri::command]
pub async fn worker_turn(links: State<'_, WorkerLinks>, session: String, text: String) -> Result<Value, String> {
    links.turn(&session, &text).await
}

#[tauri::command]
pub async fn worker_interrupt(links: State<'_, WorkerLinks>, session: String, turn: String) -> Result<(), String> {
    links.interrupt(&session, &turn).await
}

/// `id` is the question's own id, as the `question` event gave it.
#[tauri::command]
pub fn worker_answer(links: State<'_, WorkerLinks>, session: String, id: Value, decision: String, answer: Option<String>) -> Result<(), String> {
    links.answer(&session, id, &decision, answer.as_deref())
}

#[tauri::command]
pub fn worker_close(links: State<'_, WorkerLinks>, session: String) {
    links.close(&session);
}
