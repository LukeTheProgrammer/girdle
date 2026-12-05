//! The model picker: platforms (providers) on the left, the chosen platform's models on the
//! right. `/model` opens it in the TUI and `girdle model` on the command line.
//!
//! ```text
//! ╭ Choose a model ──────────────────────────────────────────────╮
//! │ Platforms        │ openrouter · filter: (type to search)      │
//! │ › openrouter  12 │ › nvidia/nemotron-3-ultra…  1000k, free   │
//! │   groq     +key  │   recursive/flint-v1.1:free  262k, free   │
//! │   ollama      –  │                                           │
//! ╰──────────────────── ←→ switch pane · ↑↓ move · Enter choose ─╯
//! ```
//!
//! ← and → move between the panes. Platforms without a key are listed too, so choosing one
//! asks for its key.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use girdle_core::credentials::normalize_provider;
use girdle_core::provider::{KNOWN_PROVIDERS, KnownProvider, ModelInfo, list_models};
use girdle_core::{CredentialStore, Provider, ProviderError, ResolvedProvider, Settings};
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Padding, Paragraph, Wrap};

use crate::text::sanitize;
use girdle_core::usage::{Usage, describe_wait};

/// How long to wait for one platform's model list.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// Rows moved by Page Up and Page Down.
const PAGE: usize = 10;
/// Width of the platform pane, its right border included.
const PLATFORMS_WIDTH: u16 = 20;

/// One model a platform serves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelRow {
    pub id: String,
    /// Context size and price, for display.
    pub detail: String,
    /// What is known about its rate limits.
    pub usage: Option<ModelUsage>,
}

/// What is known about a model's rate limits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelUsage {
    /// Refused requests recently; the text says why and for how long.
    Limited(String),
    /// Requests left, as last reported.
    Left(String),
}

/// Whether a platform can be used now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Usable, with these models.
    Ready(Vec<ModelRow>),
    /// No key yet. Choosing the platform asks for one; `hint` says where to get it.
    NeedsKey { hint: String },
    /// Cannot be used now, and why.
    Unavailable { reason: String },
}

/// One entry of the platform pane.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Platform {
    pub name: String,
    pub status: Status,
    /// Set when the whole platform is out of requests: why, and for how long.
    pub limit: Option<Limited>,
}

/// A platform-wide limit, for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limited {
    pub reason: String,
    /// How long until it resets, such as `4h59m`.
    pub wait: String,
    /// The same, rounded up to fit the platform pane, such as `5h`.
    pub short_wait: String,
}

/// A wait rounded up to one unit, such as `5h`, `14m` or `40s`.
fn short_wait(until: u64, now: u64) -> String {
    let secs = until.saturating_sub(now);
    if secs >= 3600 {
        format!("{}h", secs.div_ceil(3600))
    } else if secs >= 60 {
        format!("{}m", secs.div_ceil(60))
    } else {
        format!("{secs}s")
    }
}

/// Marks limited platforms and models, and requests left, from the usage record.
pub fn annotate(platforms: &mut [Platform], usage: &Usage, now: u64) {
    for platform in platforms {
        platform.limit = usage
            .platform_limit(&platform.name, now)
            .map(|limit| Limited {
                reason: limit.reason.clone(),
                wait: describe_wait(limit.until, now),
                short_wait: short_wait(limit.until, now),
            });
        let name = platform.name.clone();
        if let Status::Ready(models) = &mut platform.status {
            for row in models {
                row.usage = if let Some(limit) = usage.model_limit(&name, &row.id, now) {
                    Some(ModelUsage::Limited(format!(
                        "{} · {}",
                        limit.reason,
                        describe_wait(limit.until, now)
                    )))
                } else {
                    usage.remaining_for(&name, &row.id, now).map(|left| {
                        let mut text = match left.limit {
                            Some(limit) => format!("{}/{limit} left", left.requests),
                            None => format!("{} left", left.requests),
                        };
                        if let Some(at) = left.resets_at {
                            text.push_str(&format!(" · resets {}", describe_wait(at, now)));
                        }
                        ModelUsage::Left(text)
                    })
                };
            }
        }
    }
}

