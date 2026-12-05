//! Which model API the agent talks to, and how it is picked from the environment.
//!
//! The agent always works in the Messages API's terms ([`MessagesRequest`] in,
//! [`StreamEvent`]s out). [`Provider`] sends that request to whichever API is configured:
//! the Anthropic Messages API, or any OpenAI-compatible chat-completions API (OpenRouter,
//! OpenAI, Groq, Gemini, Ollama and others), which [`openai`] translates.

use crate::anthropic::{self, ClientError, MessagesRequest, StreamEvent};
use crate::credentials::{CredentialStore, SecretSource, StoreError, normalize_provider};
use crate::openai;
use crate::secret::SecretString;

/// OpenRouter's OpenAI-compatible endpoint.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
/// The model used on OpenRouter when `GIRDLE_MODEL` is not set: a free model with tool
/// calling. Free models come and go; see the README for how to pick another.
pub const OPENROUTER_DEFAULT_MODEL: &str = "nvidia/nemotron-3-ultra-550b-a55b:free";
/// Groq's OpenAI-compatible endpoint.
pub const GROQ_BASE_URL: &str = "https://api.groq.com/openai/v1";
/// Google's OpenAI-compatible endpoint for the Gemini API.
pub const GEMINI_BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
/// Cerebras's OpenAI-compatible endpoint.
pub const CEREBRAS_BASE_URL: &str = "https://api.cerebras.ai/v1";
/// Ollama's OpenAI-compatible endpoint on this machine.
pub const OLLAMA_BASE_URL: &str = "http://localhost:11434/v1";

/// A provider Girdle knows by name, for listing and picking models.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownProvider {
    pub name: &'static str,
    /// Whether it needs an API key.
    pub needs_key: bool,
    /// Where to get a key, or the software, for messages.
    pub get_started: &'static str,
}

/// Every named provider, in the order the model picker lists them. Free options first.
pub const KNOWN_PROVIDERS: &[KnownProvider] = &[
    KnownProvider {
        name: "openrouter",
        needs_key: true,
        get_started: "/login, or a key from https://openrouter.ai/keys",
    },
    KnownProvider {
        name: "groq",
        needs_key: true,
        get_started: "free key at https://console.groq.com/keys",
    },
    KnownProvider {
        name: "gemini",
        needs_key: true,
        get_started: "free key at https://aistudio.google.com/apikey",
    },
    KnownProvider {
        name: "cerebras",
        needs_key: true,
        get_started: "key at https://cloud.cerebras.ai",
    },
    KnownProvider {
        name: "ollama",
        needs_key: false,
        get_started: "install from https://ollama.com, then `ollama pull <model>`",
    },
    KnownProvider {
        name: "anthropic",
        needs_key: true,
        get_started: "key at https://console.anthropic.com",
    },
    KnownProvider {
        name: "openai",
        needs_key: true,
        get_started: "key at https://platform.openai.com/api-keys",
    },
];

/// The model used on the Anthropic API when `GIRDLE_MODEL` is not set.
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-opus-5-5";
/// The name OpenRouter shows for requests from Girdle.
const APP_NAME: &str = "Girdle";

/// The model API to send requests to.
#[derive(Debug, Clone)]
pub enum Provider {
    Anthropic(anthropic::Client),
    /// An OpenAI-compatible API, with a label for messages (such as `openrouter`) and the
    /// model to use when none is configured.
    OpenAi {
        client: openai::Client,
        label: String,
        default_model: Option<String>,
    },
}

/// A resolved provider paired with where its API key came from.
#[derive(Clone)]
pub struct ResolvedProvider {
    pub provider: Provider,
    pub source: SecretSource,
}

impl From<anthropic::Client> for Provider {
    fn from(client: anthropic::Client) -> Self {
        Provider::Anthropic(client)
    }
}

impl From<openai::Client> for Provider {
    fn from(client: openai::Client) -> Self {
        Provider::OpenAi {
            client,
            label: "openai-compatible".to_owned(),
            default_model: None,
        }
    }
}

