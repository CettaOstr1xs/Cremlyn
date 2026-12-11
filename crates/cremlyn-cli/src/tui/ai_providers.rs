use std::fmt;
use std::sync::{Arc, Mutex, mpsc};
use std::thread;

use cremlyn_core::{
    AiProviderKeyStatus, CustomAiProvider, CustomProviderDraft, EndpointKind, ProviderProbeResult,
    ProviderProtocol, ProviderRoute, default_ai_model_for_provider, list_ai_provider_keys,
    list_custom_ai_providers, probe_custom_ai_provider, remove_ai_provider_key,
    remove_custom_ai_provider, resolve_custom_provider_route, save_ai_provider_key,
    save_custom_ai_provider_with_route,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Clear, Paragraph};

use super::settings::SettingsTab;
use super::theme::palette;
use super::{App, Overlay, card_block, centered_fixed_rect, truncate};

#[derive(Clone)]
pub(super) struct ProviderManager {
    builtins: Vec<AiProviderKeyStatus>,
    custom: Vec<CustomAiProvider>,
    selected: usize,
    editing: Option<ProviderEditor>,
    error: Option<String>,
    confirm_remove: bool,
    probe: Option<ProbeReceiver>,
    notice: Option<String>,
    models: Option<(Vec<String>, usize)>,
}

type ProbeReceiver = Arc<Mutex<mpsc::Receiver<Result<ProviderProbeResult, String>>>>;

impl fmt::Debug for ProviderManager {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProviderManager")
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

#[derive(Clone)]
enum ProviderEditor {
    Builtin(String),
    Custom(CustomEditor),
}

#[derive(Clone)]
struct CustomEditor {
    id: Option<String>,
    field: usize,
    inputs: [String; 4],
    route: ProviderRoute,
    key_saved: bool,
    clear_key: bool,
}

impl Default for CustomEditor {
    fn default() -> Self {
        Self {
            id: None,
            field: 0,
            inputs: Default::default(),
            route: ProviderRoute {
                kind: EndpointKind::ApiBase,
                ..ProviderRoute::default()
            },
            key_saved: false,
            clear_key: false,
        }
    }
}

impl CustomEditor {
    fn edit(profile: &CustomAiProvider) -> Self {
        Self {
            id: Some(profile.id.clone()),
            field: 0,
            inputs: [
                profile.name.clone(),
                profile.endpoint.clone(),
                profile.model.clone(),
                String::new(),
            ],
            route: profile.route,
            key_saved: profile.has_key,
            clear_key: false,
        }
    }

    fn draft(&self) -> CustomProviderDraft<'_> {
        let [name, endpoint, model, key] = &self.inputs;
        let key = if !key.is_empty() || self.clear_key {
            Some(key.as_str())
        } else {
            None
        };
        CustomProviderDraft {
            id: self.id.as_deref(),
            name,
            endpoint,
            model,
            key,
            route: self.route,
        }
    }
}

impl ProviderManager {
    fn new(active: Option<&CustomAiProvider>) -> Self {
        let mut manager = Self {
            builtins: list_ai_provider_keys(),
            custom: Vec::new(),
            selected: 0,
            editing: None,
            error: None,
            confirm_remove: false,
            probe: None,
            notice: None,
            models: None,
        };
        manager.reload_custom();
        if let Some(index) =
            active.and_then(|active| manager.custom.iter().position(|p| p.id == active.id))
        {
            manager.selected = manager.builtins.len() + index;
        }
        manager
    }

    fn reload_custom(&mut self) {
        match list_custom_ai_providers() {
            Ok(profiles) => self.custom = profiles,
            Err(err) => self.error = Some(err.to_string()),
        }
        self.selected = self.selected.min(self.last_row());
    }

    fn last_row(&self) -> usize {
        self.builtins.len() + self.custom.len()
    }

