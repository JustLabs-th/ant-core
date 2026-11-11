//! The Settings page's "Model & API" section: reads and writes the model
//! fields of `~/.ant/settings.json` (everything else in the file is kept
//! as it is), keeps the API key in the system credential store, and tests
//! a connection before saving.

use std::path::{Path, PathBuf};

use ant_core::keychain;
use ant_core::llm::{ModelRequest, StreamDelta};
use ant_core::{ApiProvider, ApiSettings, ContentBlock, Message, client_from_settings, error_chain, load_settings_files};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::engine::ant_home;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettings {
    provider: String,
    base_url: String,
    model: String,
    context_window: Option<u64>,
    media_images: bool,
    media_pdf: bool,
    /// Where the key the engine would use comes from: `keychain`, `file`, `environment` or `none`.
    key_source: &'static str,
    /// The settings file, for people who want to edit the rest by hand.
    path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelInput {
    provider: String,
    base_url: String,
    model: String,
    context_window: Option<u64>,
    media_images: bool,
    media_pdf: bool,
}

fn settings_path() -> Result<PathBuf, String> {
    Ok(ant_home()?.join("settings.json"))
}

/// The file as JSON, or an empty object when there is none.
fn read_raw(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
            Ok(Value::Object(map)) => Ok(map),
            Ok(_) => Err(format!("{} is not a JSON object", path.display())),
            Err(e) => Err(format!("{} is not valid JSON: {e}", path.display())),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(format!("could not read {}: {e}", path.display())),
    }
}

/// Writes the file only if ant can load the result, so a mistake here can
/// never leave the engine unable to start.
fn write_checked(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("could not create {}: {e}", dir.display()))?;
    }
    let text = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, &text).map_err(|e| format!("could not write {}: {e}", tmp.display()))?;
    if let Err(e) = load_settings_files(Some(&tmp), &[]) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("these settings would not load: {}", error_chain(&e)));
    }
    std::fs::rename(&tmp, path).map_err(|e| format!("could not save {}: {e}", path.display()))
}

fn obj<'a>(map: &'a mut Map<String, Value>, key: &str) -> &'a mut Map<String, Value> {
    if !map.get(key).is_some_and(Value::is_object) {
        map.insert(key.to_owned(), json!({}));
    }
    map.get_mut(key).and_then(Value::as_object_mut).expect("just inserted an object")
}

#[tauri::command]
pub fn settings_get() -> Result<ModelSettings, String> {
    let path = settings_path()?;
    let s = load_settings_files(Some(&path), &[]).map_err(|e| error_chain(&e))?;
    let (media_images, media_pdf) = s.media.map_or((true, true), ant_core::MediaSettings::flags);
    let key_source = if s.api.api_key.as_deref().is_some_and(|k| !k.trim().is_empty()) {
        "file"
    } else if keychain::stored_api_key().is_some() {
        "keychain"
    } else if std::env::var("ANTHROPIC_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        "environment"
    } else {
        "none"
    };
    Ok(ModelSettings {
        provider: match s.api.provider {
            ApiProvider::Anthropic => "anthropic",
            ApiProvider::Openai => "openai",
        }
        .to_owned(),
        base_url: s.api.base_url.unwrap_or_default(),
        model: s.model.unwrap_or_default(),
        context_window: s.context_window,
        media_images,
        media_pdf,
        key_source,
        path,
    })
}

fn provider(name: &str) -> Result<ApiProvider, String> {
    match name {
        "anthropic" => Ok(ApiProvider::Anthropic),
        "openai" => Ok(ApiProvider::Openai),
        other => Err(format!("unknown provider `{other}`")),
    }
}

#[tauri::command]
pub fn settings_put(input: ModelInput) -> Result<(), String> {
    provider(&input.provider)?;
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    let api = obj(&mut map, "api");
    api.insert("provider".into(), json!(input.provider));
    match input.base_url.trim() {
        "" => api.remove("base_url"),
        url => api.insert("base_url".into(), json!(url)),
    };
    match input.model.trim() {
        "" => map.remove("model"),
        model => map.insert("model".into(), json!(model)),
    };
    match input.context_window {
        Some(w) if w >= 1000 => map.insert("context_window".into(), json!(w)),
        Some(_) => return Err("the context window must be at least 1000 tokens".into()),
        None => map.remove("context_window"),
    };
    map.insert("media".into(), json!({"images": input.media_images, "pdf": input.media_pdf}));
    write_checked(&path, &map)
}

/// Saves the key in the credential store and takes any plain-text copy out
/// of `settings.json`.
#[tauri::command]
pub fn api_key_save(key: String) -> Result<(), String> {
    if key.trim().is_empty() {
        return Err("the key is empty".into());
    }
    keychain::store_api_key(&key).map_err(|e| error_chain(&e))?;
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    if let Some(api) = map.get_mut("api").and_then(Value::as_object_mut)
        && api.remove("api_key").is_some()
    {
        write_checked(&path, &map)?;
    }
    Ok(())
}