/// Why no provider could be set up.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ProviderError {
    #[error(
        "no API key configured: run /login or /auth, or set OPENROUTER_API_KEY / ANTHROPIC_API_KEY"
    )]
    NoKey,
    #[error("GIRDLE_PROVIDER={0} needs {1} to be set (or saved with `girdle auth set {0}`)")]
    MissingKey(String, &'static str),
    #[error("GIRDLE_PROVIDER=openai-compatible needs GIRDLE_BASE_URL to be set")]
    MissingBaseUrl,
    #[error(
        "unknown GIRDLE_PROVIDER {0:?}: use openrouter, anthropic, openai, groq, gemini, \
         cerebras, ollama or openai-compatible"
    )]
    Unknown(String),
    #[error("{0}")]
    Store(String),
}

impl From<StoreError> for ProviderError {
    fn from(err: StoreError) -> Self {
        match err {
            StoreError::UnknownProvider(other) => ProviderError::Unknown(other),
            other => ProviderError::Store(other.to_string()),
        }
    }
}

impl Provider {
    /// Picks the provider from environment variables only. See [`Provider::from_vars`].
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::from_vars(|name| std::env::var(name).ok())
    }

    /// Picks the provider from environment variables first, then `store` (OS keyring and
    /// locked-down fallback file).
    pub fn from_store(store: &CredentialStore) -> Result<ResolvedProvider, ProviderError> {
        Self::resolve_with(Some(store), |name| std::env::var(name).ok())
    }

    /// Builds a provider for `kind` using an explicit `key` and environment overrides such
    /// as `GIRDLE_BASE_URL`.
    pub fn from_key(kind: &str, key: SecretString) -> Result<Self, ProviderError> {
        Self::from_key_with_vars(kind, key, |name| std::env::var(name).ok())
    }

    /// Builds a provider for `kind` using an explicit `key` and `var` for non-secret settings.
    pub fn from_key_with_vars(
        kind: &str,
        key: SecretString,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, ProviderError> {
        let kind = normalize_provider(kind)?;
        let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());
        let base_override = var("GIRDLE_BASE_URL");
        build_provider(&kind, Some(key), base_override, &var)
    }

    /// Picks the provider from variables read through `var`:
    ///
    /// - `GIRDLE_PROVIDER` chooses explicitly: `openrouter`, `anthropic`, `openai`, or
    ///   `openai-compatible` (any other server; needs `GIRDLE_BASE_URL`).
    /// - Otherwise OpenRouter is used when `OPENROUTER_API_KEY` is set, and Anthropic when
    ///   `ANTHROPIC_API_KEY` is set.
    /// - `GIRDLE_BASE_URL` overrides the base URL and `GIRDLE_API_KEY` the key, for any
    ///   provider. `ANTHROPIC_BASE_URL` still works for Anthropic.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Result<Self, ProviderError> {
        Self::resolve_with(None, var).map(|resolved| resolved.provider)
    }

    /// Resolves the provider from `var` first, falling back to `store` when provided.
    pub fn resolve_with(
        store: Option<&CredentialStore>,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<ResolvedProvider, ProviderError> {
        let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());
        let key_override = var("GIRDLE_API_KEY").map(SecretString::new);
        let base_override = var("GIRDLE_BASE_URL");

        let kind = if let Some(kind) = var("GIRDLE_PROVIDER") {
            normalize_provider(&kind).unwrap_or_else(|_| kind.trim().to_ascii_lowercase())
        } else if var("OPENROUTER_API_KEY").is_some() {
            "openrouter".to_owned()
        } else if var("ANTHROPIC_API_KEY").is_some() {
            "anthropic".to_owned()
        } else if let Some(kind) = ["groq", "gemini", "cerebras"]
            .into_iter()
            .find(|kind| provider_env_var(kind).is_some_and(|name| var(name).is_some()))
        {
            kind.to_owned()
        } else if key_override.is_some() && base_override.is_some() {
            "openai-compatible".to_owned()
        } else if let Some(store) = store {
            return resolve_from_store(store, key_override, base_override, &var);
        } else {
            return Err(ProviderError::NoKey);
        };

        let env_var = provider_env_var(&kind);
        let (api_key, source) = if let Some(override_key) = key_override {
            (Some(override_key), SecretSource::Env("GIRDLE_API_KEY"))
        } else if let Some(var_name) = env_var
            && let Some(env_key) = var(var_name)
        {
            (
                Some(SecretString::new(env_key)),
                SecretSource::Env(var_name),
            )
        } else if let Some(store) = store
            && let Some(normalized) = normalize_provider(&kind).ok()
            && let Some((stored, source)) = store.load(&normalized)?
        {
            (Some(stored), source)
        } else if keyless(&kind) {
            (None, SecretSource::None)
        } else if let Some(var_name) = env_var {
            return Err(ProviderError::MissingKey(kind, var_name));
        } else {
            return Err(ProviderError::Unknown(kind));
        };

        let provider = build_provider(&kind, api_key, base_override, &var)?;
        Ok(ResolvedProvider { provider, source })
    }

    /// A short name for messages, such as `openrouter`.
    pub fn label(&self) -> &str {
        match self {
            Provider::Anthropic(_) => "anthropic",
            Provider::OpenAi { label, .. } => label,
        }
    }

    /// The active API key, if this provider uses one.
    pub fn secret(&self) -> Option<&SecretString> {
        match self {
            Provider::Anthropic(client) => Some(client.secret()),
            Provider::OpenAi { client, .. } => client.secret(),
        }
    }

    /// The model to use when `GIRDLE_MODEL` is not set, if the provider has a sensible one.
    pub fn default_model(&self) -> Option<&str> {
        match self {
            Provider::Anthropic(_) => Some(ANTHROPIC_DEFAULT_MODEL),
            Provider::OpenAi { default_model, .. } => default_model.as_deref(),
        }
    }

    /// The reply length limit to use when `GIRDLE_MAX_TOKENS` is not set. Smaller for
    /// OpenAI-compatible providers, whose models often cap their output lower.
    pub fn default_max_tokens(&self) -> u32 {
        match self {
            Provider::Anthropic(_) => 64_000,
            Provider::OpenAi { .. } => 32_000,
        }
    }

    /// Sends a streaming request. Returns once the response headers arrive.
    pub async fn stream(&self, request: &MessagesRequest<'_>) -> Result<ReplyStream, ClientError> {
        Ok(match self {
            Provider::Anthropic(client) => ReplyStream::Anthropic(client.stream(request).await?),
            Provider::OpenAi { client, .. } => ReplyStream::OpenAi(client.stream(request).await?),
        })
    }
}

