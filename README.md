# Girdle

A coding-agent harness with a terminal UI, written in Rust.

## Layout

- `core/` (`girdle-core`): the model clients (`anthropic` for the Messages API, `openai` for
  OpenAI-compatible chat completions, picked by `provider`), the agent loop (`agent`), the
  `Tool` trait and the built-in tools (`tools`: read, write, edit, bash). No UI code.
- `tui/` (`girdle-tui`, binary `girdle`): the Ratatui front end. `app` holds the state and
  key handling, `ui` draws the viewport, `history` formats finished messages.

The agent runs on its own tokio task. The front end sends `UserCommand`s to it and receives
`AgentEvent`s back over `tokio::sync::mpsc` channels, so the two never share state.

## Install

```sh
cargo install --path tui --root ~/.local
```

This builds a release binary at `~/.local/bin/girdle`; make sure `~/.local/bin` is on your
`PATH`. Run the same command again to update after pulling changes. To run from the source
tree without installing, use `cargo run -p girdle-tui`.

Girdle needs an API key for a model provider; see [Providers](#providers) and
[Where to put the key](#where-to-put-the-key).

## Run

```sh
girdle
```

Girdle uses an inline viewport: the bottom 12 rows of the terminal show the streaming reply,
a tool sidebar and the input box, and finished messages are printed above it into normal
scrollback. Enter sends; Alt+Enter (or Shift+Enter, where the terminal reports it) starts
a new line, and pasted text keeps its line breaks. Esc or Ctrl-C stops the current turn,
including a running command; Ctrl-C when idle clears the input, then quits. Before every write, edit and bash call it asks
`Allow this?`: press `y` to allow, `n` or Esc to deny. Read runs without asking.

### Sessions

Every conversation is saved as it happens, one JSON Lines file per session in
`~/.local/share/girdle/sessions` (or `$GIRDLE_HOME/sessions`). Each line is one message, and
lines are only ever appended.

```sh
girdle --sessions            # list saved sessions, newest first
girdle --continue            # continue the latest session started in this directory
girdle --resume <id>         # continue a session by id or file path
girdle --no-save             # do not save this session
```

### Long conversations

Requests turn on the API's server-side compaction. Once a request's input reaches
`GIRDLE_COMPACT_AT` tokens (default 150,000), the API summarizes the earlier conversation
into a `compaction` block and works from that summary afterwards. The TUI notes when this
happens. The full history is still saved to the session file.

Compaction is a Messages API feature, so it only happens with the Anthropic provider. With
an OpenAI-compatible provider the whole conversation is sent every time, up to the model's
context window.

## Providers

Girdle talks to either the Anthropic Messages API or any OpenAI-compatible chat-completions
API (OpenRouter, OpenAI, Groq, Gemini's OpenAI endpoint, Ollama, ...). Settings come from the
environment, or from a `.env` file in the current directory or a parent; variables already
set in the environment win over the file. `.env` is in `.gitignore`: never commit it.

### Where to put the key

A `.env` is only found in the directory Girdle starts in or a parent, so a key kept in the
repository works only when you run Girdle there. To use `girdle` in any project, keep the
settings in one private file and load it from your shell:

```sh
mkdir -p ~/.config/girdle
$EDITOR ~/.config/girdle/.env      # e.g. OPENROUTER_API_KEY=sk-or-v1-your-key-here
chmod 600 ~/.config/girdle/.env
```

Then add this line to `~/.bashrc` (or your shell's equivalent) and open a new shell:

```sh
[ -f ~/.config/girdle/.env ] && { set -a; . ~/.config/girdle/.env; set +a; }
```

`set -a` exports every variable the file sets, so the lines need no `export` prefix. The key
is then in the environment of every program started from that shell, not only Girdle.

The provider is picked like this:

1. `GIRDLE_PROVIDER`, if set: `openrouter`, `anthropic`, `openai` or `openai-compatible`.
2. Otherwise OpenRouter, if `OPENROUTER_API_KEY` is set.
3. Otherwise Anthropic, if `ANTHROPIC_API_KEY` is set.

### OpenRouter (default when its key is set)

```sh
# .env
OPENROUTER_API_KEY=sk-or-v1-your-key-here
# Optional:
# GIRDLE_MODEL=baidu/ernie-5.5-flash-preview:free
# GIRDLE_APP_URL=https://example.com/your-app   # sent as HTTP-Referer
```

Requests go to `https://openrouter.ai/api/v1` with the header `X-Title: Girdle`.

The default model is `nvidia/nemotron-3-ultra-550b-a55b:free`: a free model with reliable
tool calling (550B-parameter MoE, 1M-token context). Free models are rate-limited and come
and go. To pick another, list the free models that support tools:

```sh
curl -s https://openrouter.ai/api/v1/models | jq -r '.data[]
  | select((.id | endswith(":free")) and (.supported_parameters | index("tools")))
  | .id'
```

and set `GIRDLE_MODEL` to one of them. `baidu/ernie-5.5-flash-preview:free` also passed the
live tool-call test below. Paid models work the same way, without the `:free` suffix.

### Anthropic

```sh
# .env
ANTHROPIC_API_KEY=sk-ant-your-key-here
```

The default model is `claude-opus-5-5`. If both keys are set, add
`GIRDLE_PROVIDER=anthropic` to use this one.

### Other OpenAI-compatible APIs

```sh
# OpenAI
GIRDLE_PROVIDER=openai
OPENAI_API_KEY=sk-your-key-here
GIRDLE_MODEL=gpt-model-id

# Anything else: give the base URL (including /v1 or similar) and, if needed, a key
GIRDLE_PROVIDER=openai-compatible
GIRDLE_BASE_URL=http://localhost:11434/v1     # Ollama
GIRDLE_MODEL=qwen3:32b
# GIRDLE_API_KEY=your-key-here
```

`GIRDLE_MODEL` is required for these, since there is no sensible default.

### Settings

- `GIRDLE_PROVIDER`: `openrouter`, `anthropic`, `openai` or `openai-compatible`
- `GIRDLE_BASE_URL`: API base URL, for any provider
- `GIRDLE_API_KEY`: API key, overriding the provider's own variable
- `GIRDLE_MODEL`: model id (default: the provider's default, see above)
- `GIRDLE_MAX_TOKENS`: longest reply in tokens (default 64000 for Anthropic, 32000 otherwise)
- `GIRDLE_EFFORT`: `low`, `medium`, `high`, `xhigh` or `max` (default `high`; Anthropic only)
- `GIRDLE_COMPACT_AT`: input tokens at which older context is summarized (default 150000,
  minimum 50000)
- `GIRDLE_HOME`: where sessions are saved (default `~/.local/share/girdle`)
- `ANTHROPIC_BASE_URL`: API base URL (default `https://api.anthropic.com`)

## Check

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

To check a provider for real (it needs network access and a key; it is ignored by default):

```sh
set -a; . ./.env; set +a
cargo test -p girdle-core --test live_provider -- --ignored --nocapture
```

UI tests are [insta](https://insta.rs) snapshots in `tui/src/snapshots/`. After an intended
UI change, review and accept the new snapshots with `cargo insta review`
(`cargo install cargo-insta`), or rerun the tests with `INSTA_UPDATE=always`.