    fn chosen_custom(&self) -> Option<&CustomAiProvider> {
        self.selected
            .checked_sub(self.builtins.len())
            .and_then(|index| self.custom.get(index))
    }

    fn save_editor(&mut self, app: &mut App) -> Result<(), String> {
        match self.editing.as_ref() {
            Some(ProviderEditor::Builtin(input)) => {
                let provider = &self.builtins[self.selected];
                save_ai_provider_key(provider.id, input).map_err(|err| err.to_string())?;
                let model =
                    default_ai_model_for_provider(provider.id).map_err(|err| err.to_string())?;
                self.builtins = list_ai_provider_keys();
                app.apply_model_selection(model);
            }
            Some(ProviderEditor::Custom(input)) => {
                let profile = save_custom_ai_provider_with_route(input.draft())
                    .map_err(|err| err.to_string())?;
                self.reload_custom();
                if let Some(index) = self.custom.iter().position(|item| item.id == profile.id) {
                    self.selected = self.builtins.len() + index;
                }
                app.set_custom_chat_provider(profile);
            }
            None => return Ok(()),
        }
        self.editing = None;
        Ok(())
    }

    fn remove_selected(&mut self, app: &mut App) -> Result<(), String> {
        if let Some(provider) = self.builtins.get(self.selected) {
            remove_ai_provider_key(provider.id).map_err(|err| err.to_string())?;
            self.builtins = list_ai_provider_keys();
            app.refresh_chat_key_status();
        } else if let Some(provider) = self.chosen_custom() {
            remove_custom_ai_provider(&provider.id).map_err(|err| err.to_string())?;
            if app
                .custom_chat_provider
                .as_ref()
                .is_some_and(|active| active.id == provider.id)
            {
                app.restore_builtin_chat_provider();
            }
            self.reload_custom();
        }
        Ok(())
    }

    fn select_or_edit(&mut self, app: &mut App, edit: bool) -> Result<(), String> {
        if let Some(provider) = self.builtins.get(self.selected) {
            if edit || provider.source.is_none() {
                self.editing = Some(ProviderEditor::Builtin(String::new()));
            } else {
                let model =
                    default_ai_model_for_provider(provider.id).map_err(|err| err.to_string())?;
                app.apply_model_selection(model);
            }
        } else if let Some(profile) = self.chosen_custom() {
            if edit {
                self.editing = Some(ProviderEditor::Custom(CustomEditor::edit(profile)));
            } else {
                app.use_custom_chat_provider(profile.clone())?;
            }
        } else {
            self.editing = Some(ProviderEditor::Custom(CustomEditor::default()));
        }
        Ok(())
    }

    fn start_probe(&mut self, list_models: bool) {
        let Some(ProviderEditor::Custom(editor)) = self.editing.clone() else {
            return;
        };
        let (tx, rx) = mpsc::channel();
        self.probe = Some(Arc::new(Mutex::new(rx)));
        self.notice = Some(String::from(if list_models {
            "Loading models…"
        } else {
            "Testing connection…"
        }));
        self.error = None;
        thread::spawn(move || {
            let result = probe_custom_ai_provider(editor.draft(), list_models)
                .map_err(|err| err.to_string());
            let _ = tx.send(result);
        });
    }

    fn poll_probe(&mut self) -> bool {
        let Some(receiver) = &self.probe else {
            return false;
        };
        let result = match receiver.lock().ok().map(|rx| rx.try_recv()) {
            Some(Ok(result)) => result,
            Some(Err(mpsc::TryRecvError::Empty)) => return false,
            _ => Err(String::from("Provider check ended unexpectedly")),
        };
        self.probe = None;
        self.notice = None;
        match result {
            Ok(ProviderProbeResult::Connected) => {
                self.notice = Some(String::from("Connection successful"))
            }
            Ok(ProviderProbeResult::Models(models)) => self.models = Some((models, 0)),
            Err(err) => self.error = Some(err),
        }
        true
    }

