//! The "Changes" panel's command; the work is the engine's `thread/changes` request.

use ant_engine::Engine;
use serde_json::{Value, json};
use tauri::State;

#[tauri::command]
pub async fn git_changes(engine: State<'_, Engine>, thread_id: String) -> Result<Value, String> {
    engine.request("thread/changes", json!({"threadId": thread_id})).await
}
