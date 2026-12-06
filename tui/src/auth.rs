//! API key handling: the `girdle auth ...` subcommands, and the `/login`, `/auth` and
//! `/logout` commands inside the TUI.
//!
//! Keys are stored with [`CredentialStore`] (the OS keyring, or a `0600` file when no keyring
//! is available). They never pass through the conversation: the TUI collects them in a
//! masked prompt and hands them straight to the store and the agent.

use std::io::{BufRead, IsTerminal, Write as _};

use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use crossterm::terminal;
use girdle_core::credentials::{infer_provider, normalize_provider};
use girdle_core::oauth::{PendingOAuth, open_browser};
use girdle_core::{
    AgentConfig, CredentialStore, Provider, ProviderError, ResolvedProvider, SavedTo, SecretSource,
    SecretString, Settings, UserCommand,
};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::app::{Action, App};
use crate::cli::AuthCommand;
use crate::picker::{Picker, Platform, annotate, load_platforms, resolve_all, resolve_named};
use girdle_core::usage::{UsageReport, UsageStore};

/// The result of a browser login, sent back to the event loop.
pub type LoginResult = Result<SecretString, String>;

/// Runs a `girdle auth ...` subcommand outside the TUI.
pub async fn run_command(command: AuthCommand, settings: &Settings) -> Result<(), String> {
    let store = crate::envs::credentials(settings)?;
    match command {
        AuthCommand::Login => {
            let pending = PendingOAuth::start().await.map_err(|err| err.to_string())?;
            eprintln!("Opening your browser to log in to OpenRouter. If it does not open, visit:");
            eprintln!("\n  {}\n", pending.auth_url);
            let _ = open_browser(&pending.auth_url);
            eprintln!("Waiting for the login to finish (Ctrl-C cancels)…");
            let key = pending
                .wait_for_key()
                .await
                .map_err(|err| err.to_string())?;
            let saved = store
                .save("openrouter", &key)
                .map_err(|err| err.to_string())?;
            println!("Logged in. {}", saved_message("openrouter", &saved));
            if let Some(warning) = env_override_warning("openrouter", settings) {
                println!("{warning}");
            }
            Ok(())
        }
        AuthCommand::Set { provider, stdin } => {
            let named = provider
                .as_deref()
                .map(normalize_provider)
                .transpose()
                .map_err(|err| err.to_string())?;
            let key = if stdin || !std::io::stdin().is_terminal() {
                read_key_from_stdin()?
            } else {
                read_masked(named.as_deref().unwrap_or("API"))?
            };
            let kind = named.unwrap_or_else(|| infer_provider(key.expose(), None));
            let saved = store.save(&kind, &key).map_err(|err| err.to_string())?;
            println!("{}", saved_message(&kind, &saved));
            if let Some(warning) = env_override_warning(&kind, settings) {
                println!("{warning}");
            }
            Ok(())
        }
        AuthCommand::Status => {
            for line in status_lines(&store, None, settings)? {
                println!("{line}");
            }
            Ok(())
        }
        AuthCommand::Delete { provider } => {
            let removed = match provider {
                Some(name) => {
                    let name = normalize_provider(&name).map_err(|err| err.to_string())?;
                    if store.delete(&name).map_err(|err| err.to_string())? {
                        vec![name]
                    } else {
                        Vec::new()
                    }
                }
                None => store.delete_all().map_err(|err| err.to_string())?,
            };
            if removed.is_empty() {
                println!("No stored keys to delete.");
            } else {
                println!("Deleted stored keys for: {}.", removed.join(", "));
            }
            Ok(())
        }
    }
}

/// Reads one line from standard input as the key.
pub fn read_key_from_stdin() -> Result<SecretString, String> {
    let mut line = String::new();
    std::io::stdin()
        .lock()
        .read_line(&mut line)
        .map_err(|err| format!("cannot read the key from stdin: {err}"))?;
    let key = SecretString::new(line.trim().to_owned());
    // Wipe the buffer that held the raw line.
    drop(SecretString::new(line));
    if key.is_empty() {
        return Err("no key given on stdin".into());
    }
    Ok(key)
}

