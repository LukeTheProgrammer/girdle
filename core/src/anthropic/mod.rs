//! A thin client for the Anthropic Messages API, streaming only.
//!
//! [`Client::stream`] sends a request and returns a [`MessageStream`] that yields
//! [`StreamEvent`]s as they arrive. Feed them to a [`MessageBuilder`] to get the finished
//! message.

mod stream;
mod types;

pub use stream::{AssembledMessage, Delta, MessageBuilder, MessageDeltaBody, StreamEvent};
pub use types::{
    CacheControl, ContentBlock, ContextManagement, MIN_COMPACTION_TRIGGER, Message,
    MessagesRequest, OutputConfig, Role, StopReason, ToolDefinition, Usage,
};

use crate::secret::SecretString;
use crate::sse::SseDecoder;
use std::collections::VecDeque;
use stream::ApiErrorBody;

/// The API version this client is written against.
const API_VERSION: &str = "2026-10-21";
/// Beta features the requests use: server-side fallbacks after a refusal, and compaction.
const BETAS: &str = "server-side-fallback-2026-07-01,compact-2026-01-12";
pub const DEFAULT_BASE_URL: &str = "https://api.anthropic.com";

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("ANTHROPIC_API_KEY is not set")]
    MissingApiKey,

    #[error("request failed: {0}")]
    Http(#[from] reqwest::Error),

    /// The API answered with an error status, or sent an error event mid-stream.
    #[error("API error ({kind}): {message}")]
    Api { kind: String, message: String },

    /// The API refused the request for a rate limit or quota (HTTP 429).
    #[error("API error ({kind}): {message}")]
    RateLimited {
        kind: String,
        message: String,
        /// Seconds until it should work again, if the API said.
        retry_after_secs: Option<u64>,
    },

    #[error("could not parse stream event: {0}")]
    BadEvent(#[from] serde_json::Error),
}

/// Talks to the Messages API.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    api_key: SecretString,
    base_url: String,
}

impl Client {
    pub fn new(api_key: impl Into<SecretString>, base_url: impl Into<String>) -> Self {
        Client {
            http: reqwest::Client::new(),
            api_key: api_key.into(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
        }
    }

    pub fn secret(&self) -> &SecretString {
        &self.api_key
    }

    /// Builds a client from `ANTHROPIC_API_KEY` and, if set, `ANTHROPIC_BASE_URL`.
    pub fn from_env() -> Result<Self, ClientError> {
        let api_key = std::env::var("ANTHROPIC_API_KEY")
            .ok()
            .filter(|key| !key.is_empty())
            .ok_or(ClientError::MissingApiKey)?;
        let base_url =
            std::env::var("ANTHROPIC_BASE_URL").unwrap_or_else(|_| DEFAULT_BASE_URL.to_owned());
        Ok(Client::new(api_key, base_url))
    }

    /// Sends a streaming request. Returns once the response headers arrive.
    pub async fn stream(
        &self,
        request: &MessagesRequest<'_>,
    ) -> Result<MessageStream, ClientError> {
        let response = self
            .http
            .post(format!("{}/v1/messages", self.base_url))
            .header("x-api-key", self.api_key.expose())
            .header("anthropic-version", API_VERSION)
            .header("anthropic-beta", BETAS)
            .json(request)
            .send()
            .await?;

        let status = response.status();
        if !status.is_success() {
            let headers = response.headers().clone();
            let body = response.text().await.unwrap_or_default();
            let err = api_error_from_body(status, &body);
            return Err(if status.as_u16() == 429 {
                crate::usage::rate_limited(err, Some(&headers), &body)
            } else {
                err
            });
        }

        Ok(MessageStream {
            response,
            decoder: SseDecoder::new(),
            pending: VecDeque::new(),
            failed: None,
            done: false,
        })
    }
}

/// Turns an error response body into a [`ClientError::Api`].
fn api_error_from_body(status: reqwest::StatusCode, body: &str) -> ClientError {
    #[derive(serde::Deserialize)]
    struct ErrorResponse {
        error: ApiErrorBody,
    }

    match serde_json::from_str::<ErrorResponse>(body) {
        Ok(ErrorResponse { error }) => ClientError::Api {
            kind: error.kind,
            message: error.message,
        },
        Err(_) => ClientError::Api {
            kind: format!("http_{}", status.as_u16()),
            message: body.to_owned(),
        },
    }
}

/// The events of one streamed reply.
pub struct MessageStream {
    response: reqwest::Response,
    decoder: SseDecoder,
    /// Events decoded from a chunk but not yet returned.
    pending: VecDeque<StreamEvent>,
    /// An error to return once `pending` is drained.
    failed: Option<ClientError>,
    done: bool,
}

impl MessageStream {
    /// Waits for the next event. Returns `None` when the stream ends.
    ///
    /// An `error` event is returned as `Err` and ends the stream.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, ClientError>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
                if let StreamEvent::Error { error } = event {
                    self.done = true;
                    self.pending.clear();
                    return Some(Err(ClientError::Api {
                        kind: error.kind,
                        message: error.message,
                    }));
                }
                return Some(Ok(event));
            }
            if let Some(err) = self.failed.take() {
                return Some(Err(err));
            }
            if self.done {
                return None;
            }

            match self.response.chunk().await {
                Ok(Some(bytes)) => {
                    for sse in self.decoder.push(&bytes) {
                        match serde_json::from_str::<StreamEvent>(&sse.data) {
                            Ok(event) => self.pending.push_back(event),
                            Err(err) => {
                                self.done = true;
                                self.failed = Some(err.into());
                                break;
                            }
                        }
                    }
                }
                Ok(None) => self.done = true,
                Err(err) => {
                    self.done = true;
                    self.failed = Some(err.into());
                }
            }
        }
    }
}