    /// Returns true when the manager should close.
    fn handle_key(&mut self, app: &mut App, code: KeyCode) -> bool {
        if self.confirm_remove {
            self.confirm_remove = false;
            if code == KeyCode::Enter {
                self.error = self.remove_selected(app).err();
            }
            return false;
        }
        if let Some((models, selected)) = &mut self.models {
            match code {
                KeyCode::Up => *selected = selected.saturating_sub(1),
                KeyCode::Down => *selected = (*selected + 1).min(models.len().saturating_sub(1)),
                KeyCode::Enter => {
                    if let Some(ProviderEditor::Custom(editor)) = self.editing.as_mut()
                        && let Some(model) = models.get(*selected)
                    {
                        editor.inputs[2] = model.clone();
                    }
                    self.models = None;
                }
                KeyCode::Esc => self.models = None,
                _ => {}
            }
            return false;
        }
        if self.probe.is_some() {
            if code == KeyCode::Esc {
                self.probe = None;
                self.notice = None;
            }
            return false;
        }
        if matches!(self.editing, Some(ProviderEditor::Custom(_)))
            && matches!(code, KeyCode::F(3) | KeyCode::F(4))
        {
            self.start_probe(code == KeyCode::F(3));
            return false;
        }
        if let Some(editor) = self.editing.as_mut() {
            self.error = None;
            self.notice = None;
            match code {
                KeyCode::Esc => self.editing = None,
                KeyCode::Enter => self.error = self.save_editor(app).err(),
                code => match editor {
                    ProviderEditor::Builtin(input) => edit_text(input, code),
                    ProviderEditor::Custom(editor) => match code {
                        KeyCode::F(5) => {
                            editor.route.protocol = match editor.route.protocol {
                                ProviderProtocol::ChatCompletions => ProviderProtocol::Responses,
                                ProviderProtocol::Responses => ProviderProtocol::ChatCompletions,
                            }
                        }
                        KeyCode::F(6) => editor.route.images = !editor.route.images,
                        KeyCode::F(7) => editor.route.streaming = !editor.route.streaming,
                        KeyCode::F(2) => {
                            editor.route.kind = match editor.route.kind {
                                EndpointKind::ApiBase => EndpointKind::FullEndpoint,
                                EndpointKind::FullEndpoint => EndpointKind::ApiBase,
                            }
                        }
                        KeyCode::Up | KeyCode::BackTab => editor.field = (editor.field + 3) % 4,
                        KeyCode::Down | KeyCode::Tab => editor.field = (editor.field + 1) % 4,
                        _ => {
                            edit_text(&mut editor.inputs[editor.field], code);
                            if editor.field == 3 {
                                editor.clear_key = code == KeyCode::Delete;
                            }
                        }
                    },
                },
            }
            return false;
        }
        if matches!(code, KeyCode::Esc | KeyCode::Char('q')) {
            return true;
        }
        let mutation = matches!(code, KeyCode::Enter | KeyCode::Char(' ' | 'e' | 'x'));
        if mutation && app.chat_thinking {
            self.error = Some(String::from("Wait for the current reply to finish"));
            return false;
        }
        match code {
            KeyCode::Down | KeyCode::Char('j') => {
                self.selected = (self.selected + 1).min(self.last_row())
            }
            KeyCode::Up | KeyCode::Char('k') => self.selected = self.selected.saturating_sub(1),
            KeyCode::Home => self.selected = 0,
            KeyCode::End => self.selected = self.last_row(),
            KeyCode::Enter | KeyCode::Char(' ' | 'e') => {
                self.error = self.select_or_edit(app, code == KeyCode::Char('e')).err();
            }
            KeyCode::Char('x') if self.selected != self.last_row() => {
                self.confirm_remove = true;
                self.error = None;
            }
            _ => {}
        }
        false
    }
}

