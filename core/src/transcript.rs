//! A readable view of a conversation, for showing a resumed session.

use std::collections::HashMap;

use crate::anthropic::{ContentBlock, Message, Role};
use crate::tool::Tool;

/// One thing to show, in conversation order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TranscriptEntry {
    User(String),
    Assistant(String),
    Tool {
        summary: String,
        output: String,
        is_error: bool,
    },
    /// The earlier conversation was summarized here to save context.
    Compacted,
}

/// Turns stored messages into entries. Tool calls are paired with their results and
/// described with the tool's own summary, as they were when they ran.
pub fn transcript(messages: &[Message], tools: &[Box<dyn Tool>]) -> Vec<TranscriptEntry> {
    let results: HashMap<&str, (&str, bool)> = messages
        .iter()
        .flat_map(|message| &message.content)
        .filter_map(|block| match block {
            ContentBlock::ToolResult {
                tool_use_id,
                content,
                is_error,
            } => Some((tool_use_id.as_str(), (content.as_str(), *is_error))),
            _ => None,
        })
        .collect();

    let mut entries = Vec::new();
    for message in messages {
        for block in &message.content {
            match (message.role, block) {
                (Role::User, ContentBlock::Text { text }) => {
                    entries.push(TranscriptEntry::User(text.clone()));
                }
                (Role::Assistant, ContentBlock::Text { text }) if !text.trim().is_empty() => {
                    entries.push(TranscriptEntry::Assistant(text.trim().to_owned()));
                }
                (Role::Assistant, ContentBlock::ToolUse { id, name, input }) => {
                    let summary = tools
                        .iter()
                        .find(|tool| tool.name() == name)
                        .map_or_else(|| name.clone(), |tool| tool.summarize(input));
                    let (output, is_error) = results
                        .get(id.as_str())
                        .copied()
                        .unwrap_or(("(no result)", true));
                    entries.push(TranscriptEntry::Tool {
                        summary,
                        output: output.to_owned(),
                        is_error,
                    });
                }
                (_, block) if block.is_compaction() => entries.push(TranscriptEntry::Compacted),
                _ => {}
            }
        }
    }
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tools::default_tools;
    use serde_json::json;

    #[test]
    fn pairs_tool_calls_with_results() {
        let messages = vec![
            Message::user_text("list files"),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Thinking {
                        thinking: String::new(),
                        signature: "sig".into(),
                    },
                    ContentBlock::Text {
                        text: "Sure.".into(),
                    },
                    ContentBlock::ToolUse {
                        id: "t1".into(),
                        name: "bash".into(),
                        input: json!({ "command": "ls" }),
                    },
                ],
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::ToolResult {
                    tool_use_id: "t1".into(),
                    content: "a.txt".into(),
                    is_error: false,
                }],
            },
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Other(json!({ "type": "compaction", "content": "summary" })),
                    ContentBlock::Text {
                        text: "There is one file.".into(),
                    },
                ],
            },
        ];

        assert_eq!(
            transcript(&messages, &default_tools()),
            vec![
                TranscriptEntry::User("list files".into()),
                TranscriptEntry::Assistant("Sure.".into()),
                TranscriptEntry::Tool {
                    summary: "$ ls".into(),
                    output: "a.txt".into(),
                    is_error: false,
                },
                TranscriptEntry::Compacted,
                TranscriptEntry::Assistant("There is one file.".into()),
            ]
        );
    }
}