/// Prompts for a key on the terminal without echoing it.
pub fn read_masked(label: &str) -> Result<SecretString, String> {
    struct RawMode;
    impl Drop for RawMode {
        fn drop(&mut self) {
            let _ = terminal::disable_raw_mode();
        }
    }

    eprint!("Paste your {label} key (input is hidden), then press Enter: ");
    let _ = std::io::stderr().flush();
    terminal::enable_raw_mode().map_err(|err| format!("cannot read from the terminal: {err}"))?;
    let raw = RawMode;

    let mut text = String::new();
    let result = loop {
        match event::read() {
            Ok(Event::Key(key_event)) if key_event.kind != KeyEventKind::Release => {
                let ctrl = key_event.modifiers.contains(KeyModifiers::CONTROL);
                match key_event.code {
                    KeyCode::Enter => break Ok(()),
                    KeyCode::Esc => break Err("cancelled".to_owned()),
                    KeyCode::Char('c') if ctrl => break Err("cancelled".to_owned()),
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char(c) if !ctrl => text.push(c),
                    _ => {}
                }
            }
            Ok(Event::Paste(pasted)) => text.extend(pasted.chars().filter(|c| !c.is_control())),
            Ok(_) => {}
            Err(err) => break Err(format!("cannot read from the terminal: {err}")),
        }
    };
    drop(raw);
    eprintln!();
    let key = SecretString::new(text.trim().to_owned());
    // Wipe the buffer that held the typed text.
    drop(SecretString::new(text));
    result?;
    if key.is_empty() {
        return Err("no key given".into());
    }
    Ok(key)
}

/// Says where a key was saved.
pub fn saved_message(provider: &str, saved: &SavedTo) -> String {
    match saved {
        SavedTo::Keyring => format!("Saved the {provider} key in the OS keyring."),
        SavedTo::FallbackFile { path, reason } => format!(
            "Saved the {provider} key in {} (readable only by you), because the OS keyring is \
             not available: {reason}",
            path.display()
        ),
    }
}

/// The environment variable that would win over a stored key for `provider`, if one is set.
/// Only the default environment reads keys from the shell.
fn env_override(provider: &str, settings: &Settings) -> Option<&'static str> {
    if !settings.is_default_environment() {
        return None;
    }
    let set = |name: &str| std::env::var(name).is_ok_and(|value| !value.trim().is_empty());
    if set("GIRDLE_API_KEY") {
        return Some("GIRDLE_API_KEY");
    }
    let var = girdle_core::credentials::key_env_var(provider)?;
    set(var).then_some(var)
}

fn env_override_warning(provider: &str, settings: &Settings) -> Option<String> {
    env_override(provider, settings).map(|var| {
        format!(
            "Note: {var} is set in your environment, and it wins over the stored key when \
             Girdle starts. Remove it (for example from ~/.bashrc) to use the stored key."
        )
    })
}

/// Lists the stored keys and the provider Girdle would use.
fn status_lines(
    store: &CredentialStore,
    active: Option<(&str, &SecretSource)>,
    settings: &Settings,
) -> Result<Vec<String>, String> {
    let mut lines = Vec::new();
    let entries = store
        .status_with_env(|name| settings.var(name))
        .map_err(|err| err.to_string())?;
    if entries.is_empty() {
        lines.push("No API keys found. Use `girdle auth login` or `girdle auth set`.".to_owned());
    } else {
        lines.push("API keys:".to_owned());
        for entry in entries {
            lines.push(format!("  {:<18} {}", entry.provider, entry.source));
        }
    }
    match active {
        Some((label, source)) => lines.push(format!("In use: {label}, key from {source}.")),
        None => match Provider::resolve_with(Some(store), |name| settings.var(name)) {
            Ok(resolved) => lines.push(format!(
                "Girdle will use: {}, key from {}.",
                resolved.provider.label(),
                resolved.source
            )),
            Err(ProviderError::NoKey) => {}
            Err(err) => lines.push(format!("Cannot pick a provider: {err}")),
        },
    }
    Ok(lines)
}

