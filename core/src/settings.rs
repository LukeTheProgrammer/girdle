//! User settings: `~/.girdle/settings.json`.
//!
//! The file holds defaults that would otherwise need environment variables. Each field
//! matches one variable:
//!
//! | field        | variable            |
//! |--------------|---------------------|
//! | `provider`   | `GIRDLE_PROVIDER`   |
//! | `model`      | `GIRDLE_MODEL`      |
//! | `base_url`   | `GIRDLE_BASE_URL`   |
//! | `max_tokens` | `GIRDLE_MAX_TOKENS` |
//! | `effort`     | `GIRDLE_EFFORT`     |
//! | `compact_at` | `GIRDLE_COMPACT_AT` |
//! | `app_url`    | `GIRDLE_APP_URL`    |
//!
//! A value is looked up in this order: a command-line override, the environment variable,
//! then the file. API keys are never read from this file; they belong in the credential
//! store or the environment.
//!
//! `GIRDLE_SETTINGS` points to another file.
//!
//! ## Environments
//!
//! `environments` lists separate setups, each with its own API keys, sessions, usage
//! record, allowed folders and bash variables; `default_environment` names the one used
//! unless `--env` picks another. An environment's fields override the top-level ones:
//!
//! ```json
//! {
//!   "default_environment": "authentech",
//!   "model": "nvidia/nemotron-3-ultra-550b-a55b:free",
//!   "environments": [
//!     { "name": "authentech", "folders": ["~/Dev/authentech"] },
//!     { "name": "stenovate", "folders": ["~/Dev/stenovate"], "provider": "groq",
//!       "model": "llama-3.3-70b-versatile", "env": { "AWS_PROFILE": "stenovate" } }
//!   ]
//! }
//! ```
//!
//! Each environment keeps its files in `~/.girdle/environments/<name>/`.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The contents of the settings file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsFile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_url: Option<String>,
    /// The environment used unless `--env` names another.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_environment: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub environments: Vec<EnvironmentConfig>,
}

/// One environment in the settings file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentConfig {
    pub name: String,
    /// Folders Girdle may work in, subfolders included. `~` means the home directory.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folders: Vec<String>,
    /// Variables added to the bash tool's environment.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Names of secret variables, stored in the keyring, added to the bash tool's
    /// environment.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub secrets: Vec<String>,
    /// Extra folders bash commands may use, besides `folders` and the built-in ones.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sandbox_paths: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_url: Option<String>,
}

impl EnvironmentConfig {
    pub fn new(name: impl Into<String>) -> Self {
        EnvironmentConfig {
            name: name.into(),
            ..EnvironmentConfig::default()
        }
    }

    /// The environment's own value for a variable name, if it sets one.
    fn get(&self, name: &str) -> Option<String> {
        match name {
            "GIRDLE_PROVIDER" => self.provider.clone(),
            "GIRDLE_MODEL" => self.model.clone(),
            "GIRDLE_BASE_URL" => self.base_url.clone(),
            "GIRDLE_MAX_TOKENS" => self.max_tokens.map(|n| n.to_string()),
            "GIRDLE_EFFORT" => self.effort.clone(),
            "GIRDLE_COMPACT_AT" => self.compact_at.map(|n| n.to_string()),
            "GIRDLE_APP_URL" => self.app_url.clone(),
            _ => None,
        }
    }

    /// `folders`, with `~` expanded.
    pub fn folder_paths(&self) -> Vec<PathBuf> {
        self.folders.iter().map(|f| expand_home(f)).collect()
    }

    /// `sandbox_paths`, with `~` expanded.
    pub fn sandbox_path_list(&self) -> Vec<PathBuf> {
        self.sandbox_paths.iter().map(|f| expand_home(f)).collect()
    }
}

/// The name of the environment used when the settings name none.
pub const DEFAULT_ENVIRONMENT: &str = "default";

