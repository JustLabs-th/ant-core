//! The "Changes" panel's command; the work is in `ant_engine::changes`.

use ant_engine::changes::Changes;

#[tauri::command]
pub async fn git_changes(thread_id: String) -> Result<Changes, String> {
    ant_engine::changes::for_thread(thread_id).await
}