/// Builds the command that makes the agent use `provider`, and the model it will use.
fn activation(provider: Provider, settings: &Settings) -> Result<(UserCommand, String), String> {
    let config = AgentConfig::from_vars(Some(&provider), |name| settings.var(name))?;
    let model = config.model.clone();
    let command = UserCommand::SetProvider {
        provider: Box::new(provider),
        model: Some(config.model),
        max_tokens: Some(config.max_tokens),
    };
    Ok((command, model))
}

/// Handles the auth actions of the TUI.
pub struct AuthController {
    store: CredentialStore,
    settings: Settings,
    /// The provider in use and where its key came from, if any.
    active: Option<(String, SecretSource)>,
    /// A browser login waiting for its callback.
    login: Option<JoinHandle<()>>,
    login_results: mpsc::Sender<LoginResult>,
    /// Where rate limits are remembered.
    usage: UsageStore,
    /// The model lists being fetched for the picker.
    picker_task: Option<JoinHandle<()>>,
    picker_results: mpsc::Sender<Vec<Platform>>,
}

impl AuthController {
    /// Returns the controller, and the channels that receive browser-login results and
    /// the model picker's rows.
    pub fn new(
        store: CredentialStore,
        settings: Settings,
        active: Option<&ResolvedProvider>,
    ) -> (
        Self,
        mpsc::Receiver<LoginResult>,
        mpsc::Receiver<Vec<Platform>>,
    ) {
        let (login_tx, login_rx) = mpsc::channel(1);
        let (picker_tx, picker_rx) = mpsc::channel(1);
        let usage = crate::envs::usage(&settings);
        let controller = AuthController {
            store,
            usage,
            settings,
            active: active.map(|r| (r.provider.label().to_owned(), r.source.clone())),
            login: None,
            login_results: login_tx,
            picker_task: None,
            picker_results: picker_tx,
        };
        (controller, login_rx, picker_rx)
    }

    /// Handles an auth action. Returns the commands to send to the agent.
    pub async fn handle(&mut self, action: Action, app: &mut App) -> Vec<UserCommand> {
        match action {
            Action::StartLogin => {
                self.start_login(app).await;
                Vec::new()
            }
            Action::CancelLogin => {
                if let Some(task) = self.login.take() {
                    task.abort();
                }
                Vec::new()
            }
            Action::SaveApiKey {
                provider,
                key,
                then_pick,
            } => {
                let kind = match provider.as_deref().map(normalize_provider).transpose() {
                    Ok(Some(kind)) => kind,
                    Ok(None) => {
                        let configured = self.settings.var("GIRDLE_PROVIDER");
                        infer_provider(key.expose(), configured.as_deref())
                    }
                    Err(err) => {
                        app.notice(err.to_string());
                        return Vec::new();
                    }
                };
                if then_pick {
                    // Chosen from the picker: save the key, then show its models.
                    if self.save_key(&kind, &key, app).is_some() {
                        self.open_picker(app);
                    }
                    return Vec::new();
                }
                self.save_and_activate(&kind, key, app)
            }
            Action::OpenModelPicker => {
                self.open_picker(app);
                Vec::new()
            }
            Action::PickModel { provider, model } => {
                self.switch_model(model, Some(provider), app, true)
            }
            Action::AuthStatus => {
                let active = self
                    .active
                    .as_ref()
                    .map(|(label, source)| (label.as_str(), source));
                match status_lines(&self.store, active, &self.settings) {
                    Ok(lines) => app.notice(lines.join("\n")),
                    Err(err) => app.notice(err),
                }
                if self.active.is_none() {
                    app.notice("No provider in use. Run /login or /auth.");
                }
                Vec::new()
            }
            Action::Logout { provider } => self.logout(provider, app),
            // Not auth actions.
            _ => Vec::new(),
        }
    }