/// Whether `name` can name an environment: letters, digits, `-` and `_`.
pub fn is_environment_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Replaces a leading `~` with the home directory.
pub fn expand_home(path: &str) -> PathBuf {
    let home = || {
        std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from)
    };
    if path == "~" {
        if let Some(home) = home() {
            return home;
        }
    } else if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = home()
    {
        return home.join(rest);
    }
    PathBuf::from(path)
}

/// Writes `path` with a leading `~` for the home directory, for the settings file.
pub fn shorten_home(path: &Path) -> String {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty())
        && let Ok(rest) = path.strip_prefix(&home)
    {
        if rest.as_os_str().is_empty() {
            return "~".to_owned();
        }
        return format!("~/{}", rest.display());
    }
    path.display().to_string()
}

impl SettingsFile {
    /// The name of the default environment.
    pub fn default_environment_name(&self) -> &str {
        self.default_environment
            .as_deref()
            .unwrap_or(DEFAULT_ENVIRONMENT)
    }

    pub fn environment(&self, name: &str) -> Option<&EnvironmentConfig> {
        self.environments.iter().find(|env| env.name == name)
    }

    pub fn environment_mut(&mut self, name: &str) -> Option<&mut EnvironmentConfig> {
        self.environments.iter_mut().find(|env| env.name == name)
    }

    /// Checks names are valid and unique, and that the default exists.
    fn validate(&self) -> Result<(), String> {
        let mut seen = std::collections::BTreeSet::new();
        for env in &self.environments {
            if !is_environment_name(&env.name) {
                return Err(format!(
                    "environment name {:?} is not valid: use letters, digits, - and _",
                    env.name
                ));
            }
            if !seen.insert(env.name.as_str()) {
                return Err(format!("environment {:?} is listed twice", env.name));
            }
            for name in env.env.keys().chain(&env.secrets) {
                if !crate::credentials::is_env_var_name(name) {
                    return Err(format!(
                        "environment {:?}: {name:?} is not a valid variable name",
                        env.name
                    ));
                }
            }
        }
        let default = self.default_environment_name();
        if !self.environments.is_empty() && self.environment(default).is_none() {
            return Err(format!(
                "default_environment {default:?} is not one of the environments"
            ));
        }
        Ok(())
    }

    /// The file's value for an environment variable name, if the file sets it.
    fn get(&self, name: &str) -> Option<String> {
        match name {
            "GIRDLE_PROVIDER" => self.provider.clone(),
            "GIRDLE_MODEL" => self.model.clone(),
            "GIRDLE_BASE_URL" => self.base_url.clone(),
            "GIRDLE_MAX_TOKENS" => self.max_tokens.map(|n| n.to_string()),
            "GIRDLE_EFFORT" => self.effort.clone(),
            "GIRDLE_COMPACT_AT" => self.compact_at.map(|n| n.to_string()),
            "GIRDLE_APP_URL" => self.app_url.clone(),
            _ => None,
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("cannot find a home directory for ~/.girdle/settings.json")]
    NoHome,
    #[error("cannot read {path}: {source}", path = .path.display())]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid settings in {path}: {source}", path = .path.display())]
    Format {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("invalid settings in {path}: {message}", path = .path.display())]
    Invalid { path: PathBuf, message: String },
    #[error("there is no environment named {0:?}; see `girdle env list`")]
    UnknownEnvironment(String),
}

/// Settings from the file, the environment and the command line.
#[derive(Debug, Clone, Default)]
pub struct Settings {
    file: SettingsFile,
    path: Option<PathBuf>,
    /// Values from command-line options, by variable name. They win over everything else.
    overrides: BTreeMap<String, String>,
    /// Whether to read environment variables. Off for settings built in tests.
    use_env: bool,
    /// The environment in use.
    environment: String,
}

impl Settings {
    /// `$GIRDLE_SETTINGS`, or `~/.girdle/settings.json`.
    pub fn default_path() -> Option<PathBuf> {
        let env = |name| std::env::var_os(name).filter(|value| !value.is_empty());
        env("GIRDLE_SETTINGS")
            .map(PathBuf::from)
            .or_else(|| env("HOME").map(|home| PathBuf::from(home).join(".girdle/settings.json")))
    }

