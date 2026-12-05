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
./install.sh
```

This runs `cargo install --locked --path tui --root ~/.local`, which builds a release binary
at `~/.local/bin/girdle` (cargo warns if `~/.local/bin` is not on your `PATH`). Set `PREFIX` to
install elsewhere (the binary goes to `$PREFIX/bin`); extra arguments are passed to
`cargo install`. Run it again to update after pulling changes. To run from the source
tree without installing, use `cargo run -p girdle-tui`.

Girdle needs an API key for a model provider; see [API keys](#api-keys) and
[Providers](#providers).

## Run

```sh
girdle
```

Girdle takes over the whole terminal while it runs. The conversation scrolls in the main
pane, with a sidebar listing tool calls and the input box at the bottom. Page Up and Page Down
(or the arrow keys, or the mouse wheel in most terminals) scroll back through the
conversation; sending a message jumps back to the end. Enter sends; Alt+Enter (or
Shift+Enter, where the terminal reports it) starts a new line, and pasted text keeps its line
breaks. Esc or Ctrl-C stops the current turn, including a running command; Ctrl-C when idle
clears the input, then quits. Before every write, edit and bash call it asks `Allow this?`:
press `y` to allow, `n` or Esc to deny. Read runs without asking inside the working
directory, and asks for files outside it.

Type `/model` to see the current model, `/model <model>` to switch models for the rest of the
session (for example `/model baidu/ernie-5.5-flash-preview:free`), or `/model <model>
<provider>` to switch provider too (for example `/model claude-opus-5-5 anthropic`); the
provider's key must be stored (see [API keys](#api-keys)) or set in the environment. To
change the model for new sessions, see [Choosing a model](#choosing-a-model).

`girdle --inline` uses only the bottom 12 rows of the terminal instead: they show the
streaming reply, the tool sidebar and the input box, and finished messages are printed above
into the terminal's normal scrollback, where they stay after Girdle exits.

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

## API keys

The easiest way is to log in from inside Girdle:

- `/login`: log in to OpenRouter in your browser. Girdle opens the OpenRouter sign-in page,
  waits for it on a temporary `localhost` port (OAuth with PKCE), and receives a new
  OpenRouter API key for your account.
- `/auth` or `/auth <provider>`: paste a key for `openrouter`, `anthropic`, `openai` or
  `openai-compatible` into a masked prompt. Without a provider, an `sk-ant-` key is saved
  for Anthropic and anything else for OpenRouter.
- `/auth status`: show which keys are stored, where, and which one is in use.
- `/logout [provider]`: delete the stored key for one provider, or all of them.

The same is available from the shell:

```sh
girdle auth login                         # browser login to OpenRouter
girdle auth set [provider]                # masked prompt for a key
girdle auth set openrouter --stdin < key  # read the key from stdin (e.g. a password manager)
girdle auth status
girdle auth delete [provider]
```

Keys are stored in the OS keyring (Secret Service on Linux, Keychain on macOS, Credential
Manager on Windows) under the service name `girdle`. If no keyring is available, for example
on a headless server, they go to `~/.local/share/girdle/credentials.json` (or
`$GIRDLE_HOME/credentials.json`) instead, created readable by you only; Girdle refuses to
read that file if its permissions are looser.

Keys never enter the conversation, the transcript or the session files. Girdle also keeps
them away from the model: the `bash` tool runs without the provider key variables in its
environment, the file tools refuse to touch Girdle's credential files and other well-known
secret locations (`~/.ssh`, `~/.aws`, `~/.gnupg`, ...), reading a file outside the working
directory asks for approval, and any copy of an active key in tool output or error messages
is replaced with `[REDACTED]`.

### Environment variables

Keys in environment variables still work, and they win over stored keys:
`OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, or `GIRDLE_API_KEY` for any
provider. Girdle no longer reads `.env` files. If you used to load a `.env` from your shell
profile, move the key into the keyring and drop that line:

```sh
girdle auth set openrouter          # paste the key
# then remove the line that loads it from ~/.bashrc, and open a new shell
```

## Providers

