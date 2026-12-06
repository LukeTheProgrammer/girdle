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
    /// With `collapse_tools`, a tool call shows only its summary line.
    pub fn to_lines(&self, collapse_tools: bool) -> Vec<Line<'static>> {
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
            } => tool_lines(&summary, &output, is_error, collapse_tools),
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

/// The lines for the conversation log.
///
/// Without `collapse_tools` every cell is shown in full. With it, each finished turn folds
/// its tool calls and the messages written between them into one dim line, leaving the
/// user's message and the final reply. The turn still running (`turn_running`) shows its
/// work as it happens, each run of back-to-back tool calls as one line.
pub fn log_lines(
    cells: &[HistoryCell],
    collapse_tools: bool,
    turn_running: bool,
) -> Vec<Line<'static>> {
    if !collapse_tools {
        return cells.iter().flat_map(|cell| cell.to_lines(false)).collect();
    }
    let mut lines = Vec::new();
    let mut rest = cells;
    while !rest.is_empty() {
        // A turn runs from a user message to the cell before the next one.
        let len = 1 + rest[1..]
            .iter()
            .take_while(|cell| !matches!(cell, HistoryCell::User(_)))
            .count();
        let (turn, after) = rest.split_at(len);
        if after.is_empty() && turn_running {
            running_turn_lines(&mut lines, turn);
        } else {
            finished_turn_lines(&mut lines, turn);
        }
        rest = after;
    }
    lines
}

/// A turn in progress: messages in full, each run of tool calls as one line.
fn running_turn_lines(lines: &mut Vec<Line<'static>>, cells: &[HistoryCell]) {
    let mut rest = cells;
    while let Some(first) = rest.first() {
        let run = rest.iter().take_while(|cell| is_tool(cell)).count();
        if run == 0 {
            lines.extend(first.to_lines(true));
            rest = &rest[1..];
        } else {
            push_summary(lines, summary_line(&rest[..run], 0));
            rest = &rest[run..];
        }
    }
}

/// A finished turn: the tool calls, and the messages before the final reply, become one
/// line where the first of them was. Notices, warnings and errors stay.
fn finished_turn_lines(lines: &mut Vec<Line<'static>>, cells: &[HistoryCell]) {
    let Some(last_tool) = cells.iter().rposition(is_tool) else {
        lines.extend(cells.iter().flat_map(|cell| cell.to_lines(true)));
        return;
    };
    // The reply after the last tool call is the turn's answer; earlier ones are working
    // notes.
    let answer = cells
        .iter()
        .rposition(|cell| matches!(cell, HistoryCell::Assistant(_)))
        .filter(|&index| index > last_tool);
    let hidden = |index: usize, cell: &HistoryCell| {
        is_tool(cell)
            || (matches!(cell, HistoryCell::Assistant(_)) && answer.is_none_or(|a| index < a))
    };
    let tools: Vec<&HistoryCell> = cells.iter().filter(|cell| is_tool(cell)).collect();
    let messages = cells
        .iter()
        .enumerate()
        .filter(|&(index, cell)| matches!(cell, HistoryCell::Assistant(_)) && hidden(index, cell))
        .count();
    let mut summarized = false;
    for (index, cell) in cells.iter().enumerate() {
        if !hidden(index, cell) {
            lines.extend(cell.to_lines(true));
        } else if !summarized {
            summarized = true;
            push_summary(lines, summary_line(tools.iter().copied(), messages));
        }
    }
}

fn is_tool(cell: &HistoryCell) -> bool {
    matches!(cell, HistoryCell::Tool { .. })
}

/// Adds a summary line closer to the message above than to the one below: one blank line
/// before it (a reply ends with two), two after it.
fn push_summary(lines: &mut Vec<Line<'static>>, line: Line<'static>) {
    let ends_blank = |lines: &[Line]| lines.last().is_some_and(|l| l.width() == 0);
    if ends_blank(lines) && ends_blank(&lines[..lines.len() - 1]) {
        lines.pop();
    }
    lines.push(line);
    lines.push(Line::default());
    lines.push(Line::default());
}

/// The most characters of a lone tool call's summary shown when collapsed.
const COLLAPSED_SUMMARY_CHARS: usize = 60;

