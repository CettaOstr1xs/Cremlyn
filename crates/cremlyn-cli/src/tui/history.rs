use std::collections::VecDeque;
use std::time::{SystemTime, UNIX_EPOCH};

use cremlyn_core::{
    BottleneckKind, BottleneckReport, HistoryReport, HistoryStore, ProcessInfo, ProjectInfo,
    SyncActivityKind, SyncActivityRecord, diagnose_bottleneck,
};
use crossterm::event::{KeyCode, MouseEvent, MouseEventKind};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Position, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use super::projects::match_project_name;
use super::telemetry::{format_rate, level_color, ratio_percent};
use super::theme::palette;
use super::{
    App, FLIGHT_CAP, HISTORY_CAP, Overlay, RightTab, card_block, centered_fixed_rect,
    clamp_table_selection, format_relative_age, step_table_selection, truncate,
};
use crate::ui::format_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryTab {
    Vitals,
    SyncLog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum HistoryWindow {
    Hours24,
    Days7,
    Days30,
}

impl HistoryWindow {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Hours24 => "24h",
            Self::Days7 => "7d",
            Self::Days30 => "30d",
        }
    }

    fn secs(self) -> u64 {
        match self {
            Self::Hours24 => 86_400,
            Self::Days7 => 7 * 86_400,
            Self::Days30 => 30 * 86_400,
        }
    }

    pub(super) fn next(self) -> Self {
        match self {
            Self::Hours24 => Self::Days7,
            Self::Days7 => Self::Days30,
            Self::Days30 => Self::Hours24,
        }
    }
}

#[derive(Debug, Clone)]
pub(super) struct FlightFrame {
    captured_at: i64,
    cpu_pct: f32,
    ram_pct: f64,
    cpu_psi: f32,
    io_psi: f32,
    mem_psi: f32,
    disk_bps: u64,
    d_state: usize,
    bottleneck: BottleneckReport,
    culprits: Vec<ProcessInfo>,
}

fn filter_history_snapshots<'a>(
    report: Option<&'a HistoryReport>,
    query: &str,
) -> Vec<&'a cremlyn_core::SnapshotRecord> {
    let Some(rep) = report else {
        return Vec::new();
    };
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return rep.snapshots.iter().collect();
    }
    rep.snapshots
        .iter()
        .filter(|snap| {
            let note = snap.note.as_deref().unwrap_or("");
            let proc_name = snap.top_process_name.as_deref().unwrap_or("");
            let age = format_relative_age(snap.captured_at);
            note.to_ascii_lowercase().contains(&q)
                || proc_name.to_ascii_lowercase().contains(&q)
                || age.to_ascii_lowercase().contains(&q)
        })
        .collect()
}

fn filter_history_activities<'a>(
    activities: &'a [SyncActivityRecord],
    query: &str,
) -> Vec<&'a SyncActivityRecord> {
    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return activities.iter().collect();
    }
    activities
        .iter()
        .filter(|act| {
            act.project_name.to_ascii_lowercase().contains(&q)
                || act.kind.short_tag().to_ascii_lowercase().contains(&q)
                || act.kind.as_str().to_ascii_lowercase().contains(&q)
                || act.target.to_ascii_lowercase().contains(&q)
                || act.summary.to_ascii_lowercase().contains(&q)
                || act
                    .files
                    .iter()
                    .any(|f| f.to_ascii_lowercase().contains(&q))
        })
        .collect()
}

