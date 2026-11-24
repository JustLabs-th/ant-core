//! The Settings page's "Model & API" section. Several providers can be
//! registered in `~/.ant/settings.json` (`providers`); each keeps its API key
//! in the system credential store and lists the models the user picked.
//! Everything else in the file is kept as it is.
//!
//! A file that still uses the single `api` section shows it as one provider
//! (id `default`); saving it moves it, and its key, into `providers`.

use std::path::{Path, PathBuf};

use ant_core::keychain;
use ant_core::llm::{ModelRequest, StreamDelta};
use ant_core::{
    ApiProvider, ContentBlock, Grant, GrantStore, Message, ProviderEntry, Settings, client_from_settings, error_chain,
    load_settings_files, provider_client,
};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::engine::ant_home;

/// The id the old single `api` section is shown under.
const LEGACY_ID: &str = "default";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderView {
    id: String,
    name: String,
    provider: &'static str,
    base_url: String,
    models: Vec<String>,
    /// Where its key is: `keychain`, `file`, `environment` or `none`.
    key_source: &'static str,
    /// The old `api` section, not yet saved as a provider.
    legacy: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettings {
    providers: Vec<ProviderView>,
    /// `provider::model` new sessions start with.
    default_model: String,
    context_window: Option<u64>,
    media_images: bool,
    media_pdf: bool,
    /// Tokens the model may think with before answering; `None` is off.
    thinking_budget: Option<u32>,
    /// Model calls per message before the agent stops; 0 is no limit.
    max_steps: usize,
    /// Output tokens per reply.
    max_tokens: u32,
    /// The settings file, for people who want to edit the rest by hand.
    path: PathBuf,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderInput {
    /// Empty for a new provider: one is made from the name.
    #[serde(default)]
    id: String,
    name: String,
    provider: String,
    base_url: String,
    models: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneralInput {
    default_model: String,
    context_window: Option<u64>,
    media_images: bool,
    media_pdf: bool,
    #[serde(default)]
    thinking_budget: Option<u32>,
    #[serde(default)]
    max_steps: Option<usize>,
    #[serde(default)]
    max_tokens: Option<u32>,
}

fn settings_path() -> Result<PathBuf, String> {
    Ok(ant_home()?.join("settings.json"))
}

fn load(path: &Path) -> Result<Settings, String> {
    load_settings_files(Some(path), &[]).map_err(|e| error_chain(&e))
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

fn wire(p: ApiProvider) -> &'static str {
    match p {
        ApiProvider::Anthropic => "anthropic",
        ApiProvider::Openai => "openai",
    }
}

fn parse_wire(name: &str) -> Result<ApiProvider, String> {
    match name {
        "anthropic" => Ok(ApiProvider::Anthropic),
        "openai" => Ok(ApiProvider::Openai),
        other => Err(format!("unknown provider type `{other}`")),
    }
}

fn has_text(v: Option<&String>) -> bool {
    v.is_some_and(|k| !k.trim().is_empty())
}

/// The old `api` section, when it holds anything worth keeping.
fn legacy_view(s: &Settings) -> Option<ProviderView> {
    let key_source = if has_text(s.api.api_key.as_ref()) {
        "file"
    } else if keychain::stored_api_key().is_some() {
        "keychain"
    } else if std::env::var("ANTHROPIC_API_KEY").is_ok_and(|k| !k.trim().is_empty()) {
        "environment"
    } else {
        "none"
    };
    let configured = has_text(s.api.base_url.as_ref()) || s.api.provider == ApiProvider::Openai || key_source != "none";
    configured.then(|| ProviderView {
        id: LEGACY_ID.into(),
        name: String::new(),
        provider: wire(s.api.provider),
        base_url: s.api.base_url.clone().unwrap_or_default(),
        models: s.model.clone().into_iter().collect(),
        key_source,
        legacy: true,
    })
}

#[tauri::command]
pub fn settings_get() -> Result<ModelSettings, String> {
    let path = settings_path()?;
    let s = load(&path)?;
    let (media_images, media_pdf) = s.media.map_or((true, true), ant_core::MediaSettings::flags);
    let mut providers: Vec<ProviderView> = s
        .providers
        .iter()
        .map(|p| ProviderView {
            id: p.id.clone(),
            name: p.name.clone(),
            provider: wire(p.provider),
            base_url: p.base_url.clone().unwrap_or_default(),
            models: p.models.clone(),
            key_source: if has_text(p.api_key.as_ref()) {
                "file"
            } else if keychain::stored_provider_key(&p.id).is_some() {
                "keychain"
            } else {
                "none"
            },
            legacy: false,
        })
        .collect();
    let default_model = match s.active_provider() {
        Some(p) => {
            let model = s.model.clone().filter(|m| p.models.contains(m)).or_else(|| p.models.first().cloned());
            model.map(|m| format!("{}::{m}", p.id)).unwrap_or_default()
        }
        None => match legacy_view(&s) {
            Some(view) => {
                let first = view.models.first().map(|m| format!("{LEGACY_ID}::{m}")).unwrap_or_default();
                providers.push(view);
                first
            }
            None => String::new(),
        },
    };
    Ok(ModelSettings { providers, default_model, context_window: s.context_window, media_images, media_pdf, thinking_budget: s.thinking_budget, max_steps: s.max_steps.unwrap_or(ant_core::agent::DEFAULT_MAX_STEPS), max_tokens: s.max_tokens.unwrap_or(ant_core::agent::DEFAULT_MAX_TOKENS), path })
}

/// A short id from the name, not yet used by another provider.
fn new_id(name: &str, taken: &[String]) -> String {
    let base: String = name
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    let base = if base.is_empty() { "provider".to_owned() } else { base };
    let mut id = base.clone();
    let mut n = 2;
    while taken.contains(&id) {
        id = format!("{base}-{n}");
        n += 1;
    }
    id
}

fn providers_array(map: &mut Map<String, Value>) -> &mut Vec<Value> {
    if !map.get("providers").is_some_and(Value::is_array) {
        map.insert("providers".into(), json!([]));
    }
    map.get_mut("providers").and_then(Value::as_array_mut).expect("just inserted an array")
}

/// Adds or updates a provider; `key`, when given, goes to the credential
/// store. Returns its id.
#[tauri::command]
pub fn provider_save(input: ProviderInput, key: Option<String>) -> Result<String, String> {
    let kind = parse_wire(&input.provider)?;
    let name = input.name.trim();
    if name.is_empty() {
        return Err("give the provider a name".into());
    }
    let mut models: Vec<String> = input.models.iter().map(|m| m.trim().to_owned()).filter(|m| !m.is_empty()).collect();
    models.dedup();
    if models.is_empty() {
        return Err("add at least one model".into());
    }
    let base_url = input.base_url.trim();
    if kind == ApiProvider::Openai && base_url.is_empty() {
        return Err("enter the server's URL".into());
    }
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    let migrating = input.id == LEGACY_ID && map.get("providers").and_then(Value::as_array).is_none_or(|a| a.is_empty());
    let list = providers_array(&mut map);
    let taken: Vec<String> = list.iter().filter_map(|p| p["id"].as_str().map(str::to_owned)).collect();
    let id = if input.id.trim().is_empty() { new_id(name, &taken) } else { input.id.trim().to_owned() };

    let mut entry = Map::new();
    entry.insert("id".into(), json!(id));
    entry.insert("name".into(), json!(name));
    entry.insert("provider".into(), json!(input.provider));
    if !base_url.is_empty() {
        entry.insert("base_url".into(), json!(base_url));
    }
    entry.insert("models".into(), json!(models));
    // A key typed earlier into the file stays until a new one replaces it.
    let old_file_key = list.iter().find(|p| p["id"] == json!(id)).and_then(|p| p.get("api_key").cloned());
    match list.iter_mut().find(|p| p["id"] == json!(id)) {
        Some(existing) => *existing = Value::Object(entry.clone()),
        None => list.push(Value::Object(entry.clone())),
    }

    let typed = key.filter(|k| !k.trim().is_empty());
    let mut legacy_key = None;
    if migrating {
        // The old `api` section becomes this provider; its key comes along.
        let old = map.remove("api");
        legacy_key = old.as_ref().and_then(|a| a["api_key"].as_str()).map(str::to_owned).or_else(keychain::stored_api_key);
        map.insert("default_provider".into(), json!(id));
    } else if let Some(file_key) = old_file_key.filter(|_| typed.is_none())
        && let Some(e) = providers_array(&mut map).iter_mut().find(|p| p["id"] == json!(id)).and_then(Value::as_object_mut)
    {
        e.insert("api_key".into(), file_key);
    }
    if !map.contains_key("default_provider") {
        map.insert("default_provider".into(), json!(id));
    }
    if let Some(k) = typed.or(legacy_key) {
        keychain::store_provider_key(&id, &k).map_err(|e| error_chain(&e))?;
    }
    write_checked(&path, &map)?;
    Ok(id)
}

#[tauri::command]
pub fn provider_remove(id: String) -> Result<(), String> {
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    if id == LEGACY_ID && map.get("providers").and_then(Value::as_array).is_none_or(|a| a.is_empty()) {
        map.remove("api");
        map.remove("model");
        let _ = keychain::delete_api_key();
    } else {
        providers_array(&mut map).retain(|p| p["id"] != json!(id));
        if map.get("default_provider") == Some(&json!(id)) {
            map.remove("default_provider");
            map.remove("model");
        }
    }
    write_checked(&path, &map)?;
    keychain::delete_provider_key(&id).map(|_| ()).map_err(|e| error_chain(&e))
}

/// Removes a provider's stored key (the provider stays).
#[tauri::command]
pub fn provider_key_remove(id: String) -> Result<(), String> {
    if id == LEGACY_ID {
        let _ = keychain::delete_api_key();
    }
    keychain::delete_provider_key(&id).map(|_| ()).map_err(|e| error_chain(&e))
}

/// The default model, context window and attachments.
#[tauri::command]
pub fn settings_put(input: GeneralInput) -> Result<(), String> {
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    if let Some((provider, model)) = input.default_model.split_once("::") {
        if provider != LEGACY_ID || map.get("providers").and_then(Value::as_array).is_some_and(|a| !a.is_empty()) {
            map.insert("default_provider".into(), json!(provider));
        }
        map.insert("model".into(), json!(model));
    }
    match input.context_window {
        Some(w) if w >= 1000 => map.insert("context_window".into(), json!(w)),
        Some(_) => return Err("the context window must be at least 1000 tokens".into()),
        None => map.remove("context_window"),
    };
    map.insert("media".into(), json!({"images": input.media_images, "pdf": input.media_pdf}));
    match input.thinking_budget {
        Some(b) if b >= 1024 => map.insert("thinking_budget".into(), json!(b)),
        Some(_) => return Err("the thinking budget must be at least 1024 tokens".into()),
        None => map.remove("thinking_budget"),
    };
    match input.max_steps {
        Some(n) if n == ant_core::agent::DEFAULT_MAX_STEPS => map.remove("max_steps"),
        Some(n) => map.insert("max_steps".into(), json!(n)),
        None => None,
    };
    match input.max_tokens {
        Some(n) if n == ant_core::agent::DEFAULT_MAX_TOKENS => map.remove("max_tokens"),
        Some(n) if n < 1024 => return Err("the reply length must be at least 1024 tokens".into()),
        Some(n) => map.insert("max_tokens".into(), json!(n)),
        None => None,
    };
    write_checked(&path, &map)
}

/// The key to use for a provider being edited: the one typed, else the
/// one already saved for it.
fn key_for(id: &str, typed: Option<String>, s: &Settings) -> Option<String> {
    if let Some(k) = typed.filter(|k| !k.trim().is_empty()) {
        return Some(k);
    }
    if id == LEGACY_ID && s.providers.is_empty() {
        return s.api.api_key.clone().or_else(keychain::stored_api_key);
    }
    s.providers
        .iter()
        .find(|p| p.id == id)
        .and_then(|p| p.api_key.clone())
        .or_else(|| keychain::stored_provider_key(id))
}

fn entry_from(input: &ProviderInput, key: Option<String>) -> Result<ProviderEntry, String> {
    Ok(ProviderEntry {
        id: input.id.clone(),
        name: input.name.clone(),
        provider: parse_wire(&input.provider)?,
        base_url: Some(input.base_url.trim().to_owned()).filter(|u| !u.is_empty()),
        api_key: key,
        models: input.models.clone(),
    })
}

/// Sends a tiny request to the provider being edited with its first model
/// and returns the model's answer, or why it failed.
#[tauri::command]
pub async fn settings_test(input: ProviderInput, key: Option<String>) -> Result<String, String> {
    let s = load(&settings_path()?)?;
    let key = key_for(&input.id, key, &s);
    let entry = entry_from(&input, key)?;
    let (client, _) = if entry.api_key.is_some() {
        client_from_settings(&entry.api()).map_err(|e| explain(&e))?
    } else {
        provider_client(&entry).map_err(|e| explain(&e))?
    };
    let model = input.models.iter().map(|m| m.trim()).find(|m| !m.is_empty()).ok_or("add a model to test with")?;
    let messages = vec![Message::user_text("Reply with exactly: OK")];
    let request = ModelRequest { model, max_tokens: 256, system: "", messages: &messages, tools: &[], thinking_budget: None };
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

/// The model ids the provider offers (`GET …/models`).
#[tauri::command]
pub async fn models_list(input: ProviderInput, key: Option<String>) -> Result<Vec<String>, String> {
    let s = load(&settings_path()?)?;
    let kind = parse_wire(&input.provider)?;
    let key = key_for(&input.id, key, &s).unwrap_or_default();
    let base = input.base_url.trim().trim_end_matches('/');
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

/// The user's permission rules, start mode and hooks, as written in their settings file.
#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RulesSettings {
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
    /// `default`, `accept-edits`, `plan` or `auto`.
    #[serde(default)]
    mode: String,
    /// Keep "always allow" answers between sessions. On unless turned off.
    #[serde(default = "yes")]
    remember_approvals: bool,
    #[serde(default)]
    pre_tool: Vec<HookView>,
    #[serde(default)]
    post_tool: Vec<HookView>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HookView {
    /// Tool-name regex; empty matches every tool.
    #[serde(default)]
    matcher: String,
    command: String,
    #[serde(default)]
    timeout_secs: Option<u64>,
}

fn strings(v: Option<&Value>) -> Vec<String> {
    v.and_then(Value::as_array)
        .map(|a| a.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default()
}

fn hooks_of(v: Option<&Value>) -> Vec<HookView> {
    v.and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .map(|h| HookView {
                    matcher: h.get("matcher").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    command: h.get("command").and_then(Value::as_str).unwrap_or_default().to_owned(),
                    timeout_secs: h.get("timeout_secs").and_then(Value::as_u64),
                })
                .collect()
        })
        .unwrap_or_default()
}

fn rules_from(map: &Map<String, Value>) -> RulesSettings {
    let perms = map.get("permissions");
    let hooks = map.get("hooks");
    RulesSettings {
        allow: strings(perms.and_then(|p| p.get("allow"))),
        deny: strings(perms.and_then(|p| p.get("deny"))),
        mode: map.get("mode").and_then(Value::as_str).unwrap_or("default").to_owned(),
        remember_approvals: map.get("remember_approvals").and_then(Value::as_bool).unwrap_or(true),
        pre_tool: hooks_of(hooks.and_then(|h| h.get("pre_tool"))),
        post_tool: hooks_of(hooks.and_then(|h| h.get("post_tool"))),
    }
}

/// Puts the rules into the file's JSON, leaving every other setting as it is.
fn apply_rules(map: &mut Map<String, Value>, input: &RulesSettings) -> Result<(), String> {
    let clean = |list: &[String]| -> Vec<String> {
        list.iter().map(|r| r.trim().to_owned()).filter(|r| !r.is_empty()).collect()
    };
    let (allow, deny) = (clean(&input.allow), clean(&input.deny));
    if allow.is_empty() && deny.is_empty() {
        map.remove("permissions");
    } else {
        map.insert("permissions".into(), json!({ "allow": allow, "deny": deny }));
    }
    match input.mode.as_str() {
        "" | "default" => {
            map.remove("mode");
        }
        m if ant_core::policy::PermissionMode::parse(m).is_some() => {
            map.insert("mode".into(), json!(m));
        }
        m => return Err(format!("unknown permission mode `{m}`")),
    }
    if input.remember_approvals {
        map.remove("remember_approvals");
    } else {
        map.insert("remember_approvals".into(), json!(false));
    }
    let hooks = |list: &[HookView]| -> Vec<Value> {
        list.iter()
            .filter(|h| !h.command.trim().is_empty())
            .map(|h| {
                let mut o = Map::new();
                if !h.matcher.trim().is_empty() {
                    o.insert("matcher".into(), json!(h.matcher.trim()));
                }
                o.insert("command".into(), json!(h.command.trim()));
                if let Some(t) = h.timeout_secs {
                    o.insert("timeout_secs".into(), json!(t));
                }
                Value::Object(o)
            })
            .collect()
    };
    let (pre, post) = (hooks(&input.pre_tool), hooks(&input.post_tool));
    let mut h = Map::new();
    if !pre.is_empty() {
        h.insert("pre_tool".into(), Value::Array(pre));
    }
    if !post.is_empty() {
        h.insert("post_tool".into(), Value::Array(post));
    }
    if h.is_empty() {
        map.remove("hooks");
    } else {
        map.insert("hooks".into(), Value::Object(h));
    }
    Ok(())
}

#[tauri::command]
pub fn rules_read() -> Result<RulesSettings, String> {
    Ok(rules_from(&read_raw(&settings_path()?)?))
}

/// Saves the rules; refused (with the reason) if ant could not load them, e.g. a bad rule or regex.
#[tauri::command]
pub fn rules_save(input: RulesSettings) -> Result<(), String> {
    let path = settings_path()?;
    let mut map = read_raw(&path)?;
    apply_rules(&mut map, &input)?;
    write_checked(&path, &map)
}

/// One remembered "always allow" answer, for the settings page.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GrantView {
    /// Sent back as it is to forget this answer.
    grant: Grant,
    /// What it allows, in words.
    label: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkspaceGrants {
    /// The project folder the answers were given in.
    workspace: String,
    grants: Vec<GrantView>,
}

fn grant_store() -> Result<GrantStore, String> {
    Ok(GrantStore::in_home(&ant_home()?))
}

/// What the user chose "always allow" for, per project folder.
#[tauri::command]
pub fn grants_list() -> Result<Vec<WorkspaceGrants>, String> {
    Ok(grant_store()?
        .all()
        .into_iter()
        .map(|w| WorkspaceGrants {
            workspace: w.workspace,
            grants: w.grants.into_iter().map(|g| GrantView { label: g.describe(), grant: g }).collect(),
        })
        .collect())
}

/// Forgets one answer; new conversations ask again.
#[tauri::command]
pub fn grants_revoke(workspace: String, grant: Grant) -> Result<(), String> {
    grant_store()?.remove(&workspace, &grant).map_err(|e| format!("could not update the remembered approvals: {e}"))
}

/// Forgets every answer.
#[tauri::command]
pub fn grants_clear() -> Result<(), String> {
    grant_store()?.clear().map_err(|e| format!("could not clear the remembered approvals: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembering_approvals_is_written_only_when_off() {
        let mut map = Map::new();
        let mut input = RulesSettings { remember_approvals: false, ..Default::default() };
        apply_rules(&mut map, &input).unwrap();
        assert_eq!(map["remember_approvals"], json!(false));
        assert!(!rules_from(&map).remember_approvals);
        input.remember_approvals = true;
        apply_rules(&mut map, &input).unwrap();
        assert!(!map.contains_key("remember_approvals"), "on is the default, so it is not written");
        assert!(rules_from(&map).remember_approvals);
    }

    #[test]
    fn rules_round_trip_and_bad_rules_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"model":"m","permissions":{"allow":["shell(cargo *)"]}}"#).unwrap();
        let mut map = read_raw(&path).unwrap();
        let input = RulesSettings {
            allow: vec!["shell(cargo *)".into(), "  ".into()],
            deny: vec!["write(.env)".into()],
            mode: "accept-edits".into(),
            remember_approvals: true,
            pre_tool: vec![],
            post_tool: vec![HookView { matcher: "write_file".into(), command: "cargo fmt".into(), timeout_secs: None }],
        };
        apply_rules(&mut map, &input).unwrap();
        write_checked(&path, &map).unwrap();
        let back = rules_from(&read_raw(&path).unwrap());
        assert_eq!(back.allow, ["shell(cargo *)"]);
        assert_eq!(back.deny, ["write(.env)"]);
        assert_eq!(back.mode, "accept-edits");
        assert_eq!(back.post_tool[0].command, "cargo fmt");
        assert_eq!(read_raw(&path).unwrap()["model"], "m", "other settings are kept");

        let mut map = read_raw(&path).unwrap();
        apply_rules(&mut map, &RulesSettings { allow: vec!["nonsense".into()], ..Default::default() }).unwrap();
        assert!(write_checked(&path, &map).unwrap_err().contains("would not load"));
        let mut map = read_raw(&path).unwrap();
        let bad_hook = RulesSettings {
            pre_tool: vec![HookView { matcher: "(".into(), command: "x".into(), timeout_secs: None }],
            ..Default::default()
        };
        apply_rules(&mut map, &bad_hook).unwrap();
        assert!(write_checked(&path, &map).is_err(), "a bad matcher regex is refused");
        assert_eq!(rules_from(&read_raw(&path).unwrap()).deny, ["write(.env)"], "the file is unchanged");
    }

    #[test]
    fn saving_keeps_unrelated_settings_and_refuses_broken_ones() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"permissions":{"allow":["shell(cargo *)"]},"api":{"api_key":"x"},"hooks":{}}"#).unwrap();
        let mut map = read_raw(&path).unwrap();
        providers_array(&mut map).push(json!({"id": "a", "models": ["m"]}));
        map.insert("model".into(), json!("m"));
        write_checked(&path, &map).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["permissions"]["allow"][0], "shell(cargo *)");
        assert_eq!(saved["providers"][0]["id"], "a");
        assert_eq!(saved["api"]["api_key"], "x");

        // A value ant would reject is never written.
        providers_array(&mut map).push(json!({"id": "a"}));
        assert!(write_checked(&path, &map).is_err());
        let still: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(still["providers"].as_array().unwrap().len(), 1);
        assert!(!path.with_extension("json.tmp").exists());
    }

    #[test]
    fn ids_come_from_the_name_and_stay_unique() {
        assert_eq!(new_id("DeepSeek", &[]), "deepseek");
        assert_eq!(new_id("LM Studio!", &[]), "lm-studio");
        assert_eq!(new_id("DeepSeek", &["deepseek".into()]), "deepseek-2");
        assert_eq!(new_id("ไทย", &[]), "provider");
    }
}
