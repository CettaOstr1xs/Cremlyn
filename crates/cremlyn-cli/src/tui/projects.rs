use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;

use cremlyn_core::{
    LocalhostPreset, ManagedDevServer, ProjectDbConfig, ProjectInfo, ResolvedRemote,
    SavedDbProfile, SavedLocalhostProfile, apply_db_config_to_env, default_workspaces_config_path,
    detect_localhost_presets, detect_project_db_config, discover_project_remote, expand_tilde,
    infer_port_from_args, list_subdirectories, load_db_profiles, load_localhost_profiles,
    open_url_in_browser, parse_command_tokens, save_db_profile, save_localhost_profile,
    save_workspace_roots, scan_workspaces, test_db_connection,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use super::sync::{LastProjectSync, ProjectGitBadge, ProjectSyncBadge, default_sync_filter};
use super::theme::palette;
use super::{
    App, DIAMOND_WAVE, Overlay, card_block, centered_fixed_rect, compact_home_path, truncate,
};

#[derive(Debug, Clone)]
enum WorkspacePickerMode {
    Saved,
    Browse {
        current_dir: PathBuf,
        entries: Vec<PathBuf>,
    },
    AddPath {
        input: String,
    },
}

#[derive(Debug, Clone)]
pub(super) struct WorkspacePicker {
    mode: WorkspacePickerMode,
    state: TableState,
}

pub(super) struct ProjectScanResult {
    projects: Vec<ProjectInfo>,
    remotes: HashMap<PathBuf, ResolvedRemote>,
    dbs: HashMap<PathBuf, ProjectDbConfig>,
    announce_count: bool,
}

enum ProjectListRow<'a> {
    FolderHeader { label: String, count: usize },
    Project(&'a ProjectInfo),
}

pub(super) fn draw_projects(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
    app.clamp_project_selection();
    let (projects_area, db_area) = if area.height >= 16 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(8), Constraint::Length(8)])
            .split(area);
        (chunks[0], Some(chunks[1]))
    } else {
        (area, None)
    };

    let display_rows = app.visible_project_rows();
    let visible_len = display_rows
        .iter()
        .filter(|r| matches!(r, ProjectListRow::Project(_)))
        .count();
    let selected_row_idx = app.project_table_state.selected();
    let selected_pos = selected_row_idx
        .and_then(|sel| {
            display_rows
                .iter()
                .enumerate()
                .filter(|(_, r)| matches!(r, ProjectListRow::Project(_)))
                .position(|(row_idx, _)| row_idx == sel)
                .map(|p| p + 1)
        })
        .unwrap_or(0);
    let total = app.projects.len();

    let root_label = match app.workspace_roots.as_slice() {
        [] => String::from("no folders selected"),
        [only] => truncate(&compact_home_path(only), 32),
        [first, rest @ ..] => {
            format!(
                "{} (+{})",
                truncate(&compact_home_path(first), 24),
                rest.len()
            )
        }
    };
    let mut left_spans = vec![
        Span::styled(
            " ▸ DEV PROJECTS ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {root_label} "),
            Style::default().fg(palette().sage),
        ),
    ];
    if app.project_scan_rx.is_some() {
        let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
        left_spans.push(Span::styled(
            format!(" {wave} scanning "),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ));
    }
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

    let count_label = if !app.filter_query.is_empty() {
        format!(" {selected_pos}/{visible_len} filtered ({total} total) ")
    } else {
        format!(" {selected_pos}/{total} projects ")
    };

    let block = card_block(Line::from(left_spans)).title_bottom(
        Line::from(Span::styled(
            count_label,
            Style::default().fg(palette().sage),
        ))
        .alignment(Alignment::Right),
    );

    if display_rows.is_empty() {
        let inner = block.inner(projects_area);
        frame.render_widget(block, projects_area);
        let msg = if app.project_scan_rx.is_some() {
            let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
            format!("{wave} Scanning watched project folders in background...")
        } else if app.projects.is_empty() {
            String::from(
                "No project folders found in selected workspaces. Press `f` to pick folders or `r` to rescan.",
            )
        } else {
            String::from("No projects match the active filter. Press `Esc` to clear.")
        };
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    format!("  {msg}"),
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            inner,
        );
        if let Some(bottom_area) = db_area {
            draw_projects_db_panel(frame, bottom_area, app);
        }
        return;
    }

    let rows: Vec<Row<'_>> = display_rows
        .into_iter()
        .map(|entry| match entry {
            ProjectListRow::FolderHeader { label, count } => Row::new(vec![
                Cell::from(format!("◇ {}", truncate(&label, 24))).style(
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(format!("({count})")).style(Style::default().fg(palette().sage)),
                Cell::from(""),
                Cell::from(""),
                Cell::from(""),
                Cell::from(""),
            ]),
            ProjectListRow::Project(p) => {
                let stack_text = if p.stacks.is_empty() {
                    String::from("—")
                } else {
                    truncate(&p.stacks.join("/"), 12)
                };
                let (git_text, git_color) = match app.project_git_badges.get(&p.path) {
                    Some(ProjectGitBadge::Checking) => {
                        let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
                        (format!("{wave} git"), palette().butter)
                    }
                    Some(ProjectGitBadge::Status {
                        branch,
                        conflicts,
                        behind,
                        ahead,
                        dirty,
                    }) => {
                        if *conflicts > 0 {
                            (format!("!{conflicts} conf"), palette().coral)
                        } else if *behind > 0 && (*ahead > 0 || *dirty > 0) {
                            let loc = if *ahead > 0 {
                                format!("↑{ahead}")
                            } else {
                                format!("*{dirty}")
                            };
                            (format!("↓{behind} {loc}"), palette().coral)
                        } else if *behind > 0 {
                            (
                                format!("{} ↓{behind}", truncate(branch, 10)),
                                palette().coral,
                            )
                        } else if *ahead > 0 && *dirty > 0 {
                            (format!("↑{ahead} *{dirty}"), palette().amber)
                        } else if *ahead > 0 {
                            (
                                format!("{} ↑{ahead}", truncate(branch, 10)),
                                palette().butter,
                            )
                        } else if *dirty > 0 {
                            (
                                format!("{} *{dirty}", truncate(branch, 10)),
                                palette().amber,
                            )
                        } else {
                            (format!("{} ✓", truncate(branch, 12)), palette().mint)
                        }
                    }
                    Some(ProjectGitBadge::Error) => (String::from("▲ git err"), palette().coral),
                    None => match &p.git_branch {
                        Some(branch) if p.git_dirty_count > 0 => (
                            format!("{} *{}", truncate(branch, 11), p.git_dirty_count),
                            palette().amber,
                        ),
                        Some(branch) => (format!("{} ✓", truncate(branch, 13)), palette().mint),
                        None => (String::from("—"), palette().sage),
                    },
                };
                let (ports_text, ports_color) = if let Some(srv) = app.dev_servers.get(&p.path) {
                    let label = match srv.port {
                        Some(port) => format!("● :{port}"),
                        None => String::from("● LIVE"),
                    };
                    (label, palette().mint)
                } else if !p.active_ports.is_empty() {
                    let label = p
                        .active_ports
                        .iter()
                        .take(2)
                        .map(|port| format!(":{port}"))
                        .collect::<Vec<_>>()
                        .join(" ");
                    (label, palette().butter)
                } else if app.localhost_profiles.contains_key(&p.path) {
                    (String::from("◆ saved"), palette().sage)
                } else {
                    (String::from("—"), palette().sage)
                };
                let cache_text = if p.artifact_dirs.is_empty() {
                    String::from("clean")
                } else {
                    truncate(&p.artifact_dirs.join(","), 14)
                };

                let (remote_text, remote_color) = match app.project_sync_badges.get(&p.path) {
                    Some(ProjectSyncBadge::Checking) => {
                        let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
                        (format!("{wave} sync"), palette().butter)
                    }
                    Some(ProjectSyncBadge::Status { pull, push }) => match (*pull, *push) {
                        (d, u) if d > 0 && u > 0 => (format!("↓{d} ↑{u}"), palette().coral),
                        (d, 0) if d > 0 => (format!("↓{d} srv"), palette().coral),
                        (0, u) if u > 0 => (format!("↑{u} loc"), palette().amber),
                        _ => (String::from("✓ sync"), palette().mint),
                    },
                    Some(ProjectSyncBadge::Synced) => (String::from("✓ sync"), palette().mint),
                    Some(ProjectSyncBadge::Error) => (String::from("▲ err"), palette().coral),
                    None => match app.project_remotes.get(&p.path) {
                        Some(rem) => (rem.target.protocol.label().to_string(), palette().mint),
                        None => (String::from("—"), palette().sage),
                    },
                };

                Row::new(vec![
                    Cell::from(format!("  {}", truncate(&p.name, 20))).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Cell::from(stack_text).style(Style::default().fg(palette().mint)),
                    Cell::from(git_text).style(Style::default().fg(git_color)),
                    Cell::from(remote_text).style(Style::default().fg(remote_color)),
                    Cell::from(ports_text).style(Style::default().fg(ports_color).add_modifier(
                        if app.dev_servers.contains_key(&p.path) {
                            Modifier::BOLD
                        } else {
                            Modifier::empty()
                        },
                    )),
                    Cell::from(cache_text).style(Style::default().fg(palette().sage)),
                ])
            }
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("PROJECT"),
        Cell::from("STACK"),
        Cell::from("GIT"),
        Cell::from("REMOTE"),
        Cell::from("PORTS"),
        Cell::from("ARTIFACTS"),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Min(18),
            Constraint::Length(14),
            Constraint::Length(14),
            Constraint::Length(10),
            Constraint::Length(10),
            Constraint::Length(12),
        ],
    )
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

    frame.render_stateful_widget(table, projects_area, &mut app.project_table_state);
    if let Some(bottom_area) = db_area {
        draw_projects_db_panel(frame, bottom_area, app);
    }
}

