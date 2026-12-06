//! Girdle's terminal front end.
//!
//! By default it takes the whole terminal (the alternate screen): the conversation scrolls in
//! a pane at the top, with the input box below.
//!
//! With `--inline` it uses an inline viewport instead: a small fixed-height area at the
//! bottom of the terminal shows what is still changing (the streaming reply and the
//! input box), and every finished message is printed above it into the
//! terminal's normal scrollback.

mod app;
mod auth;
mod banner;
mod cli;
mod complete;
mod envs;
mod history;
mod input;
mod model;
mod picker;
mod text;
mod ui;

use std::io::{IsTerminal, stdout};
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event, KeyboardEnhancementFlags,
    PopKeyboardEnhancementFlags, PushKeyboardEnhancementFlags,
};
use crossterm::execute;
use girdle_core::credentials::normalize_provider;
use girdle_core::session::{Session, SessionStore};
use girdle_core::transcript::transcript;
use girdle_core::{
    AgentConfig, AgentHandle, Conversation, Provider, ProviderError, Settings, UserCommand,
    spawn_agent, tools,
};
use ratatui::widgets::{Paragraph, Widget, Wrap};
use ratatui::{DefaultTerminal, TerminalOptions, Viewport};
use tokio::sync::mpsc;

use app::{Action, App};
use auth::{AuthController, LoginResult};
use cli::{Command, Resume, RunOptions};

/// Rows the inline viewport takes at the bottom of the terminal.
const VIEWPORT_HEIGHT: u16 = 12;

#[tokio::main]
async fn main() -> ExitCode {
    // Girdle's binary doubles as the fence around bash commands; see girdle_core::sandbox.
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().map(String::as_str) == Some(girdle_core::sandbox::SANDBOX_ARG) {
        eprintln!("girdle: {}", girdle_core::sandbox::exec_fenced(&raw[1..]));
        return ExitCode::from(126);
    }

    let parsed = cli::split_env(raw).and_then(|(env, args)| Ok((env, cli::parse(args)?)));
    let (env, command) = match parsed {
        Ok(parsed) => parsed,
        Err(message) => {
            eprintln!("girdle: {message}\n\n{}", cli::USAGE);
            return ExitCode::from(2);
        }
    };
    let settings = match load_settings(env.as_deref()) {
        Ok(settings) => settings,
        Err(message) => {
            eprintln!("girdle: {message}");
            return ExitCode::FAILURE;
        }
    };
    let result = match command {
        Command::Help => {
            println!("{}", cli::USAGE);
            Ok(())
        }
        Command::ListSessions => list_sessions(&settings),
        Command::Auth(command) => auth::run_command(command, &settings).await,
        Command::Model(command) => model::run_command(command, settings).await,
        Command::Env(command) => envs::run_command(command, settings),
        Command::Run(options) => run_app(options, settings).await,
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("girdle: {message}");
            ExitCode::FAILURE
        }
    }
}

/// Loads the settings, sets up environments on the first run, and selects `env` (or the
/// default environment).
fn load_settings(env: Option<&str>) -> Result<Settings, String> {
    let mut settings = Settings::load().map_err(|err| err.to_string())?;
    if let Some(note) = envs::migrate(&mut settings)? {
        eprintln!("girdle: {note}");
    }
    settings
        .select_environment(env)
        .map_err(|err| err.to_string())?;
    Ok(settings)
}

