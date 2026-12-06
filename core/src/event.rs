//! Messages that cross the channel between the agent task and a front end.

use serde_json::Value;

use crate::agent::Mode;
use crate::provider::Provider;
use crate::usage::UsageReport;

/// Identifies one tool call within a session, so a front end can match a
/// [`AgentEvent::ToolEnd`] or an approval to the [`AgentEvent::ToolStart`] it belongs to.
///
/// For now this is the `tool_use` id the model gives the call.
pub type ToolCallId = String;

/// Something the agent reports to the front end.
#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    /// A chunk of the assistant's reply text, in the order it streamed.
    TextDelta(String),

    /// The agent is about to run a tool.
    ToolStart {
        id: ToolCallId,
        name: String,
        input: Value,
        /// A one-line, human-readable description of the call, such as `$ cargo test`.
        summary: String,
    },

    /// A tool finished. `is_error` is true when the tool failed or the call was denied;
    /// `output` then holds the message the model will see.
    ToolEnd {
        id: ToolCallId,
        output: String,
        is_error: bool,
    },

    /// The agent wants to run a tool that needs the user's permission, and waits until the
    /// front end answers with [`UserCommand::Approve`] or [`UserCommand::Deny`].
    ApprovalNeeded {
        id: ToolCallId,
        name: String,
        /// A short, human-readable description of what the call will do.
        summary: String,
    },

    /// The agent finished its turn and is waiting for the next user message.
    TurnFinished,

    /// The user cancelled the turn. Any partial reply was dropped and any running tool was
    /// stopped.
    TurnCancelled,

    /// The API summarized the earlier conversation to keep it within the context window.
    Compacted,

    /// The tool-step mode was switched, confirming the change for the next turn.
    ModeChanged(Mode),

    /// What a request taught about the platform's rate limits, for the front end to record
    /// and show.
    Usage(UsageReport),

    /// Something the user should know that did not stop the turn, such as a failure to save
    /// the session.
    Warning(String),

    /// Something went wrong that ended the turn early, such as a failed API request.
    Error(String),
}

/// Something the front end asks the agent to do.
#[derive(Debug, Clone)]
pub enum UserCommand {
    /// The user sent a message.
    Submit(String),
    /// The user allowed the tool call with this id.
    Approve(ToolCallId),
    /// The user refused the tool call with this id.
    Deny(ToolCallId),
    /// Stop the current turn: drop the reply being streamed, or stop the running tool.
    Cancel,
    /// Installs or replaces the active model provider (and optionally model / max_tokens).
    SetProvider {
        provider: Box<Provider>,
        model: Option<String>,
        max_tokens: Option<u32>,
    },
    /// Changes the model without replacing the provider.
    SetModel { model: String },
    /// Switches how tool steps run (back to the model between calls, or chained with `@n`).
    SetMode { mode: Mode },
    /// Clears the active model provider (used by `/logout`).
    ClearProvider,
    /// Stop the agent task.
    Shutdown,
}