Girdle talks to either the Anthropic Messages API or any OpenAI-compatible chat-completions
API (OpenRouter, OpenAI, Groq, Gemini's OpenAI endpoint, Ollama, ...).

The provider is picked like this:

1. `GIRDLE_PROVIDER`, if set: `openrouter`, `anthropic`, `openai` or `openai-compatible`.
2. Otherwise OpenRouter, if `OPENROUTER_API_KEY` is set, then Anthropic, if
   `ANTHROPIC_API_KEY` is set.
3. Otherwise the first stored key, in the order OpenRouter, Anthropic, OpenAI.
4. With no key at all, Girdle still starts and asks you to run `/login` or `/auth`.

### OpenRouter (the default)

Run `/login` (or `girdle auth login`), or store a key you already have with `/auth
openrouter`. Optional settings:

```sh
# GIRDLE_MODEL=baidu/ernie-5.5-flash-preview:free
# GIRDLE_APP_URL=https://example.com/your-app   # sent as HTTP-Referer
```

Requests go to `https://openrouter.ai/api/v1` with the header `X-Title: Girdle`.

The default model is `nvidia/nemotron-3-ultra-550b-a55b:free`: a free model with reliable
tool calling (550B-parameter MoE, 1M-token context). Free models are rate-limited and come
and go; `girdle model list` shows the current ones (see [Choosing a model](#choosing-a-model)).
`baidu/ernie-5.5-flash-preview:free` also passed the live tool-call test below. Paid models
work the same way, without the `:free` suffix.

### Anthropic

Store the key with `/auth anthropic` (or `girdle auth set anthropic`). The default model is
`claude-opus-5-5`. If you also have an OpenRouter key, set `GIRDLE_PROVIDER=anthropic` to
use this one (or `girdle model set claude-opus-5-5 --provider anthropic`).

### Other OpenAI-compatible APIs

```sh
# OpenAI: store the key with `girdle auth set openai`, then
export GIRDLE_PROVIDER=openai
export GIRDLE_MODEL=gpt-model-id

# Anything else: give the base URL (including /v1 or similar); store a key with
# `girdle auth set openai-compatible` if the server needs one
export GIRDLE_PROVIDER=openai-compatible
export GIRDLE_BASE_URL=http://localhost:11434/v1     # Ollama
export GIRDLE_MODEL=qwen3:32b
```

`GIRDLE_MODEL` is required for these, since there is no sensible default.

## Choosing a model

```sh
girdle model                                   # the model and provider Girdle will use, and why
girdle model list                              # free OpenRouter models with tool calling
girdle model list --all                        # ...paid ones too
girdle model set <model> [--provider <name>]   # save the default in ~/.girdle/settings.json
girdle model unset                             # remove the saved default
girdle --model <model> [--provider <name>]     # this run only
```

Inside Girdle, `/model` does the same for the current session.

## Settings file

`~/.girdle/settings.json` (or the file `GIRDLE_SETTINGS` names) holds your defaults. Every
field is optional:

```json
{
  "provider": "openrouter",
  "model": "baidu/ernie-5.5-flash-preview:free",
  "base_url": "https://openrouter.ai/api/v1",
  "max_tokens": 32000,
  "effort": "high",
  "compact_at": 150000,
  "app_url": "https://example.com/your-app"
}
```

Each field matches the environment variable of the same name in [All settings](#all-settings) (`model` is
`GIRDLE_MODEL`, and so on). Command-line options win over environment variables, which win
over the file. Unknown fields are an error, so a typo does not go unnoticed. API keys never go
in this file; use `girdle auth` or environment variables. The file tools refuse to read or
change `~/.girdle`, since its settings decide where your key is sent.

### All settings

- `GIRDLE_PROVIDER`: `openrouter`, `anthropic`, `openai` or `openai-compatible`
- `GIRDLE_BASE_URL`: API base URL, for any provider
- `GIRDLE_API_KEY`: API key, overriding stored keys and the provider's own variable
- `GIRDLE_MODEL`: model id (default: the provider's default, see above)
- `GIRDLE_MAX_TOKENS`: longest reply in tokens (default 64000 for Anthropic, 32000 otherwise)
- `GIRDLE_EFFORT`: `low`, `medium`, `high`, `xhigh` or `max` (default `high`; Anthropic only)
- `GIRDLE_COMPACT_AT`: input tokens at which older context is summarized (default 150000,
  minimum 50000)
- `GIRDLE_HOME`: where sessions are saved (default `~/.local/share/girdle`)
- `GIRDLE_SETTINGS`: the settings file (default `~/.girdle/settings.json`)
- `ANTHROPIC_BASE_URL`: API base URL (default `https://api.anthropic.com`)

## Check

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets
cargo test --workspace
```

To check a provider for real (it needs network access and a key in the environment; it is
ignored by default):

```sh
export OPENROUTER_API_KEY=...   # or read it from your password manager
cargo test -p girdle-core --test live_provider -- --ignored --nocapture
```

UI tests are [insta](https://insta.rs) snapshots in `tui/src/snapshots/`. After an intended
UI change, review and accept the new snapshots with `cargo insta review`
(`cargo install cargo-insta`), or rerun the tests with `INSTA_UPDATE=always`.