fn edit_text(input: &mut String, code: KeyCode) {
    match code {
        KeyCode::Backspace => {
            input.pop();
        }
        KeyCode::Delete => input.clear(),
        KeyCode::Char(ch) if !ch.is_control() && input.len() < 4096 => input.push(ch),
        _ => {}
    }
}

pub(super) fn open_ai_keys_overlay(app: &mut App, return_to_settings: bool) {
    app.overlay = Overlay::AiKeys {
        manager: ProviderManager::new(app.custom_chat_provider.as_ref()),
        return_to_settings,
    };
}

pub(super) fn handle_provider_key(app: &mut App, code: KeyCode) {
    let Overlay::AiKeys {
        mut manager,
        return_to_settings,
    } = std::mem::replace(&mut app.overlay, Overlay::None)
    else {
        return;
    };
    if !manager.handle_key(app, code) {
        app.overlay = Overlay::AiKeys {
            manager,
            return_to_settings,
        };
    } else if return_to_settings {
        app.overlay = Overlay::Settings {
            tab: SettingsTab::General,
            selected_row: 5,
            theme_idx: app.saved_theme.index(),
        };
    }
}

pub(super) fn poll_provider_probe(app: &mut App) -> bool {
    match &mut app.overlay {
        Overlay::AiKeys { manager, .. } => manager.poll_probe(),
        _ => false,
    }
}