    /// Handles `/model <model> [provider]`. Without a provider, only the model changes.
    /// With one, Girdle switches to that provider, using its key from the environment or
    /// the credential store.
    ///
    /// With `persist`, the choice is also saved as the default in the settings file.
    pub fn switch_model(
        &mut self,
        model: String,
        provider: Option<String>,
        app: &mut App,
        persist: bool,
    ) -> Vec<UserCommand> {
        let Some(name) = provider else {
            app.notice(format!("Now using model {model}."));
            app.model = model.clone();
            return vec![UserCommand::SetModel { model }];
        };
        let kind = match normalize_provider(&name) {
            Ok(kind) => kind,
            Err(err) => {
                app.notice(err.to_string());
                return Vec::new();
            }
        };
        let resolved = match resolve_named(&self.store, &self.settings, &kind) {
            Ok(resolved) => resolved,
            Err(err) => {
                app.notice(format!(
                    "Cannot switch to {kind}: {err}. Add a key with /auth {kind}."
                ));
                return Vec::new();
            }
        };
        let max_tokens = self
            .settings
            .var("GIRDLE_MAX_TOKENS")
            .and_then(|value| value.parse().ok())
            .unwrap_or_else(|| resolved.provider.default_max_tokens());
        let label = resolved.provider.label().to_owned();
        app.notice(format!(
            "Now using {label} with model {model}, key from {}.",
            resolved.source
        ));
        if persist {
            let saved = self.settings.update_environment(|file| {
                file.model = Some(model.clone());
                file.provider = Some(kind.clone());
            });
            match saved {
                Ok(path) => app.notice(format!("Saved as the default in {}.", path.display())),
                Err(err) => app.notice(format!("Could not save the default: {err}")),
            }
        }
        app.model = model.clone();
        app.authenticated = true;
        self.active = Some((label, resolved.source));
        vec![UserCommand::SetProvider {
            provider: Box::new(resolved.provider),
            model: Some(model),
            max_tokens: Some(max_tokens),
        }]
    }

    /// Handles the end of a browser login.
    pub fn finish_login(&mut self, result: LoginResult, app: &mut App) -> Vec<UserCommand> {
        self.login = None;
        app.close_auth_prompt();
        match result {
            Ok(key) => self.save_and_activate("openrouter", key, app),
            Err(err) => {
                app.notice(format!("Login failed: {err}"));
                Vec::new()
            }
        }
    }

    async fn start_login(&mut self, app: &mut App) {
        if let Some(task) = self.login.take() {
            task.abort();
        }
        let pending = match PendingOAuth::start().await {
            Ok(pending) => pending,
            Err(err) => {
                app.notice(format!("Cannot start the login: {err}"));
                return;
            }
        };
        let _ = open_browser(&pending.auth_url);
        app.show_browser_login(pending.auth_url.clone());
        let results = self.login_results.clone();
        self.login = Some(tokio::spawn(async move {
            let result = pending.wait_for_key().await.map_err(|err| err.to_string());
            let _ = results.send(result).await;
        }));
    }

    fn save_and_activate(
        &mut self,
        kind: &str,
        key: SecretString,
        app: &mut App,
    ) -> Vec<UserCommand> {
        let Some(source) = self.save_key(kind, &key, app) else {
            return Vec::new();
        };
        let provider = match Provider::from_key_with_vars(kind, key, |name| self.settings.var(name))
        {
            Ok(provider) => provider,
            Err(err) => {
                app.notice(format!("The key is saved, but cannot be used yet: {err}"));
                return Vec::new();
            }
        };
        if provider.default_model().is_none() {
            // No sensible default model: let the user choose one.
            app.notice(format!("Choose a {kind} model."));
            self.open_picker(app);
            return Vec::new();
        }
        self.activate(provider, source, app)
    }

    /// Saves a key and reports where. Returns where it is now stored, or `None` on failure.
    fn save_key(&mut self, kind: &str, key: &SecretString, app: &mut App) -> Option<SecretSource> {
        let source = match self.store.save(kind, key) {
            Ok(saved) => {
                app.notice(saved_message(kind, &saved));
                match saved {
                    SavedTo::Keyring => SecretSource::Keyring,
                    SavedTo::FallbackFile { path, .. } => SecretSource::FallbackFile(path),
                }
            }
            Err(err) => {
                app.notice(format!("Could not save the key: {err}"));
                return None;
            }
        };
        if let Some(warning) = env_override_warning(kind, &self.settings) {
            app.notice(warning);
        }
        Some(source)
    }

