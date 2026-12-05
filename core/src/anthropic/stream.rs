//! The events of a streamed Messages reply, and the builder that turns them into a message.

use serde::Deserialize;
use serde_json::Value;

use super::types::{ContentBlock, StopReason, Usage};

/// One event of a streamed reply, parsed from an SSE event's `data`.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum StreamEvent {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        index: usize,
        content_block: Value,
    },
    ContentBlockDelta {
        index: usize,
        delta: Delta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageDelta {
        delta: MessageDeltaBody,
        #[serde(default)]
        usage: Option<Usage>,
    },
    MessageStop,
    Ping,
    Error {
        error: ApiErrorBody,
    },
    /// An event type added to the API after this code was written.
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageStart {
    #[serde(default)]
    pub usage: Usage,
}

/// An incremental change to one content block.
#[derive(Debug, Clone, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    TextDelta {
        text: String,
    },
    ThinkingDelta {
        thinking: String,
    },
    SignatureDelta {
        signature: String,
    },
    InputJsonDelta {
        partial_json: String,
    },
    /// The summary of a `compaction` block, sent whole in one delta.
    CompactionDelta {
        #[serde(default)]
        content: Option<String>,
    },
    #[serde(other)]
    Unknown,
}

#[derive(Debug, Clone, Deserialize)]
pub struct MessageDeltaBody {
    pub stop_reason: Option<StopReason>,
}

/// The `error` object of an API error, in a response body or a stream event.
#[derive(Debug, Clone, Deserialize)]
pub struct ApiErrorBody {
    #[serde(rename = "type")]
    pub kind: String,
    pub message: String,
}

/// The finished assistant message.
#[derive(Debug, Clone, PartialEq)]
pub struct AssembledMessage {
    pub content: Vec<ContentBlock>,
    pub stop_reason: Option<StopReason>,
    pub usage: Usage,
    /// Tool calls whose streamed input was not valid JSON, by tool-use id, with the raw text.
    /// Their `input` in `content` is replaced with `{}`; they must not be run.
    pub invalid_tool_inputs: Vec<(String, String)>,
}

/// A content block being streamed.
struct PartialBlock {
    block: ContentBlock,
    /// For a tool-use block: the input JSON received so far.
    input_json: String,
}

/// Applies [`StreamEvent`]s in order to rebuild the assistant message.
#[derive(Default)]
pub struct MessageBuilder {
    blocks: Vec<PartialBlock>,
    stop_reason: Option<StopReason>,
    usage: Usage,
}

impl MessageBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Applies one event. Errors in the stream are reported by the caller, not here.
    pub fn apply(&mut self, event: &StreamEvent) {
        match event {
            StreamEvent::MessageStart { message } => self.usage = message.usage.clone(),
            StreamEvent::ContentBlockStart {
                index,
                content_block,
            } => {
                let block = serde_json::from_value(content_block.clone())
                    .unwrap_or_else(|_| ContentBlock::Other(content_block.clone()));
                // Blocks arrive in index order; keep the vector in step with the indices.
                debug_assert_eq!(*index, self.blocks.len());
                self.blocks.push(PartialBlock {
                    block,
                    input_json: String::new(),
                });
            }
            StreamEvent::ContentBlockDelta { index, delta } => {
                if let Some(partial) = self.blocks.get_mut(*index) {
                    apply_delta(partial, delta);
                }
            }
            StreamEvent::MessageDelta { delta, usage } => {
                if delta.stop_reason.is_some() {
                    self.stop_reason = delta.stop_reason;
                }
                if let Some(usage) = usage {
                    self.usage.output_tokens = usage.output_tokens;
                    // Anthropic reports input tokens at the start; other providers only at the end.
                    if usage.input_tokens > 0 {
                        self.usage.input_tokens = usage.input_tokens;
                    }
                    if usage.cache_read_input_tokens.is_some() {
                        self.usage.cache_read_input_tokens = usage.cache_read_input_tokens;
                    }
                }
            }
            StreamEvent::ContentBlockStop { .. }
            | StreamEvent::MessageStop
            | StreamEvent::Ping
            | StreamEvent::Error { .. }
            | StreamEvent::Unknown => {}
        }
    }

    /// Finishes the message, parsing each tool call's streamed input.
    pub fn finish(self) -> AssembledMessage {
        let mut invalid_tool_inputs = Vec::new();
        let content = self
            .blocks
            .into_iter()
            .map(|partial| match partial.block {
                ContentBlock::ToolUse { id, name, .. } if !partial.input_json.is_empty() => {
                    match serde_json::from_str::<Value>(&partial.input_json) {
                        Ok(parsed) if parsed.is_object() => ContentBlock::ToolUse {
                            id,
                            name,
                            input: parsed,
                        },
                        _ => {
                            invalid_tool_inputs.push((id.clone(), partial.input_json));
                            ContentBlock::ToolUse {
                                id,
                                name,
                                input: Value::Object(Default::default()),
                            }
                        }
                    }
                }
                block => block,
            })
            .collect();

        AssembledMessage {
            content,
            stop_reason: self.stop_reason,
            usage: self.usage,
            invalid_tool_inputs,
        }
    }
}