#[tauri::command]
pub fn api_key_remove() -> Result<(), String> {
    keychain::delete_api_key().map(|_| ()).map_err(|e| error_chain(&e))
}

/// Sends a tiny request with these settings (and `key`, or the saved key)
/// and returns the model's answer, or why it failed.
#[tauri::command]
pub async fn settings_test(input: ModelInput, key: Option<String>) -> Result<String, String> {
    // A key typed in the form wins; otherwise the one the engine would use
    // (settings.json, then the credential store, then the environment).
    let saved_key = load_settings_files(Some(&settings_path()?), &[]).ok().and_then(|s| s.api.api_key);
    let api = ApiSettings {
        provider: provider(&input.provider)?,
        api_key: key.filter(|k| !k.trim().is_empty()).or(saved_key),
        base_url: Some(input.base_url.trim().to_owned()).filter(|u| !u.is_empty()),
    };
    let (client, _) = client_from_settings(&api).map_err(|e| explain(&e))?;
    let model = if input.model.trim().is_empty() { "claude-sonnet-5-5" } else { input.model.trim() };
    let messages = vec![Message::user_text("Reply with exactly: OK")];
    let request = ModelRequest {
        model,
        max_tokens: 256,
        system: "",
        messages: &messages,
        tools: &[],
        thinking_budget: None,
    };
    let response = client.send(&request, &|_: StreamDelta<'_>| {}).await.map_err(|e| explain(&e))?;
    let text: String = response
        .content
        .iter()
        .filter_map(|b| match b {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    Ok(if text.trim().is_empty() { "connected (the model sent no text)".into() } else { text.trim().chars().take(200).collect() })
}

/// The model ids the provider offers (`GET …/models`). The key is the one
/// typed in the form, else the saved one; local servers need none.
#[tauri::command]
pub async fn models_list(provider: String, base_url: String, key: Option<String>) -> Result<Vec<String>, String> {
    let kind = self::provider(&provider)?;
    let key = key
        .filter(|k| !k.trim().is_empty())
        .or_else(|| load_settings_files(Some(&settings_path().ok()?), &[]).ok().and_then(|s| s.api.api_key))
        .or_else(keychain::stored_api_key)
        .or_else(|| std::env::var("ANTHROPIC_API_KEY").ok())
        .unwrap_or_default();
    let base = base_url.trim().trim_end_matches('/');
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| e.to_string())?;
    let request = match kind {
        ApiProvider::Openai => {
            if base.is_empty() {
                return Err("enter the server's URL first".into());
            }
            let r = http.get(format!("{base}/models"));
            if key.is_empty() { r } else { r.bearer_auth(key.trim()) }
        }
        ApiProvider::Anthropic => {
            let root = if base.is_empty() { "https://api.anthropic.com" } else { base.trim_end_matches("/v1") };
            http.get(format!("{root}/v1/models?limit=100"))
                .header("x-api-key", key.trim())
                .header("anthropic-version", "2023-06-01")
        }
    };
    let response = request.send().await.map_err(|e| format!("could not reach the provider: {}", error_chain(&e)))?;
    let status = response.status();
    let body = response.text().await.map_err(|e| e.to_string())?;
    if !status.is_success() {
        let detail: String = body.chars().take(200).collect();
        return Err(match status.as_u16() {
            401 | 403 => format!("the provider refused the key ({status}). Check the API key."),
            _ => format!("the provider answered {status}: {detail}"),
        });
    }
    let json: Value = serde_json::from_str(&body).map_err(|_| "the provider's model list is not JSON".to_owned())?;
    let mut ids: Vec<String> = json["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| m["id"].as_str().map(str::to_owned))
        .collect();
    ids.sort();
    ids.dedup();
    Ok(ids)
}

fn explain(e: &ant_core::LlmError) -> String {
    match e.hint() {
        Some(hint) => format!("{} — {hint}", error_chain(e)),
        None => error_chain(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saving_keeps_unrelated_settings_and_refuses_broken_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"permissions":{"allow":["shell(cargo *)"]},"api":{"api_key":"x"},"hooks":{}}"#).unwrap();
        let mut map = read_raw(&path).unwrap();
        obj(&mut map, "api").insert("provider".into(), json!("openai"));
        map.insert("model".into(), json!("m"));
        write_checked(&path, &map).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["permissions"]["allow"][0], "shell(cargo *)");
        assert_eq!(saved["api"]["provider"], "openai");
        assert_eq!(saved["api"]["api_key"], "x");

        // A value ant would reject is never written.
        map.insert("context_window".into(), json!("lots"));
        assert!(write_checked(&path, &map).is_err());
        let still: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(still.get("context_window").is_none());
        assert!(!path.with_extension("json.tmp").exists());
    }
}
