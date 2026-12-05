//! Which model API the agent talks to, and how it is picked from the environment.
//!
//! The agent always works in the Messages API's terms ([`MessagesRequest`] in,
//! [`StreamEvent`]s out). [`Provider`] sends that request to whichever API is configured:
//! the Anthropic Messages API, or any OpenAI-compatible chat-completions API (OpenRouter,
//! OpenAI, Groq, Gemini, Ollama and others), which [`openai`] translates.

use crate::anthropic::{self, ClientError, MessagesRequest, StreamEvent};
use crate::openai;

/// OpenRouter's OpenAI-compatible endpoint.
pub const OPENROUTER_BASE_URL: &str = "https://openrouter.ai/api/v1";
/// The model used on OpenRouter when `GIRDLE_MODEL` is not set: a free model with tool
/// calling. Free models come and go; see the README for how to pick another.
pub const OPENROUTER_DEFAULT_MODEL: &str = "nvidia/nemotron-3-ultra-550b-a55b:free";
/// The model used on the Anthropic API when `GIRDLE_MODEL` is not set.
pub const ANTHROPIC_DEFAULT_MODEL: &str = "claude-opus-5-5";
/// The name OpenRouter shows for requests from Girdle.
const APP_NAME: &str = "Girdle";

/// The model API to send requests to.
#[derive(Clone)]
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
        "no API key found: set OPENROUTER_API_KEY or ANTHROPIC_API_KEY (in the environment or \
         a .env file), or set GIRDLE_PROVIDER"
    )]
    NoKey,
    #[error("GIRDLE_PROVIDER={0} needs {1} to be set")]
    MissingKey(String, &'static str),
    #[error("GIRDLE_PROVIDER=openai-compatible needs GIRDLE_BASE_URL to be set")]
    MissingBaseUrl,
    #[error(
        "unknown GIRDLE_PROVIDER {0:?}: use anthropic, openrouter, openai or openai-compatible"
    )]
    Unknown(String),
}

impl Provider {
    /// Picks the provider from environment variables. See [`Provider::from_vars`].
    pub fn from_env() -> Result<Self, ProviderError> {
        Self::from_vars(|name| std::env::var(name).ok())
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
        let var = |name: &str| var(name).filter(|value| !value.trim().is_empty());
        let key_override = var("GIRDLE_API_KEY");
        let base_override = var("GIRDLE_BASE_URL");

        let kind = match var("GIRDLE_PROVIDER") {
            Some(kind) => kind.trim().to_ascii_lowercase(),
            None if var("OPENROUTER_API_KEY").is_some() => "openrouter".to_owned(),
            None if var("ANTHROPIC_API_KEY").is_some() => "anthropic".to_owned(),
            None if key_override.is_some() && base_override.is_some() => {
                "openai-compatible".to_owned()
            }
            None => return Err(ProviderError::NoKey),
        };
        let key = |name: &'static str| {
            key_override
                .clone()
                .or_else(|| var(name))
                .ok_or_else(|| ProviderError::MissingKey(kind.clone(), name))
        };

        Ok(match kind.as_str() {
            "anthropic" => {
                let base_url = base_override
                    .or_else(|| var("ANTHROPIC_BASE_URL"))
                    .unwrap_or_else(|| anthropic::DEFAULT_BASE_URL.to_owned());
                Provider::Anthropic(anthropic::Client::new(key("ANTHROPIC_API_KEY")?, base_url))
            }
            "openrouter" => {
                let base_url = base_override.unwrap_or_else(|| OPENROUTER_BASE_URL.to_owned());
                let mut client = openai::Client::new(base_url, Some(key("OPENROUTER_API_KEY")?))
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
                let base_url =
                    base_override.unwrap_or_else(|| "https://api.openai.com/v1".to_owned());
                Provider::OpenAi {
                    client: openai::Client::new(base_url, Some(key("OPENAI_API_KEY")?)),
                    label: "openai".to_owned(),
                    default_model: None,
                }
            }
            "openai-compatible" | "openai_compatible" | "compatible" => {
                let base_url = base_override.ok_or(ProviderError::MissingBaseUrl)?;
                // Local servers such as Ollama need no key.
                Provider::OpenAi {
                    client: openai::Client::new(base_url, key_override),
                    label: "openai-compatible".to_owned(),
                    default_model: None,
                }
            }
            _ => return Err(ProviderError::Unknown(kind)),
        })
    }

    /// A short name for messages, such as `openrouter`.
    pub fn label(&self) -> &str {
        match self {
            Provider::Anthropic(_) => "anthropic",
            Provider::OpenAi { label, .. } => label,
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

/// The events of one streamed reply, from either API.
pub enum ReplyStream {
    Anthropic(anthropic::MessageStream),
    OpenAi(openai::ChatStream),
}

impl ReplyStream {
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
}
