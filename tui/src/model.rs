//! The `girdle model ...` subcommands: show, save or list models outside the TUI.

use girdle_core::credentials::normalize_provider;
use girdle_core::provider::{OPENROUTER_BASE_URL, openrouter_models};
use girdle_core::{AgentConfig, CredentialStore, Provider, ProviderError, Settings};

use crate::cli::ModelCommand;

/// Runs a `girdle model ...` subcommand.
pub async fn run_command(command: ModelCommand, mut settings: Settings) -> Result<(), String> {
    match command {
        ModelCommand::Show => show(&settings),
        ModelCommand::Set { model, provider } => {
            let provider = provider
                .as_deref()
                .map(normalize_provider)
                .transpose()
                .map_err(|err| err.to_string())?;
            let path = settings
                .update_file(|file| {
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
                .update_file(|file| {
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
    let store = CredentialStore::from_env();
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
    println!("Model:    {} (from {model_source})", config.model);
    match &resolved {
        Some(resolved) => {
            let provider_source = settings
                .source_of("GIRDLE_PROVIDER")
                .unwrap_or_else(|| "the available API keys".to_owned());
            println!(
                "Provider: {} (from {provider_source})",
                resolved.provider.label()
            );
            println!("Key:      {}", resolved.source);
        }
        None => println!("Provider: none yet; run `girdle auth login` or `girdle auth set`"),
    }
    if let Some(path) = settings.path() {
        println!("Settings: {}", path.display());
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