    /// Loads the default settings file, reading the environment too. A missing file means
    /// no settings.
    pub fn load() -> Result<Self, SettingsError> {
        let mut settings = match Self::default_path() {
            Some(path) => Self::load_from(&path)?,
            None => Settings::default(),
        };
        settings.use_env = true;
        Ok(settings)
    }

    /// Loads `path`, without reading the environment.
    pub fn load_from(path: &Path) -> Result<Self, SettingsError> {
        let file = match std::fs::read_to_string(path) {
            Ok(text) if text.trim().is_empty() => SettingsFile::default(),
            Ok(text) => serde_json::from_str(&text).map_err(|source| SettingsError::Format {
                path: path.to_owned(),
                source,
            })?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => SettingsFile::default(),
            Err(source) => {
                return Err(SettingsError::Io {
                    path: path.to_owned(),
                    source,
                });
            }
        };
        file.validate().map_err(|message| SettingsError::Invalid {
            path: path.to_owned(),
            message,
        })?;
        Ok(Settings {
            environment: file.default_environment_name().to_owned(),
            file,
            path: Some(path.to_owned()),
            overrides: BTreeMap::new(),
            use_env: false,
        })
    }

    /// Uses the environment `name`, or the default one when `None`.
    pub fn select_environment(&mut self, name: Option<&str>) -> Result<(), SettingsError> {
        let name = name
            .unwrap_or(self.file.default_environment_name())
            .to_owned();
        let known = self.file.environment(&name).is_some()
            || (self.file.environments.is_empty() && name == DEFAULT_ENVIRONMENT);
        if !known {
            return Err(SettingsError::UnknownEnvironment(name));
        }
        self.environment = name;
        Ok(())
    }

    /// The name of the environment in use.
    pub fn environment_name(&self) -> &str {
        &self.environment
    }

    /// The environment in use, as configured. `None` before any environment is set up.
    pub fn environment(&self) -> Option<&EnvironmentConfig> {
        self.file.environment(&self.environment)
    }

    /// Whether the environment in use is the default one.
    pub fn is_default_environment(&self) -> bool {
        self.environment == self.file.default_environment_name()
    }

    /// Where the environment `name` keeps its files: `environments/<name>` next to the
    /// settings file.
    pub fn environment_dir_for(&self, name: &str) -> Option<PathBuf> {
        self.path
            .as_ref()
            .and_then(|path| path.parent())
            .map(|dir| dir.join("environments").join(name))
    }

    /// Where the environment in use keeps its files.
    pub fn environment_dir(&self) -> Option<PathBuf> {
        self.environment_dir_for(&self.environment)
    }

    /// Changes the environment in use in the file and writes it back. Fails if it is not
    /// in the file.
    pub fn update_environment(
        &mut self,
        change: impl FnOnce(&mut EnvironmentConfig),
    ) -> Result<PathBuf, SettingsError> {
        let name = self.environment.clone();
        if self.file.environment(&name).is_none() {
            return Err(SettingsError::UnknownEnvironment(name));
        }
        self.update_file(|file| {
            if let Some(env) = file.environment_mut(&name) {
                change(env);
            }
        })
    }

    /// Settings with only these file contents, for tests.
    pub fn from_file(file: SettingsFile) -> Self {
        Settings {
            environment: file.default_environment_name().to_owned(),
            file,
            ..Settings::default()
        }
    }

    /// Sets a value for this run only, as a command-line option would.
    pub fn with_override(mut self, name: &str, value: impl Into<String>) -> Self {
        self.overrides.insert(name.to_owned(), value.into());
        self
    }

    /// The settings file's path, if there is a home directory.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// The file's contents.
    pub fn file(&self) -> &SettingsFile {
        &self.file
    }

