//! The desktop's side of the engine: Tauri commands that hand the page's requests to
//! [`ant_engine::Engine`], and a sink that turns what the engine says into window events
//! (`codex-event` for notifications, `codex-approval` for approvals and questions).

use std::sync::Arc;

use ant_engine::{Engine, EventSink};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State};

pub use ant_engine::ant_home;

struct WindowSink {
    app: AppHandle,
}

impl EventSink for WindowSink {
    fn event(&self, connection: u64, method: &str, params: Value) {
        let _ = self.app.emit("codex-event", json!({"connectionId": connection, "message": {"method": method, "params": params}}));
    }

    fn approval(&self, connection: u64, message: Value) {
        let _ = self.app.emit("codex-approval", json!({"connectionId": connection, "message": message}));
    }
}

#[tauri::command]
pub async fn codex_connect(app: AppHandle, engine: State<'_, Engine>) -> Result<Value, String> {
    engine.connect(Arc::new(WindowSink { app })).await
}

#[tauri::command]
pub async fn codex_disconnect(engine: State<'_, Engine>) -> Result<(), String> {
    engine.disconnect().await;
    Ok(())
}

#[tauri::command]
pub async fn codex_pending(engine: State<'_, Engine>) -> Result<Value, String> {
    engine.pending()
}

#[tauri::command]
pub async fn codex_respond(engine: State<'_, Engine>, id: Value, decision: String, answer: Option<String>) -> Result<(), String> {
    engine.respond(id, &decision, answer).await
}

#[tauri::command]
pub async fn engine_version() -> Result<String, String> {
    Ok(ant_engine::version())
}

#[tauri::command]
pub async fn codex_request(engine: State<'_, Engine>, method: String, params: Value) -> Result<Value, String> {
    engine.request(&method, params).await
}
