//! The engine behind Girdle: event types, the tool interface and the agent task.
//!
//! The agent runs on its own tokio task and talks to a front end only through two channels:
//! the front end sends [`UserCommand`]s in, and the agent sends [`AgentEvent`]s out. Nothing is
//! shared between them, so the front end owns all display state and the agent owns the
//! conversation.

pub mod agent;
pub mod event;
pub mod tool;

pub use agent::{AgentHandle, spawn_agent};
pub use event::{AgentEvent, ToolCallId, UserCommand};
pub use tool::{Tool, ToolError, ToolOutput, schema_for};
