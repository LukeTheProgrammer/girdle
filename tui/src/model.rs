//! The `girdle model ...` subcommands: show, save or list models outside the TUI.

use std::io::IsTerminal;

use crossterm::event::{self, Event};
use girdle_core::credentials::normalize_provider;
use girdle_core::provider::{OPENROUTER_BASE_URL, openrouter_models};
use girdle_core::{AgentConfig, CredentialStore, Provider, ProviderError, SavedTo, Settings};
use ratatui::{TerminalOptions, Viewport};

use crate::auth::read_masked;
use crate::cli::ModelCommand;
use crate::picker::{Outcome, Picker, annotate, load_platforms, resolve_all};

/// The most rows the picker takes on the command line.
const MAX_HEIGHT: u16 = 20;

/// Runs a `girdle model ...` subcommand.
pub async fn run_command(command: ModelCommand, mut settings: Settings) -> Result<(), String> {
    match command {
        ModelCommand::Pick => {
            let interactive = std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            if interactive {
                pick(settings).await
            } else {
                show(&settings)
            }
        }
        ModelCommand::Show => show(&settings),
        ModelCommand::Set { model, provider } => {
            let provider = provider
                .as_deref()
                .map(normalize_provider)
                .transpose()
                .map_err(|err| err.to_string())?;
            let path = settings
                .update_environment(|file| {
                    file.model = Some(model.clone());
                    if provider.is_some() {
                        file.provider = provider.clone();
                    }
                })
                .map_err(|err| err.to_string())?;
            match &provider {
                Some(provider) => println!(
                    "Saved the default model {model} and provider {provider} in {}.",
                    path.display()
                ),
                None => println!("Saved the default model {model} in {}.", path.display()),
            }
            warn_if_overridden(&settings, "GIRDLE_MODEL");
            if provider.is_some() {
                warn_if_overridden(&settings, "GIRDLE_PROVIDER");
            }
            Ok(())
        }
        ModelCommand::Unset => {
            let path = settings
                .update_environment(|file| {
                    file.model = None;
                    file.provider = None;
                })
                .map_err(|err| err.to_string())?;
            println!(
                "Removed the default model and provider from {}.",
                path.display()
            );
            Ok(())
        }
        ModelCommand::List { all } => list(&settings, all).await,
    }
}

/// Shows the picker until the user chooses a model or cancels. Choosing a provider without a
/// key asks for the key, saves it, and shows the picker again.
async fn pick(mut settings: Settings) -> Result<(), String> {
    let store = crate::envs::credentials(&settings)?;
    loop {
        let (current_provider, current_model) = resolve_current(&store, &settings);

        eprintln!("Loading model lists…");
        let mut platforms = load_platforms(resolve_all(&store, &settings)).await;
        let usage = crate::envs::usage(&settings).load();
        annotate(&mut platforms, &usage, girdle_core::usage::now());
        let mut picker = Picker::loading(current_provider, current_model);
        picker.set_platforms(platforms);

        match run_picker(picker).map_err(|err| format!("cannot use the terminal: {err}"))? {
            Outcome::Use { provider, model } => {
                let path = settings
                    .update_environment(|file| {
                        file.model = Some(model.clone());
                        file.provider = Some(provider.clone());
                    })
                    .map_err(|err| err.to_string())?;
                println!(
                    "Girdle will use {provider} with model {model} (saved in {}).",
                    path.display()
                );
                warn_if_overridden(&settings, "GIRDLE_MODEL");
                warn_if_overridden(&settings, "GIRDLE_PROVIDER");
                return Ok(());
            }
            Outcome::AddKey { provider } => {
                let key = read_masked(&provider)?;
                let saved = store.save(&provider, &key).map_err(|err| err.to_string())?;
                let place = match saved {
                    SavedTo::Keyring => "the OS keyring".to_owned(),
                    SavedTo::FallbackFile { path, .. } => path.display().to_string(),
                };
                println!("Saved the {provider} key in {place}.");
            }
            Outcome::Cancel => return Ok(()),
        }
    }
}

/// The provider (if any) and model Girdle would start with.
fn resolve_current(store: &CredentialStore, settings: &Settings) -> (Option<String>, String) {
    let provider = Provider::resolve_with(Some(store), |name| settings.var(name)).ok();
    let model = AgentConfig::from_vars(provider.as_ref().map(|r| &r.provider), |name| {
        settings.var(name)
    })
    .map(|config| config.model)
    .unwrap_or_default();
    (provider.map(|r| r.provider.label().to_owned()), model)
}

