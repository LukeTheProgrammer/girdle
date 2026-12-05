use std::process::Stdio;
use std::time::Duration;

use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

use super::{str_field, truncate};
use crate::tool::{Tool, ToolError, ToolOutput, schema_for};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// The most bytes of output returned to the model.
const MAX_BYTES: usize = 30_000;

/// Runs a shell command with `bash -c`.
pub struct Bash;

#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
struct BashInput {
    /// The command to run.
    command: String,
    /// Seconds to wait before killing the command. Defaults to 120.
    timeout_secs: Option<u64>,
}

#[async_trait]
impl Tool for Bash {
    fn name(&self) -> &str {
        "bash"
    }

    fn description(&self) -> &str {
        "Run a shell command with bash in the current working directory. Returns stdout, \
         stderr and the exit code. Commands are killed after timeout_secs (default 120)."
    }

    fn input_schema(&self) -> Schema {
        schema_for::<BashInput>()
    }

    fn needs_approval(&self) -> bool {
        true
    }

    fn summarize(&self, input: &Value) -> String {
        format!("$ {}", str_field(input, "command"))
    }

    async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
        let input: BashInput = serde_json::from_value(input)?;
        let timeout = Duration::from_secs(input.timeout_secs.unwrap_or(DEFAULT_TIMEOUT_SECS));

        let child = Command::new("bash")
            .arg("-c")
            .arg(&input.command)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // If the timeout below drops the future, the child is killed with it.
            .kill_on_drop(true)
            .spawn()
            .map_err(|err| ToolError::Failed(format!("cannot start bash: {err}")))?;

        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                ToolError::Failed(format!(
                    "command timed out after {}s and was killed",
                    timeout.as_secs()
                ))
            })?
            .map_err(|err| ToolError::Failed(format!("command failed: {err}")))?;

        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(&stderr);
        }
        let text = truncate(&text, MAX_BYTES);

        match output.status.code() {
            Some(0) => Ok(text),
            Some(code) => Err(ToolError::Failed(format!("{text}\n[exit code {code}]"))),
            None => Err(ToolError::Failed(format!("{text}\n[killed by a signal]"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn returns_stdout() {
        let output = Bash.run(json!({ "command": "echo hi" })).await.unwrap();
        assert_eq!(output, "hi\n");
    }

    #[tokio::test]
    async fn failure_includes_stderr_and_exit_code() {
        let err = Bash
            .run(json!({ "command": "echo oops >&2; exit 3" }))
            .await
            .unwrap_err();
        let ToolError::Failed(message) = err else {
            panic!("expected Failed")
        };
        assert!(message.contains("[stderr]\noops"));
        assert!(message.ends_with("[exit code 3]"));
    }

    #[tokio::test]
    async fn times_out() {
        let err = Bash
            .run(json!({ "command": "sleep 5", "timeout_secs": 1 }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));
    }
}
