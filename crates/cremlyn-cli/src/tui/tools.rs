use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use cremlyn_core::{
    AlertConfig, AlertFinding, BloatCleanReport, BloatScan, ContainerInfo, HistoryStore,
    ListeningPort, ProjectInfo, RefreshOptions, RefreshPlan, RefreshReport, ResolvedRemote,
    clean_bloat, default_workspace_root, diagnose_bottleneck, evaluate_alerts, execute_refresh,
    inspect_process, plan_refresh, read_podman_logs, read_unit_journal_logs,
    reset_failed_user_unit, restart_user_unit, save_alert_config, scan_bloat,
    send_desktop_notification, stop_podman_container, terminate_process,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use super::history::HistoryTab;
use super::telemetry::ratio_percent;
use super::theme::palette;
use super::{
    App, DIAMOND_WAVE, Overlay, RightTab, SortMode, centered_fixed_rect, clamp_table_selection,
    compact_home_path, prioritized_ports, truncate, well_known_port_label,
};
use crate::ui::format_bytes;

#[derive(Debug, Clone)]
pub(super) enum DevOpsItem {
    Port(ListeningPort),
    Container(ContainerInfo),
    FailedUnit(String),
}

#[derive(Debug, Clone)]
pub(super) enum DevOpsAction {
    KillPortPid { pid: u32, label: String },
    StopContainer(String),
    RestartUnit(String),
    ResetFailedUnit(String),
}

pub(super) enum MaintWorkerMsg {
    BloatScanned {
        root: PathBuf,
        result: std::result::Result<BloatScan, String>,
    },
    BloatCleaned(std::result::Result<BloatCleanReport, String>),
    Refreshed(std::result::Result<RefreshReport, String>),
    LogsLoaded {
        title: String,
        subtitle: String,
        result: std::result::Result<Vec<String>, String>,
    },
    ServiceActionDone(std::result::Result<String, String>),
}

#[derive(Clone, Copy)]
enum PaletteTarget {
    Tab(RightTab),
    HistorySubTab(HistoryTab),
    HistoryWindowCycle,
    OpenBloatCurrent,
    OpenBloatWorkspace,
    OpenMaintenance,
    OpenDevOps,
    OpenAlerts,
    OpenFlightRecorder,
    OpenHelp,
    OpenWorkspaces,
    OpenAiKeys,
    OpenLocalhostCurrent,
    OpenDatabaseCurrent,
    AiSlash(&'static str),
    GitSyncProject(usize),
    RemoteSyncProject(usize),
    LocalhostProject(usize),
    DatabaseProject(usize),
    BloatScanProject(usize),
    SortRam,
    SortCpu,
    SortIo,
    ToggleProcessGroup,
    ToggleFilter,
    ForceRefresh,
}

pub(super) struct PaletteItem {
    category: &'static str,
    label: String,
    hint: &'static str,
    target: PaletteTarget,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_bloat_cleaner_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    scope_label: &str,
    scan: Option<&BloatScan>,
    selected: &HashSet<PathBuf>,
    state: &mut TableState,
    pending_confirm: bool,
    anim_frame: usize,
) {
    let w = area.width.saturating_sub(4).clamp(66, 102);
    let h = area.height.saturating_sub(4).clamp(16, 26);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let selected_bytes: u64 = scan.map_or(0, |rep| {
        rep.entries
            .iter()
            .filter(|e| selected.contains(&e.path))
            .fold(0u64, |acc, e| acc.saturating_add(e.size_bytes))
    });
    let mut title_spans = vec![
        Span::styled(
            format!(" ◆ BLOAT CLEANER · {} ", truncate(scope_label, 24)),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
    ];
    if let Some(rep) = scan {
        title_spans.push(Span::styled(
            format!(
                "{} dir(s) · {} reclaimable ",
                selected.len(),
                format_bytes(selected_bytes)
            ),
            Style::default()
                .fg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ));
        title_spans.push(Span::styled(
            format!("({} total)", format_bytes(rep.total_bytes)),
            Style::default().fg(palette().sage),
        ));
    }

    let footer_text = if pending_confirm {
        format!(
            " ▲ DELETE {} selected dir(s) ({})?  [y/Enter] confirm · [Esc/n] cancel ",
            selected.len(),
            format_bytes(selected_bytes)
        )
    } else {
        String::from(
            " [Space] toggle · [a] all · [c/Enter] clean · [w] all workspaces · [r] rescan · [Esc] close ",
        )
    };
    let footer_style = if pending_confirm {
        Style::default()
            .fg(palette().coral)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette().sage)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if pending_confirm {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(title_spans))
        .title_bottom(
            Line::from(Span::styled(footer_text, footer_style)).alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let Some(rep) = scan else {
        let wave = DIAMOND_WAVE[anim_frame % DIAMOND_WAVE.len()];
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(vec![
                    Span::styled(format!("  {wave} "), Style::default().fg(palette().butter)),
                    Span::styled(
                        "Scanning regenerable build artifacts (node_modules, target, build, .venv)...",
                        Style::default().fg(palette().sage),
                    ),
                ]),
            ]),
            inner,
        );
        return;
    };

    if rep.entries.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    format!(
                        "  ✓ No marker-verified build bloat found under {}.",
                        compact_home_path(&rep.root)
                    ),
                    Style::default().fg(palette().mint),
                )),
            ]),
            inner,
        );
        return;
    }

    let rows: Vec<Row<'_>> = rep
        .entries
        .iter()
        .map(|entry| {
            let checked = selected.contains(&entry.path);
            let box_cell = if checked {
                Cell::from(" [✓]").style(
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                )
            } else {
                Cell::from(" [ ]").style(Style::default().fg(palette().sage))
            };
            let rel = entry
                .path
                .strip_prefix(&rep.root)
                .ok()
                .map(|p| p.display().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| compact_home_path(&entry.path));
            Row::new(vec![
                box_cell,
                Cell::from(truncate(&entry.project, 18))
                    .style(Style::default().fg(palette().butter)),
                Cell::from(entry.kind.label()).style(Style::default().fg(palette().mint)),
                Cell::from(format!("{:>7}", entry.file_count))
                    .style(Style::default().fg(palette().sage)),
                Cell::from(format!("{:>10}", format_bytes(entry.size_bytes)))
                    .style(Style::default().fg(palette().amber)),
                Cell::from(truncate(&rel, 36)).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from(" SEL"),
        Cell::from("PROJECT"),
        Cell::from("KIND"),
        Cell::from("  FILES"),
        Cell::from("      SIZE"),
        Cell::from("PATH"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(5),
            Constraint::Length(19),
            Constraint::Length(14),
            Constraint::Length(8),
            Constraint::Length(11),
            Constraint::Min(18),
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
    frame.render_stateful_widget(table, inner, state);
}

pub(super) fn draw_maintenance_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    options: RefreshOptions,
    plan: &RefreshPlan,
    selected_row: usize,
    pending_confirm: bool,
) {
    let w = area.width.saturating_sub(6).clamp(62, 86);
    let h = area.height.saturating_sub(6).clamp(16, 23);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let footer_text = if pending_confirm {
        " ▲ Run planned actions now?  [y/Enter] execute · [Esc/n] cancel "
    } else {
        " [↑↓] choose · [Space] toggle · [r/Enter] preview & run · [Esc] close "
    };
    let footer_style = if pending_confirm {
        Style::default()
            .fg(palette().coral)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette().sage)
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if pending_confirm {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(Span::styled(
            " ◆ WORKSTATION MAINTENANCE & REFRESH ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(
            Line::from(Span::styled(footer_text, footer_style)).alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let toggle_line = |idx: usize, checked: bool, label: &str, meta: String| {
        let mark = if checked { "[✓]" } else { "[ ]" };
        let marker = if idx == selected_row { "▸ " } else { "  " };
        let bg = if idx == selected_row {
            palette().forest
        } else {
            palette().canvas
        };
        Line::from(vec![
            Span::styled(
                format!("{marker}{mark} {label:<30} "),
                Style::default()
                    .fg(if idx == selected_row {
                        palette().butter
                    } else {
                        palette().sage
                    })
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(meta, Style::default().fg(palette().mint).bg(bg)),
        ])
    };

    let mem_pct = ratio_percent(
        plan.memory_before.used_bytes,
        plan.memory_before.total_bytes,
    );
    let mut lines = vec![
        Line::from(vec![
            Span::styled("  RAM Usage: ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{} / {} ({mem_pct:.0}%)",
                    format_bytes(plan.memory_before.used_bytes),
                    format_bytes(plan.memory_before.total_bytes)
                ),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" · cache {}", format_bytes(plan.memory_before.cached_bytes)),
                Style::default().fg(palette().sage),
            ),
        ]),
        Line::raw(""),
        toggle_line(
            0,
            options.clean_thumbnails,
            "Clean thumbnail cache",
            format!(
                "{} file(s), {}",
                plan.thumbnail_file_count,
                format_bytes(plan.thumbnail_cache_bytes)
            ),
        ),
        toggle_line(
            1,
            options.reload_systemd_user,
            "Reload systemd --user daemon",
            format!("{} failed unit(s)", plan.failed_user_units.len()),
        ),
        toggle_line(
            2,
            options.drop_ram_caches,
            "Drop kernel RAM caches",
            String::from(if options.drop_ram_caches {
                "requires sudo/pkexec"
            } else {
                "optional (privileged)"
            }),
        ),
        Line::raw(""),
        Line::from(Span::styled(
            "  Planned Impact Preview:",
            Style::default()
                .fg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )),
    ];
    for act in &plan.actions {
        let tag = if act.requires_elevation {
            "[root] "
        } else {
            "· "
        };
        lines.push(Line::from(vec![
            Span::styled(
                format!("    {tag}"),
                Style::default().fg(if act.requires_elevation {
                    palette().coral
                } else {
                    palette().mint
                }),
            ),
            Span::styled(act.summary.clone(), Style::default().fg(palette().sage)),
        ]));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub(super) fn draw_dev_ops_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    items: &[DevOpsItem],
    state: &mut TableState,
    pending_confirm: Option<&DevOpsAction>,
) {
    let w = area.width.saturating_sub(4).clamp(68, 104);
    let h = area.height.saturating_sub(4).clamp(16, 26);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let footer_text = match pending_confirm {
        Some(DevOpsAction::KillPortPid { pid, label }) => {
            format!(" ▲ Send SIGTERM to {label} (PID {pid})?  [y/Enter] confirm · [Esc/n] cancel ")
        }
        Some(DevOpsAction::StopContainer(name)) => {
            format!(" ▲ Stop Podman container `{name}`?  [y/Enter] confirm · [Esc/n] cancel ")
        }
        Some(DevOpsAction::RestartUnit(unit)) => {
            format!(" ▲ Restart user unit `{unit}`?  [y/Enter] confirm · [Esc/n] cancel ")
        }
        Some(DevOpsAction::ResetFailedUnit(unit)) => {
            format!(" ▲ Reset failed state for `{unit}`?  [y/Enter] confirm · [Esc/n] cancel ")
        }
        None => String::from(
            " [Enter/l] logs/inspect · [x] kill/stop/reset · [R] restart unit · [r] refresh · [Esc] close ",
        ),
    };
    let footer_style = if pending_confirm.is_some() {
        Style::default()
            .fg(palette().coral)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(palette().sage)
    };

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if pending_confirm.is_some() {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(vec![
            Span::styled(
                " ◆ DEV SERVICES · UNITS · CONTAINERS · PORTS ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} items ", items.len()),
                Style::default().fg(palette().sage),
            ),
        ]))
        .title_bottom(
            Line::from(Span::styled(footer_text, footer_style)).alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  ✓ No failed user units, running containers, or listening TCP ports detected.",
                    Style::default().fg(palette().mint),
                )),
            ]),
            inner,
        );
        return;
    }

    let rows: Vec<Row<'_>> = items
        .iter()
        .map(|item| match item {
            DevOpsItem::FailedUnit(unit) => Row::new(vec![
                Cell::from(" UNIT FAIL").style(
                    Style::default()
                        .fg(palette().coral)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(truncate(unit, 26)).style(Style::default().fg(palette().butter)),
                Cell::from("systemd --user").style(Style::default().fg(palette().amber)),
                Cell::from("Enter logs · R restart · x reset")
                    .style(Style::default().fg(palette().sage)),
            ]),
            DevOpsItem::Container(c) => Row::new(vec![
                Cell::from(if c.is_toolbox { " TOOLBOX" } else { " PODMAN" }).style(
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(truncate(&c.name, 26)).style(Style::default().fg(palette().butter)),
                Cell::from(truncate(&c.status, 18)).style(Style::default().fg(palette().sage)),
                Cell::from(format!("{} · Enter logs · x stop", truncate(&c.image, 22)))
                    .style(Style::default().fg(palette().sage)),
            ]),
            DevOpsItem::Port(p) => {
                let owner = p
                    .process
                    .as_deref()
                    .unwrap_or_else(|| well_known_port_label(p.port));
                let pid_str = p
                    .pid
                    .map_or_else(|| String::from("—"), |pid| format!("PID {pid}"));
                Row::new(vec![
                    Cell::from(format!(" PORT :{}", p.port)).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Cell::from(truncate(owner, 26)).style(Style::default().fg(palette().mint)),
                    Cell::from(format!("{} ({pid_str})", truncate(&p.address, 10)))
                        .style(Style::default().fg(palette().sage)),
                    Cell::from("Enter inspect · x kill owner")
                        .style(Style::default().fg(palette().sage)),
                ])
            }
        })
        .collect();

    let header = Row::new(vec![
        Cell::from(" KIND"),
        Cell::from("NAME / OWNER"),
        Cell::from("STATUS / BIND"),
        Cell::from("ACTIONS / IMAGE"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(13),
            Constraint::Length(27),
            Constraint::Length(20),
            Constraint::Min(24),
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
    frame.render_stateful_widget(table, inner, state);
}

pub(super) fn draw_alerts_config_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    config: &AlertConfig,
    active: &[AlertFinding],
    selected_row: usize,
    dirty: bool,
) {
    let w = area.width.saturating_sub(6).clamp(64, 90);
    let h = area.height.saturating_sub(4).clamp(18, 26);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let dirty_note = if dirty { " · UNSAVED" } else { "" };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if active.is_empty() {
            palette().butter
        } else {
            palette().coral
        }))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(vec![
            Span::styled(
                format!(" ◆ THRESHOLD ALERTS{dirty_note} "),
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {} active ", active.len()),
                Style::default().fg(if active.is_empty() {
                    palette().mint
                } else {
                    palette().coral
                }),
            ),
        ]))
        .title_bottom(
            Line::from(Span::styled(
                " [↑↓] row · [←→/+/-] adjust · [s/Enter] save · [R] defaults · [Esc] close ",
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let mut lines = vec![Line::from(Span::styled(
        "  ACTIVE FINDINGS & TOP OFFENDERS",
        Style::default()
            .fg(palette().amber)
            .add_modifier(Modifier::BOLD),
    ))];
    if active.is_empty() {
        lines.push(Line::from(Span::styled(
            "  ✓ All monitored metrics are below configured thresholds.",
            Style::default().fg(palette().mint),
        )));
    } else {
        for f in active.iter().take(4) {
            let off = f
                .offender
                .as_deref()
                .map(|o| format!(" · top: {o}"))
                .unwrap_or_default();
            lines.push(Line::from(vec![
                Span::styled(
                    format!("  ▲ {}: ", f.label),
                    Style::default()
                        .fg(palette().coral)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!("{}{off}", f.detail),
                    Style::default().fg(palette().butter),
                ),
            ]));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "  THRESHOLDS & NOTIFICATIONS",
        Style::default()
            .fg(palette().amber)
            .add_modifier(Modifier::BOLD),
    )));

    let rows = [
        ("CPU Usage Alert", format!("{:.0}%", config.cpu_percent)),
        ("RAM Usage Alert", format!("{:.0}%", config.ram_percent)),
        ("CPU Temp Alert", format!("{:.0} C", config.cpu_temp_c)),
        ("Swap Usage Alert", format!("{:.0}%", config.swap_percent)),
        ("Disk Usage Alert", format!("{:.0}%", config.disk_percent)),
        ("GPU Temp Alert", format!("{:.0} C", config.gpu_temp_c)),
        (
            "Desktop Notifications (notify-send)",
            if config.desktop_notify {
                String::from("ON (2m cooldown)")
            } else {
                String::from("OFF")
            },
        ),
    ];
    for (idx, (label, val)) in rows.iter().enumerate() {
        let is_sel = idx == selected_row;
        let bg = if is_sel {
            palette().forest
        } else {
            palette().canvas
        };
        let marker = if is_sel { "▸ " } else { "  " };
        lines.push(Line::from(vec![
            Span::styled(
                format!("{marker}{label:<36} "),
                Style::default()
                    .fg(if is_sel {
                        palette().butter
                    } else {
                        palette().sage
                    })
                    .bg(bg)
                    .add_modifier(if is_sel {
                        Modifier::BOLD
                    } else {
                        Modifier::empty()
                    }),
            ),
            Span::styled(
                format!(" {val} "),
                Style::default()
                    .fg(palette().mint)
                    .bg(bg)
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

pub(super) fn build_filtered_palette_items(
    projects: &[ProjectInfo],
    remotes: &HashMap<PathBuf, ResolvedRemote>,
    has_selected_project: bool,
    query: &str,
) -> Vec<PaletteItem> {
    let mut items = vec![
        PaletteItem {
            category: "TAB",
            label: String::from("Processes view"),
            hint: "1 / p",
            target: PaletteTarget::Tab(RightTab::Processes),
        },
        PaletteItem {
            category: "TAB",
            label: String::from("GPU telemetry view"),
            hint: "2 / v",
            target: PaletteTarget::Tab(RightTab::Gpu),
        },
        PaletteItem {
            category: "TAB",
            label: String::from("Dev Projects & sync view"),
            hint: "3 / e",
            target: PaletteTarget::Tab(RightTab::Projects),
        },
        PaletteItem {
            category: "TAB",
            label: String::from("Gemini AI Chat view"),
            hint: "4 / a",
            target: PaletteTarget::Tab(RightTab::AiChat),
        },
        PaletteItem {
            category: "TAB",
            label: String::from("History & Sync Log view"),
            hint: "5 / h",
            target: PaletteTarget::Tab(RightTab::History),
        },
        PaletteItem {
            category: "HISTORY",
            label: String::from("History: Vitals Sparklines"),
            hint: "←/→",
            target: PaletteTarget::HistorySubTab(HistoryTab::Vitals),
        },
        PaletteItem {
            category: "HISTORY",
            label: String::from("History: Remote & Git Sync Log"),
            hint: "←/→",
            target: PaletteTarget::HistorySubTab(HistoryTab::SyncLog),
        },
        PaletteItem {
            category: "HISTORY",
            label: String::from("Cycle History Window (24h / 7d / 30d)"),
            hint: "w",
            target: PaletteTarget::HistoryWindowCycle,
        },
        PaletteItem {
            category: "OPS",
            label: String::from("Bloat Cleaner: All Workspace Folders"),
            hint: "B",
            target: PaletteTarget::OpenBloatWorkspace,
        },
        PaletteItem {
            category: "OPS",
            label: String::from("Workstation Maintenance & Cache Refresh"),
            hint: "M",
            target: PaletteTarget::OpenMaintenance,
        },
        PaletteItem {
            category: "OPS",
            label: String::from("Dev Services: Ports, Containers & Failed Units"),
            hint: "o",
            target: PaletteTarget::OpenDevOps,
        },
        PaletteItem {
            category: "OPS",
            label: String::from("Threshold Alerts & Top Offenders"),
            hint: "!",
            target: PaletteTarget::OpenAlerts,
        },
        PaletteItem {
            category: "OPS",
            label: String::from("Flight Recorder: Hitch & Bottleneck Replay"),
            hint: "F",
            target: PaletteTarget::OpenFlightRecorder,
        },
        PaletteItem {
            category: "PROJECT",
            label: String::from("Manage Watched Project Folders"),
            hint: "f",
            target: PaletteTarget::OpenWorkspaces,
        },
        PaletteItem {
            category: "AI",
            label: String::from(
                "Settings: Set Up AI API Keys (Gemini / ChatGPT / Claude / DeepSeek)",
            ),
            hint: "Esc",
            target: PaletteTarget::OpenAiKeys,
        },
        PaletteItem {
            category: "AI",
            label: String::from("AI: Analyze Live System Diagnostics (/diag)"),
            hint: "/diag",
            target: PaletteTarget::AiSlash("/diag"),
        },
        PaletteItem {
            category: "AI",
            label: String::from("AI: Start Fresh Conversation (/new)"),
            hint: "/new",
            target: PaletteTarget::AiSlash("/new"),
        },
        PaletteItem {
            category: "AI",
            label: String::from("AI: Choose Gemini Model (/model)"),
            hint: "/model",
            target: PaletteTarget::AiSlash("/model"),
        },
        PaletteItem {
            category: "AI",
            label: String::from("AI: Set Reasoning Effort (/effort)"),
            hint: "/effort",
            target: PaletteTarget::AiSlash("/effort"),
        },
        PaletteItem {
            category: "AI",
            label: String::from("AI: Browse Past Chat Threads (/history)"),
            hint: "/history",
            target: PaletteTarget::AiSlash("/history"),
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Sort Processes by RAM"),
            hint: "m",
            target: PaletteTarget::SortRam,
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Sort Processes by CPU"),
            hint: "c",
            target: PaletteTarget::SortCpu,
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Sort Processes by Disk I/O"),
            hint: "i",
            target: PaletteTarget::SortIo,
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Toggle Project / App Process Grouping"),
            hint: "t",
            target: PaletteTarget::ToggleProcessGroup,
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Filter Active List"),
            hint: "/",
            target: PaletteTarget::ToggleFilter,
        },
        PaletteItem {
            category: "VIEW",
            label: String::from("Refresh Live Telemetry"),
            hint: "r",
            target: PaletteTarget::ForceRefresh,
        },
        PaletteItem {
            category: "HELP",
            label: String::from("Commands & Shortcuts Reference"),
            hint: "? / F1",
            target: PaletteTarget::OpenHelp,
        },
    ];

    if has_selected_project {
        items.insert(
            8,
            PaletteItem {
                category: "LOCAL",
                label: String::from("Localhost Runner: Selected Project"),
                hint: "l",
                target: PaletteTarget::OpenLocalhostCurrent,
            },
        );
        items.insert(
            9,
            PaletteItem {
                category: "DB",
                label: String::from("Database Config: Selected Project"),
                hint: "d",
                target: PaletteTarget::OpenDatabaseCurrent,
            },
        );
        items.insert(
            10,
            PaletteItem {
                category: "OPS",
                label: String::from("Bloat Cleaner: Selected Project"),
                hint: "b",
                target: PaletteTarget::OpenBloatCurrent,
            },
        );
    }

    for (idx, proj) in projects.iter().enumerate() {
        items.push(PaletteItem {
            category: "LOCAL",
            label: format!("Localhost: {}", proj.name),
            hint: "l",
            target: PaletteTarget::LocalhostProject(idx),
        });
        items.push(PaletteItem {
            category: "DB",
            label: format!("Database Config: {}", proj.name),
            hint: "d",
            target: PaletteTarget::DatabaseProject(idx),
        });
        if proj.git_branch.is_some() {
            items.push(PaletteItem {
                category: "GIT",
                label: format!("Git Sync: {}", proj.name),
                hint: "g",
                target: PaletteTarget::GitSyncProject(idx),
            });
        }
        if remotes.contains_key(&proj.path) {
            items.push(PaletteItem {
                category: "REMOTE",
                label: format!("Remote Sync: {}", proj.name),
                hint: "s",
                target: PaletteTarget::RemoteSyncProject(idx),
            });
        }
        items.push(PaletteItem {
            category: "BLOAT",
            label: format!("Scan Bloat: {}", proj.name),
            hint: "b",
            target: PaletteTarget::BloatScanProject(idx),
        });
    }

    let q = query.trim().to_ascii_lowercase();
    if q.is_empty() {
        return items;
    }
    items
        .into_iter()
        .filter(|item| {
            let hay =
                format!("{} {} {}", item.category, item.label, item.hint).to_ascii_lowercase();
            q.split_whitespace().all(|tok| hay.contains(tok))
        })
        .collect()
}

pub(super) fn draw_command_palette_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    query: &str,
    items: &[PaletteItem],
    state: &mut TableState,
) {
    let w = area.width.saturating_sub(6).clamp(62, 88);
    let h = area.height.saturating_sub(6).clamp(16, 24);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(Line::from(Span::styled(
            " ◆ COMMAND PALETTE ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )))
        .title_bottom(
            Line::from(Span::styled(
                format!(
                    " {} matches · [↑↓] select · [Enter] run · [Esc] close ",
                    items.len()
                ),
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(4)])
        .split(inner);

    let input_line = Line::from(vec![
        Span::styled(
            " > ",
            Style::default()
                .fg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{query}█"),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    frame.render_widget(
        Paragraph::new(vec![input_line]).block(
            Block::default()
                .borders(Borders::BOTTOM)
                .border_style(Style::default().fg(palette().border)),
        ),
        chunks[0],
    );

    if items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No matching commands.",
                    Style::default().fg(palette().sage),
                )),
            ]),
            chunks[1],
        );
        return;
    }

    let rows: Vec<Row<'_>> = items
        .iter()
        .map(|item| {
            Row::new(vec![
                Cell::from(format!(" {:<8}", item.category)).style(
                    Style::default()
                        .fg(palette().amber)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(item.label.as_str()).style(Style::default().fg(palette().butter)),
                Cell::from(format!("{:>10}", item.hint)).style(Style::default().fg(palette().mint)),
            ])
        })
        .collect();

    let table = Table::new(
        rows,
        [
            Constraint::Length(10),
            Constraint::Min(30),
            Constraint::Length(12),
        ],
    )
    .row_highlight_style(
        Style::default()
            .bg(palette().forest)
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )
    .highlight_symbol("▸");
    frame.render_stateful_widget(table, chunks[1], state);
}

impl App {
    pub(super) fn refresh_alerts(&mut self, notify: bool) {
        self.bottleneck = diagnose_bottleneck(&self.status, &self.gpus);
        self.active_alerts = evaluate_alerts(&self.status, &self.gpus, &self.alert_config);
        if !notify || !self.alert_config.desktop_notify || self.active_alerts.is_empty() {
            return;
        }
        let now = Instant::now();
        let cooldown = Duration::from_secs(120);
        for finding in &self.active_alerts {
            let due = self
                .last_notified_alerts
                .get(finding.kind)
                .is_none_or(|prev| now.duration_since(*prev) >= cooldown);
            if due {
                self.last_notified_alerts.insert(finding.kind, now);
                let body = match &finding.offender {
                    Some(off) => format!("{} (top: {off})", finding.detail),
                    None => finding.detail.clone(),
                };
                send_desktop_notification(&format!("Cremlyn Alert: {}", finding.label), &body);
            }
        }
    }

    pub(super) fn open_bloat_cleaner(&mut self, scope_label: String, root: PathBuf) {
        if self.maint_rx.is_some() {
            self.set_toast("◇ Another maintenance task is running...", false);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.maint_rx = Some(rx);
        self.overlay = Overlay::BloatCleaner {
            scope_label,
            root: root.clone(),
            scan: None,
            selected: HashSet::new(),
            state: TableState::default(),
            pending_confirm: false,
        };
        thread::spawn(move || {
            let res = scan_bloat(&root, 0).map_err(|e| e.to_string());
            let _ = tx.send(MaintWorkerMsg::BloatScanned { root, result: res });
        });
    }

    fn clean_selected_bloat(&mut self, scan: BloatScan, selected: HashSet<PathBuf>) {
        let narrowed = scan.filter_paths(&selected);
        if narrowed.entries.is_empty() {
            self.set_toast("▲ Select at least one artifact directory first", true);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.maint_rx = Some(rx);
        self.overlay = Overlay::None;
        self.set_toast(
            format!(
                "◇ Removing {} artifact dir(s) ({})...",
                narrowed.entries.len(),
                format_bytes(narrowed.total_bytes)
            ),
            false,
        );
        thread::spawn(move || {
            let res = clean_bloat(&narrowed).map_err(|e| e.to_string());
            let _ = tx.send(MaintWorkerMsg::BloatCleaned(res));
        });
    }

    pub(super) fn open_maintenance_overlay(&mut self) {
        let options = RefreshOptions::default();
        let plan = plan_refresh(options);
        self.overlay = Overlay::Maintenance {
            options,
            plan,
            selected_row: 0,
            pending_confirm: false,
        };
    }

    fn run_maintenance_refresh(&mut self, plan: RefreshPlan) {
        if self.maint_rx.is_some() {
            self.set_toast("◇ Maintenance task already running...", false);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.maint_rx = Some(rx);
        self.overlay = Overlay::None;
        self.set_toast("◇ Running workstation refresh...", false);
        thread::spawn(move || {
            let res = execute_refresh(&plan).map_err(|e| e.to_string());
            let _ = tx.send(MaintWorkerMsg::Refreshed(res));
        });
    }

    fn build_dev_ops_items(&self) -> Vec<DevOpsItem> {
        let mut items = Vec::new();
        for unit in &self.status.failed_user_units {
            items.push(DevOpsItem::FailedUnit(unit.clone()));
        }
        for container in &self.status.containers {
            items.push(DevOpsItem::Container(container.clone()));
        }
        for port in prioritized_ports(&self.status.listening_ports) {
            items.push(DevOpsItem::Port(port.clone()));
        }
        items
    }

    pub(super) fn open_dev_ops_overlay(&mut self) {
        let items = self.build_dev_ops_items();
        let mut state = TableState::default();
        if !items.is_empty() {
            state.select(Some(0));
        }
        self.overlay = Overlay::DevOps {
            items,
            state,
            pending_confirm: None,
        };
    }

    fn load_dev_ops_logs(&mut self, item: &DevOpsItem) {
        if self.maint_rx.is_some() {
            self.set_toast("◇ Loading another log stream...", false);
            return;
        }
        let (title, subtitle, unit_or_box, is_unit) = match item {
            DevOpsItem::FailedUnit(unit) => (
                format!("UNIT LOG · {unit}"),
                String::from("journalctl --user -n 80"),
                unit.clone(),
                true,
            ),
            DevOpsItem::Container(c) => (
                format!("CONTAINER LOG · {}", c.name),
                c.image.clone(),
                c.name.clone(),
                false,
            ),
            DevOpsItem::Port(p) => {
                if let Some(pid) = p.pid
                    && let Some(detail) = inspect_process(pid)
                {
                    self.overlay = Overlay::Inspect(detail);
                } else {
                    self.set_toast(
                        format!("▲ No inspectable user PID for port :{}", p.port),
                        true,
                    );
                }
                return;
            }
        };

        let (tx, rx) = mpsc::channel();
        self.maint_rx = Some(rx);
        self.set_toast(format!("◇ Reading logs for {unit_or_box}..."), false);
        thread::spawn(move || {
            let result = if is_unit {
                read_unit_journal_logs(&unit_or_box, 80).map_err(|e| e.to_string())
            } else {
                read_podman_logs(&unit_or_box, 80).map_err(|e| e.to_string())
            };
            let _ = tx.send(MaintWorkerMsg::LogsLoaded {
                title,
                subtitle,
                result,
            });
        });
    }

    fn run_dev_ops_action(&mut self, action: DevOpsAction) {
        if self.maint_rx.is_some() {
            self.set_toast("◇ Another service action is in flight...", false);
            return;
        }
        let (tx, rx) = mpsc::channel();
        self.maint_rx = Some(rx);
        match &action {
            DevOpsAction::KillPortPid { pid, label } => {
                self.set_toast(format!("◇ Stopping {label} (PID {pid})..."), false);
            }
            DevOpsAction::StopContainer(name) => {
                self.set_toast(format!("◇ Stopping container {name}..."), false);
            }
            DevOpsAction::RestartUnit(unit) => {
                self.set_toast(format!("◇ Restarting {unit}..."), false);
            }
            DevOpsAction::ResetFailedUnit(unit) => {
                self.set_toast(format!("◇ Resetting failed state for {unit}..."), false);
            }
        }
        thread::spawn(move || {
            let res = match action {
                DevOpsAction::KillPortPid { pid, label } => terminate_process(pid)
                    .map(|()| format!("Sent SIGTERM to {label} (PID {pid})"))
                    .map_err(|e| e.to_string()),
                DevOpsAction::StopContainer(name) => {
                    stop_podman_container(&name).map_err(|e| e.to_string())
                }
                DevOpsAction::RestartUnit(unit) => {
                    restart_user_unit(&unit).map_err(|e| e.to_string())
                }
                DevOpsAction::ResetFailedUnit(unit) => {
                    reset_failed_user_unit(&unit).map_err(|e| e.to_string())
                }
            };
            let _ = tx.send(MaintWorkerMsg::ServiceActionDone(res));
        });
    }

    pub(super) fn open_alerts_overlay(&mut self) {
        self.overlay = Overlay::AlertsConfig {
            config: self.alert_config.clone(),
            selected_row: 0,
            dirty: false,
        };
    }

    pub(super) fn open_command_palette(&mut self) {
        let mut state = TableState::default();
        if !self.filtered_palette_items("").is_empty() {
            state.select(Some(0));
        }
        self.overlay = Overlay::CommandPalette {
            query: String::new(),
            state,
        };
    }

    fn filtered_palette_items(&self, query: &str) -> Vec<PaletteItem> {
        build_filtered_palette_items(
            &self.projects,
            &self.project_remotes,
            self.selected_project().is_some(),
            query,
        )
    }

    fn execute_palette_item(
        &mut self,
        item: &PaletteItem,
        store: Option<&HistoryStore>,
        request_refresh: &mut bool,
    ) {
        self.overlay = Overlay::None;
        match item.target {
            PaletteTarget::Tab(tab) => self.switch_right_tab(tab, store),
            PaletteTarget::HistorySubTab(sub) => {
                self.history_tab = sub;
                self.switch_right_tab(RightTab::History, store);
            }
            PaletteTarget::HistoryWindowCycle => {
                self.history_window = self.history_window.next();
                self.switch_right_tab(RightTab::History, store);
            }
            PaletteTarget::OpenBloatCurrent => {
                if let Some(proj) = self.selected_project() {
                    self.open_bloat_cleaner(proj.name, proj.path);
                } else {
                    let root = self
                        .workspace_roots
                        .first()
                        .cloned()
                        .unwrap_or_else(default_workspace_root);
                    self.open_bloat_cleaner(compact_home_path(&root), root);
                }
            }
            PaletteTarget::OpenLocalhostCurrent => {
                if let Some(proj) = self.selected_project() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.open_localhost_overlay(&proj);
                } else {
                    self.set_toast("▲ Select a project in tab [3] first", true);
                }
            }
            PaletteTarget::OpenDatabaseCurrent => {
                if let Some(proj) = self.selected_project() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.open_database_config_overlay(&proj);
                } else {
                    self.set_toast("▲ Select a project in tab [3] first", true);
                }
            }
            PaletteTarget::OpenBloatWorkspace => {
                let root = self
                    .workspace_roots
                    .first()
                    .cloned()
                    .unwrap_or_else(default_workspace_root);
                self.open_bloat_cleaner(compact_home_path(&root), root);
            }
            PaletteTarget::OpenMaintenance => self.open_maintenance_overlay(),
            PaletteTarget::OpenDevOps => self.open_dev_ops_overlay(),
            PaletteTarget::OpenAlerts => self.open_alerts_overlay(),
            PaletteTarget::OpenFlightRecorder => self.open_flight_recorder(),
            PaletteTarget::OpenHelp => self.overlay = Overlay::Help { scroll: 0 },
            PaletteTarget::OpenWorkspaces => self.open_workspace_picker(),
            PaletteTarget::OpenAiKeys => self.open_ai_keys_overlay(false),
            PaletteTarget::AiSlash(cmd) => {
                self.switch_right_tab(RightTab::AiChat, store);
                self.chat_input = cmd.to_string();
                self.chat_cursor = self.chat_input.chars().count();
                self.submit_chat_input(store);
            }
            PaletteTarget::GitSyncProject(idx) => {
                if let Some(proj) = self.projects.get(idx).cloned() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.trigger_git_sync(&proj);
                }
            }
            PaletteTarget::RemoteSyncProject(idx) => {
                if let Some(proj) = self.projects.get(idx).cloned() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.trigger_project_sync(&proj);
                }
            }
            PaletteTarget::LocalhostProject(idx) => {
                if let Some(proj) = self.projects.get(idx).cloned() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.open_localhost_overlay(&proj);
                }
            }
            PaletteTarget::DatabaseProject(idx) => {
                if let Some(proj) = self.projects.get(idx).cloned() {
                    self.switch_right_tab(RightTab::Projects, store);
                    self.open_database_config_overlay(&proj);
                }
            }
            PaletteTarget::BloatScanProject(idx) => {
                if let Some(proj) = self.projects.get(idx).cloned() {
                    self.open_bloat_cleaner(proj.name, proj.path);
                }
            }
            PaletteTarget::SortRam => {
                self.sort_mode = SortMode::Memory;
                self.switch_right_tab(RightTab::Processes, store);
            }
            PaletteTarget::SortCpu => {
                self.sort_mode = SortMode::Cpu;
                self.switch_right_tab(RightTab::Processes, store);
            }
            PaletteTarget::SortIo => {
                self.sort_mode = SortMode::Io;
                self.switch_right_tab(RightTab::Processes, store);
            }
            PaletteTarget::ToggleProcessGroup => {
                self.group_processes = !self.group_processes;
                self.clamp_selection();
                self.switch_right_tab(RightTab::Processes, store);
            }
            PaletteTarget::ToggleFilter => {
                self.filter_active = true;
            }
            PaletteTarget::ForceRefresh => {
                *request_refresh = true;
                self.set_toast("◇ Refreshing live host metrics...", false);
            }
        }
    }

    pub(super) fn poll_maint_worker(&mut self) -> bool {
        let Some(ref rx) = self.maint_rx else {
            return false;
        };
        let Ok(msg) = rx.try_recv() else {
            return false;
        };
        self.maint_rx = None;
        match msg {
            MaintWorkerMsg::BloatScanned { root, result } => {
                if let Overlay::BloatCleaner {
                    root: overlay_root,
                    scan,
                    selected,
                    state,
                    pending_confirm,
                    ..
                } = &mut self.overlay
                    && *overlay_root == root
                {
                    match result {
                        Ok(report) => {
                            *selected = report.entries.iter().map(|e| e.path.clone()).collect();
                            if report.entries.is_empty() {
                                state.select(None);
                            } else {
                                state.select(Some(0));
                            }
                            *pending_confirm = false;
                            *scan = Some(report);
                        }
                        Err(err) => {
                            self.overlay = Overlay::None;
                            self.set_toast(format!("▲ Bloat scan failed: {err}"), true);
                        }
                    }
                }
            }
            MaintWorkerMsg::BloatCleaned(result) => match result {
                Ok(report) => {
                    self.start_project_refresh(true);
                    if report.errors.is_empty() {
                        self.set_toast(
                            format!(
                                "✓ Removed {} artifact dir(s) · freed {}",
                                report.removed_dirs,
                                format_bytes(report.freed_bytes)
                            ),
                            false,
                        );
                    } else {
                        self.set_toast(
                            format!(
                                "▲ Freed {}, {} warning(s): {}",
                                format_bytes(report.freed_bytes),
                                report.errors.len(),
                                report.errors[0]
                            ),
                            true,
                        );
                    }
                }
                Err(err) => self.set_toast(format!("▲ Bloat cleanup failed: {err}"), true),
            },
            MaintWorkerMsg::Refreshed(result) => match result {
                Ok(rep) => {
                    let mut parts = Vec::new();
                    if rep.thumbnails_removed_files > 0 {
                        parts.push(format!(
                            "cleaned {} thumbnails ({})",
                            rep.thumbnails_removed_files,
                            format_bytes(rep.thumbnails_freed_bytes)
                        ));
                    }
                    if rep.systemd_user_reloaded {
                        parts.push(String::from("reloaded systemd --user"));
                    }
                    if rep.ram_caches_dropped {
                        parts.push(String::from("dropped kernel caches"));
                    }
                    let summary = if parts.is_empty() {
                        String::from("Workstation already clean")
                    } else {
                        parts.join(" · ")
                    };
                    self.set_toast(format!("✓ {summary}"), !rep.warnings.is_empty());
                }
                Err(err) => self.set_toast(format!("▲ Refresh failed: {err}"), true),
            },
            MaintWorkerMsg::LogsLoaded {
                title,
                subtitle,
                result,
            } => match result {
                Ok(lines) => {
                    let return_to = Box::new(self.overlay.clone());
                    self.overlay = Overlay::LogView {
                        title,
                        subtitle,
                        lines,
                        scroll: 0,
                        return_to,
                    };
                    self.toast = None;
                }
                Err(err) => self.set_toast(format!("▲ {err}"), true),
            },
            MaintWorkerMsg::ServiceActionDone(result) => match result {
                Ok(msg) => {
                    self.set_toast(format!("✓ {msg}"), false);
                    if matches!(self.overlay, Overlay::DevOps { .. }) {
                        self.open_dev_ops_overlay();
                    }
                }
                Err(err) => self.set_toast(format!("▲ {err}"), true),
            },
        }
        true
    }
}

pub(super) fn handle_overlay_key(
    app: &mut App,
    code: KeyCode,
    store: Option<&HistoryStore>,
    request_refresh: &mut bool,
) -> bool {
    let has_selected_project = app.selected_project().is_some();
    match &mut app.overlay {
        Overlay::BloatCleaner {
            root,
            scan,
            selected,
            state,
            pending_confirm,
            scope_label,
        } => {
            if *pending_confirm {
                match code {
                    KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                        if let Some(scan_rep) = scan.clone() {
                            let picked = selected.clone();
                            app.clean_selected_bloat(scan_rep, picked);
                        } else {
                            *pending_confirm = false;
                        }
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        *pending_confirm = false;
                    }
                    _ => {}
                }
                return true;
            }
            let len = scan.as_ref().map_or(0, |s| s.entries.len());
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Char('w') => {
                    let next_root = app
                        .workspace_roots
                        .first()
                        .cloned()
                        .unwrap_or_else(default_workspace_root);
                    if *root != next_root {
                        app.open_bloat_cleaner(compact_home_path(&next_root), next_root);
                    }
                }
                KeyCode::Char('r') => {
                    let (lbl, r) = (scope_label.clone(), root.clone());
                    app.open_bloat_cleaner(lbl, r);
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Char(' ') => {
                    if let Some(rep) = scan.as_ref()
                        && let Some(idx) = state.selected()
                        && let Some(entry) = rep.entries.get(idx)
                        && !selected.remove(&entry.path)
                    {
                        selected.insert(entry.path.clone());
                    }
                }
                KeyCode::Char('a') => {
                    if let Some(rep) = scan.as_ref() {
                        if selected.len() == rep.entries.len() {
                            selected.clear();
                        } else {
                            *selected = rep.entries.iter().map(|e| e.path.clone()).collect();
                        }
                    }
                }
                KeyCode::Char('c') | KeyCode::Enter if len > 0 => {
                    if selected.is_empty() {
                        app.set_toast("▲ Select at least one artifact directory ([Space])", true);
                    } else {
                        *pending_confirm = true;
                    }
                }
                _ => {}
            }
        }
        Overlay::Maintenance {
            options,
            plan,
            selected_row,
            pending_confirm,
        } => {
            if *pending_confirm {
                match code {
                    KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                        let exec_plan = plan.clone();
                        app.run_maintenance_refresh(exec_plan);
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        *pending_confirm = false;
                    }
                    _ => {}
                }
                return true;
            }
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *selected_row = (*selected_row + 1).min(2);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *selected_row = selected_row.saturating_sub(1);
                }
                KeyCode::Char(' ') => {
                    match *selected_row {
                        0 => options.clean_thumbnails = !options.clean_thumbnails,
                        1 => options.reload_systemd_user = !options.reload_systemd_user,
                        _ => options.drop_ram_caches = !options.drop_ram_caches,
                    }
                    *plan = plan_refresh(*options);
                }
                KeyCode::Char('r') | KeyCode::Enter => {
                    *pending_confirm = true;
                }
                _ => {}
            }
        }
        Overlay::DevOps {
            items,
            state,
            pending_confirm,
        } => {
            if let Some(act) = pending_confirm.clone() {
                match code {
                    KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                        *pending_confirm = None;
                        app.run_dev_ops_action(act);
                    }
                    KeyCode::Esc | KeyCode::Char('n') | KeyCode::Char('N') => {
                        *pending_confirm = None;
                    }
                    _ => {}
                }
                return true;
            }
            let len = items.len();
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
                KeyCode::Enter | KeyCode::Char('l') => {
                    if let Some(item) = state.selected().and_then(|i| items.get(i)).cloned() {
                        app.load_dev_ops_logs(&item);
                    }
                }
                KeyCode::Char('x') => {
                    let mut no_pid_port = None;
                    if let Some(item) = state.selected().and_then(|i| items.get(i)) {
                        match item {
                            DevOpsItem::Port(p) => {
                                if let Some(pid) = p.pid {
                                    let label = p
                                        .process
                                        .clone()
                                        .unwrap_or_else(|| format!("port :{}", p.port));
                                    *pending_confirm =
                                        Some(DevOpsAction::KillPortPid { pid, label });
                                } else {
                                    no_pid_port = Some(p.port);
                                }
                            }
                            DevOpsItem::Container(c) => {
                                *pending_confirm =
                                    Some(DevOpsAction::StopContainer(c.name.clone()));
                            }
                            DevOpsItem::FailedUnit(u) => {
                                *pending_confirm = Some(DevOpsAction::ResetFailedUnit(u.clone()));
                            }
                        }
                    }
                    if let Some(port) = no_pid_port {
                        app.set_toast(format!("▲ No owning PID visible for port :{port}"), true);
                    }
                }
                KeyCode::Char('R') => {
                    if let Some(DevOpsItem::FailedUnit(u)) =
                        state.selected().and_then(|i| items.get(i))
                    {
                        *pending_confirm = Some(DevOpsAction::RestartUnit(u.clone()));
                    }
                }
                KeyCode::Char('r') => {
                    *request_refresh = true;
                    app.open_dev_ops_overlay();
                }
                _ => {}
            }
        }
        Overlay::AlertsConfig {
            config,
            selected_row,
            dirty,
        } => match code {
            KeyCode::Esc | KeyCode::Char('q') => {
                app.overlay = Overlay::None;
            }
            KeyCode::Down | KeyCode::Char('j') => {
                *selected_row = (*selected_row + 1).min(6);
            }
            KeyCode::Up | KeyCode::Char('k') => {
                *selected_row = selected_row.saturating_sub(1);
            }
            KeyCode::Left
            | KeyCode::Char('-')
            | KeyCode::Right
            | KeyCode::Char('+')
            | KeyCode::Char('=')
            | KeyCode::Char(' ') => {
                let up = matches!(
                    code,
                    KeyCode::Right | KeyCode::Char('+') | KeyCode::Char('=') | KeyCode::Char(' ')
                );
                let delta = if up { 5.0 } else { -5.0 };
                match *selected_row {
                    0 => config.cpu_percent = (config.cpu_percent + delta).clamp(20.0, 99.0),
                    1 => config.ram_percent = (config.ram_percent + delta).clamp(20.0, 99.0),
                    2 => config.cpu_temp_c = (config.cpu_temp_c + delta).clamp(50.0, 105.0),
                    3 => config.swap_percent = (config.swap_percent + delta).clamp(20.0, 99.0),
                    4 => config.disk_percent = (config.disk_percent + delta).clamp(30.0, 99.0),
                    5 => config.gpu_temp_c = (config.gpu_temp_c + delta).clamp(50.0, 110.0),
                    _ => config.desktop_notify = !config.desktop_notify,
                }
                *dirty = true;
            }
            KeyCode::Char('s') | KeyCode::Enter => {
                let saved = config.clone();
                match save_alert_config(&saved) {
                    Ok(()) => {
                        app.alert_config = saved;
                        app.refresh_alerts(false);
                        app.overlay = Overlay::None;
                        app.set_toast("✓ Saved alert thresholds", false);
                    }
                    Err(err) => {
                        app.set_toast(format!("▲ Failed to save alerts: {err}"), true);
                    }
                }
            }
            KeyCode::Char('R') => {
                *config = AlertConfig::default();
                *dirty = true;
            }
            _ => {}
        },
        Overlay::CommandPalette { query, state } => {
            let matches = build_filtered_palette_items(
                &app.projects,
                &app.project_remotes,
                has_selected_project,
                query,
            );
            let len = matches.len();
            match code {
                KeyCode::Esc => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down => {
                    if len > 0 {
                        let cur = state.selected().unwrap_or(0);
                        state.select(Some((cur + 1).min(len - 1)));
                    }
                }
                KeyCode::Up => {
                    if len > 0 {
                        let cur = state.selected().unwrap_or(0);
                        state.select(Some(cur.saturating_sub(1)));
                    }
                }
                KeyCode::Enter => {
                    let chosen = state
                        .selected()
                        .and_then(|idx| matches.get(idx))
                        .or_else(|| matches.first());
                    if let Some(item) = chosen {
                        app.execute_palette_item(item, store, request_refresh);
                    } else {
                        app.overlay = Overlay::None;
                    }
                }
                KeyCode::Backspace => {
                    query.pop();
                    let next_len = build_filtered_palette_items(
                        &app.projects,
                        &app.project_remotes,
                        has_selected_project,
                        query,
                    )
                    .len();
                    clamp_table_selection(state, next_len);
                }
                KeyCode::Char(ch) if !ch.is_control() => {
                    query.push(ch);
                    let next_len = build_filtered_palette_items(
                        &app.projects,
                        &app.project_remotes,
                        has_selected_project,
                        query,
                    )
                    .len();
                    state.select((next_len > 0).then_some(0));
                }
                _ => {}
            }
        }
        _ => return false,
    }
    true
}
