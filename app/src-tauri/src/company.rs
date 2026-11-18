//! Desktop commands for the shared Ant Queen integration.

pub use ant_core::company::*;
use serde_json::Value;

#[tauri::command]
pub async fn company_status() -> Result<Value, String> {
    refresh_status(&crate::engine::ant_home()?).await
}

/// Starts the sign-in and opens the company sign-in page.
#[tauri::command]
pub async fn company_sign_in_start(app: tauri::AppHandle) -> Result<Value, String> {
    use tauri_plugin_opener::OpenerExt;
    let started = start_sign_in().await?;
    if let Some(url) = started.get("verificationUriComplete").and_then(Value::as_str).filter(|u| !u.is_empty()) {
        app.opener().open_url(url, None::<&str>).map_err(|e| format!("could not open the browser: {e}"))?;
    }
    Ok(started)
}

#[tauri::command]
pub async fn company_sign_in_finish() -> Result<Value, String> {
    finish_sign_in(&crate::engine::ant_home()?).await
}

#[tauri::command]
pub fn company_sign_in_cancel() {
    cancel_sign_in();
}

#[tauri::command]
pub fn company_sign_out() -> Result<Value, String> {
    let home = crate::engine::ant_home()?;
    sign_out(&home);
    Ok(status(&home))
}