impl Platform {
    fn models(&self) -> &[ModelRow] {
        match &self.status {
            Status::Ready(models) => models,
            _ => &[],
        }
    }
}

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Use { provider: String, model: String },
    AddKey { provider: String },
    Cancel,
}

/// Which pane the arrow keys move in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    Platforms,
    Models,
}

/// The picker's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    platforms: Vec<Platform>,
    /// True until the model lists arrive.
    pub loading: bool,
    focus: Focus,
    /// Index of the highlighted platform.
    platform: usize,
    /// Index of the highlighted model in the platform's filtered list.
    model: usize,
    /// Filters the model pane.
    filter: String,
    /// The provider and model in use, marked in the lists.
    current: (Option<String>, String),
}

impl Picker {
    /// An empty picker waiting for [`Picker::set_platforms`].
    pub fn loading(current_provider: Option<String>, current_model: impl Into<String>) -> Self {
        Picker {
            platforms: Vec::new(),
            loading: true,
            focus: Focus::Platforms,
            platform: 0,
            model: 0,
            filter: String::new(),
            current: (current_provider, current_model.into()),
        }
    }

    /// Fills the lists. Starts on the model in use, in the model pane; otherwise on the
    /// first usable platform, in the platform pane.
    pub fn set_platforms(&mut self, platforms: Vec<Platform>) {
        self.platforms = platforms;
        self.loading = false;
        self.filter.clear();
        let (provider, model) = self.current.clone();
        // Start on the model in use, unless it has run out.
        let in_use = self.platforms.iter().enumerate().find_map(|(p, platform)| {
            if provider
                .as_deref()
                .is_some_and(|name| name != platform.name)
            {
                return None;
            }
            let m = platform.models().iter().position(|row| row.id == model)?;
            let limited = matches!(platform.models()[m].usage, Some(ModelUsage::Limited(_)));
            (!limited).then_some((p, m))
        });
        match in_use {
            Some((p, m)) => {
                self.platform = p;
                self.model = m;
                self.focus = Focus::Models;
            }
            None => {
                // Otherwise on the first usable platform that has not run out.
                let usable = |p: &Platform| matches!(p.status, Status::Ready(_));
                self.platform = self
                    .platforms
                    .iter()
                    .position(|p| usable(p) && p.limit.is_none())
                    .or_else(|| self.platforms.iter().position(usable))
                    .unwrap_or(0);
                self.model = 0;
                self.focus = Focus::Platforms;
            }
        }
    }

    fn selected_platform(&self) -> Option<&Platform> {
        self.platforms.get(self.platform)
    }

    /// The highlighted platform's models that match the filter.
    fn visible_models(&self) -> Vec<&ModelRow> {
        let words: Vec<String> = self
            .filter
            .to_ascii_lowercase()
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        self.selected_platform()
            .map(Platform::models)
            .unwrap_or_default()
            .iter()
            .filter(|row| {
                let id = row.id.to_ascii_lowercase();
                words.iter().all(|word| id.contains(word))
            })
            .collect()
    }

    fn move_platform(&mut self, steps: isize) {
        let last = self.platforms.len().saturating_sub(1);
        let to = self.platform.saturating_add_signed(steps).min(last);
        if to != self.platform {
            self.platform = to;
            self.model = 0;
            self.filter.clear();
        }
    }

    fn move_model(&mut self, steps: isize) {
        let last = self.visible_models().len().saturating_sub(1);
        self.model = self.model.saturating_add_signed(steps).min(last);
    }

    /// Handles a key. Returns the outcome once the user chooses or cancels.
    pub fn on_key(&mut self, key: KeyEvent) -> Option<Outcome> {
        if key.kind == KeyEventKind::Release {
            return None;
        }
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        match key.code {
            KeyCode::Esc => return Some(Outcome::Cancel),
            KeyCode::Char('c') if ctrl => return Some(Outcome::Cancel),
            _ => {}
        }
        if self.loading {
            return None;
        }
        match self.focus {
            Focus::Platforms => self.on_platform_key(key, ctrl),
            Focus::Models => self.on_model_key(key, ctrl),
        }
    }

