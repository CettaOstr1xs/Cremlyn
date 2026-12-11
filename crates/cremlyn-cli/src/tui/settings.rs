use cremlyn_core::{AiEffort, list_ai_provider_keys, save_theme_name};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, Wrap};

use super::animation::{SPLASH_LOGO, lerp_color};
use super::chat::wrap_words;
use super::theme::{ThemeId, color_hex, palette, set_active_theme};
use super::{
    App, DIAMOND_PULSE, Overlay, SPEED_PRESETS_MS, SortMode, centered_fixed_rect, truncate,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SettingsTab {
    General,
    Appearance,
}

fn dim_buffer(buf: &mut ratatui::buffer::Buffer, area: Rect, amount: f64) {
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            cell.set_fg(lerp_color(cell.fg, palette().canvas, amount));
            cell.set_bg(lerp_color(cell.bg, palette().canvas, amount));
        }
    }
}

fn pixel_button_rows(word: &str) -> [String; 2] {
    let glyph = |ch: char| -> [&'static str; 2] {
        match ch {
            'S' => ["▄▀▀", "▄▄▀"],
            'E' => ["██▀", "█▄▄"],
            'T' => ["▀█▀", " █ "],
            'I' => ["█", "█"],
            'N' => ["█▄█", "█▀█"],
            'G' => ["▄▀▀", "▀▄█"],
            'H' => ["█▄█", "█ █"],
            'L' => ["█  ", "█▄▄"],
            'P' => ["█▀▄", "█▀ "],
            'Q' => ["▄▀▄", "▀▄█"],
            'U' => ["█ █", "█▄█"],
            _ => [" ", " "],
        }
    };
    let mut rows = [String::new(), String::new()];
    for (idx, ch) in word.chars().enumerate() {
        let g = glyph(ch);
        for r in 0..2 {
            if idx > 0 {
                rows[r].push(' ');
            }
            rows[r].push_str(g[r]);
        }
    }
    rows
}

