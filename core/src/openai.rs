//! A client for OpenAI-compatible chat-completions APIs, streaming only.
//!
//! Many providers speak this format: OpenRouter, OpenAI, Groq, Gemini's compatibility
//! endpoint, Ollama and others. The agent works in the Messages API's terms, so this module
//! translates both ways:
//!
//! - [`chat_request`] turns a [`MessagesRequest`] into a `POST /chat/completions` body: the
//!   system prompt becomes a `system` message, `tool_use` blocks become `tool_calls`, and
//!   `tool_result` blocks become `tool` messages.
//! - [`ChunkTranslator`] turns the streamed chunks back into the [`StreamEvent`]s a
//!   [`MessageBuilder`](crate::anthropic::MessageBuilder) understands. Text streams as it
//!   arrives. Tool calls arrive as deltas keyed by index, which are gathered and emitted
//!   whole once the reply ends, so a call whose name or id comes late is still complete.
//!
//! Features specific to the Messages API (effort, prompt caching, server-side compaction and
//! fallbacks) are not sent.

use std::collections::VecDeque;

use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::anthropic::{
    ClientError, ContentBlock, Delta, MessageDeltaBody, MessagesRequest, Role, StopReason,
    StreamEvent, Usage,
};
use crate::secret::SecretString;
use crate::sse::SseDecoder;
use crate::usage::RateSnapshot;

/// Talks to an OpenAI-compatible chat-completions API.
#[derive(Debug, Clone)]
pub struct Client {
    http: reqwest::Client,
    base_url: String,
    /// Sent as a bearer token. Local servers such as Ollama need none.
    api_key: Option<SecretString>,
    /// Extra headers sent with every request.
    headers: Vec<(String, String)>,
}

impl Client {
    /// A client for the API at `base_url`, which includes the version path, such as
    /// `https://openrouter.ai/api/v1`.
    pub fn new(base_url: impl Into<String>, api_key: Option<SecretString>) -> Self {
        Client {
            http: reqwest::Client::new(),
            base_url: base_url.into().trim_end_matches('/').to_owned(),
            api_key: api_key.filter(|key| !key.is_empty()),
            headers: Vec::new(),
        }
    }

    /// Adds a header sent with every request.
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn secret(&self) -> Option<&SecretString> {
        self.api_key.as_ref()
    }

    /// Fetches `GET /models`, the list of models the API serves, as raw JSON.
    pub async fn models_json(&self) -> Result<String, ClientError> {
        let mut http = self.http.get(format!("{}/models", self.base_url));
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key.expose());
        }
        for (name, value) in &self.headers {
            http = http.header(name, value);
        }
        let response = http.send().await?;
        let status = response.status();
        let body = response.text().await?;
        if !status.is_success() {
            return Err(api_error_from_body(status, &body));
        }
        Ok(body)
    }

    /// Sends a streaming request. Returns once the response headers arrive.
    pub async fn stream(&self, request: &MessagesRequest<'_>) -> Result<ChatStream, ClientError> {
        let mut http = self
            .http
            .post(format!("{}/chat/completions", self.base_url))
            .json(&chat_request(request));
        if let Some(key) = &self.api_key {
            http = http.bearer_auth(key.expose());
        }
        for (name, value) in &self.headers {
            http = http.header(name, value);
        }
        let response = http.send().await?;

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

        Ok(ChatStream {
            rate: RateSnapshot::from_headers(response.headers()),
            response,
            decoder: SseDecoder::new(),
            translator: ChunkTranslator::new(),
            pending: VecDeque::new(),
            failed: None,
            done: false,
        })
    }
}

/// Builds the JSON body of a streaming `POST /chat/completions` request.
pub fn chat_request(request: &MessagesRequest<'_>) -> Value {
    let mut body = json!({
        "model": request.model,
        "messages": chat_messages(request.system, request.messages),
        "max_tokens": request.max_tokens,
        "stream": true,
        // Ask for token counts in a last chunk; providers that do not support it ignore it.
        "stream_options": { "include_usage": true },
    });
    if !request.tools.is_empty() {
        body["tools"] = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "function": {
                        "name": tool.name,
                        "description": tool.description,
                        "parameters": tool.input_schema,
                    },
                })
            })
            .collect();
    }
    body
}