pub(super) fn draw_history(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    let tab = app.history_tab;
    let window = app.history_window;
    let filtered_snaps = filter_history_snapshots(app.history_report.as_ref(), &app.filter_query);
    let filtered_acts = filter_history_activities(&app.history_activities, &app.filter_query);

    let tab_pill = |label: &str, active: bool| -> Span<'static> {
        if active {
            Span::styled(
                format!(" ◆ {label} "),
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            )
        } else {
            Span::styled(
                format!(" {label} "),
                Style::default().fg(palette().sage).bg(palette().forest),
            )
        }
    };

    let mut title_spans = vec![
        Span::styled(
            " ◆ HISTORY ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        tab_pill("VITALS", tab == HistoryTab::Vitals),
        Span::raw(" "),
        tab_pill("SYNC LOG", tab == HistoryTab::SyncLog),
    ];
    if tab == HistoryTab::Vitals {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(" {} ", window.label()),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().amber)
                .add_modifier(Modifier::BOLD),
        ));
    } else if !filtered_acts.is_empty() {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(" {} events ", filtered_acts.len()),
            Style::default().fg(palette().sage),
        ));
    }
    if app.filter_active || !app.filter_query.is_empty() {
        let cursor = if app.filter_active { "█" } else { "" };
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(" /{}{cursor} ", app.filter_query),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let status_note = match tab {
        HistoryTab::Vitals => {
            format!(
                " {} · {} snaps · [↵] ask AI · ←/→ switch ",
                window.label(),
                filtered_snaps.len()
            )
        }
        HistoryTab::SyncLog => {
            let total = filtered_acts.len();
            let pos = if total == 0 {
                0
            } else {
                app.history_sync_state.selected().unwrap_or(0) + 1
            };
            format!(" {pos}/{total} events · [↵] ask AI · [/] filter ")
        }
    };

    let block = card_block(Line::from(title_spans)).title_bottom(
        Line::from(Span::styled(
            status_note,
            Style::default().fg(palette().sage),
        ))
        .alignment(Alignment::Right),
    );

    let inner = block.inner(area);
    frame.render_widget(block, area);

    match tab {
        HistoryTab::Vitals => {
            draw_history_vitals_tab(
                frame,
                inner,
                window,
                app.history_report.as_ref(),
                &filtered_snaps,
                &mut app.history_vitals_state,
            );
        }
        HistoryTab::SyncLog => {
            let panes = Layout::vertical([Constraint::Percentage(52), Constraint::Percentage(48)])
                .split(inner);
            app.history_sync_panes = [panes[0], panes[1]];
            draw_history_sync_log_tab(
                frame,
                inner,
                app.history_sync_panes,
                &filtered_acts,
                &mut app.history_sync_state,
                &mut app.history_file_scroll,
            );
        }
    }
}

