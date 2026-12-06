//! The front end's state, and how agent events and key presses change it.
//!
//! Nothing here touches the terminal, so it can be tested without one. `main` feeds events
//! in, sends the returned [`Action`]s to the agent, and draws the state with `ui::draw`.

use std::cell::Cell;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use girdle_core::transcript::TranscriptEntry;
use girdle_core::usage::{self, Usage, UsageReport};
use girdle_core::{AgentEvent, Mode, SecretString, ToolCallId};

use crate::complete::{self, Suggestion};
use crate::history::HistoryCell;
use crate::input::Input;
use crate::picker::{Outcome, Picker};

const COMPACTED: &str =
    "Earlier messages were summarized to keep the conversation within the context window.";

/// What the user asked for with a key press.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Submit(String),
    Approve(ToolCallId),
    Deny(ToolCallId),
    /// Stop the current turn.
    Cancel,
    /// Start the OpenRouter OAuth PKCE browser login flow.
    StartLogin,
    /// Cancel an in-flight OAuth PKCE login.
    CancelLogin,
    /// Save a manually pasted API key from `/auth`.
    SaveApiKey {
        provider: Option<String>,
        key: SecretString,
        /// Open the model picker afterwards, instead of switching to the provider.
        then_pick: bool,
    },
    /// Show configured providers and storage backends.
    AuthStatus,
    /// Delete stored credentials (for one provider, or all).
    Logout {
        provider: Option<String>,
    },
    /// Change the model (and optionally the provider).
    SetModel {
        model: String,
        provider: Option<String>,
    },
    /// Open the model picker.
    OpenModelPicker,
    /// Switch how tool steps run (`/mode plan` or `/mode react`).
    SetMode(Mode),
    /// A model chosen in the picker: switch to it and save it as the default.
    PickModel {
        provider: String,
        model: String,
    },
    Quit,
}

/// Interactive authentication prompt shown instead of the live reply area.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AuthPrompt {
    BrowserLogin {
        auth_url: String,
    },
    PasteKey {
        provider: Option<String>,
        input: Input,
        /// Open the model picker once the key is saved.
        then_pick: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    AwaitingApproval,
    Done,
    Failed,
}

/// One tool call of the current session, tracked for its summary and approval state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolActivity {
    pub id: ToolCallId,
    pub summary: String,
    pub state: ToolState,
}

/// A tool call waiting for the user's yes or no.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    pub id: ToolCallId,
    pub summary: String,
}

pub struct App {
    /// Shown in the input box's title.
    pub model: String,
    /// The environment in use, shown in the input box's title.
    pub environment: Option<String>,
    /// False when no API key is configured yet.
    pub authenticated: bool,
    /// True when the terminal reports Shift+Enter, so the hints can name it.
    pub shift_enter: bool,
    pub input: Input,
    /// The part of the reply that is still streaming and not yet in the scrollback.
    pub live: String,
    /// Every tool call this session, oldest first.
    pub activity: Vec<ToolActivity>,
    pub approval: Option<Approval>,
    pub auth_prompt: Option<AuthPrompt>,
    /// The model picker, while it is open.
    pub picker: Option<Picker>,
    /// Rate-limit reports from the agent, waiting to be recorded.
    usage_reports: Vec<UsageReport>,
    /// The highlighted command suggestion.
    suggestion: usize,
    /// Esc hid the suggestions; typing shows them again.
    suggestions_hidden: bool,
    /// What to say about the last rate limit, once its turn fails.
    limit_notice: Option<String>,
    /// True while the agent is working on a turn.
    pub busy: bool,
    /// Finished cells waiting to be written to the scrollback.
    history: Vec<HistoryCell>,
    /// In fullscreen mode, every finished cell so far, shown in the conversation pane.
    pub log: Vec<HistoryCell>,
    /// In fullscreen mode, the first conversation row shown, or `None` to follow the end.
    pub scroll: Option<usize>,
    /// Runs of tool calls show as one line each, not with their output. On by default;
    /// Ctrl-O toggles it.
    pub tools_collapsed: bool,
    /// The largest useful `scroll`, as of the last draw.
    pub max_scroll: Cell<usize>,
}