/// Converts the conversation into chat messages.
///
/// Thinking blocks and other Messages-only blocks are dropped: they mean nothing to another
/// provider.
fn chat_messages(system: &str, messages: &[crate::anthropic::Message]) -> Vec<Value> {
    let mut out = Vec::with_capacity(messages.len() + 1);
    if !system.is_empty() {
        out.push(json!({ "role": "system", "content": system }));
    }
    for message in messages {
        let mut text = String::new();
        match message.role {
            Role::User => {
                // Tool results must come right after the assistant message that asked for
                // them, so they go before any text in the same message.
                for block in &message.content {
                    match block {
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => out.push(json!({
                            "role": "tool",
                            "tool_call_id": tool_use_id,
                            "content": content,
                        })),
                        ContentBlock::Text { text: more } => push_text(&mut text, more),
                        _ => {}
                    }
                }
                if !text.is_empty() {
                    out.push(json!({ "role": "user", "content": text }));
                }
            }
            Role::Assistant => {
                let mut tool_calls = Vec::new();
                for block in &message.content {
                    match block {
                        ContentBlock::Text { text: more } => push_text(&mut text, more),
                        ContentBlock::ToolUse { id, name, input } => tool_calls.push(json!({
                            "id": id,
                            "type": "function",
                            "function": { "name": name, "arguments": input.to_string() },
                        })),
                        _ => {}
                    }
                }
                if text.is_empty() && tool_calls.is_empty() {
                    continue; // e.g. a reply that was only thinking
                }
                let mut entry = json!({
                    "role": "assistant",
                    "content": if text.is_empty() { Value::Null } else { Value::String(text) },
                });
                if !tool_calls.is_empty() {
                    entry["tool_calls"] = Value::Array(tool_calls);
                }
                out.push(entry);
            }
        }
    }
    out
}

fn push_text(text: &mut String, more: &str) {
    if !text.is_empty() {
        text.push_str("\n\n");
    }
    text.push_str(more);
}

/// Turns an error response body into a [`ClientError::Api`].
///
/// The usual shape is `{"error": {"message": ..., "code": ...}}`. OpenRouter adds the
/// upstream provider's own message in `error.metadata.raw`, which often says more (for
/// example, which rate limit was hit), so it is appended.
fn api_error_from_body(status: reqwest::StatusCode, body: &str) -> ClientError {
    let fallback = || ClientError::Api {
        kind: format!("http_{}", status.as_u16()),
        message: body.to_owned(),
    };
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return fallback();
    };
    let Some(error) = value.get("error") else {
        return fallback();
    };
    let mut parsed = error_from_value(error);
    if let ClientError::Api { kind, .. } = &mut parsed
        && kind.is_empty()
    {
        *kind = format!("http_{}", status.as_u16());
    }
    parsed
}

/// Reads an `error` object, from a response body or a stream chunk.
fn error_from_value(error: &Value) -> ClientError {
    let kind = match &error["code"] {
        Value::String(code) => code.clone(),
        Value::Number(code) => format!("http_{code}"),
        _ => error["type"].as_str().unwrap_or_default().to_owned(),
    };
    let mut message = match &error["message"] {
        Value::String(message) => message.clone(),
        other => other.to_string(),
    };
    if let Some(raw) = error["metadata"]["raw"].as_str()
        && !raw.is_empty()
        && raw != message
    {
        message = format!("{message} ({raw})");
    }
    ClientError::Api { kind, message }
}

/// The events of one streamed reply, already translated into [`StreamEvent`]s.
pub struct ChatStream {
    /// Requests left, if the provider reported them with this reply.
    pub rate: Option<RateSnapshot>,
    response: reqwest::Response,
    decoder: SseDecoder,
    translator: ChunkTranslator,
    /// Events translated from a chunk but not yet returned.
    pending: VecDeque<StreamEvent>,
    /// An error to return once `pending` is drained.
    failed: Option<ClientError>,
    done: bool,
}