fn draw_projects_db_panel(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let selected = app.selected_project();
    let cfg = selected
        .as_ref()
        .and_then(|proj| app.effective_project_db(&proj.path));

    let project_tag = selected
        .as_ref()
        .map(|p| format!(" · {} ", truncate(&p.name, 22)))
        .unwrap_or_default();

    let live_port_listening = cfg.as_ref().and_then(|c| c.port).map(|port| {
        (
            port,
            app.status.listening_ports.iter().any(|lp| lp.port == port),
        )
    });

    let mut title_spans = vec![
        Span::styled(
            " ▸ DATABASE CONFIGURATION ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(project_tag, Style::default().fg(palette().sage)),
    ];
    if let Some((port, listening)) = live_port_listening {
        let (badge, color) = if listening {
            (format!(" ● :{port} LISTENING "), palette().mint)
        } else {
            (format!(" ○ :{port} STOPPED "), palette().amber)
        };
        title_spans.push(Span::styled(
            badge,
            Style::default().fg(color).add_modifier(Modifier::BOLD),
        ));
    }

    let block = card_block(Line::from(title_spans)).title_bottom(
        Line::from(Span::styled(
            " [d] configure DB · [t] test connection ",
            Style::default().fg(palette().sage),
        ))
        .alignment(Alignment::Right),
    );
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let Some(proj) = selected else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  Select a project above to inspect or configure its local database.",
                    Style::default().fg(palette().sage),
                )),
            ]),
            inner,
        );
        return;
    };

    let Some(cfg) = cfg else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(vec![
                    Span::styled("  STATUS   ", Style::default().fg(palette().sage)),
                    Span::styled(
                        format!("No database config detected for `{}`", proj.name),
                        Style::default().fg(palette().amber),
                    ),
                ]),
                Line::from(vec![
                    Span::styled("  SETUP    ", Style::default().fg(palette().sage)),
                    Span::styled(
                        "Press [d] to configure PostgreSQL / MySQL / MariaDB / SQLite / Firebase / Supabase.",
                        Style::default().fg(palette().sage),
                    ),
                ]),
            ]),
            inner,
        );
        return;
    };

    let target = if cfg.engine.eq_ignore_ascii_case("SQLite") {
        if cfg.database.is_empty() {
            String::from("database/database.sqlite")
        } else {
            cfg.database.clone()
        }
    } else {
        match cfg.port {
            Some(port) => format!("{}:{port}", cfg.host),
            None => cfg.host.clone(),
        }
    };
    let db_name = if cfg.database.is_empty() {
        String::from("—")
    } else {
        cfg.database.clone()
    };
    let user_name = if cfg.username.is_empty() {
        String::from("—")
    } else {
        cfg.username.clone()
    };
    let pw_text = if cfg.has_password {
        "set (masked)"
    } else {
        "none / empty"
    };

    let test_line = match app.db_test_results.get(&proj.path) {
        Some(res) => Line::from(vec![
            Span::styled("  CHECK    ", Style::default().fg(palette().sage)),
            Span::styled(
                if res.ok {
                    format!("✓ {}", res.message)
                } else {
                    format!("▲ {}", res.message)
                },
                Style::default()
                    .fg(if res.ok {
                        palette().mint
                    } else {
                        palette().coral
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        None => Line::from(vec![
            Span::styled("  SOURCE   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&cfg.source, inner.width.saturating_sub(14) as usize),
                Style::default().fg(palette().sage),
            ),
        ]),
    };

    let lines = if cfg.engine.eq_ignore_ascii_case("SQLite") {
        vec![
            Line::from(vec![
                Span::styled("  ENGINE   ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{:<14}", truncate(&cfg.engine, 13)),
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  FILE PATH    ", Style::default().fg(palette().sage)),
                Span::styled(
                    truncate(&target, inner.width.saturating_sub(42) as usize),
                    Style::default().fg(palette().butter),
                ),
            ]),
            Line::from(vec![
                Span::styled("  MODE     ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{:<14}", "Embedded DB"),
                    Style::default().fg(palette().butter),
                ),
                Span::styled("  ORIGIN       ", Style::default().fg(palette().sage)),
                Span::styled(
                    truncate(&cfg.source, inner.width.saturating_sub(42) as usize),
                    Style::default().fg(palette().mint),
                ),
            ]),
            test_line,
        ]
    } else {
        vec![
            Line::from(vec![
                Span::styled("  ENGINE   ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{:<14}", truncate(&cfg.engine, 13)),
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  HOST/TARGET  ", Style::default().fg(palette().sage)),
                Span::styled(truncate(&target, 30), Style::default().fg(palette().butter)),
            ]),
            Line::from(vec![
                Span::styled("  DB NAME  ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{:<14}", truncate(&db_name, 13)),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  USER / PASS  ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{} · {pw_text}", truncate(&user_name, 16)),
                    Style::default().fg(palette().mint),
                ),
            ]),
            test_line,
        ]
    };
    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn looks_like_sqlite_path(raw: &str) -> bool {
    let t = raw.trim();
    t.contains('/') || t.ends_with(".db") || t.ends_with(".sqlite") || t.ends_with(".sqlite3")
}

fn cycle_db_config_engine(
    project_name: &str,
    detected: Option<&ProjectDbConfig>,
    config: &mut ProjectDbConfig,
    forward: bool,
) {
    let next = ProjectDbConfig::cycle_engine(&config.engine, forward);
    config.engine = next.to_string();
    config.port = ProjectDbConfig::default_port_for_engine(next);
    match next {
        "SQLite" => {
            config.host.clear();
            config.username.clear();
            if !looks_like_sqlite_path(&config.database) {
                config.database = detected
                    .filter(|d| d.engine.eq_ignore_ascii_case("SQLite"))
                    .map(|d| d.database.clone())
                    .unwrap_or_else(|| String::from("database/database.sqlite"));
            }
        }
        "Firebase" => {
            config.host = String::from("firestore.googleapis.com");
            config.port = Some(443);
            config.username = String::from("Cloud Firestore");
            if looks_like_sqlite_path(&config.database) || config.database.is_empty() {
                config.database = project_name.replace(' ', "-").to_ascii_lowercase();
            }
        }
        "Supabase" => {
            config.host = String::from("127.0.0.1");
            config.port = Some(54321);
            config.username = String::from("postgres");
            if looks_like_sqlite_path(&config.database) || config.database.is_empty() {
                config.database = project_name.replace([' ', '-'], "_");
            }
        }
        _ => {
            if config.host.is_empty() || config.host == "firestore.googleapis.com" {
                config.host = String::from("127.0.0.1");
            }
            if config.username.is_empty()
                || matches!(
                    config.username.as_str(),
                    "Cloud Firestore" | "Firebase Emulator"
                )
            {
                config.username = String::from(if next == "PostgreSQL" {
                    "postgres"
                } else {
                    "root"
                });
            }
            if looks_like_sqlite_path(&config.database) || config.database.is_empty() {
                config.database = project_name.replace([' ', '-'], "_");
            }
        }
    }
}

pub(super) fn draw_inspect_project_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    project: &ProjectInfo,
) {
    let popup = centered_fixed_rect(74, 14, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(" ◆ PROJECT · {} ", project.name),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [l] localhost · [d] database · [Esc / Enter] close ",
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

    let stacks = if project.stacks.is_empty() {
        String::from("none detected")
    } else {
        project.stacks.join(", ")
    };
    let (git_text, git_color) = match &project.git_branch {
        Some(branch) if project.git_dirty_count > 0 => (
            format!(
                "{branch} ({} uncommitted change(s))",
                project.git_dirty_count
            ),
            palette().amber,
        ),
        Some(branch) => (format!("{branch} (clean)"), palette().mint),
        None => (String::from("not a git repository"), palette().sage),
    };
    let ports = if project.active_ports.is_empty() {
        String::from("none listening")
    } else {
        project
            .active_ports
            .iter()
            .map(|p| format!(":{p}"))
            .collect::<Vec<_>>()
            .join(", ")
    };
    let artifacts = if project.artifact_dirs.is_empty() {
        String::from("clean (no target/node_modules/.venv found)")
    } else {
        project.artifact_dirs.join(", ")
    };

    let lines = vec![
        Line::from(vec![
            Span::styled("PATH       ", Style::default().fg(palette().sage)),
            Span::styled(
                project.path.display().to_string(),
                Style::default().fg(palette().butter),
            ),
        ]),
        Line::from(vec![
            Span::styled("STACK      ", Style::default().fg(palette().sage)),
            Span::styled(
                stacks,
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        Line::from(vec![
            Span::styled("GIT        ", Style::default().fg(palette().sage)),
            Span::styled(git_text, Style::default().fg(git_color)),
        ]),
        Line::from(vec![
            Span::styled("PORTS      ", Style::default().fg(palette().sage)),
            Span::styled(
                ports,
                Style::default().fg(if project.active_ports.is_empty() {
                    palette().sage
                } else {
                    palette().butter
                }),
            ),
        ]),
        Line::from(vec![
            Span::styled("ARTIFACTS  ", Style::default().fg(palette().sage)),
            Span::styled(artifacts, Style::default().fg(palette().sage)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                "TIP  ",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Run `cremlyn bloat --clean` or ask Cremlyn AI to reclaim build caches.",
                Style::default().fg(palette().sage),
            ),
        ]),
    ];

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_localhost_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    project_name: &str,
    project_path: &Path,
    stacks: &[String],
    presets: &[LocalhostPreset],
    selected: usize,
    custom_input: Option<&str>,
) {
    let popup = centered_fixed_rect(90, 26, area);
    frame.render_widget(Clear, popup);

    let running = app.dev_servers.get(project_path);
    let saved_profile = app.localhost_profiles.get(project_path);
    let accent = if running.is_some() {
        palette().mint
    } else {
        palette().butter
    };
    let status_tag = match running {
        Some(srv) => match srv.port {
            Some(port) => format!(" ● LIVE :{port} "),
            None => String::from(" ● LIVE "),
        },
        None => String::from(" ○ READY "),
    };
    let title = Line::from(vec![
        Span::styled(
            format!(" ◆ LOCALHOST · {} ", truncate(project_name, 26)),
            Style::default()
                .fg(palette().forest)
                .bg(accent)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            status_tag,
            Style::default().fg(accent).add_modifier(Modifier::BOLD),
        ),
    ]);
    let footer_text = if custom_input.is_some() {
        " [Enter] save & run · [Esc] cancel "
    } else if running.is_some() {
        " [Enter] restart · [x] stop · [e] edit · [o] browser · [v] full logs · [Esc] close "
    } else {
        " [Enter] start · [e] custom cmd · [o] browser · [Esc] close "
    };
    let footer = Line::from(Span::styled(
        footer_text,
        Style::default().fg(palette().sage),
    ));

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(accent))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(3),
            Constraint::Length(9),
            Constraint::Length(if custom_input.is_some() { 3 } else { 0 }),
            Constraint::Min(5),
        ])
        .split(inner);

    let stack_label = if stacks.is_empty() {
        String::from("Auto / Custom")
    } else {
        stacks.join(", ")
    };
    let status_line = match running {
        Some(srv) => Line::from(vec![
            Span::styled("STATUS  ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "Running pid={} · {}{}",
                    srv.pid,
                    srv.command_line,
                    srv.url
                        .as_deref()
                        .map(|u| format!(" · {u}"))
                        .unwrap_or_default()
                ),
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
        ]),
        None => Line::from(vec![
            Span::styled("STACK   ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{stack_label}  ·  One-tap key: [L] in Projects tab"),
                Style::default().fg(palette().butter),
            ),
        ]),
    };
    let header_lines = vec![
        Line::from(vec![
            Span::styled("PATH    ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&project_path.display().to_string(), 74),
                Style::default().fg(palette().butter),
            ),
        ]),
        status_line,
    ];
    frame.render_widget(Paragraph::new(header_lines), sections[0]);

    let mut preset_lines = Vec::new();
    if presets.is_empty() {
        preset_lines.push(Line::from(Span::styled(
            "  No framework start command auto-detected in this directory.",
            Style::default().fg(palette().amber),
        )));
        preset_lines.push(Line::from(Span::styled(
            "  Press [e] or [Enter] to define a custom localhost command (saved per project).",
            Style::default().fg(palette().sage),
        )));
    } else {
        for (idx, preset) in presets.iter().take(7).enumerate() {
            let is_sel = idx == selected;
            let is_saved =
                saved_profile.is_some_and(|s| s.program == preset.program && s.args == preset.args);
            let is_active = running.is_some_and(|r| r.command_line == preset.command_display());
            let marker = if is_sel { "▸" } else { " " };
            let badge = if is_active {
                " [LIVE]"
            } else if is_saved {
                " [SAVED]"
            } else {
                ""
            };
            let port_str = preset
                .default_port
                .map(|p| format!(":{p} "))
                .unwrap_or_default();
            let row_style = if is_sel {
                Style::default()
                    .fg(palette().butter)
                    .bg(palette().forest)
                    .add_modifier(Modifier::BOLD)
            } else {
                Style::default().fg(palette().mint)
            };
            preset_lines.push(Line::from(vec![
                Span::styled(format!(" {marker} [{}] ", preset.framework), row_style),
                Span::styled(
                    format!("{}{} ", truncate(&preset.label, 34), badge),
                    row_style,
                ),
                Span::styled(
                    format!("{port_str}$ {}", truncate(&preset.command_display(), 32)),
                    Style::default().fg(palette().sage),
                ),
            ]));
        }
    }
    let presets_box = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(palette().forest))
        .title(Span::styled(
            " DETECTED & SAVED PRESETS (↑/↓ choose · Enter start) ",
            Style::default().fg(palette().sage),
        ));
    let presets_inner = presets_box.inner(sections[1]);
    frame.render_widget(presets_box, sections[1]);
    frame.render_widget(Paragraph::new(preset_lines), presets_inner);

    if let Some(buf) = custom_input {
        let input_box = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(palette().amber))
            .title(Span::styled(
                " CUSTOM COMMAND (no shell operators; saved per project) ",
                Style::default()
                    .fg(palette().amber)
                    .add_modifier(Modifier::BOLD),
            ));
        let input_inner = input_box.inner(sections[2]);
        frame.render_widget(input_box, sections[2]);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("$ ", Style::default().fg(palette().mint)),
                Span::styled(
                    format!("{buf}█"),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
            ])),
            input_inner,
        );
    }

    let log_title = if running.is_some() {
        " LIVE OUTPUT TAIL ([v] full scrollback) "
    } else {
        " SUPPORTED FRAMEWORKS & NOTES "
    };
    let log_box = Block::default()
        .borders(Borders::TOP)
        .border_style(Style::default().fg(palette().forest))
        .title(Span::styled(log_title, Style::default().fg(palette().sage)));
    let log_inner = log_box.inner(sections[3]);
    frame.render_widget(log_box, sections[3]);

    let tail_lines: Vec<Line<'_>> = if let Some(srv) = running {
        let logs = srv.recent_logs();
        if logs.is_empty() {
            vec![Line::from(Span::styled(
                "  Waiting for server output on stdout/stderr...",
                Style::default().fg(palette().sage),
            ))]
        } else {
            let cap = log_inner.height.max(1) as usize;
            let skip = logs.len().saturating_sub(cap);
            logs.into_iter()
                .skip(skip)
                .map(|line| {
                    let color = if line.starts_with("[err]") {
                        palette().coral
                    } else {
                        palette().butter
                    };
                    Line::from(Span::styled(
                        format!(
                            "  {}",
                            truncate(&line, log_inner.width.saturating_sub(3) as usize)
                        ),
                        Style::default().fg(color),
                    ))
                })
                .collect()
        }
    } else {
        vec![
            Line::from(Span::styled(
                "  Laravel (`artisan serve` / `octane`), Yii2 (`yii serve` / `frontend` / `backend`),",
                Style::default().fg(palette().sage),
            )),
            Line::from(Span::styled(
                "  Yii3 (`public/`), Node/Vite/Next/Bun, Python (.venv/Django/Uvicorn), Rust, Go, Podman.",
                Style::default().fg(palette().sage),
            )),
            Line::from(Span::styled(
                "  Press [e] to customize flags/ports (e.g. `php artisan serve --port=8088`).",
                Style::default().fg(palette().sage),
            )),
        ]
    };
    frame.render_widget(
        Paragraph::new(tail_lines).wrap(Wrap { trim: true }),
        log_inner,
    );
}