    /// Opens the model picker and starts fetching every provider's models.
    pub fn open_picker(&mut self, app: &mut App) {
        let current = self.active.as_ref().map(|(label, _)| label.clone());
        app.picker = Some(Picker::loading(current, app.model.clone()));
        if let Some(task) = self.picker_task.take() {
            task.abort();
        }
        let providers = resolve_all(&self.store, &self.settings);
        let usage = self.usage.load();
        let results = self.picker_results.clone();
        self.picker_task = Some(tokio::spawn(async move {
            let mut platforms = load_platforms(providers).await;
            annotate(&mut platforms, &usage, girdle_core::usage::now());
            let _ = results.send(platforms).await;
        }));
    }

    /// Remembers what requests reported about rate limits. Failing to write the record
    /// only loses the hint, so errors are ignored.
    pub fn record_usage(&self, reports: Vec<UsageReport>) {
        for report in reports {
            let _ = self.usage.record(&report);
        }
    }

    /// Fills the open picker with the fetched rows.
    pub fn finish_picker(&mut self, platforms: Vec<Platform>, app: &mut App) {
        self.picker_task = None;
        if let Some(picker) = &mut app.picker {
            picker.set_platforms(platforms);
        }
    }

    fn activate(
        &mut self,
        provider: Provider,
        source: SecretSource,
        app: &mut App,
    ) -> Vec<UserCommand> {
        let label = provider.label().to_owned();
        match activation(provider, &self.settings) {
            Ok((command, model)) => {
                app.notice(format!("Now using {label} with model {model}."));
                app.model = model;
                app.authenticated = true;
                self.active = Some((label, source));
                vec![command]
            }
            Err(err) => {
                app.notice(err);
                Vec::new()
            }
        }
    }

    fn logout(&mut self, provider: Option<String>, app: &mut App) -> Vec<UserCommand> {
        let removed = match provider {
            Some(name) => match normalize_provider(&name) {
                Ok(name) => match self.store.delete(&name) {
                    Ok(true) => vec![name],
                    Ok(false) => Vec::new(),
                    Err(err) => {
                        app.notice(format!("Could not delete the key: {err}"));
                        return Vec::new();
                    }
                },
                Err(err) => {
                    app.notice(err.to_string());
                    return Vec::new();
                }
            },
            None => match self.store.delete_all() {
                Ok(removed) => removed,
                Err(err) => {
                    app.notice(format!("Could not delete the keys: {err}"));
                    return Vec::new();
                }
            },
        };
        if removed.is_empty() {
            app.notice("No stored keys to delete.");
        } else {
            app.notice(format!("Deleted stored keys for: {}.", removed.join(", ")));
        }

        // Pick the provider again: a key from the environment, or another stored key, may
        // still be available.
        match Provider::resolve_with(Some(&self.store), |name| self.settings.var(name)) {
            Ok(resolved) => {
                let unchanged = self.active.as_ref().is_some_and(|(label, source)| {
                    label == resolved.provider.label() && *source == resolved.source
                });
                if unchanged {
                    return Vec::new();
                }
                app.notice(format!(
                    "Using {}, key from {}.",
                    resolved.provider.label(),
                    resolved.source
                ));
                self.activate(resolved.provider, resolved.source, app)
            }
            Err(err) => {
                if !matches!(err, ProviderError::NoKey) {
                    app.notice(err.to_string());
                }
                app.notice("No API key in use now. Run /login or /auth to add one.");
                app.authenticated = false;
                self.active = None;
                vec![UserCommand::ClearProvider]
            }
        }
    }
}

impl Drop for AuthController {
    fn drop(&mut self) {
        if let Some(task) = self.login.take() {
            task.abort();
        }
        if let Some(task) = self.picker_task.take() {
            task.abort();
        }
    }
}
