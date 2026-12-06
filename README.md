# Girdle

A coding-agent harness with a terminal UI, written in Rust.

![Girdle's start-up banner](https://github.com/user-attachments/assets/75c6b622-ebfd-4e04-a1d5-8acb93d90eb5)

## Layout

- `core/` (`girdle-core`): the model clients (`anthropic` for the Messages API, `openai` for
  OpenAI-compatible chat completions, picked by `provider`), the agent loop (`agent`), the
  `Tool` trait and the built-in tools (`tools`: read, write, edit, bash), settings and
  environments (`settings`), key storage (`credentials`), the bash fence (`sandbox`) and
  rate-limit records (`usage`). No UI code.
- `tui/` (`girdle-tui`, binary `girdle`): the Ratatui front end. `app` holds the state and
  key handling, `ui` draws the viewport, `history` formats finished messages, `envs`,
  `auth` and `model` run the `girdle env`, `auth` and `model` commands, and `picker` is the
  model picker.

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

A new session opens with the Girdle banner and a line with the version, environment and
model; resumed sessions and terminals too narrow for it skip it. The art is
`tui/assets/banner.txt`, built into the binary, so changing it needs a rebuild
(`./install.sh`).

Girdle takes over the whole terminal while it runs. The conversation scrolls in the main
pane, with a sidebar listing tool calls and the input box at the bottom. Page Up and Page Down
(or the arrow keys, or the mouse wheel in most terminals) scroll back through the
conversation; sending a message jumps back to the end. Enter sends; Shift+Enter starts a new line
in terminals that support the kitty keyboard protocol (Kitty, WezTerm, Ghostty, iTerm2 and
others), and Alt+Enter does everywhere; the hint under the input names the one that works.
Pasted text keeps its line breaks. Esc or Ctrl-C stops the current turn, including a running command; Ctrl-C when idle
clears the input, then quits. Before every write, edit and bash call it asks `Allow this?`:
press `y` to allow, `n` or Esc to deny. Read runs without asking. The file tools only work
inside the folders the [environment](#environments) may use, and bash commands are fenced
in to them.

Commands start with `/`. As soon as you type `/`, a list above the input box shows the
matching commands with a short description; ↑/↓ choose, Tab or Enter completes, Esc hides
it. After `/auth ` or `/logout ` it suggests provider names (and `status`), so `/auth gr`
and Tab gives `/auth groq`. `/help` lists every command and key.

| command                     | does                                                        |
|-----------------------------|-------------------------------------------------------------|
| `/model [model] [provider]` | choose a model; with a name, switch to it for this session  |
| `/login`                    | log in to OpenRouter in your browser                        |
| `/auth [provider \| status]` | paste an API key, or show where keys are stored             |
| `/logout [provider]`        | delete a stored key, or all of them                         |
| `/help`                     | list commands and keys                                      |

Type `/model` to choose a model from a list (see [Choosing a model](#choosing-a-model)), or
`/model <model> [provider]` to switch straight to one for the rest of the session (for example
`/model claude-opus-5-5 anthropic`). When a request fails because a model or provider is
rate-limited, Girdle suggests `/model` so you can move to another one.

`girdle --inline` uses only the bottom 12 rows of the terminal instead: they show the
streaming reply, the tool sidebar and the input box, and finished messages are printed above
into the terminal's normal scrollback, where they stay after Girdle exits.

### Sessions

Every conversation is saved as it happens, one JSON Lines file per session in the
environment's folder, `~/.girdle/environments/<name>/sessions`. Each line is one message,
and lines are only ever appended. `--sessions`, `--continue` and `--resume` only see the
sessions of the environment in use.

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
- `/auth` or `/auth <provider>`: paste a key for any provider below into a masked prompt.
  Without a provider, the key's prefix decides: `sk-ant-` is Anthropic, `gsk_` Groq, `AIza`
  Gemini, `csk-` Cerebras, and anything else OpenRouter.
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

Keys belong to an [environment](#environments): `/auth` and `girdle auth` store them for
the environment in use (`girdle auth set --env work groq` for another). They are stored in
the OS keyring (Secret Service on Linux, Keychain on macOS, Credential Manager on Windows)
under the service name `girdle`, as `<environment>:<provider>`. If no keyring is available,
for example on a headless server, or with `GIRDLE_KEYRING=file`, they go to
`~/.girdle/environments/<name>/credentials.json` instead, created readable by you only;
Girdle refuses to read that file if its permissions are looser.

Keys never enter the conversation, the transcript or the session files. Girdle also keeps
them away from the model: the `bash` tool runs without the provider key variables in its
environment, the file tools refuse to touch Girdle's credential files and other well-known
secret locations (`~/.ssh`, `~/.aws`, `~/.gnupg`, ...) and anything outside the
environment's folders, bash commands are fenced in (see [Environments](#environments)), and
any copy of an active key in tool output or error messages is replaced with `[REDACTED]`.

### Environment variables

Keys in environment variables still work in the default environment, where they win over
stored keys: `OPENROUTER_API_KEY`, `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `GROQ_API_KEY`,
`GEMINI_API_KEY`, `CEREBRAS_API_KEY`, or `GIRDLE_API_KEY` for any provider. Other
environments ignore them, so a key from your shell never reaches the wrong account. Girdle no longer reads `.env` files. If you used to load a `.env` from your shell
profile, move the key into the keyring and drop that line:

```sh
girdle auth set openrouter          # paste the key
# then remove the line that loads it from ~/.bashrc, and open a new shell
```

## Providers

Girdle talks to either the Anthropic Messages API or any OpenAI-compatible chat-completions
API. These providers are built in:

| provider     | cost                 | key                                                      |
|--------------|----------------------|----------------------------------------------------------|
| `openrouter` | free models, limited | `/login`, or https://openrouter.ai/keys                  |
| `groq`       | free tier            | https://console.groq.com/keys                            |
| `gemini`     | free tier            | https://aistudio.google.com/apikey                       |
| `cerebras`   | trial credit         | https://cloud.cerebras.ai                                |
| `ollama`     | free, runs locally   | none; install from https://ollama.com and `ollama pull`  |
| `anthropic`  | paid                 | https://console.anthropic.com                            |
| `openai`     | paid                 | https://platform.openai.com/api-keys                     |

`openai-compatible` covers any other server, given `GIRDLE_BASE_URL`.

Free tiers have rate limits and daily caps, and they change often; check each provider's
limits page. OpenRouter allows 50 free-model requests a day until you have bought $10 of
credit, then 1,000. Gemini's free tier may use your prompts to improve Google's models.
Cerebras's free tier was reported to have become a one-time trial credit in mid-2026.

The provider is picked like this:

1. `GIRDLE_PROVIDER`, if set (or `provider` in the settings file).
2. Otherwise OpenRouter, if `OPENROUTER_API_KEY` is set, then Anthropic if
   `ANTHROPIC_API_KEY` is, then Groq, Gemini or Cerebras if their key variable is.
3. Otherwise the first stored key, in the order OpenRouter, Anthropic, OpenAI, Groq,
   Gemini, Cerebras.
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

Groq, Gemini, Cerebras, Ollama and OpenAI have no default model: choose one with
`girdle model` or `/model`, which list what each provider serves.

For any other OpenAI-compatible server, give the base URL (including `/v1` or similar) and,
if it needs one, store a key with `girdle auth set openai-compatible`:

```sh
export GIRDLE_PROVIDER=openai-compatible
export GIRDLE_BASE_URL=https://llm.example.com/v1
export GIRDLE_MODEL=some-model
```

## Choosing a model

`girdle model` (or `/model` inside Girdle) opens the model picker. Platforms are on the
left, each with how many models it offers (`+key` if it needs a key, `–` if it is not
available, such as Ollama when it is not running). The right pane lists the highlighted
platform's models, fetched live: the free OpenRouter models with tool calling, and whatever
Groq, Gemini, Cerebras, Ollama, Anthropic and OpenAI serve.

- ↑/↓ move within a pane; → (or Enter) goes from a platform to its models, ← goes back.
- Typing filters the models, for example `llama 70b`.
- Enter on a model chooses it. The choice is saved as the default in
  `~/.girdle/settings.json`, and inside Girdle it takes effect at once, keeping the
  conversation.
- Enter or → on a `+key` platform asks for its key, saves it, then shows its models.
- Esc cancels.

So when one platform runs out, `/model`, ← and a few keys move you to the next.

### Usage and rate limits

Girdle remembers what platforms say about their limits, per environment (limits belong to an
account), in `~/.girdle/environments/<name>/usage.json`, and the picker shows it:

- When a request is refused for a rate limit or quota (HTTP 429), the model is marked
  `⚠ rate-limited · 2m`, or the whole platform `⚠ 6h` for OpenRouter's daily free-model cap.
  The wait comes from the platform's reply (`Retry-After`, OpenRouter's `X-RateLimit-Reset`,
  Gemini's `retryDelay`, or "try again in …"); when it gives none, a daily limit is assumed
  to reset at midnight UTC and any other limit after a minute.
- Platforms that report what is left with every reply (Groq, and Cerebras) show it next to
  the model, such as `812/1000 left · resets 1h`.
- A request that works clears the mark.
- When the model in use is limited, `/model` opens on the first platform that is not.

After a refusal, Girdle also says which platform ran out and when to try again. These are
hints from what Girdle has seen, not live figures: limits used from elsewhere (another app,
the provider's website) only show up once Girdle hits them.

```sh
girdle model                                   # choose from the list
girdle model show                              # the model and provider Girdle will use, and why
girdle model list                              # free OpenRouter models with tool calling
girdle model list --all                        # ...paid ones too
girdle model set <model> [--provider <name>]   # save the default in ~/.girdle/settings.json
girdle model unset                             # remove the saved default
girdle --model <model> [--provider <name>]     # this run only
```

`/model <model> [provider]` switches for the current session only, without saving.

## Environments

An environment is a walled-off setup: its own API keys (its own accounts at the same
providers), settings, saved sessions, usage record, allowed folders and bash variables. Use
one per client, company or project group, for example `authentech` and `stenovate`. They are
not tied to folders: any project can be opened in any environment that is allowed there.

There is always a default environment; `--env <name>` (or `-e`) picks another for any
command, and the input box title shows the one in use (`girdle · stenovate · model`).

```sh
girdle env list                          # * marks the default
girdle env create stenovate
girdle env default stenovate             # make it the default
girdle auth set --env stenovate groq     # its own keys
girdle --env stenovate                   # run in it
girdle env show --env stenovate          # folders, variables, secrets, settings
girdle env rename stenovate steno        # keys, sessions and usage move with it
girdle env delete steno                  # asks first; --yes to skip
```

### Folders

An environment may only work in its folders (subfolders included). Starting Girdle in any
other folder asks whether to allow it; `girdle env allow [dir]` does the same ahead of time,
and `girdle env disallow <dir>` takes a folder away. One environment's folders never affect
another's.

Inside an environment, read, write and edit refuse anything outside its folders (symlinks
are followed before checking). Bash commands run inside a fence: on Linux, Girdle uses
[Landlock](https://landlock.io), a kernel feature, so the command and everything it starts
can only write to the environment's folders, `/tmp`, `/dev` and common tool caches
(`~/.cargo`, `~/.rustup`, `~/.npm`, `~/.cache`, ...), and only read those plus system folders
(`/usr`, `/etc`, ...) and a few tool locations (`~/.gitconfig`, `~/.local/bin`, `~/.nvm`).
Everything else, including `~/.ssh`, `~/.aws` and `~/.girdle`, is closed. Add more with
`sandbox_paths`. The fence only applies to the commands Girdle runs, not to Girdle or the
rest of your system, and needs nothing installed. On macOS the same fence uses Seatbelt,
through the built-in `/usr/bin/sandbox-exec`, with the same folders plus the macOS system
ones (`/System`, `/Library`, `/opt/homebrew`, ...) and `$TMPDIR`. Where neither is
available (Windows, old Linux kernels), commands run unfenced, still starting in the environment's folder and
still needing your approval, and Girdle says so when it starts.

Because `~/.ssh` is closed, commands that need it (such as `git push` over SSH) do not work
inside the fence; run them yourself.

### Bash variables and secrets

```sh
girdle env var set AWS_PROFILE stenovate        # plain variables, kept in settings.json
girdle env var unset AWS_PROFILE
girdle env secret set GH_TOKEN                   # masked prompt; kept in the keyring
girdle env secret list
girdle env secret delete GH_TOKEN
```

Bash commands in the environment get these variables, and still never get the provider
keys. Secret values are hidden from tool output and errors, like API keys.

### Your setup before environments

The first time this version runs, it creates a `default` environment and moves your keys,
saved sessions (from `~/.local/share/girdle/sessions`) and usage record into it. Rename it
with `girdle env rename default <name>`. It has no folders yet, so the first start in each
project asks to allow it.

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
  "app_url": "https://example.com/your-app",
  "default_environment": "authentech",
  "environments": [
    { "name": "authentech", "folders": ["~/Dev/authentech"] },
    {
      "name": "stenovate",
      "folders": ["~/Dev/stenovate"],
      "provider": "groq",
      "model": "llama-3.3-70b-versatile",
      "env": { "AWS_PROFILE": "stenovate" },
      "secrets": ["GH_TOKEN"],
      "sandbox_paths": ["~/.composer"]
    }
  ]
}
```

An environment's `provider`, `model`, `base_url`, `max_tokens`, `effort`, `compact_at` and
`app_url` override the top-level ones. `secrets` lists names only; the values are in the
keyring. Choosing a model with `girdle model` or `/model` saves it to the environment in
use.

Each top-level setting matches the environment variable of the same name in [All settings](#all-settings) (`model` is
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
- `GIRDLE_SETTINGS`: the settings file (default `~/.girdle/settings.json`); environments
  keep their files in `environments/` next to it
- `GIRDLE_KEYRING=file`: keep keys in the environment's private file instead of the OS
  keyring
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