/// One line standing for tool calls and the `messages` written between them: the call
/// itself when there is one and no message, else a count by kind (`read ×3, bash ×2`),
/// plus how many failed.
fn summary_line<'a>(
    tools: impl IntoIterator<Item = &'a HistoryCell>,
    messages: usize,
) -> Line<'static> {
    let mut kinds: Vec<(String, usize)> = Vec::new();
    let mut failed = 0;
    let mut count = 0;
    let mut only_summary = String::new();
    for cell in tools {
        let HistoryCell::Tool {
            summary, is_error, ..
        } = cell
        else {
            continue;
        };
        count += 1;
        failed += usize::from(*is_error);
        only_summary = sanitize(summary);
        let kind = if summary.starts_with("$ ") {
            "bash".to_owned()
        } else {
            summary
                .split_whitespace()
                .next()
                .unwrap_or("tool")
                .to_owned()
        };
        match kinds.iter_mut().find(|(name, _)| *name == kind) {
            Some((_, count)) => *count += 1,
            None => kinds.push((kind, 1)),
        }
    }
    let mut text = if count == 1 && messages == 0 {
        let line = only_summary.lines().next().unwrap_or_default();
        if line.chars().count() > COLLAPSED_SUMMARY_CHARS || only_summary.contains('\n') {
            let cut: String = line.chars().take(COLLAPSED_SUMMARY_CHARS).collect();
            format!("{cut}…")
        } else {
            line.to_owned()
        }
    } else {
        let kinds: Vec<String> = kinds
            .iter()
            .map(|(name, count)| {
                if *count == 1 {
                    name.clone()
                } else {
                    format!("{name} ×{count}")
                }
            })
            .collect();
        let noun = if count == 1 {
            "tool call"
        } else {
            "tool calls"
        };
        format!("{count} {noun} · {}", kinds.join(", "))
    };
    if messages > 0 {
        let noun = if messages == 1 { "message" } else { "messages" };
        text.push_str(&format!(" · {messages} {noun}"));
    }
    let mut spans = vec![Span::from(format!("  ▸ {text}")).dark_gray()];
    if failed > 0 {
        spans.push(Span::from(format!(" · {failed} failed")).red());
    }
    Line::from(spans)
}

fn tool_lines(summary: &str, output: &str, is_error: bool, collapsed: bool) -> Vec<Line<'static>> {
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
    if collapsed {
        if !output_lines.is_empty() {
            let count = output_lines.len();
            let noun = if count == 1 { "line" } else { "lines" };
            lines[0].push_span(format!("  ({count} {noun})").dim());
        }
        return lines;
    }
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
        cell.to_lines(false)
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
    fn collapsed_tool_runs_become_one_line() {
        let tool = |summary: &str, is_error| HistoryCell::Tool {
            summary: summary.into(),
            output: "out".into(),
            is_error,
        };
        let cells = vec![
            HistoryCell::Assistant("Looking.".into()),
            tool("read a.rs", false),
            tool("read b.rs", false),
            tool("$ cargo test", true),
            HistoryCell::Assistant("Done.".into()),
            tool("read c.rs", false),
        ];
        let text: Vec<String> = log_lines(&cells, true, true)
            .iter()
            .map(ToString::to_string)
            .collect();
        assert_eq!(
            text,
            [
                "Looking.",
                "",
                "  ▸ 3 tool calls · read ×2, bash · 1 failed",
                "",
                "",
                "Done.",
                "",
                "  ▸ read c.rs",
                "",
                "",
            ]
        );
    }

    #[test]
    fn a_finished_turn_folds_into_one_line_before_the_answer() {
        let tool = |summary: &str| HistoryCell::Tool {
            summary: summary.into(),
            output: "out".into(),
            is_error: false,
        };
        let cells = vec![
            HistoryCell::User("fix it".into()),
            HistoryCell::Assistant("Looking.".into()),
            tool("read a.rs"),
            HistoryCell::Assistant("Editing.".into()),
            tool("edit a.rs"),
            HistoryCell::Assistant("Fixed.".into()),
            HistoryCell::User("thanks".into()),
        ];
        let text: Vec<String> = log_lines(&cells, true, false)
            .iter()
            .map(|line| line.to_string().trim_end().to_owned())
            .collect();
        assert_eq!(
            text,
            [
                "",
                "› fix it",
                "",
                "  ▸ 2 tool calls · read, edit · 2 messages",
                "",
                "",
                "Fixed.",
                "",
                "",
                "",
                "› thanks",
                "",
                "",
            ]
        );
    }

    #[test]
    fn collapsed_tool_shows_only_the_summary() {
        let cell = HistoryCell::Tool {
            summary: "$ ls".into(),
            output: "a\nb\nc".into(),
            is_error: false,
        };
        let lines = cell.to_lines(true);
        assert_eq!(lines.len(), 2); // the summary, then the blank separator
        assert_eq!(lines[0].to_string(), "● $ ls  (3 lines)");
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
