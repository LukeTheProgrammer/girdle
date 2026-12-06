//! Slash commands: the list of them, `/help`, and the suggestions shown while typing one.
//!
//! Typing `/` shows the commands that match what is typed so far. After a command and a
//! space, `/auth` and `/logout` suggest their arguments (provider names, `status`).

use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Clear, Paragraph};

/// One slash command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommand {
    pub name: &'static str,
    /// Its arguments, for display, such as `[model] [provider]`.
    pub args: &'static str,
    pub about: &'static str,
}

impl SlashCommand {
    fn takes_args(&self) -> bool {
        !self.args.is_empty()
    }
}

/// Every slash command, in the order `/help` lists them.
pub const COMMANDS: &[SlashCommand] = &[
    SlashCommand {
        name: "/model",
        args: "[model] [provider]",
        about: "choose a model; with a name, switch to it for this session",
    },
    SlashCommand {
        name: "/mode",
        args: "plan | react",
        about: "plan chains a reply's tool steps; react returns to the model after each",
    },
    SlashCommand {
        name: "/login",
        args: "",
        about: "log in to OpenRouter in your browser",
    },
    SlashCommand {
        name: "/auth",
        args: "[provider | status]",
        about: "paste an API key, or show where keys are stored",
    },
    SlashCommand {
        name: "/logout",
        args: "[provider]",
        about: "delete a stored key, or all of them",
    },
    SlashCommand {
        name: "/help",
        args: "",
        about: "list commands and keys",
    },
];

/// Providers that keys can be stored for, as `/auth` and `/logout` take them.
const KEY_PROVIDERS: &[&str] = &[
    "openrouter",
    "groq",
    "gemini",
    "cerebras",
    "anthropic",
    "openai",
    "openai-compatible",
];

/// The most suggestions shown at once.
const MAX_SHOWN: usize = 7;

/// One completion of the input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Suggestion {
    /// The whole input after accepting it.
    pub text: String,
    /// What the list shows on the left.
    pub label: String,
    pub about: String,
}

/// The suggestions for `input`. Empty unless it is a one-line slash command still being
/// typed.
pub fn suggestions(input: &str) -> Vec<Suggestion> {
    if !input.starts_with('/') || input.contains('\n') {
        return Vec::new();
    }
    let all = match input.split_once(' ') {
        None => COMMANDS
            .iter()
            .filter(|cmd| cmd.name.starts_with(input))
            .map(|cmd| Suggestion {
                text: if cmd.takes_args() {
                    format!("{} ", cmd.name)
                } else {
                    cmd.name.to_owned()
                },
                label: format!("{} {}", cmd.name, cmd.args).trim_end().to_owned(),
                about: cmd.about.to_owned(),
            })
            .collect(),
        Some((command, rest)) => argument_suggestions(command, rest),
    };
    // Nothing to complete when the input is already the only choice.
    match all.as_slice() {
        [only] if only.text.trim_end() == input.trim_end() => Vec::new(),
        _ => all,
    }
}

/// Suggestions for the first argument of `command`, given what is typed after it.
fn argument_suggestions(command: &str, rest: &str) -> Vec<Suggestion> {
    // Only the first argument is completed.
    if rest.contains(' ') {
        return Vec::new();
    }
    let mut choices: Vec<(&str, String)> = Vec::new();
    match command {
        "/auth" => {
            choices.push(("status", "show stored keys and the one in use".to_owned()));
            for provider in KEY_PROVIDERS {
                choices.push((provider, format!("paste a key for {provider}")));
            }
        }
        "/mode" => {
            choices.push(("plan", "chain a reply's tool steps with @n".to_owned()));
            choices.push(("react", "return to the model after each step".to_owned()));
        }
        "/logout" => {
            for provider in KEY_PROVIDERS {
                choices.push((provider, format!("delete the stored {provider} key")));
            }
        }
        _ => {}
    }
    choices
        .into_iter()
        .filter(|(arg, _)| arg.starts_with(rest))
        .map(|(arg, about)| Suggestion {
            text: format!("{command} {arg}"),
            label: arg.to_owned(),
            about,
        })
        .collect()
}

