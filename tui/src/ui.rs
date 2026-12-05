//! Draws the inline viewport: the live reply, the tool sidebar and the input box.
//!
//! ```text
//! ┌ live reply / approval ───────────┐│ Tools
//! │ streaming text...                ││ ✓ read src/main.rs
//! │                                  ││ ? $ cargo test
//! └──────────────────────────────────┘│
//! ╭ girdle · model ──────────────────────────╮
//! │ › your message                           │
//! ╰──────────────────────────────────────────╯
//! ```

use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap};

use crate::app::{App, AuthPrompt, ToolState};
use crate::input::InputLayout;
use crate::text::sanitize;

/// Width of the tool sidebar, border included.
const SIDEBAR_WIDTH: u16 = 34;
/// The most rows of typed text the input box shows; longer input scrolls.
const MAX_INPUT_ROWS: usize = 5;
/// Columns the input box uses besides the text: borders, padding and the `› ` prompt.
const INPUT_CHROME: u16 = 2 + 2 + 2;

pub fn draw(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let layout = app
        .input
        .layout(area.width.saturating_sub(INPUT_CHROME) as usize);
    let input_rows = layout.rows.len().clamp(1, MAX_INPUT_ROWS);
    let input_height = input_rows as u16 + 2;

    let [main, input] =
        Layout::vertical([Constraint::Min(1), Constraint::Length(input_height)]).areas(area);
    let [live, sidebar] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(SIDEBAR_WIDTH)])
            .spacing(1)
            .areas(main);

    if app.auth_prompt.is_some() {
        draw_auth(frame, app, live);
    } else if app.approval.is_some() {
        draw_approval(frame, app, live);
    } else {
        draw_live(frame, app, live);
    }
    draw_sidebar(frame, app, sidebar);
    draw_input(frame, app, &layout, input);
}

/// The reply as it streams, scrolled so the newest text is visible.
fn draw_live(frame: &mut Frame, app: &App, area: Rect) {
    let paragraph = if !app.live.is_empty() {
        Paragraph::new(sanitize(&app.live))
    } else if app.busy {
        Paragraph::new("Working…".dim().italic())
    } else if !app.authenticated {
        Paragraph::new("No API key yet: type /login (OpenRouter, in the browser) or /auth.".dim())
    } else {
        Paragraph::new("Type a message and press Enter. Ctrl-C quits.".dim())
    }
    .wrap(Wrap { trim: false });

    // Scroll past the lines that do not fit, so the end of the reply stays in view.
    let overflow = paragraph
        .line_count(area.width)
        .saturating_sub(area.height as usize);
    let scroll = u16::try_from(overflow).unwrap_or(u16::MAX);
    frame.render_widget(paragraph.scroll((scroll, 0)), area);
}

fn draw_approval(frame: &mut Frame, app: &App, area: Rect) {
    let Some(approval) = &app.approval else {
        return;
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().yellow())
        .title(" Allow this? ".bold())
        .padding(Padding::horizontal(1));
    let text = vec![
        Line::from(approval.summary.as_str()).bold(),
        Line::default(),
        Line::from(vec![
            "[y]".green().bold(),
            " allow   ".into(),
            "[n]".red().bold(),
            " deny".into(),
        ]),
    ];
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(block),
        area,
    );
}

/// The `/login` and `/auth` prompts. A pasted key is shown only as dots.
fn draw_auth(frame: &mut Frame, app: &App, area: Rect) {
    let Some(prompt) = &app.auth_prompt else {
        return;
    };
    let (title, text) = match prompt {
        AuthPrompt::BrowserLogin { auth_url } => (
            " Log in to OpenRouter ",
            vec![
                Line::from("Finish the login in your browser. If it did not open, visit:"),
                Line::from(sanitize(auth_url)).cyan(),
                Line::default(),
                Line::from("Waiting for the browser… Esc cancels.").dim(),
            ],
        ),
        AuthPrompt::PasteKey { provider, input } => {
            let label = provider.as_deref().unwrap_or("API");
            let typed = input.text().chars().count();
            let dots = if typed == 0 {
                Span::from("(nothing yet)").dim()
            } else {
                // Show the length only up to a point; the key itself is never drawn.
                Span::from("•".repeat(typed.min(40))).bold()
            };
            (
                " Add an API key ",
                vec![
                    Line::from(format!("Paste your {label} key. It is hidden as you type.")),
                    Line::from(vec!["› ".cyan().bold(), dots]),
                    Line::default(),
                    Line::from("Enter saves it to the OS keyring · Esc cancels").dim(),
                ],
            )
        }
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().cyan())
        .title(title.bold())
        .padding(Padding::horizontal(1));
    frame.render_widget(
        Paragraph::new(text).wrap(Wrap { trim: false }).block(block),
        area,
    );
}

