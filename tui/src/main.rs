//! Girdle's terminal front end.
//!
//! It uses an inline viewport: a small fixed-height area at the bottom of the terminal shows
//! what is still changing (the streaming reply, the tool sidebar, the input box), and every
//! finished message is printed above it into the terminal's normal scrollback.

mod app;
mod history;
mod input;
mod ui;

use std::process::ExitCode;
use std::time::Duration;

use crossterm::event::{self, Event};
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

    let mut terminal = match ratatui::try_init_with_options(TerminalOptions {
        viewport: Viewport::Inline(VIEWPORT_HEIGHT),
    }) {
        Ok(terminal) => terminal,
        Err(err) => {
            ratatui::restore();
            eprintln!("girdle: cannot set up the terminal: {err}");
            return ExitCode::FAILURE;
        }
    };
    let result = run(&mut terminal, app, agent).await;
    // Clear the viewport so the shell prompt comes back below the conversation.
    let _ = terminal.clear();
    ratatui::restore();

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
            Some(event) = agent.events.recv() => app.on_agent_event(event),
            key = keys.recv() => match key {
                Some(Ok(Event::Key(key))) => {
                    let Some(action) = app.on_key(key) else { continue };
                    let command = match action {
                        Action::Quit => break,
                        Action::Submit(text) => UserCommand::Submit(text),
                        Action::Approve(id) => UserCommand::Approve(id),
                        Action::Deny(id) => UserCommand::Deny(id),
                    };
                    if agent.commands.send(command).await.is_err() {
                        break; // the agent task has stopped
                    }
                }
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
