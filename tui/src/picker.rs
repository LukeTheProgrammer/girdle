//! The model picker: every model of every provider Girdle knows, in one list to choose from
//! with the arrow keys. `/model` opens it in the TUI and `girdle model` on the command line.
//!
//! Providers without a key are listed too, so choosing one asks for its key.

use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use girdle_core::credentials::normalize_provider;
use girdle_core::provider::{KNOWN_PROVIDERS, KnownProvider, list_models};
use girdle_core::{CredentialStore, Provider, ProviderError, ResolvedProvider, Settings};
use ratatui::Frame;
use ratatui::layout::Rect;
use ratatui::style::{Style, Stylize};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Padding, Paragraph};

use crate::text::sanitize;

/// How long to wait for one provider's model list.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// Rows moved by Page Up and Page Down.
const PAGE: usize = 10;
/// Width of the provider column.
const PROVIDER_WIDTH: usize = 11;

/// One line of the picker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Row {
    /// A model that can be used now.
    Model {
        provider: String,
        model: String,
        detail: String,
    },
    /// A provider with no key yet. Choosing it asks for one.
    AddKey { provider: String, hint: String },
    /// A provider that cannot be used now, and why. Not selectable.
    Unavailable { provider: String, reason: String },
}

impl Row {
    fn provider(&self) -> &str {
        match self {
            Row::Model { provider, .. }
            | Row::AddKey { provider, .. }
            | Row::Unavailable { provider, .. } => provider,
        }
    }

    fn selectable(&self) -> bool {
        !matches!(self, Row::Unavailable { .. })
    }

    fn matches(&self, filter: &str) -> bool {
        if filter.is_empty() {
            return true;
        }
        let filter = filter.to_ascii_lowercase();
        let text = match self {
            Row::Model {
                provider, model, ..
            } => format!("{provider} {model}"),
            Row::AddKey { provider, hint } => format!("{provider} {hint}"),
            Row::Unavailable { provider, reason } => format!("{provider} {reason}"),
        };
        filter
            .split_whitespace()
            .all(|word| text.to_ascii_lowercase().contains(word))
    }
}

/// What the user chose.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    Use { provider: String, model: String },
    AddKey { provider: String },
    Cancel,
}

/// The picker's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picker {
    rows: Vec<Row>,
    /// True until the model lists arrive.
    pub loading: bool,
    filter: String,
    /// Index into `rows` of the highlighted row.
    selected: Option<usize>,
    /// The provider and model in use, marked in the list.
    current: (Option<String>, String),
}

impl Picker {
    /// An empty picker waiting for [`Picker::set_rows`].
    pub fn loading(current_provider: Option<String>, current_model: impl Into<String>) -> Self {
        Picker {
            rows: Vec::new(),
            loading: true,
            filter: String::new(),
            selected: None,
            current: (current_provider, current_model.into()),
        }
    }

    /// Fills the list and highlights the model in use, or else the first choice.
    pub fn set_rows(&mut self, rows: Vec<Row>) {
        self.rows = rows;
        self.loading = false;
        let (provider, model) = &self.current;
        self.selected = self
            .rows
            .iter()
            .position(|row| {
                matches!(row, Row::Model { provider: p, model: m, .. }
                    if m == model && provider.as_deref().is_none_or(|current| current == p))
            })
            .or_else(|| {
                self.visible()
                    .into_iter()
                    .find(|&i| self.rows[i].selectable())
            });
    }

    /// Indices of the rows that match the filter.
    fn visible(&self) -> Vec<usize> {
        (0..self.rows.len())
            .filter(|&i| self.rows[i].matches(&self.filter))
            .collect()
    }

    /// Moves the highlight by `steps` selectable rows; negative is up.
    fn step(&mut self, steps: isize) {
        let choices: Vec<usize> = self
            .visible()
            .into_iter()
            .filter(|&i| self.rows[i].selectable())
            .collect();
        if choices.is_empty() {
            self.selected = None;
            return;
        }
        let at = self
            .selected
            .and_then(|sel| choices.iter().position(|&i| i == sel))
            .unwrap_or(0);
        let to = at
            .saturating_add_signed(steps)
            .min(choices.len().saturating_sub(1));
        self.selected = Some(choices[to]);
    }