/// The text `/help` prints.
/// `shift_enter` says whether the terminal reports Shift+Enter, the key to name for a new line.
pub fn help_text(shift_enter: bool) -> String {
    let width = COMMANDS
        .iter()
        .map(|cmd| cmd.name.len() + 1 + cmd.args.len())
        .max()
        .unwrap_or(0);
    let mut lines = vec!["Commands:".to_owned()];
    for cmd in COMMANDS {
        let usage = format!("{} {}", cmd.name, cmd.args);
        lines.push(format!("  {:<width$}  {}", usage.trim_end(), cmd.about));
    }
    lines.push(String::new());
    let newline = if shift_enter {
        "Shift+Enter"
    } else {
        "Alt+Enter"
    };
    lines.push(format!(
        "Keys: Enter sends · {newline} new line · Tab completes a command · Esc or Ctrl-C \
         stops a turn · PgUp/PgDn scroll · Ctrl-O shows or hides tool calls · Ctrl-C when idle clears the input, then quits"
    ));
    lines.join("\n")
}

/// Rows the suggestion list needs, borders included.
pub fn height(suggestions: &[Suggestion]) -> u16 {
    suggestions.len().min(MAX_SHOWN) as u16 + 2
}

/// Draws the suggestion list into `area`, highlighting `selected`.
pub fn render(frame: &mut Frame, area: Rect, suggestions: &[Suggestion], selected: usize) {
    frame.render_widget(Clear, area);
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .title_bottom(Line::from(
            " Tab or Enter completes · ↑↓ choose · Esc hides ".dim(),
        ));
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let visible = inner.height as usize;
    let first = (selected + 1).saturating_sub(visible);
    let label_width = suggestions
        .iter()
        .map(|s| s.label.chars().count())
        .max()
        .unwrap_or(0);
    let lines: Vec<Line> = suggestions
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(index, suggestion)| {
            let highlighted = index == selected;
            let pointer = if highlighted { "› " } else { "  " };
            let line = Line::from(vec![
                Span::from(pointer).cyan().bold(),
                Span::from(format!("{:<label_width$}", suggestion.label)).bold(),
                Span::from(format!("  {}", suggestion.about)).dim(),
            ]);
            if highlighted {
                line.style(Style::new().reversed())
            } else {
                line
            }
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(input: &str) -> Vec<String> {
        suggestions(input).into_iter().map(|s| s.text).collect()
    }

    #[test]
    fn completes_command_names() {
        assert_eq!(texts("/mod"), vec!["/model ", "/mode "]);
        assert_eq!(texts("/mode p"), vec!["/mode plan"]);
        assert_eq!(texts("/lo"), vec!["/login", "/logout "]);
        assert_eq!(texts("/").len(), COMMANDS.len());
        assert!(texts("/x").is_empty());
        assert!(texts("hello").is_empty());
        assert!(texts("/model\nmore").is_empty());
    }

    #[test]
    fn a_finished_command_needs_no_suggestion() {
        assert!(texts("/login").is_empty());
        assert!(texts("/model").is_empty());
        assert!(texts("/auth groq").is_empty());
    }

    #[test]
    fn completes_arguments() {
        assert_eq!(texts("/auth gr"), vec!["/auth groq"]);
        assert_eq!(texts("/auth st"), vec!["/auth status"]);
        assert_eq!(
            texts("/logout openai"),
            vec!["/logout openai", "/logout openai-compatible"]
        );
        assert_eq!(texts("/logout op").len(), 3);
        assert_eq!(texts("/auth ").len(), KEY_PROVIDERS.len() + 1);
        // Model ids and later arguments are not completed.
        assert!(texts("/model gr").is_empty());
        assert!(texts("/auth groq x").is_empty());
    }

    #[test]
    fn help_lists_every_command() {
        let help = help_text(false);
        for cmd in COMMANDS {
            assert!(help.contains(cmd.name), "{} missing", cmd.name);
        }
    }
}
