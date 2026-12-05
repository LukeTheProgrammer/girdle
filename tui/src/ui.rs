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

use crate::app::{App, ToolState};

/// Width of the tool sidebar, border included.
const SIDEBAR_WIDTH: u16 = 34;
/// Height of the input box, borders included.
const INPUT_HEIGHT: u16 = 3;

pub fn draw(frame: &mut Frame, app: &App) {
    let [main, input] = Layout::vertical([Constraint::Min(1), Constraint::Length(INPUT_HEIGHT)])
        .areas(frame.area());
    let [live, sidebar] =
        Layout::horizontal([Constraint::Min(20), Constraint::Length(SIDEBAR_WIDTH)])
            .spacing(1)
            .areas(main);

    if app.approval.is_some() {
        draw_approval(frame, app, live);
    } else {
        draw_live(frame, app, live);
    }
    draw_sidebar(frame, app, sidebar);
    draw_input(frame, app, input);
}

/// The reply as it streams, scrolled so the newest text is visible.
fn draw_live(frame: &mut Frame, app: &App, area: Rect) {
    let paragraph = if !app.live.is_empty() {
        Paragraph::new(app.live.as_str())
    } else if app.busy {
        Paragraph::new("Working…".dim().italic())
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
                Span::from(tool.summary.as_str()),
            ])
        })
        .collect();
    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_input(frame: &mut Frame, app: &App, area: Rect) {
    let status = if app.approval.is_some() {
        " waiting for approval ".yellow()
    } else if app.busy {
        " working ".cyan()
    } else {
        " ready ".dim()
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

    let prompt = Span::from("› ").cyan().bold();
    let prompt_width = prompt.width() as u16;
    frame.render_widget(
        Paragraph::new(Line::from(vec![prompt, app.input.text().into()])).block(block),
        area,
    );

    // Show the terminal cursor in the input box unless a question is open.
    if app.approval.is_none() {
        let before = Span::from(app.input.before_cursor()).width() as u16;
        let x = (inner.x + prompt_width + before).min(inner.right().saturating_sub(1));
        frame.set_cursor_position(Position::new(x, inner.y));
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
    fn long_reply_scrolls_to_the_end() {
        let mut app = App::new("claude-opus-5-5");
        app.busy = true;
        app.live = (1..=20).map(|n| format!("line {n}\n")).collect();
        let screen = render(&app);
        assert!(screen.contains("line 20"));
        assert!(!screen.contains("line 1 "));
    }
}