impl ChatStream {
    /// Waits for the next event. Returns `None` when the stream ends.
    pub async fn next(&mut self) -> Option<Result<StreamEvent, ClientError>> {
        loop {
            if let Some(event) = self.pending.pop_front() {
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
                        match self.translator.push_data(&sse.data) {
                            Ok(events) => self.pending.extend(events),
                            Err(err) => {
                                self.failed = Some(err);
                                self.done = true;
                                break;
                            }
                        }
                        if self.translator.is_finished() {
                            break;
                        }
                    }
                    if self.translator.is_finished() {
                        self.done = true;
                    }
                }
                Ok(None) => {
                    // The server closed the stream without `[DONE]`. Keep what arrived; a
                    // reply with no finish reason is reported by the agent as cut off.
                    self.pending.extend(self.translator.finish());
                    self.done = true;
                }
                Err(err) => {
                    self.done = true;
                    self.failed = Some(err.into());
                }
            }
        }
    }
}

/// One streamed chunk. Only the fields Girdle uses are modelled.
#[derive(Debug, Deserialize)]
struct Chunk {
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<ChunkUsage>,
    #[serde(default)]
    error: Option<Value>,
}

#[derive(Debug, Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Option<ChoiceDelta>,
    #[serde(default)]
    finish_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChoiceDelta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

#[derive(Debug, Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDelta>,
}

#[derive(Debug, Deserialize)]
struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    arguments: Option<String>,
}

#[derive(Debug, Deserialize)]
struct ChunkUsage {
    #[serde(default)]
    prompt_tokens: u64,
    #[serde(default)]
    completion_tokens: u64,
    #[serde(default)]
    prompt_tokens_details: Option<PromptTokensDetails>,
}

#[derive(Debug, Deserialize)]
struct PromptTokensDetails {
    #[serde(default)]
    cached_tokens: Option<u64>,
}

/// A tool call being streamed.
#[derive(Debug, Default)]
struct PendingCall {
    /// The `index` the provider gave the call, if any.
    index: Option<usize>,
    id: String,
    name: String,
    arguments: String,
}

/// Turns chat-completion chunks into [`StreamEvent`]s.
///
/// Feed each SSE event's `data` to [`push_data`](Self::push_data). The `[DONE]` marker ends
/// the reply; if the stream ends without one, call [`finish`](Self::finish).
#[derive(Debug, Default)]
pub struct ChunkTranslator {
    /// Whether the text block (always block 0) has been started.
    text_started: bool,
    calls: Vec<PendingCall>,
    finish_reason: Option<String>,
    usage: Option<Usage>,
    finished: bool,
}

impl ChunkTranslator {
    pub fn new() -> Self {
        Self::default()
    }

    /// True once the reply has ended and [`finish`](Self::finish) has run.
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Applies one SSE event's data and returns the events it produced.
    pub fn push_data(&mut self, data: &str) -> Result<Vec<StreamEvent>, ClientError> {
        if self.finished {
            return Ok(Vec::new());
        }
        if data.trim() == "[DONE]" {
            return Ok(self.finish());
        }
        let chunk: Chunk = serde_json::from_str(data)?;
        self.push(chunk)
    }

