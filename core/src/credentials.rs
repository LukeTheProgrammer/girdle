//! Credential storage using the OS keyring with a locked-down file fallback.
//!
//! Resolution precedence when starting or reloading a provider:
//! 1. Environment variables (`GIRDLE_API_KEY`, `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`,
//!    `OPENAI_API_KEY`).
//! 2. The OS keyring (`service = "girdle"`, `username = <provider>`).
//! 3. A private fallback file (`$GIRDLE_HOME/credentials.json` or
//!    `~/.local/share/girdle/credentials.json`), created `0600` inside a `0700` directory.

use std::collections::BTreeMap;
use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Write as _};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::secret::SecretString;

const KEYRING_SERVICE: &str = "girdle";

/// Provider names that keys can be stored for, in default auto-detection order. Ollama
/// runs locally and needs no key, so it is not listed.
pub const PROVIDERS: &[&str] = &[
    "openrouter",
    "anthropic",
    "openai",
    "groq",
    "gemini",
    "cerebras",
    "openai-compatible",
];

/// The environment variable that holds `provider`'s key, if it has one.
pub fn key_env_var(provider: &str) -> Option<&'static str> {
    match provider {
        "openrouter" => Some("OPENROUTER_API_KEY"),
        "anthropic" => Some("ANTHROPIC_API_KEY"),
        "openai" => Some("OPENAI_API_KEY"),
        "groq" => Some("GROQ_API_KEY"),
        "gemini" => Some("GEMINI_API_KEY"),
        "cerebras" => Some("CEREBRAS_API_KEY"),
        _ => None,
    }
}

/// Normalizes user-provided provider names to the canonical key used by the store.
pub fn normalize_provider(name: &str) -> Result<String, StoreError> {
    match name.trim().to_ascii_lowercase().as_str() {
        "openrouter" => Ok("openrouter".to_owned()),
        "anthropic" => Ok("anthropic".to_owned()),
        "openai" => Ok("openai".to_owned()),
        "groq" => Ok("groq".to_owned()),
        "gemini" | "google" => Ok("gemini".to_owned()),
        "cerebras" => Ok("cerebras".to_owned()),
        "ollama" => Ok("ollama".to_owned()),
        "openai-compatible" | "openai_compatible" | "compatible" => {
            Ok("openai-compatible".to_owned())
        }
        other => Err(StoreError::UnknownProvider(other.to_owned())),
    }
}

/// Infers a provider name when the user supplies a key without naming a provider.
pub fn infer_provider(key: &str, configured_provider: Option<&str>) -> String {
    if let Some(configured) = configured_provider
        && let Ok(normalized) = normalize_provider(configured)
    {
        return normalized;
    }
    // Known key prefixes; anything else (including `sk-or-`) is assumed to be OpenRouter,
    // the default provider.
    let key = key.trim();
    let provider = if key.starts_with("sk-ant-") {
        "anthropic"
    } else if key.starts_with("gsk_") {
        "groq"
    } else if key.starts_with("AIza") {
        "gemini"
    } else if key.starts_with("csk-") {
        "cerebras"
    } else {
        "openrouter"
    };
    provider.to_owned()
}

/// Where a resolved credential came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    Env(&'static str),
    Keyring,
    FallbackFile(PathBuf),
    None,
}

impl fmt::Display for SecretSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            SecretSource::Env(var) => write!(f, "environment ({var})"),
            SecretSource::Keyring => write!(f, "OS keyring"),
            SecretSource::FallbackFile(path) => write!(f, "file ({})", path.display()),
            SecretSource::None => write!(f, "none"),
        }
    }
}

/// Where [`CredentialStore::save`] wrote a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SavedTo {
    Keyring,
    FallbackFile { path: PathBuf, reason: String },
}

/// One entry reported by [`CredentialStore::status`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CredentialStatus {
    pub provider: String,
    pub source: SecretSource,
}

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error(
        "unknown provider {0:?}: use openrouter, anthropic, openai, groq, gemini, cerebras, \
         ollama or openai-compatible"
    )]
    UnknownProvider(String),

    #[error("API key cannot be empty")]
    EmptyKey,

    #[error("{0:?} is not a valid variable name: use letters, digits and _")]
    BadSecretName(String),

    #[error("OS keyring unavailable: {0}")]
    KeyringUnavailable(String),

    #[error("OS keyring error: {0}")]
    Keyring(String),

    #[error(
        "refusing to read {path} with permissions {mode:04o}; run `chmod 600 {}`",
        path.display()
    )]
    InsecurePermissions { path: PathBuf, mode: u32 },

    #[error("cannot access credentials file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error("cannot parse credentials file {path}: {source}")]
    Format {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
}