    /// The value for a variable name: a command-line override, then the shell's
    /// environment, then the environment in use, then the top of the file. Empty values
    /// count as unset.
    ///
    /// API key variables (`OPENROUTER_API_KEY` and the like) are only read from the shell in
    /// the default environment, so a key from your shell never reaches another account.
    pub fn var(&self, name: &str) -> Option<String> {
        let non_empty = |value: String| (!value.trim().is_empty()).then_some(value);
        self.overrides
            .get(name)
            .cloned()
            .and_then(non_empty)
            .or_else(|| self.shell_var(name).and_then(non_empty))
            .or_else(|| {
                self.environment()
                    .and_then(|env| env.get(name))
                    .and_then(non_empty)
            })
            .or_else(|| self.file.get(name).and_then(non_empty))
    }

    /// A variable from the shell, if this name may be read from it.
    fn shell_var(&self, name: &str) -> Option<String> {
        if !self.use_env || (is_key_var(name) && !self.is_default_environment()) {
            return None;
        }
        std::env::var(name).ok()
    }

    /// Where a variable's value comes from, for messages.
    pub fn source_of(&self, name: &str) -> Option<String> {
        let set = |value: Option<String>| value.is_some_and(|v| !v.trim().is_empty());
        if set(self.overrides.get(name).cloned()) {
            Some("command line".to_owned())
        } else if set(self.shell_var(name)) {
            Some(format!("environment ({name})"))
        } else if set(self.environment().and_then(|env| env.get(name))) {
            Some(format!("the {} environment", self.environment))
        } else if set(self.file.get(name)) {
            Some(
                self.path
                    .as_ref()
                    .map_or("settings file".to_owned(), |p| p.display().to_string()),
            )
        } else {
            None
        }
    }

    /// Changes the file's contents with `change` and writes it back, creating the
    /// directory if needed.
    /// Returns the file's path.
    pub fn update_file(
        &mut self,
        change: impl FnOnce(&mut SettingsFile),
    ) -> Result<PathBuf, SettingsError> {
        let path = self.path.clone().ok_or(SettingsError::NoHome)?;
        // Start from what is on disk now, in case it changed since it was loaded.
        let mut file = Self::load_from(&path)?.file;
        change(&mut file);
        file.validate().map_err(|message| SettingsError::Invalid {
            path: path.clone(),
            message,
        })?;
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(|source| SettingsError::Io {
                path: dir.to_owned(),
                source,
            })?;
        }
        let mut json =
            serde_json::to_string_pretty(&file).map_err(|source| SettingsError::Format {
                path: path.clone(),
                source,
            })?;
        json.push('\n');
        std::fs::write(&path, json).map_err(|source| SettingsError::Io {
            path: path.clone(),
            source,
        })?;
        self.file = file;
        Ok(path)
    }
}