    fn on_platform_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Outcome> {
        match key.code {
            KeyCode::Up => self.move_platform(-1),
            KeyCode::Down => self.move_platform(1),
            KeyCode::PageUp | KeyCode::Home => self.move_platform(isize::MIN / 2),
            KeyCode::PageDown | KeyCode::End => self.move_platform(isize::MAX / 2),
            KeyCode::Right | KeyCode::Enter | KeyCode::Tab => {
                let platform = self.selected_platform()?;
                match &platform.status {
                    Status::Ready(models) if !models.is_empty() => self.focus = Focus::Models,
                    Status::NeedsKey { .. } => {
                        return Some(Outcome::AddKey {
                            provider: platform.name.clone(),
                        });
                    }
                    _ => {}
                }
            }
            // Typing searches the platform's models.
            KeyCode::Char(c) if !ctrl => {
                if matches!(self.selected_platform()?.status, Status::Ready(_)) {
                    self.focus = Focus::Models;
                    self.filter.push(c);
                    self.model = 0;
                }
            }
            _ => {}
        }
        None
    }

    fn on_model_key(&mut self, key: KeyEvent, ctrl: bool) -> Option<Outcome> {
        match key.code {
            KeyCode::Left | KeyCode::BackTab => self.focus = Focus::Platforms,
            KeyCode::Up => self.move_model(-1),
            KeyCode::Down => self.move_model(1),
            KeyCode::PageUp => self.move_model(-(PAGE as isize)),
            KeyCode::PageDown => self.move_model(PAGE as isize),
            KeyCode::Home => self.move_model(isize::MIN / 2),
            KeyCode::End => self.move_model(isize::MAX / 2),
            KeyCode::Enter => {
                let model = self.visible_models().get(self.model)?.id.clone();
                let provider = self.selected_platform()?.name.clone();
                return Some(Outcome::Use { provider, model });
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.model = 0;
            }
            KeyCode::Char(c) if !ctrl => {
                self.filter.push(c);
                self.model = 0;
            }
            _ => {}
        }
        None
    }

    /// Rows the picker would like, borders included.
    pub fn wanted_height(&self) -> u16 {
        let longest = self
            .platforms
            .iter()
            .map(|p| p.models().len())
            .max()
            .unwrap_or(0)
            .max(self.platforms.len())
            .max(3);
        u16::try_from(longest + 3).unwrap_or(u16::MAX)
    }