/// Sets everything up, runs the TUI, and says how to resume afterwards.
async fn run_app(options: RunOptions, mut settings: Settings) -> Result<(), String> {
    let RunOptions {
        resume,
        save,
        inline,
        model,
        provider,
    } = options;
    if let Some(model) = model {
        settings = settings.with_override("GIRDLE_MODEL", model);
    }
    if let Some(provider) = provider {
        let provider = normalize_provider(&provider).map_err(|err| err.to_string())?;
        settings = settings.with_override("GIRDLE_PROVIDER", provider);
    }

    // Check the setup before taking over the terminal, so errors print normally. With no
    // key at all the TUI still starts, so the user can run /login or /auth. When the chosen
    // provider has no key and someone is at the terminal, ask for it and save it.
    let store = envs::credentials(&settings)?;
    let mut resolved = Provider::resolve_with(Some(&store), |name| settings.var(name));
    if let Err(ProviderError::MissingKey(kind, var_name)) = &resolved
        && std::io::stdin().is_terminal()
    {
        eprintln!("girdle: {kind} needs an API key ({var_name} is not set and none is saved).");
        let key = auth::read_masked(kind)?;
        let saved = store.save(kind, &key).map_err(|err| err.to_string())?;
        eprintln!("{}", auth::saved_message(kind, &saved));
        resolved = Provider::resolve_with(Some(&store), |name| settings.var(name));
    }
    let resolved = match resolved {
        Ok(resolved) => Some(resolved),
        Err(ProviderError::NoKey) => None,
        Err(err) => return Err(err.to_string()),
    };
    let config = AgentConfig::from_vars(resolved.as_ref().map(|r| &r.provider), |name| {
        settings.var(name)
    })?;
    let sessions = envs::sessions(&settings)?;
    let (conversation, resumed) = open_conversation(&sessions, &resume, save, &config.model)?;
    let session_path = conversation.session.as_ref().map(|s| s.path().to_owned());

    let access = envs::check_folder(&mut settings)?;
    let (bash, bash_notes) = envs::bash_tool(&settings, &access)?;
    let tools = tools::tools_for(access, bash);
    let mut app = App::new(config.model.clone());
    app.environment = Some(settings.environment_name().to_owned());
    // The art greets new sessions only, and only where it fits without wrapping.
    let columns = crossterm::terminal::size().map_or(0, |(columns, _)| columns);
    // In fullscreen the conversation has a blank column on each side.
    let room = if inline {
        columns
    } else {
        columns.saturating_sub(2)
    };
    if resumed.is_none() && banner::fits(room) {
        app.banner(banner::info(settings.environment_name(), &config.model));
    }
    if let Some(id) = &resumed {
        app.show_transcript(transcript(&conversation.history, &tools));
        app.notice(format!("Resumed session {id}."));
    }
    for note in bash_notes {
        app.notice(note);
    }
    if resolved.is_none() {
        app.authenticated = false;
        app.notice(
            "No API key found. Type /login to log in to OpenRouter in your browser, or /auth \
             to paste a key.",
        );
    }
    let (auth, login_results, picker_rows) =
        AuthController::new(store, settings, resolved.as_ref());
    let agent = spawn_agent(
        resolved.map(|resolved| resolved.provider),
        config,
        tools,
        conversation,
    );

    let (guard, mut terminal) =
        TerminalGuard::new(inline).map_err(|err| format!("cannot set up the terminal: {err}"))?;
    app.shift_enter = guard.enhanced_keys;
    let result = run(
        &mut terminal,
        app,
        agent,
        auth,
        login_results,
        picker_rows,
        inline,
    )
    .await;
    // Clear the viewport so the shell prompt comes back below the conversation.
    let _ = terminal.clear();
    drop(guard);

    if let Some(path) = session_path.filter(|path| path.exists()) {
        let id = path.file_stem().unwrap_or_default().to_string_lossy();
        println!("Session saved. Continue it with: girdle --resume {id}");
    }
    result.map_err(|err| err.to_string())
}

