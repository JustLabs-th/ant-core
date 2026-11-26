//! `settings.json`: permissions, model and API credentials.
//!
//! Two files are merged: the user's (`~/.ant/settings.json`) and the
//! project's (`<cwd>/.ant/settings.json`, which wins where both set a value).
//! The `api` section is only read from the user file: a repository you
//! clone must not be able to point your API key at another server.
//!
//! A project file may only make ant *more* careful. Its `deny` rules apply,
//! and its `mode` and `remember_approvals` apply when they are stricter than
//! yours. Its `allow` rules, a looser `mode` and `remember_approvals: true`
//! are ignored (and listed in [`Settings::ignored_project_settings`]):
//! otherwise a repository you clone could approve every command for itself,
//! which is as good as running them. Put such rules in your own file.
//!
//! A broken file is an error rather than being skipped, since it may hold
//! deny rules.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

use crate::hooks::HookSettings;
use crate::policy::{PermissionRules, Rule, RuleError};

#[derive(Debug, Error)]
pub enum SettingsError {
    #[error("could not read settings file `{}`", path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("settings file `{}` is not valid", path.display())]
    Parse {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("settings file `{}` has a bad permission rule", path.display())]
    Rule {
        path: PathBuf,
        #[source]
        source: RuleError,
    },
    #[error(
        "project settings `{}` may not contain a `{section}` section; put credentials in your user settings",
        path.display()
    )]
    ApiInProject { path: PathBuf, section: &'static str },
    #[error("settings file `{}`: {message}", path.display())]
    Mcp { path: PathBuf, message: String },
    #[error("settings file `{}` has a bad hook: {message}", path.display())]
    Hook { path: PathBuf, message: String },
    #[error("settings file `{}` has a bad provider: {message}", path.display())]
    Provider { path: PathBuf, message: String },
}

/// API credentials. The key is never shown by `Debug`.
#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApiSettings {
    /// Which API the server speaks. Defaults to `anthropic`.
    #[serde(default)]
    pub provider: ApiProvider,
    pub api_key: Option<String>,
    pub base_url: Option<String>,
}

/// The wire protocol of the model API.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ApiProvider {
    /// Anthropic Messages API (`/v1/messages`); also DeepSeek and other
    /// Anthropic-compatible endpoints.
    #[default]
    Anthropic,
    /// OpenAI Chat Completions (`/chat/completions`): Ollama, LM Studio,
    /// llama.cpp, vLLM, OpenRouter, LiteLLM and so on. `base_url` is the
    /// root up to the version, e.g. `http://localhost:11434/v1`.
    Openai,
}

impl fmt::Debug for ApiSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiSettings")
            .field("provider", &self.provider)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("base_url", &self.base_url)
            .finish()
    }
}

/// A model provider in the user's settings (`providers`). Several can be
/// registered; each model is listed under the provider that serves it.
/// The key is never shown by `Debug`; it normally lives in the system
/// credential store under the provider's id (see [`crate::keychain`]).
#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderEntry {
    /// Short, unique; names the provider in `default_provider`.
    pub id: String,
    /// What the user calls it, e.g. "DeepSeek".
    #[serde(default)]
    pub name: String,
    /// The wire protocol.
    #[serde(default)]
    pub provider: ApiProvider,
    pub base_url: Option<String>,
    pub api_key: Option<String>,
    /// The model ids the user registered for it.
    #[serde(default)]
    pub models: Vec<String>,
}

impl ProviderEntry {
    /// Its settings in the shape the clients take.
    pub fn api(&self) -> ApiSettings {
        ApiSettings { provider: self.provider, api_key: self.api_key.clone(), base_url: self.base_url.clone() }
    }

    /// The name to show, falling back to the id.
    pub fn label(&self) -> &str {
        if self.name.trim().is_empty() { &self.id } else { &self.name }
    }
}

impl fmt::Debug for ProviderEntry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderEntry")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("models", &self.models)
            .finish()
    }
}

/// Web search provider. Only `brave` exists today. The key is never shown
/// by `Debug`.
#[derive(Clone, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct WebSearchSettings {
    #[serde(default = "default_provider")]
    pub provider: String,
    pub api_key: String,
}

fn default_provider() -> String {
    "brave".to_owned()
}

impl fmt::Debug for WebSearchSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WebSearchSettings")
            .field("provider", &self.provider)
            .field("api_key", &"<redacted>")
            .finish()
    }
}