    /// Draws the picker into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let hint = match self.focus {
            Focus::Platforms => " ↑↓ platform · → models · Enter choose · Esc cancel ",
            Focus::Models => {
                " ↑↓ model · ← platforms · type to filter · Enter choose · Esc cancel "
            }
        };
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().cyan())
            .title(" Choose a model ".bold())
            .title_bottom(Line::from(hint.dim()).right_aligned());
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height == 0 {
            return;
        }
        if self.loading {
            frame.render_widget(
                Paragraph::new(" Loading model lists…".dim().italic()),
                inner,
            );
            return;
        }

        let [left, right] =
            Layout::horizontal([Constraint::Length(PLATFORMS_WIDTH), Constraint::Min(10)])
                .areas(inner);
        self.render_platforms(frame, left);
        self.render_models(frame, right);
    }

    fn render_platforms(&self, frame: &mut Frame, area: Rect) {
        let focused = self.focus == Focus::Platforms;
        let block = Block::new()
            .borders(Borders::RIGHT)
            .border_style(Style::new().dark_gray())
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);

        let mut lines = vec![Line::from(heading("Platforms", focused))];
        let width = inner.width as usize;
        for (index, platform) in self.platforms.iter().enumerate() {
            let (badge, badge_style) = match (&platform.status, &platform.limit) {
                (Status::Ready(_), Some(limited)) => {
                    (format!("⚠ {}", limited.short_wait), Style::new().red())
                }
                (Status::Ready(models), None) => (models.len().to_string(), Style::new().green()),
                (Status::NeedsKey { .. }, _) => ("+key".to_owned(), Style::new().yellow()),
                (Status::Unavailable { .. }, _) => ("–".to_owned(), Style::new().dark_gray()),
            };
            let highlighted = index == self.platform;
            let pointer = if highlighted { "› " } else { "  " };
            let name_width = width.saturating_sub(2 + badge.chars().count() + 1);
            let name = format!("{:<name_width$}", platform.name);
            let mut line = Line::from(vec![
                Span::from(pointer).cyan().bold(),
                Span::from(name),
                Span::from(" "),
                Span::styled(badge, badge_style),
            ]);
            if highlighted {
                line = line.style(highlight(focused));
            }
            lines.push(line);
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn render_models(&self, frame: &mut Frame, area: Rect) {
        let area = Rect {
            x: area.x + 1,
            width: area.width.saturating_sub(1),
            ..area
        };
        let focused = self.focus == Focus::Models;
        let Some(platform) = self.selected_platform() else {
            return;
        };

        let mut title = vec![heading(&platform.name, focused)];
        if let Some(limited) = &platform.limit {
            title.push(" · ".dim());
            title.push(
                Span::from(format!("⚠ {}, resets in {}", limited.reason, limited.wait)).red(),
            );
        } else if matches!(platform.status, Status::Ready(_)) {
            title.push(" · ".dim());
            if self.filter.is_empty() {
                title.push("filter: (type to search)".dim());
            } else {
                title.push("filter: ".dim());
                title.push(Span::from(sanitize(&self.filter)).bold());
            }
        }
        let mut lines = vec![Line::from(title)];
        let list_height = area.height.saturating_sub(1) as usize;

        match &platform.status {
            Status::Ready(_) => {
                let models = self.visible_models();
                if models.is_empty() {
                    lines.push(Line::from("Nothing matches the filter.".dim()));
                }
                // Scroll so the highlighted model is in view.
                let first = (self.model + 1).saturating_sub(list_height);
                let (current_provider, current_model) = &self.current;
                let in_use_here = current_provider
                    .as_deref()
                    .is_none_or(|name| name == platform.name);
                for (index, row) in models.iter().enumerate().skip(first).take(list_height) {
                    let highlighted = index == self.model;
                    let pointer = if highlighted { "› " } else { "  " };
                    let mut spans = vec![
                        Span::from(pointer).cyan().bold(),
                        Span::from(sanitize(&row.id)),
                    ];
                    if !row.detail.is_empty() {
                        spans.push(Span::from(format!("  {}", sanitize(&row.detail))).dim());
                    }
                    match &row.usage {
                        Some(ModelUsage::Limited(text)) => {
                            spans.push(Span::from(format!("  ⚠ {text}")).red());
                        }
                        Some(ModelUsage::Left(text)) => {
                            spans.push(Span::from(format!("  {text}")).green());
                        }
                        None => {}
                    }
                    if in_use_here && &row.id == current_model {
                        spans.push(Span::from("  (in use)").green());
                    }
                    let mut line = Line::from(spans);
                    if highlighted && focused {
                        line = line.style(highlight(true));
                    }
                    lines.push(line);
                }
            }
            Status::NeedsKey { hint } => {
                lines.push(Line::default());
                lines.push(Line::from("No key yet.".yellow()));
                lines.push(Line::from(format!("Get one: {}", sanitize(hint)).dim()));
                lines.push(Line::default());
                lines.push(Line::from(
                    "Press Enter or → to paste it; it is saved in the OS keyring.",
                ));
            }
            Status::Unavailable { reason } => {
                lines.push(Line::default());
                lines.push(Line::from(sanitize(reason).dim().italic()));
            }
        }
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: false }), area);
    }
}

/// A pane's heading, brighter when the pane has the arrow keys.
fn heading(text: &str, focused: bool) -> Span<'static> {
    let span = Span::from(text.to_owned()).bold();
    if focused {
        span.cyan().underlined()
    } else {
        span.dim()
    }
}

/// The style of the highlighted row; full strength only in the focused pane.
fn highlight(focused: bool) -> Style {
    if focused {
        Style::new().bold().reversed()
    } else {
        Style::new().bold()
    }
}

/// Resolves `kind` as if `GIRDLE_PROVIDER` named it. `GIRDLE_BASE_URL` only applies when
/// the settings choose this same provider, so a URL meant for one provider is never sent
/// another provider's key.
pub fn resolve_named(
    store: &CredentialStore,
    settings: &Settings,
    kind: &str,
) -> Result<ResolvedProvider, ProviderError> {
    let configured = settings
        .var("GIRDLE_PROVIDER")
        .and_then(|name| normalize_provider(&name).ok());
    let same_provider = configured.as_deref() == Some(kind) || kind == "openai-compatible";
    Provider::resolve_with(Some(store), |var| match var {
        "GIRDLE_PROVIDER" => Some(kind.to_owned()),
        "GIRDLE_BASE_URL" if !same_provider => None,
        _ => settings.var(var),
    })
}

