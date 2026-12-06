//! The request and response shapes of the Messages API that Girdle uses.
//!
//! Only the fields Girdle needs are modelled. Content blocks the code does not know about are
//! kept as raw JSON ([`ContentBlock::Other`]) so they can be sent back unchanged.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Who wrote a message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    User,
    Assistant,
}

/// One message in the conversation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Message {
    pub role: Role,
    pub content: Vec<ContentBlock>,
}

impl ContentBlock {
    /// True for a `compaction` block that holds a summary. A block whose `content` is
    /// `null` means no summary was written, and the API ignores it.
    pub fn is_compaction(&self) -> bool {
        matches!(self, ContentBlock::Other(value)
            if value["type"] == "compaction" && value["content"].is_string())
    }

    /// The call's `id`, `name` and `input` when the block is a `tool_use`.
    pub fn as_tool_use(&self) -> Option<(&String, &String, &Value)> {
        match self {
            ContentBlock::ToolUse { id, name, input } => Some((id, name, input)),
            _ => None,
        }
    }
}

impl Message {
    /// A user message holding plain text.
    pub fn user_text(text: impl Into<String>) -> Self {
        Message {
            role: Role::User,
            content: vec![ContentBlock::Text { text: text.into() }],
        }
    }
}

/// A piece of a message.
///
/// Assistant messages must be sent back exactly as they were received (thinking blocks
/// especially), so every block the API returns is kept, including kinds this enum does not
/// name, which land in [`ContentBlock::Other`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    Text {
        text: String,
    },
    Thinking {
        thinking: String,
        signature: String,
    },
    RedactedThinking {
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        tool_use_id: String,
        content: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
    /// Any other block, kept verbatim (including its `type` field).
    #[serde(untagged)]
    Other(Value),
}

/// Why the model stopped generating.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    ToolUse,
    MaxTokens,
    StopSequence,
    PauseTurn,
    Refusal,
    /// The API paused after writing a compaction summary.
    Compaction,
    #[serde(other)]
    Other,
}

/// A tool as the model sees it.
#[derive(Debug, Clone, Serialize)]
pub struct ToolDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
    /// Stream the tool's input as it is generated instead of after the API has buffered and
    /// validated it. The caller must then validate the input itself.
    pub eager_input_streaming: bool,
}

/// The body of a `POST /v1/messages` request.
///
/// It borrows everything it sends, so building a request never copies the conversation.
#[derive(Debug, Clone, Serialize)]
pub struct MessagesRequest<'a> {
    pub model: &'a str,
    pub max_tokens: u32,
    pub system: &'a str,
    pub messages: &'a [Message],
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    pub tools: &'a [ToolDefinition],
    pub output_config: OutputConfig<'a>,
    /// Caches the longest reusable prefix of the request automatically.
    pub cache_control: CacheControl,
    /// Lets the API retry a declined request on a fallback model it picks.
    pub fallbacks: &'static str,
    pub context_management: ContextManagement,
    pub stream: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct OutputConfig<'a> {
    /// How hard the model thinks: `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: &'a str,
}

/// Server-side context management. Girdle uses it only for compaction: once a request's
/// input passes a threshold, the API summarizes the earlier conversation into a
/// `compaction` block at the start of the reply, and ignores everything before that block
/// from then on.
#[derive(Debug, Clone, Serialize)]
pub struct ContextManagement {
    pub edits: Vec<ContextEdit>,
}

impl ContextManagement {
    /// Compact once a request's input reaches `input_tokens` (at least 50,000).
    pub fn compact_at(input_tokens: u32) -> Self {
        ContextManagement {
            edits: vec![ContextEdit {
                kind: "compact_20260112",
                trigger: Trigger {
                    kind: "input_tokens",
                    value: input_tokens.max(MIN_COMPACTION_TRIGGER),
                },
            }],
        }
    }
}

/// The smallest compaction threshold the API accepts.
pub const MIN_COMPACTION_TRIGGER: u32 = 50_000;

#[derive(Debug, Clone, Serialize)]
pub struct ContextEdit {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub trigger: Trigger,
}

#[derive(Debug, Clone, Serialize)]
pub struct Trigger {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub value: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct CacheControl {
    #[serde(rename = "type")]
    pub kind: &'static str,
}

impl CacheControl {
    pub const EPHEMERAL: CacheControl = CacheControl { kind: "ephemeral" };
}

/// Token counts the API reports.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub input_tokens: u64,
    #[serde(default)]
    pub output_tokens: u64,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn known_blocks_round_trip() {
        let block = ContentBlock::ToolUse {
            id: "toolu_1".into(),
            name: "read".into(),
            input: json!({ "path": "a.txt" }),
        };
        let value = serde_json::to_value(&block).unwrap();
        assert_eq!(
            value,
            json!({ "type": "tool_use", "id": "toolu_1", "name": "read", "input": { "path": "a.txt" } })
        );
        assert_eq!(
            serde_json::from_value::<ContentBlock>(value).unwrap(),
            block
        );
    }

    #[test]
    fn unknown_blocks_are_kept_verbatim() {
        let raw = json!({ "type": "fallback", "from": { "model": "a" }, "to": { "model": "b" } });
        let block: ContentBlock = serde_json::from_value(raw.clone()).unwrap();
        assert_eq!(block, ContentBlock::Other(raw.clone()));
        assert_eq!(serde_json::to_value(&block).unwrap(), raw);
    }

    #[test]
    fn tool_result_omits_is_error_when_false() {
        let block = ContentBlock::ToolResult {
            tool_use_id: "toolu_1".into(),
            content: "ok".into(),
            is_error: false,
        };
        assert_eq!(
            serde_json::to_value(&block).unwrap(),
            json!({ "type": "tool_result", "tool_use_id": "toolu_1", "content": "ok" })
        );
    }

    #[test]
    fn unknown_stop_reasons_parse() {
        let reason: StopReason = serde_json::from_value(json!("something_new")).unwrap();
        assert_eq!(reason, StopReason::Other);
    }
}