    /// Keeps the highlight on a row that matches the filter.
    fn refilter(&mut self) {
        let still_visible = self
            .selected
            .is_some_and(|sel| self.rows[sel].matches(&self.filter));
        if !still_visible {
            self.selected = self
                .visible()
                .into_iter()
                .find(|&i| self.rows[i].selectable());
        }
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
            KeyCode::Up => self.step(-1),
            KeyCode::Down => self.step(1),
            KeyCode::PageUp => self.step(-(PAGE as isize)),
            KeyCode::PageDown => self.step(PAGE as isize),
            KeyCode::Home => self.step(isize::MIN / 2),
            KeyCode::End => self.step(isize::MAX / 2),
            KeyCode::Enter => {
                return match self.selected.map(|i| &self.rows[i]) {
                    Some(Row::Model {
                        provider, model, ..
                    }) => Some(Outcome::Use {
                        provider: provider.clone(),
                        model: model.clone(),
                    }),
                    Some(Row::AddKey { provider, .. }) => Some(Outcome::AddKey {
                        provider: provider.clone(),
                    }),
                    _ => None,
                };
            }
            KeyCode::Backspace => {
                self.filter.pop();
                self.refilter();
            }
            KeyCode::Char(c) if !ctrl => {
                self.filter.push(c);
                self.refilter();
            }
            _ => {}
        }
        None
    }

    /// Rows the picker would like, borders included.
    pub fn wanted_height(&self) -> u16 {
        u16::try_from(self.rows.len().max(1) + 3).unwrap_or(u16::MAX)
    }

    /// Draws the picker into `area`.
    pub fn render(&self, frame: &mut Frame, area: Rect) {
        let block = Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::new().cyan())
            .title(" Choose a model ".bold())
            .title_bottom(
                Line::from(" ↑↓ move · type to filter · Enter choose · Esc cancel ".dim())
                    .right_aligned(),
            )
            .padding(Padding::horizontal(1));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        if inner.height == 0 {
            return;
        }

        let filter_line = if self.filter.is_empty() {
            Line::from("Filter: (type to search)".dim())
        } else {
            Line::from(vec![
                "Filter: ".dim(),
                Span::from(sanitize(&self.filter)).bold(),
            ])
        };
        let list_height = inner.height.saturating_sub(1) as usize;
        let mut lines = vec![filter_line];

        if self.loading {
            lines.push(Line::from("Loading model lists…".dim().italic()));
        } else {
            let visible = self.visible();
            if visible.is_empty() {
                lines.push(Line::from("Nothing matches the filter.".dim()));
            }
            // Scroll so the highlighted row is in view.
            let at = self
                .selected
                .and_then(|sel| visible.iter().position(|&i| i == sel))
                .unwrap_or(0);
            let first = (at + 1).saturating_sub(list_height);
            for &i in visible.iter().skip(first).take(list_height) {
                lines.push(self.row_line(i));
            }
        }
        frame.render_widget(Paragraph::new(lines), inner);
    }

    fn row_line(&self, index: usize) -> Line<'static> {
        let row = &self.rows[index];
        let highlighted = self.selected == Some(index);
        let pointer = if highlighted { "› " } else { "  " };
        let provider = format!("{:<PROVIDER_WIDTH$}", row.provider());
        let mut spans = vec![
            Span::from(pointer).cyan().bold(),
            Span::from(provider).dim(),
        ];
        match row {
            Row::Model { model, detail, .. } => {
                let (current_provider, current_model) = &self.current;
                let is_current = model == current_model
                    && current_provider
                        .as_deref()
                        .is_none_or(|p| p == row.provider());
                spans.push(Span::from(sanitize(model)));
                if !detail.is_empty() {
                    spans.push(Span::from(format!("  {}", sanitize(detail))).dim());
                }
                if is_current {
                    spans.push(Span::from("  (in use)").green());
                }
            }
            Row::AddKey { hint, .. } => {
                spans.push(Span::from("add a key: ").yellow());
                spans.push(Span::from(sanitize(hint)).dim());
            }
            Row::Unavailable { reason, .. } => {
                spans.push(Span::from(sanitize(reason)).dim().italic());
            }
        }
        let line = Line::from(spans);
        if highlighted {
            line.style(Style::new().bold().reversed())
        } else {
            line
        }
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

/// Each known provider, ready to list its models, or why it cannot be used.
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