/// Draws the picker in a viewport at the bottom of the terminal until it has an outcome.
fn run_picker(mut picker: Picker) -> std::io::Result<Outcome> {
    let (_, rows) = crossterm::terminal::size()?;
    let height = picker
        .wanted_height()
        .min(MAX_HEIGHT)
        .min(rows.saturating_sub(1))
        .max(5);
    // An inline viewport asks the terminal where the cursor is. If it does not answer,
    // use the whole screen instead.
    let mut terminal = match ratatui::try_init_with_options(TerminalOptions {
        viewport: Viewport::Inline(height),
    }) {
        Ok(terminal) => terminal,
        Err(_) => {
            ratatui::restore();
            ratatui::try_init()?
        }
    };
    let outcome = loop {
        if let Err(err) = terminal.draw(|frame| picker.render(frame, frame.area())) {
            break Err(err);
        }
        match event::read() {
            Ok(Event::Key(key)) => {
                if let Some(outcome) = picker.on_key(key) {
                    break Ok(outcome);
                }
            }
            Ok(_) => {}
            Err(err) => break Err(err),
        }
    };
    // Remove the picker so the result prints where it was.
    let _ = terminal.clear();
    ratatui::restore();
    outcome
}

/// Says when an environment variable hides the value just saved.
fn warn_if_overridden(settings: &Settings, name: &str) {
    if let Some(source) = settings.source_of(name)
        && source.starts_with("environment")
    {
        println!(
            "Note: {name} is set in your environment, and it wins over the settings file. \
             Unset it to use the saved value."
        );
    }
}

/// Prints the provider and model Girdle would start with, and where each comes from.
fn show(settings: &Settings) -> Result<(), String> {
    let store = crate::envs::credentials(settings)?;
    let resolved = match Provider::resolve_with(Some(&store), |name| settings.var(name)) {
        Ok(resolved) => Some(resolved),
        Err(ProviderError::NoKey) => None,
        Err(err) => return Err(err.to_string()),
    };
    let config = AgentConfig::from_vars(resolved.as_ref().map(|r| &r.provider), |name| {
        settings.var(name)
    })?;

    let model_source = settings
        .source_of("GIRDLE_MODEL")
        .unwrap_or_else(|| "the provider's default".to_owned());
    println!("Environment: {}", settings.environment_name());
    println!("Model:       {} (from {model_source})", config.model);
    match &resolved {
        Some(resolved) => {
            let provider_source = settings
                .source_of("GIRDLE_PROVIDER")
                .unwrap_or_else(|| "the available API keys".to_owned());
            println!(
                "Provider:    {} (from {provider_source})",
                resolved.provider.label()
            );
            println!("Key:         {}", resolved.source);
        }
        None => println!("Provider:    none yet; run `girdle auth login` or `girdle auth set`"),
    }
    if let Some(path) = settings.path() {
        println!("Settings:    {}", path.display());
    }
    Ok(())
}

/// Lists OpenRouter models that support tools.
async fn list(settings: &Settings, all: bool) -> Result<(), String> {
    let mut models = openrouter_models(OPENROUTER_BASE_URL)
        .await
        .map_err(|err| format!("cannot fetch the model list: {err}"))?;
    models.retain(|model| model.tools && (all || model.free));
    models.sort_by(|a, b| a.id.cmp(&b.id));
    if models.is_empty() {
        println!("No matching models found.");
        return Ok(());
    }

    let current = settings.var("GIRDLE_MODEL");
    let width = models.iter().map(|m| m.id.len()).max().unwrap_or(0);
    for model in &models {
        let marker = if current.as_deref() == Some(model.id.as_str()) {
            "*"
        } else {
            " "
        };
        let context = model
            .context_length
            .map(|tokens| format!("{}k context", tokens / 1000))
            .unwrap_or_default();
        println!("{marker} {:<width$}  {context}", model.id);
    }
    let kind = if all { "" } else { "free " };
    println!(
        "\n{} {kind}OpenRouter models with tool calling. Use one with `girdle model set <id>`, \
         or for one run with `girdle --model <id>`.",
        models.len()
    );
    Ok(())
}
