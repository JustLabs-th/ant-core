//! `settings.json`: permissions, model and API credentials.
//!
//! Two files are merged: the user's (`~/.ant/settings.json`) and the
//! project's (`<cwd>/.ant/settings.json`, which wins where both set a value).
//! The `api` section is only read from the user file: a repository you
//! clone must not be able to point your API key at another server.
//!
//! A broken file is an error rather than being skipped, since it may hold
//! deny rules.

use std::fmt;
use std::path::{Path, PathBuf};

use serde::Deserialize;
use thiserror::Error;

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
}

/// API credentials. The key is never shown by `Debug`.
#[derive(Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ApiSettings {
    pub api_key: Option<String>,
    pub base_url: Option<String>,
}

impl fmt::Debug for ApiSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ApiSettings")
            .field("api_key", &self.api_key.as_ref().map(|_| "<redacted>"))
            .field("base_url", &self.base_url)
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

/// Merged settings. `None` means "not set", so callers can fall back to
/// flags, environment variables or defaults.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    pub permissions: PermissionRules,
    pub api: ApiSettings,
    pub model: Option<String>,
    pub context_window: Option<u64>,
    pub prompt_cache: Option<bool>,
    pub web_search: Option<WebSearchSettings>,
    /// What the model can view; both default to true.
    pub media: Option<MediaSettings>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsFile {
    #[serde(default)]
    permissions: PermissionsSection,
    api: Option<ApiSettings>,
    model: Option<String>,
    context_window: Option<u64>,
    prompt_cache: Option<bool>,
    web_search: Option<WebSearchSettings>,
    media: Option<MediaSettings>,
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
    let mut settings = Settings::default();
    if let Some(path) = user {
        merge(&mut settings, path, true)?;
    }
    if let Some(path) = project {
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
    settings.permissions.extend(PermissionRules {
        allow: parse(file.permissions.allow)?,
        deny: parse(file.permissions.deny)?,
    });
    if let Some(api) = file.api {
        if !is_user {
            return Err(SettingsError::ApiInProject { path: path.to_owned(), section: "api" });
        }
        settings.api = api;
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
    tracing::info!(path = %path.display(), "loaded settings file");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn media_accepts_bool_or_object() {
        let dir = tempfile::tempdir().unwrap();
        let a = write(dir.path(), "a.json", r#"{"media": false}"#);
        assert_eq!(load_settings(Some(&a), None).unwrap().media.unwrap().flags(), (false, false));
        let b = write(dir.path(), "b.json", r#"{"media": {"pdf": false}}"#);
        assert_eq!(load_settings(Some(&b), None).unwrap().media.unwrap().flags(), (true, false));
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