/// The most recent tool calls, newest at the bottom.
fn draw_sidebar(frame: &mut Frame, app: &App, area: Rect) {
    let block = Block::new()
        .borders(Borders::LEFT)
        .border_style(Style::new().dark_gray())
        .title(" Tools ".bold());
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let lines: Vec<Line> = app
        .activity
        .iter()
        .rev()
        .take(inner.height as usize)
        .rev()
        .map(|tool| {
            let icon = match tool.state {
                ToolState::Running => "◌".yellow(),
                ToolState::AwaitingApproval => "?".yellow().bold(),
                ToolState::Done => "✓".green(),
                ToolState::Failed => "✗".red(),
            };
            Line::from(vec![
                " ".into(),
                icon,
                " ".into(),
                Span::from(sanitize(&tool.summary)),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_input(frame: &mut Frame, app: &App, layout: &InputLayout, area: Rect) {
    let status = if let Some(prompt) = &app.auth_prompt {
        match prompt {
            AuthPrompt::BrowserLogin { .. } => " waiting for login · Esc cancels ".cyan(),
            AuthPrompt::PasteKey { .. } => " Enter saves · Esc cancels ".cyan(),
        }
    } else if app.approval.is_some() {
        " y allow · n deny · Ctrl-C cancel ".yellow()
    } else if app.busy {
        " working · Esc cancels ".cyan()
    } else {
        " Enter sends · Alt+Enter new line ".dim()
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .padding(Padding::horizontal(1))
        .title(Line::from(vec![
            " girdle ".bold(),
            format!("· {} ", app.model).dim(),
        ]))
        .title_bottom(Line::from(status).right_aligned());
    let inner = block.inner(area);

    // Scroll so the cursor's row is visible.
    let visible = inner.height as usize;
    let (cursor_row, cursor_col) = layout.cursor;
    let first = (cursor_row + 1).saturating_sub(visible);

    let lines: Vec<Line> = layout
        .rows
        .iter()
        .enumerate()
        .skip(first)
        .take(visible)
        .map(|(row, text)| {
            let lead = if row == 0 {
                Span::from("› ").cyan().bold()
            } else {
                Span::from("  ")
            };
            Line::from(vec![lead, Span::from(text.as_str())])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines).block(block), area);

    // Show the terminal cursor in the input box unless a question or prompt is open.
    if app.approval.is_none() && app.auth_prompt.is_none() {
        let x = inner.x + 2 + cursor_col as u16;
        let y = inner.y + (cursor_row - first) as u16;
        frame.set_cursor_position(Position::new(x.min(inner.right().saturating_sub(1)), y));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Approval, ToolActivity};
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn render(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 12)).unwrap();
        terminal.draw(|frame| draw(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    fn tool(id: &str, summary: &str, state: ToolState) -> ToolActivity {
        ToolActivity {
            id: id.into(),
            summary: summary.into(),
            state,
        }
    }

    #[test]
    fn idle() {
        insta::assert_snapshot!(render(&App::new("claude-opus-5-5")));
    }

    #[test]
    fn streaming_with_tools() {
        let mut app = App::new("claude-opus-5-5");
        app.busy = true;
        app.live = "The build fails because `parse` returns a Result that is never \
                    handled. I'll fix the call site and run the tests again."
            .into();
        app.activity = vec![
            tool("1", "read src/main.rs", ToolState::Done),
            tool("2", "$ cargo build", ToolState::Failed),
            tool("3", "edit src/main.rs", ToolState::Running),
        ];
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn approval_prompt() {
        let mut app = App::new("claude-opus-5-5");
        app.busy = true;
        app.activity = vec![tool("1", "$ cargo test", ToolState::AwaitingApproval)];
        app.approval = Some(Approval {
            id: "1".into(),
            summary: "$ cargo test".into(),
        });
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn multi_line_input_grows_and_scrolls() {
        let mut app = App::new("claude-opus-5-5");
        app.on_paste(
            &(1..=8)
                .map(|n| format!("line {n}"))
                .collect::<Vec<_>>()
                .join("\n"),
        );
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn pasted_key_is_masked() {
        let mut app = App::new("claude-opus-5-5");
        app.auth_prompt = Some(AuthPrompt::PasteKey {
            provider: Some("openrouter".into()),
            input: crate::input::Input::default(),
        });
        app.on_paste("sk-or-v1-very-secret");
        let screen = render(&app);
        assert!(!screen.contains("secret"));
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn browser_login_shows_the_url() {
        let mut app = App::new("claude-opus-5-5");
        app.show_browser_login("https://openrouter.ai/auth?callback_url=x".into());
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn long_reply_scrolls_to_the_end() {
        let mut app = App::new("claude-opus-5-5");
        app.busy = true;
        app.live = (1..=20).map(|n| format!("line {n}\n")).collect();
        let screen = render(&app);
        assert!(screen.contains("line 20"));
        assert!(!screen.contains("line 1 "));
    }
}