#[allow(clippy::too_many_arguments)]
pub(super) fn draw_database_config_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    project_name: &str,
    project_path: &Path,
    config: &ProjectDbConfig,
    selected_field: usize,
    editing: bool,
    pending_env_confirm: bool,
) {
    let popup = centered_fixed_rect(86, 20, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(
            format!(" ◆ DATABASE CONFIG · {} ", truncate(project_name, 28)),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} ", config.engine),
            Style::default()
                .fg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let footer_text = if pending_env_confirm {
        " [y] confirm write .env · [n / Esc] cancel "
    } else if editing {
        " [Enter] finish field · [Esc] cancel edit "
    } else {
        " [Enter] edit/cycle · [s] save profile · [t] test · [w] write .env · [r] reset · [Esc] close "
    };
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(
            Line::from(Span::styled(
                footer_text,
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let port_text = config
        .port
        .map_or_else(|| String::from("—"), |p| p.to_string());
    let is_sqlite = config.engine.eq_ignore_ascii_case("SQLite");
    let rows = [
        ("ENGINE   ", config.engine.as_str(), "←/→ / Enter to cycle"),
        (
            "HOST     ",
            if is_sqlite {
                "(local file)"
            } else {
                config.host.as_str()
            },
            "Enter to edit hostname/IP",
        ),
        (
            "PORT     ",
            if is_sqlite { "—" } else { port_text.as_str() },
            "Enter to edit TCP port",
        ),
        (
            "DATABASE ",
            config.database.as_str(),
            "Schema name or SQLite path",
        ),
        ("USERNAME ", config.username.as_str(), "DB account user"),
    ];

    let mut lines = vec![
        Line::from(vec![
            Span::styled("  PATH     ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&project_path.display().to_string(), 68),
                Style::default().fg(palette().butter),
            ),
        ]),
        Line::from(vec![
            Span::styled("  SOURCE   ", Style::default().fg(palette().sage)),
            Span::styled(&config.source, Style::default().fg(palette().sage)),
            Span::styled("   PASSWORD  ", Style::default().fg(palette().sage)),
            Span::styled(
                if config.has_password {
                    "✓ set in project config (masked)"
                } else {
                    "none / empty"
                },
                Style::default().fg(palette().mint),
            ),
        ]),
        Line::raw(""),
    ];

    for (idx, (label, val, hint)) in rows.iter().enumerate() {
        let is_sel = idx == selected_field;
        let is_active_edit = is_sel && editing;
        let marker = if is_sel { "▸" } else { " " };
        let value_display = if is_active_edit {
            format!("{val}█")
        } else if val.is_empty() {
            String::from("(empty)")
        } else {
            (*val).to_string()
        };
        let row_style = if is_active_edit {
            Style::default()
                .fg(palette().forest)
                .bg(palette().amber)
                .add_modifier(Modifier::BOLD)
        } else if is_sel {
            Style::default()
                .fg(palette().butter)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette().mint)
        };
        lines.push(Line::from(vec![
            Span::styled(format!(" {marker} {label}"), row_style),
            Span::styled(format!("{:<26}", truncate(&value_display, 24)), row_style),
            Span::styled(format!("  {hint}"), Style::default().fg(palette().sage)),
        ]));
    }

    lines.push(Line::raw(""));
    if pending_env_confirm {
        lines.push(Line::from(vec![
            Span::styled(
                "  ▲ CONFIRM: ",
                Style::default()
                    .fg(palette().amber)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Update DB_CONNECTION / DB_HOST / DB_PORT / DB_DATABASE / DB_USERNAME in .env? (secrets kept) [y/n]",
                Style::default().fg(palette().butter),
            ),
        ]));
    } else if let Some(res) = app.db_test_results.get(project_path) {
        lines.push(Line::from(vec![
            Span::styled("  TEST     ", Style::default().fg(palette().sage)),
            Span::styled(
                if res.ok {
                    format!("✓ {}", res.message)
                } else {
                    format!("▲ {}", res.message)
                },
                Style::default()
                    .fg(if res.ok {
                        palette().mint
                    } else {
                        palette().coral
                    })
                    .add_modifier(Modifier::BOLD),
            ),
        ]));
    } else {
        lines.push(Line::from(Span::styled(
            "  Tip: [s] saves profile cleanly in Cremlyn without touching .env; [w] syncs DB_* into .env.",
            Style::default().fg(palette().sage),
        )));
    }

    frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
}

fn handle_workspace_picker_key(app: &mut App, picker: &mut WorkspacePicker, code: KeyCode) {
    match &mut picker.mode {
        WorkspacePickerMode::Saved => {
            let len = app.workspace_roots.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                    return;
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    let cur = picker.state.selected().unwrap_or(0);
                    picker.state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    let cur = picker.state.selected().unwrap_or(0);
                    picker.state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Char('b') | KeyCode::Enter => {
                    let start = std::env::var_os("HOME")
                        .map(PathBuf::from)
                        .unwrap_or_else(|| PathBuf::from("/"));
                    let entries = list_subdirectories(&start);
                    picker.mode = WorkspacePickerMode::Browse {
                        current_dir: start,
                        entries,
                    };
                    picker.state.select(Some(0));
                }
                KeyCode::Char('a') => {
                    picker.mode = WorkspacePickerMode::AddPath {
                        input: String::from("~/"),
                    };
                }
                KeyCode::Char('d') | KeyCode::Delete => {
                    if let Some(idx) = picker.state.selected()
                        && let Some(dir) = app.workspace_roots.get(idx).cloned()
                    {
                        app.toggle_workspace_root(dir);
                        let new_len = app.workspace_roots.len();
                        if new_len == 0 {
                            picker.state.select(None);
                        } else {
                            picker.state.select(Some(idx.min(new_len - 1)));
                        }
                    }
                }
                _ => {}
            }
            app.overlay = Overlay::ManageWorkspaces(picker.clone());
        }
        WorkspacePickerMode::Browse {
            current_dir,
            entries,
        } => {
            let has_parent = current_dir.parent().is_some();
            let total_rows = entries.len() + usize::from(has_parent);
            match code {
                KeyCode::Esc => {
                    picker.mode = WorkspacePickerMode::Saved;
                    picker
                        .state
                        .select((!app.workspace_roots.is_empty()).then_some(0));
                }
                KeyCode::Down | KeyCode::Char('j') if total_rows > 0 => {
                    let cur = picker.state.selected().unwrap_or(0);
                    picker.state.select(Some((cur + 1).min(total_rows - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if total_rows > 0 => {
                    let cur = picker.state.selected().unwrap_or(0);
                    picker.state.select(Some(cur.saturating_sub(1)));
                }
                KeyCode::Backspace | KeyCode::Left => {
                    if let Some(parent) = current_dir.parent().map(PathBuf::from) {
                        *entries = list_subdirectories(&parent);
                        *current_dir = parent;
                        picker.state.select(Some(0));
                    }
                }
                KeyCode::Enter | KeyCode::Right => {
                    let sel = picker.state.selected().unwrap_or(0);
                    if has_parent && sel == 0 {
                        if let Some(parent) = current_dir.parent().map(PathBuf::from) {
                            *entries = list_subdirectories(&parent);
                            *current_dir = parent;
                            picker.state.select(Some(0));
                        }
                    } else {
                        let entry_idx = sel.saturating_sub(usize::from(has_parent));
                        if let Some(next_dir) = entries.get(entry_idx).cloned() {
                            *entries = list_subdirectories(&next_dir);
                            *current_dir = next_dir;
                            picker.state.select(Some(0));
                        }
                    }
                }
                KeyCode::Char(' ') => {
                    let sel = picker.state.selected().unwrap_or(0);
                    if has_parent && sel == 0 {
                        // Pressing space on `..` toggles the current directory itself.
                        app.toggle_workspace_root(current_dir.clone());
                    } else {
                        let entry_idx = sel.saturating_sub(usize::from(has_parent));
                        if let Some(target) = entries.get(entry_idx).cloned() {
                            app.toggle_workspace_root(target);
                        }
                    }
                }
                KeyCode::Char('s') => {
                    app.toggle_workspace_root(current_dir.clone());
                }
                _ => {}
            }
            app.overlay = Overlay::ManageWorkspaces(picker.clone());
        }
        WorkspacePickerMode::AddPath { input } => {
            match code {
                KeyCode::Esc => {
                    picker.mode = WorkspacePickerMode::Saved;
                    picker
                        .state
                        .select((!app.workspace_roots.is_empty()).then_some(0));
                }
                KeyCode::Enter => {
                    let expanded = expand_tilde(input);
                    if expanded.is_dir() {
                        let canonical = std::fs::canonicalize(&expanded).unwrap_or(expanded);
                        if !app.workspace_roots.contains(&canonical) {
                            app.toggle_workspace_root(canonical);
                        } else {
                            app.set_toast("Folder already in project workspaces", false);
                        }
                        picker.mode = WorkspacePickerMode::Saved;
                        picker
                            .state
                            .select((!app.workspace_roots.is_empty()).then_some(0));
                    } else {
                        app.set_toast(format!("▲ Folder not found: {}", expanded.display()), true);
                    }
                }
                KeyCode::Backspace => {
                    input.pop();
                }
                KeyCode::Char(ch) if !ch.is_control() => {
                    input.push(ch);
                }
                _ => {}
            }
            app.overlay = Overlay::ManageWorkspaces(picker.clone());
        }
    }
}

pub(super) fn draw_workspace_picker_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    picker: &mut WorkspacePicker,
    saved_roots: &[PathBuf],
) {
    let popup = centered_fixed_rect(78, 20, area);
    frame.render_widget(Clear, popup);

    match &picker.mode {
        WorkspacePickerMode::Saved => {
            let title = Line::from(vec![Span::styled(
                format!(" ◆ PROJECT FOLDERS ({}) ", saved_roots.len()),
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            )]);
            let footer = Line::from(vec![Span::styled(
                " [b] browse · [a] type path · [d] remove · [Esc] done ",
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

            let chunks = Layout::default()
                .direction(Direction::Vertical)
                .constraints([Constraint::Length(2), Constraint::Min(4)])
                .split(inner);

            let cfg_hint = compact_home_path(&default_workspaces_config_path());
            frame.render_widget(
                Paragraph::new(vec![
                    Line::from(vec![
                        Span::styled("  Saved in ", Style::default().fg(palette().sage)),
                        Span::styled(cfg_hint, Style::default().fg(palette().mint)),
                        Span::styled(
                            " · pick containers or single repos",
                            Style::default().fg(palette().sage),
                        ),
                    ]),
                    Line::raw(""),
                ]),
                chunks[0],
            );

            let rows: Vec<Row<'_>> = saved_roots
                .iter()
                .map(|root| {
                    Row::new(vec![
                        Cell::from(" [✓]").style(
                            Style::default()
                                .fg(palette().mint)
                                .add_modifier(Modifier::BOLD),
                        ),
                        Cell::from(truncate(&compact_home_path(root), 64))
                            .style(Style::default().fg(palette().butter)),
                    ])
                })
                .collect();

            let table = Table::new(rows, [Constraint::Length(5), Constraint::Min(20)])
                .row_highlight_style(
                    Style::default()
                        .bg(palette().forest)
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▸");
            frame.render_stateful_widget(table, chunks[1], &mut picker.state);
        }
        WorkspacePickerMode::Browse {
            current_dir,
            entries,
        } => {
            let dir_label = truncate(&compact_home_path(current_dir), 42);
            let title = Line::from(vec![
                Span::styled(
                    " ◆ BROWSE FOLDERS ",
                    Style::default()
                        .fg(palette().forest)
                        .bg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled(
                    format!(" {dir_label} "),
                    Style::default().fg(palette().mint),
                ),
            ]);
            let footer = Line::from(vec![Span::styled(
                " [Space] toggle · [s] select current · [↵/→] open · [←] up · [Esc] back ",
                Style::default().fg(palette().sage),
            )]);
            let block = Block::default()
                .borders(Borders::ALL)
                .border_type(BorderType::Rounded)
                .border_style(Style::default().fg(palette().butter))
                .style(Style::default().bg(palette().canvas))
                .title(title)
                .title_bottom(footer.alignment(Alignment::Right));

            let mut rows = Vec::new();
            if current_dir.parent().is_some() {
                rows.push(Row::new(vec![
                    Cell::from("  ↑ ").style(Style::default().fg(palette().sage)),
                    Cell::from("..  (parent folder)").style(Style::default().fg(palette().sage)),
                ]));
            }
            for entry in entries {
                let canonical = std::fs::canonicalize(entry).unwrap_or_else(|_| entry.clone());
                let selected = saved_roots.contains(&canonical);
                let name = entry
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| entry.display().to_string());
                let badge = if selected {
                    Cell::from(" [✓]").style(
                        Style::default()
                            .fg(palette().mint)
                            .add_modifier(Modifier::BOLD),
                    )
                } else {
                    Cell::from(" [ ]").style(Style::default().fg(palette().sage))
                };
                rows.push(Row::new(vec![
                    badge,
                    Cell::from(format!("{}/", truncate(&name, 58))).style(Style::default().fg(
                        if selected {
                            palette().butter
                        } else {
                            Color::Rgb(210, 224, 218)
                        },
                    )),
                ]));
            }

            let table = Table::new(rows, [Constraint::Length(5), Constraint::Min(20)])
                .block(block)
                .row_highlight_style(
                    Style::default()
                        .bg(palette().forest)
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("▸");
            frame.render_stateful_widget(table, popup, &mut picker.state);
        }
        WorkspacePickerMode::AddPath { input } => {
            let title = Line::from(vec![Span::styled(
                " ◆ ADD PROJECT FOLDER ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            )]);
            let footer = Line::from(vec![Span::styled(
                " [Enter] add & save · [Esc] cancel ",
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

            let lines = vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  Enter a workspace folder or standalone project path (supports ~/):",
                    Style::default().fg(palette().sage),
                )),
                Line::raw(""),
                Line::from(vec![
                    Span::styled("  ▸ ", Style::default().fg(palette().mint)),
                    Span::styled(
                        input.as_str(),
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled("█", Style::default().fg(palette().butter)),
                ]),
                Line::raw(""),
                Line::from(Span::styled(
                    "  Example: ~/Work, ~/Documents/School, or ~/Downloads/my-php-app",
                    Style::default().fg(palette().sage),
                )),
            ];
            frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        }
    }
}

pub(super) fn match_project_name<'a>(
    projects: &'a [ProjectInfo],
    cwd: Option<&str>,
) -> Option<&'a str> {
    let cwd_path = Path::new(cwd?);
    projects
        .iter()
        .filter(|proj| cwd_path.starts_with(&proj.path))
        .max_by_key(|proj| proj.path.as_os_str().len())
        .map(|proj| proj.name.as_str())
}

impl App {
    /// Kick off a non-blocking background scan of all watched workspace folders and their remotes.
    ///
    /// Replaces any older in-flight scan receiver so rapid folder toggles never block the UI thread
    /// and stale results are dropped automatically.
    pub(super) fn start_project_refresh(&mut self, announce_count: bool) {
        let roots = self.workspace_roots.clone();
        let ports = self.status.listening_ports.clone();
        let (tx, rx) = mpsc::channel();
        self.project_scan_rx = Some(rx);
        thread::spawn(move || {
            let scan = scan_workspaces(&roots, &ports);
            let mut remotes = HashMap::new();
            let mut dbs = HashMap::new();
            for proj in &scan.projects {
                if let Some(rem) = discover_project_remote(&proj.path) {
                    remotes.insert(proj.path.clone(), rem);
                }
                if let Some(db) = detect_project_db_config(&proj.path) {
                    dbs.insert(proj.path.clone(), db);
                }
            }
            let _ = tx.send(ProjectScanResult {
                projects: scan.projects,
                remotes,
                dbs,
                announce_count,
            });
        });
    }

    pub(super) fn poll_project_scan(&mut self) -> bool {
        let Some(ref rx) = self.project_scan_rx else {
            return false;
        };
        match rx.try_recv() {
            Ok(result) => {
                self.project_scan_rx = None;
                self.project_remotes = result.remotes;
                self.project_dbs = result.dbs;
                self.projects = result.projects;
                self.projects_loaded = true;
                self.clamp_project_selection();
                if result.announce_count {
                    self.set_toast(
                        format!("✓ Rescanned {} project(s)", self.projects.len()),
                        false,
                    );
                }
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.project_scan_rx = None;
                true
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.anim_frame = self.anim_frame.wrapping_add(1);
                false
            }
        }
    }

    fn toggle_workspace_root(&mut self, dir: PathBuf) -> bool {
        let canonical = std::fs::canonicalize(&dir).unwrap_or(dir);
        if !canonical.is_dir() {
            self.set_toast(format!("▲ Not a directory: {}", canonical.display()), true);
            return false;
        }
        if let Some(pos) = self.workspace_roots.iter().position(|r| r == &canonical) {
            if self.workspace_roots.len() <= 1 {
                self.set_toast("▲ Keep at least one project folder", true);
                return false;
            }
            self.workspace_roots.remove(pos);
            let _ = save_workspace_roots(&self.workspace_roots);
            self.start_project_refresh(false);
            self.set_toast(
                format!(
                    "✓ Removed {} · rescanning...",
                    compact_home_path(&canonical)
                ),
                false,
            );
            false
        } else {
            self.workspace_roots.push(canonical.clone());
            let _ = save_workspace_roots(&self.workspace_roots);
            self.start_project_refresh(false);
            self.set_toast(
                format!("✓ Added {} · scanning...", compact_home_path(&canonical)),
                false,
            );
            true
        }
    }

    pub(super) fn open_workspace_picker(&mut self) {
        let mut state = TableState::default();
        if !self.workspace_roots.is_empty() {
            state.select(Some(0));
        }
        self.overlay = Overlay::ManageWorkspaces(WorkspacePicker {
            mode: WorkspacePickerMode::Saved,
            state,
        });
    }

    pub(super) fn ensure_projects_loaded(&mut self) {
        if !self.projects_loaded && self.project_scan_rx.is_none() {
            self.start_project_refresh(false);
        }
    }

    fn visible_projects(&self) -> Vec<&ProjectInfo> {
        let needle = self.filter_query.trim().to_ascii_lowercase();
        self.projects
            .iter()
            .filter(|p| {
                if needle.is_empty() {
                    true
                } else {
                    p.name.to_ascii_lowercase().contains(&needle)
                        || p.stacks
                            .iter()
                            .any(|s| s.to_ascii_lowercase().contains(&needle))
                        || p.git_branch
                            .as_deref()
                            .is_some_and(|b| b.to_ascii_lowercase().contains(&needle))
                        || p.path
                            .parent()
                            .map(compact_home_path)
                            .is_some_and(|f| f.to_ascii_lowercase().contains(&needle))
                }
            })
            .collect()
    }

    fn visible_project_rows(&self) -> Vec<ProjectListRow<'_>> {
        let visible = self.visible_projects();
        if visible.is_empty() {
            return Vec::new();
        }

        // Group projects by their parent folder, ordered by configured `workspace_roots`.
        let mut groups: Vec<(PathBuf, Vec<&ProjectInfo>)> = Vec::new();
        for proj in visible {
            let parent = proj
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| proj.path.clone());
            if let Some((_, list)) = groups.iter_mut().find(|(dir, _)| *dir == parent) {
                list.push(proj);
            } else {
                groups.push((parent, vec![proj]));
            }
        }

        groups.sort_by(|(a, _), (b, _)| {
            let rank = |dir: &PathBuf| {
                self.workspace_roots
                    .iter()
                    .position(|root| root == dir || root.parent() == Some(dir.as_path()))
                    .unwrap_or(usize::MAX)
            };
            rank(a).cmp(&rank(b)).then_with(|| a.cmp(b))
        });

        let mut rows = Vec::new();
        for (dir, mut items) in groups {
            items.sort_by(|a, b| {
                a.name
                    .to_ascii_lowercase()
                    .cmp(&b.name.to_ascii_lowercase())
            });
            rows.push(ProjectListRow::FolderHeader {
                label: compact_home_path(&dir),
                count: items.len(),
            });
            for proj in items {
                rows.push(ProjectListRow::Project(proj));
            }
        }
        rows
    }

    fn project_row_indices(&self) -> Vec<usize> {
        self.visible_project_rows()
            .into_iter()
            .enumerate()
            .filter_map(|(idx, row)| matches!(row, ProjectListRow::Project(_)).then_some(idx))
            .collect()
    }

    pub(super) fn selected_project(&self) -> Option<ProjectInfo> {
        let idx = self.project_table_state.selected()?;
        match self.visible_project_rows().get(idx) {
            Some(ProjectListRow::Project(p)) => Some((*p).clone()),
            _ => None,
        }
    }

    pub(super) fn load_saved_localhost_profiles(&mut self) {
        self.localhost_profiles = load_localhost_profiles();
        self.db_profiles = load_db_profiles();
    }

    fn effective_project_db(&self, project_path: &Path) -> Option<ProjectDbConfig> {
        let detected = self.project_dbs.get(project_path);
        if let Some(saved) = self.db_profiles.get(project_path) {
            let stale_sqlite_placeholder = saved.engine.eq_ignore_ascii_case("SQLite")
                && !looks_like_sqlite_path(&saved.database)
                && detected.is_some_and(|d| d.engine.eq_ignore_ascii_case("SQLite"));
            if !stale_sqlite_placeholder {
                let mut cfg = saved.to_config(detected.is_some_and(|d| d.has_password));
                if cfg.engine.eq_ignore_ascii_case("SQLite") {
                    cfg.username.clear();
                    cfg.host.clear();
                }
                return Some(cfg);
            }
        }
        detected.cloned()
    }

    pub(super) fn open_database_config_overlay(&mut self, project: &ProjectInfo) {
        let detected = self
            .project_dbs
            .get(&project.path)
            .cloned()
            .or_else(|| detect_project_db_config(&project.path));
        if let Some(ref d) = detected {
            self.project_dbs.insert(project.path.clone(), d.clone());
        }
        let config = self
            .effective_project_db(&project.path)
            .or(detected)
            .unwrap_or_else(|| ProjectDbConfig {
                engine: String::from("PostgreSQL"),
                host: String::from("127.0.0.1"),
                port: Some(5432),
                database: project.name.replace([' ', '-'], "_"),
                username: String::from("postgres"),
                has_password: false,
                source: String::from("new profile"),
            });
        self.overlay = Overlay::DatabaseConfig {
            project_name: project.name.clone(),
            project_path: project.path.clone(),
            config,
            selected_field: 0,
            editing: false,
            pending_env_confirm: false,
        };
    }

    fn save_project_db_profile(&mut self, project_path: &Path, cfg: &ProjectDbConfig) {
        let profile = SavedDbProfile {
            engine: ProjectDbConfig::normalize_engine(&cfg.engine),
            host: cfg.host.trim().to_string(),
            port: if cfg.engine.eq_ignore_ascii_case("SQLite") {
                None
            } else {
                cfg.port
            },
            database: cfg.database.trim().to_string(),
            username: cfg.username.trim().to_string(),
        };
        self.db_profiles
            .insert(project_path.to_path_buf(), profile.clone());
        match save_db_profile(project_path, &profile) {
            Ok(()) => self.set_toast(
                format!(
                    "✓ Saved DB config ({} · {})",
                    profile.engine,
                    if profile.database.is_empty() {
                        "default"
                    } else {
                        &profile.database
                    }
                ),
                false,
            ),
            Err(err) => self.set_toast(format!("▲ Failed to save DB config: {err}"), true),
        }
    }

    fn test_project_db(&mut self, project_path: &Path, cfg: &ProjectDbConfig) {
        let res = test_db_connection(project_path, cfg);
        self.set_toast(
            if res.ok {
                format!("✓ {}", res.message)
            } else {
                format!("▲ {}", res.message)
            },
            !res.ok,
        );
        self.db_test_results.insert(project_path.to_path_buf(), res);
    }

    fn apply_project_db_env(&mut self, project_path: &Path, cfg: &ProjectDbConfig) {
        match apply_db_config_to_env(project_path, cfg) {
            Ok(env_path) => {
                if let Some(fresh) = detect_project_db_config(project_path) {
                    self.project_dbs.insert(project_path.to_path_buf(), fresh);
                }
                self.set_toast(format!("✓ Updated {}", compact_home_path(&env_path)), false);
            }
            Err(err) => {
                self.set_toast(format!("▲ Failed to update .env: {err}"), true);
            }
        }
    }

    pub(super) fn open_localhost_overlay(&mut self, project: &ProjectInfo) {
        let mut presets = Vec::new();
        if let Some(saved) = self.localhost_profiles.get(&project.path) {
            presets.push(saved.to_preset());
        }
        for preset in detect_localhost_presets(&project.path) {
            let duplicate = presets
                .iter()
                .any(|p| p.program == preset.program && p.args == preset.args);
            if !duplicate {
                presets.push(preset);
            }
        }
        self.overlay = Overlay::Localhost {
            project_name: project.name.clone(),
            project_path: project.path.clone(),
            stacks: project.stacks.clone(),
            presets,
            selected: 0,
            custom_input: None,
        };
    }

    fn start_localhost_preset(
        &mut self,
        project_path: &Path,
        preset: &LocalhostPreset,
        save_profile: bool,
    ) {
        if let Some(mut existing) = self.dev_servers.remove(project_path) {
            existing.stop();
        }
        let spawn_dir = preset.working_dir.as_deref().unwrap_or(project_path);
        match ManagedDevServer::spawn(
            spawn_dir,
            preset.label.clone(),
            &preset.program,
            &preset.args,
            preset.default_port,
            preset.url.clone(),
        ) {
            Ok(server) => {
                let port_hint = server.port.map(|p| format!(" on :{p}")).unwrap_or_default();
                let url_hint = server
                    .url
                    .as_ref()
                    .map(|u| format!(" · {u}"))
                    .unwrap_or_default();
                self.dev_servers.insert(project_path.to_path_buf(), server);
                if save_profile {
                    let profile = SavedLocalhostProfile {
                        label: preset.label.clone(),
                        program: preset.program.clone(),
                        args: preset.args.clone(),
                        port: preset.default_port,
                        working_dir: preset.working_dir.clone(),
                    };
                    self.localhost_profiles
                        .insert(project_path.to_path_buf(), profile.clone());
                    if let Err(err) = save_localhost_profile(project_path, &profile) {
                        self.set_toast(
                            format!(
                                "✓ Started {}{port_hint} (save skipped: {err})",
                                preset.label
                            ),
                            false,
                        );
                        return;
                    }
                }
                self.set_toast(
                    format!("✓ Localhost started: {}{port_hint}{url_hint}", preset.label),
                    false,
                );
            }
            Err(err) => {
                self.set_toast(format!("▲ Failed to start {}: {err}", preset.label), true);
            }
        }
    }

    fn quick_toggle_localhost(&mut self, project: &ProjectInfo) {
        if let Some(mut existing) = self.dev_servers.remove(&project.path) {
            let label = existing.label.clone();
            existing.stop();
            self.set_toast(
                format!("■ Stopped localhost: {} ({label})", project.name),
                false,
            );
            return;
        }
        let chosen = self
            .localhost_profiles
            .get(&project.path)
            .map(SavedLocalhostProfile::to_preset)
            .or_else(|| detect_localhost_presets(&project.path).into_iter().next());
        if let Some(preset) = chosen {
            self.start_localhost_preset(&project.path, &preset, false);
        } else {
            self.open_localhost_overlay(project);
        }
    }

    fn stop_localhost_server(&mut self, project_path: &Path) {
        if let Some(mut existing) = self.dev_servers.remove(project_path) {
            let label = existing.label.clone();
            existing.stop();
            self.set_toast(format!("■ Stopped localhost ({label})"), false);
        } else {
            self.set_toast(
                "No managed localhost server running for this project",
                false,
            );
        }
    }

    pub(super) fn stop_all_dev_servers(&mut self) {
        for (_, mut server) in self.dev_servers.drain() {
            server.stop();
        }
    }

    pub(super) fn poll_dev_servers(&mut self) -> bool {
        let keys: Vec<PathBuf> = self.dev_servers.keys().cloned().collect();
        let mut exited = Vec::new();
        for path in keys {
            if let Some(server) = self.dev_servers.get_mut(&path)
                && let Some(status) = server.poll_exit()
            {
                let status_text = status.to_string();
                exited.push((path, server.label.clone(), status_text));
            }
        }
        let changed = !exited.is_empty();
        for (path, label, status) in exited {
            self.dev_servers.remove(&path);
            self.set_toast(format!("▲ Localhost exited ({label}): {status}"), true);
        }
        changed
            || (matches!(self.overlay, Overlay::Localhost { .. }) && !self.dev_servers.is_empty())
    }

    pub(super) fn clamp_project_selection(&mut self) {
        let indices = self.project_row_indices();
        if indices.is_empty() {
            self.project_table_state.select(None);
            return;
        }
        let current = self.project_table_state.selected().unwrap_or(0);
        if indices.contains(&current) {
            self.project_table_state.select(Some(current));
        } else {
            let snapped = indices
                .iter()
                .copied()
                .find(|&idx| idx >= current)
                .or_else(|| indices.last().copied());
            self.project_table_state.select(snapped);
        }
    }

    pub(super) fn move_project_selection(&mut self, delta: isize) {
        let indices = self.project_row_indices();
        if indices.is_empty() {
            self.project_table_state.select(None);
            return;
        }
        let cur_row = self.project_table_state.selected().unwrap_or(indices[0]);
        let cur_pos = indices
            .iter()
            .position(|&idx| idx >= cur_row)
            .unwrap_or(indices.len() - 1) as isize;
        let next_pos = (cur_pos + delta).clamp(0, (indices.len() - 1) as isize) as usize;
        self.project_table_state.select(Some(indices[next_pos]));
    }

    pub(super) fn select_first_project(&mut self) {
        if let Some(&first) = self.project_row_indices().first() {
            self.project_table_state.select(Some(first));
        }
    }

    pub(super) fn select_last_project(&mut self) {
        if let Some(&last) = self.project_row_indices().last() {
            self.project_table_state.select(Some(last));
        }
    }
}

pub(super) fn handle_overlay_key(app: &mut App, code: KeyCode) -> bool {
    match &mut app.overlay {
        Overlay::InspectProject(project) => match code {
            KeyCode::Char('l') => {
                let p = project.clone();
                app.open_localhost_overlay(&p);
            }
            KeyCode::Char('d') => {
                let p = project.clone();
                app.open_database_config_overlay(&p);
            }
            KeyCode::Esc | KeyCode::Enter | KeyCode::Char('q') => {
                app.overlay = Overlay::None;
            }
            _ => {}
        },
        Overlay::ManageWorkspaces(picker) => {
            let mut picker = picker.clone();
            handle_workspace_picker_key(app, &mut picker, code);
        }
        Overlay::Localhost {
            project_name,
            project_path,
            presets,
            selected,
            custom_input,
            ..
        } => {
            if let Some(buf) = custom_input.as_mut() {
                match code {
                    KeyCode::Esc => {
                        *custom_input = None;
                    }
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    KeyCode::Enter => {
                        let raw = buf.trim().to_string();
                        match parse_command_tokens(&raw) {
                            Ok((program, args)) => {
                                let port = infer_port_from_args(&args);
                                let url = port.map(|p| format!("http://127.0.0.1:{p}"));
                                let preset = LocalhostPreset {
                                    label: format!("Custom ({program})"),
                                    framework: String::from("Custom"),
                                    program,
                                    args,
                                    default_port: port,
                                    url,
                                    working_dir: None,
                                };
                                presets.retain(|p| p.framework != "Custom");
                                presets.insert(0, preset.clone());
                                *selected = 0;
                                *custom_input = None;
                                let path = project_path.clone();
                                app.start_localhost_preset(&path, &preset, true);
                            }
                            Err(err) => {
                                app.set_toast(format!("▲ {err}"), true);
                            }
                        }
                    }
                    KeyCode::Char(ch) if !ch.is_control() => {
                        buf.push(ch);
                    }
                    _ => {}
                }
                return true;
            }
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') if !presets.is_empty() => {
                    *selected = (*selected + 1).min(presets.len() - 1);
                }
                KeyCode::Up | KeyCode::Char('k') if !presets.is_empty() => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if let Some(preset) = presets.get(*selected).cloned() {
                        let path = project_path.clone();
                        app.start_localhost_preset(&path, &preset, true);
                    } else {
                        *custom_input = Some(String::new());
                    }
                }
                KeyCode::Char('e') => {
                    let initial = presets
                        .get(*selected)
                        .map(LocalhostPreset::command_display)
                        .unwrap_or_default();
                    *custom_input = Some(initial);
                }
                KeyCode::Char('x') => {
                    let path = project_path.clone();
                    app.stop_localhost_server(&path);
                }
                KeyCode::Char('o') => {
                    let url = app
                        .dev_servers
                        .get(project_path.as_path())
                        .and_then(|s| s.url.clone())
                        .or_else(|| presets.get(*selected).and_then(|p| p.url.clone()))
                        .or_else(|| {
                            app.dev_servers
                                .get(project_path.as_path())
                                .and_then(|s| s.port)
                                .map(|p| format!("http://127.0.0.1:{p}"))
                        });
                    if let Some(target_url) = url {
                        match open_url_in_browser(&target_url) {
                            Ok(()) => app.set_toast(format!("✓ Opened {target_url}"), false),
                            Err(err) => app.set_toast(format!("▲ {err}"), true),
                        }
                    } else {
                        app.set_toast("No browser URL associated with this preset", false);
                    }
                }
                KeyCode::Char('v') => {
                    if let Some(server) = app.dev_servers.get(project_path.as_path()) {
                        let lines = server.recent_logs();
                        let title = format!("{} · {}", project_name, server.label);
                        let subtitle = server.command_line.clone();
                        let max_scroll = lines.len().saturating_sub(1) as u16;
                        app.overlay = Overlay::LogView {
                            title,
                            subtitle,
                            lines,
                            scroll: max_scroll,
                            return_to: Box::new(app.overlay.clone()),
                        };
                    } else {
                        app.set_toast("Start the server first to inspect live logs", false);
                    }
                }
                _ => {}
            }
        }
        Overlay::DatabaseConfig {
            project_name,
            project_path,
            config,
            selected_field,
            editing,
            pending_env_confirm,
        } => {
            if *pending_env_confirm {
                match code {
                    KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Enter => {
                        *pending_env_confirm = false;
                        let path = project_path.clone();
                        let cfg = config.clone();
                        app.apply_project_db_env(&path, &cfg);
                    }
                    KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                        *pending_env_confirm = false;
                    }
                    _ => {}
                }
                return true;
            }
            if *editing {
                match code {
                    KeyCode::Esc | KeyCode::Enter => {
                        *editing = false;
                    }
                    KeyCode::Backspace => match *selected_field {
                        1 => {
                            config.host.pop();
                        }
                        2 => {
                            let mut s = config.port.map_or_else(String::new, |p| p.to_string());
                            s.pop();
                            config.port = s.parse::<u16>().ok();
                        }
                        3 => {
                            config.database.pop();
                        }
                        4 => {
                            config.username.pop();
                        }
                        _ => {}
                    },
                    KeyCode::Char(ch) if !ch.is_control() => match *selected_field {
                        1 => config.host.push(ch),
                        2 if ch.is_ascii_digit() => {
                            let mut s = config.port.map_or_else(String::new, |p| p.to_string());
                            if s.len() < 5 {
                                s.push(ch);
                                if let Ok(p) = s.parse::<u16>() {
                                    config.port = Some(p);
                                }
                            }
                        }
                        3 => config.database.push(ch),
                        4 => config.username.push(ch),
                        _ => {}
                    },
                    _ => {}
                }
                return true;
            }
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    app.overlay = Overlay::None;
                }
                KeyCode::Down | KeyCode::Char('j') | KeyCode::Tab => {
                    *selected_field = (*selected_field + 1) % 5;
                }
                KeyCode::Up | KeyCode::Char('k') | KeyCode::BackTab => {
                    *selected_field = (*selected_field + 4) % 5;
                }
                KeyCode::Right | KeyCode::Left if *selected_field == 0 => {
                    let forward = matches!(code, KeyCode::Right);
                    cycle_db_config_engine(
                        project_name,
                        app.project_dbs.get(project_path.as_path()),
                        config,
                        forward,
                    );
                }
                KeyCode::Enter | KeyCode::Char(' ') => {
                    if *selected_field == 0 {
                        cycle_db_config_engine(
                            project_name,
                            app.project_dbs.get(project_path.as_path()),
                            config,
                            true,
                        );
                    } else {
                        *editing = true;
                    }
                }
                KeyCode::Char('s') => {
                    let path = project_path.clone();
                    let cfg = config.clone();
                    app.save_project_db_profile(&path, &cfg);
                }
                KeyCode::Char('t') => {
                    let path = project_path.clone();
                    let cfg = config.clone();
                    app.test_project_db(&path, &cfg);
                }
                KeyCode::Char('w') => {
                    *pending_env_confirm = true;
                }
                KeyCode::Char('r') => {
                    let path = project_path.clone();
                    app.db_profiles.remove(&path);
                    if let Some(fresh) = detect_project_db_config(&path) {
                        app.project_dbs.insert(path, fresh.clone());
                        *config = fresh;
                        app.set_toast("✓ Reloaded auto-detected project DB config", false);
                    } else {
                        app.set_toast("No .env / PHP DB config found to reload", false);
                    }
                }
                _ => {}
            }
        }
        _ => return false,
    }
    true
}

pub(super) fn handle_tab_key(app: &mut App, code: KeyCode) -> bool {
    match code {
        KeyCode::Enter => {
            if let Some(project) = app.selected_project() {
                let prefer_git = matches!(
                    app.project_last_sync.get(&project.path),
                    Some(LastProjectSync::Git)
                );
                if prefer_git
                    && let Some(report) = app.project_git_cache.get(&project.path).cloned()
                {
                    let mut state = TableState::default();
                    if !report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::GitSyncDiff {
                        project_path: project.path,
                        report,
                        selected: HashSet::new(),
                        state,
                    };
                } else if let Some((remote, report)) =
                    app.project_sync_cache.get(&project.path).cloned()
                {
                    let mut state = TableState::default();
                    if !report.items.is_empty() {
                        state.select(Some(0));
                    }
                    let filter = default_sync_filter(&report);
                    app.overlay = Overlay::SyncDiff {
                        project_path: project.path,
                        remote,
                        report,
                        selected: HashSet::new(),
                        filter,
                        state,
                    };
                } else if let Some(report) = app.project_git_cache.get(&project.path).cloned() {
                    let mut state = TableState::default();
                    if !report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::GitSyncDiff {
                        project_path: project.path,
                        report,
                        selected: HashSet::new(),
                        state,
                    };
                } else {
                    app.overlay = Overlay::InspectProject(project);
                }
            }
        }
        KeyCode::Char('A') => {
            if let Some(project) = app.selected_project() {
                super::chat_workspace::open_project(app, project.path);
            }
        }
        KeyCode::Char('b') => {
            if let Some(proj) = app.selected_project() {
                app.open_bloat_cleaner(proj.name, proj.path);
            }
        }
        KeyCode::Char('f') => {
            app.open_workspace_picker();
        }
        KeyCode::Char('s') => {
            if let Some(project) = app.selected_project() {
                app.trigger_project_sync(&project);
            }
        }
        KeyCode::Char('g') => {
            if let Some(project) = app.selected_project() {
                app.trigger_git_sync(&project);
            }
        }
        KeyCode::Char('l') => {
            if let Some(project) = app.selected_project() {
                app.open_localhost_overlay(&project);
            }
        }
        KeyCode::Char('L') => {
            if let Some(project) = app.selected_project() {
                app.quick_toggle_localhost(&project);
            }
        }
        KeyCode::Char('d') => {
            if let Some(project) = app.selected_project() {
                app.open_database_config_overlay(&project);
            }
        }
        KeyCode::Char('t') => {
            if let Some(project) = app.selected_project() {
                if let Some(cfg) = app.effective_project_db(&project.path) {
                    app.test_project_db(&project.path, &cfg);
                } else {
                    app.open_database_config_overlay(&project);
                }
            }
        }
        _ => return false,
    }
    true
}
