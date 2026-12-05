//! Girdle's terminal front end.
//!
//! It uses an inline viewport: a small fixed-height area at the bottom of the terminal shows
//! what is still changing (the streaming reply, the tool sidebar, the input box), and every
//! finished message is printed above it into the terminal's normal scrollback.

mod app;
mod history;
mod input;
mod text;
mod ui;

use std::io::stdout;
use std::process::ExitCode;
use std::time::Duration;

use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use crossterm::execute;
use girdle_core::anthropic::Client;
use girdle_core::{AgentConfig, AgentHandle, UserCommand, spawn_agent, tools};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use ratatui::{DefaultTerminal, TerminalOptions, Viewport};
use tokio::sync::mpsc;

use app::{Action, App};

/// Rows the inline viewport takes at the bottom of the terminal.
const VIEWPORT_HEIGHT: u16 = 12;

#[tokio::main]
async fn main() -> ExitCode {
    // Check the setup before taking over the terminal, so errors print normally.
    let client = match Client::from_env() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("girdle: {err}");
            return ExitCode::FAILURE;
        }
    };
    let config = AgentConfig::from_env();
    let app = App::new(config.model.clone());
    let agent = spawn_agent(client, config, tools::default_tools());

    let result = match TerminalGuard::new() {
        Ok((guard, mut terminal)) => {
            let result = run(&mut terminal, app, agent).await;
            // Clear the viewport so the shell prompt comes back below the conversation.
            let _ = terminal.clear();
            drop(guard);
            result
        }
        Err(err) => Err(std::io::Error::other(format!(
            "cannot set up the terminal: {err}"
        ))),
    };

    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("girdle: {err}");
            ExitCode::FAILURE
        }
    }
}

/// The event loop: redraw, then wait for either a key press or an agent event.
async fn run(
    terminal: &mut DefaultTerminal,
    mut app: App,
    mut agent: AgentHandle,
) -> std::io::Result<()> {
    let mut keys = spawn_key_reader();

    loop {
        print_history(terminal, &mut app)?;
        terminal.draw(|frame| ui::draw(frame, &app))?;

        tokio::select! {
            event = agent.events.recv() => match event {
                Some(event) => app.on_agent_event(event),
                // The agent task ended without being asked to, which means it panicked.
                None => {
                    print_history(terminal, &mut app)?;
                    return Err(std::io::Error::other("the agent stopped unexpectedly"));
                }
            },
            key = keys.recv() => match key {
                Some(Ok(Event::Key(key))) => {
                    let Some(action) = app.on_key(key) else { continue };
                    let command = match action {
                        Action::Quit => break,
                        Action::Submit(text) => UserCommand::Submit(text),
                        Action::Approve(id) => UserCommand::Approve(id),
                        Action::Deny(id) => UserCommand::Deny(id),
                        Action::Cancel => UserCommand::Cancel,
                    };
                    if agent.commands.send(command).await.is_err() {
                        break; // the agent task has stopped
                    }
                }
                Some(Ok(Event::Paste(text))) => app.on_paste(&text),
                // Resizes are handled by the next draw; other events are not used.
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(err),
                None => break,
            },
        }
    }

    print_history(terminal, &mut app)?;
    // Ignore the errors: the agent may already have stopped, which is what we want.
    let _ = agent.commands.send(UserCommand::Shutdown).await;
    let _ = agent.task.await;
    Ok(())
}

/// Puts the terminal back the way it was when dropped, and on a panic.
///
/// Ratatui's init already installs a panic hook that leaves raw mode. This adds bracketed
/// paste mode, which must be turned off too, and covers early returns through `Drop`.
struct TerminalGuard;

impl TerminalGuard {
    fn new() -> std::io::Result<(TerminalGuard, DefaultTerminal)> {
        // Made first, so a failure below still restores whatever was already changed.
        let guard = TerminalGuard;
        let terminal = ratatui::try_init_with_options(TerminalOptions {
            viewport: Viewport::Inline(VIEWPORT_HEIGHT),
        })?;

        // Paste arrives as one event instead of keystrokes, so a newline in it doesn't send.
        execute!(stdout(), EnableBracketedPaste)?;
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let _ = execute!(stdout(), DisableBracketedPaste);
            previous_hook(info);
        }));
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        let _ = execute!(stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
}

/// Reads terminal events on a separate thread and forwards them over a channel.
///
/// This polls with a short timeout instead of using crossterm's `EventStream`, because the
/// stream holds the terminal input lock while it waits. Ratatui needs that lock to ask the
/// terminal for the cursor position when the window is resized, and would time out.
fn spawn_key_reader() -> mpsc::Receiver<std::io::Result<Event>> {
    let (tx, rx) = mpsc::channel(64);
    std::thread::spawn(move || {
        loop {
            match event::poll(Duration::from_millis(50)) {
                Ok(true) => {
                    if tx.blocking_send(event::read()).is_err() {
                        return; // the event loop has ended
                    }
                }
                Ok(false) if tx.is_closed() => return,
                Ok(false) => {}
                Err(err) => {
                    let _ = tx.blocking_send(Err(err));
                    return;
                }
            }
        }
    });
    rx
}

/// Writes finished cells above the viewport, into the terminal's scrollback.
fn print_history(terminal: &mut DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    let width = terminal.size()?.width;
    for cell in app.take_history() {
        let paragraph = Paragraph::new(cell.to_lines()).wrap(Wrap { trim: false });
        let height = u16::try_from(paragraph.line_count(width)).unwrap_or(u16::MAX);
        terminal.insert_before(height, |buf| paragraph.render(buf.area, buf))?;
    }
    Ok(())
}
