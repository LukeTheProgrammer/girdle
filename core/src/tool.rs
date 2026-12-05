//! The interface every tool the model can call implements.

use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde_json::Value;

/// What a successful tool call returns to the model.
pub type ToolOutput = String;

/// Why a tool call failed. The message is sent back to the model as an error result,
/// so it should say what went wrong in words the model can act on.
#[derive(Debug, thiserror::Error)]
pub enum ToolError {
    /// The input did not match the tool's schema.
    #[error("invalid input: {0}")]
    InvalidInput(String),

    /// The tool ran and failed.
    #[error("{0}")]
    Failed(String),
}

impl From<serde_json::Error> for ToolError {
    fn from(err: serde_json::Error) -> Self {
        ToolError::InvalidInput(err.to_string())
    }
}

/// A capability the model can call, such as reading a file or running a command.
///
/// Tools are stored as `Box<dyn Tool>`, which is why this uses `#[async_trait]`: a plain
/// `async fn` in a trait cannot be called through `dyn` yet.
///
/// A tool usually describes its input as a struct that derives `Deserialize` and
/// `JsonSchema`, returns [`schema_for`] of that struct from [`Tool::input_schema`], and
/// parses the input in [`Tool::run`] with `serde_json::from_value`.
#[async_trait]
pub trait Tool: Send + Sync {
    /// The name the model calls the tool by, such as `"read"`.
    fn name(&self) -> &str;

    /// Tells the model what the tool does and when to use it.
    fn description(&self) -> &str;

    /// The JSON Schema of the tool's input, sent to the model with the tool's definition.
    fn input_schema(&self) -> Schema;

    /// Whether the user must approve each call before it runs.
    fn needs_approval(&self) -> bool {
        false
    }

    /// Secret values this tool hands to the commands it runs, so the agent can hide them
    /// from tool output and errors.
    fn secrets(&self) -> Vec<crate::secret::SecretString> {
        Vec::new()
    }

    /// Whether a specific call with `input` requires user approval before running.
    fn needs_approval_for(&self, input: &Value) -> bool {
        let _ = input;
        self.needs_approval()
    }

    /// A one-line description of what a call with this input will do, shown when asking the
    /// user for approval and in the activity log.
    fn summarize(&self, input: &Value) -> String {
        format!("{} {input}", self.name())
    }

    /// Runs the tool with the input the model gave.
    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError>;
}

/// Generates the JSON Schema for a tool's input type.
pub fn schema_for<T: JsonSchema>() -> Schema {
    schemars::schema_for!(T)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde::Deserialize;
    use serde_json::json;

    /// Input for [`Echo`].
    #[derive(Deserialize, JsonSchema)]
    struct EchoInput {
        /// The text to send back.
        text: String,
    }

    /// A tool that returns its input, to check the trait is usable.
    struct Echo;

    #[async_trait]
    impl Tool for Echo {
        fn name(&self) -> &str {
            "echo"
        }

        fn description(&self) -> &str {
            "Returns the text it is given."
        }

        fn input_schema(&self) -> Schema {
            schema_for::<EchoInput>()
        }

        async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
            let input: EchoInput = serde_json::from_value(input)?;
            Ok(input.text)
        }
    }

    #[tokio::test]
    async fn tool_runs_through_a_trait_object() {
        let tool: Box<dyn Tool> = Box::new(Echo);
        let output = tool.run(json!({ "text": "hi" })).await.unwrap();
        assert_eq!(output, "hi");
        assert!(!tool.needs_approval());
    }

    #[tokio::test]
    async fn bad_input_is_an_invalid_input_error() {
        let err = Echo.run(json!({ "wrong": 1 })).await.unwrap_err();
        assert!(matches!(err, ToolError::InvalidInput(_)));
    }

    #[test]
    fn schema_describes_the_input() {
        let schema = Echo.input_schema().to_value();
        assert_eq!(schema["type"], "object");
        assert_eq!(schema["properties"]["text"]["type"], "string");
        assert_eq!(schema["required"], json!(["text"]));
    }
}
