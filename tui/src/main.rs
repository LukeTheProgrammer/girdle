//! Girdle's terminal front end.
//!
//! For now this is a plain line-based stub that proves the wiring to `girdle-core`:
//! each line you type is sent to the agent, and its events are printed as they arrive.
//! The Ratatui interface replaces this later.

use std::io::Write;

use girdle_core::{AgentEvent, UserCommand, spawn_agent};
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::main]
async fn main() -> std::io::Result<()> {
    let mut agent = spawn_agent();
    let mut lines = BufReader::new(tokio::io::stdin()).lines();

    println!("Girdle (stub). Type a message, or Ctrl-D to quit.");
    prompt()?;

    while let Some(line) = lines.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            prompt()?;
            continue;
        }

        if agent
            .commands
            .send(UserCommand::Submit(line.to_owned()))
            .await
            .is_err()
        {
            eprintln!("The agent stopped.");
            break;
        }

        // Print this turn's events until the agent says it is done.
        while let Some(event) = agent.events.recv().await {
            if render(&event)? {
                break;
            }
        }
        prompt()?;
    }

    // Ignore the error: the agent may already have stopped, which is what we want.
    let _ = agent.commands.send(UserCommand::Shutdown).await;
    let _ = agent.task.await;
    Ok(())
}

/// Prints one event. Returns `true` when the event ends the turn.
fn render(event: &AgentEvent) -> std::io::Result<bool> {
    let mut out = std::io::stdout();
    match event {
        AgentEvent::TextDelta(text) => {
            write!(out, "{text}")?;
            out.flush()?;
        }
        AgentEvent::ToolStart { name, input, .. } => println!("\n[tool] {name} {input}"),
        AgentEvent::ToolEnd {
            output, is_error, ..
        } => {
            let label = if *is_error { "error" } else { "done" };
            println!("[{label}] {output}");
        }
        AgentEvent::ApprovalNeeded { name, summary, .. } => {
            println!("\n[approval needed] {name}: {summary}");
        }
        AgentEvent::Error(message) => {
            eprintln!("\n[error] {message}");
            return Ok(true);
        }
        AgentEvent::TurnFinished => {
            println!();
            return Ok(true);
        }
    }
    Ok(false)
}

fn prompt() -> std::io::Result<()> {
    let mut out = std::io::stdout();
    write!(out, "> ")?;
    out.flush()
}
