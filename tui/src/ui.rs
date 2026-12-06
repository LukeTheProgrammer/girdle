//! Draws the screen. [`draw`] fills the inline viewport: the live reply, the tool sidebar
//! and the input box. [`draw_fullscreen`] fills the whole terminal and adds the scrolling
//! conversation, with approvals and login prompts in a panel above the input box.
//!
//! Inline:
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
use ratatui::buffer::Buffer;
use ratatui::layout::{Constraint, Layout, Position, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Widget, Wrap};
use unicode_width::UnicodeWidthStr;

use crate::app::{App, AuthPrompt, ToolState};
use crate::complete;
use crate::history::{self, HistoryCell};
use crate::input::InputLayout;
use crate::text::sanitize;

/// Height of the approval panel in fullscreen mode, borders included.
const APPROVAL_HEIGHT: u16 = 5;
/// Height of the login panel in fullscreen mode, borders included.
const AUTH_HEIGHT: u16 = 7;
/// The most rows the model picker takes in fullscreen mode, borders included.
const MAX_PICKER_HEIGHT: u16 = 20;

/// The widest the command suggestions get.
const SUGGESTIONS_WIDTH: u16 = 72;

/// Width of the tool sidebar, border included.
pub const SIDEBAR_WIDTH: u16 = 34;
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
    } else if let Some(picker) = &app.picker {
        picker.render(frame, live);
    } else if app.approval.is_some() {
        draw_approval(frame, app, live);
    } else {
        draw_live(frame, app, live);
    }
    draw_sidebar(frame, app, sidebar);
    draw_input(frame, app, &layout, input);
    draw_suggestions(frame, app, input);
}

/// Draws the command suggestions just above the input box, over whatever is there.
fn draw_suggestions(frame: &mut Frame, app: &App, input: Rect) {
    let suggestions = app.suggestions();
    if suggestions.is_empty() {
        return;
    }
    let height = complete::height(&suggestions).min(input.y);
    let width = input.width.min(SUGGESTIONS_WIDTH);
    let area = Rect::new(input.x, input.y - height, width, height);
    let selected = app.selected_suggestion().min(suggestions.len() - 1);
    complete::render(frame, area, &suggestions, selected);
}

/// Draws the fullscreen layout:
///
/// ```text
/// conversation (scrolls)              │ Tools
/// › your message                      │ ✓ read src/main.rs
/// The reply so far...                 │
/// ╭ Allow this? (only when asked) ─────────────╮
/// ╰────────────────────────────────────────────╯
/// ╭ girdle · model ────────────────────────────╮
/// │ › your message                             │
/// ╰────────────────────────────────────────────╯
/// ```
pub fn draw_fullscreen(frame: &mut Frame, app: &App) {
    let area = frame.area();
    let layout = app
        .input
        .layout(area.width.saturating_sub(INPUT_CHROME) as usize);
    let input_rows = layout.rows.len().clamp(1, MAX_INPUT_ROWS);
    let input_height = input_rows as u16 + 2;
    let panel_height = if app.auth_prompt.is_some() {
        AUTH_HEIGHT
    } else if let Some(picker) = &app.picker {
        picker
            .wanted_height()
            .clamp(6, MAX_PICKER_HEIGHT)
            .min(area.height.saturating_sub(input_height + 3))
    } else if app.approval.is_some() {
        APPROVAL_HEIGHT
    } else {
        0
    };

    let [main, panel, input] = Layout::vertical([
        Constraint::Min(1),
        Constraint::Length(panel_height),
        Constraint::Length(input_height),
    ])
    .areas(area);
    let [conversation, sidebar] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(SIDEBAR_WIDTH)])
            .spacing(1)
            .areas(main);

    // A blank column on the left, matching the gap before the sidebar.
    let [_, conversation] =
        Layout::horizontal([Constraint::Length(1), Constraint::Min(1)]).areas(conversation);
    draw_conversation(frame, app, conversation);
    if app.auth_prompt.is_some() {
        draw_auth(frame, app, panel);
    } else if let Some(picker) = &app.picker {
        picker.render(frame, panel);
    } else if app.approval.is_some() {
        draw_approval(frame, app, panel);
    }
    draw_sidebar(frame, app, sidebar);
    draw_input(frame, app, &layout, input);
    draw_suggestions(frame, app, input);
}