fn provider_env_var(kind: &str) -> Option<&'static str> {
    crate::credentials::key_env_var(kind)
}

/// Whether `kind` works without an API key.
fn keyless(kind: &str) -> bool {
    matches!(
        kind,
        "openai-compatible" | "openai_compatible" | "compatible" | "ollama"
    )
}

fn resolve_from_store(
    store: &CredentialStore,
    key_override: Option<SecretString>,
    base_override: Option<String>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<ResolvedProvider, ProviderError> {
    for &provider_name in crate::credentials::PROVIDERS {
        if provider_name == "openai-compatible" && base_override.is_none() {
            continue;
        }
        if let Some((stored_key, source)) = store.load(provider_name)? {
            let (api_key, source) = match key_override {
                Some(override_key) => (override_key, SecretSource::Env("GIRDLE_API_KEY")),
                None => (stored_key, source),
            };
            let provider = build_provider(provider_name, Some(api_key), base_override, var)?;
            return Ok(ResolvedProvider { provider, source });
        }
    }
    Err(ProviderError::NoKey)
}

fn build_provider(
    kind: &str,
    api_key: Option<SecretString>,
    base_override: Option<String>,
    var: &dyn Fn(&str) -> Option<String>,
) -> Result<Provider, ProviderError> {
    let require_key = |env_name: &'static str| {
        api_key
            .clone()
            .ok_or_else(|| ProviderError::MissingKey(kind.to_owned(), env_name))
    };

    Ok(match kind {
        "anthropic" => {
            let base_url = base_override
                .or_else(|| var("ANTHROPIC_BASE_URL"))
                .unwrap_or_else(|| anthropic::DEFAULT_BASE_URL.to_owned());
            Provider::Anthropic(anthropic::Client::new(
                require_key("ANTHROPIC_API_KEY")?,
                base_url,
            ))
        }
        "openrouter" => {
            let base_url = base_override.unwrap_or_else(|| OPENROUTER_BASE_URL.to_owned());
            let mut client =
                openai::Client::new(base_url, Some(require_key("OPENROUTER_API_KEY")?))
                    .with_header("X-Title", APP_NAME);
            // OpenRouter attributes requests to an app by its referer URL. None is sent
            // unless one is configured.
            if let Some(url) = var("GIRDLE_APP_URL") {
                client = client.with_header("HTTP-Referer", url);
            }
            Provider::OpenAi {
                client,
                label: "openrouter".to_owned(),
                default_model: Some(OPENROUTER_DEFAULT_MODEL.to_owned()),
            }
        }
        "openai" => {
            let base_url = base_override.unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
            Provider::OpenAi {
                client: openai::Client::new(base_url, Some(require_key("OPENAI_API_KEY")?)),
                label: "openai".to_owned(),
                default_model: None,
            }
        }
        "groq" | "gemini" | "cerebras" => {
            let base_url = base_override.unwrap_or_else(|| {
                match kind {
                    "groq" => GROQ_BASE_URL,
                    "gemini" => GEMINI_BASE_URL,
                    _ => CEREBRAS_BASE_URL,
                }
                .to_owned()
            });
            let env_name = provider_env_var(kind).unwrap_or("GIRDLE_API_KEY");
            Provider::OpenAi {
                client: openai::Client::new(base_url, Some(require_key(env_name)?)),
                label: kind.to_owned(),
                default_model: None,
            }
        }
        "ollama" => {
            let base_url = base_override.unwrap_or_else(|| OLLAMA_BASE_URL.to_owned());
            Provider::OpenAi {
                client: openai::Client::new(base_url, api_key),
                label: "ollama".to_owned(),
                default_model: None,
            }
        }
        "openai-compatible" | "openai_compatible" | "compatible" => {
            let base_url = base_override.ok_or(ProviderError::MissingBaseUrl)?;
            // Local servers such as Ollama need no key.
            Provider::OpenAi {
                client: openai::Client::new(base_url, api_key),
                label: "openai-compatible".to_owned(),
                default_model: None,
            }
        }
        _ => return Err(ProviderError::Unknown(kind.to_owned())),
    })
}