pub(super) fn draw_ai_keys_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    manager: &ProviderManager,
    active: Option<&CustomAiProvider>,
) {
    let popup = centered_fixed_rect(112, 21, area);
    frame.render_widget(Clear, popup);
    let footer = if manager.models.is_some() {
        "[↑↓] choose model  [Enter] select  [Esc] back"
    } else if manager.confirm_remove {
        "[Enter] remove  [Esc] cancel"
    } else if matches!(manager.editing, Some(ProviderEditor::Custom(_))) {
        "[F2] URL type  [F3] models  [F4] test  [Enter] save  [Esc] back"
    } else if manager.editing.is_some() {
        "[Enter] save key  [Esc] cancel"
    } else {
        "[↑↓] move  [Enter] select/setup  [e] edit  [x] remove  [Esc] back"
    };
    let block = card_block(Line::raw(" ◆ AI Providers & API Keys "))
        .border_style(Style::default().fg(palette().butter))
        .title_bottom(Line::raw(footer));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);
    let sections = Layout::vertical([Constraint::Min(1), Constraint::Length(2)]).split(inner);

    let normal = Style::default().fg(palette().mint);
    let muted = Style::default().fg(palette().sage);
    let highlight = Style::default()
        .fg(palette().butter)
        .bg(palette().forest)
        .add_modifier(Modifier::BOLD);

    let lines = if let Some((models, selected)) = &manager.models {
        let offset = selected
            .saturating_add(1)
            .saturating_sub(usize::from(sections[0].height));
        models
            .iter()
            .enumerate()
            .skip(offset)
            .map(|(index, model)| {
                Line::styled(
                    truncate(model, usize::from(inner.width)),
                    if index == *selected {
                        highlight
                    } else {
                        normal
                    },
                )
            })
            .collect()
    } else {
        match &manager.editing {
            Some(ProviderEditor::Builtin(input)) => {
                let label = manager.builtins[manager.selected].label;
                vec![
                    Line::styled(format!(" Enter {label} API key"), normal),
                    Line::styled(
                        format!(" {}█", "•".repeat(input.chars().count().min(48))),
                        highlight,
                    ),
                ]
            }
            Some(ProviderEditor::Custom(editor)) => {
                let mut lines = vec![
                    Line::styled(
                        format!(
                            " {} · Images {} [F6] · Stream {} [F7]",
                            if editor.route.protocol == ProviderProtocol::Responses {
                                "Responses [F5]"
                            } else {
                                "Chat Completions [F5]"
                            },
                            if editor.route.images { "on" } else { "off" },
                            if editor.route.streaming { "on" } else { "off" }
                        ),
                        normal,
                    ),
                    Line::styled(
                        if editor.route.kind == EndpointKind::ApiBase {
                            " Example API base URL: https://example.com/v1"
                        } else {
                            " Example full endpoint: https://example.com/v1/chat/completions"
                        },
                        muted,
                    ),
                    Line::raw(""),
                ];
                let url_label = if editor.route.kind == EndpointKind::ApiBase {
                    "API base URL"
                } else {
                    "Full endpoint"
                };
                for (index, (label, input)) in ["Name", url_label, "Model ID", "API key"]
                    .iter()
                    .zip(&editor.inputs)
                    .enumerate()
                {
                    let value = match (index, input.is_empty()) {
                        (3, false) => "•".repeat(input.chars().count().min(48)),
                        (3, true) if editor.clear_key => String::from("(clear stored key)"),
                        (3, true) if editor.key_saved => String::from("(saved key)"),
                        (3, true) => String::from("(optional for loopback)"),
                        _ => truncate(input, usize::from(inner.width).saturating_sub(16)),
                    };
                    let style = if index == editor.field {
                        highlight
                    } else {
                        normal
                    };
                    lines.push(Line::styled(format!(" {label:<10} {value}"), style));
                }
                if let Ok(route) = resolve_custom_provider_route(&editor.inputs[1], editor.route) {
                    lines.push(Line::styled(
                        format!(
                            " Send to {}",
                            truncate(
                                &route.request_url,
                                usize::from(inner.width).saturating_sub(10)
                            )
                        ),
                        muted,
                    ));
                }
                lines
            }
            None => {
                let mut rows: Vec<(String, String)> = manager
                    .builtins
                    .iter()
                    .map(|provider| {
                        (
                            provider.label.to_owned(),
                            if provider.source.is_some() {
                                "Key ready"
                            } else {
                                "Set up API key"
                            }
                            .to_owned(),
                        )
                    })
                    .collect();
                rows.extend(manager.custom.iter().map(|profile| {
                    (
                        profile.name.clone(),
                        if active.is_some_and(|active| active.id == profile.id) {
                            "Active custom provider"
                        } else {
                            "Custom provider"
                        }
                        .to_owned(),
                    )
                }));
                rows.push((String::from("Add custom provider"), String::new()));
                let capacity = usize::from(sections[0].height);
                let offset = manager.selected.saturating_add(1).saturating_sub(capacity);
                rows.into_iter()
                    .enumerate()
                    .skip(offset)
                    .map(|(index, (name, status))| {
                        let selected = index == manager.selected;
                        let marker = if selected { '▸' } else { ' ' };
                        let name =
                            truncate(&name, usize::from(inner.width).saturating_sub(28).max(1));
                        Line::from(vec![
                            Span::styled(
                                format!(" {marker} {name:<22}"),
                                if selected { highlight } else { normal },
                            ),
                            Span::styled(status, muted),
                        ])
                    })
                    .collect()
            }
        }
    };
    frame.render_widget(Paragraph::new(lines), sections[0]);
    let feedback = if let Some(error) = &manager.error {
        Line::styled(
            truncate(error, usize::from(inner.width)),
            Style::default().fg(palette().coral),
        )
    } else if let Some(notice) = &manager.notice {
        Line::styled(notice.as_str(), normal)
    } else if manager.confirm_remove {
        Line::styled(
            "Remove the selected saved credential or custom profile?",
            highlight,
        )
    } else if matches!(manager.editing, Some(ProviderEditor::Custom(_))) {
        Line::styled(
            "Use /mode diagnose in Chat to enable compatible tools.",
            muted,
        )
    } else {
        Line::styled(
            "Choose a provider or add an OpenAI-compatible endpoint.",
            muted,
        )
    };
    frame.render_widget(Paragraph::new(feedback), sections[1]);
}