/// Finds the conversation to start with. Returns it, and the id of the session it
/// resumed, if any.
fn open_conversation(
    store: &SessionStore,
    resume: &Resume,
    save: bool,
    model: &str,
) -> Result<(Conversation, Option<String>), String> {
    let cwd = std::env::current_dir()
        .map_err(|err| format!("cannot read the current directory: {err}"))?;

    let path: PathBuf = match resume {
        Resume::New => {
            let session = save.then(|| store.create(&cwd, model));
            return Ok((
                Conversation {
                    history: Vec::new(),
                    session,
                },
                None,
            ));
        }
        Resume::Latest => {
            let latest = store
                .latest_in(&cwd)
                .map_err(|err| format!("cannot read {}: {err}", store.dir().display()))?;
            latest
                .ok_or_else(|| format!("no saved session was started in {}", cwd.display()))?
                .path
        }
        // Only this environment's sessions, so a conversation never moves between
        // environments.
        Resume::Session(id) => store
            .find(id)
            .filter(|path| path.starts_with(store.dir()))
            .ok_or_else(|| {
                format!("no saved session {id} in this environment; see girdle --sessions")
            })?,
    };

    let (session, history) =
        Session::open(&path).map_err(|err| format!("cannot open {}: {err}", path.display()))?;
    let id = session.id().to_owned();
    let session = save.then_some(session);
    Ok((Conversation { history, session }, Some(id)))
}

/// Prints the saved sessions, newest first.
fn list_sessions(settings: &Settings) -> Result<(), String> {
    let store = envs::sessions(settings)?;
    let sessions = store
        .list()
        .map_err(|err| format!("cannot read {}: {err}", store.dir().display()))?;
    if sessions.is_empty() {
        println!("No saved sessions in {}.", store.dir().display());
        return Ok(());
    }
    for info in sessions {
        let first = info.first_message.unwrap_or_default();
        let first = first.lines().next().unwrap_or_default();
        let preview: String = first.chars().take(50).collect();
        let more = if first.chars().count() > 50 {
            "…"
        } else {
            ""
        };
        println!(
            "{}  {:>4} msgs  {}  {preview}{more}",
            info.header.id,
            info.message_count,
            info.header.cwd.display()
        );
    }
    Ok(())
}

/// The event loop: redraw, then wait for a key press, an agent event or a login result.
async fn run(
    terminal: &mut DefaultTerminal,
    mut app: App,
    mut agent: AgentHandle,
    mut auth: AuthController,
    mut login_results: mpsc::Receiver<LoginResult>,
    mut picker_rows: mpsc::Receiver<Vec<picker::Platform>>,
    inline: bool,
) -> std::io::Result<()> {
    let mut keys = spawn_key_reader();

    loop {
        flush_history(terminal, &mut app, inline)?;
        terminal.draw(|frame| {
            if inline {
                ui::draw(frame, &app);
            } else {
                ui::draw_fullscreen(frame, &app);
            }
        })?;

        tokio::select! {
            event = agent.events.recv() => match event {
                Some(event) => {
                    app.on_agent_event(event);
                    auth.record_usage(app.take_usage_reports());
                }
                // The agent task ended without being asked to, which means it panicked.
                None => {
                    flush_history(terminal, &mut app, inline)?;
                    return Err(std::io::Error::other("the agent stopped unexpectedly"));
                }
            },
            Some(rows) = picker_rows.recv() => auth.finish_picker(rows, &mut app),
            Some(result) = login_results.recv() => {
                let commands = auth.finish_login(result, &mut app);
                if send_all(&agent, commands).await.is_err() {
                    break; // the agent task has stopped
                }
            }
            key = keys.recv() => match key {
                Some(Ok(Event::Key(key))) => {
                    let Some(action) = app.on_key(key) else { continue };
                    let commands = match action {
                        Action::Quit => break,
                        Action::Submit(text) => vec![UserCommand::Submit(text)],
                        Action::Approve(id) => vec![UserCommand::Approve(id)],
                        Action::Deny(id) => vec![UserCommand::Deny(id)],
                        Action::Cancel => vec![UserCommand::Cancel],
                        Action::SetMode(mode) => vec![UserCommand::SetMode { mode }],
                        Action::SetModel { model, provider } => {
                            auth.switch_model(model, provider, &mut app, false)
                        }
                        auth_action => auth.handle(auth_action, &mut app).await,
                    };
                    if send_all(&agent, commands).await.is_err() {
                        break; // the agent task has stopped
                    }
                }
                Some(Ok(Event::Paste(text))) => app.on_paste(&text),
                // Resizes are handled by the next draw; other events are not used.
                Some(Ok(_)) => {}
                Some(Err(err)) => return Err(err),
                None => break,
            },
        }
    }

    flush_history(terminal, &mut app, inline)?;
    // Ignore the errors: the agent may already have stopped, which is what we want.
    let _ = agent.commands.send(UserCommand::Shutdown).await;
    let _ = agent.task.await;
    Ok(())
}