    fn push(&mut self, chunk: Chunk) -> Result<Vec<StreamEvent>, ClientError> {
        if let Some(error) = &chunk.error {
            self.finished = true;
            let err = error_from_value(error);
            let rate_limited = matches!(&err, ClientError::Api { kind, .. } if kind == "http_429");
            return Err(if rate_limited {
                crate::usage::rate_limited(err, None, &error.to_string())
            } else {
                err
            });
        }
        if let Some(usage) = chunk.usage {
            self.usage = Some(Usage {
                input_tokens: usage.prompt_tokens,
                output_tokens: usage.completion_tokens,
                cache_read_input_tokens: usage
                    .prompt_tokens_details
                    .and_then(|details| details.cached_tokens),
                cache_creation_input_tokens: None,
            });
        }

        let mut events = Vec::new();
        // Only one completion is asked for, so every choice is choice 0.
        for choice in chunk.choices {
            if let Some(delta) = choice.delta {
                if let Some(text) = delta.content.filter(|text| !text.is_empty()) {
                    if !self.text_started {
                        self.text_started = true;
                        events.push(StreamEvent::ContentBlockStart {
                            index: 0,
                            content_block: json!({ "type": "text", "text": "" }),
                        });
                    }
                    events.push(StreamEvent::ContentBlockDelta {
                        index: 0,
                        delta: Delta::TextDelta { text },
                    });
                }
                for call in delta.tool_calls.unwrap_or_default() {
                    self.apply_tool_delta(call);
                }
            }
            if let Some(reason) = choice.finish_reason {
                if reason == "error" {
                    self.finished = true;
                    return Err(ClientError::Api {
                        kind: "stream_error".to_owned(),
                        message: "the provider ended the reply with an error".to_owned(),
                    });
                }
                self.finish_reason = Some(reason);
            }
        }
        Ok(events)
    }

    /// Adds a tool-call delta to the call it belongs to, or starts a new call.
    ///
    /// Deltas are matched by `index`. A delta that carries a different `id` from the call at
    /// its index starts a new call, since some providers give every call index 0.
    fn apply_tool_delta(&mut self, delta: ToolCallDelta) {
        let existing = self
            .calls
            .iter()
            .rposition(|call| delta.index.is_none() || call.index == delta.index)
            .filter(|&at| {
                let call = &self.calls[at];
                match &delta.id {
                    Some(id) if !id.is_empty() => call.id.is_empty() || &call.id == id,
                    _ => true,
                }
            });
        let at = match existing {
            Some(at) => at,
            None => {
                self.calls.push(PendingCall {
                    index: delta.index,
                    ..PendingCall::default()
                });
                self.calls.len() - 1
            }
        };
        let call = &mut self.calls[at];
        if let Some(id) = delta.id.filter(|id| !id.is_empty())
            && call.id.is_empty()
        {
            call.id = id;
        }
        if let Some(function) = delta.function {
            if let Some(name) = function.name.filter(|name| !name.is_empty())
                && call.name.is_empty()
            {
                call.name = name;
            }
            if let Some(arguments) = function.arguments {
                call.arguments.push_str(&arguments);
            }
        }
    }