pub(super) fn draw_pause_menu_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    selected: usize,
) {
    dim_buffer(frame.buffer_mut(), area, 0.72);

    let compact_logo = area.width < 64 || area.height < 16;
    let pixel_buttons = area.height >= 20 && area.width >= 42;
    let logo_h: u16 = if compact_logo {
        1
    } else {
        SPLASH_LOGO.len() as u16
    };
    let buttons_h: u16 = if pixel_buttons { 11 } else { 3 };
    // logo + telemetry strip(1) + spacer(1) + buttons + spacer(1) + hint(1)
    let total_h = (logo_h + 2 + buttons_h + 2).min(area.height.max(1));
    let start_y = area.y + area.height.saturating_sub(total_h) / 2;

    if compact_logo {
        let header_area = Rect::new(area.x, start_y, area.width, 1);
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "◈  C R E M L Y N  ◈",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            )))
            .alignment(Alignment::Center),
            header_area,
        );
    } else {
        let logo_w = (SPLASH_LOGO[0].chars().count() as u16).min(area.width);
        let logo_x = area.x + area.width.saturating_sub(logo_w) / 2;
        let glint_col = (app.ui_phase * 3) % (usize::from(logo_w).max(1) + 12);
        let buf = frame.buffer_mut();

        for (row_idx, row) in SPLASH_LOGO.iter().enumerate() {
            let y = start_y + row_idx as u16;
            if y >= area.bottom() {
                break;
            }
            let row_fg = match row_idx {
                0 | 1 => palette().butter,
                2 => lerp_color(palette().butter, palette().amber, 0.25),
                3 => lerp_color(palette().butter, palette().mint, 0.22),
                _ => lerp_color(palette().butter, palette().mint, 0.42),
            };
            for (col_idx, ch) in row.chars().take(usize::from(logo_w)).enumerate() {
                if ch == ' ' {
                    continue;
                }
                let x = logo_x + col_idx as u16;
                let Some(cell) = buf.cell_mut((x, y)) else {
                    continue;
                };
                if ch == '░' {
                    cell.set_symbol("░");
                    cell.set_fg(palette().border);
                } else {
                    let is_glint = col_idx.abs_diff(glint_col) <= 2;
                    let fg = if is_glint {
                        lerp_color(row_fg, Color::Rgb(255, 252, 232), 0.75)
                    } else {
                        row_fg
                    };
                    let mut s = [0u8; 4];
                    cell.set_symbol(ch.encode_utf8(&mut s));
                    cell.set_fg(fg);
                }
            }
        }
    }

    // Telemetry crest line anchored directly beneath the wordmark.
    let crest_y = start_y + logo_h;
    if crest_y < area.bottom() {
        let pulse = DIAMOND_PULSE[app.ui_phase % DIAMOND_PULSE.len()];
        let crest = Line::from(vec![
            Span::styled("░░ ", Style::default().fg(palette().forest)),
            Span::styled(format!("{pulse} "), Style::default().fg(palette().mint)),
            Span::styled(
                format!(
                    "CPU {:>4.1}% · RAM {:>4.1}% · {}ms",
                    app.disp_cpu, app.disp_ram, SPEED_PRESETS_MS[app.speed_idx]
                ),
                Style::default().fg(palette().sage),
            ),
            Span::styled(" ░░", Style::default().fg(palette().forest)),
        ]);
        frame.render_widget(
            Paragraph::new(crest).alignment(Alignment::Center),
            Rect::new(area.x, crest_y, area.width, 1),
        );
    }

    let btns_y = crest_y + 2;
    let pulse = DIAMOND_PULSE[app.ui_phase % DIAMOND_PULSE.len()];
    let entries = ["SETTINGS", "HELP", "QUIT"];

    if pixel_buttons {
        let plaque_w = 38u16.min(area.width.saturating_sub(4).max(34));
        let plaque_x = area.x + area.width.saturating_sub(plaque_w) / 2;

        for (btn_idx, word) in entries.iter().enumerate() {
            let slot_y = btns_y + (btn_idx as u16) * 4;
            if slot_y + 2 > area.bottom() {
                break;
            }
            let is_active = selected % 3 == btn_idx;
            let is_quit = btn_idx == 2;
            let accent = if is_quit {
                palette().coral
            } else {
                palette().butter
            };
            let px_rows = pixel_button_rows(word);
            let word_w = px_rows[0].chars().count() as u16;
            let word_x = plaque_x + plaque_w.saturating_sub(word_w) / 2;

            if is_active {
                let rim_y = slot_y.saturating_sub(1);
                let fill_bg = if is_quit {
                    lerp_color(palette().canvas, palette().coral, 0.22)
                } else {
                    palette().forest
                };
                let glint_col = (app.ui_phase * 2) % (usize::from(word_w).max(1) + 8);
                let shadow_fg = if is_quit {
                    palette().coral
                } else {
                    palette().border
                };
                let buf = frame.buffer_mut();

                // Top pixel-bevel rim + chamfered corners (`▄▀▀...▀▀▄`)
                if rim_y >= area.top() {
                    for dx in 0..plaque_w {
                        let Some(cell) = buf.cell_mut((plaque_x + dx, rim_y)) else {
                            continue;
                        };
                        if dx == 0 || dx + 1 == plaque_w {
                            cell.set_symbol("▄");
                            cell.set_fg(accent);
                        } else {
                            cell.set_symbol("▀");
                            cell.set_fg(accent);
                            cell.set_bg(fill_bg);
                        }
                    }
                }

                // 2-row compact sculpted pixel word inside chamfered Forest/Coral pixel plaque
                for (r_idx, px_row) in px_rows.iter().enumerate() {
                    let py = slot_y + r_idx as u16;
                    let row_fg = match (is_quit, r_idx) {
                        (true, 0) => palette().coral,
                        (true, _) => palette().butter,
                        (false, 0) => palette().butter,
                        (false, _) => palette().mint,
                    };
                    for dx in 0..plaque_w {
                        let Some(cell) = buf.cell_mut((plaque_x + dx, py)) else {
                            continue;
                        };
                        if dx == 0 || dx + 1 == plaque_w {
                            cell.set_symbol("█");
                            cell.set_fg(accent);
                            cell.set_bg(fill_bg);
                        } else {
                            cell.set_symbol(" ");
                            cell.set_bg(fill_bg);
                        }
                    }
                    if r_idx == 0 && plaque_w >= word_w + 6 {
                        if let Some(c) = buf.cell_mut((plaque_x + 2, py)) {
                            c.set_symbol(pulse);
                            c.set_fg(accent);
                            c.set_bg(fill_bg);
                        }
                        if let Some(c) = buf.cell_mut((plaque_x + plaque_w - 3, py)) {
                            c.set_symbol(pulse);
                            c.set_fg(accent);
                            c.set_bg(fill_bg);
                        }
                    }
                    for (cx, ch) in px_row.chars().enumerate() {
                        if ch == ' ' {
                            continue;
                        }
                        let is_glint = cx.abs_diff(glint_col) <= 1;
                        let fg = if is_glint {
                            lerp_color(row_fg, Color::Rgb(255, 252, 232), 0.72)
                        } else {
                            row_fg
                        };
                        if let Some(cell) = buf.cell_mut((word_x + cx as u16, py)) {
                            let mut s = [0u8; 4];
                            cell.set_symbol(ch.encode_utf8(&mut s));
                            cell.set_fg(fg);
                            cell.set_bg(fill_bg);
                        }
                    }
                    if plaque_x + plaque_w < area.right()
                        && let Some(cell) = buf.cell_mut((plaque_x + plaque_w, py))
                    {
                        cell.set_symbol("░");
                        cell.set_fg(shadow_fg);
                    }
                }

                // Bottom chamfered rim (`▀▄▄...▄▄▀░`)
                let bot_y = slot_y + 2;
                if bot_y < area.bottom() {
                    for dx in 0..plaque_w {
                        let Some(cell) = buf.cell_mut((plaque_x + dx, bot_y)) else {
                            continue;
                        };
                        if dx == 0 || dx + 1 == plaque_w {
                            cell.set_symbol("▀");
                            cell.set_fg(accent);
                        } else {
                            cell.set_symbol("▄");
                            cell.set_fg(accent);
                            cell.set_bg(fill_bg);
                        }
                    }
                    if plaque_x + plaque_w < area.right()
                        && let Some(cell) = buf.cell_mut((plaque_x + plaque_w, bot_y))
                    {
                        cell.set_symbol("░");
                        cell.set_fg(shadow_fg);
                    }
                    if bot_y + 1 < area.bottom() {
                        for dx in 1..=plaque_w {
                            let sx = plaque_x + dx;
                            if sx < area.right()
                                && let Some(cell) = buf.cell_mut((sx, bot_y + 1))
                            {
                                cell.set_symbol("░");
                                cell.set_fg(shadow_fg);
                            }
                        }
                    }
                }
            } else {
                // Inactive: compact 2-row sculpted pixel letters floating cleanly over dimmed canvas
                let buf = frame.buffer_mut();
                for (r_idx, px_row) in px_rows.iter().enumerate() {
                    let py = slot_y + r_idx as u16;
                    let fg = if is_quit {
                        if r_idx == 0 {
                            lerp_color(palette().coral, palette().sage, 0.40)
                        } else {
                            lerp_color(palette().coral, palette().forest, 0.45)
                        }
                    } else if r_idx == 0 {
                        palette().mint
                    } else {
                        palette().border
                    };
                    for (cx, ch) in px_row.chars().enumerate() {
                        if ch == ' ' {
                            continue;
                        }
                        if let Some(cell) = buf.cell_mut((word_x + cx as u16, py)) {
                            let mut s = [0u8; 4];
                            cell.set_symbol(ch.encode_utf8(&mut s));
                            cell.set_fg(fg);
                        }
                    }
                }
            }
        }
    } else {
        let btn_w = 24u16.min(area.width.saturating_sub(4).max(16));
        let btn_x = area.x + area.width.saturating_sub(btn_w) / 2;
        for (btn_idx, word) in entries.iter().enumerate() {
            let y = btns_y + btn_idx as u16;
            if y >= area.bottom() {
                break;
            }
            let is_active = selected % 3 == btn_idx;
            let is_quit = btn_idx == 2;
            let accent = if is_quit {
                palette().coral
            } else {
                palette().butter
            };
            let fill_bg = if is_active {
                if is_quit {
                    lerp_color(palette().canvas, palette().coral, 0.22)
                } else {
                    palette().forest
                }
            } else {
                palette().canvas
            };
            let prefix = if is_active {
                format!("▸ {pulse}")
            } else {
                String::from("  ◇")
            };
            let style = if is_active {
                Style::default()
                    .fg(accent)
                    .bg(fill_bg)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default()
                    .fg(if is_quit {
                        palette().coral
                    } else {
                        palette().mint
                    })
                    .bg(fill_bg)
            };
            frame.render_widget(
                Paragraph::new(Line::from(Span::styled(format!("{prefix}  {word}"), style)))
                    .alignment(Alignment::Center),
                Rect::new(btn_x, y, btn_w, 1),
            );
        }
    }

    let hint_y = btns_y + buttons_h + 1;
    if hint_y < area.bottom() {
        frame.render_widget(
            Paragraph::new(Line::from(Span::styled(
                "░  ↑/↓ navigate · Enter open · Esc resume  ░",
                Style::default().fg(palette().sage),
            )))
            .alignment(Alignment::Center),
            Rect::new(area.x, hint_y, area.width, 1),
        );
    }
}

