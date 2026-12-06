//! Environments, from the front end's side: where each one keeps its keys, sessions and
//! usage record, and moving the pre-environment setup into the `default` environment.

use std::path::{Path, PathBuf};

use std::io::{BufRead, IsTerminal, Write as _};

use girdle_core::credentials::is_env_var_name;
use girdle_core::sandbox::{self, Fence};
use girdle_core::session::SessionStore;
use girdle_core::settings::{
    DEFAULT_ENVIRONMENT, EnvironmentConfig, is_environment_name, shorten_home,
};
use girdle_core::tools::{Bash, FolderAccess};
use girdle_core::usage::UsageStore;
use girdle_core::{CredentialStore, SavedTo, Settings};

use crate::auth::{read_key_from_stdin, read_masked};
use crate::cli::EnvCommand;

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

/// The key store of the environment `name`.
pub fn credentials_for(settings: &Settings, name: &str) -> Result<CredentialStore, String> {
    let dir = settings
        .environment_dir_for(name)
        .ok_or_else(|| "cannot find a home directory for ~/.girdle".to_owned())?;
    Ok(CredentialStore::for_environment(name, &dir))
}

/// The usage record of the environment in use.
pub fn usage(settings: &Settings) -> UsageStore {
    UsageStore::in_dir(settings.environment_dir().as_deref())
}

/// The saved sessions of the environment in use.
pub fn sessions(settings: &Settings) -> Result<SessionStore, String> {
    Ok(SessionStore::new(dir(settings)?.join("sessions")))
}

/// Runs a `girdle env ...` subcommand.
pub fn run_command(command: EnvCommand, mut settings: Settings) -> Result<(), String> {
    let current = settings.environment_name().to_owned();
    match command {
        EnvCommand::List => {
            let default = settings.file().default_environment_name().to_owned();
            for env in &settings.file().environments {
                let marker = if env.name == default { "*" } else { " " };
                let folders = match env.folders.len() {
                    0 => "no folders yet".to_owned(),
                    1 => env.folders[0].clone(),
                    n => format!("{} and {} more", env.folders[0], n - 1),
                };
                println!("{marker} {:<16} {folders}", env.name);
            }
            Ok(())
        }
        EnvCommand::Show => {
            show(&settings);
            Ok(())
        }
        EnvCommand::Create { name } => {
            check_name(&name)?;
            if settings.file().environment(&name).is_some() {
                return Err(format!("there is already an environment named {name:?}"));
            }
            settings
                .update_file(|file| file.environments.push(EnvironmentConfig::new(&name)))
                .map_err(|err| err.to_string())?;
            println!(
                "Created {name}. Add keys with `girdle auth set --env {name} <provider>`, and \
                 folders with `girdle env allow --env {name} <dir>`."
            );
            Ok(())
        }
        EnvCommand::Delete { name, yes } => {
            let Some(env) = settings.file().environment(&name).cloned() else {
                return Err(format!("there is no environment named {name:?}"));
            };
            if name == settings.file().default_environment_name() {
                return Err(format!(
                    "{name} is the default environment; make another one the default first \
                     (`girdle env default <name>`)"
                ));
            }
            if !yes && !std::io::stdin().is_terminal() {
                return Err(format!("add --yes to delete {name} without being asked"));
            }
            if !yes
                && !confirm(&format!(
                    "Delete {name} with its keys, secrets, saved sessions and usage record?"
                ))?
            {
                println!("Nothing deleted.");
                return Ok(());
            }
            credentials_for(&settings, &name)?
                .delete_everything(&env.secrets)
                .map_err(|err| err.to_string())?;
            if let Some(dir) = settings.environment_dir_for(&name)
                && dir.exists()
            {
                std::fs::remove_dir_all(&dir)
                    .map_err(|err| format!("cannot delete {}: {err}", dir.display()))?;
            }
            settings
                .update_file(|file| file.environments.retain(|e| e.name != name))
                .map_err(|err| err.to_string())?;
            println!("Deleted {name}.");
            Ok(())
        }
        EnvCommand::Rename { from, to } => {
            check_name(&to)?;
            let Some(env) = settings.file().environment(&from).cloned() else {
                return Err(format!("there is no environment named {from:?}"));
            };
            if settings.file().environment(&to).is_some() {
                return Err(format!("there is already an environment named {to:?}"));
            }
            // The folder (with any fallback key file) first, then the keyring entries.
            if let (Some(old), Some(new)) = (
                settings.environment_dir_for(&from),
                settings.environment_dir_for(&to),
            ) && old.exists()
            {
                move_dir(&old, &new)
                    .map_err(|err| format!("cannot move {}: {err}", old.display()))?;
            }
            let old_keys = credentials_for(&settings, &from)?;
            old_keys
                .copy_to(&credentials_for(&settings, &to)?, &env.secrets)
                .map_err(|err| err.to_string())?;
            settings
                .update_file(|file| {
                    if let Some(env) = file.environment_mut(&from) {
                        env.name = to.clone();
                    }
                    if file.default_environment.as_deref() == Some(from.as_str()) {
                        file.default_environment = Some(to.clone());
                    }
                })
                .map_err(|err| err.to_string())?;
            let _ = old_keys.delete_everything(&env.secrets);
            println!("Renamed {from} to {to}.");
            Ok(())
        }
        EnvCommand::Default { name } => {
            if settings.file().environment(&name).is_none() {
                return Err(format!("there is no environment named {name:?}"));
            }
            settings
                .update_file(|file| file.default_environment = Some(name.clone()))
                .map_err(|err| err.to_string())?;
            println!("{name} is now the default environment.");
            Ok(())
        }
        EnvCommand::Allow { dir } => {
            let folder = allow_folder(&mut settings, dir.as_deref().unwrap_or("."))?;
            println!("{current} may now use {folder} and everything in it.");
            Ok(())
        }
        EnvCommand::Disallow { dir } => {
            let target = canonical(&dir)?;
            let mut removed = false;
            settings
                .update_environment(|env| {
                    let before = env.folders.len();
                    env.folders.retain(|folder| {
                        let path = girdle_core::settings::expand_home(folder);
                        std::fs::canonicalize(&path).unwrap_or(path) != target
                    });
                    removed = env.folders.len() != before;
                })
                .map_err(|err| err.to_string())?;
            if removed {
                println!("{current} may no longer use {}.", shorten_home(&target));
            } else {
                println!(
                    "{} was not one of {current}'s folders.",
                    shorten_home(&target)
                );
            }
            Ok(())
        }
        EnvCommand::SetVar { name, value } => {
            check_var_name(&name)?;
            settings
                .update_environment(|env| {
                    env.env.insert(name.clone(), value);
                })
                .map_err(|err| err.to_string())?;
            println!("Set {name} for bash commands in {current}.");
            Ok(())
        }
        EnvCommand::UnsetVar { name } => {
            settings
                .update_environment(|env| {
                    env.env.remove(&name);
                })
                .map_err(|err| err.to_string())?;
            println!("Removed {name} from {current}.");
            Ok(())
        }
        EnvCommand::SetSecret { name, stdin } => {
            check_var_name(&name)?;
            let value = if stdin || !std::io::stdin().is_terminal() {
                read_key_from_stdin()?
            } else {
                read_masked(&name)?
            };
            let saved = credentials(&settings)?
                .save_secret(&name, &value)
                .map_err(|err| err.to_string())?;
            settings
                .update_environment(|env| {
                    if !env.secrets.contains(&name) {
                        env.secrets.push(name.clone());
                    }
                })
                .map_err(|err| err.to_string())?;
            let place = match saved {
                SavedTo::Keyring => "the OS keyring".to_owned(),
                SavedTo::FallbackFile { path, .. } => path.display().to_string(),
            };
            println!("Saved {name} for bash commands in {current}, in {place}.");
            Ok(())
        }
        EnvCommand::DeleteSecret { name } => {
            credentials(&settings)?
                .delete_secret(&name)
                .map_err(|err| err.to_string())?;
            settings
                .update_environment(|env| env.secrets.retain(|s| *s != name))
                .map_err(|err| err.to_string())?;
            println!("Deleted {name} from {current}.");
            Ok(())
        }
        EnvCommand::ListSecrets => {
            let secrets = settings
                .environment()
                .map(|env| env.secrets.clone())
                .unwrap_or_default();
            if secrets.is_empty() {
                println!("{current} has no secrets.");
            }
            for name in secrets {
                println!("{name}");
            }
            Ok(())
        }
    }
}

