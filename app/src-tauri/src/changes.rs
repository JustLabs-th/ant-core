//! The "Changes" panel's command: what a Codex chat's patches did to its folder.

use crate::codex::Codex;
use serde_json::Value;
use tauri::State;

#[tauri::command]
pub async fn git_changes(codex: State<'_, Codex>, thread_id: String) -> Result<Value, String> {
    codex.changes(thread_id).await
}
