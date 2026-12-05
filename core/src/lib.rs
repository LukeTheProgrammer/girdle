//! The engine behind Girdle: the model clients (Anthropic Messages and OpenAI-compatible chat
//! completions), the agent loop, the tool interface and
//! the built-in tools.
//!
//! The agent runs on its own tokio task and talks to a front end only through two channels:
//! the front end sends [`UserCommand`]s in, and the agent sends [`AgentEvent`]s out. Nothing is
//! shared between them, so the front end owns all display state and the agent owns the
//! conversation.

pub mod agent;
pub mod anthropic;
pub mod event;
pub mod openai;
pub mod provider;
pub mod session;
mod sse;
pub mod tool;
pub mod tools;
pub mod transcript;

pub use agent::{AgentConfig, AgentHandle, Conversation, spawn_agent};
pub use event::{AgentEvent, ToolCallId, UserCommand};
pub use provider::{Provider, ProviderError};
pub use tool::{Tool, ToolError, ToolOutput, schema_for};