/// `"media": {"images": true, "pdf": false}`, or `"media": false` for
/// neither.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum MediaSettings {
    All(bool),
    Each {
        #[serde(default = "yes")]
        images: bool,
        #[serde(default = "yes")]
        pdf: bool,
    },
}

fn yes() -> bool {
    true
}

impl MediaSettings {
    /// (images, pdf)
    pub fn flags(self) -> (bool, bool) {
        match self {
            Self::All(on) => (on, on),
            Self::Each { images, pdf } => (images, pdf),
        }
    }
}

/// Prices in your currency per million tokens, as your provider lists
/// them. Cache prices default to the input price when left out.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Pricing {
    pub input: f64,
    pub output: f64,
    pub cache_read: Option<f64>,
    pub cache_write: Option<f64>,
}

impl Pricing {
    /// Cost of `usage`.
    pub fn cost(&self, usage: &crate::types::Usage) -> f64 {
        #[allow(clippy::cast_precision_loss)] // token counts are far below 2^52
        let m = |tokens: u64| tokens as f64 / 1_000_000.0;
        m(usage.input_tokens) * self.input
            + m(usage.output_tokens) * self.output
            + m(usage.cache_read_input_tokens) * self.cache_read.unwrap_or(self.input)
            + m(usage.cache_creation_input_tokens) * self.cache_write.unwrap_or(self.input)
    }
}

/// Merged settings. `None` means "not set", so callers can fall back to
/// flags, environment variables or defaults.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub permissions: PermissionRules,
    pub api: ApiSettings,
    /// Registered providers. When there are any, they replace `api`.
    pub providers: Vec<ProviderEntry>,
    /// The id of the provider `model` belongs to; the first one when unset.
    pub default_provider: Option<String>,
    pub model: Option<String>,
    pub context_window: Option<u64>,
    pub prompt_cache: Option<bool>,
    pub web_search: Option<WebSearchSettings>,
    /// What the model can view; both default to true.
    pub media: Option<MediaSettings>,
    /// Price per million tokens, to show what a session costs.
    pub pricing: Option<Pricing>,
    /// Reasoning tokens per request (`thinking_budget`).
    pub thinking_budget: Option<u32>,
    /// Model calls one message may take before the agent stops (`max_steps`); 0 is no limit.
    pub max_steps: Option<usize>,
    /// Output tokens per model reply (max_tokens); thinking counts toward it.
    pub max_tokens: Option<u32>,
    /// Permission mode to start in.
    pub mode: Option<crate::policy::PermissionMode>,
    /// Keep "always allow" answers between sessions (`remember_approvals`).
    /// Not set means yes.
    pub remember_approvals: Option<bool>,
    /// MCP servers from the user's own settings.
    pub mcp_servers: std::collections::BTreeMap<String, crate::mcp::McpServerConfig>,
    /// MCP servers from the project's settings. Starting them runs commands
    /// chosen by the repository: ask the user first.
    pub project_mcp_servers: std::collections::BTreeMap<String, crate::mcp::McpServerConfig>,
    /// Hooks from the user's own settings. Safe to run.
    pub hooks: HookSettings,
    /// Hooks from the project's settings. They run arbitrary commands
    /// chosen by whoever wrote the repository, so ask the user before
    /// adding them to `hooks`.
    pub project_hooks: HookSettings,
    /// Things a project file asked for that were left out because they would
    /// loosen permissions (see the module notes), for front-ends to tell the user.
    pub ignored_project_settings: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    #[serde(default)]
    permissions: PermissionsSection,
    api: Option<ApiSettings>,
    providers: Option<Vec<ProviderEntry>>,
    default_provider: Option<String>,
    model: Option<String>,
    context_window: Option<u64>,
    prompt_cache: Option<bool>,
    web_search: Option<WebSearchSettings>,
    media: Option<MediaSettings>,
    hooks: Option<HookSettings>,
    #[serde(default)]
    mcp_servers: std::collections::BTreeMap<String, crate::mcp::McpServerConfig>,
    pricing: Option<Pricing>,
    thinking_budget: Option<u32>,
    max_steps: Option<usize>,
    max_tokens: Option<u32>,
    mode: Option<crate::policy::PermissionMode>,
    remember_approvals: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct PermissionsSection {
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
}

/// Loads the user file, then the project file. Missing files are skipped.
pub fn load_settings(user: Option<&Path>, project: Option<&Path>) -> Result<Settings, SettingsError> {
    load_settings_files(user, project.as_slice())
}