/// Every finished message, then the reply as it streams. Follows the end unless the user
/// has scrolled up.
fn draw_conversation(frame: &mut Frame, app: &App, area: Rect) {
    let mut lines: Vec<Line> = app.log.iter().flat_map(HistoryCell::to_lines).collect();
    if !app.live.is_empty() {
        lines.extend(history::assistant_lines(&sanitize(&app.live)));
    }
    let mut lines = fill_backgrounds(lines, area.width);
    if app.live.is_empty() {
        if app.busy {
            lines.push(Line::from("Working…".dim().italic()));
        } else if lines.is_empty() {
            lines.push(Line::from(idle_hint(app).dim()));
        }
    }

    // Until the conversation starts, the banner sits in the middle of the pane.
    let only_banner = app.live.is_empty()
        && !app.busy
        && app
            .log
            .iter()
            .any(|cell| matches!(cell, HistoryCell::Banner { .. }))
        && app.log.iter().all(|cell| {
            matches!(
                cell,
                HistoryCell::Banner { .. } | HistoryCell::Notice(_) | HistoryCell::Warning(_)
            )
        });
    if only_banner {
        // The blank line that ends every cell is not part of what is seen.
        let shown = lines.len() - lines.iter().rev().take_while(|l| l.width() == 0).count();
        let height = Paragraph::new(lines[..shown].to_vec())
            .wrap(Wrap { trim: false })
            .line_count(area.width);
        let pad = (area.height as usize).saturating_sub(height) / 2;
        lines.splice(0..0, std::iter::repeat_n(Line::default(), pad));
    }

    let paragraph = Paragraph::new(lines).wrap(Wrap { trim: false });
    let max_scroll = paragraph
        .line_count(area.width)
        .saturating_sub(area.height as usize);
    app.max_scroll.set(max_scroll);
    let top = app.scroll.map_or(max_scroll, |top| top.min(max_scroll));
    let scroll = u16::try_from(top).unwrap_or(u16::MAX);
    frame.render_widget(paragraph.scroll((scroll, 0)), area);

    // Say there is more below while scrolled up.
    let below = max_scroll - top;
    if below > 0 && area.height > 0 {
        let note = Line::from(format!(" ↓ {below} more lines · PgDn ").black().on_yellow())
            .right_aligned();
        let row = Rect::new(area.x, area.bottom() - 1, area.width, 1);
        frame.render_widget(note, row);
    }
}

/// Wraps every line that has a background to `width` and pads each row with spaces, so the
/// background reaches the right edge instead of stopping where the text ends. Lines without
/// one are left for the paragraph to wrap. Text inside a background keeps one column clear
/// on each side, so wrapped rows stay inside the bubble.
pub fn fill_backgrounds(lines: Vec<Line<'static>>, width: u16) -> Vec<Line<'static>> {
    if width < 3 {
        return lines;
    }
    let mut out = Vec::with_capacity(lines.len());
    for line in lines {
        let Some(background) = line.style.bg else {
            out.push(line);
            continue;
        };
        let paragraph = Paragraph::new(line).wrap(Wrap { trim: false });
        let inner = width - 2;
        let height = u16::try_from(paragraph.line_count(inner).max(1)).unwrap_or(u16::MAX);
        let area = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(area);
        buf.set_style(area, Style::new().bg(background));
        paragraph.render(Rect::new(1, 0, inner, height), &mut buf);
        // The user's bubbles get a coloured bar down the left edge.
        if background == history::USER_BUBBLE {
            for y in 0..height {
                buf[(0, y)].set_symbol("▌").set_fg(history::USER_ACCENT);
            }
        }
        for y in 0..height {
            let mut spans: Vec<Span<'static>> = Vec::new();
            let mut x = 0;
            while x < width {
                let cell = &buf[(x, y)];
                let symbol = cell.symbol();
                let style = cell.style();
                match spans.last_mut() {
                    Some(last) if last.style == style => last.content.to_mut().push_str(symbol),
                    _ => spans.push(Span::styled(symbol.to_owned(), style)),
                }
                x += u16::try_from(symbol.width().max(1)).unwrap_or(1);
            }
            out.push(Line::from(spans));
        }
    }
    out
}

/// What to show when there is nothing else.
fn idle_hint(app: &App) -> &'static str {
    if app.authenticated {
        "Type a message and press Enter. Ctrl-C quits."
    } else {
        "No API key yet: type /login (OpenRouter, in the browser) or /auth."
    }
}

