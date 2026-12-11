use std::collections::HashMap;

use cremlyn_core::{ProcessDetail, ProcessInfo, terminate_process, throttle_process};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, Wrap};

use super::projects::match_project_name;
use super::telemetry::{format_rate, level_color, ratio_percent, share_bar_string};
use super::theme::palette;
use super::{
    App, Overlay, SortMode, card_block, centered_fixed_rect, centered_rect, clamp_table_selection,
    step_table_selection, truncate,
};
use crate::ui::{format_bytes, format_uptime};

pub(super) struct ProcessGroupRow {
    pub(super) label: String,
    pub(super) is_project: bool,
    lead_pid: u32,
    pub(super) count: usize,
    memory_bytes: u64,
    cpu_usage_percent: f32,
    pub(super) io_bytes_per_sec: u64,
    ports: Vec<u16>,
    has_d_state: bool,
}

pub(super) fn draw_processes(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let sort_label = match app.sort_mode {
        SortMode::Memory => "sort: RAM ▼",
        SortMode::Cpu => "sort: CPU ▼",
        SortMode::Io => "sort: IO ▼",
    };
    let mode_label = if app.group_processes {
        "grouped [t]"
    } else {
        "flat [t]"
    };

    let selected_pos = app.table_state.selected().map(|i| i + 1).unwrap_or(0);
    let total_procs = app
        .status
        .total_process_count
        .max(app.status.top_memory_processes.len());
    let wide = area.width >= 66;

    let mut left_spans = vec![
        Span::styled(
            " ▸ PROCESSES ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("[{sort_label}] "),
            Style::default().fg(palette().mint),
        ),
        Span::styled(
            format!("[{mode_label}] "),
            Style::default().fg(palette().sage),
        ),
    ];
    if app.filter_active || !app.filter_query.is_empty() {
        let cursor = if app.filter_active { "█" } else { "" };
        left_spans.push(Span::styled(
            format!(" /{}{cursor} ", app.filter_query),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let title_left = Line::from(left_spans);

    let total_ram = app.status.memory.total_bytes;
    let (visible_len, rows, header, constraints) = if app.group_processes {
        let groups = app.grouped_processes();
        let g_len = groups.len();
        let rows: Vec<Row<'_>> = groups
            .into_iter()
            .map(|g| {
                let name_lbl = if g.is_project {
                    format!("◇ {}", truncate(&g.label, 20))
                } else {
                    truncate(&g.label, 22)
                };
                let io_str = if g.io_bytes_per_sec > 0 {
                    format_rate(g.io_bytes_per_sec)
                } else {
                    String::from("—")
                };
                let ports_str = if g.ports.is_empty() {
                    String::from("—")
                } else {
                    g.ports
                        .iter()
                        .take(2)
                        .map(|pt| format!(":{pt}"))
                        .collect::<Vec<_>>()
                        .join(" ")
                };
                let mut cells = vec![
                    Cell::from(format!("{:>4}x", g.count)).style(Style::default().fg(
                        if g.is_project {
                            palette().mint
                        } else {
                            palette().sage
                        },
                    )),
                    Cell::from(if g.has_d_state {
                        format!("[D] {name_lbl}")
                    } else {
                        name_lbl
                    })
                    .style(Style::default().fg(if g.has_d_state {
                        palette().coral
                    } else if g.is_project {
                        palette().mint
                    } else {
                        palette().butter
                    })),
                ];
                if wide {
                    cells.push(Cell::from(ports_str).style(Style::default().fg(palette().butter)));
                }
                cells.push(
                    Cell::from(format!("{:>9}", io_str)).style(Style::default().fg(
                        if g.io_bytes_per_sec >= 1024 * 1024 {
                            palette().amber
                        } else {
                            palette().sage
                        },
                    )),
                );
                cells.push(
                    Cell::from(format!("{:>9}", format_bytes(g.memory_bytes))).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                );
                cells.push(
                    Cell::from(format!("{:>5.1}%", g.cpu_usage_percent))
                        .style(Style::default().fg(level_color(f64::from(g.cpu_usage_percent)))),
                );
                Row::new(cells)
            })
            .collect();

        let mut hdr = vec![Cell::from("  CNT"), Cell::from("PROJECT / APP")];
        let mut cons = vec![Constraint::Length(6), Constraint::Min(14)];
        if wide {
            hdr.push(Cell::from("PORTS"));
            cons.push(Constraint::Length(10));
        }
        hdr.extend([
            Cell::from("  DISK IO"),
            Cell::from("      RAM"),
            Cell::from("  CPU%"),
        ]);
        cons.extend([
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(7),
        ]);
        (
            g_len,
            rows,
            Row::new(hdr).style(
                Style::default()
                    .fg(palette().sage)
                    .add_modifier(Modifier::BOLD),
            ),
            cons,
        )
    } else {
        let visible = app.visible_processes();
        let v_len = visible.len();
        let rows: Vec<Row<'_>> = visible
            .into_iter()
            .map(|p| {
                let share = ratio_percent(p.memory_bytes, total_ram);
                let proj_tag = app.match_project_for_cwd(p.cwd.as_deref());
                let proc_lbl = match (p.is_d_state, proj_tag) {
                    (true, Some(pn)) => format!("[D] {} [{pn}]", p.name),
                    (true, None) => format!("[D] {}", p.name),
                    (false, Some(pn)) => format!("{} [{pn}]", p.name),
                    (false, None) => p.name.clone(),
                };
                let io_str = if p.io_bytes_per_sec > 0 {
                    format_rate(p.io_bytes_per_sec)
                } else {
                    String::from("—")
                };
                let mut cells = vec![
                    Cell::from(format!("{:>6}", p.pid)).style(Style::default().fg(palette().sage)),
                    Cell::from(truncate(&proc_lbl, 24)).style(Style::default().fg(
                        if p.is_d_state {
                            palette().coral
                        } else if proj_tag.is_some() {
                            palette().mint
                        } else {
                            palette().butter
                        },
                    )),
                ];
                if wide {
                    cells.push(
                        Cell::from(share_bar_string(share))
                            .style(Style::default().fg(level_color(share * 2.5))),
                    );
                }
                cells.push(
                    Cell::from(format!("{:>9}", io_str)).style(Style::default().fg(
                        if p.io_bytes_per_sec >= 1024 * 1024 {
                            palette().amber
                        } else {
                            palette().sage
                        },
                    )),
                );
                cells.push(
                    Cell::from(format!("{:>9}", format_bytes(p.memory_bytes))).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                );
                cells.push(
                    Cell::from(format!("{:>5.1}%", p.cpu_usage_percent))
                        .style(Style::default().fg(level_color(f64::from(p.cpu_usage_percent)))),
                );
                Row::new(cells)
            })
            .collect();

        let mut hdr = vec![Cell::from("   PID"), Cell::from("PROCESS")];
        let mut cons = vec![Constraint::Length(7), Constraint::Min(14)];
        if wide {
            hdr.push(Cell::from("SHARE"));
            cons.push(Constraint::Length(9));
        }
        hdr.extend([
            Cell::from("  DISK IO"),
            Cell::from("      RAM"),
            Cell::from("  CPU%"),
        ]);
        cons.extend([
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(7),
        ]);
        (
            v_len,
            rows,
            Row::new(hdr).style(
                Style::default()
                    .fg(palette().sage)
                    .add_modifier(Modifier::BOLD),
            ),
            cons,
        )
    };

    let count_label = if app.group_processes {
        format!(" {selected_pos}/{visible_len} groups ({total_procs} procs) ")
    } else if !app.filter_query.is_empty() {
        format!(" {selected_pos}/{visible_len} filtered ({total_procs} total) ")
    } else {
        format!(" {selected_pos}/{total_procs} ")
    };
    let title_right = Line::from(vec![Span::styled(
        count_label,
        Style::default().fg(palette().sage),
    )]);
    let block = card_block(title_left).title_bottom(title_right.alignment(Alignment::Right));

    let table = Table::new(rows, constraints)
        .header(header)
        .block(block)
        .row_highlight_style(
            Style::default()
                .bg(palette().forest)
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸");

    frame.render_stateful_widget(table, area, &mut app.table_state);
}

pub(super) fn draw_inspect_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    detail: &ProcessDetail,
    app: &App,
) {
    let popup = centered_rect(76, 55, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(" ◆ INSPECT · {} (PID {}) ", detail.name, detail.pid),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [Esc/Enter] close · [n/N] throttle/restore · [x] SIGTERM ",
        Style::default().fg(palette().sage),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let ports: Vec<String> = app
        .status
        .listening_ports
        .iter()
        .filter(|p| p.pid == Some(detail.pid))
        .map(|p| format!("{}:{}", p.address, p.port))
        .collect();

    let ppid = detail
        .parent_pid
        .map(|p| p.to_string())
        .unwrap_or_else(|| String::from("—"));
    let cwd = detail.cwd.as_deref().unwrap_or("unavailable");
    let exe = detail.exe.as_deref().unwrap_or("unavailable");
    let ports_text = if ports.is_empty() {
        String::from("none")
    } else {
        ports.join(", ")
    };

    let lines = vec![
        Line::from(vec![
            Span::styled("PID / PPID  ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{} / {ppid}", detail.pid),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("   RAM  ", Style::default().fg(palette().sage)),
            Span::styled(
                format_bytes(detail.memory_bytes),
                Style::default().fg(palette().mint),
            ),
            Span::styled("   UP  ", Style::default().fg(palette().sage)),
            Span::styled(
                format_uptime(detail.run_time_secs),
                Style::default().fg(palette().butter),
            ),
        ]),
        Line::from(vec![
            Span::styled("PORTS       ", Style::default().fg(palette().sage)),
            Span::styled(ports_text, Style::default().fg(palette().mint)),
        ]),
        Line::from(vec![
            Span::styled("WORK DIR    ", Style::default().fg(palette().sage)),
            Span::styled(cwd, Style::default().fg(palette().butter)),
        ]),
        Line::from(vec![
            Span::styled("EXECUTABLE  ", Style::default().fg(palette().sage)),
            Span::styled(exe, Style::default().fg(palette().sage)),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            "COMMAND LINE",
            Style::default()
                .fg(palette().sage)
                .add_modifier(Modifier::BOLD),
        )),
        Line::from(Span::styled(
            &detail.cmdline,
            Style::default().fg(palette().butter),
        )),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub(super) fn draw_confirm_kill_overlay(frame: &mut Frame<'_>, area: Rect, pid: u32, name: &str) {
    let popup = centered_fixed_rect(58, 9, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ▲ CONFIRM SIGTERM ",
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

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Send ", Style::default().fg(palette().sage)),
            Span::styled(
                "SIGTERM",
                Style::default()
                    .fg(palette().coral)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{name} (PID {pid})"),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(palette().sage)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default()
                    .fg(palette().canvas)
                    .bg(palette().coral)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Confirm    ", Style::default().fg(palette().butter)),
            Span::styled(
                " n / Esc ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Cancel", Style::default().fg(palette().sage)),
        ]),
    ];

    frame.render_widget(
        Paragraph::new(lines)
            .alignment(Alignment::Center)
            .wrap(Wrap { trim: true }),
        inner,
    );
}

pub(super) fn format_duration_ns(ns: u64) -> String {
    let ms = ns as f64 / 1_000_000.0;
    if ms >= 60_000.0 {
        format!("{:.1}m", ms / 60_000.0)
    } else if ms >= 1_000.0 {
        format!("{:.1}s", ms / 1_000.0)
    } else {
        format!("{ms:.0}ms")
    }
}

impl App {
    fn match_project_for_cwd(&self, cwd: Option<&str>) -> Option<&str> {
        match_project_name(&self.projects, cwd)
    }

    pub(super) fn visible_processes(&self) -> Vec<&ProcessInfo> {
        let needle = self.filter_query.trim().to_ascii_lowercase();
        let mut list: Vec<&ProcessInfo> = self
            .status
            .top_memory_processes
            .iter()
            .filter(|p| {
                if needle.is_empty() {
                    true
                } else {
                    let proj = self.match_project_for_cwd(p.cwd.as_deref()).unwrap_or("");
                    p.name.to_ascii_lowercase().contains(&needle)
                        || p.pid.to_string().contains(&needle)
                        || proj.to_ascii_lowercase().contains(&needle)
                }
            })
            .collect();

        match self.sort_mode {
            SortMode::Memory => list.sort_by(|a, b| {
                b.memory_bytes
                    .cmp(&a.memory_bytes)
                    .then_with(|| a.pid.cmp(&b.pid))
            }),
            SortMode::Cpu => list.sort_by(|a, b| {
                b.cpu_usage_percent
                    .total_cmp(&a.cpu_usage_percent)
                    .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            }),
            SortMode::Io => list.sort_by(|a, b| {
                b.io_bytes_per_sec
                    .cmp(&a.io_bytes_per_sec)
                    .then_with(|| b.cpu_usage_percent.total_cmp(&a.cpu_usage_percent))
                    .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            }),
        }
        list
    }

    pub(super) fn grouped_processes(&self) -> Vec<ProcessGroupRow> {
        let needle = self.filter_query.trim().to_ascii_lowercase();
        let mut port_by_pid: HashMap<u32, Vec<u16>> = HashMap::new();
        for port in &self.status.listening_ports {
            if let Some(pid) = port.pid {
                port_by_pid.entry(pid).or_default().push(port.port);
            }
        }

        struct GroupAcc {
            row: ProcessGroupRow,
            lead_score: u64,
        }
        let mut buckets: HashMap<String, GroupAcc> = HashMap::new();

        for p in &self.status.top_memory_processes {
            let proj_name = self.match_project_for_cwd(p.cwd.as_deref());
            let (key, label, is_project) = if let Some(pn) = proj_name {
                (format!("proj:{pn}"), pn.to_string(), true)
            } else {
                let norm = p.name.trim().to_string();
                (format!("app:{}", norm.to_ascii_lowercase()), norm, false)
            };

            let score = match self.sort_mode {
                SortMode::Memory => p.memory_bytes,
                SortMode::Cpu => (p.cpu_usage_percent.max(0.0) * 100.0) as u64,
                SortMode::Io => p.io_bytes_per_sec,
            };
            let entry = buckets.entry(key).or_insert_with(|| GroupAcc {
                row: ProcessGroupRow {
                    label,
                    is_project,
                    lead_pid: p.pid,
                    count: 0,
                    memory_bytes: 0,
                    cpu_usage_percent: 0.0,
                    io_bytes_per_sec: 0,
                    ports: Vec::new(),
                    has_d_state: false,
                },
                lead_score: 0,
            });
            entry.row.count += 1;
            entry.row.memory_bytes = entry.row.memory_bytes.saturating_add(p.memory_bytes);
            entry.row.cpu_usage_percent += p.cpu_usage_percent.max(0.0);
            entry.row.io_bytes_per_sec = entry
                .row
                .io_bytes_per_sec
                .saturating_add(p.io_bytes_per_sec);
            entry.row.has_d_state |= p.is_d_state;
            if score >= entry.lead_score {
                entry.lead_score = score;
                entry.row.lead_pid = p.pid;
            }
            if let Some(ports) = port_by_pid.get(&p.pid) {
                for &pt in ports {
                    if !entry.row.ports.contains(&pt) {
                        entry.row.ports.push(pt);
                    }
                }
            }
        }

        let mut rows: Vec<ProcessGroupRow> = buckets
            .into_values()
            .map(|a| a.row)
            .filter(|row| {
                needle.is_empty()
                    || row.label.to_ascii_lowercase().contains(&needle)
                    || row.lead_pid.to_string().contains(&needle)
            })
            .collect();

        match self.sort_mode {
            SortMode::Memory => rows.sort_by(|a, b| {
                b.memory_bytes
                    .cmp(&a.memory_bytes)
                    .then_with(|| a.label.cmp(&b.label))
            }),
            SortMode::Cpu => rows.sort_by(|a, b| {
                b.cpu_usage_percent
                    .total_cmp(&a.cpu_usage_percent)
                    .then_with(|| b.memory_bytes.cmp(&a.memory_bytes))
            }),
            SortMode::Io => rows.sort_by(|a, b| {
                b.io_bytes_per_sec
                    .cmp(&a.io_bytes_per_sec)
                    .then_with(|| b.cpu_usage_percent.total_cmp(&a.cpu_usage_percent))
            }),
        }
        rows
    }

    fn process_row_count(&self) -> usize {
        if self.group_processes {
            self.grouped_processes().len()
        } else {
            self.visible_processes().len()
        }
    }

    pub(super) fn selected_process(&self) -> Option<ProcessInfo> {
        let idx = self.table_state.selected()?;
        if self.group_processes {
            let grp = self.grouped_processes().into_iter().nth(idx)?;
            return self
                .status
                .top_memory_processes
                .iter()
                .find(|p| p.pid == grp.lead_pid)
                .cloned();
        }
        self.visible_processes().get(idx).copied().cloned()
    }

    pub(super) fn clamp_selection(&mut self) {
        let len = self.process_row_count();
        clamp_table_selection(&mut self.table_state, len);
    }

    pub(super) fn move_selection(&mut self, delta: isize) {
        let len = self.process_row_count();
        step_table_selection(&mut self.table_state, len, delta);
    }

    pub(super) fn select_first(&mut self) {
        if self.process_row_count() > 0 {
            self.table_state.select(Some(0));
        }
    }

    pub(super) fn select_last(&mut self) {
        let len = self.process_row_count();
        if len > 0 {
            self.table_state.select(Some(len - 1));
        }
    }

    pub(super) fn throttle_selected_process(&mut self, throttle: bool) {
        let Some(proc_) = self.selected_process() else {
            self.set_toast("▲ No process selected", true);
            return;
        };
        match throttle_process(proc_.pid, throttle) {
            Ok(msg) => self.set_toast(format!("✓ {} — {msg}", proc_.name), false),
            Err(err) => self.set_toast(format!("▲ {err}"), true),
        }
    }
}

pub(super) fn handle_overlay_key(app: &mut App, code: KeyCode, request_refresh: &mut bool) -> bool {
    match &mut app.overlay {
        Overlay::ConfirmKill { pid, name } => {
            let (pid, name) = (*pid, name.clone());
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    match terminate_process(pid) {
                        Ok(()) => {
                            app.set_toast(format!("✓ Sent SIGTERM to {name} (PID {pid})"), false);
                            *request_refresh = true;
                        }
                        Err(err) => {
                            app.set_toast(format!("▲ {err}"), true);
                        }
                    }
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    app.overlay = Overlay::None;
                    app.set_toast("Termination cancelled", false);
                }
                _ => {}
            }
        }
        Overlay::Inspect(detail) => {
            let (pid, name) = (detail.pid, detail.name.clone());
            match code {
                KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Char('n') => match throttle_process(pid, true) {
                    Ok(msg) => app.set_toast(format!("✓ {name} — {msg}"), false),
                    Err(err) => app.set_toast(format!("▲ {err}"), true),
                },
                KeyCode::Char('N') => match throttle_process(pid, false) {
                    Ok(msg) => app.set_toast(format!("✓ {name} — {msg}"), false),
                    Err(err) => app.set_toast(format!("▲ {err}"), true),
                },
                KeyCode::Char('x') => {
                    app.overlay = Overlay::ConfirmKill { pid, name };
                }
                _ => {}
            }
        }
        _ => return false,
    }
    true
}