/// Abstraction over a keyring backend so tests can swap in an in-memory store.
pub trait KeyringBackend: Send + Sync {
    fn get(&self, provider: &str) -> Result<Option<SecretString>, StoreError>;
    fn set(&self, provider: &str, secret: &SecretString) -> Result<(), StoreError>;
    fn delete(&self, provider: &str) -> Result<bool, StoreError>;
}

/// The real OS keyring via `keyring::v1::Entry`.
#[derive(Debug, Default)]
pub struct OsKeyring;

impl KeyringBackend for OsKeyring {
    fn get(&self, provider: &str) -> Result<Option<SecretString>, StoreError> {
        let entry = keyring::v1::Entry::new(KEYRING_SERVICE, provider).map_err(map_keyring_err)?;
        match entry.get_password() {
            Ok(password) => Ok(Some(SecretString::new(password))),
            Err(keyring::v1::Error::NoEntry) => Ok(None),
            Err(err) => Err(map_keyring_err(err)),
        }
    }

    fn set(&self, provider: &str, secret: &SecretString) -> Result<(), StoreError> {
        let entry = keyring::v1::Entry::new(KEYRING_SERVICE, provider).map_err(map_keyring_err)?;
        entry.set_password(secret.expose()).map_err(map_keyring_err)
    }

    fn delete(&self, provider: &str) -> Result<bool, StoreError> {
        let entry = keyring::v1::Entry::new(KEYRING_SERVICE, provider).map_err(map_keyring_err)?;
        match entry.delete_credential() {
            Ok(()) => Ok(true),
            Err(keyring::v1::Error::NoEntry) => Ok(false),
            Err(err) => Err(map_keyring_err(err)),
        }
    }
}

fn map_keyring_err(err: keyring::v1::Error) -> StoreError {
    match err {
        keyring::v1::Error::NoDefaultStore
        | keyring::v1::Error::NoStorageAccess(_)
        | keyring::v1::Error::PlatformFailure(_) => StoreError::KeyringUnavailable(err.to_string()),
        other => StoreError::Keyring(other.to_string()),
    }
}

/// Reads and writes provider keys using the OS keyring, with a `0600` file fallback.
///
/// A store belongs to one environment: its keyring entries are named `<environment>:<name>`
/// and its fallback file lives in the environment's folder, so environments never see each
/// other's keys.
pub struct CredentialStore {
    keyring: Option<Box<dyn KeyringBackend>>,
    fallback_path: Option<PathBuf>,
    /// Prefix of keyring entry names, such as `stenovate`. `None` for the entries Girdle
    /// used before environments existed.
    namespace: Option<String>,
}

impl CredentialStore {
    /// The store of the environment `name`, whose files live in `dir`.
    ///
    /// `GIRDLE_KEYRING=file` skips the OS keyring and keeps keys only in the private
    /// fallback file, for machines without a keyring service.
    pub fn for_environment(name: &str, dir: &Path) -> Self {
        CredentialStore {
            keyring: os_keyring(),
            fallback_path: Some(dir.join("credentials.json")),
            namespace: Some(name.to_owned()),
        }
    }

    /// The store Girdle used before environments: keyring entries named after the provider
    /// alone, and `~/.local/share/girdle/credentials.json`. Only read when moving keys into
    /// an environment.
    pub fn legacy() -> Self {
        CredentialStore {
            keyring: os_keyring(),
            fallback_path: default_credentials_path(),
            namespace: None,
        }
    }

    /// A store using a custom keyring backend and fallback path (for tests).
    pub fn with_backends(
        keyring: Option<Box<dyn KeyringBackend>>,
        fallback_path: Option<PathBuf>,
    ) -> Self {
        CredentialStore {
            keyring,
            fallback_path,
            namespace: None,
        }
    }

    /// The same store under another environment name (for tests).
    pub fn with_namespace(mut self, namespace: &str) -> Self {
        self.namespace = Some(namespace.to_owned());
        self
    }

    pub fn fallback_path(&self) -> Option<&Path> {
        self.fallback_path.as_deref()
    }

