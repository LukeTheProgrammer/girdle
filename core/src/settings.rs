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
}

impl SettingsFile {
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
        Ok(Settings {
            file,
            path: Some(path.to_owned()),
            overrides: BTreeMap::new(),
            use_env: false,
        })
    }

    /// Settings with only these file contents, for tests.
    pub fn from_file(file: SettingsFile) -> Self {
        Settings {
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

    /// The value for a variable name: a command-line override, then the environment, then
    /// the file. Empty values count as unset.
    pub fn var(&self, name: &str) -> Option<String> {
        let non_empty = |value: String| (!value.trim().is_empty()).then_some(value);
        self.overrides
            .get(name)
            .cloned()
            .and_then(non_empty)
            .or_else(|| {
                self.use_env
                    .then(|| std::env::var(name).ok())
                    .flatten()
                    .and_then(non_empty)
            })
            .or_else(|| self.file.get(name).and_then(non_empty))
    }

    /// Where a variable's value comes from, for messages.
    pub fn source_of(&self, name: &str) -> Option<String> {
        let set = |value: Option<String>| value.is_some_and(|v| !v.trim().is_empty());
        if set(self.overrides.get(name).cloned()) {
            Some("command line".to_owned())
        } else if self.use_env && set(std::env::var(name).ok()) {
            Some(format!("environment ({name})"))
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

#[cfg(test)]
mod tests {
    use super::*;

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
