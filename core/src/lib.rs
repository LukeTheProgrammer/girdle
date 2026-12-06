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
pub mod credentials;
pub mod event;
pub mod oauth;
pub mod openai;
pub mod provider;
pub mod sandbox;
pub mod secret;
pub mod session;
pub mod settings;
mod sse;
pub mod tool;
pub mod tools;
pub mod transcript;
pub mod usage;

pub use agent::{AgentConfig, AgentHandle, Conversation, Mode, spawn_agent};
pub use credentials::{CredentialStore, SavedTo, SecretSource, StoreError};
pub use event::{AgentEvent, ToolCallId, UserCommand};
pub use provider::{Provider, ProviderError, ResolvedProvider};
pub use secret::SecretString;
pub use settings::{Settings, SettingsFile};
pub use tool::{Tool, ToolError, ToolOutput, schema_for};