    /// The keyring entry name for `name`.
    fn account(&self, name: &str) -> String {
        match &self.namespace {
            Some(namespace) => format!("{namespace}:{name}"),
            None => name.to_owned(),
        }
    }

    /// Loads the key for `provider`, checking the OS keyring first, then the fallback file.
    pub fn load(&self, provider: &str) -> Result<Option<(SecretString, SecretSource)>, StoreError> {
        let provider = normalize_provider(provider)?;
        self.load_entry(&provider)
    }

    /// Saves `secret` for `provider`. Uses the OS keyring when available, else falls back
    /// to a `0600` file.
    pub fn save(&self, provider: &str, secret: &SecretString) -> Result<SavedTo, StoreError> {
        let provider = normalize_provider(provider)?;
        self.save_entry(&provider, secret)
    }

    /// Removes stored credentials for `provider` from both the OS keyring and fallback file.
    pub fn delete(&self, provider: &str) -> Result<bool, StoreError> {
        let provider = normalize_provider(provider)?;
        self.delete_entry(&provider)
    }

    /// Loads a secret environment variable for the bash tool, such as `GH_TOKEN`.
    pub fn load_secret(&self, name: &str) -> Result<Option<SecretString>, StoreError> {
        Ok(self
            .load_entry(&secret_entry(name)?)?
            .map(|(secret, _)| secret))
    }

    /// Saves a secret environment variable for the bash tool.
    pub fn save_secret(&self, name: &str, secret: &SecretString) -> Result<SavedTo, StoreError> {
        self.save_entry(&secret_entry(name)?, secret)
    }

    /// Deletes a secret environment variable.
    pub fn delete_secret(&self, name: &str) -> Result<bool, StoreError> {
        self.delete_entry(&secret_entry(name)?)
    }

    /// Copies every provider key, and the named secrets, into `to`. Returns what was copied.
    pub fn copy_to(
        &self,
        to: &CredentialStore,
        secrets: &[String],
    ) -> Result<Vec<String>, StoreError> {
        let mut copied = Vec::new();
        let names = PROVIDERS.iter().map(|p| (*p).to_owned()).chain(
            secrets
                .iter()
                .map(|s| secret_entry(s))
                .collect::<Result<Vec<_>, _>>()?,
        );
        for name in names {
            if let Some((secret, _)) = self.load_entry(&name)? {
                to.save_entry(&name, &secret)?;
                copied.push(name);
            }
        }
        Ok(copied)
    }

    /// Deletes every provider key and the named secrets.
    pub fn delete_everything(&self, secrets: &[String]) -> Result<(), StoreError> {
        self.delete_all()?;
        for name in secrets {
            self.delete_secret(name)?;
        }
        Ok(())
    }

    fn load_entry(&self, name: &str) -> Result<Option<(SecretString, SecretSource)>, StoreError> {
        if let Some(keyring) = &self.keyring {
            match keyring.get(&self.account(name)) {
                Ok(Some(secret)) if !secret.expose().trim().is_empty() => {
                    return Ok(Some((secret, SecretSource::Keyring)));
                }
                Ok(_) => {}
                Err(StoreError::KeyringUnavailable(_)) => {}
                Err(err) => return Err(err),
            }
        }
        if let Some(path) = &self.fallback_path
            && let Some(secret) = read_fallback_key(path, name)?
        {
            return Ok(Some((secret, SecretSource::FallbackFile(path.clone()))));
        }
        Ok(None)
    }

    fn save_entry(&self, name: &str, secret: &SecretString) -> Result<SavedTo, StoreError> {
        if secret.expose().trim().is_empty() {
            return Err(StoreError::EmptyKey);
        }

        let mut unavailable_reason = None;
        if let Some(keyring) = &self.keyring {
            match keyring.set(&self.account(name), secret) {
                Ok(()) => {
                    // Remove any stale fallback copy so only one source holds the secret.
                    if let Some(path) = &self.fallback_path {
                        let _ = delete_fallback_key(path, name);
                    }
                    return Ok(SavedTo::Keyring);
                }
                Err(StoreError::KeyringUnavailable(reason)) => {
                    unavailable_reason = Some(reason);
                }
                Err(err) => return Err(err),
            }
        }

        let Some(path) = &self.fallback_path else {
            return Err(StoreError::KeyringUnavailable(
                unavailable_reason.unwrap_or_else(|| "no fallback file path configured".into()),
            ));
        };
        write_fallback_key(path, name, secret)?;
        Ok(SavedTo::FallbackFile {
            path: path.clone(),
            reason: unavailable_reason
                .unwrap_or_else(|| "OS keyring disabled; using fallback file".into()),
        })
    }