/// One model in OpenRouter's catalogue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelInfo {
    pub id: String,
    pub context_length: Option<u64>,
    /// Whether the model accepts tool definitions. Girdle needs this.
    pub tools: bool,
    /// Whether the model is free to use (its id ends in `:free`).
    pub free: bool,
}

/// Fetches OpenRouter's model list from `base_url` (such as [`OPENROUTER_BASE_URL`]). It
/// needs no API key.
pub async fn openrouter_models(base_url: &str) -> Result<Vec<ModelInfo>, ClientError> {
    let url = format!("{}/models", base_url.trim_end_matches('/'));
    let response = reqwest::Client::new()
        .get(url)
        .header("X-Title", APP_NAME)
        .send()
        .await?;
    let status = response.status();
    let body = response.text().await?;
    if !status.is_success() {
        return Err(ClientError::Api {
            kind: format!("http_{}", status.as_u16()),
            message: body,
        });
    }
    parse_models(&body)
}

fn parse_models(body: &str) -> Result<Vec<ModelInfo>, ClientError> {
    #[derive(serde::Deserialize)]
    struct List {
        data: Vec<Entry>,
    }
    #[derive(serde::Deserialize)]
    struct Entry {
        id: String,
        #[serde(default)]
        context_length: Option<u64>,
        /// Groq's name for it; some lists have both.
        #[serde(default)]
        context_window: Option<u64>,
        #[serde(default)]
        supported_parameters: Option<Vec<String>>,
    }
    let list: List = serde_json::from_str(body)?;
    Ok(list
        .data
        .into_iter()
        .map(|entry| ModelInfo {
            free: entry.id.ends_with(":free"),
            tools: entry
                .supported_parameters
                .is_some_and(|params| params.iter().any(|p| p == "tools")),
            id: entry.id,
            context_length: entry.context_length.or(entry.context_window),
        })
        .collect())
}

