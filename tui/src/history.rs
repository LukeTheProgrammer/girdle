//! Finished pieces of the conversation, printed once into the terminal's scrollback.
//!
//! The inline viewport only shows what is still changing. Everything that is done (a user
//! message, a finished reply, a tool result) becomes a [`HistoryCell`] and is written above
//! the viewport, where the terminal keeps it like normal command output.

use ratatui::style::{Color, Style, Stylize};
use ratatui::text::{Line, Span};

use crate::banner;
use crate::text::sanitize;

/// The faint background behind the user's messages.
pub const USER_BUBBLE: Color = Color::Indexed(238);
/// The bar down the left edge of the user's messages.
pub const USER_ACCENT: Color = Color::Cyan;

/// How many lines of a tool's output are shown in the scrollback.
const TOOL_OUTPUT_LINES: usize = 5;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistoryCell {
    /// Something the user sent.
    User(String),
    /// A finished piece of the assistant's reply.
    Assistant(String),
    /// A tool call and how it ended.
    Tool {
        summary: String,
        output: String,
        is_error: bool,
    },
    /// A turn that ended with an error.
    Error(String),
    /// A short note, such as a cancelled turn.
    Notice(String),
    /// Something went wrong that did not stop the turn.
    Warning(String),
    /// The start-up art, with a line about the version, environment and model under it.
    Banner { info: String },
}

impl HistoryCell {
    /// The cell as styled lines, ending with a blank line to separate it from the next one.
    pub fn to_lines(&self) -> Vec<Line<'static>> {
        let mut lines = match self.sanitized() {
            HistoryCell::User(text) => bubble(
                prefixed(&text, Span::from("› ").cyan().bold(), Style::new().bold()),
                USER_BUBBLE,
            ),
            HistoryCell::Assistant(text) => {
                let mut lines = assistant_lines(&text);
                lines.push(Line::default());
                lines
            }
            HistoryCell::Tool {
                summary,
                output,
                is_error,
            } => tool_lines(&summary, &output, is_error),
            HistoryCell::Notice(text) => vec![Line::from(text).dim().italic()],
            HistoryCell::Banner { info } => {
                // Every art line is padded to the same width before centring, so the art
                // moves as one block instead of each line shifting by its own amount.
                let width = banner::width();
                let mut lines: Vec<Line<'static>> = banner::ART
                    .trim_end_matches('\n')
                    .lines()
                    .map(|line| {
                        Line::from(format!("{line:width$}"))
                            .cyan()
                            .bold()
                            .centered()
                    })
                    .collect();
                lines.push(Line::default());
                lines.push(Line::from(info).dim().centered());
                lines
            }
            HistoryCell::Warning(text) => prefixed(
                &text,
                Span::from("! ").yellow().bold(),
                Style::new().yellow(),
            ),
            HistoryCell::Error(message) => {
                prefixed(&message, Span::from("✗ ").red().bold(), Style::new().red())
            }
        };
        lines.push(Line::default());
        lines
    }

    /// A copy with escape codes and control characters removed from every text field.
    fn sanitized(&self) -> HistoryCell {
        match self {
            HistoryCell::User(text) => HistoryCell::User(sanitize(text)),
            HistoryCell::Assistant(text) => HistoryCell::Assistant(sanitize(text)),
            HistoryCell::Tool {
                summary,
                output,
                is_error,
            } => HistoryCell::Tool {
                summary: sanitize(summary),
                output: sanitize(output),
                is_error: *is_error,
            },
            HistoryCell::Error(text) => HistoryCell::Error(sanitize(text)),
            HistoryCell::Notice(text) => HistoryCell::Notice(sanitize(text)),
            HistoryCell::Warning(text) => HistoryCell::Warning(sanitize(text)),
            HistoryCell::Banner { info } => HistoryCell::Banner {
                info: sanitize(info),
            },
        }
    }
}

/// The assistant's text, with no background. Also used for the reply while it streams.
pub fn assistant_lines(text: &str) -> Vec<Line<'static>> {
    text.lines()
        .map(|line| Line::from(line.to_owned()))
        .collect()
}

/// Sets `lines` on a background, with a blank row above and below, so a message reads as
/// one block. `ui::fill_backgrounds` stretches the background to the full width.
fn bubble(lines: Vec<Line<'static>>, background: Color) -> Vec<Line<'static>> {
    let style = Style::new().bg(background);
    let pad = || Line::default().style(style);
    let mut out = vec![pad()];
    out.extend(lines.into_iter().map(|line| line.style(style)));
    out.push(pad());
    out
}

/// Puts `prefix` before the first line and indents the rest to match.
fn prefixed(text: &str, prefix: Span<'static>, style: Style) -> Vec<Line<'static>> {
    let indent = " ".repeat(prefix.width());
    text.lines()
        .enumerate()
        .map(|(i, line)| {
            let lead = if i == 0 {
                prefix.clone()
            } else {
                Span::from(indent.clone())
            };
            Line::from(vec![lead, Span::styled(line.to_owned(), style)])
        })
        .collect()
}

fn tool_lines(summary: &str, output: &str, is_error: bool) -> Vec<Line<'static>> {
    let bullet = if is_error {
        Span::from("● ").red()
    } else {
        Span::from("● ").green()
    };
    let mut lines = vec![Line::from(vec![
        bullet,
        Span::from(summary.to_owned()).bold(),
    ])];

    let output_lines: Vec<&str> = output.trim_end().lines().collect();
    for line in output_lines.iter().take(TOOL_OUTPUT_LINES) {
        lines.push(Line::from(format!("  │ {line}")).dim());
    }
    if output_lines.len() > TOOL_OUTPUT_LINES {
        let more = output_lines.len() - TOOL_OUTPUT_LINES;
        lines.push(Line::from(format!("  │ … {more} more lines")).dim());
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The cell's text without styles, one line per row.
    fn plain(cell: &HistoryCell) -> String {
        cell.to_lines()
            .iter()
            .map(|line| line.to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[test]
    fn user_message_is_prefixed_and_indented() {
        insta::assert_snapshot!(plain(&HistoryCell::User("fix the build\nplease".into())));
    }

    #[test]
    fn tool_output_is_cut_to_a_preview() {
        let output = (1..=8)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!(plain(&HistoryCell::Tool {
            summary: "$ cargo test".into(),
            output,
            is_error: false,
        }));
    }

    #[test]
    fn tool_output_escape_codes_are_removed() {
        let cell = HistoryCell::Tool {
            summary: "$ cargo build".into(),
            output: "\x1b[1m\x1b[32m   Compiling\x1b[0m girdle\r\x1b[K    Finished".into(),
            is_error: false,
        };
        assert_eq!(plain(&cell), "● $ cargo build\n  │     Finished\n");
    }

    #[test]
    fn banner_shows_the_art_and_the_info_line() {
        insta::assert_snapshot!(plain(&HistoryCell::Banner {
            info: "v0.1.0 · work · some-model".into()
        }));
    }

    #[test]
    fn error_is_marked() {
        insta::assert_snapshot!(plain(&HistoryCell::Error(
            "API error (overloaded_error): try again".into()
        )));
    }
}