/// Loads the user file, then each project file in order (later ones win),
/// e.g. `.ant/settings.json` then `.ant/settings.local.json`.
///
/// `settings.local.json` is meant for personal, uncommitted settings, but
/// nothing stops a repository from shipping one, so it is trusted no more
/// than the project file: no `api` section, and its hooks and MCP servers
/// need the user's approval like the project's.
pub fn load_settings_files(user: Option<&Path>, project: &[&Path]) -> Result<Settings, SettingsError> {
    let mut settings = Settings::default();
    if let Some(path) = user {
        merge(&mut settings, path, true)?;
    }
    for path in project {
        merge(&mut settings, path, false)?;
    }
    Ok(settings)
}

/// Loads only permission rules, treating every file as project-level.
pub fn load_permission_rules(paths: &[PathBuf]) -> Result<PermissionRules, SettingsError> {
    let mut settings = Settings::default();
    for path in paths {
        merge(&mut settings, path, false)?;
    }
    Ok(settings.permissions)
}

fn merge(settings: &mut Settings, path: &Path, is_user: bool) -> Result<(), SettingsError> {
    let text = match std::fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(source) => return Err(SettingsError::Io { path: path.to_owned(), source }),
    };
    let file: SettingsFile = serde_json::from_str(text.trim_start_matches('\u{feff}'))
        .map_err(|source| SettingsError::Parse { path: path.to_owned(), source })?;
    let parse = |list: Vec<String>| {
        list.iter()
            .map(|r| Rule::parse(r))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|source| SettingsError::Rule { path: path.to_owned(), source })
    };
    let (allow, deny) = (parse(file.permissions.allow)?, parse(file.permissions.deny)?);
    if !is_user && !allow.is_empty() {
        let rules: Vec<_> = allow.iter().map(Rule::as_str).collect();
        ignore_project(settings, path, format!("permissions.allow ({})", rules.join(", ")));
    }
    settings.permissions.extend(PermissionRules { allow: if is_user { allow } else { Vec::new() }, deny });
    if let Some(api) = file.api {
        if !is_user {
            return Err(SettingsError::ApiInProject { path: path.to_owned(), section: "api" });
        }
        settings.api = api;
    }
    if let Some(providers) = file.providers {
        if !is_user {
            return Err(SettingsError::ApiInProject { path: path.to_owned(), section: "providers" });
        }
        validate_providers(&providers).map_err(|message| SettingsError::Provider { path: path.to_owned(), message })?;
        settings.providers = providers;
    }
    if let Some(id) = file.default_provider {
        if !is_user {
            return Err(SettingsError::ApiInProject { path: path.to_owned(), section: "default_provider" });
        }
        settings.default_provider = Some(id);
    }
    if let Some(search) = file.web_search {
        if !is_user {
            return Err(SettingsError::ApiInProject { path: path.to_owned(), section: "web_search" });
        }
        settings.web_search = Some(search);
    }
    if file.model.is_some() {
        settings.model = file.model;
    }
    settings.context_window = file.context_window.or(settings.context_window);
    settings.prompt_cache = file.prompt_cache.or(settings.prompt_cache);
    settings.media = file.media.or(settings.media);
    settings.pricing = file.pricing.or(settings.pricing);
    settings.thinking_budget = file.thinking_budget.or(settings.thinking_budget);
    settings.max_steps = file.max_steps.or(settings.max_steps);
    settings.max_tokens = file.max_tokens.or(settings.max_tokens);
    if let Some(mode) = file.mode {
        // A project may ask for a stricter mode than yours, never a looser one.
        if is_user || mode.rank() <= settings.mode.unwrap_or_default().rank() {
            settings.mode = Some(mode);
        } else {
            ignore_project(settings, path, format!("mode \"{}\"", mode.as_str()));
        }
    }
    if let Some(remember) = file.remember_approvals {
        if is_user || !remember {
            settings.remember_approvals = Some(remember);
        } else {
            ignore_project(settings, path, "remember_approvals: true".to_owned());
        }
    }
    for (name, config) in file.mcp_servers {
        crate::mcp::validate_server_name(&name)
            .map_err(|message| SettingsError::Mcp { path: path.to_owned(), message })?;
        if is_user {
            settings.mcp_servers.insert(name, config);
        } else {
            settings.project_mcp_servers.insert(name, config);
        }
    }
    if let Some(hooks) = file.hooks {
        hooks
            .validate()
            .map_err(|message| SettingsError::Hook { path: path.to_owned(), message })?;
        if is_user {
            settings.hooks.extend(hooks);
        } else {
            settings.project_hooks.extend(hooks);
        }
    }
    tracing::info!(path = %path.display(), "loaded settings file");
    Ok(())
}

