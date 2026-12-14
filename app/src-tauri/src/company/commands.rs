//! The window's commands for the company sign-in, the company's connectors and this person's worker jobs.

use reqwest::Method;
use serde_json::Value;

use super::jobs::jobs_call;
use super::{cancel_sign_in, connectors, disconnect_connector, finish_sign_in, refresh_status, sign_out_remote, start_sign_in, status};

#[tauri::command]
pub async fn company_status() -> Result<Value, String> {
    if !crate::codex::company_sso() {
        return Ok(serde_json::json!({"externalEngine": "codex"}));
    }
    refresh_status(&crate::home::ant_home()?).await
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
    finish_sign_in(&crate::home::ant_home()?).await
}

#[tauri::command]
pub fn company_sign_in_cancel() {
    cancel_sign_in();
}

#[tauri::command]
pub async fn company_sign_out(
    codex: tauri::State<'_, crate::codex::Codex>,
    links: tauri::State<'_, crate::worker_link::WorkerLinks>,
) -> Result<Value, String> {
    if crate::codex::company_sso() {
        codex.disconnect().await;
    }
    // Signed out, the person drives no worker either.
    links.hang_up_all().await;
    let home = crate::home::ant_home()?;
    sign_out_remote(&home).await;
    Ok(status(&home))
}

/// The company connectors this person may use, and whether their own account is connected.
#[tauri::command]
pub async fn company_connectors() -> Result<Value, String> {
    connectors(&crate::home::ant_home()?).await
}

/// Opens the page that connects this person's own account to a company connector. The link is
/// personal and short-lived, so it is fetched fresh and opened here rather than kept by the page.
#[tauri::command]
pub async fn company_connector_connect(app: tauri::AppHandle, name: String) -> Result<(), String> {
    use tauri_plugin_opener::OpenerExt;
    let list = connectors(&crate::home::ant_home()?).await?;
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
    disconnect_connector(&crate::home::ant_home()?, &name).await
}

/// The worker jobs this person made: `[{id, name, worker_id, trigger, schedule, enabled, next_run_at, …}]`.
#[tauri::command]
pub async fn jobs_list() -> Result<Value, String> {
    let answer = jobs_call(&crate::home::ant_home()?, Method::GET, "", None).await?;
    Ok(answer.get("jobs").cloned().unwrap_or_else(|| serde_json::json!([])))
}

/// Makes a job; queen checks it and that this person may drive its worker. A webhook job comes with its secret, once.
#[tauri::command]
pub async fn jobs_create(job: Value) -> Result<Value, String> {
    jobs_call(&crate::home::ant_home()?, Method::POST, "", Some(job)).await
}

/// Changes what a job does and when; queen checks it as it does a new one. The worker and trigger stay.
#[tauri::command]
pub async fn jobs_update(id: String, job: Value) -> Result<Value, String> {
    jobs_call(&crate::home::ant_home()?, Method::PUT, &format!("/{}", segment(&id)?), Some(job)).await
}

/// Runs a job now; queen answers with the run, which goes on there.
#[tauri::command]
pub async fn jobs_run(id: String) -> Result<Value, String> {
    jobs_call(&crate::home::ant_home()?, Method::POST, &format!("/{}/run", segment(&id)?), None).await
}

/// Pauses or resumes a job.
#[tauri::command]
pub async fn jobs_set_enabled(id: String, enabled: bool) -> Result<Value, String> {
    let action = if enabled { "resume" } else { "pause" };
    jobs_call(&crate::home::ant_home()?, Method::POST, &format!("/{}/{action}", segment(&id)?), None).await
}

#[tauri::command]
pub async fn jobs_delete(id: String) -> Result<(), String> {
    jobs_call(&crate::home::ant_home()?, Method::DELETE, &format!("/{}", segment(&id)?), None).await.map(|_| ())
}

/// A job's latest runs.
#[tauri::command]
pub async fn jobs_runs(id: String) -> Result<Value, String> {
    let answer = jobs_call(&crate::home::ant_home()?, Method::GET, &format!("/{}/runs", segment(&id)?), None).await?;
    Ok(answer.get("runs").cloned().unwrap_or_else(|| serde_json::json!([])))
}

/// A new secret for a webhook job, shown once; the old one stops working.
#[tauri::command]
pub async fn jobs_new_secret(id: String) -> Result<Value, String> {
    jobs_call(&crate::home::ant_home()?, Method::POST, &format!("/{}/webhook-secret", segment(&id)?), None).await
}

/// A job id as one path segment: queen's ids are letters, digits and `_`, so anything else is refused rather than
/// sent into the path.
fn segment(id: &str) -> Result<&str, String> {
    if !id.is_empty() && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        Ok(id)
    } else {
        Err("not a job id".to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::segment;

    #[test]
    fn only_a_job_id_goes_into_the_path() {
        assert_eq!(segment("job_AB12"), Ok("job_AB12"));
        for id in ["", "../admin", "job_1/run", "job 1", "job_1?x=1"] {
            assert!(segment(id).is_err(), "{id:?}");
        }
    }
}