/// The reply as it streams, scrolled so the newest text is visible.
fn draw_live(frame: &mut Frame, app: &App, area: Rect) {
    let paragraph = if !app.live.is_empty() {
        Paragraph::new(sanitize(&app.live))
    } else if app.busy {
        Paragraph::new("Working…".dim().italic())
    } else {
        Paragraph::new(idle_hint(app).dim())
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
        AuthPrompt::PasteKey {
            provider, input, ..
        } => {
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
    let status = if app.picker.is_some() && app.auth_prompt.is_none() {
        " choosing a model · Esc cancels ".cyan()
    } else if let Some(prompt) = &app.auth_prompt {
        match prompt {
            AuthPrompt::BrowserLogin { .. } => " waiting for login · Esc cancels ".cyan(),
            AuthPrompt::PasteKey { .. } => " Enter saves · Esc cancels ".cyan(),
        }
    } else if app.approval.is_some() {
        " y allow · n deny · Ctrl-C cancel ".yellow()
    } else if app.busy {
        " working · Esc cancels ".cyan()
    } else {
        format!(" Enter sends · {} new line ", app.newline_key()).dim()
    };
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().dark_gray())
        .padding(Padding::horizontal(1))
        .title(Line::from(match &app.environment {
            Some(env) => vec![
                " girdle ".bold(),
                "· ".dim(),
                format!("{env} ").cyan().bold(),
                format!("· {} ", app.model).dim(),
            ],
            None => vec![" girdle ".bold(), format!("· {} ", app.model).dim()],
        }))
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
    if app.approval.is_none() && app.auth_prompt.is_none() && app.picker.is_none() {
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
            then_pick: false,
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

    fn render_fullscreen(app: &App) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 16)).unwrap();
        terminal.draw(|frame| draw_fullscreen(frame, app)).unwrap();
        terminal.backend().to_string()
    }

    fn conversation(app: &mut App) {
        for n in 1..=6 {
            app.on_agent_event(girdle_core::AgentEvent::TextDelta(format!(
                "reply line {n}\n"
            )));
        }
        app.on_agent_event(girdle_core::AgentEvent::TurnFinished);
        app.keep_history();
    }

    #[test]
    fn fullscreen_shows_the_conversation_and_follows_the_end() {
        let mut app = App::new("claude-opus-5-5");
        app.log.push(HistoryCell::User("explain the build".into()));
        conversation(&mut app);
        app.busy = true;
        app.live = "Streaming now".into();
        app.activity = vec![tool("1", "read Cargo.toml", ToolState::Done)];
        insta::assert_snapshot!(render_fullscreen(&app));
    }

    #[test]
    fn fullscreen_starts_with_the_banner() {
        let mut app = App::new("claude-opus-5-5");
        app.environment = Some("work".into());
        app.banner("v0.1.0 · work · claude-opus-5-5".into());
        app.keep_history();
        let mut terminal = Terminal::new(TestBackend::new(90, 22)).unwrap();
        terminal.draw(|frame| draw_fullscreen(frame, &app)).unwrap();
        insta::assert_snapshot!(terminal.backend().to_string());
    }

    #[test]
    fn fullscreen_scrolled_up_says_there_is_more() {
        let mut app = App::new("claude-opus-5-5");
        for _ in 0..4 {
            conversation(&mut app);
        }
        render_fullscreen(&app); // learns how far it can scroll
        app.scroll_by(-5);
        let screen = render_fullscreen(&app);
        assert!(screen.contains("↓ 5 more lines"));
        insta::assert_snapshot!(screen);
    }

    #[test]
    fn fullscreen_approval_opens_a_panel() {
        let mut app = App::new("claude-opus-5-5");
        app.log.push(HistoryCell::User("run the tests".into()));
        app.busy = true;
        app.activity = vec![tool("1", "$ cargo test", ToolState::AwaitingApproval)];
        app.approval = Some(Approval {
            id: "1".into(),
            summary: "$ cargo test".into(),
        });
        insta::assert_snapshot!(render_fullscreen(&app));
    }

    #[test]
    fn suggestions_appear_above_the_input() {
        let mut app = App::new("claude-opus-5-5");
        app.on_paste("/lo");
        insta::assert_snapshot!(render(&app));
    }

    #[test]
    fn fullscreen_suggestions_for_arguments() {
        let mut app = App::new("claude-opus-5-5");
        app.log.push(HistoryCell::User("hello".into()));
        app.on_paste("/auth g");
        insta::assert_snapshot!(render_fullscreen(&app));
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
