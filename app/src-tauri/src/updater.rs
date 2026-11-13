//! App updates: checks the public releases feed and installs a newer version.
//! Done here rather than through the plugin's JS API so the page needs no extra packages.

use serde::Serialize;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

#[derive(Serialize)]
pub struct UpdateInfo {
    pub version: String,
    pub current: String,
    pub notes: Option<String>,
}

/// The newer version, if there is one.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<Option<UpdateInfo>, String> {
    // The public feed carries the personal build; the Enterprise build is handed out by the company.
    if crate::company::enabled() {
        return Ok(None);
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    let update = updater.check().await.map_err(|e| format!("could not check for updates: {e}"))?;
    Ok(update.map(|u| UpdateInfo { version: u.version.clone(), current: u.current_version.clone(), notes: u.body.clone() }))
}

/// Downloads and runs the newer installer, then restarts into it.
#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<(), String> {
    let updater = app.updater().map_err(|e| e.to_string())?;
    let Some(update) = updater.check().await.map_err(|e| format!("could not check for updates: {e}"))? else {
        return Err("already up to date".into());
    };
    let bytes = update.download(|_, _| {}, || {}).await.map_err(|e| format!("could not download the update: {e}"))?;
    // The installer is our child; without this the job kills it the moment the app exits.
    crate::job::let_children_outlive_app();
    update
        .install(bytes)
        .map_err(|e| format!("could not install the update: {e}"))?;
    // On Windows the installer has taken over by now; elsewhere, start the new version.
    app.restart();
}