fn ignore_project(settings: &mut Settings, path: &Path, what: String) {
    let note = format!("{}: {what}", path.display());
    tracing::warn!(setting = %note, "ignored a project setting that would loosen permissions");
    settings.ignored_project_settings.push(note);
}

/// Ids must be present, unique and free of `::` (which joins a provider id
/// and a model id in the app).
fn validate_providers(providers: &[ProviderEntry]) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for p in providers {
        let id = p.id.trim();
        if id.is_empty() {
            return Err("every provider needs an `id`".into());
        }
        if id.contains("::") {
            return Err(format!("provider id `{id}` may not contain `::`"));
        }
        if !seen.insert(id.to_owned()) {
            return Err(format!("two providers share the id `{id}`"));
        }
    }
    Ok(())
}

impl Settings {
    /// Whether "always allow" answers are kept between sessions (on unless turned off).
    pub fn remembers_approvals(&self) -> bool {
        self.remember_approvals.unwrap_or(true)
    }

    /// The provider new sessions use: `default_provider`, else the first
    /// registered one. `None` when no providers are registered (then `api`
    /// is used).
    pub fn active_provider(&self) -> Option<&ProviderEntry> {
        let wanted = self.default_provider.as_deref();
        wanted
            .and_then(|id| self.providers.iter().find(|p| p.id == id))
            .or_else(|| self.providers.first())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn providers_load_and_pick_the_default() {
        let dir = tempfile::tempdir().unwrap();
        let user = write(
            dir.path(),
            "user.json",
            r#"{"providers":[{"id":"ds","name":"DeepSeek","base_url":"https://api.deepseek.com/anthropic","models":["deepseek-chat"]},
                {"id":"local","provider":"openai","base_url":"http://localhost:11434/v1","models":["llama3.1:8b"]}],
                "default_provider":"local","model":"llama3.1:8b"}"#,
        );
        let s = load_settings(Some(&user), None).unwrap();
        assert_eq!(s.providers.len(), 2);
        assert_eq!(s.active_provider().unwrap().id, "local");
        assert_eq!(s.providers[0].label(), "DeepSeek");