/// Says which platform ran out and when it should work again.
fn limit_notice(report: &UsageReport) -> String {
    let UsageReport::Limited {
        platform, model, ..
    } = report
    else {
        return String::new();
    };
    let now = usage::now();
    let mut scratch = Usage::default();
    scratch.apply(report, now);
    match scratch.model_limit(platform, model, now) {
        Some(limit) => {
            let what = if limit.model.is_some() {
                format!("{platform} ({model})")
            } else {
                platform.clone()
            };
            format!(
                "{what}: {}, try again in {}. Type /model to switch to another platform or model.",
                limit.reason,
                usage::describe_wait(limit.until, now)
            )
        }
        None => format!("{platform} is rate-limited. Type /model to switch."),
    }
}

/// Whether an error message reports a rate limit or exhausted quota.
fn is_rate_limit(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("429")
        || lower.contains("rate limit")
        || lower.contains("rate-limit")
        || lower.contains("quota")
}

/// Rows moved by Page Up and Page Down.
const PAGE_ROWS: usize = 10;

impl App {
    pub fn new(model: impl Into<String>) -> Self {
        App {
            model: model.into(),
            environment: None,
            authenticated: true,
            shift_enter: false,
            input: Input::default(),
            live: String::new(),
            activity: Vec::new(),
            approval: None,
            auth_prompt: None,
            picker: None,
            usage_reports: Vec::new(),
            suggestion: 0,
            suggestions_hidden: false,
            limit_notice: None,
            busy: false,
            history: Vec::new(),
            log: Vec::new(),
            scroll: None,
            tools_collapsed: true,
            max_scroll: Cell::new(0),
        }
    }

