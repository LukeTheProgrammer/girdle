use std::path::PathBuf;
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use schemars::{JsonSchema, Schema};
use serde::Deserialize;
use serde_json::Value;
use tokio::process::Command;

use super::{str_field, truncate_middle};
use crate::tool::{Tool, ToolError, ToolOutput, schema_for};

const DEFAULT_TIMEOUT_SECS: u64 = 120;
/// The most bytes of output returned to the model. Longer output keeps its start and end,
/// and the full text is saved to a log file the model can read.
const MAX_BYTES: usize = 30_000;

/// Environment variables scrubbed from `bash` child processes so provider credentials
/// never leak into shell commands, build scripts, or test runs.
pub const SCRUBBED_ENV_VARS: &[&str] = &[
    "OPENROUTER_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENAI_API_KEY",
    "GROQ_API_KEY",
    "GEMINI_API_KEY",
    "CEREBRAS_API_KEY",
    "GIRDLE_API_KEY",
];

/// Runs a shell command with `bash -c`.
#[derive(Debug, Clone, Default)]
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
         stderr and the exit code. Commands are killed after timeout_secs (default 120), \
         together with any processes they started. Long output keeps its start and end, and \
         the full output is saved to a file you can read."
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

        let mut command = build_command(&input.command);

        let child = command
            .spawn()
            .map_err(|err| ToolError::Failed(format!("cannot start bash: {err}")))?;
        let mut group = ProcessGroup::new(child.id());

        let output = tokio::time::timeout(timeout, child.wait_with_output())
            .await
            .map_err(|_| {
                ToolError::Failed(format!(
                    "command timed out after {}s and was killed",
                    timeout.as_secs()
                ))
            })?
            .map_err(|err| ToolError::Failed(format!("command failed: {err}")))?;
        // It finished on its own: leave anything it started in the background running.
        group.disarm();

        let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.is_empty() {
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str("[stderr]\n");
            text.push_str(&stderr);
        }
        let text = shorten(text).await;

        match output.status.code() {
            Some(0) => Ok(text),
            Some(code) => Err(ToolError::Failed(format!("{text}\n[exit code {code}]"))),
            None => Err(ToolError::Failed(format!("{text}\n[killed by a signal]"))),
        }
    }
}

/// Builds the `bash -c` command with provider secret env vars scrubbed.
fn build_command(script: &str) -> Command {
    let mut command = Command::new("bash");
    command
        .arg("-c")
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        // If this future is dropped (timeout or cancel), bash itself is killed.
        .kill_on_drop(true);
    for var in SCRUBBED_ENV_VARS {
        command.env_remove(var);
    }
    // Start bash in a new process group, so everything it starts can be killed together.
    #[cfg(unix)]
    command.process_group(0);
    command
}

/// Cuts long output to its start and end, saving the full text to a log file first.
async fn shorten(text: String) -> String {
    if text.len() <= MAX_BYTES {
        return text;
    }
    let note = match save_log(&text).await {
        Some(path) => format!("; full output in {}", path.display()),
        None => String::new(),
    };
    truncate_middle(&text, MAX_BYTES, &note)
}

/// Writes `text` to a new file in the temp directory and returns its path.
async fn save_log(text: &str) -> Option<PathBuf> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let path = std::env::temp_dir().join(format!("girdle-bash-{}-{stamp}.log", std::process::id()));
    tokio::fs::write(&path, text).await.ok()?;
    Some(path)
}

/// Kills a command's whole process group when dropped, unless disarmed.
///
/// Killing only bash would leave behind any processes it started, such as `sleep 100 &`.
/// Those keep the output pipes open, and keep running after Girdle has given up on them.
struct ProcessGroup {
    /// The group's id, which is bash's process id because bash leads the group.
    id: Option<u32>,
}

impl ProcessGroup {
    fn new(id: Option<u32>) -> Self {
        ProcessGroup { id }
    }

    fn disarm(&mut self) {
        self.id = None;
    }
}

impl Drop for ProcessGroup {
    fn drop(&mut self) {
        #[cfg(unix)]
        if let Some(id) = self.id.and_then(|id| i32::try_from(id).ok()) {
            use nix::sys::signal::{Signal, killpg};
            use nix::unistd::Pid;
            // The group may already be gone, which is fine.
            let _ = killpg(Pid::from_raw(id), Signal::SIGKILL);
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

    #[tokio::test]
    async fn long_output_keeps_the_end_and_saves_a_log() {
        let output = Bash
            .run(json!({ "command": "seq 1 20000; echo THE END" }))
            .await
            .unwrap();
        assert!(output.starts_with("1\n2\n"));
        assert!(output.ends_with("THE END\n"));

        let path = output
            .split("full output in ")
            .nth(1)
            .and_then(|rest| rest.split(" ...]").next())
            .expect("log path in output");
        let log = std::fs::read_to_string(path).unwrap();
        assert!(log.contains("\n10000\n"));
        std::fs::remove_file(path).unwrap();
    }

    /// True once the process is gone (or is a zombie waiting to be reaped).
    #[cfg(target_os = "linux")]
    fn is_dead(pid: &str) -> bool {
        match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            Ok(stat) => stat
                .rsplit(')')
                .next()
                .is_some_and(|rest| rest.trim_start().starts_with('Z')),
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn timeout_kills_background_children_too() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let command = format!("sleep 30 & echo $! > {}; wait", pid_file.display());
        let err = Bash
            .run(json!({ "command": command, "timeout_secs": 1 }))
            .await
            .unwrap_err();
        assert!(err.to_string().contains("timed out"));

        let pid = std::fs::read_to_string(&pid_file).unwrap();
        let pid = pid.trim();
        for _ in 0..40 {
            if is_dead(pid) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("background sleep {pid} is still running");
    }

    #[test]
    fn scrubs_provider_api_key_env_vars() {
        let cmd = build_command("env");
        let removed: Vec<&str> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then(|| k.to_str()).flatten())
            .collect();
        for var in SCRUBBED_ENV_VARS {
            assert!(removed.contains(var), "{var} was not scrubbed");
        }
    }
}
