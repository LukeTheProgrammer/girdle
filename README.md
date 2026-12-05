# Girdle

A coding-agent harness with a terminal UI, written in Rust.

## Layout

- `core/` (`girdle-core`): the Messages API client (`anthropic`), the agent loop (`agent`),
  the `Tool` trait and the built-in tools (`tools`: read, write, edit, bash). No UI code.
- `tui/` (`girdle-tui`, binary `girdle`): the Ratatui front end. `app` holds the state and
  key handling, `ui` draws the viewport, `history` formats finished messages.

The agent runs on its own tokio task. The front end sends `UserCommand`s to it and receives
`AgentEvent`s back over `tokio::sync::mpsc` channels, so the two never share state.

## Run

```sh
export ANTHROPIC_API_KEY=...
cargo run -p girdle-tui
```

Girdle uses an inline viewport: the bottom 12 rows of the terminal show the streaming reply,
a tool sidebar and the input box, and finished messages are printed above it into normal
scrollback. Enter sends; Alt+Enter (or Shift+Enter, where the terminal reports it) starts
a new line, and pasted text keeps its line breaks. Esc or Ctrl-C stops the current turn,
including a running command; Ctrl-C when idle clears the input, then quits. Before every write, edit and bash call it asks
`Allow this?`: press `y` to allow, `n` or Esc to deny. Read runs without asking.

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

UI tests are [insta](https://insta.rs) snapshots in `tui/src/snapshots/`. After an intended
UI change, review and accept the new snapshots with `cargo insta review`
(`cargo install cargo-insta`), or rerun the tests with `INSTA_UPDATE=always`.
