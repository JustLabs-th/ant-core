//! The desktop's side of the engine: Tauri commands that hand the page's requests to
//! [`ant_engine::Engine`], and a sink that turns what the engine says into window events
//! (`codex-event` for notifications, `codex-approval` for approvals and questions).

use std::sync::Arc;

use ant_engine::{Engine, EventSink};
use crate::codex::{self, Codex};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, State};

pub use ant_engine::ant_home;

struct WindowSink {
    app: AppHandle,
}

impl EventSink for WindowSink {
    fn event(&self, connection: u64, method: &str, params: Value) {
        // The page has always heard about due tasks as its own event.
        if method == "schedule/fired" {
            let _ = self.app.emit("schedule-fire", params);
            return;
        }
        let _ = self.app.emit("codex-event", json!({"connectionId": connection, "message": {"method": method, "params": params}}));
    }

    fn approval(&self, connection: u64, message: Value) {
        let _ = self.app.emit("codex-approval", json!({"connectionId": connection, "message": message}));
    }
}

#[tauri::command]
pub async fn codex_connect(app: AppHandle, engine: State<'_, Engine>, codex: State<'_, Codex>) -> Result<Value, String> {
    if codex::enabled() {
        return codex.connect(app).await;
    }
    engine.connect(Arc::new(WindowSink { app })).await
}

#[tauri::command]
pub async fn codex_disconnect(engine: State<'_, Engine>, codex: State<'_, Codex>) -> Result<(), String> {
    if codex::enabled() {
        codex.disconnect().await;
        return Ok(());
    }
    engine.disconnect().await;
    Ok(())
}

#[tauri::command]
pub async fn codex_pending(engine: State<'_, Engine>, codex: State<'_, Codex>) -> Result<Value, String> {
    if codex::enabled() {
        return codex.pending().await;
    }
    engine.pending()
}

#[tauri::command]
pub async fn codex_respond(engine: State<'_, Engine>, codex: State<'_, Codex>, id: Value, decision: String, answer: Option<String>) -> Result<(), String> {
    if codex::enabled() {
        return codex.respond(id, &decision, answer.as_deref()).await;
    }
    engine.respond(id, &decision, answer).await
}

#[tauri::command]
pub async fn engine_version() -> Result<String, String> {
    Ok(ant_engine::version())
}

#[tauri::command]
pub async fn codex_request(engine: State<'_, Engine>, codex: State<'_, Codex>, method: String, params: Value) -> Result<Value, String> {
    if codex::enabled() && !matches!(method.split('/').next(), Some("settings" | "rules" | "grants" | "lessons" | "skill" | "schedule" | "project")) {
        return codex.request(&method, params).await;
    }
    engine.request(&method, params).await
}

// ---- the settings pages: each is one request of the engine's vocabulary ----

#[tauri::command]
pub async fn skill_save(engine: State<'_, Engine>, input: Value) -> Result<Value, String> {
    engine.request("skill/save", input).await
}

#[tauri::command]
pub async fn skill_read(engine: State<'_, Engine>, project: String, name: String) -> Result<Value, String> {
    engine.request("skill/read", json!({"project": project, "name": name})).await
}

#[tauri::command]
pub async fn skill_write(engine: State<'_, Engine>, project: String, name: String, content: String) -> Result<Value, String> {
    engine.request("skill/write", json!({"project": project, "name": name, "content": content})).await
}

#[tauri::command]
pub async fn skill_suggestions(engine: State<'_, Engine>, project: String) -> Result<Value, String> {
    engine.request("skill/suggestions", json!({"project": project})).await
}

#[tauri::command]
pub async fn lessons_list(engine: State<'_, Engine>, project: Option<String>) -> Result<Value, String> {
    engine.request("lessons/list", json!({"project": project})).await
}

#[tauri::command]
pub async fn lesson_remove(engine: State<'_, Engine>, path: String, lesson: String) -> Result<Value, String> {
    engine.request("lessons/remove", json!({"path": path, "lesson": lesson})).await
}

#[tauri::command]
pub async fn lesson_update(engine: State<'_, Engine>, path: String, old: String, new: String) -> Result<Value, String> {
    engine.request("lessons/update", json!({"path": path, "old": old, "new": new})).await
}

#[tauri::command]
pub async fn rules_read(engine: State<'_, Engine>) -> Result<Value, String> {
    engine.request("rules/read", json!({})).await
}

#[tauri::command]
pub async fn rules_save(engine: State<'_, Engine>, input: Value) -> Result<Value, String> {
    engine.request("rules/write", input).await
}

#[tauri::command]
pub async fn grants_list(engine: State<'_, Engine>) -> Result<Value, String> {
    engine.request("grants/list", json!({})).await
}

#[tauri::command]
pub async fn grants_revoke(engine: State<'_, Engine>, workspace: String, grant: Value) -> Result<Value, String> {
    engine.request("grants/revoke", json!({"workspace": workspace, "grant": grant})).await
}

#[tauri::command]
pub async fn grants_clear(engine: State<'_, Engine>) -> Result<Value, String> {
    engine.request("grants/clear", json!({})).await
}

// ---- scheduled tasks ----

#[tauri::command]
pub async fn schedules_list(engine: State<'_, Engine>) -> Result<Value, String> {
    engine.request("schedule/list", json!({})).await
}

#[tauri::command]
pub async fn schedule_save(engine: State<'_, Engine>, task: Value) -> Result<Value, String> {
    engine.request("schedule/save", json!({"task": task})).await
}

#[tauri::command]
pub async fn schedule_remove(engine: State<'_, Engine>, id: String) -> Result<Value, String> {
    engine.request("schedule/remove", json!({"id": id})).await
}

#[tauri::command]
pub async fn schedule_run_now(engine: State<'_, Engine>, id: String) -> Result<Value, String> {
    engine.request("schedule/runNow", json!({"id": id})).await
}
