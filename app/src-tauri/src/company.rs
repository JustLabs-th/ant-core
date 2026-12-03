//! Desktop commands for the shared Ant Queen integration.

pub use ant_core::company::*;
use serde_json::Value;

#[tauri::command]
pub async fn company_status() -> Result<Value, String> {
    if crate::codex::enabled() && !crate::codex::company_sso() {
        return Ok(serde_json::json!({"externalEngine": "codex"}));
    }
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
pub async fn company_sign_out(codex: tauri::State<'_, crate::codex::Codex>) -> Result<Value, String> {
    if crate::codex::company_sso() {
        codex.disconnect().await;
    }
    let home = crate::engine::ant_home()?;
    sign_out_remote(&home).await;
    Ok(status(&home))
}

/// The company connectors this person may use, and whether their own account is connected.
#[tauri::command]
pub async fn company_connectors() -> Result<Value, String> {
    connectors(&crate::engine::ant_home()?).await
}

/// Opens the page that connects this person's own account to a company connector. The link is
/// personal and short-lived, so it is fetched fresh and opened here rather than kept by the page.
#[tauri::command]
pub async fn company_connector_connect(app: tauri::AppHandle, name: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let list = connectors(&crate::engine::ant_home()?).await?;
    let url = list
        .as_array()
        .and_then(|l| l.iter().find(|c| c.get("name").and_then(Value::as_str) == Some(name.as_str())))
        .and_then(|c| c.get("connect_url"))
        .and_then(Value::as_str)
        .filter(|u| u.starts_with("https://") || u.starts_with("http://127.0.0.1") || u.starts_with("http://localhost"))
        .ok_or("this connector has nothing to connect, or it is already connected")?;
    app.opener().open_url(url, None::<&str>).map_err(|e| format!("could not open the browser: {e}"))
}

#[tauri::command]
pub async fn company_connector_disconnect(name: String) -> Result<(), String> {
    disconnect_connector(&crate::engine::ant_home()?, &name).await
}
