//! Environments, from the front end's side: where each one keeps its keys, sessions and
//! usage record, and moving the pre-environment setup into the `default` environment.

use std::path::{Path, PathBuf};

use girdle_core::session::SessionStore;
use girdle_core::settings::{DEFAULT_ENVIRONMENT, EnvironmentConfig};
use girdle_core::usage::UsageStore;
use girdle_core::{CredentialStore, Settings};

/// The folder of the environment in use. Fails without a home directory.
pub fn dir(settings: &Settings) -> Result<PathBuf, String> {
    settings
        .environment_dir()
        .ok_or_else(|| "cannot find a home directory for ~/.girdle".to_owned())
}

/// The key store of the environment in use.
pub fn credentials(settings: &Settings) -> Result<CredentialStore, String> {
    Ok(CredentialStore::for_environment(
        settings.environment_name(),
        &dir(settings)?,
    ))
}

/// The usage record of the environment in use.
pub fn usage(settings: &Settings) -> UsageStore {
    UsageStore::in_dir(settings.environment_dir().as_deref())
}

/// The saved sessions of the environment in use.
pub fn sessions(settings: &Settings) -> Result<SessionStore, String> {
    Ok(SessionStore::new(dir(settings)?.join("sessions")))
}

/// On the first run with environments, creates the `default` environment and moves the
/// keys, sessions and usage record Girdle kept before into it. Returns a note to show,
/// if anything was set up.
pub fn migrate(settings: &mut Settings) -> Result<Option<String>, String> {
    if !needs_migration(settings) {
        return Ok(None);
    }
    let new_keys = |settings: &Settings| credentials(settings);
    migrate_from(
        settings,
        &CredentialStore::legacy(),
        SessionStore::legacy(),
        new_keys,
    )
}

fn needs_migration(settings: &Settings) -> bool {
    settings.file().environments.is_empty() && settings.path().is_some()
}

/// [`migrate`], with the old key store and session folder given.
fn migrate_from(
    settings: &mut Settings,
    legacy_keys: &CredentialStore,
    legacy_sessions: Option<SessionStore>,
    new_keys: impl Fn(&Settings) -> Result<CredentialStore, String>,
) -> Result<Option<String>, String> {
    if !needs_migration(settings) {
        return Ok(None);
    }
    settings
        .update_file(|file| {
            file.environments = vec![EnvironmentConfig::new(DEFAULT_ENVIRONMENT)];
            file.default_environment = Some(DEFAULT_ENVIRONMENT.to_owned());
        })
        .map_err(|err| err.to_string())?;
    settings
        .select_environment(Some(DEFAULT_ENVIRONMENT))
        .map_err(|err| err.to_string())?;
    let env_dir = dir(settings)?;
    std::fs::create_dir_all(&env_dir)
        .map_err(|err| format!("cannot create {}: {err}", env_dir.display()))?;

    let mut moved = Vec::new();

    // Keys: from entries named after the provider to `default:<provider>`.
    let store = new_keys(settings)?;
    match legacy_keys.copy_to(&store, &[]) {
        Ok(copied) if !copied.is_empty() => {
            let _ = legacy_keys.delete_all();
            moved.push(format!("{} API key(s)", copied.len()));
        }
        Ok(_) => {}
        Err(err) => {
            return Err(format!(
                "cannot move your API keys into the default environment: {err}"
            ));
        }
    }

    // Sessions.
    if let Some(old) = legacy_sessions
        && old.dir().is_dir()
    {
        let new = env_dir.join("sessions");
        if !new.exists() && move_dir(old.dir(), &new).is_ok() {
            moved.push("saved sessions".to_owned());
        }
    }

    // The usage record, which used to sit beside the settings file.
    if let Some(old) = settings
        .path()
        .and_then(Path::parent)
        .map(|dir| dir.join("usage.json"))
        && old.is_file()
    {
        let new = env_dir.join("usage.json");
        if !new.exists() && std::fs::rename(&old, &new).is_ok() {
            moved.push("usage record".to_owned());
        }
    }

    let mut note = format!("Set up the default environment in {}.", env_dir.display());
    if !moved.is_empty() {
        note.push_str(&format!(" Moved your {} into it.", join_and(&moved)));
    }
    Ok(Some(note))
}

/// `a`, `a and b`, `a, b and c`.
fn join_and(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [only] => only.clone(),
        [rest @ .., last] => format!("{} and {last}", rest.join(", ")),
    }
}

/// Moves a folder, copying when it is on another file system.
fn move_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if let Some(parent) = to.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    copy_dir(from, to)?;
    std::fs::remove_dir_all(from)
}

fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir(&entry.path(), &target)?;
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use girdle_core::SecretString;

    #[test]
    fn migrate_moves_keys_sessions_and_usage_into_the_default_environment_once() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(&path, r#"{"model":"m"}"#).unwrap();
        std::fs::write(dir.path().join("usage.json"), "{}").unwrap();
        let old_sessions = dir.path().join("old/sessions");
        std::fs::create_dir_all(&old_sessions).unwrap();
        std::fs::write(old_sessions.join("s.jsonl"), "{}").unwrap();

        // File-only key stores, so the test never touches the real keyring.
        let legacy = CredentialStore::with_backends(None, Some(dir.path().join("old/creds.json")));
        legacy.save("groq", &SecretString::new("gsk_old")).unwrap();
        let new_keys = |settings: &Settings| {
            Ok(CredentialStore::with_backends(
                None,
                Some(settings.environment_dir().unwrap().join("credentials.json")),
            ))
        };

        let mut settings = Settings::load_from(&path).unwrap();
        let note = migrate_from(
            &mut settings,
            &legacy,
            Some(SessionStore::new(&old_sessions)),
            new_keys,
        )
        .unwrap()
        .unwrap();
        assert!(
            note.contains("1 API key(s), saved sessions and usage record"),
            "{note}"
        );

        let env_dir = dir.path().join("environments/default");
        assert!(env_dir.join("usage.json").is_file());
        assert!(env_dir.join("sessions/s.jsonl").is_file());
        assert!(!old_sessions.exists());
        assert!(legacy.load("groq").unwrap().is_none());
        assert_eq!(
            new_keys(&settings)
                .unwrap()
                .load("groq")
                .unwrap()
                .unwrap()
                .0
                .expose(),
            "gsk_old"
        );

        let file = Settings::load_from(&path).unwrap();
        assert_eq!(file.file().default_environment.as_deref(), Some("default"));
        assert_eq!(file.file().model.as_deref(), Some("m"));

        // Only once.
        let mut again = Settings::load_from(&path).unwrap();
        assert_eq!(migrate(&mut again).unwrap(), None);
    }
}
