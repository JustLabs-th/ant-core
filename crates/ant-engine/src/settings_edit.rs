//! What the Settings page edits in `settings.json` (it started as the "Model & API" section): the model
//! section, the permission rules and hooks, and the remembered "always allow" answers.
//!
//! The "Model & API" section. ant-queen is the only model backend, so there is
//! nothing to register here: the page offers the default model and the limits that apply to a
//! reply. Everything else in `~/.ant/settings.json` is kept as it is.

use std::path::{Path, PathBuf};

use ant_core::{Grant, GrantStore, Settings, error_chain, load_settings_files};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelSettings {
    /// The model new sessions start with; empty means ant-queen's default for the person.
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

fn settings_path(home: &Path) -> PathBuf {
    home.join("settings.json")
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

pub fn get(home: &Path) -> Result<ModelSettings, String> {
    let path = settings_path(home);
    let s = load(&path)?;
    let (media_images, media_pdf) = s.media.map_or((true, true), ant_core::MediaSettings::flags);
    let default_model = s.model.clone().unwrap_or_default();
    Ok(ModelSettings { default_model, context_window: s.context_window, media_images, media_pdf, thinking_budget: s.thinking_budget, max_steps: s.max_steps.unwrap_or(ant_core::agent::DEFAULT_MAX_STEPS), max_tokens: s.max_tokens.unwrap_or(ant_core::agent::DEFAULT_MAX_TOKENS), path })
}

/// The default model, context window and attachments.
pub fn put(home: &Path, input: &GeneralInput) -> Result<(), String> {
    let path = settings_path(home);
    let mut map = read_raw(&path)?;
    match input.default_model.trim() {
        "" => map.remove("model"),
        model => map.insert("model".into(), json!(model)),
    };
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

pub fn rules_read(home: &Path) -> Result<RulesSettings, String> {
    Ok(rules_from(&read_raw(&settings_path(home))?))
}

/// Saves the rules; refused (with the reason) if ant could not load them, e.g. a bad rule or regex.
pub fn rules_save(home: &Path, input: &RulesSettings) -> Result<(), String> {
    let path = settings_path(home);
    let mut map = read_raw(&path)?;
    apply_rules(&mut map, input)?;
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

fn grant_store(home: &Path) -> GrantStore {
    GrantStore::in_home(home)
}

/// What the user chose "always allow" for, per project folder.
pub fn grants_list(home: &Path) -> Vec<WorkspaceGrants> {
    grant_store(home)
        .all()
        .into_iter()
        .map(|w| WorkspaceGrants {
            workspace: w.workspace,
            grants: w.grants.into_iter().map(|g| GrantView { label: g.describe(), grant: g }).collect(),
        })
        .collect()
}

/// Forgets one answer; new conversations ask again.
pub fn grants_revoke(home: &Path, workspace: &str, grant: &Grant) -> Result<(), String> {
    grant_store(home).remove(workspace, grant).map_err(|e| format!("could not update the remembered approvals: {e}"))
}

/// Forgets every answer.
pub fn grants_clear(home: &Path) -> Result<(), String> {
    grant_store(home).clear().map_err(|e| format!("could not clear the remembered approvals: {e}"))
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
        std::fs::write(&path, r#"{"permissions":{"allow":["shell(cargo *)"]},"hooks":{}}"#).unwrap();
        let mut map = read_raw(&path).unwrap();
        map.insert("model".into(), json!("m"));
        write_checked(&path, &map).unwrap();
        let saved: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(saved["permissions"]["allow"][0], "shell(cargo *)");
        assert_eq!(saved["model"], "m");

        // A value ant would reject is never written.
        map.insert("context_window".into(), json!("lots"));
        assert!(write_checked(&path, &map).is_err());
        let still: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert!(still.get("context_window").is_none());
        assert!(!path.with_extension("json.tmp").exists());
    }
}