/// Sends commands to the agent in order. Fails if the agent task has stopped.
async fn send_all(agent: &AgentHandle, commands: Vec<UserCommand>) -> Result<(), ()> {
    for command in commands {
        agent.commands.send(command).await.map_err(|_| ())?;
    }
    Ok(())
}

/// Puts the terminal back the way it was when dropped, and on a panic.
///
/// Ratatui's init already installs a panic hook that leaves raw mode. This adds bracketed
/// paste mode and keyboard enhancement, which must be turned off too, and covers early
/// returns through `Drop`.
struct TerminalGuard {
    /// True when the terminal reports modifiers on keys like Enter, so Shift+Enter arrives.
    enhanced_keys: bool,
}

impl TerminalGuard {
    /// Sets up the terminal: the whole screen (the alternate screen, which is put back on
    /// exit), or with `inline`, a viewport at the bottom of the normal screen.
    fn new(inline: bool) -> std::io::Result<(TerminalGuard, DefaultTerminal)> {
        // Made first, so a failure below still restores whatever was already changed.
        let mut guard = TerminalGuard {
            enhanced_keys: false,
        };
        let terminal = if inline {
            ratatui::try_init_with_options(TerminalOptions {
                viewport: Viewport::Inline(VIEWPORT_HEIGHT),
            })?
        } else {
            ratatui::try_init()?
        };

        // Paste arrives as one event instead of keystrokes, so a newline in it doesn't send.
        execute!(stdout(), EnableBracketedPaste)?;
        // Without this most terminals send Shift+Enter as a plain Enter, which would send.
        if crossterm::terminal::supports_keyboard_enhancement().unwrap_or(false) {
            execute!(
                stdout(),
                PushKeyboardEnhancementFlags(KeyboardEnhancementFlags::DISAMBIGUATE_ESCAPE_CODES)
            )?;
            guard.enhanced_keys = true;
        }
        let enhanced_keys = guard.enhanced_keys;
        let previous_hook = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            if enhanced_keys {
                let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
            }
            let _ = execute!(stdout(), DisableBracketedPaste);
            previous_hook(info);
        }));
        Ok((guard, terminal))
    }
}

impl Drop for TerminalGuard {
    fn drop(&mut self) {
        if self.enhanced_keys {
            let _ = execute!(stdout(), PopKeyboardEnhancementFlags);
        }
        let _ = execute!(stdout(), DisableBracketedPaste);
        ratatui::restore();
    }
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

/// Moves finished cells out of the live area: into the scrollback above the viewport in
/// inline mode, or into the conversation pane in fullscreen mode.
fn flush_history(
    terminal: &mut DefaultTerminal,
    app: &mut App,
    inline: bool,
) -> std::io::Result<()> {
    if inline {
        print_history(terminal, app)
    } else {
        app.keep_history();
        Ok(())
    }
}

/// Writes finished cells above the viewport, into the terminal's scrollback.
fn print_history(terminal: &mut DefaultTerminal, app: &mut App) -> std::io::Result<()> {
    let width = terminal.size()?.width;
    // Inline output is printed as it finishes and cannot be taken back, so a turn cannot
    // fold up when it ends: collapsed, each tool call shows as its own one-line entry.
    for cell in app.take_history() {
        let lines = history::log_lines(std::slice::from_ref(&cell), app.tools_collapsed, true);
        let paragraph =
            Paragraph::new(ui::fill_backgrounds(lines, width)).wrap(Wrap { trim: false });
        let height = u16::try_from(paragraph.line_count(width)).unwrap_or(u16::MAX);
        terminal.insert_before(height, |buf| paragraph.render(buf.area, buf))?;
    }
    Ok(())
}