/// Each known platform, ready to list its models, or why it cannot be used.
pub fn resolve_all(
    store: &CredentialStore,
    settings: &Settings,
) -> Vec<(KnownProvider, Result<Provider, ProviderError>)> {
    KNOWN_PROVIDERS
        .iter()
        .map(|known| {
            let resolved = resolve_named(store, settings, known.name).map(|r| r.provider);
            (*known, resolved)
        })
        .collect()
}

/// Fetches every platform's models at once.
pub async fn load_platforms(
    providers: Vec<(KnownProvider, Result<Provider, ProviderError>)>,
) -> Vec<Platform> {
    let tasks: Vec<_> = providers
        .into_iter()
        .map(|(known, resolved)| {
            let task = tokio::spawn(async move {
                match resolved {
                    Ok(provider) => {
                        match tokio::time::timeout(LIST_TIMEOUT, list_models(&provider)).await {
                            Ok(Ok(models)) => ready(known, models),
                            Ok(Err(err)) => unavailable(known, &err.to_string()),
                            Err(_) => unavailable(known, "timed out listing models"),
                        }
                    }
                    Err(ProviderError::MissingKey(..)) => Status::NeedsKey {
                        hint: known.get_started.to_owned(),
                    },
                    Err(err) => unavailable(known, &err.to_string()),
                }
            });
            (known, task)
        })
        .collect();

    let mut platforms = Vec::new();
    for (known, task) in tasks {
        let status = task
            .await
            .unwrap_or_else(|_| unavailable(known, "could not list models"));
        platforms.push(Platform {
            name: known.name.to_owned(),
            status,
            limit: None,
        });
    }
    platforms
}

fn ready(known: KnownProvider, models: Vec<ModelInfo>) -> Status {
    if models.is_empty() {
        let reason = if known.name == "ollama" {
            "No models yet: run `ollama pull <model>`."
        } else {
            "No models available."
        };
        return Status::Unavailable {
            reason: reason.to_owned(),
        };
    }
    Status::Ready(
        models
            .into_iter()
            .map(|model| {
                let mut detail = Vec::new();
                if let Some(tokens) = model.context_length {
                    detail.push(format!("{}k context", tokens / 1000));
                }
                if model.free {
                    detail.push("free".to_owned());
                }
                ModelRow {
                    id: model.id,
                    detail: detail.join(", "),
                    usage: None,
                }
            })
            .collect(),
    )
}