/// Fetches every provider's models at once and builds the picker's rows.
pub async fn load_rows(
    providers: Vec<(KnownProvider, Result<Provider, ProviderError>)>,
) -> Vec<Row> {
    let tasks: Vec<_> = providers
        .into_iter()
        .map(|(known, resolved)| {
            tokio::spawn(async move {
                match resolved {
                    Ok(provider) => {
                        match tokio::time::timeout(LIST_TIMEOUT, list_models(&provider)).await {
                            Ok(Ok(models)) => model_rows(known, models),
                            Ok(Err(err)) => vec![unavailable(known, &err.to_string())],
                            Err(_) => vec![unavailable(known, "timed out listing models")],
                        }
                    }
                    Err(ProviderError::MissingKey(..)) => vec![Row::AddKey {
                        provider: known.name.to_owned(),
                        hint: known.get_started.to_owned(),
                    }],
                    Err(err) => vec![unavailable(known, &err.to_string())],
                }
            })
        })
        .collect();

    let mut rows = Vec::new();
    for task in tasks {
        rows.extend(task.await.unwrap_or_default());
    }
    // Providers that need setting up go last, after everything usable.
    rows.sort_by_key(|row| match row {
        Row::Model { .. } => 0,
        Row::AddKey { .. } => 1,
        Row::Unavailable { .. } => 2,
    });
    rows
}

fn model_rows(known: KnownProvider, models: Vec<girdle_core::provider::ModelInfo>) -> Vec<Row> {
    if models.is_empty() {
        let reason = if known.name == "ollama" {
            "no models yet: run `ollama pull <model>`"
        } else {
            "no models available"
        };
        return vec![unavailable(known, reason)];
    }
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
            Row::Model {
                provider: known.name.to_owned(),
                model: model.id,
                detail: detail.join(", "),
            }
        })
        .collect()
}

fn unavailable(known: KnownProvider, error: &str) -> Row {
    let reason = if known.name == "ollama"
        && (error.contains("onnect") || error.contains("request failed"))
    {
        format!("not running here ({})", known.get_started)
    } else {
        // Keep the first line of long errors.
        error
            .lines()
            .next()
            .unwrap_or(error)
            .chars()
            .take(120)
            .collect()
    };
    Row::Unavailable {
        provider: known.name.to_owned(),
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn model(provider: &str, model: &str) -> Row {
        Row::Model {
            provider: provider.into(),
            model: model.into(),
            detail: String::new(),
        }
    }

    fn picker() -> Picker {
        let mut picker = Picker::loading(Some("groq".into()), "llama-b");
        picker.set_rows(vec![
            model("openrouter", "free-a:free"),
            model("groq", "llama-a"),
            model("groq", "llama-b"),
            Row::AddKey {
                provider: "gemini".into(),
                hint: "free key".into(),
            },
            Row::Unavailable {
                provider: "ollama".into(),
                reason: "not running".into(),
            },
        ]);
        picker
    }

    fn press(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn starts_on_the_model_in_use_and_moves_over_selectable_rows() {
        let mut picker = picker();
        assert_eq!(picker.selected, Some(2));
        picker.on_key(press(KeyCode::Down));
        assert_eq!(picker.selected, Some(3));
        // The unavailable row is skipped and the end is sticky.
        picker.on_key(press(KeyCode::Down));
        assert_eq!(picker.selected, Some(3));
        assert_eq!(
            picker.on_key(press(KeyCode::Enter)),
            Some(Outcome::AddKey {
                provider: "gemini".into()
            })
        );
        picker.on_key(press(KeyCode::Home));
        assert_eq!(
            picker.on_key(press(KeyCode::Enter)),
            Some(Outcome::Use {
                provider: "openrouter".into(),
                model: "free-a:free".into()
            })
        );
        assert_eq!(picker.on_key(press(KeyCode::Esc)), Some(Outcome::Cancel));
    }

    #[test]
    fn typing_filters_the_list() {
        let mut picker = picker();
        for c in "groq llama-a".chars() {
            picker.on_key(press(KeyCode::Char(c)));
        }
        assert_eq!(picker.visible(), vec![1]);
        assert_eq!(picker.selected, Some(1));
        picker.on_key(press(KeyCode::Backspace));
        picker.on_key(press(KeyCode::Backspace));
        assert_eq!(picker.visible(), vec![1, 2]);
    }

    #[test]
    fn renders_the_list() {
        let picker = picker();
        let mut terminal = Terminal::new(TestBackend::new(80, 10)).unwrap();
        terminal
            .draw(|frame| picker.render(frame, frame.area()))
            .unwrap();
        insta::assert_snapshot!(terminal.backend().to_string());
    }
}