    /// The key the hints name for starting a new line.
    pub fn newline_key(&self) -> &'static str {
        if self.shift_enter {
            "Shift+Enter"
        } else {
            "Alt+Enter"
        }
    }

    pub fn show_browser_login(&mut self, auth_url: String) {
        self.auth_prompt = Some(AuthPrompt::BrowserLogin { auth_url });
    }

    pub fn close_auth_prompt(&mut self) {
        self.auth_prompt = None;
    }

    /// Shows a resumed conversation, so it reads as it did when it happened.
    pub fn show_transcript(&mut self, entries: Vec<TranscriptEntry>) {
        for entry in entries {
            self.history.push(match entry {
                TranscriptEntry::User(text) => HistoryCell::User(text),
                TranscriptEntry::Assistant(text) => HistoryCell::Assistant(text),
                TranscriptEntry::Tool {
                    summary,
                    output,
                    is_error,
                } => HistoryCell::Tool {
                    summary,
                    output,
                    is_error,
                },
                TranscriptEntry::Compacted => HistoryCell::Notice(COMPACTED.into()),
            });
        }
    }

    /// Adds the start-up art.
    pub fn banner(&mut self, info: String) {
        self.history.push(HistoryCell::Banner { info });
    }

    /// Adds a note to the scrollback.
    pub fn notice(&mut self, text: impl Into<String>) {
        self.history.push(HistoryCell::Notice(text.into()));
    }

    /// Hands over the rate-limit reports received since the last call.
    pub fn take_usage_reports(&mut self) -> Vec<UsageReport> {
        std::mem::take(&mut self.usage_reports)
    }

    /// Moves the cells finished since the last call into [`App::log`], for fullscreen mode.
    pub fn keep_history(&mut self) {
        let finished = self.take_history();
        self.log.extend(finished);
    }

    /// Scrolls the conversation pane by `rows`: negative is up, toward older messages.
    /// Reaching the end goes back to following new output.
    pub fn scroll_by(&mut self, rows: isize) {
        let max = self.max_scroll.get();
        let top = self.scroll.unwrap_or(max).min(max);
        let top = top.saturating_add_signed(rows).min(max);
        self.scroll = (top < max).then_some(top);
    }

    /// Hands over the cells finished since the last call, for printing to the scrollback.
    pub fn take_history(&mut self) -> Vec<HistoryCell> {
        std::mem::take(&mut self.history)
    }

    pub fn on_agent_event(&mut self, event: AgentEvent) {
        match event {
            AgentEvent::TextDelta(text) => self.live.push_str(&text),
            AgentEvent::ToolStart { id, summary, .. } => {
                self.finish_live();
                self.activity.push(ToolActivity {
                    id,
                    summary,
                    state: ToolState::Running,
                });
            }
            AgentEvent::ApprovalNeeded { id, summary, .. } => {
                self.set_state(&id, ToolState::AwaitingApproval);
                self.approval = Some(Approval { id, summary });
            }
            AgentEvent::ToolEnd {
                id,
                output,
                is_error,
            } => {
                let state = if is_error {
                    ToolState::Failed
                } else {
                    ToolState::Done
                };
                self.set_state(&id, state);
                let summary = self
                    .activity
                    .iter()
                    .find(|tool| tool.id == id)
                    .map_or_else(|| id.clone(), |tool| tool.summary.clone());
                self.history.push(HistoryCell::Tool {
                    summary,
                    output,
                    is_error,
                });
            }
            AgentEvent::TurnFinished => {
                self.finish_live();
                self.busy = false;
            }
            AgentEvent::Compacted => {
                self.finish_live();
                self.history.push(HistoryCell::Notice(COMPACTED.into()));
            }
            AgentEvent::ModeChanged(mode) => {
                self.notice(match mode {
                    Mode::Plan => "Plan mode on: tool steps in one reply run as a chain.",
                    Mode::React => "React mode on: each tool step returns to the model.",
                });
            }
            AgentEvent::Warning(message) => self.history.push(HistoryCell::Warning(message)),
            AgentEvent::TurnCancelled => {
                self.finish_live();
                self.history.push(HistoryCell::Notice("Cancelled.".into()));
                self.approval = None;
                self.busy = false;
            }
            AgentEvent::Usage(report) => {
                if let UsageReport::Limited { .. } = &report {
                    self.limit_notice = Some(limit_notice(&report));
                }
                self.usage_reports.push(report);
            }
            AgentEvent::Error(message) => {
                self.finish_live();
                let rate_limited = is_rate_limit(&message);
                self.history.push(HistoryCell::Error(message));
                let notice = self.limit_notice.take();
                if rate_limited || notice.is_some() {
                    self.notice(notice.unwrap_or_else(|| {
                        "This model or provider is rate-limited. Type /model to switch to \
                         another one."
                            .to_owned()
                    }));
                }
                self.approval = None;
                self.busy = false;
            }
        }
    }

    /// Handles a key press. Returns what to tell the agent, if anything.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Action> {
        if key.kind != KeyEventKind::Press {
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        if self.auth_prompt.is_some() {
            return self.on_auth_key(key, ctrl);
        }
        if let Some(picker) = &mut self.picker {
            return match picker.on_key(key)? {
                Outcome::Use { provider, model } => {
                    self.picker = None;
                    Some(Action::PickModel { provider, model })
                }
                Outcome::AddKey { provider } => {
                    self.picker = None;
                    self.auth_prompt = Some(AuthPrompt::PasteKey {
                        provider: Some(provider),
                        input: Input::default(),
                        then_pick: true,
                    });
                    None
                }
                Outcome::Cancel => {
                    self.picker = None;
                    None
                }
            };
        }

        match key.code {
            // Ctrl-C stops the current turn, else clears the input, else quits.
            KeyCode::Char('c') if ctrl => {
                if self.busy {
                    return self.cancel();
                }
                if !self.input.is_empty() {
                    self.input.take();
                    return None;
                }
                return Some(Action::Quit);
            }
            KeyCode::Char('d') if ctrl && self.input.is_empty() => return Some(Action::Quit),
            // Ctrl-O collapses or expands every tool call's output.
            KeyCode::Char('o') if ctrl => {
                self.tools_collapsed = !self.tools_collapsed;
                return None;
            }
            _ => {}
        }

        if let Some(approval) = &self.approval {
            let id = approval.id.clone();
            return match key.code {
                KeyCode::Char('y' | 'Y') => {
                    self.approval = None;
                    self.set_state(&id, ToolState::Running);
                    Some(Action::Approve(id))
                }
                KeyCode::Char('n' | 'N') | KeyCode::Esc => {
                    self.approval = None;
                    Some(Action::Deny(id))
                }
                _ => None,
            };
        }

        // Command suggestions take the arrow keys, Tab and Enter while they are shown.
        let suggestions = self.suggestions();
        if !suggestions.is_empty() {
            let selected = self.suggestion.min(suggestions.len() - 1);
            let plain = !key
                .modifiers
                .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT);
            let changes = suggestions[selected].text.trim_end() != self.input.text().trim_end();
            match key.code {
                KeyCode::Up => {
                    self.suggestion = selected.saturating_sub(1);
                    return None;
                }
                KeyCode::Down => {
                    self.suggestion = (selected + 1).min(suggestions.len() - 1);
                    return None;
                }
                KeyCode::Tab => {
                    self.accept_suggestion(&suggestions[selected].text);
                    return None;
                }
                KeyCode::Enter if plain && changes => {
                    self.accept_suggestion(&suggestions[selected].text);
                    return None;
                }
                KeyCode::Esc if !self.busy => {
                    self.suggestions_hidden = true;
                    return None;
                }
                _ => {}
            }
        }

        let before = self.input.text().to_owned();
        let action = self.on_input_key(key, ctrl);
        if self.input.text() != before {
            // New text: show suggestions again, from the top.
            self.suggestion = 0;
            self.suggestions_hidden = false;
        }
        action
    }

    /// The command suggestions for the current input, if they should be shown.
    pub fn suggestions(&self) -> Vec<Suggestion> {
        let blocked = self.suggestions_hidden
            || self.busy
            || self.approval.is_some()
            || self.auth_prompt.is_some()
            || self.picker.is_some();
        if blocked {
            Vec::new()
        } else {
            complete::suggestions(self.input.text())
        }
    }

    /// The highlighted suggestion's index, within the shown list.
    pub fn selected_suggestion(&self) -> usize {
        self.suggestion
    }

    /// Replaces the input with a suggestion.
    fn accept_suggestion(&mut self, text: &str) {
        self.input.take();
        self.input.insert_str(text);
        self.suggestion = 0;
    }

    /// Keys for the input box and the conversation.
    fn on_input_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Action> {
        match key.code {
            // Scroll the conversation (fullscreen mode). Terminals usually turn the mouse
            // wheel into Up and Down in fullscreen apps, so it scrolls too.
            KeyCode::PageUp => {
                self.scroll_by(-(PAGE_ROWS as isize));
                None
            }
            KeyCode::PageDown => {
                self.scroll_by(PAGE_ROWS as isize);
                None
            }
            KeyCode::Up => {
                self.scroll_by(-1);
                None
            }
            KeyCode::Down => {
                self.scroll_by(1);
                None
            }
            KeyCode::Esc if self.busy => self.cancel(),
            // Alt+Enter or Shift+Enter starts a new line; Enter alone sends.
            KeyCode::Enter
                if key
                    .modifiers
                    .intersects(KeyModifiers::ALT | KeyModifiers::SHIFT) =>
            {
                self.input.insert('\n');
                None
            }
            KeyCode::Enter => self.submit(),
            KeyCode::Char(c) if !ctrl => {
                self.input.insert(c);
                None
            }
            KeyCode::Backspace => {
                self.input.backspace();
                None
            }
            KeyCode::Delete => {
                self.input.delete();
                None
            }
            KeyCode::Left => {
                self.input.left();
                None
            }
            KeyCode::Right => {
                self.input.right();
                None
            }
            KeyCode::Home => {
                self.input.home();
                None
            }
            KeyCode::End => {
                self.input.end();
                None
            }
            _ => None,
        }
    }

    /// Handles text pasted into the terminal (bracketed paste), line breaks included.
    pub fn on_paste(&mut self, text: &str) {
        self.suggestion = 0;
        self.suggestions_hidden = false;
        if let Some(AuthPrompt::PasteKey { input, .. }) = &mut self.auth_prompt {
            let single_line: String = text.chars().filter(|c| *c != '\r' && *c != '\n').collect();
            input.insert_str(&single_line);
            return;
        }
        if self.approval.is_none() && self.auth_prompt.is_none() {
            self.input.insert_str(text);
        }
    }

    fn on_auth_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Action> {
        let cancel = key.code == KeyCode::Esc || (ctrl && key.code == KeyCode::Char('c'));
        match &mut self.auth_prompt {
            Some(AuthPrompt::BrowserLogin { .. }) => {
                if cancel {
                    self.auth_prompt = None;
                    self.notice("Login cancelled.");
                    return Some(Action::CancelLogin);
                }
                None
            }
            Some(AuthPrompt::PasteKey {
                provider,
                input,
                then_pick,
            }) => {
                let then_pick = *then_pick;
                if cancel {
                    let _ = input.take();
                    self.auth_prompt = None;
                    self.notice("Cancelled.");
                    return None;
                }
                match key.code {
                    KeyCode::Enter => {
                        let raw = input.take();
                        let provider = provider.take();
                        self.auth_prompt = None;
                        let trimmed = raw.trim().to_owned();
                        if trimmed.is_empty() {
                            self.notice("API key cannot be empty.");
                            None
                        } else {
                            Some(Action::SaveApiKey {
                                provider,
                                key: SecretString::new(trimmed),
                                then_pick,
                            })
                        }
                    }
                    KeyCode::Char(c) if !ctrl => {
                        input.insert(c);
                        None
                    }
                    KeyCode::Backspace => {
                        input.backspace();
                        None
                    }
                    KeyCode::Delete => {
                        input.delete();
                        None
                    }
                    KeyCode::Left => {
                        input.left();
                        None
                    }
                    KeyCode::Right => {
                        input.right();
                        None
                    }
                    KeyCode::Home => {
                        input.home();
                        None
                    }
                    KeyCode::End => {
                        input.end();
                        None
                    }
                    _ => None,
                }
            }
            None => None,
        }
    }

    /// Asks the agent to stop the current turn. The prompt closes at once; the turn ends
    /// when the agent confirms with `TurnCancelled`.
    fn cancel(&mut self) -> Option<Action> {
        self.approval = None;
        Some(Action::Cancel)
    }

    /// Sends the input as a message or handles local slash commands, unless busy or empty.
    fn submit(&mut self) -> Option<Action> {
        if self.busy || self.input.text().trim().is_empty() {
            return None;
        }
        let text = self.input.take().trim().to_owned();
        if let Some(action) = self.handle_slash_command(&text) {
            return action;
        }
        if !self.authenticated {
            self.history.push(HistoryCell::Error(
                "No API key configured — run /login or /auth first.".into(),
            ));
            return None;
        }
        self.history.push(HistoryCell::User(text.clone()));
        self.scroll = None;
        self.busy = true;
        Some(Action::Submit(text))
    }

    /// Handles `/login`, `/auth`, and `/logout` locally so secrets never reach the model or
    /// the transcript. Returns `None` when `text` is a normal message to send.
    fn handle_slash_command(&mut self, text: &str) -> Option<Option<Action>> {
        let mut parts = text.split_whitespace();
        let cmd = parts.next()?;
        match cmd {
            "/login" => {
                if parts.next().is_some() {
                    self.notice("Usage: /login");
                    return Some(None);
                }
                Some(Some(Action::StartLogin))
            }
            "/auth" => match (parts.next(), parts.next()) {
                (None, _) => {
                    self.auth_prompt = Some(AuthPrompt::PasteKey {
                        provider: None,
                        input: Input::default(),
                        then_pick: false,
                    });
                    Some(None)
                }
                (Some("status"), None) => Some(Some(Action::AuthStatus)),
                (Some(provider), None) => {
                    self.auth_prompt = Some(AuthPrompt::PasteKey {
                        provider: Some(provider.to_owned()),
                        input: Input::default(),
                        then_pick: false,
                    });
                    Some(None)
                }
                (Some(_), Some(_)) => {
                    self.notice(
                        "Use /auth or /auth <provider> and paste your key in the masked prompt.",
                    );
                    Some(None)
                }
            },
            "/logout" => match (parts.next(), parts.next()) {
                (provider, None) => Some(Some(Action::Logout {
                    provider: provider.map(str::to_owned),
                })),
                (_, Some(_)) => {
                    self.notice("Usage: /logout [provider]");
                    Some(None)
                }
            },
            "/help" => {
                self.notice(complete::help_text(self.shift_enter));
                Some(None)
            }
            "/model" => match (parts.next(), parts.next(), parts.next()) {
                (Some(model), provider, None) => Some(Some(Action::SetModel {
                    model: model.to_owned(),
                    provider: provider.map(str::to_owned),
                })),
                (None, _, _) => Some(Some(Action::OpenModelPicker)),
                (Some(_), _, Some(_)) => {
                    self.notice("Usage: /model <model> [provider]");
                    Some(None)
                }
            },
            "/mode" => match (parts.next().map(str::parse::<Mode>), parts.next()) {
                (Some(Ok(mode)), None) => Some(Some(Action::SetMode(mode))),
                _ => {
                    self.notice("Usage: /mode plan | /mode react");
                    Some(None)
                }
            },
            _ => None,
        }
    }

    /// Moves the streamed reply so far into the scrollback.
    fn finish_live(&mut self) {
        let text = std::mem::take(&mut self.live);
        let text = text.trim();
        if !text.is_empty() {
            self.history.push(HistoryCell::Assistant(text.to_owned()));
        }
    }

    fn set_state(&mut self, id: &str, state: ToolState) {
        if let Some(tool) = self.activity.iter_mut().find(|tool| tool.id == id) {
            tool.state = state;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    fn type_text(app: &mut App, text: &str) {
        for c in text.chars() {
            app.on_key(press(KeyCode::Char(c)));
        }
    }

    fn tool_start(id: &str) -> AgentEvent {
        AgentEvent::ToolStart {
            id: id.into(),
            name: "bash".into(),
            input: json!({ "command": "ls" }),
            summary: "$ ls".into(),
        }
    }

    #[test]
    fn enter_submits_and_records_the_message() {
        let mut app = App::new("m");
        type_text(&mut app, "  hello ");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::Submit("hello".into()))
        );
        assert!(app.busy);
        assert!(app.input.is_empty());
        assert_eq!(app.take_history(), vec![HistoryCell::User("hello".into())]);
    }

    #[test]
    fn enter_does_nothing_while_busy_or_empty() {
        let mut app = App::new("m");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        app.busy = true;
        type_text(&mut app, "hi");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert_eq!(app.input.text(), "hi");
    }

    #[test]
    fn streamed_text_moves_to_history_when_a_tool_starts() {
        let mut app = App::new("m");
        app.on_agent_event(AgentEvent::TextDelta("Let me ".into()));
        app.on_agent_event(AgentEvent::TextDelta("look.".into()));
        assert_eq!(app.live, "Let me look.");

        app.on_agent_event(tool_start("t1"));
        assert_eq!(app.live, "");
        assert_eq!(
            app.take_history(),
            vec![HistoryCell::Assistant("Let me look.".into())]
        );
        assert_eq!(app.activity[0].state, ToolState::Running);
    }

    #[test]
    fn approval_keys_answer_the_pending_call() {
        let mut app = App::new("m");
        app.on_agent_event(tool_start("t1"));
        app.on_agent_event(AgentEvent::ApprovalNeeded {
            id: "t1".into(),
            name: "bash".into(),
            summary: "$ ls".into(),
        });
        assert_eq!(app.activity[0].state, ToolState::AwaitingApproval);

        // Other keys are ignored while the question is open.
        assert_eq!(app.on_key(press(KeyCode::Char('x'))), None);
        assert!(app.input.is_empty());

        assert_eq!(
            app.on_key(press(KeyCode::Char('y'))),
            Some(Action::Approve("t1".into()))
        );
        assert_eq!(app.approval, None);
        assert_eq!(app.activity[0].state, ToolState::Running);
    }

    #[test]
    fn escape_denies() {
        let mut app = App::new("m");
        app.on_agent_event(tool_start("t1"));
        app.on_agent_event(AgentEvent::ApprovalNeeded {
            id: "t1".into(),
            name: "bash".into(),
            summary: "$ ls".into(),
        });
        assert_eq!(
            app.on_key(press(KeyCode::Esc)),
            Some(Action::Deny("t1".into()))
        );
    }

    #[test]
    fn tool_end_records_the_result() {
        let mut app = App::new("m");
        app.on_agent_event(tool_start("t1"));
        app.on_agent_event(AgentEvent::ToolEnd {
            id: "t1".into(),
            output: "oops".into(),
            is_error: true,
        });
        assert_eq!(app.activity[0].state, ToolState::Failed);
        assert_eq!(
            app.take_history(),
            vec![HistoryCell::Tool {
                summary: "$ ls".into(),
                output: "oops".into(),
                is_error: true
            }]
        );
    }

    #[test]
    fn transcript_and_compaction_become_history() {
        let mut app = App::new("m");
        app.show_transcript(vec![
            TranscriptEntry::User("hi".into()),
            TranscriptEntry::Compacted,
        ]);
        app.on_agent_event(AgentEvent::TextDelta("partial".into()));
        app.on_agent_event(AgentEvent::Compacted);
        app.on_agent_event(AgentEvent::Warning("disk full".into()));
        assert_eq!(
            app.take_history(),
            vec![
                HistoryCell::User("hi".into()),
                HistoryCell::Notice(COMPACTED.into()),
                HistoryCell::Assistant("partial".into()),
                HistoryCell::Notice(COMPACTED.into()),
                HistoryCell::Warning("disk full".into()),
            ]
        );
    }

    #[test]
    fn errors_end_the_turn() {
        let mut app = App::new("m");
        app.busy = true;
        app.on_agent_event(AgentEvent::Error("boom".into()));
        assert!(!app.busy);
        assert_eq!(app.take_history(), vec![HistoryCell::Error("boom".into())]);
    }

    fn ctrl(c: char) -> KeyEvent {
        KeyEvent::new(KeyCode::Char(c), KeyModifiers::CONTROL)
    }

    #[test]
    fn ctrl_c_cancels_then_clears_then_quits() {
        let mut app = App::new("m");
        app.busy = true;
        type_text(&mut app, "draft");
        assert_eq!(app.on_key(ctrl('c')), Some(Action::Cancel));

        app.on_agent_event(AgentEvent::TurnCancelled);
        assert!(!app.busy);
        assert_eq!(
            app.take_history(),
            vec![HistoryCell::Notice("Cancelled.".into())]
        );

        assert_eq!(app.on_key(ctrl('c')), None);
        assert!(app.input.is_empty());
        assert_eq!(app.on_key(ctrl('c')), Some(Action::Quit));
    }

    #[test]
    fn escape_cancels_a_running_turn() {
        let mut app = App::new("m");
        assert_eq!(app.on_key(press(KeyCode::Esc)), None);
        app.busy = true;
        assert_eq!(app.on_key(press(KeyCode::Esc)), Some(Action::Cancel));
    }

    #[test]
    fn ctrl_c_during_approval_cancels_the_turn() {
        let mut app = App::new("m");
        app.busy = true;
        app.on_agent_event(tool_start("t1"));
        app.on_agent_event(AgentEvent::ApprovalNeeded {
            id: "t1".into(),
            name: "bash".into(),
            summary: "$ ls".into(),
        });
        assert_eq!(app.on_key(ctrl('c')), Some(Action::Cancel));
        assert_eq!(app.approval, None);
    }

    #[test]
    fn paste_and_alt_enter_make_multi_line_messages() {
        let mut app = App::new("m");
        app.on_paste("line one\rline two");
        app.on_key(KeyEvent::new(KeyCode::Enter, KeyModifiers::ALT));
        type_text(&mut app, "three");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::Submit("line one\nline two\nthree".into()))
        );
    }

    #[test]
    fn scrolling_stops_at_the_ends_and_follows_new_output_again() {
        let mut app = App::new("m");
        app.max_scroll.set(25);
        app.on_key(press(KeyCode::PageUp));
        assert_eq!(app.scroll, Some(15));
        app.on_key(press(KeyCode::PageUp));
        app.on_key(press(KeyCode::PageUp));
        assert_eq!(app.scroll, Some(0));
        app.on_key(press(KeyCode::Down));
        assert_eq!(app.scroll, Some(1));
        app.on_key(press(KeyCode::PageDown));
        app.on_key(press(KeyCode::PageDown));
        app.on_key(press(KeyCode::PageDown));
        assert_eq!(app.scroll, None);

        app.on_key(press(KeyCode::PageUp));
        type_text(&mut app, "hi");
        app.on_key(press(KeyCode::Enter));
        assert_eq!(app.scroll, None, "sending a message jumps to the end");
    }

    #[test]
    fn slash_model_shows_current_model_and_changes_it() {
        let mut app = App::new("old-model");
        type_text(&mut app, "/model");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::OpenModelPicker)
        );

        // Change the model
        type_text(&mut app, "/model new-model");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::SetModel {
                model: "new-model".into(),
                provider: None
            })
        );
        assert!(!app.busy);
        assert!(app.take_history().is_empty());
    }

    #[test]
    fn slash_model_rejects_extra_arguments() {
        let mut app = App::new("m");
        type_text(&mut app, "/model a b c");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert!(matches!(
            app.take_history().as_slice(),
            [HistoryCell::Notice(s)] if s.contains("Usage")
        ));
    }

    #[test]
    fn picker_choice_becomes_an_action_and_add_key_asks_for_the_key() {
        let mut app = App::new("m");
        let mut picker = Picker::loading(None, "m");
        picker.set_platforms(vec![crate::picker::Platform {
            name: "groq".into(),
            status: crate::picker::Status::NeedsKey {
                hint: "free key".into(),
            },
            limit: None,
        }]);
        app.picker = Some(picker);
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert!(app.picker.is_none());
        assert!(matches!(
            app.auth_prompt,
            Some(AuthPrompt::PasteKey { ref provider, then_pick: true, .. })
                if provider.as_deref() == Some("groq")
        ));
    }

    #[test]
    fn a_reported_limit_says_when_it_resets() {
        let mut app = App::new("m");
        app.on_agent_event(AgentEvent::Usage(UsageReport::Limited {
            platform: "groq".into(),
            model: "llama".into(),
            retry_after_secs: Some(600),
            message: "Rate limit reached".into(),
        }));
        app.on_agent_event(AgentEvent::Error("API error (http_429): Rate limit".into()));
        let cells = app.take_history();
        assert!(matches!(cells.last(), Some(HistoryCell::Notice(s))
            if s.contains("groq (llama): rate-limited, try again in 10m")));
        assert_eq!(app.take_usage_reports().len(), 1);
    }

    #[test]
    fn tab_and_enter_complete_commands_and_arguments() {
        let mut app = App::new("m");
        type_text(&mut app, "/mod");
        assert_eq!(app.on_key(press(KeyCode::Tab)), None);
        assert_eq!(app.input.text(), "/model ");

        app.input.take();
        type_text(&mut app, "/auth g");
        // ↓ moves to the second match (gemini after groq); Enter accepts instead of sending.
        assert_eq!(app.suggestions().len(), 2);
        app.on_key(press(KeyCode::Down));
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert_eq!(app.input.text(), "/auth gemini");
        assert!(app.suggestions().is_empty());
    }

    #[test]
    fn a_complete_command_sends_and_esc_hides_suggestions() {
        let mut app = App::new("m");
        type_text(&mut app, "/lo");
        assert_eq!(app.suggestions().len(), 2);
        app.on_key(press(KeyCode::Esc));
        assert!(app.suggestions().is_empty());
        type_text(&mut app, "g");
        assert_eq!(app.suggestions().len(), 2, "typing shows them again");
        type_text(&mut app, "in");
        // "/login" is complete, so Enter runs it.
        assert_eq!(app.on_key(press(KeyCode::Enter)), Some(Action::StartLogin));
    }

    #[test]
    fn slash_help_lists_commands() {
        let mut app = App::new("m");
        type_text(&mut app, "/help");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert!(matches!(app.take_history().as_slice(),
            [HistoryCell::Notice(text)] if text.contains("/model") && text.contains("/logout")));
    }

    #[test]
    fn rate_limit_errors_suggest_switching_models() {
        let mut app = App::new("m");
        app.on_agent_event(AgentEvent::Error(
            "API error (http_429): Rate limit exceeded: free-models-per-day".into(),
        ));
        let cells = app.take_history();
        assert!(matches!(cells.last(), Some(HistoryCell::Notice(s)) if s.contains("/model")));
    }

    #[test]
    fn slash_model_with_provider() {
        let mut app = App::new("m");
        type_text(&mut app, "/model gpt-4o openai");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::SetModel {
                model: "gpt-4o".into(),
                provider: Some("openai".into())
            })
        );
    }

    #[test]
    fn slash_login_auth_and_logout_do_not_enter_history() {
        let mut app = App::new("m");
        type_text(&mut app, "/login");
        assert_eq!(app.on_key(press(KeyCode::Enter)), Some(Action::StartLogin));
        assert!(!app.busy);
        assert!(app.take_history().is_empty());

        type_text(&mut app, "/auth status");
        assert_eq!(app.on_key(press(KeyCode::Enter)), Some(Action::AuthStatus));
        assert!(app.take_history().is_empty());

        type_text(&mut app, "/logout openrouter");
        assert_eq!(
            app.on_key(press(KeyCode::Enter)),
            Some(Action::Logout {
                provider: Some("openrouter".into())
            })
        );
        assert!(app.take_history().is_empty());
    }

    #[test]
    fn slash_auth_masked_prompt_collects_key_without_recording_history() {
        let mut app = App::new("m");
        type_text(&mut app, "/auth anthropic");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert!(matches!(
            app.auth_prompt,
            Some(AuthPrompt::PasteKey {
                provider: Some(ref p),
                ..
            }) if p == "anthropic"
        ));

        app.on_paste("sk-ant-secret\n");
        let action = app.on_key(press(KeyCode::Enter));
        assert_eq!(
            action,
            Some(Action::SaveApiKey {
                provider: Some("anthropic".into()),
                key: SecretString::new("sk-ant-secret"),
                then_pick: false,
            })
        );
        assert!(app.auth_prompt.is_none());
        assert!(app.take_history().is_empty());
    }

    #[test]
    fn unauthenticated_submit_is_rejected_without_starting_turn() {
        let mut app = App::new("m");
        app.authenticated = false;
        type_text(&mut app, "hello");
        assert_eq!(app.on_key(press(KeyCode::Enter)), None);
        assert!(!app.busy);
        assert!(matches!(
            app.take_history().as_slice(),
            [HistoryCell::Error(_)]
        ));
    }
}