fn unavailable(known: KnownProvider, error: &str) -> Status {
    let reason = if known.name == "ollama"
        && (error.contains("onnect") || error.contains("request failed"))
    {
        format!("Not running here. To use it: {}.", known.get_started)
    } else {
        // Keep the first line of long errors.
        error
            .lines()
            .next()
            .unwrap_or(error)
            .chars()
            .take(200)
            .collect()
    };
    Status::Unavailable { reason }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn ready(name: &str, ids: &[&str]) -> Platform {
        Platform {
            name: name.into(),
            status: Status::Ready(
                ids.iter()
                    .map(|id| ModelRow {
                        id: (*id).into(),
                        ..ModelRow::default()
                    })
                    .collect(),
            ),
            limit: None,
        }
    }

    fn picker() -> Picker {
        let mut picker = Picker::loading(Some("groq".into()), "llama-b");
        picker.set_platforms(vec![
            ready("openrouter", &["free-a:free", "free-b:free"]),
            ready("groq", &["llama-a", "llama-b", "qwen-c"]),
            Platform {
                name: "gemini".into(),
                status: Status::NeedsKey {
                    hint: "free key".into(),
                },
                limit: None,
            },
            Platform {
                name: "ollama".into(),
                status: Status::Unavailable {
                    reason: "Not running here.".into(),
                },
                limit: None,
            },
        ]);
        picker
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn starts_on_the_model_in_use() {
        let picker = picker();
        assert_eq!(picker.focus, Focus::Models);
        assert_eq!((picker.platform, picker.model), (1, 1));
    }

    #[test]
    fn left_and_right_move_between_panes() {
        let mut picker = picker();
        picker.on_key(press(KeyCode::Left));
        assert_eq!(picker.focus, Focus::Platforms);
        picker.on_key(press(KeyCode::Up));
        assert_eq!(picker.platform, 0);
        picker.on_key(press(KeyCode::Right));
        assert_eq!(picker.focus, Focus::Models);
        picker.on_key(press(KeyCode::Down));
        assert_eq!(
            picker.on_key(press(KeyCode::Enter)),
            Some(Outcome::Use {
                provider: "openrouter".into(),
                model: "free-b:free".into()
            })
        );
    }

    #[test]
    fn a_platform_without_a_key_asks_for_one_and_an_unavailable_one_stays_put() {
        let mut picker = picker();
        picker.on_key(press(KeyCode::Left));
        picker.on_key(press(KeyCode::End));
        picker.on_key(press(KeyCode::Right));
        assert_eq!(picker.focus, Focus::Platforms, "ollama is not running");
        picker.on_key(press(KeyCode::Up));
        assert_eq!(
            picker.on_key(press(KeyCode::Right)),
            Some(Outcome::AddKey {
                provider: "gemini".into()
            })
        );
        assert_eq!(picker.on_key(press(KeyCode::Esc)), Some(Outcome::Cancel));
    }

    #[test]
    fn typing_filters_the_models() {
        let mut picker = picker();
        for c in "qwen".chars() {
            picker.on_key(press(KeyCode::Char(c)));
        }
        let ids: Vec<_> = picker
            .visible_models()
            .iter()
            .map(|m| m.id.clone())
            .collect();
        assert_eq!(ids, vec!["qwen-c"]);
        assert_eq!(
            picker.on_key(press(KeyCode::Enter)),
            Some(Outcome::Use {
                provider: "groq".into(),
                model: "qwen-c".into()
            })
        );
    }

    fn render(picker: &Picker) -> String {
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| picker.render(frame, frame.area()))
            .unwrap();
        terminal.backend().to_string()
    }

    #[test]
    fn renders_platforms_and_models() {
        insta::assert_snapshot!(render(&picker()));
    }

    #[test]
    fn limits_are_shown_and_skipped() {
        use girdle_core::usage::{RateSnapshot, UsageReport};
        let now = 1_000_000;
        let mut usage = Usage::default();
        usage.apply(
            &UsageReport::Limited {
                platform: "openrouter".into(),
                model: "free-a:free".into(),
                retry_after_secs: Some(6 * 3600),
                message: "Rate limit exceeded: free-models-per-day".into(),
            },
            now,
        );
        usage.apply(
            &UsageReport::Limited {
                platform: "groq".into(),
                model: "llama-b".into(),
                retry_after_secs: Some(120),
                message: "Rate limit reached".into(),
            },
            now,
        );
        usage.apply(
            &UsageReport::Accepted {
                platform: "groq".into(),
                model: "qwen-c".into(),
                rate: Some(RateSnapshot {
                    remaining: Some(812),
                    limit: Some(1000),
                    reset_secs: Some(3600),
                }),
            },
            now,
        );

        let mut picker = Picker::loading(Some("groq".into()), "llama-b");
        let mut platforms = vec![
            ready("openrouter", &["free-a:free"]),
            ready("groq", &["llama-a", "llama-b", "qwen-c"]),
        ];
        annotate(&mut platforms, &usage, now);
        picker.set_platforms(platforms);
        // The model in use is limited, so the picker starts on the platform pane, on the
        // first platform that has not run out.
        assert_eq!(picker.focus, Focus::Platforms);
        assert_eq!(picker.platform, 1);
        picker.on_key(press(KeyCode::Right));
        insta::assert_snapshot!(render(&picker));
    }

    #[test]
    fn renders_a_platform_that_needs_a_key() {
        let mut picker = picker();
        picker.on_key(press(KeyCode::Left));
        picker.on_key(press(KeyCode::Down));
        insta::assert_snapshot!(render(&picker));
    }
}
