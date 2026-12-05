# Girdle

A coding-agent harness with a terminal UI, written in Rust.

## Layout

- `core/` (`girdle-core`): event types, the `Tool` trait and the agent task. No UI code.
- `tui/` (`girdle-tui`, binary `girdle`): the terminal front end.

The agent runs on its own tokio task. The front end sends `UserCommand`s to it and receives
`AgentEvent`s back over `tokio::sync::mpsc` channels, so the two never share state.

## Run

```sh
cargo run -p girdle-tui
```

## Check

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```
