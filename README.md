# Girdle

A coding-agent harness with a terminal UI, written in Rust.

## Layout

- `core/` (`girdle-core`): the Messages API client (`anthropic`), the agent loop (`agent`),
  the `Tool` trait and the built-in tools (`tools`: read, write, edit, bash). No UI code.
- `tui/` (`girdle-tui`, binary `girdle`): the terminal front end.

The agent runs on its own tokio task. The front end sends `UserCommand`s to it and receives
`AgentEvent`s back over `tokio::sync::mpsc` channels, so the two never share state.

## Run

```sh
export ANTHROPIC_API_KEY=...
cargo run -p girdle-tui
```

The REPL asks `Allow? [y/N]` before every write, edit and bash call; read runs without asking.

Optional settings:

- `GIRDLE_MODEL`: model id (default `claude-opus-5-5`)
- `GIRDLE_EFFORT`: `low`, `medium`, `high`, `xhigh` or `max` (default `high`)
- `ANTHROPIC_BASE_URL`: API base URL (default `https://api.anthropic.com`)

## Check

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```