/// Words in the ids of models that cannot chat (speech, images, embeddings, moderation).
const NOT_CHAT: &[&str] = &[
    "embed",
    "whisper",
    "tts",
    "guard",
    "transcribe",
    "moderation",
    "imagen",
    "image",
    "veo",
    "aqa",
    "lyria",
    "audio",
    "speech",
    "live",
    "orpheus",
];

/// Lists the chat models `provider` serves. For OpenRouter, only free models with tool
/// calling are listed. Ids are sorted.
pub async fn list_models(provider: &Provider) -> Result<Vec<ModelInfo>, ClientError> {
    let (client, label) = match provider {
        Provider::Anthropic(_) => {
            return Ok(vec![ModelInfo {
                id: ANTHROPIC_DEFAULT_MODEL.to_owned(),
                context_length: None,
                tools: true,
                free: false,
            }]);
        }
        Provider::OpenAi { client, label, .. } => (client, label.as_str()),
    };
    let body = client.models_json().await?;
    Ok(filter_models(label, parse_models(&body)?))
}

/// Keeps the models worth offering for `label` and tidies their ids.
fn filter_models(label: &str, mut models: Vec<ModelInfo>) -> Vec<ModelInfo> {
    if label == "openrouter" {
        models.retain(|model| model.tools && model.free);
    } else {
        models.retain(|model| {
            let id = model.id.to_ascii_lowercase();
            !NOT_CHAT.iter().any(|word| id.contains(word))
        });
    }
    for model in &mut models {
        // Gemini lists `models/gemini-...`; requests take the bare name.
        if let Some(bare) = model.id.strip_prefix("models/") {
            model.id = bare.to_owned();
        }
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    models.dedup_by(|a, b| a.id == b.id);
    models
}

/// The events of one streamed reply, from either API.
pub enum ReplyStream {
    Anthropic(anthropic::MessageStream),
    OpenAi(openai::ChatStream),
}

impl ReplyStream {
    /// Requests left, if the provider reported them with this reply.
    pub fn rate(&self) -> Option<crate::usage::RateSnapshot> {
        match self {
            ReplyStream::Anthropic(_) => None,
            ReplyStream::OpenAi(stream) => stream.rate,
        }
    }

    /// Waits for the next event. Returns `None` when the stream ends.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, ClientError>> {
        match self {
            ReplyStream::Anthropic(stream) => stream.next().await,
            ReplyStream::OpenAi(stream) => stream.next().await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn pick(vars: &[(&str, &str)]) -> Result<Provider, ProviderError> {
        let vars: HashMap<String, String> = vars
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        Provider::from_vars(|name| vars.get(name).cloned())
    }

    fn base_url(provider: &Provider) -> &str {
        match provider {
            Provider::OpenAi { client, .. } => client.base_url(),
            Provider::Anthropic(_) => "anthropic",
        }
    }

    #[test]
    fn openrouter_key_wins_by_default() {
        let provider = pick(&[("OPENROUTER_API_KEY", "k"), ("ANTHROPIC_API_KEY", "a")]).unwrap();
        assert_eq!(provider.label(), "openrouter");
        assert_eq!(base_url(&provider), OPENROUTER_BASE_URL);
        assert_eq!(provider.default_model(), Some(OPENROUTER_DEFAULT_MODEL));
    }

    #[test]
    fn anthropic_is_used_with_only_its_key_or_when_asked() {
        assert_eq!(
            pick(&[("ANTHROPIC_API_KEY", "a")]).unwrap().label(),
            "anthropic"
        );
        let provider = pick(&[
            ("GIRDLE_PROVIDER", "Anthropic"),
            ("OPENROUTER_API_KEY", "k"),
            ("ANTHROPIC_API_KEY", "a"),
        ])
        .unwrap();
        assert_eq!(provider.label(), "anthropic");
        assert_eq!(provider.default_model(), Some(ANTHROPIC_DEFAULT_MODEL));
    }

    #[test]
    fn base_url_can_be_overridden() {
        let provider = pick(&[
            ("OPENROUTER_API_KEY", "k"),
            ("GIRDLE_BASE_URL", "http://localhost:9999/v1/"),
        ])
        .unwrap();
        assert_eq!(base_url(&provider), "http://localhost:9999/v1");
    }

    #[test]
    fn openai_compatible_needs_a_base_url_but_no_key() {
        assert_eq!(
            pick(&[("GIRDLE_PROVIDER", "openai-compatible")]).err(),
            Some(ProviderError::MissingBaseUrl)
        );
        let provider = pick(&[
            ("GIRDLE_PROVIDER", "openai-compatible"),
            ("GIRDLE_BASE_URL", "http://localhost:11434/v1"),
        ])
        .unwrap();
        assert_eq!(provider.label(), "openai-compatible");
        assert_eq!(provider.default_model(), None);
    }

    #[test]
    fn missing_and_unknown_settings_are_reported() {
        assert_eq!(pick(&[]).err(), Some(ProviderError::NoKey));
        assert_eq!(
            pick(&[("OPENROUTER_API_KEY", "  ")]).err(),
            Some(ProviderError::NoKey)
        );
        assert_eq!(
            pick(&[("GIRDLE_PROVIDER", "openrouter")]).err(),
            Some(ProviderError::MissingKey(
                "openrouter".into(),
                "OPENROUTER_API_KEY"
            ))
        );
        assert_eq!(
            pick(&[("GIRDLE_PROVIDER", "nope")]).err(),
            Some(ProviderError::Unknown("nope".into()))
        );
    }

    #[test]
    fn parses_the_model_list() {
        let body = r#"{"data": [
            {"id": "a/free-tools:free", "context_length": 1000, "supported_parameters": ["tools", "max_tokens"]},
            {"id": "b/paid", "supported_parameters": ["max_tokens"]},
            {"id": "c/bare", "context_length": 8192, "context_window": 131072}
        ]}"#;
        assert_eq!(
            parse_models(body).unwrap(),
            vec![
                ModelInfo {
                    id: "a/free-tools:free".into(),
                    context_length: Some(1000),
                    tools: true,
                    free: true,
                },
                ModelInfo {
                    id: "b/paid".into(),
                    context_length: None,
                    tools: false,
                    free: false,
                },
                ModelInfo {
                    id: "c/bare".into(),
                    context_length: Some(8192),
                    tools: false,
                    free: false,
                },
            ]
        );
    }

    #[test]
    fn model_lists_are_filtered_per_provider() {
        let models = |ids: &[&str]| {
            ids.iter()
                .map(|id| ModelInfo {
                    id: (*id).into(),
                    context_length: None,
                    tools: id.contains("tools"),
                    free: id.ends_with(":free"),
                })
                .collect::<Vec<_>>()
        };
        let ids = |list: Vec<ModelInfo>| list.into_iter().map(|m| m.id).collect::<Vec<_>>();

        assert_eq!(
            ids(filter_models(
                "openrouter",
                models(&["a/tools:free", "b/tools", "c:free"])
            )),
            vec!["a/tools:free"]
        );
        assert_eq!(
            ids(filter_models(
                "groq",
                models(&[
                    "whisper-large-v3",
                    "llama-x",
                    "meta-llama/llama-guard-4",
                    "gpt-oss"
                ])
            )),
            vec!["gpt-oss", "llama-x"]
        );
        assert_eq!(
            ids(filter_models(
                "gemini",
                models(&["models/gemini-flash", "models/text-embedding-004"])
            )),
            vec!["gemini-flash"]
        );
    }

    #[test]
    fn named_free_providers_resolve_with_their_urls() {
        let provider = pick(&[("GIRDLE_PROVIDER", "groq"), ("GROQ_API_KEY", "gsk_x")]).unwrap();
        assert_eq!(provider.label(), "groq");
        assert_eq!(base_url(&provider), GROQ_BASE_URL);

        let provider = pick(&[("GEMINI_API_KEY", "AIza")]).unwrap();
        assert_eq!(provider.label(), "gemini");
        assert_eq!(base_url(&provider), GEMINI_BASE_URL);

        // Ollama runs locally and needs no key.
        let provider = pick(&[("GIRDLE_PROVIDER", "ollama")]).unwrap();
        assert_eq!(base_url(&provider), OLLAMA_BASE_URL);
        assert!(provider.secret().is_none());

        assert_eq!(
            pick(&[("GIRDLE_PROVIDER", "cerebras")]).err(),
            Some(ProviderError::MissingKey(
                "cerebras".into(),
                "CEREBRAS_API_KEY"
            ))
        );
    }

    struct StubKeyring(HashMap<String, String>);

    impl crate::credentials::KeyringBackend for StubKeyring {
        fn get(&self, provider: &str) -> Result<Option<SecretString>, StoreError> {
            Ok(self.0.get(provider).map(|s| SecretString::new(s.clone())))
        }
        fn set(&self, _provider: &str, _secret: &SecretString) -> Result<(), StoreError> {
            Ok(())
        }
        fn delete(&self, _provider: &str) -> Result<bool, StoreError> {
            Ok(false)
        }
    }

    #[test]
    fn resolves_from_keyring_and_env_takes_precedence() {
        let mut entries = HashMap::new();
        entries.insert("openrouter".to_owned(), "sk-or-keyring".to_owned());
        entries.insert("anthropic".to_owned(), "sk-ant-keyring".to_owned());
        let store = CredentialStore::with_backends(Some(Box::new(StubKeyring(entries))), None);

        // With no env vars, OpenRouter from keyring wins by default.
        let resolved = Provider::resolve_with(Some(&store), |_| None).unwrap();
        assert_eq!(resolved.provider.label(), "openrouter");
        assert_eq!(resolved.source, SecretSource::Keyring);
        assert_eq!(
            resolved.provider.secret().unwrap().expose(),
            "sk-or-keyring"
        );

        // Env var overrides keyring for the same provider.
        let env_vars: HashMap<String, String> =
            [("OPENROUTER_API_KEY".into(), "sk-or-env".into())].into();
        let resolved = Provider::resolve_with(Some(&store), |k| env_vars.get(k).cloned()).unwrap();
        assert_eq!(resolved.source, SecretSource::Env("OPENROUTER_API_KEY"));
        assert_eq!(resolved.provider.secret().unwrap().expose(), "sk-or-env");

        // GIRDLE_PROVIDER selects the matching keyring entry.
        let env_vars: HashMap<String, String> =
            [("GIRDLE_PROVIDER".into(), "anthropic".into())].into();
        let resolved = Provider::resolve_with(Some(&store), |k| env_vars.get(k).cloned()).unwrap();
        assert_eq!(resolved.provider.label(), "anthropic");
        assert_eq!(resolved.source, SecretSource::Keyring);
        assert_eq!(
            resolved.provider.secret().unwrap().expose(),
            "sk-ant-keyring"
        );
    }
}