/// Whether `name` is a variable that holds an API key.
fn is_key_var(name: &str) -> bool {
    name == "GIRDLE_API_KEY"
        || crate::credentials::PROVIDERS
            .iter()
            .any(|p| crate::credentials::key_env_var(p) == Some(name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_environments() -> Settings {
        Settings::from_file(SettingsFile {
            model: Some("top-model".into()),
            effort: Some("low".into()),
            default_environment: Some("a".into()),
            environments: vec![
                EnvironmentConfig::new("a"),
                EnvironmentConfig {
                    model: Some("b-model".into()),
                    folders: vec!["~/Dev/b".into()],
                    ..EnvironmentConfig::new("b")
                },
            ],
            ..SettingsFile::default()
        })
    }

    #[test]
    fn environments_override_the_top_level_and_default_is_chosen() {
        let mut settings = with_environments();
        assert_eq!(settings.environment_name(), "a");
        assert!(settings.is_default_environment());
        assert_eq!(settings.var("GIRDLE_MODEL").as_deref(), Some("top-model"));

        settings.select_environment(Some("b")).unwrap();
        assert!(!settings.is_default_environment());
        assert_eq!(settings.var("GIRDLE_MODEL").as_deref(), Some("b-model"));
        assert_eq!(settings.var("GIRDLE_EFFORT").as_deref(), Some("low"));
        assert_eq!(
            settings.source_of("GIRDLE_MODEL").as_deref(),
            Some("the b environment")
        );
        assert!(matches!(
            settings.select_environment(Some("nope")),
            Err(SettingsError::UnknownEnvironment(_))
        ));
    }

    #[test]
    fn environment_files_live_beside_the_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let settings = Settings::load_from(&path).unwrap();
        assert_eq!(settings.environment_name(), DEFAULT_ENVIRONMENT);
        assert_eq!(
            settings.environment_dir().unwrap(),
            dir.path().join("environments/default")
        );
    }

    #[test]
    fn invalid_environments_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        for (json, expected) in [
            (r#"{"environments":[{"name":"a"}]}"#, "default_environment"),
            (
                r#"{"default_environment":"a","environments":[{"name":"a"},{"name":"a"}]}"#,
                "listed twice",
            ),
            (
                r#"{"default_environment":"a b","environments":[{"name":"a b"}]}"#,
                "not valid",
            ),
            (
                r#"{"default_environment":"a","environments":[{"name":"a","env":{"A B":"x"}}]}"#,
                "variable name",
            ),
        ] {
            std::fs::write(&path, json).unwrap();
            let err = Settings::load_from(&path).unwrap_err().to_string();
            assert!(err.contains(expected), "{json}: {err}");
        }
    }

    #[test]
    fn home_paths_expand_and_shorten() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(expand_home("~/Dev/x"), home.join("Dev/x"));
        assert_eq!(expand_home("/abs"), PathBuf::from("/abs"));
        assert_eq!(shorten_home(&home.join("Dev/x")), "~/Dev/x");
    }

    #[test]
    fn missing_or_empty_file_means_no_settings() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        assert_eq!(
            Settings::load_from(&path).unwrap().file,
            SettingsFile::default()
        );
        std::fs::write(&path, "{}").unwrap();
        assert_eq!(
            Settings::load_from(&path).unwrap().file,
            SettingsFile::default()
        );
    }

    #[test]
    fn reads_fields_as_variables_and_overrides_win() {
        let settings = Settings::from_file(SettingsFile {
            provider: Some("anthropic".into()),
            model: Some("from-file".into()),
            max_tokens: Some(1234),
            ..SettingsFile::default()
        });
        assert_eq!(
            settings.var("GIRDLE_PROVIDER").as_deref(),
            Some("anthropic")
        );
        assert_eq!(settings.var("GIRDLE_MAX_TOKENS").as_deref(), Some("1234"));
        assert_eq!(settings.var("GIRDLE_EFFORT"), None);
        // Keys are never read from the file.
        assert_eq!(settings.var("OPENROUTER_API_KEY"), None);

        let settings = settings.with_override("GIRDLE_MODEL", "from-flag");
        assert_eq!(settings.var("GIRDLE_MODEL").as_deref(), Some("from-flag"));
        assert_eq!(
            settings.source_of("GIRDLE_MODEL").as_deref(),
            Some("command line")
        );
    }

    #[test]
    fn unknown_fields_are_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"modle": "x"}"#).unwrap();
        let err = Settings::load_from(&path).unwrap_err().to_string();
        assert!(err.contains("unknown field `modle`"), "{err}");
    }

    #[test]
    fn update_file_keeps_other_fields_and_creates_the_directory() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".girdle/settings.json");
        let mut settings = Settings::load_from(&path).unwrap();
        settings
            .update_file(|file| file.effort = Some("low".into()))
            .unwrap();
        settings
            .update_file(|file| file.model = Some("m".into()))
            .unwrap();
        let reloaded = Settings::load_from(&path).unwrap();
        assert_eq!(reloaded.file.effort.as_deref(), Some("low"));
        assert_eq!(reloaded.file.model.as_deref(), Some("m"));
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "{\n  \"model\": \"m\",\n  \"effort\": \"low\"\n}\n"
        );
    }
}