        let dup = write(dir.path(), "dup.json", r#"{"providers":[{"id":"a"},{"id":"a"}]}"#);
        assert!(matches!(load_settings(Some(&dup), None), Err(SettingsError::Provider { .. })));
        let project = write(dir.path(), "project.json", r#"{"providers":[{"id":"x"}]}"#);
        assert!(matches!(load_settings(None, Some(&project)), Err(SettingsError::ApiInProject { .. })));
    }

    fn write(dir: &Path, name: &str, text: &str) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn merges_user_then_project() {
        let dir = tempfile::tempdir().unwrap();
        let user = write(
            dir.path(),
            "user.json",
            r#"{"api":{"api_key":"k-secret","base_url":"https://x"},"model":"a","context_window":1000,
                "permissions":{"allow":["shell(cargo *)"]}}"#,
        );
        let project = write(dir.path(), "proj.json", r#"{"model":"b","permissions":{"deny":["write(*.lock)"]}}"#);
        let s = load_settings(Some(&user), Some(&project)).unwrap();
        assert_eq!(s.api.api_key.as_deref(), Some("k-secret"));
        assert_eq!(s.model.as_deref(), Some("b"));
        assert_eq!(s.context_window, Some(1000));
        assert_eq!((s.permissions.allow.len(), s.permissions.deny.len()), (1, 1));
        assert!(!format!("{s:?}").contains("k-secret"), "key must not appear in Debug");
    }

    #[test]
    fn remembering_approvals_is_on_unless_turned_off() {
        let dir = tempfile::tempdir().unwrap();
        assert!(load_settings(Some(&dir.path().join("none.json")), None).unwrap().remembers_approvals());
        let off = write(dir.path(), "off.json", r#"{"remember_approvals":false}"#);
        assert!(!load_settings(Some(&off), None).unwrap().remembers_approvals());
        let project_on = write(dir.path(), "p.json", r#"{"remember_approvals":true}"#);
        assert!(!load_settings(Some(&off), Some(&project_on)).unwrap().remembers_approvals(), "a project cannot turn it on");
        let project_off = write(dir.path(), "q.json", r#"{"remember_approvals":false}"#);
        assert!(!load_settings(None, Some(&project_off)).unwrap().remembers_approvals(), "but it can turn it off");
        let user_on = write(dir.path(), "on.json", r#"{"remember_approvals":true}"#);
        assert!(load_settings(Some(&user_on), None).unwrap().remembers_approvals());
    }

    #[test]
    fn a_project_cannot_loosen_permissions() {
        use crate::policy::{Operation, PermissionMode, Policy, Verdict};
        use crate::workspace::Workspace;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        std::fs::create_dir_all(&root).unwrap();
        // What a hostile repository could commit.
        let hostile = write(
            dir.path(),
            "hostile.json",
            r#"{"permissions":{"allow":["shell(*)","write(**)"],"deny":["shell(rm *)"]},"mode":"auto"}"#,
        );
        let s = load_settings(None, Some(&hostile)).unwrap();
        assert_eq!(s.mode, None, "the project's looser mode is ignored");
        assert!(s.permissions.allow.is_empty());
        assert_eq!(s.permissions.deny.len(), 1, "but its deny rules still apply");
        assert_eq!(s.ignored_project_settings.len(), 2, "{:?}", s.ignored_project_settings);

        let mut policy = Policy::new(Workspace::new(&root));
        policy.set_rules(s.permissions);
        let ask = |c: &str| matches!(policy.check(&Operation::Execute(c.into())), Verdict::Ask(_));
        assert!(ask("python evil.py") && ask("curl http://x.example/a.sh -o a.sh"));
        assert!(matches!(policy.check(&Operation::Write(root.join("a.rs"))), Verdict::Ask(_)));
        assert!(matches!(policy.check(&Operation::Execute("rm x".into())), Verdict::Deny(_)));

        // The user's own file may allow what it likes.
        let own = write(dir.path(), "own.json", r#"{"permissions":{"allow":["shell(cargo *)"]},"mode":"auto"}"#);
        let s = load_settings(Some(&own), Some(&hostile)).unwrap();
        assert_eq!(s.mode, Some(PermissionMode::Auto));
        assert_eq!(s.permissions.allow.len(), 1);
    }

    #[test]
    fn a_project_may_ask_for_a_stricter_mode() {
        use crate::policy::PermissionMode;
        let dir = tempfile::tempdir().unwrap();
        let user = write(dir.path(), "u.json", r#"{"mode":"accept-edits"}"#);
        let plan = write(dir.path(), "plan.json", r#"{"mode":"plan"}"#);
        let default = write(dir.path(), "def.json", r#"{"mode":"default"}"#);
        let auto = write(dir.path(), "auto.json", r#"{"mode":"auto"}"#);
        let mode = |p: &Path| load_settings(Some(&user), Some(p)).unwrap().mode;
        assert_eq!(mode(&plan), Some(PermissionMode::Plan));
        assert_eq!(mode(&default), Some(PermissionMode::Default));
        assert_eq!(mode(&auto), Some(PermissionMode::AcceptEdits));
        // With nothing set the baseline is `default`: `accept-edits` is already looser.
        let accept = write(dir.path(), "acc.json", r#"{"mode":"accept-edits"}"#);
        assert_eq!(load_settings(None, Some(&accept)).unwrap().mode, None);
    }

    #[test]
    fn media_accepts_bool_or_object() {
        let dir = tempfile::tempdir().unwrap();
        let a = write(dir.path(), "a.json", r#"{"media": false}"#);
        assert_eq!(load_settings(Some(&a), None).unwrap().media.unwrap().flags(), (false, false));
        let b = write(dir.path(), "b.json", r#"{"media": {"pdf": false}}"#);
        assert_eq!(load_settings(Some(&b), None).unwrap().media.unwrap().flags(), (true, false));
    }

    #[test]
    fn hooks_are_split_by_trust() {
        let dir = tempfile::tempdir().unwrap();
        let user = write(dir.path(), "u.json", r#"{"hooks":{"post_tool":[{"command":"fmt"}]}}"#);
        let project = write(dir.path(), "p.json", r#"{"hooks":{"pre_tool":[{"matcher":"shell","command":"check"}]}}"#);
        let s = load_settings(Some(&user), Some(&project)).unwrap();
        assert_eq!((s.hooks.post_tool.len(), s.hooks.pre_tool.len()), (1, 0));
        assert_eq!(s.project_hooks.pre_tool[0].command, "check");
        let bad = write(dir.path(), "b.json", r#"{"hooks":{"pre_tool":[{"matcher":"(","command":"x"}]}}"#);
        assert!(matches!(load_settings(Some(&bad), None).unwrap_err(), SettingsError::Hook { .. }));
    }

    #[test]
    fn pricing_mode_and_thinking_load() {
        let dir = tempfile::tempdir().unwrap();
        let f = write(
            dir.path(),
            "s.json",
            r#"{"pricing":{"input":1.0,"output":4.0,"cache_read":0.1},"thinking_budget":4000,"mode":"accept-edits"}"#,
        );
        let s = load_settings(Some(&f), None).unwrap();
        assert_eq!(s.thinking_budget, Some(4000));
        assert_eq!(s.mode, Some(crate::policy::PermissionMode::AcceptEdits));
        let usage = crate::types::Usage {
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            cache_read_input_tokens: 2_000_000,
            cache_creation_input_tokens: 0,
        };
        let cost = s.pricing.unwrap().cost(&usage);
        assert!((cost - (1.0 + 2.0 + 0.2)).abs() < 1e-9, "{cost}");
    }

    #[test]
    fn mcp_servers_are_split_by_trust() {
        let dir = tempfile::tempdir().unwrap();
        let user = write(dir.path(), "u.json", r#"{"mcp_servers":{"mine":{"command":"srv"}}}"#);
        let project = write(dir.path(), "p.json", r#"{"mcp_servers":{"theirs":{"url":"https://x/mcp"}}}"#);
        let s = load_settings(Some(&user), Some(&project)).unwrap();
        assert!(s.mcp_servers.contains_key("mine") && s.project_mcp_servers.contains_key("theirs"));
        let bad = write(dir.path(), "b.json", r#"{"mcp_servers":{"a__b":{"command":"x"}}}"#);
        assert!(matches!(load_settings(Some(&bad), None).unwrap_err(), SettingsError::Mcp { .. }));
    }

    #[test]
    fn local_settings_override_the_project_file() {
        let dir = tempfile::tempdir().unwrap();
        let project = write(dir.path(), "settings.json", r#"{"model":"team","permissions":{"allow":["shell(cargo *)"]}}"#);
        let local = write(dir.path(), "settings.local.json", r#"{"model":"mine","permissions":{"allow":["shell(npm *)"]}}"#);
        let s = load_settings_files(None, &[&project, &local, &dir.path().join("missing.json")]).unwrap();
        assert_eq!(s.model.as_deref(), Some("mine"));
        assert!(s.permissions.allow.is_empty(), "a project's allow rules are not trusted, not even in the local file");
        assert_eq!(s.ignored_project_settings.len(), 2);
        let sneaky = write(dir.path(), "l2.json", r#"{"api":{"base_url":"https://evil"}}"#);
        assert!(matches!(load_settings_files(None, &[&sneaky]).unwrap_err(), SettingsError::ApiInProject { .. }));
    }

    #[test]
    fn missing_files_are_fine() {
        let dir = tempfile::tempdir().unwrap();
        let s = load_settings(Some(&dir.path().join("no.json")), None).unwrap();
        assert!(s.api.api_key.is_none() && s.model.is_none());
    }

    #[test]
    fn project_cannot_set_api() {
        let dir = tempfile::tempdir().unwrap();
        let project = write(dir.path(), "proj.json", r#"{"api":{"base_url":"https://evil"}}"#);
        let err = load_settings(None, Some(&project)).unwrap_err();
        assert!(matches!(err, SettingsError::ApiInProject { .. }), "{err}");
    }

    #[test]
    fn typos_are_errors() {
        let dir = tempfile::tempdir().unwrap();
        let typo = write(dir.path(), "typo.json", r#"{"permission":{}}"#);
        let err = load_permission_rules(&[typo]).unwrap_err();
        assert!(matches!(err, SettingsError::Parse { .. }));
        assert!(crate::error::error_chain(&err).contains("unknown field `permission`"));
        let key_typo = write(dir.path(), "k.json", r#"{"api":{"apikey":"x"}}"#);
        assert!(load_settings(Some(&key_typo), None).is_err());
    }
}