/// Checks the environment in use may work in the current folder, offering to allow it,
/// and returns the folders its file tools may use.
pub fn check_folder(settings: &mut Settings) -> Result<FolderAccess, String> {
    let name = settings.environment_name().to_owned();
    let cwd = std::env::current_dir()
        .and_then(std::fs::canonicalize)
        .map_err(|err| format!("cannot read the current directory: {err}"))?;
    let access = |settings: &Settings| {
        let folders = settings
            .environment()
            .map(EnvironmentConfig::folder_paths)
            .unwrap_or_default();
        FolderAccess::only(&name, folders)
    };
    let current = access(settings);
    if current.allows(&cwd) {
        return Ok(current);
    }

    let place = shorten_home(&cwd);
    let question =
        format!("The {name} environment may not use {place} yet. Allow it (and its subfolders)?");
    if std::io::stdin().is_terminal() && std::io::stderr().is_terminal() && confirm(&question)? {
        allow_folder(settings, ".")?;
        eprintln!("girdle: {name} may now use {place}.");
        return Ok(access(settings));
    }
    Err(format!(
        "the {name} environment may not use {place}. Allow it with `girdle env allow --env \
         {name}`, or choose another environment with --env."
    ))
}

/// The bash tool for the environment in use: its variables and secrets, inside a fence
/// that limits commands to its folders where the system supports one. Also returns notes
/// for the user, such as a secret that could not be loaded or a missing fence.
pub fn bash_tool(
    settings: &Settings,
    access: &FolderAccess,
) -> Result<(Bash, Vec<String>), String> {
    let mut notes = Vec::new();
    let env = settings.environment().cloned().unwrap_or_default();
    let mut bash = Bash::new().with_env(env.env.clone());

    if !env.secrets.is_empty() {
        let store = credentials(settings)?;
        for name in &env.secrets {
            match store.load_secret(name) {
                Ok(Some(value)) => bash = bash.with_secret(name, value),
                Ok(None) => notes.push(format!(
                    "The secret {name} is not stored; set it with `girdle env secret set {name}`."
                )),
                Err(err) => notes.push(format!("Could not load the secret {name}: {err}")),
            }
        }
    }

    if !sandbox::is_supported() {
        notes.push(
            "Bash commands are not fenced: this system has no Landlock or Seatbelt. They start in the \
             environment's folder and still need your approval."
                .to_owned(),
        );
        return Ok((bash, notes));
    }
    let launcher = std::env::current_exe()
        .map_err(|err| format!("cannot find Girdle's own program: {err}"))?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let mut read_write = access.folders().to_vec();
    read_write.extend(env.sandbox_path_list());
    read_write.extend(sandbox::default_read_write(home.as_deref()));
    let fence = Fence {
        launcher,
        read_write,
        read_only: sandbox::default_read_only(home.as_deref()),
    };
    Ok((bash.with_fence(fence), notes))
}