    /// Ends the reply: emits the gathered tool calls, then the stop reason and usage.
    /// Later calls return nothing.
    pub fn finish(&mut self) -> Vec<StreamEvent> {
        if self.finished {
            return Vec::new();
        }
        self.finished = true;

        let mut events = Vec::new();
        let first_block = usize::from(self.text_started);
        let calls = std::mem::take(&mut self.calls);
        let has_calls = !calls.is_empty();
        for (offset, call) in calls.into_iter().enumerate() {
            let index = first_block + offset;
            let id = if call.id.is_empty() {
                format!("call_{offset}")
            } else {
                call.id
            };
            events.push(StreamEvent::ContentBlockStart {
                index,
                content_block: json!({
                    "type": "tool_use",
                    "id": id,
                    "name": call.name,
                    "input": Map::new(),
                }),
            });
            // An empty argument string means a call with no arguments; the block keeps `{}`.
            if !call.arguments.trim().is_empty() {
                events.push(StreamEvent::ContentBlockDelta {
                    index,
                    delta: Delta::InputJsonDelta {
                        partial_json: call.arguments,
                    },
                });
            }
            events.push(StreamEvent::ContentBlockStop { index });
        }

        let stop_reason = match self.finish_reason.as_deref() {
            Some("length") => Some(StopReason::MaxTokens),
            Some("content_filter") => Some(StopReason::Refusal),
            // Some providers say `stop` even when the reply calls tools.
            _ if has_calls => Some(StopReason::ToolUse),
            // A stream that ended with no finish reason was cut off.
            None => None,
            Some(_) => Some(StopReason::EndTurn),
        };
        events.push(StreamEvent::MessageDelta {
            delta: MessageDeltaBody { stop_reason },
            usage: self.usage.take(),
        });
        events.push(StreamEvent::MessageStop);
        events
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::{AssembledMessage, Message, MessageBuilder, ToolDefinition};

    /// Runs SSE `data` payloads through a translator and a builder.
    fn assemble(datas: &[&str]) -> AssembledMessage {
        let mut translator = ChunkTranslator::new();
        let mut builder = MessageBuilder::new();
        for data in datas {
            for event in translator.push_data(data).unwrap() {
                builder.apply(&event);
            }
        }
        for event in translator.finish() {
            builder.apply(&event);
        }
        builder.finish()
    }

    #[test]
    fn streams_text_and_reads_usage() {
        let message = assemble(&[
            r#"{"choices":[{"index":0,"delta":{"role":"assistant","content":""}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"Hel"}}]}"#,
            r#"{"choices":[{"index":0,"delta":{"content":"lo"},"finish_reason":"stop"}]}"#,
            r#"{"choices":[],"usage":{"prompt_tokens":12,"completion_tokens":3,"prompt_tokens_details":{"cached_tokens":4}}}"#,
            "[DONE]",
        ]);
        assert_eq!(
            message.content,
            vec![ContentBlock::Text {
                text: "Hello".into()
            }]
        );
        assert_eq!(message.stop_reason, Some(StopReason::EndTurn));
        assert_eq!(message.usage.input_tokens, 12);
        assert_eq!(message.usage.output_tokens, 3);
        assert_eq!(message.usage.cache_read_input_tokens, Some(4));
    }

    #[test]
    fn text_streams_as_it_arrives() {
        let mut translator = ChunkTranslator::new();
        let events = translator
            .push_data(r#"{"choices":[{"delta":{"content":"Hi"}}]}"#)
            .unwrap();
        assert!(matches!(
            &events[..],
            [
                StreamEvent::ContentBlockStart { index: 0, .. },
                StreamEvent::ContentBlockDelta { index: 0, delta: Delta::TextDelta { text } },
            ] if text == "Hi"
        ));
    }

    #[test]
    fn accumulates_interleaved_tool_call_deltas_by_index() {
        let message = assemble(&[
            r#"{"choices":[{"delta":{"content":"Reading both."}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_a","type":"function","function":{"name":"read","arguments":""}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"id":"call_b","type":"function","function":{"name":"read","arguments":"{\"pa"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"path\":"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"a.txt\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":1,"function":{"arguments":"th\":\"b.txt\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}]}"#,
            "[DONE]",
        ]);
        assert_eq!(
            message.content,
            vec![
                ContentBlock::Text {
                    text: "Reading both.".into()
                },
                ContentBlock::ToolUse {
                    id: "call_a".into(),
                    name: "read".into(),
                    input: json!({ "path": "a.txt" }),
                },
                ContentBlock::ToolUse {
                    id: "call_b".into(),
                    name: "read".into(),
                    input: json!({ "path": "b.txt" }),
                },
            ]
        );
        assert_eq!(message.stop_reason, Some(StopReason::ToolUse));
        assert!(message.invalid_tool_inputs.is_empty());
    }

    #[test]
    fn calls_sharing_an_index_are_split_by_id() {
        let message = assemble(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"one","function":{"name":"read","arguments":"{\"path\":\"a\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"two","function":{"name":"bash","arguments":"{\"command\":\"ls\"}"}}]}}]}"#,
            r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#,
        ]);
        let names: Vec<_> = message
            .content
            .iter()
            .map(|block| match block {
                ContentBlock::ToolUse { id, name, .. } => format!("{id}:{name}"),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(names, vec!["one:read", "two:bash"]);
        // `stop` with tool calls still means the tools should run.
        assert_eq!(message.stop_reason, Some(StopReason::ToolUse));
    }

    #[test]
    fn missing_ids_and_empty_arguments_are_filled_in() {
        let message = assemble(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"nap","arguments":""}}]},"finish_reason":"tool_calls"}]}"#,
        ]);
        assert_eq!(
            message.content,
            vec![ContentBlock::ToolUse {
                id: "call_0".into(),
                name: "nap".into(),
                input: json!({}),
            }]
        );
    }

    #[test]
    fn truncated_arguments_are_reported_invalid() {
        let message = assemble(&[
            r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c","function":{"name":"bash","arguments":"{\"command\": \"ls"}}]},"finish_reason":"length"}]}"#,
        ]);
        assert_eq!(message.stop_reason, Some(StopReason::MaxTokens));
        assert_eq!(
            message.invalid_tool_inputs,
            vec![("c".into(), "{\"command\": \"ls".into())]
        );
    }

    #[test]
    fn stream_without_finish_reason_has_no_stop_reason() {
        let message = assemble(&[r#"{"choices":[{"delta":{"content":"par"}}]}"#]);
        assert_eq!(message.stop_reason, None);
    }

    #[test]
    fn error_chunks_become_api_errors() {
        let mut translator = ChunkTranslator::new();
        let err = translator
            .push_data(
                r#"{"error":{"code":429,"message":"Rate limited","metadata":{"raw":"slow down"}}}"#,
            )
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "API error (http_429): Rate limited (slow down)"
        );
    }

    #[test]
    fn error_bodies_are_parsed() {
        let err = api_error_from_body(
            reqwest::StatusCode::UNAUTHORIZED,
            r#"{"error":{"message":"No auth credentials found","code":401}}"#,
        );
        assert_eq!(
            err.to_string(),
            "API error (http_401): No auth credentials found"
        );
        let err = api_error_from_body(reqwest::StatusCode::BAD_GATEWAY, "upstream down");
        assert_eq!(err.to_string(), "API error (http_502): upstream down");
    }

    #[test]
    fn builds_chat_messages_from_the_conversation() {
        let history = vec![
            Message::user_text("list files"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: "hmm".into(),
                        signature: "s".into(),
                    },
                    ContentBlock::Text {
                        text: "Sure.".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "call_1".into(),
                        name: "bash".into(),
                        input: json!({ "command": "ls" }),
                    },
                ],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "call_1".into(),
                    content: "a.txt".into(),
                    is_error: false,
                }],
            },
        ];
        let tools = vec![ToolDefinition {
            name: "bash".into(),
            description: "Runs a command.".into(),
            input_schema: json!({ "type": "object" }),
            eager_input_streaming: true,
        }];
        let request = MessagesRequest {
            model: "some/model:free",
            max_tokens: 1000,
            system: "Be brief.",
            messages: &history,
            tools: &tools,
            output_config: crate::anthropic::OutputConfig { effort: "high" },
            cache_control: crate::anthropic::CacheControl::EPHEMERAL,
            fallbacks: "default",
            context_management: crate::anthropic::ContextManagement::compact_at(0),
            stream: true,
        };
        assert_eq!(
            chat_request(&request),
            json!({
                "model": "some/model:free",
                "max_tokens": 1000,
                "stream": true,
                "stream_options": { "include_usage": true },
                "messages": [
                    { "role": "system", "content": "Be brief." },
                    { "role": "user", "content": "list files" },
                    {
                        "role": "assistant",
                        "content": "Sure.",
                        "tool_calls": [{
                            "id": "call_1",
                            "type": "function",
                            "function": { "name": "bash", "arguments": "{\"command\":\"ls\"}" },
                        }],
                    },
                    { "role": "tool", "tool_call_id": "call_1", "content": "a.txt" },
                ],
                "tools": [{
                    "type": "function",
                    "function": {
                        "name": "bash",
                        "description": "Runs a command.",
                        "parameters": { "type": "object" },
                    },
                }],
            })
        );
    }
}
