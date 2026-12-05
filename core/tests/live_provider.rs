//! A real round trip against the configured provider: the model must call a tool, get its
//! result, and answer with it.
//!
//! Ignored by default because it needs a network connection and an API key. Run it with the
//! key in the environment, for example:
//!
//! ```sh
//! export OPENROUTER_API_KEY=...
//! cargo test -p girdle-core --test live_provider -- --ignored --nocapture
//! ```
//!
//! `GIRDLE_MODEL` picks another model.

use async_trait::async_trait;
use girdle_core::{
    AgentConfig, AgentEvent, Conversation, Provider, Tool, ToolError, ToolOutput, UserCommand,
    schema_for, spawn_agent,
};
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;

/// A tool whose answer the model cannot guess, so a correct reply proves the result arrived.
struct SecretWord;

#[derive(Deserialize, JsonSchema)]
struct SecretWordInput {
    /// Whose secret word to look up.
    name: String,
}

#[async_trait]
impl Tool for SecretWord {
    fn name(&self) -> &str {
        "secret_word"
    }
    fn description(&self) -> &str {
        "Looks up a person's secret word."
    }
    fn input_schema(&self) -> Schema {
        schema_for::<SecretWordInput>()
    }
    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
        let input: SecretWordInput = serde_json::from_value(input)?;
        Ok(format!(
            "The secret word of {} is: marmalade-42",
            input.name
        ))
    }
}

#[tokio::test]
#[ignore = "needs network access and an API key"]
async fn model_calls_a_tool_and_uses_the_result() {
    let provider = Provider::from_env().expect("provider settings");
    let config = AgentConfig {
        system_prompt: "You are a test assistant. Use tools when they help.".into(),
        max_tokens: 4_000,
        ..AgentConfig::from_env(&provider).expect("model")
    };
    eprintln!("provider {} model {}", provider.label(), config.model);

    let mut agent = spawn_agent(
        provider,
        config,
        vec![Box::new(SecretWord)],
        Conversation::default(),
    );
    agent
        .commands
        .send(UserCommand::Submit(
            "What is Ada's secret word? Use the secret_word tool, then tell me the word.".into(),
        ))
        .await
        .unwrap();

    let mut text = String::new();
    let mut tool_ran = false;
    let end = loop {
        let event = tokio::time::timeout(std::time::Duration::from_secs(180), agent.events.recv())
            .await
            .expect("no event within 3 minutes")
            .expect("agent stopped");
        match event {
            AgentEvent::TextDelta(more) => text.push_str(&more),
            AgentEvent::ToolStart { name, input, .. } => eprintln!("tool call: {name} {input}"),
            AgentEvent::ToolEnd {
                output, is_error, ..
            } => {
                eprintln!("tool result (error: {is_error}): {output}");
                tool_ran = !is_error;
            }
            AgentEvent::TurnFinished => break Ok(()),
            AgentEvent::Error(message) => break Err(message),
            other => eprintln!("{other:?}"),
        }
    };
    eprintln!("reply: {text}");
    end.expect("turn failed");
    assert!(tool_ran, "the model did not call the tool");
    assert!(
        text.contains("marmalade-42"),
        "the reply did not use the tool result"
    );
}
