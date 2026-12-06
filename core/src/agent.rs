//! The agent loop and the handle a front end uses to talk to it.
//!
//! One user message starts a turn. In a turn the agent streams a reply from the model, runs
//! the tools it asked for (after the user approves the ones that need it), sends the results
//! back, and repeats until the model ends its turn.

use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::anthropic::{
    AssembledMessage, CacheControl, ClientError, ContentBlock, ContextManagement, Delta, Message,
    MessageBuilder, MessagesRequest, OutputConfig, Role, StopReason, StreamEvent, ToolDefinition,
};
use crate::event::{AgentEvent, ToolCallId, UserCommand};
use crate::provider::Provider;
use crate::secret::{SecretString, redact_secrets};
use crate::session::Session;
use crate::tool::Tool;
use crate::tools::SCRUBBED_ENV_VARS;
use crate::usage::UsageReport;

/// How many messages each channel buffers before the sender waits.
const CHANNEL_CAPACITY: usize = 64;

/// Settings for the model requests.
#[derive(Debug, Clone)]
pub struct AgentConfig {
    pub model: String,
    /// `low`, `medium`, `high`, `xhigh` or `max`.
    pub effort: String,
    pub max_tokens: u32,
    pub system_prompt: String,
    /// Input size, in tokens, at which the API summarizes the earlier conversation.
    pub compact_at: u32,
}

impl AgentConfig {
    /// The defaults for `provider`, overridden by `GIRDLE_MODEL`, `GIRDLE_EFFORT`,
    /// `GIRDLE_MAX_TOKENS` and `GIRDLE_COMPACT_AT` when set.
    ///
    /// Fails when `GIRDLE_MODEL` is not set and the provider has no default model.
    pub fn from_env(provider: &Provider) -> Result<Self, String> {
        Self::from_optional_provider(Some(provider))
    }

    /// The defaults for an optional `provider`, overridden by `GIRDLE_MODEL`,
    /// `GIRDLE_EFFORT`, `GIRDLE_MAX_TOKENS` and `GIRDLE_COMPACT_AT` when set.
    pub fn from_optional_provider(provider: Option<&Provider>) -> Result<Self, String> {
        Self::from_vars(provider, |name| std::env::var(name).ok())
    }

    /// Like [`AgentConfig::from_optional_provider`], reading the settings through `var`
    /// (for example [`Settings::var`](crate::settings::Settings::var)).
    pub fn from_vars(
        provider: Option<&Provider>,
        var: impl Fn(&str) -> Option<String>,
    ) -> Result<Self, String> {
        let var = |name: &str| var(name).filter(|value| !value.is_empty());
        let mut config = AgentConfig {
            max_tokens: provider.map_or(32_000, Provider::default_max_tokens),
            ..AgentConfig::default()
        };
        config.model = match var("GIRDLE_MODEL") {
            Some(model) => model,
            None => match provider {
                Some(provider) => provider
                    .default_model()
                    .ok_or_else(|| {
                        format!(
                            "set GIRDLE_MODEL to choose a model for the {} provider",
                            provider.label()
                        )
                    })?
                    .to_owned(),
                None => crate::provider::OPENROUTER_DEFAULT_MODEL.to_owned(),
            },
        };
        if let Some(effort) = var("GIRDLE_EFFORT") {
            config.effort = effort;
        }
        if let Some(tokens) = var("GIRDLE_MAX_TOKENS").and_then(|value| value.parse().ok()) {
            config.max_tokens = tokens;
        }
        if let Some(tokens) = var("GIRDLE_COMPACT_AT").and_then(|value| value.parse().ok()) {
            config.compact_at = tokens;
        }
        Ok(config)
    }
}

impl Default for AgentConfig {
    fn default() -> Self {
        AgentConfig {
            model: crate::provider::ANTHROPIC_DEFAULT_MODEL.to_owned(),
            effort: "high".to_owned(),
            max_tokens: 64_000,
            system_prompt: default_system_prompt(),
            compact_at: 150_000,
        }
    }
}

/// The plan-mode addition to the system prompt: it asks the model to chain its steps and
/// tells it how, matching what `run_tools` does with `@n` placeholders.
fn plan_mode_directive() -> &'static str {
    "\n\nPlan mode is on. For a task with two or more dependent steps, first write the whole \
     plan as a numbered list, then make one tool call per step, in order, without asking \
     between steps. In a later step's input, write @n where step n's output belongs (n starts \
     at 1); the harness substitutes the earlier output for you. If a step fails, the rest of \
     the chain is stopped and the failure is returned to you, so only chain steps that stay \
     safe when aborted."
}

fn default_system_prompt() -> String {
    let cwd = std::env::current_dir()
        .map(|dir| dir.display().to_string())
        .unwrap_or_else(|_| "unknown".to_owned());
    format!(
        "You are Girdle, a coding agent running in a terminal. You help the user with software \
         tasks in the working directory {cwd}.\n\
         Use the tools to read files, change them and run commands. Read a file before you \
         edit it, and prefer edit to write for changing part of a file. Keep replies short: \
         the user reads them in a terminal."
    )
}

/// The front end's side of a running agent.
pub struct AgentHandle {
    /// Send commands to the agent.
    pub commands: mpsc::Sender<UserCommand>,
    /// Receive events from the agent.
    pub events: mpsc::Receiver<AgentEvent>,
    /// The agent task. It ends after [`UserCommand::Shutdown`] or when `commands` is dropped.
    pub task: JoinHandle<()>,
}

/// How a turn runs its tool steps:
/// - `react`: the default. After each step the agent stops and returns to the model, which
///   decides the next step from what it saw.
/// - `plan`: the model lays the whole plan out in one reply with as many `tool_use` calls
///   as it wants, and the harness chains them: `@n` in step n+1's input is replaced by step
///   n's output before it runs.
///
/// The front end shows and changes the mode; the agent stores it.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Steps always return to the model between calls.
    #[default]
    React,
    /// Steps reference earlier outputs with `@n` and are run back-to-back.
    Plan,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Mode::React => "react",
            Mode::Plan => "plan",
        }
    }
}

impl std::str::FromStr for Mode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "react" => Ok(Mode::React),
            "plan" => Ok(Mode::Plan),
            other => Err(format!(
                "unknown mode {other:?} (use /mode plan or /mode react)"
            )),
        }
    }
}