    fn delete_entry(&self, name: &str) -> Result<bool, StoreError> {
        let mut removed = false;
        if let Some(keyring) = &self.keyring {
            match keyring.delete(&self.account(name)) {
                Ok(deleted) => removed |= deleted,
                Err(StoreError::KeyringUnavailable(_)) => {}
                Err(err) => return Err(err),
            }
        }
        if let Some(path) = &self.fallback_path {
            removed |= delete_fallback_key(path, name)?;
        }
        Ok(removed)
    }

    /// Removes stored credentials for all known providers. Returns the providers removed.
    pub fn delete_all(&self) -> Result<Vec<String>, StoreError> {
        let mut removed = Vec::new();
        for &provider in PROVIDERS {
            if self.delete(provider)? {
                removed.push(provider.to_owned());
            }
        }
        Ok(removed)
    }

    /// Lists every configured provider and where its credential lives (env, keyring, or file).
    pub fn status_with_env(
        &self,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Vec<CredentialStatus>, StoreError> {
        let has_var = |name: &str| var(name).is_some_and(|v| !v.trim().is_empty());
        let mut out = Vec::new();
        for &provider in PROVIDERS {
            let env_var = key_env_var(provider).filter(|name| has_var(name));
            if let Some(var_name) = env_var {
                out.push(CredentialStatus {
                    provider: provider.to_owned(),
                    source: SecretSource::Env(var_name),
                });
                continue;
            }
            if let Some((_, source)) = self.load(provider)? {
                out.push(CredentialStatus {
                    provider: provider.to_owned(),
                    source,
                });
            }
        }
        if has_var("GIRDLE_API_KEY") {
            out.push(CredentialStatus {
                provider: "override".to_owned(),
                source: SecretSource::Env("GIRDLE_API_KEY"),
            });
        }
        Ok(out)
    }
}

/// The OS keyring, unless `GIRDLE_KEYRING=file` turns it off.
fn os_keyring() -> Option<Box<dyn KeyringBackend>> {
    let off = std::env::var("GIRDLE_KEYRING").is_ok_and(|value| value.trim() == "file");
    (!off).then(|| Box::new(OsKeyring) as Box<dyn KeyringBackend>)
}

/// The entry name of a secret environment variable, after checking the name.
fn secret_entry(name: &str) -> Result<String, StoreError> {
    if is_env_var_name(name) {
        Ok(format!("secret:{name}"))
    } else {
        Err(StoreError::BadSecretName(name.to_owned()))
    }
}

/// Whether `name` can be an environment variable name: letters, digits and `_`, not
/// starting with a digit.
pub fn is_env_var_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Where keys were kept before environments: `$GIRDLE_HOME/credentials.json`,
/// `$XDG_DATA_HOME/girdle/credentials.json`, or `~/.local/share/girdle/credentials.json`.
pub fn default_credentials_path() -> Option<PathBuf> {
    let env = |name| std::env::var_os(name).filter(|value| !value.is_empty());
    let home = env("GIRDLE_HOME")
        .map(PathBuf::from)
        .or_else(|| env("XDG_DATA_HOME").map(|dir| PathBuf::from(dir).join("girdle")))
        .or_else(|| env("HOME").map(|dir| PathBuf::from(dir).join(".local/share/girdle")))?;
    Some(home.join("credentials.json"))
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct CredentialsFile {
    version: u32,
    keys: BTreeMap<String, String>,
}

fn read_fallback_file(path: &Path) -> Result<Option<CredentialsFile>, StoreError> {
    let metadata = match std::fs::metadata(path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(StoreError::Io {
                path: path.to_path_buf(),
                source: err,
            });
        }
    };

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = metadata.permissions().mode() & 0o777;
        if mode & 0o077 != 0 {
            return Err(StoreError::InsecurePermissions {
                path: path.to_path_buf(),
                mode,
            });
        }
    }
    #[cfg(not(unix))]
    let _ = metadata;

