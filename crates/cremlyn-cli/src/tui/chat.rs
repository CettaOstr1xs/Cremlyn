use std::time::{Duration, Instant};

use cremlyn_core::ai::policy::{WorkspaceMode, WorkspacePolicy};
use cremlyn_core::ai::session::{
    ConversationContext, DEFAULT_CONTEXT_BUDGET, ProviderSelection, build_conversation_context,
};
use cremlyn_core::ai::{AgentEventKind, AgentMode, ApprovalResponse, TurnRequest, start_turn};
use cremlyn_core::{
    AiEffort, AiModelPreset, ChatSessionSummary, CustomAiProvider, GeminiGateway, HistoryStore,
    PendingToolApproval, build_diagnostic_context, curated_ai_models, list_custom_ai_providers,
    new_chat_session_id, normalize_model, redact_custom_ai_message, redact_secrets,
    select_custom_ai_provider, selected_custom_ai_provider,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use super::ai_providers;
use super::theme::palette;
use super::{
    App, DIAMOND_PULSE, DIAMOND_WAVE, Overlay, RightTab, card_block, centered_fixed_rect,
    format_relative_age, truncate,
};

pub(super) fn load_active_custom_provider() -> Option<CustomAiProvider> {
    let active = selected_custom_ai_provider().ok()??;
    list_custom_ai_providers()
        .ok()?
        .into_iter()
        .find(|profile| profile.id == active)
}

pub(super) const TYPING_TICK_MS: u64 = 25;

pub(super) struct TypingAnimation {
    full_text: String,
    pub(super) total_chars: usize,
    pub(super) shown_chars: usize,
    chars_per_tick: usize,
    pub(super) last_step: Instant,
}

impl TypingAnimation {
    #[cfg(test)]
    pub(super) fn new(full_text: String) -> Self {
        let total_chars = full_text.chars().count();
        let chars_per_tick = (total_chars / 45).clamp(3, 28);
        Self {
            full_text,
            total_chars,
            shown_chars: 0,
            chars_per_tick,
            last_step: Instant::now()
                .checked_sub(Duration::from_millis(TYPING_TICK_MS))
                .unwrap_or_else(Instant::now),
        }
    }

    fn advance_if_due(&mut self) -> bool {
        if self.last_step.elapsed() < Duration::from_millis(TYPING_TICK_MS) {
            return false;
        }
        self.shown_chars = self
            .shown_chars
            .saturating_add(self.chars_per_tick)
            .min(self.total_chars);
        self.last_step = Instant::now();
        true
    }

    fn visible_text(&self) -> String {
        self.full_text.chars().take(self.shown_chars).collect()
    }

    fn is_done(&self) -> bool {
        self.shown_chars >= self.total_chars
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ChatRole {
    User,
    Assistant,
    Tool,
    System,
}

#[derive(Debug, Clone)]
pub(super) struct ChatEntry {
    pub(super) role: ChatRole,
    pub(super) text: String,
}

pub(super) fn draw_ai_chat(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let status_span = if app.chat_thinking {
        let gem = DIAMOND_PULSE[app.anim_frame % DIAMOND_PULSE.len()];
        let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
        Span::styled(
            format!(" {gem} THINKING {wave} "),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.chat_typing.is_some() {
        Span::styled(
            " ● TYPING · Enter skips ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.chat_has_key {
        Span::styled(" ● READY · REDACTED ", Style::default().fg(palette().mint))
    } else {
        Span::styled(" ▲ SET API KEY ", Style::default().fg(palette().amber))
    };

    let title_left = Line::from(vec![
        Span::styled(
            " ◆ CREMLYN AI ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            app.custom_chat_provider.as_ref().map_or_else(
                || format!(" {} · {} ", app.chat_model, app.chat_mode.label()),
                |provider| {
                    format!(
                        " {} · {} · {} ",
                        provider.name,
                        provider.model,
                        app.chat_mode.label()
                    )
                },
            ),
            Style::default().fg(palette().sage),
        ),
    ]);

    let block = card_block(title_left)
        .border_style(Style::default().fg(palette().butter))
        .title_top(Line::from(vec![status_span]).alignment(Alignment::Right));

    let inner = block.inner(area);
    frame.render_widget(block, area);

    // Pre-wrap prompt input so the box auto-expands cleanly when messages exceed one line.
    let prompt_inner_w = usize::from(inner.width).saturating_sub(2).max(10);
    let max_input_lines = (usize::from(inner.height) / 3).clamp(3, 6);
    let (prompt_lines, cursor_row) = if app.chat_input.is_empty() && !app.chat_thinking {
        (
            vec![Line::from(vec![
                Span::styled("█", Style::default().fg(palette().butter)),
                Span::styled(
                    if app.chat_has_key {
                        " type a question or /providers"
                    } else {
                        " Enter: Set up API key"
                    },
                    Style::default().fg(palette().sage),
                ),
            ])],
            0usize,
        )
    } else {
        layout_chat_input(&app.chat_input, app.chat_cursor, prompt_inner_w)
    };
    let visible_input_lines = prompt_lines.len().clamp(1, max_input_lines);
    let input_box_height = (visible_input_lines + 2) as u16;

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(4), Constraint::Length(input_box_height)])
        .split(inner);

    let view_width = usize::from(chunks[0].width).max(20);
    let mut lines: Vec<Line<'static>> = Vec::new();

    if app.chat_messages.is_empty() {
        lines.push(Line::raw(""));
        lines.push(Line::from(vec![
            Span::styled("  Welcome to ", Style::default().fg(palette().sage)),
            Span::styled(
                "Cremlyn AI Agent",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                if app.custom_chat_provider.is_some() {
                    ""
                } else {
                    " — web, code, files & Linux."
                },
                Style::default().fg(palette().sage),
            ),
        ]));
        lines.push(Line::raw(""));
        if app.custom_chat_provider.is_some() {
            lines.push(Line::styled(
                "  Custom provider chat · /providers to switch",
                Style::default().fg(palette().sage),
            ));
        } else {
            lines.push(Line::from(vec![
                Span::styled("  Auto-tools: ", Style::default().fg(palette().sage)),
                Span::styled(
                    "web search · fetch URL · files & search · projects · diagnostics",
                    Style::default().fg(palette().mint),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled("  Guarded:    ", Style::default().fg(palette().sage)),
                Span::styled(
                    "run commands · edit files · cleanup · kill PID (asks [Enter/y])",
                    Style::default().fg(palette().amber),
                ),
            ]));
        }
        lines.push(Line::from(vec![
            Span::styled("  Shortcuts:  ", Style::default().fg(palette().sage)),
            Span::styled(
                "/diag",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/history",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/preview",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/model",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/effort",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/new",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().sage)),
            Span::styled(
                "/help",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    } else {
        let last_idx = app.chat_messages.len().saturating_sub(1);
        for (idx, msg) in app.chat_messages.iter().enumerate() {
            let show_cursor =
                idx == last_idx && msg.role == ChatRole::Assistant && app.chat_typing.is_some();
            match msg.role {
                ChatRole::User => push_user_bubble(&mut lines, &msg.text, view_width),
                ChatRole::Assistant => {
                    push_ai_message(&mut lines, &msg.text, view_width, show_cursor);
                }
                ChatRole::Tool => push_tool_line(&mut lines, &msg.text, view_width),
                ChatRole::System => push_system_message(&mut lines, &msg.text, view_width),
            }
        }

        if app.chat_thinking {
            let gem = DIAMOND_PULSE[app.anim_frame % DIAMOND_PULSE.len()];
            let status_text = if app.chat_progress_text.is_empty() {
                format!(
                    "Waiting for {}...",
                    app.chat_model.rsplit('/').next().unwrap_or(&app.chat_model)
                )
            } else {
                app.chat_progress_text.clone()
            };
            for (idx, wrapped) in wrap_words(&status_text, view_width.saturating_sub(6).max(16))
                .into_iter()
                .enumerate()
            {
                let prefix = if idx == 0 {
                    Span::styled(
                        format!("{gem} "),
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Span::raw("  ")
                };
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    prefix,
                    Span::styled(wrapped, Style::default().fg(palette().amber)),
                ]));
            }
        }
    }

    // Because every line is pre-wrapped to `view_width`, `lines.len()` is the exact rendered height.
    let view_height = usize::from(chunks[0].height);
    let max_scroll = lines.len().saturating_sub(view_height);
    let scroll_y = max_scroll
        .saturating_sub(usize::from(app.chat_scroll_from_bottom))
        .min(usize::from(u16::MAX)) as u16;

    let history_view = Paragraph::new(lines).scroll((scroll_y, 0));
    frame.render_widget(history_view, chunks[0]);

    // Auto-expanding multi-line prompt input box with in-place movable cursor
    let prompt_block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if app.chat_thinking {
            palette().amber
        } else {
            palette().border
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Span::styled(
            " ▸ Ask Cremlyn AI (Enter to send) ",
            Style::default().fg(palette().sage),
        ));

    let prompt_scroll = cursor_row
        .saturating_sub(visible_input_lines.saturating_sub(1))
        .min(usize::from(u16::MAX)) as u16;
    frame.render_widget(
        Paragraph::new(prompt_lines)
            .block(prompt_block)
            .scroll((prompt_scroll, 0)),
        chunks[1],
    );
}

pub(super) fn draw_approve_tool_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    pending: &PendingToolApproval,
    scroll: u16,
) {
    let popup = centered_fixed_rect(136, 36, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(" ▲ AI PERMISSION REQUIRED · {} ", pending.tool_name),
        Style::default()
            .fg(palette().canvas)
            .bg(palette().amber)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().amber))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(Line::raw(
            " [↑↓/PgUp/PgDn] scroll · [Enter/y] Allow & Run · [n] Deny · [Esc] Stop ",
        ));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![
        Line::from(vec![
            Span::styled("Action: ", Style::default().fg(palette().sage)),
            Span::styled(
                &pending.action_title,
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::raw(""),
    ];
    for line in pending.impact_preview.lines() {
        lines.push(Line::from(Span::styled(
            line,
            Style::default().fg(palette().butter),
        )));
    }
    frame.render_widget(
        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .scroll((scroll, 0)),
        inner,
    );
}

pub(super) fn draw_model_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    presets: &[AiModelPreset],
    active_model: &str,
    custom_input: Option<&str>,
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(96, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ◆ SELECT AI MODEL ",
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let hint = if custom_input.is_some() {
        " [Enter] apply · [Esc] back to list "
    } else {
        " [↑↓] move · [Enter] select · [c] custom model ID · [Esc] close "
    };
    let block = card_block(title)
        .border_style(Style::default().fg(palette().butter))
        .title_bottom(
            Line::from(Span::styled(hint, Style::default().fg(palette().sage)))
                .alignment(Alignment::Center),
        );

    if let Some(typed) = custom_input {
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        let lines = vec![
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    "  Enter any Gemini, ChatGPT, Claude, or DeepSeek model ID ",
                    Style::default().fg(palette().sage),
                ),
                Span::styled(
                    "(e.g. gpt-4.1, claude-sonnet-4-20250514, deepseek-chat)",
                    Style::default().fg(palette().mint),
                ),
            ]),
            Line::raw(""),
            Line::from(vec![
                Span::styled(
                    "  ▸ ",
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    typed,
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("█", Style::default().fg(palette().butter)),
            ]),
        ];
        frame.render_widget(Paragraph::new(lines), inner);
        return;
    }

    let rows: Vec<Row<'_>> = presets
        .iter()
        .map(|p| {
            let active_mark = if p.id == active_model { "● " } else { "  " };
            let key_badge = if p.key_ready {
                "✓ ready"
            } else {
                "▲ no key"
            };
            let key_color = if p.key_ready {
                palette().mint
            } else {
                palette().amber
            };
            Row::new(vec![
                Cell::from(format!("{active_mark}{}", truncate(p.id, 24))).style(
                    Style::default()
                        .fg(if p.id == active_model {
                            palette().butter
                        } else {
                            Color::Rgb(235, 244, 240)
                        })
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(p.provider_label).style(Style::default().fg(palette().mint)),
                Cell::from(key_badge).style(Style::default().fg(key_color)),
                Cell::from(truncate(p.summary, 48)).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("  MODEL"),
        Cell::from("PROVIDER"),
        Cell::from("KEY"),
        Cell::from("NOTES"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(26),
            Constraint::Length(14),
            Constraint::Length(9),
            Constraint::Min(38),
        ],
    )
    .column_spacing(1)
    .header(header)
    .block(block)
    .row_highlight_style(
        Style::default()
            .bg(palette().forest)
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");
    frame.render_stateful_widget(table, popup, state);
}

pub(super) fn draw_effort_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    active_effort: AiEffort,
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(72, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ◆ REASONING EFFORT ",
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = card_block(title)
        .border_style(Style::default().fg(palette().butter))
        .title_bottom(
            Line::from(Span::styled(
                " [↑↓] move · [Enter] select · [Esc] close ",
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Center),
        );

    let rows: Vec<Row<'_>> = AiEffort::all()
        .into_iter()
        .map(|lvl| {
            let mark = if lvl == active_effort { "● " } else { "  " };
            let badge_color = match lvl {
                AiEffort::Low => palette().mint,
                AiEffort::Medium => palette().butter,
                AiEffort::High => palette().amber,
            };
            Row::new(vec![
                Cell::from(format!("{mark}{}", lvl.label().to_ascii_uppercase())).style(
                    Style::default()
                        .fg(badge_color)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(lvl.description()).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![Cell::from("  LEVEL"), Cell::from("BEHAVIOR")]).style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(rows, [Constraint::Length(12), Constraint::Min(30)])
        .column_spacing(2)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(palette().forest)
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸");
    frame.render_stateful_widget(table, popup, state);
}

pub(super) fn draw_chat_history_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    sessions: &[ChatSessionSummary],
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(76, 18, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(" ◆ CHAT HISTORY ({}) ", sessions.len()),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [Enter] resume · [f] view to fork · [d] delete · [Esc] close ",
        Style::default().fg(palette().sage),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let rows: Vec<Row<'_>> = sessions
        .iter()
        .map(|s| {
            let age = format_relative_age(s.last_message_at);
            let preview = truncate(s.title.trim(), 46);
            Row::new(vec![
                Cell::from(format!("{age:>8}")).style(Style::default().fg(palette().sage)),
                Cell::from(preview).style(Style::default().fg(palette().butter)),
                Cell::from(format!("{:>4}", s.message_count))
                    .style(Style::default().fg(palette().mint)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("     AGE"),
        Cell::from("CONVERSATION"),
        Cell::from("MSGS"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(9),
            Constraint::Min(24),
            Constraint::Length(5),
        ],
    )
    .header(header)
    .block(block)
    .row_highlight_style(
        Style::default()
            .bg(palette().forest)
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");

    frame.render_stateful_widget(table, popup, state);
}

/// Wrap interactive chat input into visual lines and render an in-place cursor at `cursor`.
pub(super) fn layout_chat_input(
    input: &str,
    cursor: usize,
    inner_w: usize,
) -> (Vec<Line<'static>>, usize) {
    let width = inner_w.max(8);
    let chars: Vec<char> = input.chars().collect();
    let total = chars.len();
    let cur = cursor.min(total);

    // Split `chars` into contiguous `(start, end)` visual lines with soft word-wrapping.
    let mut ranges: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    while start < total {
        let remaining = total - start;
        if remaining <= width {
            ranges.push((start, total));
            break;
        }
        let hard_end = start + width;
        let break_pos = (start + 1..hard_end)
            .rev()
            .find(|&idx| chars[idx - 1] == ' ')
            .unwrap_or(hard_end);
        ranges.push((start, break_pos));
        start = break_pos;
    }

    if ranges.is_empty() {
        return (
            vec![Line::from(vec![Span::styled(
                "█",
                Style::default().fg(palette().butter),
            )])],
            0,
        );
    }

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(ranges.len() + 1);
    let mut cursor_row = 0usize;
    let last_idx = ranges.len() - 1;
    let cursor_style = Style::default()
        .fg(palette().forest)
        .bg(palette().butter)
        .add_modifier(Modifier::BOLD);

    for (row_idx, &(s, e)) in ranges.iter().enumerate() {
        if cur >= s && cur < e {
            cursor_row = row_idx;
            let before: String = chars[s..cur].iter().collect();
            let under: String = chars[cur].to_string();
            let after: String = chars[cur + 1..e].iter().collect();
            let mut spans = Vec::with_capacity(3);
            if !before.is_empty() {
                spans.push(Span::styled(before, Style::default().fg(palette().butter)));
            }
            spans.push(Span::styled(under, cursor_style));
            if !after.is_empty() {
                spans.push(Span::styled(after, Style::default().fg(palette().butter)));
            }
            lines.push(Line::from(spans));
        } else if row_idx == last_idx && cur == total {
            let line_text: String = chars[s..e].iter().collect();
            if (e - s) >= width {
                lines.push(Line::from(Span::styled(
                    line_text,
                    Style::default().fg(palette().butter),
                )));
                cursor_row = row_idx + 1;
                lines.push(Line::from(Span::styled(
                    "█",
                    Style::default().fg(palette().butter),
                )));
            } else {
                cursor_row = row_idx;
                lines.push(Line::from(vec![
                    Span::styled(line_text, Style::default().fg(palette().butter)),
                    Span::styled("█", Style::default().fg(palette().butter)),
                ]));
            }
        } else {
            let line_text: String = chars[s..e].iter().collect();
            lines.push(Line::from(Span::styled(
                line_text,
                Style::default().fg(palette().butter),
            )));
        }
    }

    (lines, cursor_row)
}

/// Right-aligned user message bubble (clean Forest pill, no `YOU` badge).
pub(super) fn push_user_bubble(lines: &mut Vec<Line<'static>>, text: &str, view_width: usize) {
    let max_bubble = ((view_width * 72) / 100)
        .max(16)
        .min(view_width.saturating_sub(4));

    for raw_line in text.lines() {
        for wrapped in wrap_words(raw_line, max_bubble) {
            lines.push(
                Line::from(vec![
                    Span::styled(
                        format!(" {wrapped} "),
                        Style::default().fg(palette().butter).bg(palette().forest),
                    ),
                    Span::raw(" "),
                ])
                .alignment(Alignment::Right),
            );
        }
    }
    lines.push(Line::raw(""));
}

/// Left-aligned AI message with clean uniform indents, bullets, bold, and inline code pills (no `AI` badge).
pub(super) fn push_ai_message(
    lines: &mut Vec<Line<'static>>,
    text: &str,
    view_width: usize,
    show_cursor: bool,
) {
    let body_color = Color::Rgb(235, 244, 240);
    let max_body = view_width.saturating_sub(4).max(16);
    let header_idx = lines.len();

    let mut in_code_block = false;
    for raw_line in text.lines() {
        let trimmed = raw_line.trim();
        if trimmed.starts_with("```") {
            in_code_block = !in_code_block;
            continue;
        }
        if trimmed.is_empty() {
            // Avoid double blank lines
            if !lines.last().is_some_and(|l| l.spans.is_empty()) {
                lines.push(Line::raw(""));
            }
            continue;
        }

        if in_code_block {
            for wrapped in wrap_words(trimmed, max_body.saturating_sub(2)) {
                lines.push(Line::from(vec![
                    Span::raw("   "),
                    Span::styled(
                        format!(" {wrapped} "),
                        Style::default().fg(palette().mint).bg(palette().forest),
                    ),
                ]));
            }
            continue;
        }

        // Heading (# / ## / ###)
        if let Some(heading) = strip_markdown_heading(trimmed) {
            for wrapped in wrap_words(heading, max_body) {
                lines.push(Line::from(vec![
                    Span::raw("  "),
                    Span::styled(
                        wrapped,
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]));
            }
            continue;
        }

        // Bullet item (* / -) with crisp 4-space hanging indent
        if let Some(bullet_body) = trimmed
            .strip_prefix("* ")
            .or_else(|| trimmed.strip_prefix("- "))
        {
            let bullet_width = max_body.saturating_sub(2).max(12);
            for (idx, wrapped) in wrap_words(bullet_body.trim(), bullet_width)
                .into_iter()
                .enumerate()
            {
                let mut spans = if idx == 0 {
                    vec![
                        Span::raw("  "),
                        Span::styled("• ", Style::default().fg(palette().mint)),
                    ]
                } else {
                    vec![Span::raw("    ")]
                };
                spans.extend(parse_inline_markdown(&wrapped, body_color));
                lines.push(Line::from(spans));
            }
            continue;
        }

        // Regular paragraph line (uniform 2-space left margin)
        for wrapped in wrap_words(trimmed, max_body) {
            let mut spans = vec![Span::raw("  ")];
            spans.extend(parse_inline_markdown(&wrapped, body_color));
            lines.push(Line::from(spans));
        }
    }
    if show_cursor {
        let cursor = Span::styled("▍", Style::default().fg(palette().butter));
        if lines.len() > header_idx
            && let Some(last) = lines.last_mut()
            && !last.spans.is_empty()
        {
            last.spans.push(cursor);
        } else {
            lines.push(Line::from(vec![Span::raw("  "), cursor]));
        }
    }
    lines.push(Line::raw(""));
}

fn push_tool_line(lines: &mut Vec<Line<'static>>, text: &str, view_width: usize) {
    let max_w = view_width.saturating_sub(6).max(14);
    lines.push(Line::from(vec![
        Span::raw("  "),
        Span::styled("◈ ", Style::default().fg(palette().mint)),
        Span::styled(truncate(text, max_w), Style::default().fg(palette().sage)),
    ]));
}

fn push_system_message(lines: &mut Vec<Line<'static>>, text: &str, view_width: usize) {
    let max_w = view_width.saturating_sub(4).max(16);
    for raw_line in text.lines() {
        for wrapped in wrap_words(raw_line, max_w) {
            lines.push(Line::from(vec![
                Span::raw("  "),
                Span::styled(wrapped, Style::default().fg(palette().sage)),
            ]));
        }
    }
    lines.push(Line::raw(""));
}

fn strip_markdown_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) && line.as_bytes().get(hashes) == Some(&b' ') {
        Some(line[hashes + 1..].trim())
    } else {
        None
    }
}

/// Convert lightweight inline `**bold**` and `` `code` `` markdown into styled Ratatui spans.
pub(super) fn parse_inline_markdown(text: &str, base_color: Color) -> Vec<Span<'static>> {
    let mut spans = Vec::new();
    let mut rest = text;

    while !rest.is_empty() {
        let next_bold = rest.find("**");
        let next_code = rest.find('`');

        let bold_first = match (next_bold, next_code) {
            (Some(b), Some(c)) => b < c,
            (Some(_), None) => true,
            _ => false,
        };

        if bold_first && let Some(b) = next_bold {
            if b > 0 {
                spans.push(Span::styled(
                    rest[..b].to_string(),
                    Style::default().fg(base_color),
                ));
            }
            let after_open = &rest[b + 2..];
            if let Some(close) = after_open.find("**") {
                spans.push(Span::styled(
                    after_open[..close].to_string(),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ));
                rest = &after_open[close + 2..];
            } else {
                spans.push(Span::styled(
                    after_open.to_string(),
                    Style::default().fg(base_color),
                ));
                break;
            }
        } else if let Some(c) = next_code {
            if c > 0 {
                spans.push(Span::styled(
                    rest[..c].to_string(),
                    Style::default().fg(base_color),
                ));
            }
            let after_open = &rest[c + 1..];
            if let Some(close) = after_open.find('`') {
                spans.push(Span::styled(
                    format!(" {} ", &after_open[..close]),
                    Style::default().fg(palette().mint).bg(palette().forest),
                ));
                rest = &after_open[close + 1..];
            } else {
                spans.push(Span::styled(
                    after_open.to_string(),
                    Style::default().fg(base_color),
                ));
                break;
            }
        } else {
            spans.push(Span::styled(
                rest.to_string(),
                Style::default().fg(base_color),
            ));
            break;
        }
    }

    spans
}

/// Word-wrap text cleanly to `max_width` columns (counting visible chars after stripping `**`).
pub(super) fn wrap_words(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 {
        return vec![text.to_string()];
    }
    let mut rows = Vec::new();
    let mut current = String::new();
    let mut current_vis = 0usize;

    for word in text.split_whitespace() {
        let word_vis = word.replace("**", "").chars().count();
        if current.is_empty() {
            if word_vis <= max_width {
                current.push_str(word);
                current_vis = word_vis;
            } else {
                rows.push(truncate(word, max_width));
            }
        } else if current_vis + 1 + word_vis <= max_width {
            current.push(' ');
            current.push_str(word);
            current_vis += 1 + word_vis;
        } else {
            rows.push(std::mem::take(&mut current));
            if word_vis <= max_width {
                current.push_str(word);
                current_vis = word_vis;
            } else {
                rows.push(truncate(word, max_width));
                current_vis = 0;
            }
        }
    }

    if !current.is_empty() {
        rows.push(current);
    }
    if rows.is_empty() {
        rows.push(String::new());
    }
    rows
}

impl App {
    pub(super) fn tick_typing(&mut self) {
        let Some(ref mut anim) = self.chat_typing else {
            return;
        };
        if !anim.advance_if_due() {
            return;
        }
        let visible = anim.visible_text();
        let done = anim.is_done();
        if let Some(last) = self.chat_messages.last_mut()
            && last.role == ChatRole::Assistant
        {
            last.text = visible;
        }
        self.chat_scroll_from_bottom = 0;
        if done {
            self.chat_typing = None;
        }
    }

    pub(super) fn finish_typing(&mut self) {
        if let Some(anim) = self.chat_typing.take() {
            if let Some(last) = self.chat_messages.last_mut()
                && last.role == ChatRole::Assistant
            {
                last.text = anim.full_text;
            }
            self.chat_scroll_from_bottom = 0;
        }
    }

    fn open_chat_history(&mut self, store: Option<&HistoryStore>) {
        let Some(store) = store else {
            self.chat_messages.push(ChatEntry {
                role: ChatRole::System,
                text: String::from("▲ Local SQLite chat history store is unavailable."),
            });
            return;
        };
        match store.list_chat_sessions(25) {
            Ok(sessions) if sessions.is_empty() => {
                self.chat_messages.push(ChatEntry {
                    role: ChatRole::System,
                    text: String::from(
                        "No archived conversations yet. Send a message to start one!",
                    ),
                });
            }
            Ok(sessions) => {
                let mut state = TableState::default();
                state.select(Some(0));
                self.overlay = Overlay::ChatHistory { sessions, state };
            }
            Err(err) => {
                self.chat_messages.push(ChatEntry {
                    role: ChatRole::System,
                    text: format!("▲ Failed to load chat history: {err}"),
                });
            }
        }
    }

    fn load_chat_session(
        &mut self,
        store: &HistoryStore,
        session_id: &str,
        use_saved_provider: bool,
    ) {
        if self.chat_thinking {
            self.set_toast("Wait for the current reply to finish", true);
            return;
        }
        self.finish_typing();
        let metadata = match store.get_chat_session(session_id) {
            Ok(value) => value,
            Err(err) => {
                self.set_toast(err.to_string(), true);
                return;
            }
        };
        super::chat_extensions::stop_children(self);
        self.chat_children = None;
        self.chat_attachments.clear();
        self.chat_pending_attachment = None;
        self.chat_active_path = None;
        self.chat_workspace = metadata
            .as_ref()
            .and_then(|session| session.workspace.clone());
        if use_saved_provider
            && let Some(selection) = metadata
                .as_ref()
                .and_then(|session| session.provider.as_ref())
        {
            let available = match selection {
                ProviderSelection::Builtin { model } => GeminiGateway::from_env(Some(model))
                    .ok()
                    .map(|gateway| (gateway.model().to_owned(), None)),
                ProviderSelection::Custom { id, .. } => list_custom_ai_providers()
                    .ok()
                    .and_then(|profiles| {
                        profiles.into_iter().find(|profile| {
                            &profile.id == id && ProviderSelection::custom(profile) == *selection
                        })
                    })
                    .map(|profile| (profile.model.clone(), Some(profile))),
            };
            if let Some((model, custom)) = available {
                self.chat_model = model;
                self.custom_chat_provider = custom;
                self.refresh_chat_key_status();
                self.chat_mode = if self.chat_workspace.is_some() {
                    AgentMode::Plan
                } else if self.custom_chat_provider.is_some() {
                    AgentMode::Chat
                } else {
                    AgentMode::Diagnose
                };
            }
        }
        let route_matches = metadata
            .as_ref()
            .and_then(|session| session.provider.as_ref())
            == Some(&self.chat_provider_selection());
        match store.load_chat_session(session_id, 80) {
            Ok(rows) => {
                self.chat_messages.clear();
                self.chat_interaction_id = None;
                self.chat_session_id = session_id.to_string();
                for row in rows {
                    let role = match row.role.as_str() {
                        "user" => ChatRole::User,
                        "assistant" => ChatRole::Assistant,
                        "tool" => ChatRole::Tool,
                        _ => ChatRole::System,
                    };
                    if route_matches && let Some(id) = row.interaction_id {
                        self.chat_interaction_id = Some(id);
                    }
                    self.chat_messages.push(ChatEntry {
                        role,
                        text: row.content,
                    });
                }
                self.chat_scroll_from_bottom = 0;
                if route_matches {
                    self.set_toast("✓ Loaded previous AI conversation", false);
                } else {
                    self.set_toast(
                        "Use /fork confirm to reuse this history with the selected provider",
                        true,
                    );
                }
            }
            Err(err) => {
                self.set_toast(format!("▲ Failed to load session: {err}"), true);
            }
        }
    }

    pub(super) fn poll_ai_reply(&mut self, store: Option<&HistoryStore>) {
        while let Some(turn) = &self.chat_turn {
            let event = match turn.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.finish_turn_state();
                    self.set_toast("Chat worker disconnected", true);
                    break;
                }
            };
            match event.kind {
                AgentEventKind::Started => {}
                AgentEventKind::TextDelta(delta) => {
                    let index = if let Some(index) = self.chat_draft {
                        index
                    } else {
                        let index = self.chat_messages.len();
                        self.chat_messages.push(ChatEntry {
                            role: ChatRole::Assistant,
                            text: String::new(),
                        });
                        self.chat_draft = Some(index);
                        index
                    };
                    if let Some(entry) = self.chat_messages.get_mut(index) {
                        entry.text.push_str(&delta);
                    }
                }
                AgentEventKind::ToolStarted { name, .. } => {
                    self.chat_progress_text = format!("Running {name}…");
                }
                AgentEventKind::ToolFinished { name, summary, .. } => {
                    self.chat_progress_text = format!("{name} · {summary}");
                }
                AgentEventKind::ApprovalRequired {
                    action_id,
                    tool_name,
                    action_title,
                    impact_preview,
                } => {
                    self.chat_approval_id = Some(action_id.clone());
                    self.chat_permission_scroll = 0;
                    self.overlay = Overlay::ApproveTool(PendingToolApproval {
                        interaction_id: String::new(),
                        model: self.chat_provider_selection().model().to_owned(),
                        call_id: action_id,
                        tool_name,
                        arguments: serde_json::Value::Null,
                        action_title,
                        impact_preview,
                        tools_so_far: Vec::new(),
                        redactions_applied: 0,
                        continuation_messages: None,
                    });
                }
                AgentEventKind::Completed(reply) => {
                    if let Some(entry) = self
                        .chat_draft
                        .and_then(|idx| self.chat_messages.get_mut(idx))
                    {
                        entry.text = reply.text.clone();
                    } else if !reply.text.is_empty() {
                        self.chat_messages.push(ChatEntry {
                            role: ChatRole::Assistant,
                            text: reply.text.clone(),
                        });
                    }
                    for log in &reply.tools_used {
                        self.chat_messages.push(ChatEntry {
                            role: ChatRole::Tool,
                            text: format!("{} · {}", log.tool, log.summary),
                        });
                    }
                    self.chat_interaction_id = (reply.model
                        == self.chat_provider_selection().model())
                    .then_some(reply.interaction_id.clone())
                    .flatten();
                    if let Some(store) = store
                        && let Some(prompt) = self.chat_turn_prompt.take()
                        && let Err(err) =
                            store.record_chat_exchange(&self.chat_session_id, &prompt, &reply)
                    {
                        self.set_toast(err.to_string(), true);
                    }
                    self.finish_turn_state();
                    if let Some(queued) = self.chat_queued.take() {
                        let saved_draft = std::mem::replace(&mut self.chat_input, queued);
                        self.submit_chat_input(store);
                        if self.chat_input.is_empty() {
                            self.chat_input = saved_draft;
                            self.chat_cursor = self.chat_input.chars().count();
                        }
                    }
                }
                AgentEventKind::Failed(error) => self.finish_interrupted_turn(format!("▲ {error}")),
                AgentEventKind::Cancelled => {
                    self.finish_interrupted_turn(String::from("Reply stopped"))
                }
            }
        }
    }

    fn finish_interrupted_turn(&mut self, message: String) {
        if let Some(entry) = self
            .chat_draft
            .and_then(|idx| self.chat_messages.get_mut(idx))
        {
            entry.role = ChatRole::System;
            entry.text.push_str("\n[Interrupted reply]");
        }
        if let Some(queued) = self.chat_queued.take()
            && self.chat_input.is_empty()
        {
            self.chat_input = queued;
            self.chat_cursor = self.chat_input.chars().count();
        }
        self.chat_messages.push(ChatEntry {
            role: ChatRole::System,
            text: message,
        });
        self.finish_turn_state();
    }

    fn finish_turn_state(&mut self) {
        self.chat_turn = None;
        self.chat_thinking = false;
        self.chat_progress_text.clear();
        self.chat_draft = None;
        self.chat_turn_prompt = None;
        self.chat_approval_id = None;
        self.chat_scroll_from_bottom = 0;
        if matches!(self.overlay, Overlay::ApproveTool(_)) {
            self.overlay = Overlay::None;
        }
    }

    fn stop_chat_turn(&mut self) {
        super::chat_extensions::stop_children(self);
        if let Some(turn) = self.chat_turn.as_ref() {
            turn.cancel();
            self.chat_progress_text = String::from("Stopping…");
        }
    }

    fn resolve_tool_approval(&mut self, action: &str, approved: bool) {
        if let Some(turn) = self.chat_turn.as_ref() {
            let response = if approved {
                ApprovalResponse::Approve
            } else {
                ApprovalResponse::Deny
            };
            turn.respond_to_approval(turn.turn_id(), action, response);
        }
        self.chat_approval_id = None;
    }

    pub(super) fn open_model_picker(&mut self) {
        let presets = curated_ai_models();
        let mut state = TableState::default();
        let active_idx = presets
            .iter()
            .position(|p| p.id == self.chat_model)
            .unwrap_or(0);
        if !presets.is_empty() {
            state.select(Some(active_idx));
        }
        self.overlay = Overlay::ModelPicker {
            presets,
            state,
            custom_input: None,
        };
    }

    pub(super) fn open_ai_keys_overlay(&mut self, return_to_settings: bool) {
        ai_providers::open_ai_keys_overlay(self, return_to_settings);
    }

    pub(super) fn refresh_chat_key_status(&mut self) {
        self.chat_has_key = self.custom_chat_provider.is_some()
            || GeminiGateway::from_env(Some(&self.chat_model)).is_ok();
    }

    pub(super) fn reset_provider_conversation(&mut self) {
        super::chat_extensions::stop_children(self);
        self.chat_children = None;
        self.chat_attachments.clear();
        self.chat_pending_attachment = None;
        self.chat_typing = None;
        self.chat_messages.clear();
        self.chat_interaction_id = None;
        self.chat_session_id = new_chat_session_id("tui");
        self.chat_scroll_from_bottom = 0;
    }

    pub(super) fn use_custom_chat_provider(
        &mut self,
        profile: CustomAiProvider,
    ) -> Result<(), String> {
        select_custom_ai_provider(Some(&profile.id)).map_err(|err| err.to_string())?;
        self.set_custom_chat_provider(profile);
        Ok(())
    }

    pub(super) fn set_custom_chat_provider(&mut self, profile: CustomAiProvider) {
        if self.custom_chat_provider.as_ref() != Some(&profile) {
            self.reset_provider_conversation();
        }
        self.set_toast(
            format!("Selected {} · {}", profile.name, profile.model),
            false,
        );
        self.custom_chat_provider = Some(profile);
        self.chat_mode = AgentMode::Chat;
        self.chat_has_key = true;
    }

    pub(super) fn restore_builtin_chat_provider(&mut self) {
        self.custom_chat_provider = None;
        self.chat_mode = AgentMode::Diagnose;
        self.reset_provider_conversation();
        if let Ok(gateway) = GeminiGateway::from_env(None) {
            self.chat_model = gateway.model().to_owned();
        }
        self.refresh_chat_key_status();
    }

    pub(super) fn apply_model_selection(&mut self, raw: &str) {
        if self.chat_thinking {
            self.set_toast("Wait for the current reply to finish", true);
            return;
        }
        if self.custom_chat_provider.is_some() {
            if let Err(err) = select_custom_ai_provider(None) {
                self.set_toast(err.to_string(), true);
                return;
            }
            self.restore_builtin_chat_provider();
        }
        let chosen = normalize_model(raw);
        if self.chat_model != chosen {
            self.reset_provider_conversation();
        }
        self.chat_model = chosen.clone();
        self.chat_interaction_id = None;
        let key_check = GeminiGateway::from_env(Some(&chosen));
        self.chat_has_key = key_check.is_ok();
        let msg = match key_check {
            Ok(_) => format!(
                "✓ Switched AI model to {chosen} (effort: {}, fresh thread).",
                self.chat_effort.label()
            ),
            Err(err) => format!("✓ Switched AI model to {chosen}.\n▲ {err}"),
        };
        self.chat_messages.push(ChatEntry {
            role: ChatRole::System,
            text: msg,
        });
        self.chat_scroll_from_bottom = 0;
    }

    fn open_effort_picker(&mut self) {
        let mut state = TableState::default();
        let idx = AiEffort::all()
            .iter()
            .position(|&e| e == self.chat_effort)
            .unwrap_or(0);
        state.select(Some(idx));
        self.overlay = Overlay::EffortPicker { state };
    }

    fn apply_effort_selection(&mut self, effort: AiEffort) {
        self.chat_effort = effort;
        self.chat_messages.push(ChatEntry {
            role: ChatRole::System,
            text: format!(
                "✓ Reasoning effort set to `{}` — {}.",
                effort.label(),
                effort.description()
            ),
        });
        self.chat_scroll_from_bottom = 0;
    }

    fn chat_cursor_byte_idx(&self) -> usize {
        let char_len = self.chat_input.chars().count();
        let clamped = self.chat_cursor.min(char_len);
        self.chat_input
            .char_indices()
            .nth(clamped)
            .map_or(self.chat_input.len(), |(byte_idx, _)| byte_idx)
    }

    fn chat_insert_char(&mut self, ch: char) {
        let byte_idx = self.chat_cursor_byte_idx();
        self.chat_input.insert(byte_idx, ch);
        self.chat_cursor = (self.chat_cursor + 1).min(self.chat_input.chars().count());
    }

    fn chat_backspace(&mut self) {
        let char_len = self.chat_input.chars().count();
        let cur = self.chat_cursor.min(char_len);
        if cur == 0 {
            return;
        }
        if let Some((start_byte, ch)) = self.chat_input.char_indices().nth(cur - 1) {
            let end_byte = start_byte + ch.len_utf8();
            self.chat_input.replace_range(start_byte..end_byte, "");
            self.chat_cursor = cur - 1;
        }
    }

    fn chat_delete(&mut self) {
        let char_len = self.chat_input.chars().count();
        let cur = self.chat_cursor.min(char_len);
        if cur >= char_len {
            return;
        }
        if let Some((start_byte, ch)) = self.chat_input.char_indices().nth(cur) {
            let end_byte = start_byte + ch.len_utf8();
            self.chat_input.replace_range(start_byte..end_byte, "");
            self.chat_cursor = cur;
        }
    }

    fn chat_move_cursor_left(&mut self) {
        let char_len = self.chat_input.chars().count();
        self.chat_cursor = self.chat_cursor.min(char_len).saturating_sub(1);
    }

    fn chat_move_cursor_right(&mut self) {
        let char_len = self.chat_input.chars().count();
        self.chat_cursor = (self.chat_cursor + 1).min(char_len);
    }

    fn chat_move_cursor_home(&mut self) {
        self.chat_cursor = 0;
    }

    fn chat_move_cursor_end(&mut self) {
        self.chat_cursor = self.chat_input.chars().count();
    }

    pub(super) fn chat_provider_selection(&self) -> ProviderSelection {
        self.custom_chat_provider.as_ref().map_or_else(
            || ProviderSelection::Builtin {
                model: self.chat_model.clone(),
            },
            ProviderSelection::custom,
        )
    }

    fn prepare_conversation(
        &mut self,
        store: Option<&HistoryStore>,
    ) -> Result<ConversationContext, String> {
        self.finish_typing();
        let context = if let Some(store) = store {
            store
                .bind_chat_session(
                    &self.chat_session_id,
                    self.chat_workspace.as_deref(),
                    &self.chat_provider_selection(),
                )
                .map_err(|err| err.to_string())?;
            store
                .chat_context(&self.chat_session_id, DEFAULT_CONTEXT_BUDGET)
                .map_err(|err| err.to_string())?
        } else {
            let messages: Vec<_> = self
                .chat_messages
                .iter()
                .filter_map(|entry| {
                    let role = match entry.role {
                        ChatRole::User => "user",
                        ChatRole::Assistant => "assistant",
                        _ => return None,
                    };
                    Some((role.to_owned(), entry.text.clone()))
                })
                .collect();
            build_conversation_context(&messages, None, DEFAULT_CONTEXT_BUDGET)
        };
        if context.summary.is_some() {
            self.set_toast("Using a summary of earlier messages", false);
        }
        Ok(context)
    }

    fn fork_chat(&mut self, store: Option<&HistoryStore>, args: &str) {
        if self.chat_thinking {
            self.set_toast("Wait for the current reply to finish", true);
            return;
        }
        let Some(store) = store else {
            self.set_toast("Chat history storage is unavailable", true);
            return;
        };
        let mut parts = args.split_whitespace();
        let first = parts.next();
        let confirmed = first == Some("confirm");
        let row = if confirmed { parts.next() } else { first };
        let through = match row.map(str::parse::<i64>).transpose() {
            Ok(value) if parts.next().is_none() => value,
            _ => {
                self.set_toast(
                    "Use /fork [message-id], or /fork confirm [message-id]",
                    true,
                );
                return;
            }
        };
        let active = self.chat_provider_selection();
        match store.get_chat_session(&self.chat_session_id) {
            Ok(Some(session)) if session.provider.as_ref() == Some(&active) || confirmed => {}
            Ok(Some(_)) => {
                self.set_toast(
                    "Use /fork confirm to reuse this history with the selected provider",
                    true,
                );
                return;
            }
            Ok(None) => {
                self.set_toast("Send a message before forking the conversation", true);
                return;
            }
            Err(err) => {
                self.set_toast(err.to_string(), true);
                return;
            }
        }
        match store.fork_chat_session(&self.chat_session_id, through, Some(&active)) {
            Ok(id) => self.load_chat_session(store, &id, false),
            Err(err) => self.set_toast(err.to_string(), true),
        }
    }

    pub(super) fn submit_chat_input(&mut self, store: Option<&HistoryStore>) {
        let raw = self.chat_input.trim().to_string();
        if raw.is_empty() {
            if !self.chat_has_key {
                self.open_ai_keys_overlay(false);
            }
            return;
        }
        if !self.chat_has_key && !raw.starts_with('/') {
            self.open_ai_keys_overlay(false);
            return;
        }
        self.chat_input.clear();
        self.chat_cursor = 0;
        self.chat_scroll_from_bottom = 0;

        if raw.eq_ignore_ascii_case("/new") || raw.eq_ignore_ascii_case("/clear") {
            if self.chat_thinking {
                self.set_toast("Wait for the current reply to finish", true);
                return;
            }
            self.finish_typing();
            self.reset_provider_conversation();
            self.chat_messages.push(ChatEntry {
                role: ChatRole::System,
                text: String::from(
                    "✓ Started a new conversation (previous threads remain in /history).",
                ),
            });
            return;
        }

        if super::chat_workspace::handle_command(self, &raw, store)
            || super::chat_extensions::handle_command(self, &raw, store)
        {
            return;
        }

        if raw.eq_ignore_ascii_case("/help") {
            self.overlay = Overlay::Help { scroll: 0 };
            return;
        }

        if raw == "/fork" || raw.starts_with("/fork ") {
            self.fork_chat(store, raw.trim_start_matches("/fork").trim());
            return;
        }

        if raw.eq_ignore_ascii_case("/history") {
            self.open_chat_history(store);
            return;
        }

        if raw.eq_ignore_ascii_case("/providers") {
            self.open_ai_keys_overlay(false);
            return;
        }

        if raw.eq_ignore_ascii_case("/model") {
            self.open_model_picker();
            return;
        }

        if let Some(rest) = raw.strip_prefix("/model ") {
            self.apply_model_selection(rest);
            return;
        }

        if raw.eq_ignore_ascii_case("/effort") {
            self.open_effort_picker();
            return;
        }

        if let Some(rest) = raw.strip_prefix("/effort ") {
            if let Some(effort) = AiEffort::parse_input(rest) {
                self.apply_effort_selection(effort);
            } else {
                self.chat_messages.push(ChatEntry {
                    role: ChatRole::System,
                    text: String::from(
                        "▲ Unknown effort level. Use `/effort low`, `/effort medium`, `/effort high`, or bare `/effort` to pick.",
                    ),
                });
            }
            return;
        }

        if raw.eq_ignore_ascii_case("/preview") {
            let history = store.and_then(|s| s.query_history(86_400, 10).ok());
            let bundle = build_diagnostic_context(&self.status, history.as_ref());
            self.chat_messages.push(ChatEntry {
                role: ChatRole::System,
                text: format!(
                    "◆ Redacted payload preview ({} redactions, NOT sent):\n{}",
                    bundle.redactions,
                    bundle.text.trim()
                ),
            });
            return;
        }

        if let Some(mode) = raw.strip_prefix("/mode ") {
            if self.chat_thinking {
                self.set_toast(
                    "Stop or finish the current reply before switching mode",
                    true,
                );
                return;
            }
            let selected = match mode.trim() {
                "chat" => AgentMode::Chat,
                "diagnose" => AgentMode::Diagnose,
                "plan" => AgentMode::Plan,
                "build" => AgentMode::Build,
                "review" => AgentMode::Review,
                _ => {
                    self.set_toast("Use /mode chat, diagnose, plan, build, or review", true);
                    return;
                }
            };
            self.chat_mode = selected;
            self.set_toast(format!("AI mode: {}", selected.label()), false);
            return;
        }

        if self.chat_thinking {
            if self.chat_queued.is_none() && !raw.starts_with('/') {
                self.chat_queued = Some(raw);
                self.set_toast("Follow-up queued", false);
            } else {
                self.chat_input = raw;
                self.chat_cursor = self.chat_input.chars().count();
                self.set_toast("Wait for the current reply to finish", true);
            }
            return;
        }
        let diagnose = raw.eq_ignore_ascii_case("/diag");
        let mode = if diagnose {
            AgentMode::Diagnose
        } else {
            self.chat_mode
        };
        let prompt = if diagnose {
            String::from(
                "Diagnose my Linux workstation health. Highlight resource and system service concerns and suggest next steps.",
            )
        } else {
            raw
        };
        self.begin_chat_turn(prompt, mode, store);
    }

    fn show_chat_send_error(&mut self, draft: String, error: &str) {
        self.chat_input = draft;
        self.chat_cursor = self.chat_input.chars().count();
        self.chat_scroll_from_bottom = 0;
        let text = format!("Could not send: {}", redact_secrets(error).text);
        if !self
            .chat_messages
            .last()
            .is_some_and(|entry| entry.role == ChatRole::System && entry.text == text)
        {
            self.chat_messages.push(ChatEntry {
                role: ChatRole::System,
                text,
            });
        }
    }

    pub(super) fn begin_chat_turn(
        &mut self,
        draft: String,
        mode: AgentMode,
        store: Option<&HistoryStore>,
    ) {
        let context = match self.prepare_conversation(store) {
            Ok(context) => context,
            Err(err) => {
                self.show_chat_send_error(draft, &err);
                return;
            }
        };
        let prompt = if let Some(profile) = self.custom_chat_provider.as_ref() {
            match redact_custom_ai_message(profile, &draft) {
                Ok(clean) => clean,
                Err(err) => {
                    self.show_chat_send_error(draft, &err.to_string());
                    return;
                }
            }
        } else {
            redact_secrets(&draft).text
        };
        let kind = match mode {
            AgentMode::Plan => Some(WorkspaceMode::Plan),
            AgentMode::Build => Some(WorkspaceMode::Build),
            AgentMode::Review => Some(WorkspaceMode::Review),
            _ => None,
        };
        let policy = if let Some(kind) = kind {
            let Some(root) = self.chat_workspace.as_ref() else {
                self.show_chat_send_error(
                    draft,
                    "Select a project with /project before running a workspace turn",
                );
                return;
            };
            match WorkspacePolicy::load(root, kind) {
                Ok(policy) => Some(policy),
                Err(err) => {
                    self.show_chat_send_error(draft, &err.to_string());
                    return;
                }
            }
        } else {
            None
        };
        let request = TurnRequest {
            provider: self.chat_provider_selection(),
            mode,
            prompt: prompt.clone(),
            conversation: context,
            status: (mode == AgentMode::Diagnose).then(|| self.status.clone()),
            history: (mode == AgentMode::Diagnose)
                .then(|| store.and_then(|s| s.query_history(86_400, 10).ok()))
                .flatten(),
            previous_interaction_id: self.chat_interaction_id.clone(),
            effort: self.chat_effort,
            workspace_policy: policy,
            active_path: self.chat_active_path.clone(),
            attachments: self.chat_attachments.items().to_vec(),
        };
        let turn = match start_turn(request) {
            Ok(turn) => turn,
            Err(err) => {
                self.show_chat_send_error(draft, &err.to_string());
                return;
            }
        };
        self.chat_attachments.clear();
        self.chat_messages.push(ChatEntry {
            role: ChatRole::User,
            text: prompt.clone(),
        });
        self.chat_turn_prompt = Some(prompt);
        self.chat_turn = Some(turn);
        self.chat_thinking = true;
        self.chat_progress_text = String::from("Waiting for provider… · Esc stops");
    }
}

pub(super) fn handle_overlay_key(
    app: &mut App,
    code: KeyCode,
    store: Option<&HistoryStore>,
) -> bool {
    match &mut app.overlay {
        Overlay::ChatAttachment { .. } => match code {
            KeyCode::Enter => super::chat_workspace::finish_attachment_preview(app, true),
            KeyCode::Esc => super::chat_workspace::finish_attachment_preview(app, false),
            _ => {}
        },
        Overlay::ApproveTool(pending) => {
            let action = pending.call_id.clone();
            match code {
                KeyCode::Up => {
                    app.chat_permission_scroll = app.chat_permission_scroll.saturating_sub(1)
                }
                KeyCode::Down => {
                    app.chat_permission_scroll = app.chat_permission_scroll.saturating_add(1)
                }
                KeyCode::PageUp => {
                    app.chat_permission_scroll = app.chat_permission_scroll.saturating_sub(10)
                }
                KeyCode::PageDown => {
                    app.chat_permission_scroll = app.chat_permission_scroll.saturating_add(10)
                }
                KeyCode::Home => app.chat_permission_scroll = 0,
                KeyCode::Enter | KeyCode::Char('y' | 'Y' | 'n' | 'N') => {
                    let approved = matches!(code, KeyCode::Enter | KeyCode::Char('y' | 'Y'));
                    app.overlay = Overlay::None;
                    if action == "local-undo" {
                        super::chat_workspace::resolve_undo(app, approved);
                    } else {
                        app.resolve_tool_approval(&action, approved);
                    }
                }
                KeyCode::Esc => {
                    app.overlay = Overlay::None;
                    app.chat_undo = None;
                    app.stop_chat_turn();
                }
                _ => {}
            }
        }
        Overlay::ChatHistory { sessions, state } => {
            let len = sessions.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Enter | KeyCode::Char('f') => {
                    if let Some(idx) = state.selected()
                        && let Some(chosen) = sessions.get(idx)
                    {
                        let session_id = chosen.session_id.clone();
                        app.overlay = Overlay::None;
                        if let Some(s) = store {
                            app.load_chat_session(s, &session_id, code == KeyCode::Enter);
                        }
                    } else {
                        app.overlay = Overlay::None;
                    }
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(idx) = state.selected()
                        && let Some(chosen) = sessions.get(idx)
                    {
                        let session_id = chosen.session_id.clone();
                        if let Some(s) = store
                            && s.delete_chat_session(&session_id).is_ok()
                        {
                            sessions.remove(idx);
                            if sessions.is_empty() {
                                app.overlay = Overlay::None;
                                app.set_toast("✓ Deleted archived conversation", false);
                            } else {
                                state.select(Some(idx.min(sessions.len() - 1)));
                                app.set_toast("✓ Deleted archived conversation", false);
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        Overlay::ModelPicker {
            presets,
            state,
            custom_input,
        } => {
            if let Some(text) = custom_input {
                match code {
                    KeyCode::Esc => {
                        *custom_input = None;
                    }
                    KeyCode::Enter => {
                        let typed = text.trim().to_string();
                        app.overlay = Overlay::None;
                        if !typed.is_empty() {
                            app.apply_model_selection(&typed);
                        }
                    }
                    KeyCode::Backspace => {
                        text.pop();
                    }
                    KeyCode::Char(ch) if !ch.is_control() => {
                        text.push(ch);
                    }
                    _ => {}
                }
                return true;
            }
            let len = presets.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Char('c') => {
                    *custom_input = Some(String::new());
                }
                KeyCode::Enter => {
                    if let Some(idx) = state.selected()
                        && let Some(chosen) = presets.get(idx)
                    {
                        let model_id = chosen.id.to_string();
                        app.overlay = Overlay::None;
                        app.apply_model_selection(&model_id);
                    } else {
                        app.overlay = Overlay::None;
                    }
                }
                _ => {}
            }
        }
        Overlay::EffortPicker { state } => {
            let levels = AiEffort::all();
            let len = levels.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Enter => {
                    let idx = state.selected().unwrap_or(0).min(len - 1);
                    let chosen = levels[idx];
                    app.overlay = Overlay::None;
                    app.apply_effort_selection(chosen);
                }
                _ => {}
            }
        }
        Overlay::AiKeys { .. } => ai_providers::handle_provider_key(app, code),
        _ => return false,
    }
    true
}

pub(super) fn handle_chat_key(app: &mut App, store: Option<&HistoryStore>, code: KeyCode) {
    match code {
        KeyCode::Esc => {
            if app.chat_thinking {
                app.stop_chat_turn();
            } else if app.chat_typing.is_some() {
                app.finish_typing();
            } else {
                app.switch_right_tab(RightTab::Processes, store);
            }
        }
        KeyCode::Tab => {
            app.switch_right_tab(app.right_tab.next(), store);
        }
        KeyCode::F(1) => {
            app.overlay = Overlay::Help { scroll: 0 };
        }
        KeyCode::Enter => {
            if app.chat_input.is_empty() && app.chat_typing.is_some() {
                app.finish_typing();
            } else {
                app.submit_chat_input(store);
            }
        }
        KeyCode::Char(' ') if app.chat_input.is_empty() && app.chat_typing.is_some() => {
            app.finish_typing();
        }
        KeyCode::Backspace => {
            app.chat_backspace();
        }
        KeyCode::Delete => {
            app.chat_delete();
        }
        KeyCode::Left => {
            app.chat_move_cursor_left();
        }
        KeyCode::Right => {
            app.chat_move_cursor_right();
        }
        KeyCode::Home => {
            app.chat_move_cursor_home();
        }
        KeyCode::End => {
            app.chat_move_cursor_end();
        }
        KeyCode::Up => {
            app.chat_scroll_from_bottom = app.chat_scroll_from_bottom.saturating_add(2);
        }
        KeyCode::Down => {
            app.chat_scroll_from_bottom = app.chat_scroll_from_bottom.saturating_sub(2);
        }
        KeyCode::PageUp => {
            app.chat_scroll_from_bottom = app.chat_scroll_from_bottom.saturating_add(8);
        }
        KeyCode::PageDown => {
            app.chat_scroll_from_bottom = app.chat_scroll_from_bottom.saturating_sub(8);
        }
        KeyCode::Char(ch) if !ch.is_control() => {
            app.chat_insert_char(ch);
        }
        _ => {}
    }
}
