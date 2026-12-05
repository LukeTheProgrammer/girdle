//! Girdle's terminal front end.
//!
//! For now this is a plain line-based REPL: each line you type is sent to the agent, its reply
//! streams to the terminal, and tool calls that need approval ask `Allow? [y/N]`.
//! The Ratatui interface replaces this later.

use std::io::Write;
use std::process::ExitCode;

use girdle_core::anthropic::Client;
use girdle_core::{AgentConfig, AgentEvent, UserCommand, spawn_agent, tools};
use tokio::io::{AsyncBufReadExt, BufReader, Lines, Stdin};

type Input = Lines<BufReader<Stdin>>;

#[tokio::main]
async fn main() -> ExitCode {
    let client = match Client::from_env() {
        Ok(client) => client,
        Err(err) => {
            eprintln!("girdle: {err}");
            return ExitCode::FAILURE;
        }
    };
    let config = AgentConfig::from_env();
    println!(
        "Girdle ({}, effort {}). Type a message, or Ctrl-D to quit.",
        config.model, config.effort
    );

    match repl(client, config).await {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("girdle: {err}");
            ExitCode::FAILURE
        }
    }
}

async fn repl(client: Client, config: AgentConfig) -> std::io::Result<()> {
    let mut agent = spawn_agent(client, config, tools::default_tools());
    let mut input = BufReader::new(tokio::io::stdin()).lines();

    prompt("> ")?;
    while let Some(line) = input.next_line().await? {
        let line = line.trim();
        if line.is_empty() {
            prompt("> ")?;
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

        // Show this turn's events until the agent says it is done.
        while let Some(event) = agent.events.recv().await {
            match event {
                AgentEvent::TextDelta(text) => {
                    print!("{text}");
                    std::io::stdout().flush()?;
                }
                AgentEvent::ToolStart { name, input, .. } => {
                    println!("\n[{name}] {input}");
                }
                AgentEvent::ToolEnd {
                    output, is_error, ..
                } => {
                    let label = if is_error { "error" } else { "ok" };
                    println!("[{label}] {}", preview(&output));
                }
                AgentEvent::ApprovalNeeded { id, summary, .. } => {
                    let allowed = ask_approval(&mut input, &summary).await?;
                    let answer = if allowed {
                        UserCommand::Approve(id)
                    } else {
                        UserCommand::Deny(id)
                    };
                    if agent.commands.send(answer).await.is_err() {
                        break;
                    }
                }
                AgentEvent::Error(message) => {
                    eprintln!("\n[error] {message}");
                    break;
                }
                AgentEvent::TurnFinished => {
                    println!();
                    break;
                }
            }
        }
        prompt("> ")?;
    }

    // Ignore the errors: the agent may already have stopped, which is what we want.
    let _ = agent.commands.send(UserCommand::Shutdown).await;
    let _ = agent.task.await;
    Ok(())
}

/// Asks whether to run a tool call. Anything but `y` or `yes` is a no.
async fn ask_approval(input: &mut Input, summary: &str) -> std::io::Result<bool> {
    println!("  {summary}");
    prompt("  Allow? [y/N] ")?;
    let answer = input.next_line().await?.unwrap_or_default();
    Ok(matches!(answer.trim().to_lowercase().as_str(), "y" | "yes"))
}

/// The first few lines of a tool's output.
fn preview(output: &str) -> String {
    const MAX_LINES: usize = 8;
    let lines: Vec<&str> = output.lines().collect();
    if lines.len() <= MAX_LINES {
        return output.trim_end().to_owned();
    }
    format!(
        "{}\n... ({} more lines)",
        lines[..MAX_LINES].join("\n"),
        lines.len() - MAX_LINES
    )
}

fn prompt(text: &str) -> std::io::Result<()> {
    let mut out = std::io::stdout();
    write!(out, "{text}")?;
    out.flush()
}