pub(super) fn draw_settings_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    tab: SettingsTab,
    selected_row: usize,
    theme_idx: usize,
) {
    dim_buffer(frame.buffer_mut(), area, 0.62);

    let w = area.width.saturating_sub(4).clamp(80, 124);
    let h = area.height.saturating_sub(4).clamp(21, 32);
    let popup = centered_fixed_rect(w, h, area);

    let title = Line::from(vec![
        Span::styled(
            " ◈ SETTINGS ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            "  Observatory Preferences ",
            Style::default().fg(palette().sage),
        ),
    ]);
    let right_title = Line::from(vec![
        Span::styled(" ● ", Style::default().fg(palette().mint)),
        Span::styled(
            format!("{} ", app.saved_theme.name()),
            Style::default().fg(palette().butter),
        ),
    ]);
    let footer_text = match tab {
        SettingsTab::General => {
            " [Tab/1-2] section · [←/→/Space] edit · [Enter] open · [Esc] back "
        }
        SettingsTab::Appearance => {
            " [↑/↓] preview · [Enter] save · [r] reset · [Tab/1-2] section · [Esc] back "
        }
    };
    let footer = Line::from(Span::styled(
        footer_text,
        Style::default().fg(palette().sage),
    ));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_top(right_title.alignment(Alignment::Right))
        .title_bottom(footer.alignment(Alignment::Center));
    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    // Subtle 1-cell isometric pixel drop shadow around right & bottom edges of Settings modal.
    {
        let buf = frame.buffer_mut();
        for sy in (popup.top() + 1)..=popup.bottom().min(area.bottom().saturating_sub(1)) {
            if popup.right() < area.right()
                && let Some(cell) = buf.cell_mut((popup.right(), sy))
            {
                cell.set_symbol("░");
                cell.set_fg(palette().border);
            }
        }
        if popup.bottom() < area.bottom() {
            for sx in (popup.left() + 1)..popup.right().min(area.right()) {
                if let Some(cell) = buf.cell_mut((sx, popup.bottom())) {
                    cell.set_symbol("░");
                    cell.set_fg(palette().border);
                }
            }
        }
    }

    // Split inner area into Left Sidebar navigation + Right Content pane.
    let sidebar_w = if inner.width >= 82 { 23 } else { 19 };
    let root_cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Length(sidebar_w), Constraint::Min(38)])
        .split(inner);

    // 1. Left Navigation Sidebar
    let sidebar_bg = lerp_color(palette().canvas, palette().forest, 0.28);
    let sidebar_block = Block::default()
        .borders(Borders::RIGHT)
        .border_style(Style::default().fg(palette().border))
        .style(Style::default().bg(sidebar_bg));
    let sb_inner = sidebar_block.inner(root_cols[0]);
    frame.render_widget(sidebar_block, root_cols[0]);

    let sb_w = usize::from(sb_inner.width);
    let nav_item = |active: bool, num: &str, name: &str, detail: String| -> Vec<Line<'static>> {
        let icon = if active { "▸ ◈" } else { "  ◇" };
        let fg = if active {
            palette().forest
        } else {
            palette().mint
        };
        let bg = if active { palette().butter } else { sidebar_bg };
        let label = format!(" {icon} {num} {name}");
        let pad = sb_w.saturating_sub(label.chars().count());
        let sub = format!("     {}", truncate(&detail, sb_w.saturating_sub(5)));
        let sub_pad = sb_w.saturating_sub(sub.chars().count());
        vec![
            Line::from(vec![
                Span::styled(
                    label,
                    Style::default().fg(fg).bg(bg).add_modifier(Modifier::BOLD),
                ),
                Span::styled(" ".repeat(pad), Style::default().bg(bg)),
            ]),
            Line::from(vec![
                Span::styled(
                    sub,
                    Style::default()
                        .fg(if active {
                            palette().butter
                        } else {
                            palette().sage
                        })
                        .bg(sidebar_bg),
                ),
                Span::styled(" ".repeat(sub_pad), Style::default().bg(sidebar_bg)),
            ]),
        ]
    };

    let sb_sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Min(9), Constraint::Length(5)])
        .split(sb_inner);

    let mut sb_lines = vec![
        Line::from(Span::styled(
            " SECTIONS",
            Style::default()
                .fg(palette().sage)
                .bg(sidebar_bg)
                .add_modifier(Modifier::BOLD),
        )),
        Line::raw(""),
    ];
    sb_lines.extend(nav_item(
        tab == SettingsTab::General,
        "1",
        "GENERAL",
        format!(
            "{}ms · {}",
            SPEED_PRESETS_MS[app.speed_idx],
            app.chat_effort.label()
        ),
    ));
    sb_lines.push(Line::raw(""));
    sb_lines.extend(nav_item(
        tab == SettingsTab::Appearance,
        "2",
        "APPEARANCE",
        app.saved_theme.name().to_string(),
    ));
    frame.render_widget(Paragraph::new(sb_lines), sb_sections[0]);

    let status_block = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(palette().border))
        .style(Style::default().bg(sidebar_bg));
    let st_inner = status_block.inner(sb_sections[1]);
    frame.render_widget(status_block, sb_sections[1]);
    let st_lines = vec![
        Line::from(vec![
            Span::styled(
                " SPEED   ",
                Style::default().fg(palette().sage).bg(sidebar_bg),
            ),
            Span::styled(
                format!("{}ms", SPEED_PRESETS_MS[app.speed_idx]),
                Style::default()
                    .fg(palette().butter)
                    .bg(sidebar_bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                " ALERTS  ",
                Style::default().fg(palette().sage).bg(sidebar_bg),
            ),
            Span::styled(
                if app.alert_config.desktop_notify {
                    "desktop ON"
                } else {
                    "desktop OFF"
                },
                Style::default()
                    .fg(if app.alert_config.desktop_notify {
                        palette().mint
                    } else {
                        palette().sage
                    })
                    .bg(sidebar_bg),
            ),
        ]),
        Line::from(vec![
            Span::styled(
                " ROOTS   ",
                Style::default().fg(palette().sage).bg(sidebar_bg),
            ),
            Span::styled(
                format!("{} watched", app.workspace_roots.len()),
                Style::default().fg(palette().mint).bg(sidebar_bg),
            ),
        ]),
    ];
    frame.render_widget(Paragraph::new(st_lines), st_inner);

    // 2. Right Content Panel
    let content_area = Rect::new(
        root_cols[1].x + 1,
        root_cols[1].y,
        root_cols[1].width.saturating_sub(1),
        root_cols[1].height,
    );

    match tab {
        SettingsTab::General => {
            let body_chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([
                    Constraint::Length(2),
                    Constraint::Min(9),
                    Constraint::Length(3),
                ])
                .split(content_area);

            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled(
                            " ◆ GENERAL PREFERENCES",
                            Style::default()
                                .fg(palette().butter)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Span::styled(
                            "  ·  Live workstation & AI configuration",
                            Style::default().fg(palette().sage),
                        ),
                    ]),
                    Line::from(Span::styled(
                        "─".repeat(usize::from(body_chunks[0].width)),
                        Style::default().fg(palette().border),
                    )),
                ]),
                body_chunks[0],
            );

            let sort_label = match app.sort_mode {
                SortMode::Memory => "Memory",
                SortMode::Cpu => "CPU",
                SortMode::Io => "Disk IO",
            };
            let configured_keys = list_ai_provider_keys()
                .iter()
                .filter(|k| k.source.is_some())
                .count();
            let rows: [(&str, String, &str); 10] = [
                (
                    "Refresh Interval",
                    format!("◀ {}ms ▶", SPEED_PRESETS_MS[app.speed_idx]),
                    "Sampling cadence for live CPU, RAM, disk I/O, network, and GPU telemetry.",
                ),
                (
                    "Process Grouping",
                    if app.group_processes {
                        String::from("● Workspace/App")
                    } else {
                        String::from("○ Flat PIDs")
                    },
                    "Group child processes by detected workspace folder or application binary.",
                ),
                (
                    "Process Sort Order",
                    format!("◀ {sort_label} ▶"),
                    "Primary ranking column in the Processes table (Memory, CPU, or live Disk IO).",
                ),
                (
                    "AI Reasoning Effort",
                    format!("◀ {} ▶", app.chat_effort.label()),
                    "Thinking budget for workstation diagnostics in the AI Chat tab.",
                ),
                (
                    "AI Model",
                    format!("{}  [Enter]", app.chat_model),
                    "Choose a Gemini preset or enter any Gemini / ChatGPT / Claude / DeepSeek model ID.",
                ),
                (
                    "AI Providers & API Keys",
                    format!("{configured_keys}/4 ready  [Enter]"),
                    "Save or remove Gemini, ChatGPT (OpenAI), Claude (Anthropic), and DeepSeek API keys (0600).",
                ),
                (
                    "Threshold Alerts",
                    format!(
                        "notify: {}  [Enter]",
                        if app.alert_config.desktop_notify {
                            "ON"
                        } else {
                            "OFF"
                        }
                    ),
                    "Configure CPU, RAM, swap, disk, and temperature alert thresholds and notify-send.",
                ),
                (
                    "Watched Workspaces",
                    format!("{} root(s)  [Enter]", app.workspace_roots.len()),
                    "Manage local project roots scanned for Git/SFTP sync, bloat cleanup, and process grouping.",
                ),
                (
                    "Color Appearance",
                    format!("{}  [Enter]", app.saved_theme.name()),
                    "Jump to the Appearance section to preview and save Cremlyn's color theme.",
                ),
                (
                    "AI Workspace Policy",
                    format!("{}  [Enter]", app.chat_mode.label()),
                    "Inspect plan/build/review boundaries and the active workspace.",
                ),
            ];

            let list_w = usize::from(body_chunks[1].width);
            let mut lines = Vec::with_capacity(rows.len());
            for (idx, (label, value, _)) in rows.iter().enumerate() {
                let active = idx == selected_row;
                let row_bg = if active {
                    palette().forest
                } else {
                    palette().canvas
                };
                let marker = if active { " ▸ " } else { "   " };
                let left = format!("{marker}{label}");
                let val_badge = format!(" {value} ");
                let gap = list_w
                    .saturating_sub(left.chars().count() + val_badge.chars().count() + 1)
                    .max(1);
                let label_style = if active {
                    Style::default()
                        .fg(palette().butter)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette().sage).bg(row_bg)
                };
                let val_style = if active {
                    Style::default()
                        .fg(palette().forest)
                        .bg(palette().butter)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default()
                        .fg(palette().mint)
                        .bg(palette().canvas)
                        .add_modifier(Modifier::BOLD)
                };
                lines.push(Line::from(vec![
                    Span::styled(left, label_style),
                    Span::styled(" ".repeat(gap), Style::default().bg(row_bg)),
                    Span::styled(val_badge, val_style),
                    Span::styled(" ", Style::default().bg(row_bg)),
                ]));
            }
            let scroll = selected_row
                .saturating_add(1)
                .saturating_sub(usize::from(body_chunks[1].height));
            frame.render_widget(
                Paragraph::new(lines).scroll((scroll as u16, 0)),
                body_chunks[1],
            );

            let hint = rows[selected_row.min(rows.len() - 1)].2;
            let info_block = Block::default()
                .borders(Borders::TOP)
                .border_style(Style::default().fg(palette().border))
                .style(Style::default().bg(palette().canvas));
            let info_inner = info_block.inner(body_chunks[2]);
            frame.render_widget(info_block, body_chunks[2]);
            frame.render_widget(
                Paragraph::new(Line::from(vec![
                    Span::styled(" ◈ ", Style::default().fg(palette().butter)),
                    Span::styled(hint, Style::default().fg(palette().sage)),
                ]))
                .wrap(Wrap { trim: true }),
                info_inner,
            );
        }
        SettingsTab::Appearance => {
            let cols = Layout::default()
                .direction(Direction::Horizontal)
                .constraints([Constraint::Percentage(44), Constraint::Percentage(56)])
                .split(content_area);

            // Left column: selectable theme list bounded strictly inside its inner width
            let list_w = usize::from(cols[0].width.saturating_sub(1));
            let active_idx = theme_idx % ThemeId::ALL.len();
            let visible_rows = usize::from(cols[0].height).saturating_sub(2).max(1);
            let scroll_start = active_idx.saturating_sub(visible_rows.saturating_sub(1));
            let mut list_lines = vec![
                Line::from(Span::styled(
                    format!(" COLOR THEMES ({})", ThemeId::ALL.len()),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                )),
                Line::from(Span::styled(
                    "─".repeat(list_w),
                    Style::default().fg(palette().border),
                )),
            ];
            for (idx, theme) in ThemeId::ALL
                .iter()
                .enumerate()
                .skip(scroll_start)
                .take(visible_rows)
            {
                let is_sel = idx == active_idx;
                let is_saved = *theme == app.saved_theme;
                let tp = theme.palette();
                let row_bg = if is_sel {
                    palette().forest
                } else {
                    palette().canvas
                };
                let prefix = if is_sel { " ▸ " } else { "   " };
                let badge = if is_saved { "✓ " } else { "◇ " };
                let swatch_w = 5usize;
                let max_name = list_w
                    .saturating_sub(prefix.chars().count() + badge.chars().count() + swatch_w + 2);
                let name = truncate(theme.name(), max_name);
                let used = prefix.chars().count()
                    + badge.chars().count()
                    + name.chars().count()
                    + swatch_w
                    + 1;
                let gap = list_w.saturating_sub(used).max(1);
                let name_style = if is_sel {
                    Style::default()
                        .fg(palette().butter)
                        .bg(row_bg)
                        .add_modifier(Modifier::BOLD)
                } else {
                    Style::default().fg(palette().sage).bg(row_bg)
                };
                let (s0, s1, s2, s3, s4) = if *theme == ThemeId::PrismRainbow {
                    (
                        Color::Rgb(255, 84, 112),
                        Color::Rgb(255, 168, 56),
                        Color::Rgb(255, 232, 86),
                        Color::Rgb(86, 240, 154),
                        Color::Rgb(78, 214, 255),
                    )
                } else {
                    (tp.forest, tp.border, tp.butter, tp.mint, tp.coral)
                };
                list_lines.push(Line::from(vec![
                    Span::styled(
                        prefix,
                        Style::default()
                            .fg(if is_sel {
                                palette().butter
                            } else {
                                palette().sage
                            })
                            .bg(row_bg),
                    ),
                    Span::styled(
                        badge,
                        Style::default()
                            .fg(if is_saved {
                                palette().mint
                            } else {
                                palette().border
                            })
                            .bg(row_bg),
                    ),
                    Span::styled(name, name_style),
                    Span::styled(" ".repeat(gap), Style::default().bg(row_bg)),
                    Span::styled("▪", Style::default().fg(s0).bg(row_bg)),
                    Span::styled("▪", Style::default().fg(s1).bg(row_bg)),
                    Span::styled("▪", Style::default().fg(s2).bg(row_bg)),
                    Span::styled("▪", Style::default().fg(s3).bg(row_bg)),
                    Span::styled("▪", Style::default().fg(s4).bg(row_bg)),
                    Span::styled(" ", Style::default().bg(row_bg)),
                ]));
            }
            frame.render_widget(
                Paragraph::new(list_lines),
                Rect::new(
                    cols[0].x,
                    cols[0].y,
                    cols[0].width.saturating_sub(1),
                    cols[0].height,
                ),
            );

            // Right column: rich Live Palette Preview rendered in the highlighted theme's exact colors
            let preview_theme = ThemeId::ALL[active_idx];
            let p = preview_theme.palette();
            let is_saved = preview_theme == app.saved_theme;
            let status_badge = if is_saved {
                Span::styled(
                    " ✓ SAVED ",
                    Style::default()
                        .fg(p.canvas)
                        .bg(p.mint)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Span::styled(
                    " ◇ PREVIEW · Enter ",
                    Style::default()
                        .fg(p.canvas)
                        .bg(p.amber)
                        .add_modifier(Modifier::BOLD),
                )
            };
            let preview_block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(p.border))
                .style(Style::default().bg(p.canvas))
                .title(Line::from(vec![Span::styled(
                    format!(" ◈ {} ", preview_theme.name().to_uppercase()),
                    Style::default().fg(p.butter).add_modifier(Modifier::BOLD),
                )]))
                .title_top(
                    Line::from(vec![status_badge, Span::raw(" ")]).alignment(Alignment::Right),
                );
            let pv_inner = preview_block.inner(cols[1]);
            frame.render_widget(preview_block, cols[1]);

            let swatch = |label: &str, color: Color, is_canvas: bool| -> Vec<Span<'static>> {
                let chip = if is_canvas {
                    Span::styled("▒▒", Style::default().fg(p.border).bg(color))
                } else {
                    Span::styled("██", Style::default().fg(color).bg(p.canvas))
                };
                vec![
                    chip,
                    Span::styled(
                        format!(" {label:<7} "),
                        Style::default().fg(p.sage).bg(p.canvas),
                    ),
                    Span::styled(color_hex(color), Style::default().fg(p.butter).bg(p.canvas)),
                    Span::styled("  ", Style::default().bg(p.canvas)),
                ]
            };

            let mut row1 = vec![Span::styled(" ", Style::default().bg(p.canvas))];
            row1.extend(swatch("CANVAS", p.canvas, true));
            row1.extend(swatch("SURFACE", p.forest, false));
            let mut row2 = vec![Span::styled(" ", Style::default().bg(p.canvas))];
            row2.extend(swatch("BORDER", p.border, false));
            row2.extend(swatch("ACCENT", p.butter, false));
            let mut row3 = vec![Span::styled(" ", Style::default().bg(p.canvas))];
            row3.extend(swatch("MUTED", p.sage, false));
            row3.extend(swatch("HEALTHY", p.mint, false));
            let mut row4 = vec![Span::styled(" ", Style::default().bg(p.canvas))];
            row4.extend(swatch("WARN", p.amber, false));
            row4.extend(swatch("ALERT", p.coral, false));

            let pv_lines = vec![
                Line::from(Span::styled(
                    format!(" {}", preview_theme.tagline()),
                    Style::default().fg(p.sage).bg(p.canvas),
                )),
                Line::raw(""),
                Line::from(row1),
                Line::from(row2),
                Line::from(row3),
                Line::from(row4),
                Line::raw(""),
                Line::from(Span::styled(
                    format!(
                        " {}",
                        "─".repeat(usize::from(pv_inner.width).saturating_sub(2))
                    ),
                    Style::default().fg(p.border).bg(p.canvas),
                )),
                Line::from(vec![
                    Span::styled(" ", Style::default().bg(p.canvas)),
                    Span::styled(
                        " ◆ CREMLYN ",
                        Style::default()
                            .fg(p.forest)
                            .bg(p.butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ", Style::default().bg(p.canvas)),
                    Span::styled(
                        " ● HEALTHY ",
                        Style::default()
                            .fg(p.mint)
                            .bg(p.forest)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("  ", Style::default().bg(p.canvas)),
                    Span::styled(
                        " ▲ 84°C ",
                        Style::default()
                            .fg(p.amber)
                            .bg(p.forest)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::raw(""),
                Line::from(vec![
                    Span::styled(" CPU  ", Style::default().fg(p.sage).bg(p.canvas)),
                    Span::styled("▰▰▰▰", Style::default().fg(p.mint).bg(p.canvas)),
                    Span::styled("▰▰▰", Style::default().fg(p.butter).bg(p.canvas)),
                    Span::styled("▰▰", Style::default().fg(p.amber).bg(p.canvas)),
                    Span::styled(
                        "◆",
                        Style::default()
                            .fg(p.coral)
                            .bg(p.canvas)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("┄┄┄┄  ", Style::default().fg(p.forest).bg(p.canvas)),
                    Span::styled(
                        "72.4%",
                        Style::default()
                            .fg(p.butter)
                            .bg(p.canvas)
                            .add_modifier(Modifier::BOLD),
                    ),
                ]),
                Line::from(vec![
                    Span::styled(" NET  ", Style::default().fg(p.sage).bg(p.canvas)),
                    Span::styled("▁▂▃▅▆█▇▅ ", Style::default().fg(p.mint).bg(p.canvas)),
                    Span::styled("↓1.4 MB/s  ", Style::default().fg(p.mint).bg(p.canvas)),
                    Span::styled("▁▁▂▄▃▅ ", Style::default().fg(p.butter).bg(p.canvas)),
                    Span::styled("↑320 KB/s", Style::default().fg(p.butter).bg(p.canvas)),
                ]),
            ];
            frame.render_widget(
                Paragraph::new(pv_lines).wrap(Wrap { trim: false }),
                pv_inner,
            );
        }
    }
}

pub(super) fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect, scroll: &mut usize) {
    let popup = centered_fixed_rect(140, 40, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(
            " ◆ COMMANDS & SHORTCUTS ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled("  Cremlyn Reference ", Style::default().fg(palette().sage)),
    ]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title);
    let inner = block.inner(popup);
    let inner = Rect::new(
        inner.x.saturating_add(1),
        inner.y,
        inner.width.saturating_sub(2),
        inner.height,
    );

    let section = |label: &'static str| (label, "");
    let row = |key: &'static str, description: &'static str| (key, description);
    let left_entries = [
        section("TABS & GLOBAL"),
        row("1-5 / Tab", "Switch Processes, GPU, Projects, AI, History"),
        row("Ctrl+K / :", "Open fuzzy Command Palette"),
        row("o", "Dev Services (ports, containers, failed units)"),
        row("!", "Alerts & thresholds / top offenders"),
        row("B / M", "Workspace bloat cleaner / Maintenance refresh"),
        row("F", "Flight Recorder (replay last 60s / hitch peak)"),
        row("/", "Filter Processes, Projects, or History"),
        row("+ / - / r", "Refresh speed / reload metrics"),
        row("? / F1", "Open this shortcuts overlay"),
        row("q", "Quit Cremlyn"),
        section(""),
        section("PROCESSES (1) & GPU (2)"),
        row("↑↓ / j k", "Move selection"),
        row("Enter / x", "Inspect details / kill process"),
        row("m / c / i", "Sort by RAM / CPU / Disk I/O"),
        row("t / n / N", "Group by Project / Throttle / Restore PID"),
        row("← / →", "Switch GPU adapter"),
    ];

    let right_entries = [
        section("DEV PROJECTS (3)"),
        row("Enter", "Inspect / reopen diff"),
        row("l / L", "Localhost runner / quick start-stop"),
        row("d / t", "Database config / test DB reachability"),
        row("g / s", "Git sync / Remote SFTP-FTP sync"),
        row("b / f", "Project bloat cleaner / watched folders"),
        row(
            "Sync keys",
            "Space pick · a all · f filter · i ignore · d diff · e errors",
        ),
        section(""),
        section("HISTORY (5)"),
        row("← / → / w", "Vitals / Sync Log · 24h / 7d / 30d"),
        row("Enter", "Send selected event/spike to AI Chat"),
        row("PgUp / Dn", "Scroll affected files list"),
        section(""),
        section("AI CHAT (4)"),
        row("/diag", "Analyze live system state"),
        row("/preview", "Inspect redacted payload"),
        row("/model", "Switch AI model"),
        row("/providers", "Manage AI providers and API keys"),
        row(
            "/project /mode /review /undo",
            "Use project-aware AI and review changes",
        ),
        row(
            "/attach /attachments /detach",
            "Queue files and screenshots",
        ),
        row(
            "/fork /context",
            "Fork a conversation or inspect project context",
        ),
        row(
            "/skills /mcp",
            "Use local skills and configured MCP servers",
        ),
        row(
            "/delegate /children /stop-child",
            "Run and inspect read-only child tasks",
        ),
        row("/effort", "Set reasoning effort"),
        row("/new", "Start fresh thread"),
        row("/history", "Browse saved threads"),
        row("/help", "Open commands overlay"),
    ];

    let columns = if inner.width >= 104 {
        let areas = Layout::horizontal([
            Constraint::Percentage(50),
            Constraint::Length(2),
            Constraint::Percentage(50),
        ])
        .split(inner);
        vec![
            (areas[0], help_lines(left_entries, areas[0].width)),
            (areas[2], help_lines(right_entries, areas[2].width)),
        ]
    } else {
        vec![(
            inner,
            help_lines(
                left_entries
                    .into_iter()
                    .chain([section("")])
                    .chain(right_entries),
                inner.width,
            ),
        )]
    };
    let total = columns
        .iter()
        .map(|(_, lines)| lines.len())
        .max()
        .unwrap_or(0);
    let height = usize::from(inner.height);
    *scroll = (*scroll).min(total.saturating_sub(height));
    let footer = if total > height && height > 0 {
        format!(
            " {}–{total_visible}/{total} · ↑↓ PgUp/PgDn · Esc close ",
            *scroll + 1,
            total_visible = *scroll + height
        )
    } else {
        String::from(" Esc close ")
    };
    frame.render_widget(
        block.title_bottom(
            Line::styled(footer, Style::default().fg(palette().sage)).right_aligned(),
        ),
        popup,
    );
    for (area, lines) in columns {
        let visible = lines
            .into_iter()
            .skip(*scroll)
            .take(height)
            .collect::<Vec<_>>();
        frame.render_widget(Paragraph::new(visible), area);
    }
}

fn help_lines(
    entries: impl IntoIterator<Item = (&'static str, &'static str)>,
    width: u16,
) -> Vec<Line<'static>> {
    let width = usize::from(width);
    let key_style = Style::default()
        .fg(palette().butter)
        .add_modifier(Modifier::BOLD);
    let section_style = Style::default()
        .fg(palette().amber)
        .add_modifier(Modifier::BOLD);
    let description_style = Style::default().fg(palette().sage);
    let mut lines = Vec::new();
    for (key, description) in entries {
        if description.is_empty() {
            if key.is_empty() {
                lines.push(Line::raw(""));
            } else {
                lines.extend(
                    wrap_words(key, width)
                        .into_iter()
                        .map(|line| Line::styled(line, section_style)),
                );
            }
            continue;
        }

        let key_width = key.chars().count().max(11) + 2;
        if width.saturating_sub(key_width) < 24 {
            lines.extend(
                wrap_words(key, width)
                    .into_iter()
                    .map(|line| Line::styled(line, key_style)),
            );
            lines.extend(
                wrap_words(description, width.saturating_sub(2))
                    .into_iter()
                    .map(|line| Line::styled(format!("  {line}"), description_style)),
            );
        } else {
            for (index, line) in wrap_words(description, width - key_width)
                .into_iter()
                .enumerate()
            {
                let label = if index == 0 { key } else { "" };
                lines.push(Line::from(vec![
                    Span::styled(format!("{label:<key_width$}"), key_style),
                    Span::styled(line, description_style),
                ]));
            }
        }
    }
    lines
}

/// Returns `true` when the user chooses to quit.
pub(super) fn handle_menu_key(app: &mut App, code: KeyCode) -> bool {
    match &mut app.overlay {
        Overlay::Help { scroll } => match code {
            KeyCode::Esc | KeyCode::Char('q' | '?') | KeyCode::F(1) | KeyCode::Enter => {
                app.overlay = Overlay::None;
            }
            KeyCode::Up => *scroll = scroll.saturating_sub(1),
            KeyCode::Down => *scroll = scroll.saturating_add(1),
            KeyCode::PageUp => *scroll = scroll.saturating_sub(12),
            KeyCode::PageDown => *scroll = scroll.saturating_add(12),
            KeyCode::Home => *scroll = 0,
            KeyCode::End => *scroll = usize::MAX,
            _ => {}
        },
        Overlay::PauseMenu { selected } => {
            let mut idx = *selected % 3;
            match code {
                KeyCode::Esc => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Char('q') | KeyCode::Char('3') => return true,
                KeyCode::Left
                | KeyCode::Up
                | KeyCode::Char('h')
                | KeyCode::Char('k')
                | KeyCode::BackTab => {
                    idx = (idx + 2) % 3;
                    *selected = idx;
                }
                KeyCode::Right
                | KeyCode::Down
                | KeyCode::Char('l')
                | KeyCode::Char('j')
                | KeyCode::Tab => {
                    idx = (idx + 1) % 3;
                    *selected = idx;
                }
                KeyCode::Char('1') | KeyCode::Char('s') | KeyCode::Char('S') => {
                    app.overlay = Overlay::Settings {
                        tab: SettingsTab::General,
                        selected_row: 0,
                        theme_idx: app.saved_theme.index(),
                    };
                }
                KeyCode::Char('2') | KeyCode::Char('?') | KeyCode::F(1) => {
                    app.overlay = Overlay::Help { scroll: 0 };
                }
                KeyCode::Enter | KeyCode::Char(' ') => match idx {
                    0 => {
                        app.overlay = Overlay::Settings {
                            tab: SettingsTab::General,
                            selected_row: 0,
                            theme_idx: app.saved_theme.index(),
                        };
                    }
                    1 => app.overlay = Overlay::Help { scroll: 0 },
                    _ => return true,
                },
                _ => {}
            }
        }
        Overlay::Settings {
            tab,
            selected_row,
            theme_idx,
        } => {
            let cur_tab = *tab;
            match code {
                KeyCode::Esc => {
                    set_active_theme(app.saved_theme);
                    app.overlay = Overlay::PauseMenu { selected: 0 };
                }
                KeyCode::Char('q') => {
                    set_active_theme(app.saved_theme);
                    app.overlay = Overlay::None;
                }
                KeyCode::Tab | KeyCode::BackTab => {
                    *tab = match cur_tab {
                        SettingsTab::General => {
                            let preview = ThemeId::ALL[(*theme_idx) % ThemeId::ALL.len()];
                            set_active_theme(preview);
                            SettingsTab::Appearance
                        }
                        SettingsTab::Appearance => {
                            set_active_theme(app.saved_theme);
                            SettingsTab::General
                        }
                    };
                }
                KeyCode::Char('1') => {
                    *tab = SettingsTab::General;
                    set_active_theme(app.saved_theme);
                }
                KeyCode::Char('2') => {
                    *tab = SettingsTab::Appearance;
                    let preview = ThemeId::ALL[(*theme_idx) % ThemeId::ALL.len()];
                    set_active_theme(preview);
                }
                _ => match cur_tab {
                    SettingsTab::General => {
                        let mut row = (*selected_row).min(9);
                        match code {
                            KeyCode::Up | KeyCode::Char('k') => {
                                row = row.saturating_sub(1);
                                *selected_row = row;
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                row = (row + 1).min(9);
                                *selected_row = row;
                            }
                            KeyCode::Left
                            | KeyCode::Right
                            | KeyCode::Enter
                            | KeyCode::Char(' ') => {
                                let backward = code == KeyCode::Left;
                                match row {
                                    0 => {
                                        let len = SPEED_PRESETS_MS.len();
                                        app.speed_idx = if backward {
                                            (app.speed_idx + len - 1) % len
                                        } else {
                                            (app.speed_idx + 1) % len
                                        };
                                    }
                                    1 => {
                                        app.group_processes = !app.group_processes;
                                        app.clamp_selection();
                                    }
                                    2 => {
                                        app.sort_mode = match (app.sort_mode, backward) {
                                            (SortMode::Memory, false) => SortMode::Cpu,
                                            (SortMode::Cpu, false) => SortMode::Io,
                                            (SortMode::Io, false) => SortMode::Memory,
                                            (SortMode::Memory, true) => SortMode::Io,
                                            (SortMode::Cpu, true) => SortMode::Memory,
                                            (SortMode::Io, true) => SortMode::Cpu,
                                        };
                                        app.clamp_selection();
                                    }
                                    3 => {
                                        app.chat_effort = match (app.chat_effort, backward) {
                                            (AiEffort::Low, false) => AiEffort::Medium,
                                            (AiEffort::Medium, false) => AiEffort::High,
                                            (AiEffort::High, false) => AiEffort::Low,
                                            (AiEffort::Low, true) => AiEffort::High,
                                            (AiEffort::Medium, true) => AiEffort::Low,
                                            (AiEffort::High, true) => AiEffort::Medium,
                                        };
                                    }
                                    4 if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) => {
                                        app.open_model_picker();
                                    }
                                    5 if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) => {
                                        app.open_ai_keys_overlay(true);
                                    }
                                    6 if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) => {
                                        app.open_alerts_overlay();
                                    }
                                    7 if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) => {
                                        app.open_workspace_picker();
                                    }
                                    8 => {
                                        *tab = SettingsTab::Appearance;
                                        let preview =
                                            ThemeId::ALL[(*theme_idx) % ThemeId::ALL.len()];
                                        set_active_theme(preview);
                                    }
                                    9 if matches!(code, KeyCode::Enter | KeyCode::Char(' ')) => {
                                        let workspace = app.chat_workspace.as_deref().map_or_else(
                                            || {
                                                String::from(
                                                    "Choose a project with [A] in Projects.",
                                                )
                                            },
                                            |path| {
                                                format!(
                                                    "Workspace: {}",
                                                    super::compact_home_path(path)
                                                )
                                            },
                                        );
                                        app.overlay = Overlay::LogView {
                                            title: String::from("AI Workspace Policy"),
                                            subtitle: format!(
                                                "Current mode: {}",
                                                app.chat_mode.label()
                                            ),
                                            lines: vec![
                                                workspace,
                                                String::from("Plan and Review are read-only."),
                                                String::from(
                                                    "Build requires approval for commands and file edits.",
                                                ),
                                                String::from(
                                                    "Shell commands and local extensions require Bubblewrap.",
                                                ),
                                                String::from(
                                                    "Rules: $XDG_CONFIG_HOME/cremlyn/workspace-policy.json",
                                                ),
                                                String::from(
                                                    "Default: ~/.config/cremlyn/workspace-policy.json",
                                                ),
                                            ],
                                            scroll: 0,
                                            return_to: Box::new(Overlay::Settings {
                                                tab: SettingsTab::General,
                                                selected_row: 9,
                                                theme_idx: app.saved_theme.index(),
                                            }),
                                        };
                                    }
                                    _ => {}
                                }
                            }
                            _ => {}
                        }
                    }
                    SettingsTab::Appearance => {
                        let count = ThemeId::ALL.len();
                        let mut idx = (*theme_idx) % count;
                        match code {
                            KeyCode::Up
                            | KeyCode::Left
                            | KeyCode::Char('k')
                            | KeyCode::Char('h') => {
                                idx = (idx + count - 1) % count;
                                *theme_idx = idx;
                                set_active_theme(ThemeId::ALL[idx]);
                            }
                            KeyCode::Down
                            | KeyCode::Right
                            | KeyCode::Char('j')
                            | KeyCode::Char('l') => {
                                idx = (idx + 1) % count;
                                *theme_idx = idx;
                                set_active_theme(ThemeId::ALL[idx]);
                            }
                            KeyCode::Enter | KeyCode::Char(' ') => {
                                let chosen = ThemeId::ALL[idx];
                                app.saved_theme = chosen;
                                set_active_theme(chosen);
                                match save_theme_name(chosen.slug()) {
                                    Ok(()) => app.set_toast(
                                        format!("✓ Appearance saved: {}", chosen.name()),
                                        false,
                                    ),
                                    Err(err) => app.set_toast(
                                        format!(
                                            "▲ Applied {} (could not persist: {err})",
                                            chosen.name()
                                        ),
                                        true,
                                    ),
                                }
                            }
                            KeyCode::Char('r') | KeyCode::Char('R') => {
                                *theme_idx = 0;
                                app.saved_theme = ThemeId::CremlynForest;
                                set_active_theme(ThemeId::CremlynForest);
                                let _ = save_theme_name(ThemeId::CremlynForest.slug());
                                app.set_toast("✓ Appearance reset to Cremlyn Forest", false);
                            }
                            _ => {}
                        }
                    }
                },
            }
        }
        _ => {}
    }
    false
}
