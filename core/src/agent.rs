//! The agent task and the handle a front end uses to talk to it.
//!
//! This is a stub: it echoes each message back as a stream of text deltas so the channel
//! wiring can be exercised before the Messages client and tools exist.

use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::event::{AgentEvent, UserCommand};

/// How many messages each channel buffers before the sender waits.
const CHANNEL_CAPACITY: usize = 64;

/// The front end's side of a running agent.
pub struct AgentHandle {
    /// Send commands to the agent.
    pub commands: mpsc::Sender<UserCommand>,
    /// Receive events from the agent.
    pub events: mpsc::Receiver<AgentEvent>,
    /// The agent task. It ends after [`UserCommand::Shutdown`] or when `commands` is dropped.
    pub task: JoinHandle<()>,
}

/// Starts the agent on its own tokio task and returns the channels to talk to it.
///
/// Must be called from inside a tokio runtime.
pub fn spawn_agent() -> AgentHandle {
    let (command_tx, command_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let (event_tx, event_rx) = mpsc::channel(CHANNEL_CAPACITY);
    let task = tokio::spawn(run(command_rx, event_tx));

    AgentHandle {
        commands: command_tx,
        events: event_rx,
        task,
    }
}

/// The agent's main loop: wait for a command, act on it, report events.
async fn run(mut commands: mpsc::Receiver<UserCommand>, events: mpsc::Sender<AgentEvent>) {
    while let Some(command) = commands.recv().await {
        match command {
            UserCommand::Submit(text) => {
                if reply(&text, &events).await.is_err() {
                    // The front end dropped its receiver, so nobody is listening.
                    break;
                }
            }
            // No tool ever asks for approval yet, so there is nothing to approve or deny.
            UserCommand::Approve(_) | UserCommand::Deny(_) => {}
            UserCommand::Shutdown => break,
        }
    }
}

/// Stub reply: echoes the user's text back one word at a time.
async fn reply(
    text: &str,
    events: &mpsc::Sender<AgentEvent>,
) -> Result<(), mpsc::error::SendError<AgentEvent>> {
    events
        .send(AgentEvent::TextDelta("You said:".to_owned()))
        .await?;
    for word in text.split_whitespace() {
        events
            .send(AgentEvent::TextDelta(format!(" {word}")))
            .await?;
    }
    events.send(AgentEvent::TurnFinished).await
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Collects events until the end of the turn.
    async fn collect_turn(events: &mut mpsc::Receiver<AgentEvent>) -> Vec<AgentEvent> {
        let mut turn = Vec::new();
        while let Some(event) = events.recv().await {
            let finished = event == AgentEvent::TurnFinished;
            turn.push(event);
            if finished {
                break;
            }
        }
        turn
    }

    #[tokio::test]
    async fn submit_streams_a_reply_then_finishes_the_turn() {
        let mut agent = spawn_agent();
        agent
            .commands
            .send(UserCommand::Submit("hello there".into()))
            .await
            .unwrap();

        let turn = collect_turn(&mut agent.events).await;

        assert_eq!(
            turn,
            vec![
                AgentEvent::TextDelta("You said:".into()),
                AgentEvent::TextDelta(" hello".into()),
                AgentEvent::TextDelta(" there".into()),
                AgentEvent::TurnFinished,
            ]
        );
    }

    #[tokio::test]
    async fn shutdown_ends_the_task() {
        let agent = spawn_agent();
        agent.commands.send(UserCommand::Shutdown).await.unwrap();
        agent.task.await.unwrap();
    }

    #[tokio::test]
    async fn dropping_the_command_sender_ends_the_task() {
        let AgentHandle { commands, task, .. } = spawn_agent();
        drop(commands);
        task.await.unwrap();
    }
}