pub(super) fn draw_flight_recorder_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    flight_ring: &VecDeque<FlightFrame>,
    peak_flight: Option<&FlightFrame>,
    projects: &[ProjectInfo],
    cursor: usize,
    show_peak: bool,
) {
    let w = area.width.saturating_sub(4).clamp(68, 102);
    let h = area.height.saturating_sub(4).clamp(18, 26);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let ring_len = flight_ring.len();
    let idx = cursor.min(ring_len.saturating_sub(1));
    let selected_frame = if show_peak {
        peak_flight.or_else(|| flight_ring.get(idx))
    } else {
        flight_ring.get(idx)
    };
    let is_showing_peak = show_peak && peak_flight.is_some();

    let mode_pill = if is_showing_peak {
        Span::styled(
            " PEAK HITCH ",
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(
                " FRAME {}/{} ",
                if ring_len == 0 { 0 } else { idx + 1 },
                ring_len
            ),
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        )
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if is_showing_peak {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(vec![
            Span::styled(
                " ◆ FLIGHT RECORDER · HITCH REPLAY ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::raw(" "),
            mode_pill,
        ]))
        .title_bottom(
            Line::from(Span::styled(
                " [←→] scrub · [p] peak hitch · [Enter] ask AI · [c] clear peak · [Esc] close ",
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let Some(snap) = selected_frame else {
        frame.render_widget(Paragraph::new("  No flight samples captured yet."), inner);
        return;
    };

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(6), Constraint::Min(6)])
        .split(inner);

    // Compact 60-sample severity strip so hitches jump right off the timeline.
    let mut timeline_spans = vec![Span::styled(
        "  TIMELINE ",
        Style::default().fg(palette().sage),
    )];
    for (i, f) in flight_ring.iter().enumerate() {
        let ch = if f.bottleneck.severity_score >= 70 {
            "█"
        } else if f.bottleneck.severity_score >= 45 {
            "▆"
        } else if f.bottleneck.severity_score >= 25 {
            "▄"
        } else {
            "▂"
        };
        let mut color = if f.bottleneck.severity_score >= 70 {
            palette().coral
        } else if f.bottleneck.severity_score >= 45 {
            palette().amber
        } else {
            palette().mint
        };
        if !is_showing_peak && i == idx {
            color = palette().butter;
        }
        timeline_spans.push(Span::styled(
            ch,
            Style::default()
                .fg(color)
                .add_modifier(if !is_showing_peak && i == idx {
                    Modifier::BOLD
                } else {
                    Modifier::empty()
                }),
        ));
    }

    let verdict_color = match snap.bottleneck.kind {
        BottleneckKind::Healthy => palette().mint,
        BottleneckKind::CpuSaturation | BottleneckKind::ThermalThrottle => palette().amber,
        BottleneckKind::DiskIoStall
        | BottleneckKind::MemoryThrash
        | BottleneckKind::DStateFreeze => palette().coral,
    };
    let summary_lines = vec![
        Line::from(timeline_spans),
        Line::from(vec![
            Span::styled("  VERDICT  ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{} (score {}/100 · {} ago)",
                    snap.bottleneck.headline,
                    snap.bottleneck.severity_score,
                    format_relative_age(snap.captured_at)
                ),
                Style::default()
                    .fg(verdict_color)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("  CAUSE    ", Style::default().fg(palette().sage)),
            Span::styled(
                snap.bottleneck.cause.clone(),
                Style::default().fg(palette().butter),
            ),
        ]),
        Line::from(vec![
            Span::styled("  PRESSURE ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "CPU {:.1}% · RAM {:.1}% · Disk {} · D-state {} · PSI C {:.1}% / IO {:.1}% / M {:.1}%",
                    snap.cpu_pct,
                    snap.ram_pct,
                    format_rate(snap.disk_bps),
                    snap.d_state,
                    snap.cpu_psi,
                    snap.io_psi,
                    snap.mem_psi
                ),
                Style::default().fg(palette().mint),
            ),
        ]),
        Line::raw(""),
        Line::from(Span::styled(
            "  TOP CULPRITS AT THIS SECOND",
            Style::default()
                .fg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    frame.render_widget(Paragraph::new(summary_lines), chunks[0]);

    let rows: Vec<Row<'_>> = snap
        .culprits
        .iter()
        .map(|p| {
            let io = if p.io_bytes_per_sec > 0 {
                format_rate(p.io_bytes_per_sec)
            } else {
                String::from("—")
            };
            let proj = match_project_name(projects, p.cwd.as_deref()).unwrap_or("—");
            Row::new(vec![
                Cell::from(format!("{:>6}", p.pid)).style(Style::default().fg(palette().sage)),
                Cell::from(if p.is_d_state {
                    format!("[D] {}", truncate(&p.name, 18))
                } else {
                    truncate(&p.name, 22)
                })
                .style(Style::default().fg(if p.is_d_state {
                    palette().coral
                } else {
                    palette().butter
                })),
                Cell::from(truncate(proj, 16)).style(Style::default().fg(palette().mint)),
                Cell::from(format!("{:>10}", io)).style(Style::default().fg(palette().amber)),
                Cell::from(format!("{:>9}", format_bytes(p.memory_bytes)))
                    .style(Style::default().fg(palette().butter)),
                Cell::from(format!("{:>5.1}%", p.cpu_usage_percent))
                    .style(Style::default().fg(level_color(f64::from(p.cpu_usage_percent)))),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("   PID"),
        Cell::from("PROCESS"),
        Cell::from("PROJECT"),
        Cell::from("  DISK IO"),
        Cell::from("      RAM"),
        Cell::from("  CPU%"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(7),
            Constraint::Min(18),
            Constraint::Length(17),
            Constraint::Length(11),
            Constraint::Length(10),
            Constraint::Length(7),
        ],
    )
    .header(header);
    frame.render_widget(table, chunks[1]);
}

fn draw_history_vitals_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    window: HistoryWindow,
    report: Option<&HistoryReport>,
    filtered_snaps: &[&cremlyn_core::SnapshotRecord],
    state: &mut TableState,
) {
    let Some(rep) = report else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  ▲ Local SQLite history database is unavailable.",
                    Style::default().fg(palette().amber),
                )),
            ]),
            area,
        );
        return;
    };

    if rep.snapshots.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    format!(
                        "  No workstation snapshots recorded in the last {}.",
                        window.label()
                    ),
                    Style::default().fg(palette().sage),
                )),
                Line::from(Span::styled(
                    "  Cremlyn captures 15m baselines automatically, or run `cremlyn snapshot`.",
                    Style::default().fg(palette().sage),
                )),
            ]),
            area,
        );
        return;
    }

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(5), Constraint::Min(4)])
        .split(area);

    // Build chronological sparklines (oldest -> newest)
    let spark_w = area.width.saturating_sub(24).clamp(16, 48) as usize;
    let cpu_series: Vec<f64> = rep
        .snapshots
        .iter()
        .rev()
        .map(|s| f64::from(s.cpu_usage_percent).clamp(0.0, 100.0))
        .collect();
    let ram_series: Vec<f64> = rep
        .snapshots
        .iter()
        .rev()
        .map(|s| ratio_percent(s.mem_used_bytes, s.mem_total_bytes).clamp(0.0, 100.0))
        .collect();

    let s = &rep.summary;
    let ram_delta = s
        .mem_delta_bytes
        .map(|d| {
            let sign = if d >= 0 { "+" } else { "-" };
            format!("{sign}{}", format_bytes(d.unsigned_abs()))
        })
        .unwrap_or_else(|| String::from("—"));
    let disk_delta = s
        .root_disk_used_delta_bytes
        .map(|d| {
            let sign = if d >= 0 { "+" } else { "-" };
            format!("{sign}{}", format_bytes(d.unsigned_abs()))
        })
        .unwrap_or_else(|| String::from("—"));

    let summary_lines = vec![
        Line::from(vec![
            Span::styled("  SAMPLES ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{} in {}", s.sample_count, window.label()),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  ·  RAM trend ", Style::default().fg(palette().sage)),
            Span::styled(ram_delta, Style::default().fg(palette().mint)),
            Span::styled("  ·  Disk / ", Style::default().fg(palette().sage)),
            Span::styled(disk_delta, Style::default().fg(palette().sage)),
        ]),
        Line::from(vec![
            Span::styled("  CPU     ", Style::default().fg(palette().sage)),
            Span::styled(
                render_block_sparkline(&cpu_series, spark_w),
                Style::default().fg(palette().butter),
            ),
            Span::styled(
                format!(
                    "  avg {:.1}% · peak {:.1}%",
                    s.avg_cpu_percent, s.peak_cpu_percent
                ),
                Style::default().fg(palette().sage),
            ),
        ]),
        Line::from(vec![
            Span::styled("  RAM     ", Style::default().fg(palette().sage)),
            Span::styled(
                render_block_sparkline(&ram_series, spark_w),
                Style::default().fg(palette().mint),
            ),
            Span::styled(
                format!(
                    "  avg {} · peak {}",
                    format_bytes(s.avg_mem_used_bytes),
                    format_bytes(s.peak_mem_used_bytes)
                ),
                Style::default().fg(palette().sage),
            ),
        ]),
        Line::raw(""),
    ];
    frame.render_widget(Paragraph::new(summary_lines), chunks[0]);

    let rows: Vec<Row<'_>> = filtered_snaps
        .iter()
        .map(|snap| {
            let age = format_relative_age(snap.captured_at);
            let disk_free = snap
                .root_disk_avail_bytes
                .map(format_bytes)
                .unwrap_or_else(|| String::from("—"));
            let note_raw = snap
                .note
                .as_deref()
                .or(snap.top_process_name.as_deref())
                .unwrap_or("auto");
            let is_event = note_raw.starts_with("event:");
            Row::new(vec![
                Cell::from(format!(" {age:<10}")).style(Style::default().fg(palette().sage)),
                Cell::from(format!("{:>5.1}%", snap.cpu_usage_percent))
                    .style(Style::default().fg(level_color(f64::from(snap.cpu_usage_percent)))),
                Cell::from(format!("{:>8}", format_bytes(snap.mem_used_bytes)))
                    .style(Style::default().fg(palette().butter)),
                Cell::from(format!("{:>8}", format_bytes(snap.swap_used_bytes)))
                    .style(Style::default().fg(palette().sage)),
                Cell::from(format!("{disk_free:>9}")).style(Style::default().fg(palette().sage)),
                Cell::from(truncate(note_raw, 36)).style(Style::default().fg(if is_event {
                    palette().coral
                } else {
                    palette().mint
                })),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from(" AGE"),
        Cell::from("  CPU%"),
        Cell::from("     RAM"),
        Cell::from("    SWAP"),
        Cell::from("DISK FREE"),
        Cell::from("NOTE / ANOMALY"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(11),
            Constraint::Length(7),
            Constraint::Length(9),
            Constraint::Length(9),
            Constraint::Length(10),
            Constraint::Min(20),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(palette().forest)
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");
    frame.render_stateful_widget(table, chunks[1], state);
}

fn draw_history_sync_log_tab(
    frame: &mut Frame<'_>,
    area: Rect,
    [events_area, files_area]: [Rect; 2],
    activities: &[&SyncActivityRecord],
    state: &mut TableState,
    file_scroll: &mut usize,
) {
    if activities.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No Remote or Git sync activities recorded yet.",
                    Style::default().fg(palette().sage),
                )),
                Line::from(Span::styled(
                    "  Any SFTP/FTP pull or upload (`[s]`) and Git pull, commit, or push (`[g]`) will be logged here with its exact file list.",
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            area,
        );
        return;
    }

    let rows: Vec<Row<'_>> = activities
        .iter()
        .map(|act| {
            let age = format_relative_age(act.occurred_at);
            let tag_color = match act.kind {
                SyncActivityKind::RemotePull | SyncActivityKind::GitPull => palette().mint,
                SyncActivityKind::RemoteUpload | SyncActivityKind::GitPush => palette().butter,
                SyncActivityKind::GitCommit => palette().amber,
            };
            let file_count = format!("{} files", act.files.len());
            Row::new(vec![
                Cell::from(format!(" {age:<10}")).style(Style::default().fg(palette().sage)),
                Cell::from(act.kind.short_tag())
                    .style(Style::default().fg(tag_color).add_modifier(Modifier::BOLD)),
                Cell::from(truncate(&act.project_name, 16)).style(
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(format!("{file_count:>8}")).style(Style::default().fg(palette().mint)),
                Cell::from(truncate(&act.summary, 36)).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from(" AGE"),
        Cell::from("ACTION"),
        Cell::from("PROJECT"),
        Cell::from("   FILES"),
        Cell::from("SUMMARY"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(11),
            Constraint::Length(11),
            Constraint::Length(17),
            Constraint::Length(9),
            Constraint::Min(20),
        ],
    )
    .header(header)
    .row_highlight_style(
        Style::default()
            .bg(palette().forest)
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");
    frame.render_stateful_widget(table, events_area, state);

    // Bottom detail pane: shows the exact list of files affected by the highlighted activity!
    let selected_act = state
        .selected()
        .and_then(|idx| activities.get(idx).copied())
        .or_else(|| activities.first().copied());
    if let Some(act) = selected_act {
        let file_count = act.files.len();
        let viewport = usize::from(files_area.height.saturating_sub(1));
        *file_scroll = (*file_scroll).min(file_count.saturating_sub(viewport.max(1)));
        let range = if file_count > viewport && viewport > 0 {
            format!(
                " {}–{}/{file_count} ",
                *file_scroll + 1,
                *file_scroll + viewport
            )
        } else {
            String::new()
        };
        let detail_title = Line::from(vec![
            Span::styled(
                format!(
                    " ▸ AFFECTED FILES ({}) · {} ",
                    act.files.len(),
                    truncate(&act.project_name, 20)
                ),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("{} ", truncate(&act.target, 38)),
                Style::default().fg(palette().mint),
            ),
        ]);
        let range_width = range.chars().count() as u16;
        let detail_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(palette().border))
            .title(Line::styled(range, Style::default().fg(palette().sage)).right_aligned());
        let detail_inner = detail_block.inner(files_area);
        frame.render_widget(detail_block, files_area);
        frame.render_widget(
            Paragraph::new(detail_title),
            Rect::new(
                files_area.x,
                files_area.y,
                files_area.width.saturating_sub(range_width),
                files_area.height.min(1),
            ),
        );

        let mut file_lines = Vec::new();
        if act.files.is_empty() {
            file_lines.push(Line::from(Span::styled(
                format!("  {} (no individual file paths reported)", act.summary),
                Style::default().fg(palette().sage),
            )));
        } else {
            let prefix = match act.kind {
                SyncActivityKind::RemotePull | SyncActivityKind::GitPull => {
                    ("  ↓ ", palette().mint)
                }
                SyncActivityKind::RemoteUpload | SyncActivityKind::GitPush => {
                    ("  ↑ ", palette().butter)
                }
                SyncActivityKind::GitCommit => ("  ◆ ", palette().amber),
            };
            for path in act.files.iter().skip(*file_scroll).take(viewport) {
                file_lines.push(Line::from(vec![
                    Span::styled(prefix.0, Style::default().fg(prefix.1)),
                    Span::styled(
                        path.as_str(),
                        Style::default().fg(Color::Rgb(228, 240, 235)),
                    ),
                ]));
            }
        }
        frame.render_widget(Paragraph::new(file_lines), detail_inner);
    }
}

fn render_block_sparkline(values: &[f64], max_cols: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if values.is_empty() || max_cols == 0 {
        return String::from("—");
    }
    let slice = if values.len() > max_cols {
        &values[values.len() - max_cols..]
    } else {
        values
    };
    slice
        .iter()
        .map(|&v| {
            let idx = ((v.clamp(0.0, 100.0) / 100.0) * 7.0).round() as usize;
            BLOCKS[idx.min(7)]
        })
        .collect()
}

impl App {
    fn filtered_history_snapshots(&self) -> Vec<&cremlyn_core::SnapshotRecord> {
        let q = if self.right_tab == RightTab::History {
            self.filter_query.as_str()
        } else {
            ""
        };
        filter_history_snapshots(self.history_report.as_ref(), q)
    }

    pub(super) fn filtered_history_activities(&self) -> Vec<&SyncActivityRecord> {
        let q = if self.right_tab == RightTab::History {
            self.filter_query.as_str()
        } else {
            ""
        };
        filter_history_activities(&self.history_activities, q)
    }

    pub(super) fn clamp_history_selection(&mut self) {
        let snap_len = self.filtered_history_snapshots().len();
        clamp_table_selection(&mut self.history_vitals_state, snap_len);
        let prev_sync = self.history_sync_state.selected();
        let act_len = self.filtered_history_activities().len();
        clamp_table_selection(&mut self.history_sync_state, act_len);
        if self.history_sync_state.selected() != prev_sync || act_len == 0 {
            self.history_file_scroll = 0;
        }
    }

    pub(super) fn refresh_history_tab(&mut self, store: Option<&HistoryStore>) {
        self.history_report =
            store.and_then(|s| s.query_history(self.history_window.secs(), 60).ok());
        self.history_activities = store
            .and_then(|s| s.list_sync_activities(60).ok())
            .unwrap_or_default();
        self.clamp_history_selection();
    }

    fn toggle_history_subtab(&mut self) {
        self.history_tab = match self.history_tab {
            HistoryTab::Vitals => HistoryTab::SyncLog,
            HistoryTab::SyncLog => HistoryTab::Vitals,
        };
    }

    pub(super) fn move_history_selection(&mut self, delta: isize) {
        match self.history_tab {
            HistoryTab::Vitals => {
                let len = self.filtered_history_snapshots().len();
                step_table_selection(&mut self.history_vitals_state, len, delta);
            }
            HistoryTab::SyncLog => {
                let prev = self.history_sync_state.selected();
                let len = self.filtered_history_activities().len();
                step_table_selection(&mut self.history_sync_state, len, delta);
                if self.history_sync_state.selected() != prev {
                    self.history_file_scroll = 0;
                }
            }
        }
    }

    pub(super) fn select_history_edge(&mut self, first: bool) {
        match self.history_tab {
            HistoryTab::Vitals => {
                let len = self.filtered_history_snapshots().len();
                if len > 0 {
                    self.history_vitals_state
                        .select(Some(if first { 0 } else { len - 1 }));
                }
            }
            HistoryTab::SyncLog => {
                let len = self.filtered_history_activities().len();
                if len > 0 {
                    let target = if first { 0 } else { len - 1 };
                    if self.history_sync_state.selected() != Some(target) {
                        self.history_sync_state.select(Some(target));
                        self.history_file_scroll = 0;
                    }
                }
            }
        }
    }

    pub(super) fn wants_history_mouse(&self) -> bool {
        self.right_tab == RightTab::History
            && self.history_tab == HistoryTab::SyncLog
            && matches!(self.overlay, Overlay::None)
            && !self.filter_active
    }

    pub(super) fn handle_history_mouse(&mut self, mouse: MouseEvent) -> bool {
        if !self.wants_history_mouse() {
            return false;
        }
        let delta = match mouse.kind {
            MouseEventKind::ScrollUp => -1,
            MouseEventKind::ScrollDown => 1,
            _ => return false,
        };
        let point = Position::new(mouse.column, mouse.row);
        let [events, files] = self.history_sync_panes;
        if files.contains(point) {
            self.scroll_history_files(delta);
        } else if events.contains(point) {
            self.move_history_selection(delta);
        } else {
            return false;
        }
        true
    }

    pub(super) fn scroll_history_files(&mut self, delta: isize) {
        if self.history_tab != HistoryTab::SyncLog {
            self.move_history_selection(delta);
            return;
        }
        let file_len = self
            .history_sync_state
            .selected()
            .and_then(|idx| self.filtered_history_activities().get(idx).copied())
            .map_or(0, |a| a.files.len());
        let visible_files = usize::from(self.history_sync_panes[1].height.saturating_sub(1)).max(1);
        self.history_file_scroll = self
            .history_file_scroll
            .saturating_add_signed(delta)
            .min(file_len.saturating_sub(visible_files));
    }

    fn ask_ai_about_selected_history(&mut self, store: Option<&HistoryStore>) {
        let prompt = match self.history_tab {
            HistoryTab::SyncLog => {
                let Some(act) = self
                    .history_sync_state
                    .selected()
                    .and_then(|idx| self.filtered_history_activities().get(idx).copied())
                    .or_else(|| self.filtered_history_activities().first().copied())
                else {
                    self.set_toast("▲ No sync activity selected", true);
                    return;
                };
                let sample_files: Vec<&str> =
                    act.files.iter().take(12).map(String::as_str).collect();
                let files_note = if sample_files.is_empty() {
                    String::from("none listed")
                } else {
                    sample_files.join(", ")
                };
                format!(
                    "Review this {} activity for project `{}` ({}) from {} ago: {}. Files ({} total): {}. Summarize what happened and check for potential risks or follow-up steps.",
                    act.kind.as_str(),
                    act.project_name,
                    act.target,
                    format_relative_age(act.occurred_at),
                    act.summary,
                    act.files.len(),
                    files_note
                )
            }
            HistoryTab::Vitals => {
                let Some(snap) = self
                    .history_vitals_state
                    .selected()
                    .and_then(|idx| self.filtered_history_snapshots().get(idx).copied())
                    .or_else(|| self.filtered_history_snapshots().first().copied())
                else {
                    self.set_toast("▲ No snapshot selected", true);
                    return;
                };
                let note = snap.note.as_deref().unwrap_or("routine baseline");
                let top_proc = snap.top_process_name.as_deref().unwrap_or("unknown");
                format!(
                    "Analyze this recorded system snapshot from {} ago: CPU {:.1}%, RAM {} / {}, Swap {}, Top process: {}, Note: {}. Explain likely causes and safe checks.",
                    format_relative_age(snap.captured_at),
                    snap.cpu_usage_percent,
                    format_bytes(snap.mem_used_bytes),
                    format_bytes(snap.mem_total_bytes),
                    format_bytes(snap.swap_used_bytes),
                    top_proc,
                    note
                )
            }
        };

        self.switch_right_tab(RightTab::AiChat, store);
        self.chat_input = prompt;
        self.chat_cursor = self.chat_input.chars().count();
        self.submit_chat_input(store);
    }

    pub(super) fn record_history(&mut self) {
        let cpu = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        if self.cpu_history.len() == HISTORY_CAP {
            self.cpu_history.pop_front();
        }
        self.cpu_history.push_back(cpu);

        let ram = ratio_percent(
            self.status.memory.used_bytes,
            self.status.memory.total_bytes,
        )
        .clamp(0.0, 100.0);
        if self.ram_history.len() == HISTORY_CAP {
            self.ram_history.pop_front();
        }
        self.ram_history.push_back(ram);

        let rx_bps = self
            .status
            .net_traffic
            .as_ref()
            .map_or(0, |n| n.rx_bytes_per_sec);
        let tx_bps = self
            .status
            .net_traffic
            .as_ref()
            .map_or(0, |n| n.tx_bytes_per_sec);
        if self.net_history.len() == 32 {
            self.net_history.pop_front();
        }
        self.net_history.push_back(rx_bps);
        if self.net_tx_history.len() == 32 {
            self.net_tx_history.pop_front();
        }
        self.net_tx_history.push_back(tx_bps);

        self.bottleneck = diagnose_bottleneck(&self.status, &self.gpus);
        let mut culprits = self.status.top_memory_processes.clone();
        culprits.sort_by(|a, b| {
            let score_b = (b.io_bytes_per_sec / (1024 * 64))
                .saturating_add(u64::from(b.cpu_usage_percent.max(0.0) as u32) * 16)
                .saturating_add(b.memory_bytes / (64 * 1024 * 1024));
            let score_a = (a.io_bytes_per_sec / (1024 * 64))
                .saturating_add(u64::from(a.cpu_usage_percent.max(0.0) as u32) * 16)
                .saturating_add(a.memory_bytes / (64 * 1024 * 1024));
            score_b.cmp(&score_a).then_with(|| a.pid.cmp(&b.pid))
        });
        culprits.truncate(6);

        let now_unix = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);
        let frame = FlightFrame {
            captured_at: now_unix,
            cpu_pct: self.status.cpu_usage_percent,
            ram_pct: ram,
            cpu_psi: self.status.cpu_pressure.map_or(0.0, |p| p.some_avg10),
            io_psi: self.status.io_pressure.map_or(0.0, |p| p.some_avg10),
            mem_psi: self.status.memory_pressure.map_or(0.0, |p| p.some_avg10),
            disk_bps: self.status.disk_io.as_ref().map_or(0, |d| {
                d.read_bytes_per_sec.saturating_add(d.write_bytes_per_sec)
            }),
            d_state: self.status.uninterruptible_count,
            bottleneck: self.bottleneck.clone(),
            culprits,
        };
        if frame.bottleneck.severity_score >= 45
            && self
                .peak_flight
                .as_ref()
                .is_none_or(|p| frame.bottleneck.severity_score >= p.bottleneck.severity_score)
        {
            self.peak_flight = Some(frame.clone());
        }
        if self.flight_ring.len() == FLIGHT_CAP {
            self.flight_ring.pop_front();
        }
        self.flight_ring.push_back(frame);
    }

    pub(super) fn open_flight_recorder(&mut self) {
        let show_peak = self.peak_flight.is_some();
        let cursor = self.flight_ring.len().saturating_sub(1);
        self.overlay = Overlay::FlightRecorder { cursor, show_peak };
    }

    fn ask_ai_about_flight_frame(&mut self, frame: &FlightFrame, store: Option<&HistoryStore>) {
        let culprits: Vec<String> = frame
            .culprits
            .iter()
            .take(5)
            .map(|p| {
                let mib = p.memory_bytes as f64 / (1024.0 * 1024.0);
                let io = format_rate(p.io_bytes_per_sec);
                format!(
                    "{} (PID {}, {:.1}% CPU, {mib:.0} MiB RAM, IO {io}{})",
                    p.name,
                    p.pid,
                    p.cpu_usage_percent,
                    if p.is_d_state { ", D-STATE" } else { "" }
                )
            })
            .collect();
        let prompt = format!(
            "Diagnose this captured Linux Flight Recorder hitch ({} ago): Verdict: {} (score {}/100) — {}. Metrics: CPU {:.1}%, RAM {:.1}%, Disk I/O {}, D-state tasks: {}, PSI cpu {:.1}% / io {:.1}% / mem {:.1}%. Top processes at that second: {}. Recommend safe fixes without killing essential desktop processes.",
            format_relative_age(frame.captured_at),
            frame.bottleneck.headline,
            frame.bottleneck.severity_score,
            frame.bottleneck.cause,
            frame.cpu_pct,
            frame.ram_pct,
            format_rate(frame.disk_bps),
            frame.d_state,
            frame.cpu_psi,
            frame.io_psi,
            frame.mem_psi,
            if culprits.is_empty() {
                String::from("none recorded")
            } else {
                culprits.join("; ")
            }
        );
        self.switch_right_tab(RightTab::AiChat, store);
        self.chat_input = prompt;
        self.chat_cursor = self.chat_input.chars().count();
        self.submit_chat_input(store);
    }
}

pub(super) fn handle_overlay_key(
    app: &mut App,
    code: KeyCode,
    store: Option<&HistoryStore>,
) -> bool {
    match &mut app.overlay {
        Overlay::FlightRecorder { cursor, show_peak } => {
            let ring_len = app.flight_ring.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Char('p') => {
                    if app.peak_flight.is_some() {
                        *show_peak = !*show_peak;
                    } else {
                        app.set_toast("◇ No severe hitch frame captured yet", false);
                    }
                }
                KeyCode::Left | KeyCode::Char('h') => {
                    *show_peak = false;
                    *cursor = cursor.saturating_sub(1);
                }
                KeyCode::Right | KeyCode::Char('l') => {
                    *show_peak = false;
                    if ring_len > 0 {
                        *cursor = (*cursor + 1).min(ring_len - 1);
                    }
                }
                KeyCode::Char('c') => {
                    app.peak_flight = None;
                    *show_peak = false;
                    app.set_toast("✓ Cleared recorded peak hitch", false);
                }
                KeyCode::Enter => {
                    let chosen = if *show_peak {
                        app.peak_flight.clone()
                    } else {
                        app.flight_ring.get(*cursor).cloned()
                    };
                    if let Some(frame_snap) = chosen {
                        app.ask_ai_about_flight_frame(&frame_snap, store);
                    } else {
                        app.overlay = Overlay::None;
                    }
                }
                _ => {}
            }
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_tab_key(app: &mut App, code: KeyCode, store: Option<&HistoryStore>) -> bool {
    match code {
        KeyCode::Left | KeyCode::Right => {
            app.toggle_history_subtab();
        }
        KeyCode::Char('w') => {
            app.history_window = app.history_window.next();
            app.refresh_history_tab(store);
        }
        KeyCode::Enter => {
            app.ask_ai_about_selected_history(store);
        }
        _ => return false,
    }
    true
}
