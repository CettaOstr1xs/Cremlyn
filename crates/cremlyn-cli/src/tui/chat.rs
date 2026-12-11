use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use cremlyn_core::{
    AgentTurn, AiEffort, AiModelPreset, ChatSessionSummary, CustomAiProvider, GeminiGateway,
    HistoryStore, PendingToolApproval, ask_custom_ai_provider, build_diagnostic_context,
    curated_ai_models, list_custom_ai_providers, new_chat_session_id, normalize_model,
    redact_custom_ai_message, select_custom_ai_provider, selected_custom_ai_provider,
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

pub(super) enum ChatWorkerMsg {
    Progress(String),
    Done(Box<std::result::Result<AgentTurn, String>>),
}

pub(super) struct TypingAnimation {
    full_text: String,
    pub(super) total_chars: usize,
    pub(super) shown_chars: usize,
    chars_per_tick: usize,
    pub(super) last_step: Instant,
}

impl TypingAnimation {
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
                || format!(" {} · effort:{} ", app.chat_model, app.chat_effort.label()),
                |provider| format!(" {} · {} ", provider.name, provider.model),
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
) {
    let popup = centered_fixed_rect(72, 13, area);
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
        .title(title);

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
    lines.push(Line::raw(""));
    lines.push(Line::from(vec![
        Span::styled(
            " Enter / y ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" Allow & Run    ", Style::default().fg(palette().butter)),
        Span::styled(
            " n / Esc ",
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(" Deny", Style::default().fg(palette().sage)),
    ]));

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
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
        " [Enter] load · [d] delete · [Esc] close ",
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
fn wrap_words(text: &str, max_width: usize) -> Vec<String> {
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

    fn load_chat_session(&mut self, store: &HistoryStore, session_id: &str) {
        if self.chat_thinking {
            self.set_toast("Wait for the current reply to finish", true);
            return;
        }
        self.finish_typing();
        match store.load_chat_session(session_id, 80) {
            Ok(rows) => {
                self.chat_messages.clear();
                self.chat_interaction_id = None;
                self.chat_session_id = session_id.to_string();
                for row in rows {
                    let role = if row.role == "user" {
                        ChatRole::User
                    } else {
                        ChatRole::Assistant
                    };
                    if self.custom_chat_provider.is_none() {
                        if let Some(id) = row.interaction_id {
                            self.chat_interaction_id = Some(id);
                        }
                        if let Some(model) = row.model {
                            self.chat_model = model;
                        }
                    }
                    self.chat_messages.push(ChatEntry {
                        role,
                        text: row.content,
                    });
                }
                self.chat_scroll_from_bottom = 0;
                self.set_toast("✓ Loaded previous AI conversation", false);
            }
            Err(err) => {
                self.set_toast(format!("▲ Failed to load session: {err}"), true);
            }
        }
    }

    pub(super) fn poll_ai_reply(&mut self, store: Option<&HistoryStore>) {
        let mut received_any = false;
        loop {
            let msg = match self.chat_rx.as_ref() {
                Some(rx) => rx.try_recv(),
                None => return,
            };
            match msg {
                Ok(ChatWorkerMsg::Progress(status)) => {
                    received_any = true;
                    self.chat_progress_text = status;
                    self.anim_frame = self.anim_frame.wrapping_add(1);
                }
                Ok(ChatWorkerMsg::Done(done)) => match *done {
                    Ok(AgentTurn::Completed(reply)) => {
                        self.chat_thinking = false;
                        self.chat_progress_text.clear();
                        self.chat_rx = None;
                        if self.custom_chat_provider.is_none() {
                            self.chat_model = reply.model.clone();
                        }
                        self.chat_interaction_id = reply.interaction_id.clone();
                        for tool_log in &reply.tools_used {
                            self.chat_messages.push(ChatEntry {
                                role: ChatRole::Tool,
                                text: format!("{} · {}", tool_log.tool, tool_log.summary),
                            });
                        }
                        if let Some(s) = store {
                            let _ = s.record_chat_message(
                                &self.chat_session_id,
                                "assistant",
                                &reply.text,
                                self.custom_chat_provider
                                    .is_none()
                                    .then_some(reply.model.as_str()),
                                reply.interaction_id.as_deref(),
                            );
                        }
                        if reply.text.is_empty() {
                            self.chat_messages.push(ChatEntry {
                                role: ChatRole::Assistant,
                                text: String::new(),
                            });
                        } else {
                            self.chat_messages.push(ChatEntry {
                                role: ChatRole::Assistant,
                                text: String::new(),
                            });
                            self.chat_typing = Some(TypingAnimation::new(reply.text));
                        }
                        self.chat_scroll_from_bottom = 0;
                        return;
                    }
                    Ok(AgentTurn::NeedsApproval(pending)) => {
                        self.chat_thinking = false;
                        self.chat_progress_text.clear();
                        self.chat_rx = None;
                        self.chat_model = pending.model.clone();
                        self.chat_interaction_id = if pending.interaction_id.is_empty() {
                            None
                        } else {
                            Some(pending.interaction_id.clone())
                        };
                        self.overlay = Overlay::ApproveTool(pending);
                        self.chat_scroll_from_bottom = 0;
                        return;
                    }
                    Err(err_msg) => {
                        self.chat_thinking = false;
                        self.chat_progress_text.clear();
                        self.chat_rx = None;
                        self.chat_messages.push(ChatEntry {
                            role: ChatRole::System,
                            text: format!("▲ {err_msg}"),
                        });
                        self.chat_scroll_from_bottom = 0;
                        return;
                    }
                },
                Err(mpsc::TryRecvError::Disconnected) => {
                    self.chat_thinking = false;
                    self.chat_progress_text.clear();
                    self.chat_rx = None;
                    self.chat_messages.push(ChatEntry {
                        role: ChatRole::System,
                        text: String::from("▲ AI worker disconnected unexpectedly"),
                    });
                    return;
                }
                Err(mpsc::TryRecvError::Empty) => {
                    if !received_any {
                        self.anim_frame = self.anim_frame.wrapping_add(1);
                    }
                    return;
                }
            }
        }
    }

    fn resolve_tool_approval(&mut self, pending: PendingToolApproval, approved: bool) {
        let gateway = match GeminiGateway::from_env(Some(&pending.model)) {
            Ok(gw) => gw.with_effort(self.chat_effort),
            Err(err) => {
                self.chat_messages.push(ChatEntry {
                    role: ChatRole::System,
                    text: format!("▲ {err}"),
                });
                return;
            }
        };

        let (tx, rx) = mpsc::channel();
        self.chat_rx = Some(rx);
        self.chat_thinking = true;
        self.chat_progress_text = if approved {
            format!("Running approved action: {}...", pending.action_title)
        } else {
            String::from("Notifying AI that action was cancelled...")
        };
        self.chat_scroll_from_bottom = 0;

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let mut on_progress = |msg: &str| {
                let _ = progress_tx.send(ChatWorkerMsg::Progress(msg.to_string()));
            };
            let res = gateway
                .resolve_approval_with_progress(&pending, approved, &mut on_progress)
                .map_err(|e| e.to_string());
            let _ = tx.send(ChatWorkerMsg::Done(Box::new(res)));
        });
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

    fn reset_provider_conversation(&mut self) {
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
        self.chat_has_key = true;
    }

    pub(super) fn restore_builtin_chat_provider(&mut self) {
        self.custom_chat_provider = None;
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
            self.chat_messages.clear();
            self.chat_interaction_id = None;
            self.chat_session_id = new_chat_session_id("tui");
            self.chat_messages.push(ChatEntry {
                role: ChatRole::System,
                text: String::from(
                    "✓ Started a new conversation (previous threads remain in /history).",
                ),
            });
            return;
        }

        if raw.eq_ignore_ascii_case("/help") {
            self.overlay = Overlay::Help;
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

        if self.chat_thinking {
            self.set_toast("Wait for current AI reply to finish", true);
            return;
        }

        if let Some(provider) = &self.custom_chat_provider {
            if raw.eq_ignore_ascii_case("/diag") {
                self.set_toast("Choose a built-in provider for diagnostics", true);
            } else {
                self.submit_custom_chat(provider.clone(), raw, store);
            }
            return;
        }

        let prompt = if raw.eq_ignore_ascii_case("/diag") {
            String::from(
                "Diagnose my Linux workstation health right now. Highlight any memory, swap, \
                 CPU/thermal, disk, port, or systemd concerns and suggest concrete next steps.",
            )
        } else {
            raw
        };

        let gateway = match GeminiGateway::from_env(Some(&self.chat_model)) {
            Ok(gw) => {
                self.chat_has_key = true;
                self.chat_model = gw.model().to_string();
                gw.with_effort(self.chat_effort)
            }
            Err(err) => {
                self.chat_has_key = false;
                self.chat_messages.push(ChatEntry {
                    role: ChatRole::System,
                    text: format!("▲ {err}"),
                });
                self.chat_input = prompt;
                self.chat_cursor = self.chat_input.chars().count();
                self.open_ai_keys_overlay(false);
                return;
            }
        };

        self.finish_typing();
        self.chat_messages.push(ChatEntry {
            role: ChatRole::User,
            text: prompt.clone(),
        });
        if let Some(s) = store {
            let _ = s.record_chat_message(&self.chat_session_id, "user", &prompt, None, None);
        }

        let status_snapshot = self.status.clone();
        let history_snapshot = store.and_then(|s| s.query_history(86_400, 10).ok());
        let prev_id = self.chat_interaction_id.clone();
        let short_m = self
            .chat_model
            .rsplit('/')
            .next()
            .unwrap_or(&self.chat_model);
        let snippet = truncate(&prompt, 42);
        self.chat_progress_text = format!("Asking {short_m} about \"{snippet}\"...");

        let (tx, rx) = mpsc::channel();
        self.chat_rx = Some(rx);
        self.chat_thinking = true;

        thread::spawn(move || {
            let progress_tx = tx.clone();
            let mut on_progress = |msg: &str| {
                let _ = progress_tx.send(ChatWorkerMsg::Progress(msg.to_string()));
            };
            let res = gateway
                .run_agent_turn_with_progress(
                    &prompt,
                    &status_snapshot,
                    history_snapshot.as_ref(),
                    prev_id.as_deref(),
                    &mut on_progress,
                )
                .map_err(|e| e.to_string());
            let _ = tx.send(ChatWorkerMsg::Done(Box::new(res)));
        });
    }

    fn submit_custom_chat(
        &mut self,
        provider: CustomAiProvider,
        prompt: String,
        store: Option<&HistoryStore>,
    ) {
        let prompt = match redact_custom_ai_message(&provider, &prompt) {
            Ok(prompt) => prompt,
            Err(err) => {
                self.set_toast(err.to_string(), true);
                self.open_ai_keys_overlay(false);
                return;
            }
        };
        self.finish_typing();
        let mut messages: Vec<_> = self
            .chat_messages
            .iter()
            .rev()
            .filter_map(|entry| {
                let role = match entry.role {
                    ChatRole::User => "user",
                    ChatRole::Assistant => "assistant",
                    _ => return None,
                };
                Some((role.to_owned(), entry.text.clone()))
            })
            .take(40)
            .collect();
        messages.reverse();
        messages.push((String::from("user"), prompt.clone()));
        self.chat_messages.push(ChatEntry {
            role: ChatRole::User,
            text: prompt.clone(),
        });
        if let Some(store) = store {
            let _ = store.record_chat_message(&self.chat_session_id, "user", &prompt, None, None);
        }
        let (tx, rx) = mpsc::channel();
        self.chat_rx = Some(rx);
        self.chat_thinking = true;
        self.chat_progress_text = String::from("Waiting for the custom provider…");
        thread::spawn(move || {
            let result = ask_custom_ai_provider(&provider, &messages)
                .map(AgentTurn::Completed)
                .map_err(|err| err.to_string());
            let _ = tx.send(ChatWorkerMsg::Done(Box::new(result)));
        });
    }
}

pub(super) fn handle_overlay_key(
    app: &mut App,
    code: KeyCode,
    store: Option<&HistoryStore>,
) -> bool {
    match &mut app.overlay {
        Overlay::ApproveTool(pending) => {
            let pending = pending.clone();
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    app.resolve_tool_approval(pending, true);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.overlay = Overlay::None;
                    app.resolve_tool_approval(pending, false);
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
                KeyCode::Enter => {
                    if let Some(idx) = state.selected()
                        && let Some(chosen) = sessions.get(idx)
                    {
                        let session_id = chosen.session_id.clone();
                        app.overlay = Overlay::None;
                        if let Some(s) = store {
                            app.load_chat_session(s, &session_id);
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
            if app.chat_typing.is_some() {
                app.finish_typing();
            } else {
                app.switch_right_tab(RightTab::Processes, store);
            }
        }
        KeyCode::Tab => {
            app.switch_right_tab(app.right_tab.next(), store);
        }
        KeyCode::F(1) => {
            app.overlay = Overlay::Help;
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