/// The conversation an agent starts with, and where to save it.
#[derive(Debug, Default)]
pub struct Conversation {
    /// Messages from earlier, when resuming a session.
    pub history: Vec<Message>,
    /// Where new messages are saved. `None` keeps the conversation in memory only.
    pub session: Option<Session>,
}

/// Starts the agent on its own tokio task and returns the channels to talk to it.
///
/// Must be called from inside a tokio runtime.
pub fn spawn_agent(
    client: impl Into<Option<Provider>>,
    config: AgentConfig,
    tools: Vec<Box<dyn Tool>>,
    conversation: Conversation,
) -> AgentHandle {
    let (command_tx, command_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let client = client.into();
    let mut known_secrets = Vec::new();
    if let Some(secret) = client.as_ref().and_then(Provider::secret) {
        push_unique_secret(&mut known_secrets, secret);
    }
    for tool in &tools {
        for secret in tool.secrets() {
            push_unique_secret(&mut known_secrets, &secret);
        }
    }
    for var in SCRUBBED_ENV_VARS {
        if let Ok(val) = std::env::var(var)
            && !val.trim().is_empty()
        {
            push_unique_secret(&mut known_secrets, &SecretString::new(val));
        }
    }
    let agent = Agent {
        client,
        known_secrets,
        config,
        mode: match std::env::var("GIRDLE_PLAN_MODE") {
            Ok(value) if value.eq_ignore_ascii_case("on") => Mode::Plan,
            _ => Mode::React,
        },
        tool_definitions: tools
            .iter()
            .map(|tool| tool_definition(tool.as_ref()))
            .collect(),
        tools,
        history: conversation.history,
        session: conversation.session,
        commands: command_rx,
        events: event_tx,
    };
    let task = tokio::spawn(agent.run());

    AgentHandle {
        commands: command_tx,
        events: event_rx,
        task,
    }
}

fn push_unique_secret(secrets: &mut Vec<SecretString>, secret: &SecretString) {
    if !secret.is_empty() && !secrets.contains(secret) {
        secrets.push(secret.clone());
    }
}

/// Why a turn stopped early.
enum TurnError {
    /// The front end asked the agent to stop.
    Shutdown,
    /// The front end dropped its end of a channel, so nobody is listening.
    Disconnected,
    /// The user cancelled the turn.
    Cancelled,
    /// Something went wrong that the user should hear about.
    Failed(String),
}

impl From<ClientError> for TurnError {
    fn from(err: ClientError) -> Self {
        TurnError::Failed(err.to_string())
    }
}

struct Agent {
    client: Option<Provider>,
    known_secrets: Vec<SecretString>,
    config: AgentConfig,
    /// How this session runs tool steps. Default `React`; `Plan` chains steps' outputs.
    /// Switched at runtime with `UserCommand::SetMode` (the `/mode` command).
    mode: Mode,
    tools: Vec<Box<dyn Tool>>,
    /// The tools as sent to the model, built once.
    tool_definitions: Vec<ToolDefinition>,
    /// The whole conversation, sent with every request.
    history: Vec<Message>,
    /// Where messages are saved as they join `history`.
    session: Option<Session>,
    commands: mpsc::Receiver<UserCommand>,
    events: mpsc::Sender<AgentEvent>,
}

impl Agent {
    /// The main loop: wait for a user message, run a turn, report how it ended.
    async fn run(mut self) {
        while let Some(command) = self.commands.recv().await {
            match command {
                UserCommand::Submit(text) => {
                    if self.client.is_none() {
                        if self
                            .events
                            .send(AgentEvent::Error(
                                "No API key configured. Run /login or /auth first.".into(),
                            ))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        continue;
                    }
                    if self.record(Message::user_text(text)).await.is_err() {
                        return;
                    }
                    let end = match self.run_turn().await {
                        Ok(()) => AgentEvent::TurnFinished,
                        Err(TurnError::Cancelled) => AgentEvent::TurnCancelled,
                        Err(TurnError::Failed(message)) => {
                            AgentEvent::Error(redact_secrets(&message, &self.known_secrets))
                        }
                        Err(TurnError::Shutdown | TurnError::Disconnected) => return,
                    };
                    if self.events.send(end).await.is_err() {
                        return;
                    }
                }
                UserCommand::SetProvider {
                    provider,
                    model,
                    max_tokens,
                } => {
                    if let Some(secret) = provider.secret() {
                        push_unique_secret(&mut self.known_secrets, secret);
                    }
                    if let Some(model) = model {
                        self.config.model = model;
                    }
                    if let Some(max_tokens) = max_tokens {
                        self.config.max_tokens = max_tokens;
                    }
                    self.client = Some(*provider);
                }
                UserCommand::SetModel { model } => {
                    self.config.model = model;
                }
                UserCommand::SetMode { mode } => {
                    self.mode = mode;
                    if self.emit(AgentEvent::ModeChanged(mode)).await.is_err() {
                        return;
                    }
                }
                UserCommand::ClearProvider => {
                    self.client = None;
                }
                // Nothing is running or waiting for approval between turns.
                UserCommand::Approve(_) | UserCommand::Deny(_) | UserCommand::Cancel => {}
                UserCommand::Shutdown => return,
            }
        }
    }

    /// Calls the model and runs its tools until it ends its turn.
    async fn run_turn(&mut self) -> Result<(), TurnError> {
        loop {
            let client = self.client.as_ref().ok_or_else(|| {
                TurnError::Failed("No API key configured. Run /login or /auth first.".to_owned())
            })?;
            // In plan mode the model sees the chaining contract; in react mode the system
            // prompt is sent exactly as configured.
            let system = self.system_prompt();
            // A cancelled reply is dropped: the partial message never enters the history.
            let request =
                build_request(&self.config, &system, &self.history, &self.tool_definitions);
            let reply = stream_reply(client, &self.events, &request);
            let message = until_cancelled(&mut self.commands, reply).await??;
            self.record(Message {
                role: Role::Assistant,
                content: message.content.clone(),
            })
            .await?;

            match message.stop_reason {
                Some(StopReason::ToolUse) => {
                    let results = self.run_tools(&message).await?;
                    self.record(Message {
                        role: Role::User,
                        content: results,
                    })
                    .await?;
                }
                // The API paused a long turn, or paused after compacting; sending the
                // conversation back resumes it.
                Some(StopReason::PauseTurn | StopReason::Compaction) => {}
                Some(StopReason::EndTurn | StopReason::StopSequence) => return Ok(()),
                Some(StopReason::MaxTokens) => {
                    self.skip_tools(
                        &message,
                        "the reply hit max_tokens before this call finished",
                    )
                    .await?;
                    return Err(TurnError::Failed(
                        "The reply was cut off at the max_tokens limit.".to_owned(),
                    ));
                }
                Some(StopReason::Refusal) => {
                    self.skip_tools(&message, "the model declined to continue")
                        .await?;
                    return Err(TurnError::Failed(
                        "The model declined to continue.".to_owned(),
                    ));
                }
                other => {
                    self.skip_tools(&message, "the reply ended unexpectedly")
                        .await?;
                    return Err(TurnError::Failed(format!(
                        "The reply ended unexpectedly (stop reason {other:?})."
                    )));
                }
            }
        }
    }

    /// The system prompt this turn sends: the configured one, plus the chaining contract
    /// when plan mode is on.
    fn system_prompt(&self) -> String {
        if self.mode == Mode::Plan {
            format!(
                "{}{}",
                self.config.system_prompt.trim_end(),
                plan_mode_directive()
            )
        } else {
            self.config.system_prompt.clone()
        }
    }

    /// Runs every tool call in the message, in order, and returns their results. In plan
    /// mode the calls run as a chain; see `run_chained_plan`.
    async fn run_tools(
        &mut self,
        message: &AssembledMessage,
    ) -> Result<Vec<ContentBlock>, TurnError> {
        if self.mode == Mode::Plan {
            return self.run_chained_plan(message).await;
        }
        let mut results = Vec::new();
        let mut cancelled = false;
        for block in &message.content {
            let ContentBlock::ToolUse { id, name, input } = block else {
                continue;
            };
            let (output, is_error) = if cancelled {
                ("Not run: the user cancelled the turn.".to_owned(), true)
            } else {
                match self.run_tool(message, id, name, input).await {
                    Ok((output, is_error)) => {
                        (redact_secrets(&output, &self.known_secrets), is_error)
                    }
                    Err(TurnError::Cancelled) => {
                        cancelled = true;
                        ("Cancelled by the user.".to_owned(), true)
                    }
                    Err(err) => return Err(err),
                }
            };
            self.emit(AgentEvent::ToolEnd {
                id: id.clone(),
                output: output.clone(),
                is_error,
            })
            .await?;
            results.push(ContentBlock::ToolResult {
                tool_use_id: id.clone(),
                content: output,
                is_error,
            });
        }
        if cancelled {
            // Answer every call so the history stays valid, then end the turn.
            self.record(Message {
                role: Role::User,
                content: results,
            })
            .await?;
            return Err(TurnError::Cancelled);
        }
        Ok(results)
    }

    /// Runs the tool calls of one reply as a plan: the model wrote the whole chain in this
    /// single message, so the steps run back-to-back without a model call in between.
    ///
    /// A step's input may reference earlier steps' outputs with `@n` (`@1` is step 1's
    /// output). Before a step runs, every such reference in its
    /// input is replaced by the output it names, so data flows down the chain without
    /// leaving the agent. The first failing step halts the plan: later requests become
    /// error results naming the failed step, and the model gets the plan plus where it
    /// broke back, on the normal loop.
    async fn run_chained_plan(
        &mut self,
        message: &AssembledMessage,
    ) -> Result<Vec<ContentBlock>, TurnError> {
        let mut results: Vec<ContentBlock> = Vec::new();
        // Outputs of the steps so far, by plan order; `@n` substitutes outputs[n-1]. Every
        // step before the current one succeeded, since the first failure halts the plan.
        let mut outputs: Vec<String> = Vec::new();
        let mut step_count = 0usize;
        let mut cancelled = false;
        let mut failed_at: Option<usize> = None;

        for block in &message.content {
            let Some((id, name, input)) = block.as_tool_use() else {
                continue;
            };
            step_count += 1;
            let number = step_count;

            if cancelled {
                results.push(error_result(id, "Not run: the user cancelled the turn."));
                continue;
            }
            if let Some(at) = failed_at {
                results.push(error_result(
                    id,
                    format!(
                        "Not run: plan step {at} failed, so the rest of the plan was not run."
                    ),
                ));
                continue;
            }

            // Substitute references to earlier outputs before the step runs, so the tool
            // and the approval prompt act on (and show) the real input.
            let input = substitute_refs(input, &outputs);
            match self.run_tool(message, id, name, &input).await {
                Ok((output, is_error)) => {
                    // Redact before the output is reused by a later step, so a secret
                    // cannot travel down the chain; the `[redacted]` marker shows the hole.
                    let output = redact_secrets(&output, &self.known_secrets);
                    if is_error {
                        failed_at = Some(number);
                    } else {
                        // Keep a copy for the later steps' `@n` before handing it on.
                        outputs.push(output.clone());
                    }
                    self.emit(AgentEvent::ToolEnd {
                        id: id.clone(),
                        output: output.clone(),
                        is_error,
                    })
                    .await?;
                    results.push(ContentBlock::ToolResult {
                        tool_use_id: id.clone(),
                        content: output,
                        is_error,
                    });
                }
                Err(TurnError::Cancelled) => {
                    cancelled = true;
                    results.push(error_result(id, "Cancelled by the user."));
                }
                Err(err) => return Err(err),
            }
        }

        if cancelled {
            // Answer every call so the history stays valid, then end the turn.
            self.record(Message {
                role: Role::User,
                content: results,
            })
            .await?;
            return Err(TurnError::Cancelled);
        }
        Ok(results)
    }

    /// Runs one tool call. Returns the text for the model and whether it is an error.
    async fn run_tool(
        &mut self,
        message: &AssembledMessage,
        id: &ToolCallId,
        name: &str,
        input: &Value,
    ) -> Result<(String, bool), TurnError> {
        let tool = self.tools.iter().position(|tool| tool.name() == name);
        let summary = match tool {
            Some(index) => self.tools[index].summarize(input),
            None => name.to_owned(),
        };
        self.emit(AgentEvent::ToolStart {
            id: id.clone(),
            name: name.to_owned(),
            input: input.clone(),
            summary: summary.clone(),
        })
        .await?;

        if let Some((_, raw)) = message
            .invalid_tool_inputs
            .iter()
            .find(|(bad, _)| bad == id)
        {
            return Ok((json!({ "INVALID_JSON": raw }).to_string(), true));
        }
        let Some(index) = tool else {
            return Ok((format!("There is no tool named {name}."), true));
        };

        if self.tools[index].needs_approval_for(input) {
            self.emit(AgentEvent::ApprovalNeeded {
                id: id.clone(),
                name: name.to_owned(),
                summary,
            })
            .await?;
            if !self.wait_for_approval(id).await? {
                return Ok(("The user denied this tool call.".to_owned(), true));
            }
        }

        // Dropping the tool's future on cancel stops it (bash kills its processes).
        let run = self.tools[index].run(input.clone());
        Ok(match until_cancelled(&mut self.commands, run).await? {
            Ok(output) => (output, false),
            Err(err) => (err.to_string(), true),
        })
    }

    /// Waits until the user approves or denies the call with this id.
    async fn wait_for_approval(&mut self, id: &ToolCallId) -> Result<bool, TurnError> {
        loop {
            match self.commands.recv().await {
                Some(UserCommand::Approve(answered)) if &answered == id => return Ok(true),
                Some(UserCommand::Deny(answered)) if &answered == id => return Ok(false),
                Some(UserCommand::Cancel) => return Err(TurnError::Cancelled),
                Some(UserCommand::Shutdown) => return Err(TurnError::Shutdown),
                None => return Err(TurnError::Disconnected),
                // An answer for another call, or a message sent mid-turn: ignore it.
                Some(_) => {}
            }
        }
    }

    /// Answers each tool call in a message that will not run, so the history stays valid:
    /// the API rejects a `tool_use` block that has no matching `tool_result`.
    async fn skip_tools(
        &mut self,
        message: &AssembledMessage,
        reason: &str,
    ) -> Result<(), TurnError> {
        let results: Vec<ContentBlock> = message
            .content
            .iter()
            .filter_map(|block| match block {
                ContentBlock::ToolUse { id, .. } => Some(ContentBlock::ToolResult {
                    tool_use_id: id.clone(),
                    content: format!("Not run: {reason}."),
                    is_error: true,
                }),
                _ => None,
            })
            .collect();
        if !results.is_empty() {
            self.record(Message {
                role: Role::User,
                content: results,
            })
            .await?;
        }
        Ok(())
    }

    /// Adds a message to the conversation and saves it.
    ///
    /// If saving fails, the user is warned once and the session stops being saved; the
    /// conversation itself carries on.
    async fn record(&mut self, message: Message) -> Result<(), TurnError> {
        let failure = self.session.as_mut().and_then(|session| {
            session.append(&message).err().map(|err| {
                format!(
                    "Could not save the session to {}, so it is no longer being saved: {err}",
                    session.path().display()
                )
            })
        });
        self.history.push(message);
        if let Some(warning) = failure {
            self.session = None;
            self.emit(AgentEvent::Warning(warning)).await?;
        }
        Ok(())
    }

    async fn emit(&self, event: AgentEvent) -> Result<(), TurnError> {
        emit(&self.events, event).await
    }
}

/// An error `tool_result` for a call that did not run, so the history keeps a matching
/// answer for every `tool_use` block.
fn error_result(id: &str, text: impl Into<String>) -> ContentBlock {
    ContentBlock::ToolResult {
        tool_use_id: id.to_owned(),
        content: text.into(),
        is_error: true,
    }
}

/// Replaces every `@n` in a step's input with the output of step n.
///
/// `@1` is step 1's output, `@12` step 12's. A reference to a step with no output yet,
/// such as the step's own or a later one, is left untouched so the model can see the
/// broken reference and fix it.
fn substitute_refs(input: &Value, outputs: &[String]) -> Value {
    match input {
        Value::Object(map) => Value::Object(
            map.iter()
                .map(|(key, value)| (key.clone(), substitute_refs(value, outputs)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(
            items
                .iter()
                .map(|item| substitute_refs(item, outputs))
                .collect(),
        ),
        Value::String(text) => substitute_refs_in_text(text, outputs).into(),
        other => other.clone(),
    }
}

/// Substitutes the `@n` references in one string.
fn substitute_refs_in_text(text: &str, outputs: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('@') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        let digits = after.len() - after.trim_start_matches(|c: char| c.is_ascii_digit()).len();
        let step = after[..digits].parse::<usize>().ok();
        match step {
            Some(n) if n >= 1 && n <= outputs.len() => out.push_str(&outputs[n - 1]),
            _ => out.push_str(&rest[at..at + 1 + digits]),
        }
        rest = &after[digits..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod plan_tests {
    use super::*;

    #[test]
    fn substitutes_step_outputs() {
        let outputs = vec!["one".to_owned(), "two".to_owned()];
        assert_eq!(
            substitute_refs_in_text("a @1 b @2 c", &outputs),
            "a one b two c"
        );
        assert_eq!(
            substitute_refs_in_text("@3 @0 @ x@", &outputs),
            "@3 @0 @ x@"
        );
        assert_eq!(substitute_refs_in_text("@12", &outputs), "@12");
        let input = json!({ "cmd": ["cat @1"], "n": 1 });
        assert_eq!(
            substitute_refs(&input, &outputs),
            json!({ "cmd": ["cat one"], "n": 1 })
        );
    }
}

async fn emit(events: &mpsc::Sender<AgentEvent>, event: AgentEvent) -> Result<(), TurnError> {
    events
        .send(event)
        .await
        .map_err(|_| TurnError::Disconnected)
}

/// Sends the conversation to the model and streams the reply, forwarding text as it comes.
///
/// This is a free function, not a method, so it borrows only the client and the event
/// sender. That leaves the command receiver free for [`until_cancelled`] to watch.
async fn stream_reply(
    client: &Provider,
    events: &mpsc::Sender<AgentEvent>,
    request: &MessagesRequest<'_>,
) -> Result<AssembledMessage, TurnError> {
    let mut stream = match client.stream(request).await {
        Ok(stream) => stream,
        Err(err) => {
            report_limit(client, events, request, &err).await?;
            return Err(err.into());
        }
    };
    let accepted = UsageReport::Accepted {
        platform: client.label().to_owned(),
        model: request.model.to_owned(),
        rate: stream.rate(),
    };
    emit(events, AgentEvent::Usage(accepted)).await?;
    let mut builder = MessageBuilder::new();

    while let Some(event) = stream.next().await {
        let event = match event {
            Ok(event) => event,
            Err(err) => {
                report_limit(client, events, request, &err).await?;
                return Err(err.into());
            }
        };
        match &event {
            StreamEvent::ContentBlockDelta {
                delta: Delta::TextDelta { text },
                ..
            } => emit(events, AgentEvent::TextDelta(text.clone())).await?,
            // The summary arrives whole, before the rest of the reply.
            StreamEvent::ContentBlockDelta {
                delta: Delta::CompactionDelta { content: Some(_) },
                ..
            } => emit(events, AgentEvent::Compacted).await?,
            _ => {}
        }
        builder.apply(&event);
    }
    Ok(builder.finish())
}

/// Tells the front end when a request was refused for a rate limit or quota.
async fn report_limit(
    client: &Provider,
    events: &mpsc::Sender<AgentEvent>,
    request: &MessagesRequest<'_>,
    err: &ClientError,
) -> Result<(), TurnError> {
    if let ClientError::RateLimited {
        message,
        retry_after_secs,
        ..
    } = err
    {
        let report = UsageReport::Limited {
            platform: client.label().to_owned(),
            model: request.model.to_owned(),
            retry_after_secs: *retry_after_secs,
            message: message.clone(),
        };
        emit(events, AgentEvent::Usage(report)).await?;
    }
    Ok(())
}

/// Runs `work` until it finishes, or until the user cancels the turn or shuts down.
///
/// When the user cancels, `work` is dropped, which stops it at its next `.await`.
async fn until_cancelled<T>(
    commands: &mut mpsc::Receiver<UserCommand>,
    work: impl Future<Output = T>,
) -> Result<T, TurnError> {
    tokio::pin!(work);
    loop {
        tokio::select! {
            output = &mut work => return Ok(output),
            command = commands.recv() => match command {
                Some(UserCommand::Cancel) => return Err(TurnError::Cancelled),
                Some(UserCommand::Shutdown) => return Err(TurnError::Shutdown),
                None => return Err(TurnError::Disconnected),
                // Approvals for other calls or messages sent mid-turn: ignore them.
                Some(_) => {}
            },
        }
    }
}

/// Builds a request from the conversation. It borrows instead of copying, and takes the
/// fields it needs one by one so the agent's command receiver stays free to borrow.
/// `system` is passed in so the caller can swap the system prompt per turn (plan mode
/// adds its chaining contract) without copying the rest of the request.
fn build_request<'a>(
    config: &'a AgentConfig,
    system: &'a str,
    history: &'a [Message],
    tools: &'a [ToolDefinition],
) -> MessagesRequest<'a> {
    MessagesRequest {
        model: &config.model,
        max_tokens: config.max_tokens,
        system,
        messages: history,
        tools,
        output_config: OutputConfig {
            effort: &config.effort,
        },
        cache_control: CacheControl::EPHEMERAL,
        fallbacks: "default",
        context_management: ContextManagement::compact_at(config.compact_at),
        stream: true,
    }
}

/// Describes a tool to the model.
fn tool_definition(tool: &dyn Tool) -> ToolDefinition {
    let mut schema = tool.input_schema().to_value();
    if let Some(object) = schema.as_object_mut() {
        // schemars adds these; the API does not need them.
        object.remove("$schema");
        object.remove("title");
    }
    ToolDefinition {
        name: tool.name().to_owned(),
        description: tool.description().to_owned(),
        input_schema: schema,
        eager_input_streaming: true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::anthropic::Client;
    use crate::tool::{ToolError, ToolOutput, schema_for};
    use async_trait::async_trait;
    use schemars::{JsonSchema, Schema};
    use serde::Deserialize;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    /// A tool that needs approval and returns its input text.
    struct Shout;

    #[derive(Deserialize, JsonSchema)]
    struct ShoutInput {
        text: String,
    }

    #[async_trait]
    impl Tool for Shout {
        fn name(&self) -> &str {
            "shout"
        }
        fn description(&self) -> &str {
            "Upper-cases text."
        }
        fn input_schema(&self) -> Schema {
            schema_for::<ShoutInput>()
        }
        fn needs_approval(&self) -> bool {
            true
        }
        async fn run(&self, input: Value) -> Result<ToolOutput, ToolError> {
            let input: ShoutInput = serde_json::from_value(input)?;
            Ok(input.text.to_uppercase())
        }
    }

    /// A tool that takes a long time and needs no approval.
    struct Nap;

    #[async_trait]
    impl Tool for Nap {
        fn name(&self) -> &str {
            "nap"
        }
        fn description(&self) -> &str {
            "Sleeps for a minute."
        }
        fn input_schema(&self) -> Schema {
            schema_for::<serde_json::Map<String, Value>>()
        }
        async fn run(&self, _input: Value) -> Result<ToolOutput, ToolError> {
            tokio::time::sleep(std::time::Duration::from_secs(60)).await;
            Ok("rested".into())
        }
    }

    /// An HTTP response the fake API sends.
    struct Reply {
        status: u16,
        body: String,
    }

    /// A streamed reply made of these events.
    fn sse(events: &[Value]) -> Reply {
        let body = events
            .iter()
            .map(|event| {
                format!(
                    "event: {}\ndata: {event}\n\n",
                    event["type"].as_str().unwrap()
                )
            })
            .collect();
        Reply { status: 200, body }
    }

    fn text_reply(text: &str) -> Reply {
        sse(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "text_delta", "text": text}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}, "usage": {"output_tokens": 3}}),
            json!({"type": "message_stop"}),
        ])
    }

    fn shout_call(text: &str) -> Reply {
        let input = json!({ "text": text }).to_string();
        sse(&[
            json!({"type": "message_start", "message": {"usage": {"input_tokens": 5}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "tool_use", "id": "toolu_1", "name": "shout", "input": {}}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "input_json_delta", "partial_json": input}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
            json!({"type": "message_stop"}),
        ])
    }

    /// Serves `replies` in order, one per connection, and returns the request bodies it got.
    async fn fake_api(replies: Vec<Reply>) -> (String, JoinHandle<Vec<Value>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut bodies = Vec::new();
            for reply in replies {
                let (mut socket, _) = listener.accept().await.unwrap();
                bodies.push(read_request_body(&mut socket).await);
                let content_type = if reply.status == 200 {
                    "text/event-stream"
                } else {
                    "application/json"
                };
                let response = format!(
                    "HTTP/1.1 {} X\r\ncontent-type: {content_type}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                    reply.status,
                    reply.body.len(),
                    reply.body
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
            bodies
        });
        (url, task)
    }

    /// Reads one HTTP request and returns its JSON body.
    async fn read_request_body(socket: &mut tokio::net::TcpStream) -> Value {
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = socket.read(&mut buf).await.unwrap();
            data.extend_from_slice(&buf[..n]);
            let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") else {
                continue;
            };
            let head = String::from_utf8_lossy(&data[..end]).to_lowercase();
            let length: usize = head
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .map(|value| value.trim().parse().unwrap())
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return serde_json::from_slice(&data[end + 4..end + 4 + length]).unwrap();
            }
        }
    }

    fn start(url: String) -> AgentHandle {
        let config = AgentConfig {
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        spawn_agent(
            Provider::from(Client::new("test-key", url)),
            config,
            vec![Box::new(Shout), Box::new(Nap)],
            Conversation::default(),
        )
    }

    /// Collects events until the turn ends, answering approvals with `approve`.
    async fn collect_turn(agent: &mut AgentHandle, approve: bool) -> Vec<AgentEvent> {
        let mut turn = Vec::new();
        while let Some(event) = agent.events.recv().await {
            if matches!(event, AgentEvent::Usage(_)) {
                continue;
            }
            if let AgentEvent::ApprovalNeeded { id, .. } = &event {
                let answer = if approve {
                    UserCommand::Approve(id.clone())
                } else {
                    UserCommand::Deny(id.clone())
                };
                agent.commands.send(answer).await.unwrap();
            }
            let finished = matches!(
                event,
                AgentEvent::TurnFinished | AgentEvent::TurnCancelled | AgentEvent::Error(_)
            );
            turn.push(event);
            if finished {
                break;
            }
        }
        turn
    }

    #[tokio::test]
    async fn streams_text_and_finishes() {
        let (url, server) = fake_api(vec![text_reply("Hello")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, true).await;
        assert_eq!(
            turn,
            vec![
                AgentEvent::TextDelta("Hello".into()),
                AgentEvent::TurnFinished
            ]
        );

        let bodies = server.await.unwrap();
        let request = &bodies[0];
        assert_eq!(request["model"], "claude-opus-5-5");
        assert_eq!(request["stream"], true);
        assert_eq!(
            request["messages"],
            json!([{ "role": "user", "content": [{ "type": "text", "text": "hi" }] }])
        );
        assert_eq!(request["tools"][0]["name"], "shout");
        assert_eq!(request["tools"][0]["eager_input_streaming"], true);
        assert!(request["tools"][0]["input_schema"].get("$schema").is_none());
    }

    #[tokio::test]
    async fn approved_tool_runs_and_result_is_sent_back() {
        let (url, server) = fake_api(vec![shout_call("hey"), text_reply("Done")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, true).await;
        assert_eq!(
            turn,
            vec![
                AgentEvent::ToolStart {
                    id: "toolu_1".into(),
                    name: "shout".into(),
                    input: json!({ "text": "hey" }),
                    summary: "shout {\"text\":\"hey\"}".into(),
                },
                AgentEvent::ApprovalNeeded {
                    id: "toolu_1".into(),
                    name: "shout".into(),
                    summary: "shout {\"text\":\"hey\"}".into(),
                },
                AgentEvent::ToolEnd {
                    id: "toolu_1".into(),
                    output: "HEY".into(),
                    is_error: false,
                },
                AgentEvent::TextDelta("Done".into()),
                AgentEvent::TurnFinished,
            ]
        );

        let bodies = server.await.unwrap();
        let messages = bodies[1]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(messages[1]["content"][0]["type"], "tool_use");
        assert_eq!(
            messages[2]["content"][0],
            json!({ "type": "tool_result", "tool_use_id": "toolu_1", "content": "HEY" })
        );
    }

    #[tokio::test]
    async fn denied_tool_is_reported_as_an_error_result() {
        let (url, server) = fake_api(vec![shout_call("hey"), text_reply("OK")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, false).await;
        assert!(turn.contains(&AgentEvent::ToolEnd {
            id: "toolu_1".into(),
            output: "The user denied this tool call.".into(),
            is_error: true,
        }));

        let bodies = server.await.unwrap();
        assert_eq!(bodies[1]["messages"][2]["content"][0]["is_error"], true);
    }

    #[tokio::test]
    async fn api_errors_end_the_turn_with_an_error_event() {
        let error =
            json!({"type": "error", "error": {"type": "invalid_request_error", "message": "bad"}});
        let (url, _server) = fake_api(vec![Reply {
            status: 400,
            body: error.to_string(),
        }])
        .await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, true).await;
        assert_eq!(
            turn,
            vec![AgentEvent::Error(
                "API error (invalid_request_error): bad".into()
            )]
        );
    }

    #[tokio::test]
    async fn shutdown_ends_the_task() {
        let (url, _server) = fake_api(vec![]).await;
        let agent = start(url);
        agent.commands.send(UserCommand::Shutdown).await.unwrap();
        agent.task.await.unwrap();
    }

    /// A reply that calls `name` with empty input, once per id in `ids`.
    fn tool_calls(name: &str, ids: &[&str]) -> Reply {
        let mut events = vec![json!({"type": "message_start", "message": {"usage": {}}})];
        for (index, id) in ids.iter().enumerate() {
            events.push(json!({"type": "content_block_start", "index": index, "content_block": {"type": "tool_use", "id": id, "name": name, "input": {}}}));
            events.push(json!({"type": "content_block_stop", "index": index}));
        }
        events.push(json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}));
        events.push(json!({"type": "message_stop"}));
        sse(&events)
    }

    /// Waits for the first event matching `wanted`, returning everything seen so far.
    async fn wait_for(
        agent: &mut AgentHandle,
        wanted: impl Fn(&AgentEvent) -> bool,
    ) -> Vec<AgentEvent> {
        let mut seen = Vec::new();
        while let Some(event) = agent.events.recv().await {
            if matches!(event, AgentEvent::Usage(_)) {
                continue;
            }
            let done = wanted(&event);
            seen.push(event);
            if done {
                return seen;
            }
        }
        panic!("agent stopped before the expected event; saw {seen:?}");
    }

    #[tokio::test]
    async fn cancel_stops_a_running_tool_and_answers_every_call() {
        let (url, server) = fake_api(vec![
            tool_calls("nap", &["toolu_a", "toolu_b"]),
            text_reply("Hi"),
        ])
        .await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();
        wait_for(&mut agent, |e| matches!(e, AgentEvent::ToolStart { .. })).await;

        agent.commands.send(UserCommand::Cancel).await.unwrap();
        let rest = collect_turn(&mut agent, true).await;
        assert_eq!(
            rest,
            vec![
                AgentEvent::ToolEnd {
                    id: "toolu_a".into(),
                    output: "Cancelled by the user.".into(),
                    is_error: true,
                },
                AgentEvent::ToolEnd {
                    id: "toolu_b".into(),
                    output: "Not run: the user cancelled the turn.".into(),
                    is_error: true,
                },
                AgentEvent::TurnCancelled,
            ]
        );

        // The next turn sends a valid history: both calls have results.
        agent
            .commands
            .send(UserCommand::Submit("again".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;
        let bodies = server.await.unwrap();
        let messages = bodies[1]["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[2]["content"][0]["tool_use_id"], "toolu_a");
        assert_eq!(messages[2]["content"][1]["tool_use_id"], "toolu_b");
        assert_eq!(messages[3]["content"][0]["text"], "again");
    }

    #[tokio::test]
    async fn cancel_while_waiting_for_approval() {
        let (url, _server) = fake_api(vec![shout_call("hey")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();
        wait_for(&mut agent, |e| {
            matches!(e, AgentEvent::ApprovalNeeded { .. })
        })
        .await;

        agent.commands.send(UserCommand::Cancel).await.unwrap();
        let rest = collect_turn(&mut agent, true).await;
        assert_eq!(rest.last(), Some(&AgentEvent::TurnCancelled));
    }

    fn start_with(url: String, conversation: Conversation) -> AgentHandle {
        let config = AgentConfig {
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        spawn_agent(
            Provider::from(Client::new("test-key", url)),
            config,
            vec![Box::new(Shout)],
            conversation,
        )
    }

    #[tokio::test]
    async fn requests_ask_for_compaction() {
        let (url, server) = fake_api(vec![text_reply("Hi")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;

        let bodies = server.await.unwrap();
        assert_eq!(
            bodies[0]["context_management"],
            json!({ "edits": [{ "type": "compact_20260112", "trigger": { "type": "input_tokens", "value": 150000 } }] })
        );
    }

    #[tokio::test]
    async fn compaction_is_reported_and_kept_in_the_history() {
        let compacted = sse(&[
            json!({"type": "message_start", "message": {"usage": {}}}),
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "compaction", "content": null}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "compaction_delta", "content": "Summary."}}),
            json!({"type": "content_block_stop", "index": 0}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Done"}}),
            json!({"type": "message_delta", "delta": {"stop_reason": "end_turn"}}),
        ]);
        let (url, server) = fake_api(vec![compacted, text_reply("Next")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("one".into()))
            .await
            .unwrap();
        let turn = collect_turn(&mut agent, true).await;
        assert_eq!(turn[0], AgentEvent::Compacted);

        agent
            .commands
            .send(UserCommand::Submit("two".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;
        let bodies = server.await.unwrap();
        assert_eq!(
            bodies[1]["messages"][1]["content"][0],
            json!({ "type": "compaction", "content": "Summary." })
        );
    }

    /// A chat-completions stream made of these chunks, ending with `[DONE]`.
    fn chat_sse(chunks: &[Value]) -> Reply {
        let mut body: String = chunks
            .iter()
            .map(|chunk| format!("data: {chunk}\n\n"))
            .collect();
        body.push_str("data: [DONE]\n\n");
        Reply { status: 200, body }
    }

    #[tokio::test]
    async fn openai_compatible_provider_runs_tools_and_sends_results_back() {
        let call = chat_sse(&[
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "call_1", "type": "function", "function": {"name": "shout", "arguments": ""}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "{\"text\":"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"hey\"}"}}]}, "finish_reason": "tool_calls"}]}),
        ]);
        let answer = chat_sse(&[
            json!({"choices": [{"delta": {"content": "Done"}, "finish_reason": "stop"}]}),
            json!({"choices": [], "usage": {"prompt_tokens": 9, "completion_tokens": 1}}),
        ]);
        let (url, server) = fake_api(vec![call, answer]).await;
        let config = AgentConfig {
            model: "some/model:free".into(),
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        let mut agent = spawn_agent(
            Provider::from(crate::openai::Client::new(url, Some("test-key".into()))),
            config,
            vec![Box::new(Shout)],
            Conversation::default(),
        );
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, true).await;
        assert!(turn.contains(&AgentEvent::ToolEnd {
            id: "call_1".into(),
            output: "HEY".into(),
            is_error: false,
        }));
        assert_eq!(
            &turn[turn.len() - 2..],
            &[
                AgentEvent::TextDelta("Done".into()),
                AgentEvent::TurnFinished
            ]
        );

        let bodies = server.await.unwrap();
        assert_eq!(bodies[0]["model"], "some/model:free");
        assert_eq!(bodies[0]["tools"][0]["function"]["name"], "shout");
        assert_eq!(
            bodies[1]["messages"],
            json!([
                { "role": "system", "content": "test" },
                { "role": "user", "content": "go" },
                {
                    "role": "assistant",
                    "content": null,
                    "tool_calls": [{
                        "id": "call_1",
                        "type": "function",
                        "function": { "name": "shout", "arguments": "{\"text\":\"hey\"}" },
                    }],
                },
                { "role": "tool", "tool_call_id": "call_1", "content": "HEY" },
            ])
        );
    }

    #[tokio::test]
    async fn messages_are_saved_and_a_resumed_session_continues() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::session::SessionStore::new(dir.path());

        // First run: one turn, saved as it happens.
        let (url, server) = fake_api(vec![text_reply("Hello")]).await;
        let session = store.create("/work", "m");
        let path = session.path().to_owned();
        let mut agent = start_with(
            url,
            Conversation {
                history: Vec::new(),
                session: Some(session),
            },
        );
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;
        server.await.unwrap();

        // Second run: resume and send another message.
        let (session, history) = Session::open(&path).unwrap();
        assert_eq!(history.len(), 2);
        let (url, server) = fake_api(vec![text_reply("Again")]).await;
        let mut agent = start_with(
            url,
            Conversation {
                history,
                session: Some(session),
            },
        );
        agent
            .commands
            .send(UserCommand::Submit("more".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;

        let bodies = server.await.unwrap();
        let texts: Vec<&str> = bodies[0]["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| m["content"][0]["text"].as_str().unwrap())
            .collect();
        assert_eq!(texts, vec!["hi", "Hello", "more"]);

        let (_, saved) = Session::open(&path).unwrap();
        assert_eq!(saved.len(), 4);
    }

    #[tokio::test]
    async fn unauthenticated_agent_rejects_until_provider_is_set_then_clears() {
        let (url, _server) = fake_api(vec![text_reply("Hello")]).await;
        let config = AgentConfig {
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        let mut agent = spawn_agent(None, config, vec![Box::new(Shout)], Conversation::default());

        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        let turn = collect_turn(&mut agent, true).await;
        assert!(matches!(&turn[0], AgentEvent::Error(msg) if msg.contains("/login")));

        agent
            .commands
            .send(UserCommand::SetProvider {
                provider: Box::new(Provider::from(Client::new("test-key", url))),
                model: Some("claude-opus-5-5".into()),
                max_tokens: None,
            })
            .await
            .unwrap();
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        let turn = collect_turn(&mut agent, true).await;
        assert_eq!(
            turn,
            vec![
                AgentEvent::TextDelta("Hello".into()),
                AgentEvent::TurnFinished
            ]
        );

        agent
            .commands
            .send(UserCommand::ClearProvider)
            .await
            .unwrap();
        agent
            .commands
            .send(UserCommand::Submit("again".into()))
            .await
            .unwrap();
        let turn = collect_turn(&mut agent, true).await;
        assert!(matches!(&turn[0], AgentEvent::Error(_)));
    }

    #[tokio::test]
    async fn set_model_changes_the_model_of_later_requests() {
        let (url, server) = fake_api(vec![text_reply("One"), text_reply("Two")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;
        agent
            .commands
            .send(UserCommand::SetModel {
                model: "claude-other".into(),
            })
            .await
            .unwrap();
        agent
            .commands
            .send(UserCommand::Submit("again".into()))
            .await
            .unwrap();
        collect_turn(&mut agent, true).await;

        let bodies = server.await.unwrap();
        assert_eq!(bodies[0]["model"], "claude-opus-5-5");
        assert_eq!(bodies[1]["model"], "claude-other");
    }

    /// Every event of one turn, Usage events included.
    async fn raw_turn(agent: &mut AgentHandle) -> Vec<AgentEvent> {
        let mut turn = Vec::new();
        while let Some(event) = agent.events.recv().await {
            let end = matches!(event, AgentEvent::TurnFinished | AgentEvent::Error(_));
            turn.push(event);
            if end {
                return turn;
            }
        }
        turn
    }

    #[tokio::test]
    async fn rate_limits_and_accepted_requests_are_reported() {
        let limited = Reply {
            status: 429,
            body:
                json!({"error": {"message": "Rate limit exceeded: free-models-per-day", "code": 429,
                "metadata": {"headers": {"X-RateLimit-Reset": "4102444800000"}}}})
                .to_string(),
        };
        let ok = chat_sse(&[
            json!({"choices": [{"delta": {"content": "Hi"}, "finish_reason": "stop"}]}),
        ]);
        let (url, _server) = fake_api(vec![limited, ok]).await;
        let config = AgentConfig {
            model: "a:free".into(),
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        let mut agent = spawn_agent(
            Provider::from(crate::openai::Client::new(url, Some("k".into()))),
            config,
            vec![],
            Conversation::default(),
        );

        agent
            .commands
            .send(UserCommand::Submit("hi".into()))
            .await
            .unwrap();
        let turn = raw_turn(&mut agent).await;
        assert!(matches!(
            &turn[0],
            AgentEvent::Usage(UsageReport::Limited { platform, model, retry_after_secs: Some(secs), .. })
                if platform == "openai-compatible" && model == "a:free" && *secs > 0
        ));
        assert!(
            matches!(turn.last(), Some(AgentEvent::Error(msg)) if msg.contains("free-models-per-day"))
        );

        agent
            .commands
            .send(UserCommand::Submit("again".into()))
            .await
            .unwrap();
        let turn = raw_turn(&mut agent).await;
        assert!(matches!(
            &turn[0],
            AgentEvent::Usage(UsageReport::Accepted { rate: None, .. })
        ));
    }

    #[tokio::test]
    async fn tool_output_redacts_active_secret() {
        let (url, server) = fake_api(vec![shout_call("token test-key"), text_reply("OK")]).await;
        let mut agent = start(url);
        agent
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent, true).await;
        assert!(turn.contains(&AgentEvent::ToolEnd {
            id: "toolu_1".into(),
            output: "TOKEN TEST-KEY".into(),
            is_error: false,
        }));

        // Now test with an uppercase secret matching the tool's output.
        let (url2, server2) =
            fake_api(vec![shout_call("leak sk-secret-123"), text_reply("OK")]).await;
        let config = AgentConfig {
            system_prompt: "test".into(),
            ..AgentConfig::default()
        };
        let mut agent2 = spawn_agent(
            Provider::from(Client::new("SK-SECRET-123", url2)),
            config,
            vec![Box::new(Shout)],
            Conversation::default(),
        );
        agent2
            .commands
            .send(UserCommand::Submit("go".into()))
            .await
            .unwrap();
        let turn2 = collect_turn(&mut agent2, true).await;
        assert!(turn2.contains(&AgentEvent::ToolEnd {
            id: "toolu_1".into(),
            output: "LEAK [REDACTED]".into(),
            is_error: false,
        }));

        let _ = server.await.unwrap();
        let bodies2 = server2.await.unwrap();
        assert_eq!(
            bodies2[1]["messages"][2]["content"][0]["content"],
            "LEAK [REDACTED]"
        );
    }
}