/// Prints the environment in use.
fn show(settings: &Settings) {
    let name = settings.environment_name();
    let default = settings.is_default_environment();
    println!(
        "Environment: {name}{}",
        if default { " (default)" } else { "" }
    );
    let Some(env) = settings.environment() else {
        return;
    };
    if env.folders.is_empty() {
        println!("Folders:     none yet (`girdle env allow` adds this folder)");
    } else {
        println!("Folders:     {}", env.folders.join(", "));
    }
    for (key, value) in [
        ("Provider", &env.provider),
        ("Model", &env.model),
        ("Base URL", &env.base_url),
        ("Effort", &env.effort),
    ] {
        if let Some(value) = value {
            println!("{:<12} {value}", format!("{key}:"));
        }
    }
    if !env.env.is_empty() {
        let vars: Vec<String> = env.env.iter().map(|(k, v)| format!("{k}={v}")).collect();
        println!("Variables:   {}", vars.join(", "));
    }
    if !env.secrets.is_empty() {
        println!("Secrets:     {}", env.secrets.join(", "));
    }
    if !env.sandbox_paths.is_empty() {
        println!("Sandbox:     {}", env.sandbox_paths.join(", "));
    }
    if let Some(dir) = settings.environment_dir() {
        println!("Files:       {}", dir.display());
    }
}

/// Adds `dir` to the folders of the environment in use. Returns it as written.
pub fn allow_folder(settings: &mut Settings, dir: &str) -> Result<String, String> {
    let path = canonical(dir)?;
    if !path.is_dir() {
        return Err(format!("{} is not a folder", path.display()));
    }
    let folder = shorten_home(&path);
    let entry = folder.clone();
    settings
        .update_environment(|env| {
            if !env.folders.contains(&entry) {
                env.folders.push(entry);
            }
        })
        .map_err(|err| err.to_string())?;
    Ok(folder)
}

/// `dir` as an absolute path with symlinks resolved, `~` expanded.
fn canonical(dir: &str) -> Result<PathBuf, String> {
    let path = girdle_core::settings::expand_home(dir);
    std::fs::canonicalize(&path).map_err(|err| format!("cannot find {}: {err}", path.display()))
}

fn check_name(name: &str) -> Result<(), String> {
    if is_environment_name(name) {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a valid environment name: use letters, digits, - and _"
        ))
    }
}

fn check_var_name(name: &str) -> Result<(), String> {
    if is_env_var_name(name) {
        Ok(())
    } else {
        Err(format!(
            "{name:?} is not a valid variable name: use letters, digits and _"
        ))
    }
}

/// Asks a yes-or-no question on the terminal. No terminal means no.
pub fn confirm(question: &str) -> Result<bool, String> {
    if !std::io::stdin().is_terminal() {
        return Ok(false);
    }
    eprint!("{question} [y/N] ");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut answer)
        .map_err(|err| format!("cannot read the answer: {err}"))?;
    Ok(matches!(answer.trim(), "y" | "Y" | "yes" | "Yes"))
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
    fn allow_folder_adds_it_once_to_the_environment_in_use() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        std::fs::write(
            &path,
            r#"{"default_environment":"a","environments":[{"name":"a"},{"name":"b"}]}"#,
        )
        .unwrap();
        let project = dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        let mut settings = Settings::load_from(&path).unwrap();
        settings.select_environment(Some("b")).unwrap();
        let folder = allow_folder(&mut settings, project.to_str().unwrap()).unwrap();
        allow_folder(&mut settings, project.to_str().unwrap()).unwrap();

        let saved = Settings::load_from(&path).unwrap();
        assert_eq!(saved.file().environment("b").unwrap().folders, vec![folder]);
        assert!(saved.file().environment("a").unwrap().folders.is_empty());
        assert!(allow_folder(&mut settings, "/definitely/not/here").is_err());
    }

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