    let mut contents = String::new();
    let mut file = File::open(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    file.read_to_string(&mut contents)
        .map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    if contents.trim().is_empty() {
        return Ok(None);
    }
    let parsed: CredentialsFile =
        serde_json::from_str(&contents).map_err(|source| StoreError::Format {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(Some(parsed))
}

fn read_fallback_key(path: &Path, provider: &str) -> Result<Option<SecretString>, StoreError> {
    let Some(file) = read_fallback_file(path)? else {
        return Ok(None);
    };
    Ok(file
        .keys
        .get(provider)
        .filter(|value| !value.trim().is_empty())
        .map(|value| SecretString::new(value.clone())))
}

fn write_fallback_key(
    path: &Path,
    provider: &str,
    secret: &SecretString,
) -> Result<(), StoreError> {
    let mut data = match read_fallback_file(path) {
        Ok(Some(existing)) => existing,
        Ok(None) => CredentialsFile {
            version: 1,
            keys: BTreeMap::new(),
        },
        Err(err) => return Err(err),
    };
    data.version = 1;
    data.keys
        .insert(provider.to_owned(), secret.expose().to_owned());
    write_credentials_file(path, &data)
}

fn delete_fallback_key(path: &Path, provider: &str) -> Result<bool, StoreError> {
    let Some(mut data) = read_fallback_file(path)? else {
        return Ok(false);
    };
    let existed = data.keys.remove(provider).is_some();
    if !existed {
        return Ok(false);
    }
    if data.keys.is_empty() {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(StoreError::Io {
                    path: path.to_path_buf(),
                    source,
                });
            }
        }
    } else {
        write_credentials_file(path, &data)?;
    }
    Ok(true)
}

fn write_credentials_file(path: &Path, data: &CredentialsFile) -> Result<(), StoreError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(parent).map_err(|source| StoreError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }

    let json = serde_json::to_string_pretty(data).map_err(|source| StoreError::Format {
        path: path.to_path_buf(),
        source,
    })?;

    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path).map_err(|source| StoreError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).map_err(
            |source| StoreError::Io {
                path: path.to_path_buf(),
                source,
            },
        )?;
    }
    file.write_all(json.as_bytes())
        .and_then(|()| file.write_all(b"\n"))
        .map_err(|source| StoreError::Io {
            path: path.to_path_buf(),
            source,
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MemoryKeyring {
        available: bool,
        entries: Mutex<HashMap<String, String>>,
    }

    impl MemoryKeyring {
        fn working() -> Self {
            MemoryKeyring {
                available: true,
                entries: Mutex::new(HashMap::new()),
            }
        }

        fn unavailable() -> Self {
            MemoryKeyring {
                available: false,
                entries: Mutex::new(HashMap::new()),
            }
        }
    }

    impl KeyringBackend for MemoryKeyring {
        fn get(&self, provider: &str) -> Result<Option<SecretString>, StoreError> {
            if !self.available {
                return Err(StoreError::KeyringUnavailable("no dbus".into()));
            }
            Ok(self
                .entries
                .lock()
                .unwrap()
                .get(provider)
                .map(|s| SecretString::new(s.clone())))
        }

        fn set(&self, provider: &str, secret: &SecretString) -> Result<(), StoreError> {
            if !self.available {
                return Err(StoreError::KeyringUnavailable("no dbus".into()));
            }
            self.entries
                .lock()
                .unwrap()
                .insert(provider.to_owned(), secret.expose().to_owned());
            Ok(())
        }

        fn delete(&self, provider: &str) -> Result<bool, StoreError> {
            if !self.available {
                return Err(StoreError::KeyringUnavailable("no dbus".into()));
            }
            Ok(self.entries.lock().unwrap().remove(provider).is_some())
        }
    }

    #[test]
    fn saves_to_keyring_and_clears_stale_fallback() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("nested/credentials.json");
        let unavailable_store = CredentialStore::with_backends(
            Some(Box::new(MemoryKeyring::unavailable())),
            Some(fallback.clone()),
        );
        unavailable_store
            .save("openrouter", &SecretString::new("old-key"))
            .unwrap();
        assert!(fallback.exists());

        let store = CredentialStore::with_backends(
            Some(Box::new(MemoryKeyring::working())),
            Some(fallback.clone()),
        );
        let saved = store
            .save("openrouter", &SecretString::new("new-key"))
            .unwrap();
        assert_eq!(saved, SavedTo::Keyring);
        assert!(!fallback.exists());

        let (loaded, source) = store.load("openrouter").unwrap().unwrap();
        assert_eq!(loaded.expose(), "new-key");
        assert_eq!(source, SecretSource::Keyring);
    }

    #[test]
    fn falls_back_to_0600_file_when_keyring_unavailable() {
        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("girdle/credentials.json");
        let store = CredentialStore::with_backends(
            Some(Box::new(MemoryKeyring::unavailable())),
            Some(fallback.clone()),
        );
        let saved = store
            .save("openrouter", &SecretString::new("sk-or-fallback"))
            .unwrap();
        assert!(matches!(saved, SavedTo::FallbackFile { .. }));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let file_mode = std::fs::metadata(&fallback).unwrap().permissions().mode() & 0o777;
            assert_eq!(file_mode, 0o600);
            let dir_mode = std::fs::metadata(fallback.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(dir_mode, 0o700);
        }

        let (loaded, source) = store.load("openrouter").unwrap().unwrap();
        assert_eq!(loaded.expose(), "sk-or-fallback");
        assert_eq!(source, SecretSource::FallbackFile(fallback.clone()));

        assert!(store.delete("openrouter").unwrap());
        assert!(!fallback.exists());
    }

    #[cfg(unix)]
    #[test]
    fn refuses_insecure_fallback_permissions() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let fallback = dir.path().join("credentials.json");
        std::fs::write(&fallback, r#"{"version":1,"keys":{"openrouter":"leak"}}"#).unwrap();
        std::fs::set_permissions(&fallback, std::fs::Permissions::from_mode(0o644)).unwrap();

        let store = CredentialStore::with_backends(None, Some(fallback));
        let err = store.load("openrouter").unwrap_err();
        assert!(matches!(
            err,
            StoreError::InsecurePermissions { mode: 0o644, .. }
        ));
    }

    #[test]
    fn environments_keep_separate_keys_and_secrets() {
        let shared = std::sync::Arc::new(MemoryKeyring::working());
        struct Shared(std::sync::Arc<MemoryKeyring>);
        impl KeyringBackend for Shared {
            fn get(&self, p: &str) -> Result<Option<SecretString>, StoreError> {
                self.0.get(p)
            }
            fn set(&self, p: &str, s: &SecretString) -> Result<(), StoreError> {
                self.0.set(p, s)
            }
            fn delete(&self, p: &str) -> Result<bool, StoreError> {
                self.0.delete(p)
            }
        }
        let a = CredentialStore::with_backends(Some(Box::new(Shared(shared.clone()))), None)
            .with_namespace("a");
        let b = CredentialStore::with_backends(Some(Box::new(Shared(shared.clone()))), None)
            .with_namespace("b");
        a.save("groq", &SecretString::new("key-a")).unwrap();
        assert!(b.load("groq").unwrap().is_none());
        assert!(shared.entries.lock().unwrap().contains_key("a:groq"));

        a.save_secret("GH_TOKEN", &SecretString::new("gh-a"))
            .unwrap();
        assert_eq!(a.load_secret("GH_TOKEN").unwrap().unwrap().expose(), "gh-a");
        assert!(b.load_secret("GH_TOKEN").unwrap().is_none());
        assert!(a.save_secret("BAD NAME", &SecretString::new("x")).is_err());

        let copied = a.copy_to(&b, &["GH_TOKEN".to_owned()]).unwrap();
        assert_eq!(copied, vec!["groq", "secret:GH_TOKEN"]);
        assert_eq!(b.load("groq").unwrap().unwrap().0.expose(), "key-a");
        a.delete_everything(&["GH_TOKEN".to_owned()]).unwrap();
        assert!(a.load("groq").unwrap().is_none());
        assert!(a.load_secret("GH_TOKEN").unwrap().is_none());
    }

    #[test]
    fn infers_provider_from_key_prefix() {
        assert_eq!(infer_provider("sk-ant-api03-xyz", None), "anthropic");
        assert_eq!(infer_provider("sk-or-v1-xyz", None), "openrouter");
        assert_eq!(infer_provider("custom-key", None), "openrouter");
        assert_eq!(infer_provider("gsk_abc", None), "groq");
        assert_eq!(infer_provider("AIzaSyabc", None), "gemini");
        assert_eq!(infer_provider("csk-abc", None), "cerebras");
        assert_eq!(infer_provider("sk-ant-xyz", Some("openai")), "openai");
    }
}