fn apply_delta(partial: &mut PartialBlock, delta: &Delta) {
    match (&mut partial.block, delta) {
        (ContentBlock::Text { text }, Delta::TextDelta { text: more }) => text.push_str(more),
        (ContentBlock::Thinking { thinking, .. }, Delta::ThinkingDelta { thinking: more }) => {
            thinking.push_str(more)
        }
        (ContentBlock::Thinking { signature, .. }, Delta::SignatureDelta { signature: more }) => {
            signature.push_str(more)
        }
        (ContentBlock::ToolUse { .. }, Delta::InputJsonDelta { partial_json }) => {
            partial.input_json.push_str(partial_json)
        }
        (
            ContentBlock::Other(block),
            Delta::CompactionDelta {
                content: Some(more),
            },
        ) if block["type"] == "compaction" => {
            let summary = match block["content"].as_str() {
                Some(so_far) => format!("{so_far}{more}"),
                None => more.clone(),
            };
            block["content"] = Value::String(summary);
        }
        // A delta for a block kind this code does not track: the block keeps its start value.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn events(lines: &[Value]) -> Vec<StreamEvent> {
        lines
            .iter()
            .map(|line| serde_json::from_value(line.clone()).unwrap())
            .collect()
    }

    fn build(lines: &[Value]) -> AssembledMessage {
        let mut builder = MessageBuilder::new();
        for event in events(lines) {
            builder.apply(&event);
        }
        builder.finish()
    }

    #[test]
    fn assembles_thinking_text_and_tool_use() {
        let message = build(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 10, "output_tokens": 1}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": "", "signature": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "thinking_delta", "thinking": "hmm"}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Hi "}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "there"}}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "read", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"path\": "}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "\"a.txt\"}"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}, "usage": {"output_tokens": 42}}),
            json!({"type": "message_stop"}),
        ]);

        assert_eq!(
            message.content,
            vec![
                ContentBlock::Thinking {
                    thinking: "hmm".into(),
                    signature: "sig".into()
                },
                ContentBlock::Text {
                    text: "Hi there".into()
                },
                ContentBlock::ToolUse {
                    id: "toolu_1".into(),
                    name: "read".into(),
                    input: json!({ "path": "a.txt" }),
                },
            ]
        );
        assert_eq!(message.stop_reason, Some(StopReason::ToolUse));
        assert_eq!(message.usage.input_tokens, 10);
        assert_eq!(message.usage.output_tokens, 42);
        assert!(message.invalid_tool_inputs.is_empty());
    }

    #[test]
    fn invalid_tool_input_is_reported_not_run() {
        let message = build(&[
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "bash", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": "{\"command\": \"ls"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "max_tokens"}}),
        ]);
        assert_eq!(
            message.invalid_tool_inputs,
            vec![("toolu_1".into(), "{\"command\": \"ls".into())]
        );
        assert!(matches!(
            &message.content[0],
            ContentBlock::ToolUse { input, .. } if input == &json!({})
        ));
    }

    #[test]
    fn compaction_summary_is_filled_in_from_its_delta() {
        let message = build(&[
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "compaction", "content": null}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "compaction_delta", "content": "Summary: fixed the build."}}),
            json!({"type": "content_block_stop", "index": 0}),
        ]);
        assert_eq!(
            message.content,
            vec![ContentBlock::Other(
                json!({"type": "compaction", "content": "Summary: fixed the build."})
            )]
        );
        assert!(message.content[0].is_compaction());
    }

    #[test]
    fn unknown_events_and_blocks_are_tolerated() {
        let message = build(&[
            json!({"type": "brand_new_event"}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "mystery", "x": 1}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "mystery_delta"}}),
        ]);
        assert_eq!(
            message.content,
            vec![ContentBlock::Other(json!({"type": "mystery", "x": 1}))]
        );
    }
}
