//! The front end's state, and how agent events and key presses change it.
//!
//! Nothing here touches the terminal, so it can be tested without one. `main` feeds events
//! in, sends the returned [`Action`]s to the agent, and draws the state with `ui::draw`.

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use girdle_core::transcript::TranscriptEntry;
use girdle_core::{AgentEvent, ToolCallId};

use crate::history::HistoryCell;
use crate::input::Input;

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
    Quit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolState {
    Running,
    AwaitingApproval,
    Done,
    Failed,
}

/// One tool call, as listed in the sidebar.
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
    pub input: Input,
    /// The part of the reply that is still streaming and not yet in the scrollback.
    pub live: String,
    /// Every tool call this session, oldest first.
    pub activity: Vec<ToolActivity>,
    pub approval: Option<Approval>,
    /// True while the agent is working on a turn.
    pub busy: bool,
    /// Finished cells waiting to be written to the scrollback.
    history: Vec<HistoryCell>,
}

impl App {
    pub fn new(model: impl Into<String>) -> Self {
        App {
            model: model.into(),
            input: Input::default(),
            live: String::new(),
            activity: Vec::new(),
            approval: None,
            busy: false,
            history: Vec::new(),
        }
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

    /// Adds a note to the scrollback.
    pub fn notice(&mut self, text: impl Into<String>) {
        self.history.push(HistoryCell::Notice(text.into()));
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
            AgentEvent::Warning(message) => self.history.push(HistoryCell::Warning(message)),
            AgentEvent::TurnCancelled => {
                self.finish_live();
                self.history.push(HistoryCell::Notice("Cancelled.".into()));
                self.approval = None;
                self.busy = false;
            }
            AgentEvent::Error(message) => {
                self.finish_live();
                self.history.push(HistoryCell::Error(message));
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

        match key.code {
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
        if self.approval.is_none() {
            self.input.insert_str(text);
        }
    }

    /// Asks the agent to stop the current turn. The prompt closes at once; the turn ends
    /// when the agent confirms with `TurnCancelled`.
    fn cancel(&mut self) -> Option<Action> {
        self.approval = None;
        Some(Action::Cancel)
    }

    /// Sends the input as a message, unless it is empty or a turn is already running.
    fn submit(&mut self) -> Option<Action> {
        if self.busy || self.input.text().trim().is_empty() {
            return None;
        }
        let text = self.input.take().trim().to_owned();
        self.history.push(HistoryCell::User(text.clone()));
        self.busy = true;
        Some(Action::Submit(text))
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
}
