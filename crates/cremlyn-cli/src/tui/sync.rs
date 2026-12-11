use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::thread;

use anyhow::Result;
use cremlyn_core::{
    GitActionReport, GitSyncItem, GitSyncItemKind, GitSyncReport, HistoryStore, ProjectInfo,
    PullReport, RemoteAuth, RemoteProtocol, RemoteSource, RemoteTarget, ResolvedRemote,
    SyncActivityKind, SyncDiffReport, SyncItem, SyncItemKind, UploadReport,
    add_remote_ignore_pattern, diff_git_repo_with_timestamps, diff_remote, discover_all_remotes,
    discover_project_remote, git_commit_paths, git_pull_repo, git_push_repo, matches_remote_ignore,
    preview_git_file_diff, preview_remote_file_diff, pull_remote_changes, save_remote_link,
    upload_pending,
};
use crossterm::event::KeyCode;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Scrollbar, ScrollbarOrientation,
    ScrollbarState, Table, TableState, Wrap,
};

use super::theme::palette;
use super::{App, Overlay, card_block, centered_fixed_rect, draw_text_viewer_overlay, truncate};
use crate::ui::format_bytes;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProjectSyncBadge {
    Checking,
    Status { pull: usize, push: usize },
    Synced,
    Error,
}

/// Row filter for the `◆ SERVER SYNC` overlay so legacy server-only files can be hidden or acted
/// on separately instead of forcing a pull of the whole remote tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncDiffFilter {
    All,
    PullFirst,
    ServerOnly,
    ToUpload,
}

impl SyncDiffFilter {
    pub(super) fn next(self) -> Self {
        match self {
            Self::All => Self::PullFirst,
            Self::PullFirst => Self::ServerOnly,
            Self::ServerOnly => Self::ToUpload,
            Self::ToUpload => Self::All,
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::All => "ALL",
            Self::PullFirst => "PULL FIRST",
            Self::ServerOnly => "SRV ONLY",
            Self::ToUpload => "TO UPLOAD",
        }
    }

    /// `PullFirst` is deliberately only [`SyncItemKind::RemoteNewer`]: a server copy that is
    /// merely *newer by timestamp* is a real conflict, while a server-only file the local tree
    /// never had must not block an upload.
    pub(super) fn matches(self, kind: SyncItemKind) -> bool {
        match self {
            Self::All => true,
            Self::PullFirst => matches!(kind, SyncItemKind::RemoteNewer),
            Self::ServerOnly => matches!(kind, SyncItemKind::RemoteNew),
            Self::ToUpload => matches!(kind, SyncItemKind::LocalNew | SyncItemKind::LocalNewer),
        }
    }
}

/// Indices into `report.items` that the active filter keeps, so the table view, the row cursor and
/// the bulk actions all stay aligned with what the user can actually see.
pub(super) fn filtered_sync_indices(report: &SyncDiffReport, filter: SyncDiffFilter) -> Vec<usize> {
    report
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| filter.matches(item.kind))
        .map(|(idx, _)| idx)
        .collect()
}

/// Fit footer chips into `budget` characters without losing the important ones.
///
/// `title_bottom` is right-aligned, so an over-long line silently drops its *leftmost* text — which
/// is where the selection/filter hints live. Each chip carries a drop priority (0 = never drop,
/// higher = dropped first), so the filler hints disappear while `[f]`, `[p]`/`[u]` and `[Esc]` stay.
pub(super) fn fit_sync_footer(chips: &[(String, u8)], budget: usize) -> String {
    let mut kept: Vec<(String, u8)> = chips.to_vec();
    loop {
        let joined = kept
            .iter()
            .map(|(text, _)| text.as_str())
            .collect::<Vec<_>>()
            .join(" · ");
        if joined.chars().count() <= budget {
            return joined;
        }
        // Drop the highest-priority-for-dropping chip; bail out when only keepers remain.
        let victim = kept
            .iter()
            .enumerate()
            .filter(|(_, (_, priority))| *priority > 0)
            .max_by_key(|(_, (_, priority))| *priority)
            .map(|(idx, _)| idx);
        let Some(idx) = victim else {
            return joined;
        };
        kept.remove(idx);
    }
}

/// Filter a freshly opened sync overlay starts on.
///
/// A cPanel/Linux server usually carries hundreds of files the local project never had (legacy
/// assets, uploads, vendor trees that only exist remotely). Dumping those as `SRV NEW` rows buries
/// the handful of files the user actually changed, so when there is nothing to pull but something
/// to push, open on `TO UPLOAD`. A real conflict (`srv-mod`) always opens on `ALL` so it cannot be
/// missed, and when there is nothing to push there is nothing to hide.
pub(super) fn default_sync_filter(report: &SyncDiffReport) -> SyncDiffFilter {
    if report.remote_newer_count > 0 {
        SyncDiffFilter::All
    } else if report.pending_upload_count() > 0 {
        SyncDiffFilter::ToUpload
    } else {
        SyncDiffFilter::All
    }
}

/// Narrow a report to the rows the user is currently acting on: the filtered rows, intersected
/// with an explicit selection when there is one. This is what makes `[f] SRV ONLY` + `[p]` pull
/// only those files instead of the whole remote tree.
pub(super) fn scoped_sync_report(
    report: &SyncDiffReport,
    visible: &[usize],
    selected: &HashSet<String>,
) -> SyncDiffReport {
    let scope: HashSet<String> = visible
        .iter()
        .filter_map(|idx| report.items.get(*idx))
        .map(|item| item.relative_path.clone())
        .filter(|path| selected.is_empty() || selected.contains(path))
        .collect();
    report.filter_paths(&scope)
}

#[derive(Debug, Clone)]
pub(super) enum ProjectGitBadge {
    Checking,
    Status {
        branch: String,
        conflicts: usize,
        behind: usize,
        ahead: usize,
        dirty: usize,
    },
    Error,
}

impl ProjectGitBadge {
    pub(super) fn from_report(report: &GitSyncReport) -> Self {
        Self::Status {
            branch: report.branch.clone(),
            conflicts: report.conflict_count,
            behind: report.behind_commits,
            ahead: report.ahead_commits,
            dirty: report.local_dirty_count(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum LastProjectSync {
    Remote,
    Git,
}

pub(super) enum SyncWorkerMsg {
    Diff {
        project_path: PathBuf,
        remote: Box<ResolvedRemote>,
        result: std::result::Result<Box<SyncDiffReport>, String>,
    },
    Upload {
        project_path: PathBuf,
        target_uri: String,
        result: std::result::Result<UploadReport, String>,
    },
    Pull {
        project_path: PathBuf,
        target_uri: String,
        result: std::result::Result<PullReport, String>,
    },
    GitDiff {
        project_path: PathBuf,
        result: std::result::Result<Box<GitSyncReport>, String>,
    },
    GitAction {
        project_path: PathBuf,
        reopen_modal: bool,
        result: std::result::Result<GitActionReport, String>,
        refreshed: Option<Box<GitSyncReport>>,
    },
    FileDiff {
        title: String,
        subtitle: String,
        return_to: Box<Overlay>,
        result: std::result::Result<String, String>,
    },
}

fn sync_verify_batch_len(items: &[SyncItem]) -> usize {
    let mut bytes = 0u64;
    let mut count = 0;
    for item in items.iter().take(32) {
        let next = item.remote_size.unwrap_or(0);
        if count > 0 && bytes.saturating_add(next) > 6 * 1024 * 1024 {
            break;
        }
        bytes = bytes.saturating_add(next);
        count += 1;
    }
    count
}

pub(super) struct SyncVerification {
    pub(super) project_path: PathBuf,
    pub(super) items: Vec<SyncItem>,
    pub(super) identical: HashSet<String>,
    pub(super) done: usize,
    pub(super) total: usize,
    pub(super) cache_error: Option<String>,
}

fn parse_remote_uri(raw: &str, project_path: &std::path::Path) -> Result<ResolvedRemote, String> {
    let trimmed = raw.trim();
    let (protocol, rest) = if let Some(r) = trimmed.strip_prefix("sftp://") {
        (RemoteProtocol::Sftp, r)
    } else if let Some(r) = trimmed.strip_prefix("ftps://") {
        (RemoteProtocol::Ftps, r)
    } else if let Some(r) = trimmed.strip_prefix("ftp://") {
        (RemoteProtocol::Ftp, r)
    } else {
        return Err(String::from(
            "URI must start with sftp://, ftps://, or ftp://",
        ));
    };

    let (authority, path_part) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (username, host_port) = match authority.rsplit_once('@') {
        Some((u, hp)) => (u.trim().to_string(), hp.trim()),
        None => (std::env::var("USER").unwrap_or_default(), authority.trim()),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if !p.is_empty() => {
            let parsed_port = p
                .parse::<u16>()
                .map_err(|_| format!("invalid port `{p}`"))?;
            (h.trim().to_string(), parsed_port)
        }
        _ => (host_port.to_string(), protocol.default_port()),
    };

    if host.is_empty() {
        return Err(String::from("missing hostname in URI"));
    }

    let remote_path = if path_part.is_empty() {
        String::from("/")
    } else {
        path_part.trim_end_matches('/').to_string()
    };
    let remote_path = if remote_path.is_empty() {
        String::from("/")
    } else {
        remote_path
    };

    let canonical_local =
        std::fs::canonicalize(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    let name = format!("{host}:{remote_path}");
    let id = format!(
        "cremlyn:{}:{}:{}:{}",
        protocol.label(),
        host,
        port,
        canonical_local.display()
    );

    Ok(ResolvedRemote {
        target: RemoteTarget {
            id,
            name,
            source: RemoteSource::CremlynConfig,
            protocol,
            host,
            port,
            username,
            remote_path,
            local_path: Some(canonical_local),
            private_key_path: None,
            ignore_patterns: Vec::new(),
            has_saved_password: false,
            requires_password_prompt: protocol != RemoteProtocol::Sftp,
        },
        auth: RemoteAuth::default(),
    })
}

/// Remove actually transferred files from the cached project diff so partial pulls/uploads
/// never keep completed items stuck in the modal list.
pub(super) fn prune_synced_paths_from_cache(
    cache: &mut HashMap<PathBuf, (ResolvedRemote, SyncDiffReport)>,
    project_path: &Path,
    synced_paths: &[String],
) -> ProjectSyncBadge {
    let Some((_, cached)) = cache.get_mut(project_path) else {
        return ProjectSyncBadge::Synced;
    };
    if !synced_paths.is_empty() {
        let done: HashSet<&str> = synced_paths.iter().map(String::as_str).collect();
        let before = cached.items.len();
        cached
            .items
            .retain(|i| !done.contains(i.relative_path.as_str()));
        let removed = before.saturating_sub(cached.items.len());
        recompute_sync_diff_counts(cached);
        cached.unchanged_count = cached.unchanged_count.saturating_add(removed);
    }
    let pull = cached.pending_pull_count();
    let push = cached.pending_upload_count();
    if pull > 0 || push > 0 {
        ProjectSyncBadge::Status { pull, push }
    } else {
        ProjectSyncBadge::Synced
    }
}

fn recompute_sync_diff_counts(report: &mut SyncDiffReport) {
    report.remote_newer_count = 0;
    report.remote_new_count = 0;
    report.local_new_count = 0;
    report.local_newer_count = 0;
    report.upload_bytes = 0;
    report.pull_bytes = 0;
    for item in &report.items {
        match item.kind {
            SyncItemKind::RemoteNewer => {
                report.remote_newer_count += 1;
                report.pull_bytes = report
                    .pull_bytes
                    .saturating_add(item.remote_size.unwrap_or(0));
            }
            SyncItemKind::RemoteNew => {
                report.remote_new_count += 1;
                report.pull_bytes = report
                    .pull_bytes
                    .saturating_add(item.remote_size.unwrap_or(0));
            }
            SyncItemKind::LocalNew => {
                report.local_new_count += 1;
                report.upload_bytes = report
                    .upload_bytes
                    .saturating_add(item.local_size.unwrap_or(0));
            }
            SyncItemKind::LocalNewer => {
                report.local_newer_count += 1;
                report.upload_bytes = report
                    .upload_bytes
                    .saturating_add(item.local_size.unwrap_or(0));
            }
        }
    }
}

/// Everything the sync overlay needs about the user's current view, so the draw fn stays within
/// clippy's argument budget as filters and error counts get added.
pub(super) struct SyncDiffView<'a> {
    pub(super) selected: &'a HashSet<String>,
    pub(super) filter: SyncDiffFilter,
    pub(super) error_count: usize,
    pub(super) progress: Option<(usize, usize)>,
}

/// Third summary line: what the filter is showing, and how much it is hiding.
///
/// Without this the overlay looks broken — 344 `SRV NEW` rows are simply *absent* with no
/// explanation, and the right-aligned footer can trim the `[f]` hint.
fn filter_line(report: &SyncDiffReport, filter: SyncDiffFilter, visible: usize) -> Line<'static> {
    let hidden = report.items.len().saturating_sub(visible);
    let mut spans = vec![
        Span::styled("  FILTER  ", Style::default().fg(palette().sage)),
        Span::styled(
            filter.label().to_string(),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().sage)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("  showing {visible}/{}", report.items.len()),
            Style::default().fg(palette().mint),
        ),
    ];
    if hidden > 0 {
        spans.push(Span::styled(
            format!(" · {hidden} hidden"),
            Style::default().fg(palette().amber),
        ));
    }
    spans.push(Span::styled(
        " · [f] cycle · [a] select all",
        Style::default().fg(palette().sage),
    ));
    Line::from(spans)
}

fn format_sync_timestamp(epoch: Option<i64>) -> String {
    epoch
        .and_then(|seconds| chrono::DateTime::from_timestamp(seconds, 0))
        .map_or_else(
            || String::from("—"),
            |time| time.format("%Y-%m-%d %H:%M:%S").to_string(),
        )
}

fn sync_timestamps(
    local: Option<i64>,
    other: Option<i64>,
    other_label: &str,
    wide: bool,
) -> Line<'static> {
    let muted = Style::default().fg(palette().sage);
    let newer = Style::default()
        .fg(palette().mint)
        .add_modifier(Modifier::BOLD);
    if wide {
        let local_style = if local > other { newer } else { muted };
        let other_style = if other > local { newer } else { muted };
        return Line::from(vec![
            Span::styled(format!("{:<19}", format_sync_timestamp(local)), local_style),
            Span::styled(" / ", muted),
            Span::styled(format_sync_timestamp(other), other_style),
        ]);
    }
    match (local, other) {
        (None, None) => Line::styled("—", muted),
        (Some(left), Some(right)) if left == right => {
            Line::styled(format!("=   {}", format_sync_timestamp(local)), muted)
        }
        _ => {
            let (label, time) = if local > other {
                ("LOC", local)
            } else {
                (other_label, other)
            };
            Line::styled(format!("{label:<3} {}", format_sync_timestamp(time)), newer)
        }
    }
}

fn sync_table_area(area: Rect, rows: usize) -> Rect {
    let reserve = area.height > 1 && rows > usize::from(area.height - 1);
    Rect {
        width: area.width.saturating_sub(u16::from(reserve)),
        ..area
    }
}

fn render_sync_scroll_indicator(
    frame: &mut Frame<'_>,
    area: Rect,
    offset: usize,
    visible_rows: usize,
    total_rows: usize,
) {
    if total_rows <= visible_rows || visible_rows == 0 || area.width == 0 {
        return;
    }
    let track = Rect::new(
        area.x,
        area.y.saturating_add(1),
        area.width,
        area.height - 1,
    );
    let scrollbar = Scrollbar::new(ScrollbarOrientation::VerticalRight)
        .begin_symbol(None)
        .end_symbol(None)
        .track_symbol(Some("│"))
        .thumb_symbol("▐")
        .track_style(Style::default().fg(palette().sage))
        .thumb_style(Style::default().fg(palette().mint));
    let scroll_range = total_rows - visible_rows;
    let mut scroll = ScrollbarState::new(scroll_range + 1)
        .position(offset.min(scroll_range))
        .viewport_content_length(visible_rows);
    frame.render_stateful_widget(scrollbar, track, &mut scroll);
}

fn move_sync_viewport(state: &mut TableState, len: usize, code: KeyCode) {
    if len == 0 {
        return;
    }
    let current = state.selected().unwrap_or(0);
    let row = match code {
        KeyCode::Home => 0,
        KeyCode::End => len - 1,
        KeyCode::PageUp => current.saturating_sub(10),
        KeyCode::PageDown => current.saturating_add(10).min(len - 1),
        _ => return,
    };
    state.select(Some(row));
}

pub(super) fn draw_sync_diff_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    remote: &ResolvedRemote,
    report: &SyncDiffReport,
    view: SyncDiffView<'_>,
    state: &mut TableState,
) {
    let SyncDiffView {
        selected,
        filter,
        error_count,
        progress,
    } = view;
    let popup = centered_fixed_rect(116, 24, area);
    frame.render_widget(Clear, popup);

    let visible = filtered_sync_indices(report, filter);
    let visible_set: HashSet<usize> = visible.iter().copied().collect();
    let pending_pull = report.pending_pull_count();
    let pending_push = report.pending_upload_count();
    // Counts must reflect the active filter: the footer used to promise "pull (344)" while `[p]`
    // only acted on the filtered rows.
    let in_scope = |idx: usize, path: &str| {
        visible_set.contains(&idx) && (selected.is_empty() || selected.contains(path))
    };
    let sel_pull = report
        .items
        .iter()
        .enumerate()
        .filter(|(idx, i)| {
            in_scope(*idx, &i.relative_path)
                && matches!(i.kind, SyncItemKind::RemoteNew | SyncItemKind::RemoteNewer)
        })
        .count();
    let sel_push = report
        .items
        .iter()
        .enumerate()
        .filter(|(idx, i)| {
            in_scope(*idx, &i.relative_path)
                && matches!(i.kind, SyncItemKind::LocalNew | SyncItemKind::LocalNewer)
        })
        .count();
    let has_server_conflicts = report.remote_newer_count > 0;
    let badge = if has_server_conflicts {
        Span::styled(
            format!(" ↓ {pending_pull} POSSIBLE · REVIEW FIRST "),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else if pending_push > 0 && pending_pull > 0 {
        Span::styled(
            format!(" ↑ {pending_push} TO UPLOAD · ↓ {pending_pull} SRV-ONLY "),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )
    } else if pending_push > 0 {
        Span::styled(
            format!(" ↑ {pending_push} UNUPLOADED "),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )
    } else if pending_pull > 0 {
        Span::styled(
            format!(" ↓ {pending_pull} SERVER-ONLY "),
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " ✓ IN SYNC ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        )
    };

    let mut title_spans = vec![
        Span::styled(
            format!(" ◆ SERVER SYNC · {} ", truncate(&remote.target.name, 20)),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        badge,
    ];
    if filter != SyncDiffFilter::All {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(
                " ⧩ {} {}/{} ",
                filter.label(),
                visible.len(),
                report.items.len()
            ),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().sage)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !selected.is_empty() {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(" ✓ {} SELECTED ", selected.len()),
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let title = Line::from(title_spans);

    let mut chips: Vec<(String, u8)> = Vec::new();
    if !report.items.is_empty() {
        chips.push((String::from("[Space] pick"), 4));
        chips.push((String::from("[a] all"), 5));
        chips.push((format!("[f] {}", filter.label()), 0));
        chips.push((String::from("[d] diff"), 3));
        chips.push((String::from("[i] ignore"), 2));
    }
    if error_count > 0 {
        chips.push((format!("[e] {error_count} err"), 0));
    }
    if sel_pull > 0 {
        let lbl = if selected.is_empty() {
            format!("[p] pull ({sel_pull})")
        } else {
            format!("[p] pull ({sel_pull} sel)")
        };
        chips.push((lbl, 0));
    }
    if sel_push > 0 {
        let lbl = if selected.is_empty() {
            format!("[u] upload ({sel_push})")
        } else {
            format!("[u] upload ({sel_push} sel)")
        };
        chips.push((lbl, 0));
    }
    chips.push((String::from("[r] recheck"), 1));
    if report.protocol == RemoteProtocol::Sftp {
        chips.push((String::from("[R] full"), 0));
    }
    chips.push((String::from("[Esc]"), 0));
    let footer = Line::from(vec![Span::styled(
        format!(
            " {} ",
            fit_sync_footer(&chips, usize::from(popup.width.saturating_sub(6)))
        ),
        Style::default().fg(palette().sage),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if has_server_conflicts {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(4), Constraint::Min(4)])
        .split(inner);

    let target_uri = format!(
        "{}://{}@{}:{}{}",
        report.protocol.label(),
        remote.target.username,
        report.host,
        remote.target.port,
        report.remote_path
    );
    let ignore_note = if remote.target.ignore_patterns.is_empty() {
        String::new()
    } else {
        format!(" · {} ignores", remote.target.ignore_patterns.len())
    };
    let summary = vec![
        Line::from(vec![
            Span::styled("  REMOTE  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&target_uri, 46),
                Style::default().fg(palette().mint),
            ),
            Span::styled(
                format!(
                    "  ({} · {} srv{ignore_note})",
                    remote.target.source.label(),
                    report.remote_file_count
                ),
                Style::default().fg(palette().sage),
            ),
        ]),
        Line::from(vec![
            Span::styled("  DIFF    ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("↓{} srv-mod", report.remote_newer_count),
                Style::default()
                    .fg(if report.remote_newer_count > 0 {
                        palette().coral
                    } else {
                        palette().sage
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↓{} srv-new", report.remote_new_count),
                Style::default().fg(if report.remote_new_count > 0 {
                    palette().mint
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↑{} loc-new", report.local_new_count),
                Style::default().fg(if report.local_new_count > 0 {
                    palette().butter
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↑{} loc-mod", report.local_newer_count),
                Style::default().fg(if report.local_newer_count > 0 {
                    palette().amber
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("{} same", report.unchanged_count),
                Style::default().fg(palette().sage),
            ),
        ]),
        filter_line(report, filter, visible.len()),
        Line::from(Span::styled(
            progress.map_or_else(
                || "  MOD can be timestamp-only; use [d] to compare before syncing.".to_string(),
                |(done, total)| {
                    format!(
                        "  Checking identical files: {done}/{total} · list updates automatically"
                    )
                },
            ),
            Style::default().fg(palette().amber),
        )),
    ];
    frame.render_widget(Paragraph::new(summary), chunks[0]);

    if report.items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  ✓ Local project and remote server are completely in sync!",
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                )),
            ]),
            chunks[1],
        );
        return;
    }

    if visible.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    format!(
                        "  No rows match `{}` — press [f] to cycle the filter.",
                        filter.label()
                    ),
                    Style::default()
                        .fg(palette().sage)
                        .add_modifier(Modifier::BOLD),
                )),
            ]),
            chunks[1],
        );
        return;
    }

    let table_area = sync_table_area(chunks[1], visible.len());
    let wide = table_area.width >= 100;
    let date_width = if wide { 41 } else { 23 };
    let size_width = if wide { 18 } else { 12 };
    let path_width = usize::from(
        table_area
            .width
            .saturating_sub(4 + 11 + date_width + size_width + 5),
    );
    let rows: Vec<Row<'_>> = visible
        .iter()
        .filter_map(|idx| report.items.get(*idx))
        .map(|item| {
            let (tag, color) = match item.kind {
                SyncItemKind::RemoteNewer => (" ↓ SRV MOD", palette().coral),
                SyncItemKind::RemoteNew => (" ↓ SRV NEW", palette().mint),
                SyncItemKind::LocalNew => (" ↑ LOC NEW", palette().butter),
                SyncItemKind::LocalNewer => (" ↑ LOC MOD", palette().amber),
            };
            let size_str = match (item.local_size, item.remote_size) {
                (Some(l), None) => format_bytes(l),
                (Some(l), Some(r)) if l == r => format!("{} (check)", format_bytes(l)),
                (Some(l), Some(r)) => {
                    let ls = format_bytes(l);
                    let rs = format_bytes(r);
                    if ls == rs {
                        let delta = (l as i128) - (r as i128);
                        format!("{ls} ({delta:+} B)")
                    } else {
                        format!("{ls} / {rs}")
                    }
                }
                (None, Some(r)) => format_bytes(r),
                (None, None) => String::from("—"),
            };
            let (chk_text, chk_color) = if selected.contains(&item.relative_path) {
                ("[✓]", palette().mint)
            } else if selected.is_empty() {
                (" · ", palette().sage)
            } else {
                ("[ ]", palette().sage)
            };
            Row::new(vec![
                Cell::from(chk_text)
                    .style(Style::default().fg(chk_color).add_modifier(Modifier::BOLD)),
                Cell::from(tag).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Cell::from(truncate(&item.relative_path, path_width.max(1))).style(
                    Style::default().fg(if matches!(item.kind, SyncItemKind::RemoteNewer) {
                        palette().coral
                    } else {
                        palette().butter
                    }),
                ),
                Cell::from(size_str).style(Style::default().fg(palette().sage)),
                Cell::from(sync_timestamps(
                    item.local_mtime,
                    item.remote_mtime,
                    "SRV",
                    wide,
                )),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("SEL"),
        Cell::from("  CHANGE"),
        Cell::from("FILE PATH"),
        Cell::from("LOCAL / SRV"),
        Cell::from(if wide {
            "LOC UTC             / SRV UTC"
        } else {
            "NEWEST UTC"
        }),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(4),
            Constraint::Length(11),
            Constraint::Min(8),
            Constraint::Length(size_width),
            Constraint::Length(date_width),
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
    frame.render_stateful_widget(table, table_area, state);
    render_sync_scroll_indicator(
        frame,
        chunks[1],
        state.offset(),
        usize::from(table_area.height.saturating_sub(1)),
        visible.len(),
    );
}

pub(super) fn draw_sync_errors_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    target_name: &str,
    errors: &[String],
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(92, 22, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(
            format!(" ◆ SYNC ERRORS · {} ", truncate(target_name, 20)),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        Span::styled(
            format!(" {} FILE(S) NOT TRANSFERRED ", errors.len()),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ),
    ]);
    let footer = Line::from(vec![Span::styled(
        " [j/k] scroll · [Esc] back ",
        Style::default().fg(palette().sage),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().coral))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(2), Constraint::Min(3)])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::from(Span::styled(
            "  Files that failed to transfer. They stay listed in the sync overlay; nothing was deleted.",
            Style::default().fg(palette().sage),
        ))),
        chunks[0],
    );

    let rows: Vec<Row<'_>> = errors
        .iter()
        .enumerate()
        .map(|(idx, err)| {
            Row::new(vec![
                Cell::from(format!("{:>3}", idx + 1)).style(Style::default().fg(palette().sage)),
                Cell::from(truncate(err, 84)).style(Style::default().fg(palette().butter)),
            ])
        })
        .collect();

    let table = Table::new(rows, [Constraint::Length(4), Constraint::Min(40)])
        .row_highlight_style(
            Style::default()
                .bg(palette().forest)
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )
        .highlight_symbol("▸");
    frame.render_stateful_widget(table, chunks[1], state);
}

pub(super) fn draw_confirm_upload_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    remote: &ResolvedRemote,
    report: &SyncDiffReport,
) {
    let popup = centered_fixed_rect(70, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ▲ CONFIRM SERVER UPLOAD ",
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

    let count = report.pending_upload_count();
    let warn_line = if report.remote_newer_count > 0 {
        Line::from(Span::styled(
            format!(
                "▲ {} file(s) newer on server (pull with [p] first; server-newer files are skipped).",
                report.remote_newer_count
            ),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ))
    } else if report.remote_new_count > 0 {
        Line::from(Span::styled(
            format!(
                "{} server-only file(s) remain untouched remotely; only local changes upload.",
                report.remote_new_count
            ),
            Style::default().fg(palette().sage),
        ))
    } else {
        Line::from(Span::styled(
            "Only new & locally-modified files are uploaded; remote files are never deleted.",
            Style::default().fg(palette().sage),
        ))
    };

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Upload ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{count} file(s) ({})", format_bytes(report.upload_bytes)),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{}://{}{}",
                    remote.target.protocol.label(),
                    remote.target.host,
                    remote.target.remote_path
                ),
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(palette().sage)),
        ]),
        warn_line,
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Upload Now    ", Style::default().fg(palette().butter)),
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

pub(super) fn draw_confirm_pull_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    remote: &ResolvedRemote,
    report: &SyncDiffReport,
) {
    let popup = centered_fixed_rect(70, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ◆ CONFIRM PULL FROM SERVER ",
        Style::default()
            .fg(palette().forest)
            .bg(palette().mint)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().mint))
        .style(Style::default().bg(palette().canvas))
        .title(title);

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let count = report.pending_pull_count();
    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Pull ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{count} file(s) ({} · {} new, {} newer)",
                    format_bytes(report.pull_bytes),
                    report.remote_new_count,
                    report.remote_newer_count
                ),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" from ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{}://{}",
                    remote.target.protocol.label(),
                    remote.target.host
                ),
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(palette().sage)),
        ]),
        Line::from(Span::styled(
            "Downloads colleague/server updates to local; local-only files are never deleted.",
            Style::default().fg(palette().sage),
        )),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Pull to Local    ", Style::default().fg(palette().butter)),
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

pub(super) fn draw_git_sync_diff_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    report: &GitSyncReport,
    selected: &HashSet<String>,
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(116, 24, area);
    frame.render_widget(Clear, popup);

    let needs_pull = report.needs_pull_first();
    let local_dirty = report.local_dirty_count();
    let sel_dirty = if selected.is_empty() {
        local_dirty
    } else {
        report
            .items
            .iter()
            .filter(|i| {
                selected.contains(&i.relative_path)
                    && matches!(
                        i.kind,
                        GitSyncItemKind::LocalNew
                            | GitSyncItemKind::LocalModified
                            | GitSyncItemKind::LocalDeleted
                    )
            })
            .count()
    };
    let badge = if report.conflict_count > 0 {
        Span::styled(
            format!(" ! {} CONFLICT · PULL FIRST ", report.conflict_count),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else if report.behind_commits > 0 {
        Span::styled(
            format!(" ↓ {} BEHIND · PULL FIRST ", report.behind_commits),
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else if local_dirty > 0 || report.ahead_commits > 0 {
        let label = match (local_dirty, report.ahead_commits) {
            (d, 0) => format!(" ↑ {d} LOCAL CHANGES "),
            (0, a) => format!(" ↑ {a} TO PUSH "),
            (d, a) => format!(" ↑ {a} AHEAD · {d} DIRTY "),
        };
        Span::styled(
            label,
            Style::default()
                .fg(palette().canvas)
                .bg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            " ✓ IN SYNC ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        )
    };

    let mut title_spans = vec![
        Span::styled(
            format!(" ◆ GIT SYNC · {} ", truncate(&report.repo_name, 20)),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::raw(" "),
        badge,
    ];
    if !selected.is_empty() {
        title_spans.push(Span::raw(" "));
        title_spans.push(Span::styled(
            format!(" ✓ {} SELECTED ", selected.len()),
            Style::default()
                .fg(palette().forest)
                .bg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ));
    }
    let title = Line::from(title_spans);

    let mut actions = Vec::new();
    if !report.items.is_empty() {
        actions.push(String::from("[Space] sel"));
        actions.push(String::from("[d/↵] diff"));
    }
    if needs_pull {
        actions.push(format!(
            "[p] pull ({})",
            report.behind_commits.max(report.conflict_count)
        ));
    }
    if sel_dirty > 0 {
        let lbl = if selected.is_empty() {
            format!("[c] commit ({sel_dirty})")
        } else {
            format!("[c] commit ({sel_dirty} sel)")
        };
        actions.push(lbl);
    }
    if report.ahead_commits > 0 {
        actions.push(format!("[u] push ({})", report.ahead_commits));
    }
    actions.push(String::from("[r] fetch"));
    actions.push(String::from("[Esc] close"));
    let footer = Line::from(vec![Span::styled(
        format!(" {} ", actions.join(" · ")),
        Style::default().fg(palette().sage),
    )]);

    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if needs_pull {
            palette().coral
        } else {
            palette().butter
        }))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let header_rows = if report.fetch_warning.is_some() { 4 } else { 3 };
    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(header_rows), Constraint::Min(4)])
        .split(inner);

    let upstream_label = report.upstream.as_deref().unwrap_or("no upstream");
    let remote_suffix = report
        .remote_url
        .as_deref()
        .map(|u| format!(" · {}", truncate(u, 36)))
        .unwrap_or_default();
    let mut summary = vec![
        Line::from(vec![
            Span::styled("  BRANCH  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&report.branch, 18),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" -> ", Style::default().fg(palette().border)),
            Span::styled(
                truncate(upstream_label, 20),
                Style::default().fg(palette().mint),
            ),
            Span::styled(
                format!(
                    "  (↑{} ↓{}{remote_suffix})",
                    report.ahead_commits, report.behind_commits
                ),
                Style::default().fg(palette().sage),
            ),
        ]),
        Line::from(vec![
            Span::styled("  DIFF    ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("!{} conf", report.conflict_count),
                Style::default()
                    .fg(if report.conflict_count > 0 {
                        palette().coral
                    } else {
                        palette().sage
                    })
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↓{} rem-mod", report.remote_modified_count),
                Style::default().fg(if report.remote_modified_count > 0 {
                    palette().coral
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↓{} rem-new", report.remote_new_count),
                Style::default().fg(if report.remote_new_count > 0 {
                    palette().mint
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↑{} loc-new", report.local_new_count),
                Style::default().fg(if report.local_new_count > 0 {
                    palette().butter
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↑{} loc-mod", report.local_modified_count),
                Style::default().fg(if report.local_modified_count > 0 {
                    palette().amber
                } else {
                    palette().sage
                }),
            ),
            Span::styled(" · ", Style::default().fg(palette().border)),
            Span::styled(
                format!("↑{} push", report.local_committed_count),
                Style::default().fg(if report.local_committed_count > 0 {
                    palette().butter
                } else {
                    palette().sage
                }),
            ),
        ]),
    ];
    if let Some(ref warn) = report.fetch_warning {
        summary.push(Line::from(vec![
            Span::styled("  WARN    ", Style::default().fg(palette().amber)),
            Span::styled(truncate(warn, 72), Style::default().fg(palette().amber)),
        ]));
    }
    summary.push(Line::raw(""));
    frame.render_widget(Paragraph::new(summary), chunks[0]);

    if report.items.is_empty() {
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  ✓ Working tree is clean and in sync with upstream!",
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                )),
            ]),
            chunks[1],
        );
        return;
    }

    let table_area = sync_table_area(chunks[1], report.items.len());
    let wide = table_area.width >= 100;
    let date_width = if wide { 41 } else { 23 };
    let detail_width = if wide { 18 } else { 12 };
    let path_width = usize::from(
        table_area
            .width
            .saturating_sub(4 + 12 + date_width + detail_width + 5),
    );
    let rows: Vec<Row<'_>> = report
        .items
        .iter()
        .map(|item| {
            let (tag, color) = match item.kind {
                GitSyncItemKind::Conflict => (" ! CONFLICT", palette().coral),
                GitSyncItemKind::RemoteModified => (" ↓ REM MOD ", palette().coral),
                GitSyncItemKind::RemoteNew => (" ↓ REM NEW ", palette().mint),
                GitSyncItemKind::RemoteDeleted => (" ↓ REM DEL ", palette().coral),
                GitSyncItemKind::LocalNew => (" ↑ LOC NEW ", palette().butter),
                GitSyncItemKind::LocalModified => (" ↑ LOC MOD ", palette().amber),
                GitSyncItemKind::LocalDeleted => (" ↑ LOC DEL ", palette().amber),
                GitSyncItemKind::LocalCommitted => (" ↑ PUSH RDY", palette().butter),
            };
            let path_color = if matches!(
                item.kind,
                GitSyncItemKind::Conflict
                    | GitSyncItemKind::RemoteModified
                    | GitSyncItemKind::RemoteDeleted
            ) {
                palette().coral
            } else {
                palette().butter
            };
            let (chk_text, chk_color) = if selected.contains(&item.relative_path) {
                ("[✓]", palette().mint)
            } else if selected.is_empty() {
                (" · ", palette().sage)
            } else {
                ("[ ]", palette().sage)
            };
            Row::new(vec![
                Cell::from(chk_text)
                    .style(Style::default().fg(chk_color).add_modifier(Modifier::BOLD)),
                Cell::from(tag).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                Cell::from(truncate(&item.relative_path, path_width.max(1)))
                    .style(Style::default().fg(path_color)),
                Cell::from(truncate(&item.detail, usize::from(detail_width)))
                    .style(Style::default().fg(palette().sage)),
                Cell::from(sync_timestamps(
                    item.local_changed_at,
                    item.upstream_changed_at,
                    "UP",
                    wide,
                )),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("SEL"),
        Cell::from("  CHANGE"),
        Cell::from("FILE PATH"),
        Cell::from("STATUS"),
        Cell::from(if wide {
            "LOC UTC             / UP UTC"
        } else {
            "NEWEST UTC"
        }),
    ])
    .style(
        Style::default()
            .fg(palette().sage)
            .add_modifier(Modifier::BOLD),
    );

    let table = Table::new(
        rows,
        [
            Constraint::Length(4),
            Constraint::Length(12),
            Constraint::Min(8),
            Constraint::Length(detail_width),
            Constraint::Length(date_width),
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
    frame.render_stateful_widget(table, table_area, state);
    render_sync_scroll_indicator(
        frame,
        chunks[1],
        state.offset(),
        usize::from(table_area.height.saturating_sub(1)),
        report.items.len(),
    );
}

pub(super) fn draw_confirm_git_pull_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    report: &GitSyncReport,
) {
    let popup = centered_fixed_rect(72, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ◆ CONFIRM GIT PULL ",
        Style::default()
            .fg(palette().forest)
            .bg(palette().mint)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if report.conflict_count > 0 {
            palette().coral
        } else {
            palette().mint
        }))
        .style(Style::default().bg(palette().canvas))
        .title(title);

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let upstream = report.upstream.as_deref().unwrap_or("upstream");
    let warn_line = if report.conflict_count > 0 {
        Line::from(Span::styled(
            format!(
                "▲ {} file(s) changed both locally & on upstream — Git may pause for conflict resolution.",
                report.conflict_count
            ),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ))
    } else if report.local_dirty_count() > 0 {
        Line::from(Span::styled(
            format!(
                "▲ {} uncommitted local file(s) present; Git will refuse to overwrite dirty overlapping files.",
                report.local_dirty_count()
            ),
            Style::default().fg(palette().amber),
        ))
    } else {
        Line::from(Span::styled(
            "Runs `git pull --no-edit` cleanly without force or destructive resets.",
            Style::default().fg(palette().sage),
        ))
    };

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Pull ", Style::default().fg(palette().sage)),
            Span::styled(
                format!(
                    "{} commit(s) ({} incoming file(s))",
                    report.behind_commits,
                    report.remote_change_count() + report.conflict_count
                ),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" from ", Style::default().fg(palette().sage)),
            Span::styled(
                upstream,
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(palette().sage)),
        ]),
        warn_line,
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Pull Now    ", Style::default().fg(palette().butter)),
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

pub(super) fn draw_confirm_git_push_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    report: &GitSyncReport,
) {
    let popup = centered_fixed_rect(72, 11, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ▲ CONFIRM GIT PUSH ",
        Style::default()
            .fg(palette().canvas)
            .bg(palette().amber)
            .add_modifier(Modifier::BOLD),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(if report.needs_pull_first() {
            palette().coral
        } else {
            palette().amber
        }))
        .style(Style::default().bg(palette().canvas))
        .title(title);

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let upstream = report.upstream.as_deref().unwrap_or("upstream");
    let warn_line = if report.needs_pull_first() {
        Line::from(Span::styled(
            format!(
                "▲ Upstream is {} commit(s) ahead ({} conflict(s)) — pull with [p] first!",
                report.behind_commits, report.conflict_count
            ),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ))
    } else {
        Line::from(Span::styled(
            "Runs standard `git push` (never `--force`).",
            Style::default().fg(palette().sage),
        ))
    };

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("Push ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("{} commit(s)", report.ahead_commits),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" from ", Style::default().fg(palette().sage)),
            Span::styled(
                &report.branch,
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" to ", Style::default().fg(palette().sage)),
            Span::styled(
                upstream,
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("?", Style::default().fg(palette().sage)),
        ]),
        warn_line,
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                " Enter / y ",
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(" Push Now    ", Style::default().fg(palette().butter)),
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

pub(super) fn draw_git_commit_input_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    report: &GitSyncReport,
    selected_paths: &[String],
    input: &str,
) {
    let popup = centered_fixed_rect(72, 10, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(
            " ◆ COMMIT LOCAL CHANGES · {} ",
            truncate(&report.repo_name, 24)
        ),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let (hint, scope_label, cmd_hint) = if selected_paths.is_empty() {
        (
            " [Enter] stage all & commit · [Esc] back ",
            format!("all {} local file(s)", report.local_dirty_count()),
            " (`git add -A && git commit`) on ",
        )
    } else {
        (
            " [Enter] stage selected & commit · [Esc] back ",
            format!("{} selected file(s)", selected_paths.len()),
            " (`git add -- <sel> && git commit`) on ",
        )
    };
    let block = card_block(title)
        .border_style(Style::default().fg(palette().butter))
        .title_bottom(
            Line::from(Span::styled(hint, Style::default().fg(palette().sage)))
                .alignment(Alignment::Center),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let lines = vec![
        Line::raw(""),
        Line::from(vec![
            Span::styled("  Stages ", Style::default().fg(palette().sage)),
            Span::styled(
                scope_label,
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(cmd_hint, Style::default().fg(palette().sage)),
            Span::styled(&report.branch, Style::default().fg(palette().mint)),
        ]),
        Line::raw(""),
        Line::from(vec![
            Span::styled(
                "  Message ▸ ",
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                input,
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("█", Style::default().fg(palette().butter)),
        ]),
    ];
    frame.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn draw_file_diff_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    file_title: &str,
    subtitle: &str,
    lines: &[String],
    scroll: u16,
) {
    draw_text_viewer_overlay(
        frame,
        area,
        "FILE DIFF",
        file_title,
        subtitle,
        lines,
        scroll,
        true,
    );
}

pub(super) fn draw_remote_password_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    remote: &ResolvedRemote,
    input: &str,
) {
    let popup = centered_fixed_rect(64, 10, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        format!(
            " ◆ REMOTE PASSWORD · {}@{} ",
            remote.target.username, remote.target.host
        ),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [Enter] connect · [Esc] cancel (RAM only, never saved) ",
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

    let masked = "•".repeat(input.chars().count());
    let lines = vec![
        Line::raw(""),
        Line::from(Span::styled(
            format!(
                "  Enter {} password for {}:{}:",
                remote.target.protocol.label().to_uppercase(),
                remote.target.host,
                remote.target.port
            ),
            Style::default().fg(palette().sage),
        )),
        Line::raw(""),
        Line::from(vec![
            Span::styled("  ▸ ", Style::default().fg(palette().mint)),
            Span::styled(
                masked,
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("█", Style::default().fg(palette().butter)),
        ]),
    ];

    frame.render_widget(Paragraph::new(lines), inner);
}

pub(super) fn draw_link_remote_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    project_name: &str,
    candidates: &[ResolvedRemote],
    state: &mut TableState,
    custom_uri: Option<&str>,
) {
    let popup = centered_fixed_rect(78, 18, area);
    frame.render_widget(Clear, popup);

    if let Some(uri) = custom_uri {
        let title = Line::from(vec![Span::styled(
            format!(" ◆ CUSTOM REMOTE · {project_name} "),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )]);
        let footer = Line::from(vec![Span::styled(
            " [Enter] link & check · [Esc] back ",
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
                "  Enter remote server URI (sftp://, ftps://, or ftp://):",
                Style::default().fg(palette().sage),
            )),
            Line::raw(""),
            Line::from(vec![
                Span::styled("  ▸ ", Style::default().fg(palette().mint)),
                Span::styled(
                    uri,
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("█", Style::default().fg(palette().butter)),
            ]),
            Line::raw(""),
            Line::from(Span::styled(
                "  Examples: sftp://user@host/var/www/html  ·  ftps://user@host:21/public_html",
                Style::default().fg(palette().sage),
            )),
        ];
        frame.render_widget(Paragraph::new(lines).wrap(Wrap { trim: true }), inner);
        return;
    }

    let title = Line::from(vec![Span::styled(
        format!(" ◆ LINK SERVER · {project_name} "),
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer = Line::from(vec![Span::styled(
        " [Enter] link & check · [c] custom URI · [Esc] cancel ",
        Style::default().fg(palette().sage),
    )]);
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    if candidates.is_empty() {
        let inner = block.inner(popup);
        frame.render_widget(block, popup);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No FileZilla sites or .vscode/sftp.json profiles found yet.",
                    Style::default().fg(palette().sage),
                )),
                Line::raw(""),
                Line::from(vec![
                    Span::styled("  Press ", Style::default().fg(palette().sage)),
                    Span::styled(
                        " c ",
                        Style::default()
                            .fg(palette().forest)
                            .bg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Span::styled(
                        " to enter a custom sftp:// or ftps:// server URI.",
                        Style::default().fg(palette().butter),
                    ),
                ]),
            ])
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    }

    let rows: Vec<Row<'_>> = candidates
        .iter()
        .map(|c| {
            Row::new(vec![
                Cell::from(format!(" {:<4}", c.target.protocol.label())).style(
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(truncate(&c.target.name, 22)).style(
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
                Cell::from(truncate(
                    &format!(
                        "{}@{}{}",
                        c.target.username, c.target.host, c.target.remote_path
                    ),
                    30,
                ))
                .style(Style::default().fg(palette().sage)),
                Cell::from(c.target.source.label()).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from(" PROTO"),
        Cell::from("SITE"),
        Cell::from("TARGET"),
        Cell::from("SOURCE"),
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
            Constraint::Length(22),
            Constraint::Min(20),
            Constraint::Length(12),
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

impl App {
    pub(super) fn trigger_project_sync(&mut self, project: &ProjectInfo) {
        if self.sync_rx.is_some() {
            self.set_toast("Wait for current remote sync task to finish", true);
            return;
        }
        let cached = self.project_remotes.get(&project.path).cloned();
        let remote = match (discover_project_remote(&project.path), cached) {
            (Some(mut fresh), Some(prev)) => {
                // Keep any runtime-entered password if the fresh config does not store one.
                if fresh.auth.password.is_none()
                    && fresh.target.host == prev.target.host
                    && fresh.target.port == prev.target.port
                    && fresh.target.username == prev.target.username
                {
                    fresh.auth.password = prev.auth.password;
                    fresh.auth.passphrase = prev.auth.passphrase;
                }
                self.project_remotes
                    .insert(project.path.clone(), fresh.clone());
                Some(fresh)
            }
            (Some(fresh), None) => {
                self.project_remotes
                    .insert(project.path.clone(), fresh.clone());
                Some(fresh)
            }
            (None, prev) => prev,
        };
        if let Some(remote) = remote {
            if remote.target.requires_password_prompt && remote.auth.password.is_none() {
                self.overlay = Overlay::RemotePassword {
                    project_path: project.path.clone(),
                    remote,
                    input: String::new(),
                };
            } else {
                self.start_remote_diff(project.path.clone(), remote);
            }
        } else {
            self.open_link_remote(&project.path, &project.name);
        }
    }

    fn open_link_remote(&mut self, project_path: &std::path::Path, project_name: &str) {
        let candidates = discover_all_remotes();
        let mut state = TableState::default();
        if !candidates.is_empty() {
            state.select(Some(0));
        }
        self.overlay = Overlay::LinkRemote {
            project_path: project_path.to_path_buf(),
            project_name: project_name.to_string(),
            candidates,
            state,
            custom_uri: None,
        };
    }

    fn start_remote_diff(&mut self, project_path: PathBuf, remote: ResolvedRemote) {
        self.start_remote_diff_mode(project_path, remote, false);
    }

    fn start_remote_diff_mode(
        &mut self,
        project_path: PathBuf,
        mut remote: ResolvedRemote,
        full: bool,
    ) {
        self.cancel_sync_verification();
        // Reload `.vscode/sftp.json` fresh so edited `ignore` rules take effect immediately on `[r]` recheck.
        if remote.target.source == RemoteSource::VsCodeSftp
            && let Some(mut fresh) = discover_project_remote(&project_path)
        {
            if fresh.auth.password.is_none()
                && fresh.target.host == remote.target.host
                && fresh.target.port == remote.target.port
                && fresh.target.username == remote.target.username
            {
                fresh.auth.password = remote.auth.password;
                fresh.auth.passphrase = remote.auth.passphrase;
            }
            self.project_remotes
                .insert(project_path.clone(), fresh.clone());
            remote = fresh;
        }
        self.project_sync_badges
            .insert(project_path.clone(), ProjectSyncBadge::Checking);
        self.sync_status_text = Some(format!(
            "Syncing {}://{}{}",
            remote.target.protocol.label(),
            remote.target.host,
            remote.target.remote_path
        ));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = if full {
                cremlyn_core::remote::diff_remote_full(&remote.target, &remote.auth, &project_path)
            } else {
                diff_remote(&remote.target, &remote.auth, &project_path)
            }
            .map(Box::new)
            .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::Diff {
                project_path,
                remote: Box::new(remote),
                result: res,
            });
        });
    }

    fn start_remote_upload(
        &mut self,
        project_path: PathBuf,
        remote: ResolvedRemote,
        report: SyncDiffReport,
    ) {
        self.cancel_sync_verification();
        let count = report.pending_upload_count();
        self.sync_errors.clear();
        let target_uri = format!(
            "{}://{}{}",
            remote.target.protocol.label(),
            remote.target.host,
            remote.target.remote_path
        );
        self.project_sync_badges
            .insert(project_path.clone(), ProjectSyncBadge::Checking);
        self.sync_status_text = Some(format!(
            "Uploading {count} file(s) to {}",
            remote.target.host
        ));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res =
                upload_pending(&remote.target, &remote.auth, &report).map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::Upload {
                project_path,
                target_uri,
                result: res,
            });
        });
    }

    fn start_remote_pull(
        &mut self,
        project_path: PathBuf,
        remote: ResolvedRemote,
        report: SyncDiffReport,
    ) {
        self.cancel_sync_verification();
        let count = report.pending_pull_count();
        self.sync_errors.clear();
        let target_uri = format!(
            "{}://{}{}",
            remote.target.protocol.label(),
            remote.target.host,
            remote.target.remote_path
        );
        self.project_sync_badges
            .insert(project_path.clone(), ProjectSyncBadge::Checking);
        self.sync_status_text = Some(format!(
            "Pulling {count} file(s) from {}",
            remote.target.host
        ));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = pull_remote_changes(&remote.target, &remote.auth, &report)
                .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::Pull {
                project_path,
                target_uri,
                result: res,
            });
        });
    }

    fn start_remote_file_diff(
        &mut self,
        remote: ResolvedRemote,
        local_root: PathBuf,
        item: SyncItem,
        return_to: Overlay,
    ) {
        if self.sync_rx.is_some() {
            self.set_toast("Wait for current sync task to finish", true);
            return;
        }
        let title = item.relative_path.clone();
        let subtitle = format!(
            "{}://{} · {}",
            remote.target.protocol.label(),
            remote.target.host,
            match item.kind {
                SyncItemKind::RemoteNewer => "server newer vs local",
                SyncItemKind::RemoteNew => "new on server",
                SyncItemKind::LocalNew => "new local file",
                SyncItemKind::LocalNewer => "local modified vs server",
            }
        );
        self.sync_status_text = Some(format!("Loading diff for {}...", truncate(&title, 40)));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = preview_remote_file_diff(&remote.target, &remote.auth, &local_root, &item)
                .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::FileDiff {
                title,
                subtitle,
                return_to: Box::new(return_to),
                result: res,
            });
        });
    }

    fn start_git_file_diff(
        &mut self,
        local_root: PathBuf,
        upstream: Option<String>,
        item: GitSyncItem,
        return_to: Overlay,
    ) {
        if self.sync_rx.is_some() {
            self.set_toast("Wait for current sync task to finish", true);
            return;
        }
        let title = item.relative_path.clone();
        let subtitle = format!(
            "git · {} ({})",
            upstream.as_deref().unwrap_or("local"),
            item.detail
        );
        self.sync_status_text = Some(format!("Loading git diff for {}...", truncate(&title, 40)));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = preview_git_file_diff(&local_root, &item, upstream.as_deref())
                .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::FileDiff {
                title,
                subtitle,
                return_to: Box::new(return_to),
                result: res,
            });
        });
    }

    fn start_git_diff(&mut self, project_path: PathBuf) {
        if self.sync_rx.is_some() {
            self.set_toast("Wait for current sync task to finish", true);
            return;
        }
        let name = project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("repo"));
        self.project_git_badges
            .insert(project_path.clone(), ProjectGitBadge::Checking);
        self.sync_status_text = Some(format!("Fetching Git status for {name}..."));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = diff_git_repo_with_timestamps(&project_path)
                .map(Box::new)
                .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::GitDiff {
                project_path,
                result: res,
            });
        });
    }

    pub(super) fn trigger_git_sync(&mut self, project: &ProjectInfo) {
        if project.git_branch.is_none() {
            self.set_toast(
                format!("▲ `{}` is not a Git repository", project.name),
                true,
            );
            return;
        }
        self.start_git_diff(project.path.clone());
    }

    fn start_git_pull(&mut self, project_path: PathBuf) {
        let name = project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("repo"));
        self.project_git_badges
            .insert(project_path.clone(), ProjectGitBadge::Checking);
        self.sync_status_text = Some(format!("Pulling Git commits for {name}..."));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = git_pull_repo(&project_path).map_err(|e| e.to_string());
            let refreshed = diff_git_repo_with_timestamps(&project_path)
                .ok()
                .map(Box::new);
            let _ = tx.send(SyncWorkerMsg::GitAction {
                project_path,
                reopen_modal: false,
                result: res,
                refreshed,
            });
        });
    }

    fn start_git_commit(
        &mut self,
        project_path: PathBuf,
        message: String,
        selected_paths: Vec<String>,
    ) {
        let name = project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("repo"));
        self.project_git_badges
            .insert(project_path.clone(), ProjectGitBadge::Checking);
        let scope = if selected_paths.is_empty() {
            String::from("local changes")
        } else {
            format!("{} selected file(s)", selected_paths.len())
        };
        self.sync_status_text = Some(format!("Committing {scope} in {name}..."));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = git_commit_paths(&project_path, &message, &selected_paths)
                .map_err(|e| e.to_string());
            let refreshed = diff_git_repo_with_timestamps(&project_path)
                .ok()
                .map(Box::new);
            let _ = tx.send(SyncWorkerMsg::GitAction {
                project_path,
                reopen_modal: true,
                result: res,
                refreshed,
            });
        });
    }

    fn start_git_push(&mut self, project_path: PathBuf) {
        let name = project_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| String::from("repo"));
        self.project_git_badges
            .insert(project_path.clone(), ProjectGitBadge::Checking);
        self.sync_status_text = Some(format!("Pushing Git commits for {name}..."));

        let (tx, rx) = mpsc::channel();
        self.sync_rx = Some(rx);
        thread::spawn(move || {
            let res = git_push_repo(&project_path).map_err(|e| e.to_string());
            let refreshed = diff_git_repo_with_timestamps(&project_path)
                .ok()
                .map(Box::new);
            let _ = tx.send(SyncWorkerMsg::GitAction {
                project_path,
                reopen_modal: false,
                result: res,
                refreshed,
            });
        });
    }

    fn cancel_sync_verification(&mut self) {
        if let Some(active) = self.sync_verify_active.take() {
            active.store(false, Ordering::SeqCst);
        }
        self.sync_verify_rx = None;
        self.sync_verify_progress = None;
    }

    fn start_sync_verification(
        &mut self,
        project_path: &Path,
        remote: &ResolvedRemote,
        report: &SyncDiffReport,
    ) {
        if remote.target.protocol != RemoteProtocol::Sftp {
            return;
        }
        let items: Vec<SyncItem> = report
            .items
            .iter()
            .filter(|item| {
                matches!(
                    item.kind,
                    SyncItemKind::RemoteNewer | SyncItemKind::LocalNewer
                ) && item.local_size.is_some()
                    && item.local_size == item.remote_size
            })
            .cloned()
            .collect();
        if items.is_empty() {
            return;
        }
        let total = items.len();
        let project_path = project_path.to_path_buf();
        let remote = remote.clone();
        let root = report.local_root.clone();
        let (tx, rx) = mpsc::channel();
        let active = Arc::new(AtomicBool::new(true));
        self.sync_verify_active = Some(Arc::clone(&active));
        self.sync_verify_rx = Some(rx);
        self.sync_verify_progress = Some((0, total));
        thread::spawn(move || {
            let mut offset = 0;
            while offset < total && active.load(Ordering::SeqCst) {
                let count = sync_verify_batch_len(&items[offset..]);
                let chunk = &items[offset..offset + count];
                let (identical, cache_error) = cremlyn_core::remote::verify_and_cache_sftp_contents(
                    &remote.target,
                    &remote.auth,
                    &root,
                    chunk,
                    &active,
                );
                offset += count;
                let done = offset;
                if tx
                    .send(SyncVerification {
                        project_path: project_path.clone(),
                        items: chunk.to_vec(),
                        identical,
                        done,
                        total,
                        cache_error,
                    })
                    .is_err()
                {
                    break;
                }
            }
        });
    }

    pub(super) fn poll_sync_verification(&mut self) -> bool {
        if !matches!(self.overlay, Overlay::SyncDiff { .. }) {
            return false;
        }
        let Some(rx) = &self.sync_verify_rx else {
            return false;
        };
        let message = match rx.try_recv() {
            Ok(message) => message,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.cancel_sync_verification();
                return true;
            }
            Err(mpsc::TryRecvError::Empty) => return false,
        };
        if let Overlay::SyncDiff {
            project_path,
            report,
            selected,
            filter,
            state,
            ..
        } = &mut self.overlay
            && *project_path == message.project_path
        {
            let snapshot: HashMap<&str, &SyncItem> = message
                .items
                .iter()
                .map(|item| (item.relative_path.as_str(), item))
                .collect();
            let current = state
                .selected()
                .and_then(|index| filtered_sync_indices(report, *filter).get(index).copied())
                .and_then(|index| report.items.get(index))
                .map(|item| item.relative_path.clone());
            let old = report.items.len();
            report.items.retain(|item| {
                let Some(original) = snapshot.get(item.relative_path.as_str()) else {
                    return true;
                };
                if !message.identical.contains(&item.relative_path)
                    || selected.contains(&item.relative_path)
                    || item.local_mtime != original.local_mtime
                    || item.remote_mtime != original.remote_mtime
                    || item.local_size != original.local_size
                    || item.remote_size != original.remote_size
                {
                    return true;
                }
                let Ok(metadata) = std::fs::metadata(report.local_root.join(&item.relative_path))
                else {
                    return true;
                };
                let mtime = metadata
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64);
                metadata.len() != item.local_size.unwrap_or(u64::MAX) || mtime != item.local_mtime
            });
            report.unchanged_count += old - report.items.len();
            recompute_sync_diff_counts(report);
            let visible = filtered_sync_indices(report, *filter);
            let position = current.as_ref().and_then(|path| {
                visible
                    .iter()
                    .position(|index| report.items[*index].relative_path == *path)
            });
            state.select(position.or_else(|| {
                (!visible.is_empty()).then_some(
                    state
                        .selected()
                        .unwrap_or(0)
                        .min(visible.len().saturating_sub(1)),
                )
            }));
            if let Some((_, cached)) = self.project_sync_cache.get_mut(project_path) {
                *cached = report.clone();
            }
            self.project_sync_badges.insert(
                project_path.clone(),
                ProjectSyncBadge::Status {
                    pull: report.pending_pull_count(),
                    push: report.pending_upload_count(),
                },
            );
        }
        if let Some(error) = message.cache_error {
            self.set_toast(format!("▲ Sync results could not be cached: {error}"), true);
        }
        self.sync_verify_progress = Some((message.done, message.total));
        if message.done == message.total {
            self.cancel_sync_verification();
        }
        true
    }

    pub(super) fn poll_sync_worker(&mut self, store: Option<&HistoryStore>) {
        let Some(ref rx) = self.sync_rx else {
            return;
        };
        match rx.try_recv() {
            Ok(SyncWorkerMsg::Diff {
                project_path,
                remote,
                result,
            }) => {
                let remote = *remote;
                self.sync_rx = None;
                self.sync_status_text = None;
                match result {
                    Ok(report) => {
                        let report = *report;
                        let pull = report.pending_pull_count();
                        let push = report.pending_upload_count();
                        let badge = if pull == 0 && push == 0 {
                            ProjectSyncBadge::Synced
                        } else {
                            ProjectSyncBadge::Status { pull, push }
                        };
                        self.project_sync_badges.insert(project_path.clone(), badge);
                        self.project_sync_cache
                            .insert(project_path.clone(), (remote.clone(), report.clone()));
                        self.project_last_sync
                            .insert(project_path.clone(), LastProjectSync::Remote);
                        let mut state = TableState::default();
                        if !report.items.is_empty() {
                            state.select(Some(0));
                        }
                        self.toast = None;
                        let filter = default_sync_filter(&report);
                        self.start_sync_verification(&project_path, &remote, &report);
                        self.overlay = Overlay::SyncDiff {
                            project_path,
                            remote,
                            report,
                            selected: HashSet::new(),
                            filter,
                            state,
                        };
                    }
                    Err(err) => {
                        self.project_sync_badges
                            .insert(project_path.clone(), ProjectSyncBadge::Error);
                        // If authentication failed on SFTP/FTP without a password, offer the password prompt.
                        if err.to_ascii_lowercase().contains("auth")
                            || err.to_ascii_lowercase().contains("login")
                            || err.to_ascii_lowercase().contains("permission denied")
                        {
                            self.set_toast("▲ Auth failed — enter password to retry", true);
                            self.overlay = Overlay::RemotePassword {
                                project_path,
                                remote,
                                input: String::new(),
                            };
                        } else {
                            self.set_toast(format!("▲ {err}"), true);
                        }
                    }
                }
            }
            Ok(SyncWorkerMsg::Upload {
                project_path,
                target_uri,
                result,
            }) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                match result {
                    Ok(rep) => {
                        if rep.uploaded_files > 0
                            && let Some(s) = store
                        {
                            let mut files = rep.uploaded_paths.clone();
                            files.sort();
                            let proj_name = project_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| String::from("project"));
                            let summary = format!(
                                "Uploaded {} file(s) ({})",
                                rep.uploaded_files,
                                format_bytes(rep.uploaded_bytes)
                            );
                            let _ = s.record_sync_activity(
                                SyncActivityKind::RemoteUpload,
                                &proj_name,
                                &project_path,
                                &target_uri,
                                &summary,
                                &files,
                                rep.uploaded_bytes,
                            );
                        }
                        let updated_badge = prune_synced_paths_from_cache(
                            &mut self.project_sync_cache,
                            &project_path,
                            &rep.uploaded_paths,
                        );
                        if rep.errors.is_empty() {
                            self.project_sync_badges.insert(project_path, updated_badge);
                            self.set_toast(
                                format!(
                                    "✓ Uploaded {} file(s) ({})",
                                    rep.uploaded_files,
                                    format_bytes(rep.uploaded_bytes)
                                ),
                                false,
                            );
                        } else {
                            self.project_sync_badges
                                .insert(project_path, ProjectSyncBadge::Error);
                            self.sync_errors = rep.errors.clone();
                            self.set_toast(
                                format!(
                                    "▲ Uploaded {} with {} error(s): {} — press [e] to inspect",
                                    rep.uploaded_files,
                                    rep.errors.len(),
                                    rep.errors[0]
                                ),
                                true,
                            );
                        }
                    }
                    Err(err) => {
                        self.project_sync_badges
                            .insert(project_path, ProjectSyncBadge::Error);
                        self.set_toast(format!("▲ Upload failed: {err}"), true);
                    }
                }
            }
            Ok(SyncWorkerMsg::Pull {
                project_path,
                target_uri,
                result,
            }) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                match result {
                    Ok(rep) => {
                        if rep.pulled_files > 0
                            && let Some(s) = store
                        {
                            let mut files = rep.pulled_paths.clone();
                            files.sort();
                            let proj_name = project_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| String::from("project"));
                            let summary = format!(
                                "Pulled {} file(s) ({})",
                                rep.pulled_files,
                                format_bytes(rep.pulled_bytes)
                            );
                            let _ = s.record_sync_activity(
                                SyncActivityKind::RemotePull,
                                &proj_name,
                                &project_path,
                                &target_uri,
                                &summary,
                                &files,
                                rep.pulled_bytes,
                            );
                        }
                        let updated_badge = prune_synced_paths_from_cache(
                            &mut self.project_sync_cache,
                            &project_path,
                            &rep.pulled_paths,
                        );
                        if rep.errors.is_empty() {
                            self.project_sync_badges.insert(project_path, updated_badge);
                            self.set_toast(
                                format!(
                                    "✓ Pulled {} file(s) ({}) from server — press `Enter` to review or `s` to recheck",
                                    rep.pulled_files,
                                    format_bytes(rep.pulled_bytes)
                                ),
                                false,
                            );
                        } else {
                            self.project_sync_badges
                                .insert(project_path, ProjectSyncBadge::Error);
                            self.sync_errors = rep.errors.clone();
                            self.set_toast(
                                format!(
                                    "▲ Pulled {} with {} error(s): {} — press [e] to inspect",
                                    rep.pulled_files,
                                    rep.errors.len(),
                                    rep.errors[0]
                                ),
                                true,
                            );
                        }
                    }
                    Err(err) => {
                        self.project_sync_badges
                            .insert(project_path, ProjectSyncBadge::Error);
                        self.set_toast(format!("▲ Pull failed: {err}"), true);
                    }
                }
            }
            Ok(SyncWorkerMsg::GitDiff {
                project_path,
                result,
            }) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                match result {
                    Ok(report) => {
                        let report = *report;
                        self.project_git_badges
                            .insert(project_path.clone(), ProjectGitBadge::from_report(&report));
                        self.project_git_cache
                            .insert(project_path.clone(), report.clone());
                        self.project_last_sync
                            .insert(project_path.clone(), LastProjectSync::Git);
                        let mut state = TableState::default();
                        if !report.items.is_empty() {
                            state.select(Some(0));
                        }
                        self.toast = None;
                        self.overlay = Overlay::GitSyncDiff {
                            project_path,
                            report,
                            selected: HashSet::new(),
                            state,
                        };
                    }
                    Err(err) => {
                        self.project_git_badges
                            .insert(project_path, ProjectGitBadge::Error);
                        self.set_toast(format!("▲ {err}"), true);
                    }
                }
            }
            Ok(SyncWorkerMsg::GitAction {
                project_path,
                reopen_modal,
                result,
                refreshed,
            }) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                let refreshed_report = refreshed.map(|r| *r);
                if let Some(ref rep) = refreshed_report {
                    self.project_git_badges
                        .insert(project_path.clone(), ProjectGitBadge::from_report(rep));
                    self.project_git_cache
                        .insert(project_path.clone(), rep.clone());
                    self.project_last_sync
                        .insert(project_path.clone(), LastProjectSync::Git);
                }
                self.start_project_refresh(false);
                match result {
                    Ok(action) => {
                        if let Some(s) = store {
                            let kind = match action.action.as_str() {
                                "pull" => SyncActivityKind::GitPull,
                                "commit" => SyncActivityKind::GitCommit,
                                _ => SyncActivityKind::GitPush,
                            };
                            let proj_name = project_path
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| String::from("repo"));
                            let target_lbl = refreshed_report
                                .as_ref()
                                .map(|r| {
                                    format!(
                                        "{} -> {}",
                                        r.branch,
                                        r.upstream.as_deref().unwrap_or("local")
                                    )
                                })
                                .unwrap_or_else(|| String::from("git"));
                            let _ = s.record_sync_activity(
                                kind,
                                &proj_name,
                                &project_path,
                                &target_lbl,
                                &action.summary,
                                &action.files,
                                0,
                            );
                        }
                        let hint = if action.action == "commit" {
                            " — press [u] to push"
                        } else {
                            ""
                        };
                        self.set_toast(format!("✓ {}{hint}", action.summary), false);
                        if reopen_modal && let Some(report) = refreshed_report {
                            let mut state = TableState::default();
                            if !report.items.is_empty() {
                                state.select(Some(0));
                            }
                            self.overlay = Overlay::GitSyncDiff {
                                project_path,
                                report,
                                selected: HashSet::new(),
                                state,
                            };
                        }
                    }
                    Err(err) => {
                        if refreshed_report.is_none() {
                            self.project_git_badges
                                .insert(project_path.clone(), ProjectGitBadge::Error);
                        }
                        self.set_toast(format!("▲ {err}"), true);
                        if let Some(report) = refreshed_report {
                            let mut state = TableState::default();
                            if !report.items.is_empty() {
                                state.select(Some(0));
                            }
                            self.overlay = Overlay::GitSyncDiff {
                                project_path,
                                report,
                                selected: HashSet::new(),
                                state,
                            };
                        }
                    }
                }
            }
            Ok(SyncWorkerMsg::FileDiff {
                title,
                subtitle,
                return_to,
                result,
            }) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                match result {
                    Ok(diff_text) => {
                        let lines: Vec<String> =
                            diff_text.lines().map(ToString::to_string).collect();
                        self.overlay = Overlay::FileDiff {
                            title,
                            subtitle,
                            lines,
                            scroll: 0,
                            return_to,
                        };
                    }
                    Err(err) => {
                        self.set_toast(format!("▲ Diff failed: {err}"), true);
                    }
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.sync_rx = None;
                self.sync_status_text = None;
                self.set_toast("▲ Remote sync worker disconnected", true);
            }
            Err(mpsc::TryRecvError::Empty) => {
                self.anim_frame = self.anim_frame.wrapping_add(1);
            }
        }
    }
}

pub(super) fn handle_overlay_key(app: &mut App, code: KeyCode) -> bool {
    match &mut app.overlay {
        Overlay::SyncDiff {
            project_path,
            remote,
            report,
            selected,
            filter,
            state,
        } => {
            let visible = filtered_sync_indices(report, *filter);
            let len = visible.len();
            let row_item = |idx: usize| visible.get(idx).and_then(|i| report.items.get(*i));
            let clamp_cursor = |state: &mut TableState, len: usize| {
                if len == 0 {
                    state.select(None);
                } else {
                    state.select(Some(state.selected().unwrap_or(0).min(len - 1)));
                }
            };
            match code {
                KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                    move_sync_viewport(state, len, code);
                }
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
                KeyCode::Char('f') => {
                    *filter = filter.next();
                    clamp_cursor(state, filtered_sync_indices(report, *filter).len());
                }
                KeyCode::Char('e') if !app.sync_errors.is_empty() => {
                    let mut err_state = TableState::default();
                    err_state.select(Some(0));
                    app.overlay = Overlay::SyncErrors {
                        project_path: project_path.clone(),
                        target_name: remote.target.name.clone(),
                        errors: app.sync_errors.clone(),
                        state: err_state,
                    };
                }
                KeyCode::Char(' ') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    if let Some(item) = row_item(cur) {
                        if !selected.remove(&item.relative_path) {
                            selected.insert(item.relative_path.clone());
                        }
                        if cur + 1 < len {
                            state.select(Some(cur + 1));
                        }
                    }
                }
                KeyCode::Char('a') if len > 0 => {
                    let visible_paths: Vec<String> = visible
                        .iter()
                        .filter_map(|i| report.items.get(*i))
                        .map(|i| i.relative_path.clone())
                        .collect();
                    if visible_paths.iter().all(|p| selected.contains(p)) {
                        for path in &visible_paths {
                            selected.remove(path);
                        }
                    } else {
                        for path in visible_paths {
                            selected.insert(path);
                        }
                    }
                }
                KeyCode::Char('d') | KeyCode::Enter if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    if let Some(item) = row_item(cur).cloned() {
                        let remote_c = remote.clone();
                        let local_root = report.local_root.clone();
                        let return_to = Overlay::SyncDiff {
                            project_path: project_path.clone(),
                            remote: remote.clone(),
                            report: report.clone(),
                            selected: selected.clone(),
                            filter: *filter,
                            state: state.clone(),
                        };
                        app.start_remote_file_diff(remote_c, local_root, item, return_to);
                    }
                }
                KeyCode::Char('i') | KeyCode::Char('I') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    if let Some(item) = row_item(cur).cloned() {
                        let ignore_folder = code == KeyCode::Char('I');
                        let pat = if ignore_folder
                            && let Some((parent, _)) = item.relative_path.rsplit_once('/')
                        {
                            format!("**/{parent}")
                        } else {
                            format!("**/{}", item.relative_path)
                        };
                        let root = project_path.clone();
                        match add_remote_ignore_pattern(&root, &pat) {
                            Ok(cfg_path) => {
                                let pats = vec![pat.clone()];
                                report
                                    .items
                                    .retain(|it| !matches_remote_ignore(&it.relative_path, &pats));
                                selected.retain(|p| !matches_remote_ignore(p, &pats));
                                recompute_sync_diff_counts(report);
                                if !remote.target.ignore_patterns.contains(&pat) {
                                    remote.target.ignore_patterns.push(pat.clone());
                                }
                                clamp_cursor(state, filtered_sync_indices(report, *filter).len());
                                let report_copy = report.clone();
                                let remote_copy = remote.clone();
                                let pull = report_copy.pending_pull_count();
                                let push = report_copy.pending_upload_count();
                                let badge = if pull == 0 && push == 0 {
                                    ProjectSyncBadge::Synced
                                } else {
                                    ProjectSyncBadge::Status { pull, push }
                                };
                                let fname = cfg_path
                                    .file_name()
                                    .map(|n| n.to_string_lossy().into_owned())
                                    .unwrap_or_else(|| String::from("sftp.json"));
                                app.project_sync_cache
                                    .insert(root.clone(), (remote_copy, report_copy));
                                app.project_sync_badges.insert(root, badge);
                                app.set_toast(format!("✓ Ignored `{pat}` in {fname}"), false);
                            }
                            Err(err) => {
                                app.set_toast(format!("▲ Could not save ignore: {err}"), true);
                            }
                        }
                    }
                }
                KeyCode::Char('p') => {
                    let effective = scoped_sync_report(report, &visible, selected);
                    if effective.pending_pull_count() == 0 {
                        let is_err = !selected.is_empty();
                        let msg = if is_err {
                            "▲ None of the selected files are server changes to pull"
                        } else {
                            "✓ No newer or missing files on server to pull"
                        };
                        app.set_toast(msg, is_err);
                    } else {
                        let (project_path, remote, return_report, selected) = (
                            project_path.clone(),
                            remote.clone(),
                            report.clone(),
                            selected.clone(),
                        );
                        app.overlay = Overlay::ConfirmPull {
                            project_path,
                            remote,
                            report: effective,
                            return_report,
                            selected,
                            filter: *filter,
                        };
                    }
                }
                KeyCode::Char('u') => {
                    let effective = scoped_sync_report(report, &visible, selected);
                    if effective.pending_upload_count() == 0 {
                        let is_err = !selected.is_empty();
                        let msg = if is_err {
                            "▲ None of the selected files are local changes to upload"
                        } else {
                            "✓ No local files need uploading"
                        };
                        app.set_toast(msg, is_err);
                    } else {
                        let (project_path, remote, return_report, selected) = (
                            project_path.clone(),
                            remote.clone(),
                            report.clone(),
                            selected.clone(),
                        );
                        app.overlay = Overlay::ConfirmUpload {
                            project_path,
                            remote,
                            report: effective,
                            return_report,
                            selected,
                            filter: *filter,
                        };
                    }
                }
                KeyCode::Char('r') => {
                    let (project_path, remote) = (project_path.clone(), remote.clone());
                    app.overlay = Overlay::None;
                    app.start_remote_diff(project_path, remote);
                }
                KeyCode::Char('R') => {
                    if remote.target.protocol != RemoteProtocol::Sftp {
                        app.set_toast("▲ Full content recheck is available for SFTP", true);
                        return true;
                    }
                    let (project_path, remote, root) = (
                        project_path.clone(),
                        remote.clone(),
                        report.local_root.clone(),
                    );
                    app.cancel_sync_verification();
                    if let Err(err) =
                        cremlyn_core::remote::clear_verified_sftp_cache(&remote.target, &root)
                    {
                        app.set_toast(format!("▲ Could not clear sync cache: {err}"), true);
                    } else {
                        app.overlay = Overlay::None;
                        app.start_remote_diff_mode(project_path, remote, true);
                    }
                }
                KeyCode::Char('l') => {
                    let project_path = project_path.clone();
                    let name = project_path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| String::from("project"));
                    app.open_link_remote(&project_path, &name);
                }
                _ => {}
            }
        }
        Overlay::SyncErrors {
            project_path,
            target_name,
            errors,
            state,
        } => {
            let len = errors.len();
            let count = len;
            let target_name = target_name.clone();
            let project_path = project_path.clone();
            match code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Char('e') => {
                    // Return to the server sync overlay when the project is still cached.
                    app.overlay = match app.project_sync_cache.get(&project_path).cloned() {
                        Some((remote, report)) => {
                            let mut diff_state = TableState::default();
                            if !report.items.is_empty() {
                                diff_state.select(Some(0));
                            }
                            Overlay::SyncDiff {
                                project_path: project_path.clone(),
                                remote,
                                report: report.clone(),
                                selected: HashSet::new(),
                                filter: default_sync_filter(&report),
                                state: diff_state,
                            }
                        }
                        None => Overlay::None,
                    };
                    app.set_toast(
                        format!(
                            "▲ {count} transfer error(s) on {target_name} — press [e] to reopen"
                        ),
                        true,
                    );
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some((cur + 1).min(len - 1)));
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    state.select(Some(cur.saturating_sub(1)));
                }
                _ => {}
            }
        }
        Overlay::ConfirmUpload {
            project_path,
            remote,
            report,
            return_report,
            selected,
            filter,
        } => {
            let (project_path, remote, report, return_report, selected) = (
                project_path.clone(),
                remote.clone(),
                report.clone(),
                return_report.clone(),
                selected.clone(),
            );
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    app.start_remote_upload(project_path, remote, report);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let mut state = TableState::default();
                    if !return_report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::SyncDiff {
                        project_path,
                        remote,
                        report: return_report,
                        selected,
                        filter: *filter,
                        state,
                    };
                }
                _ => {}
            }
        }
        Overlay::ConfirmPull {
            project_path,
            remote,
            report,
            return_report,
            selected,
            filter,
        } => {
            let (project_path, remote, report, return_report, selected) = (
                project_path.clone(),
                remote.clone(),
                report.clone(),
                return_report.clone(),
                selected.clone(),
            );
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    app.start_remote_pull(project_path, remote, report);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let mut state = TableState::default();
                    if !return_report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::SyncDiff {
                        project_path,
                        remote,
                        report: return_report,
                        selected,
                        filter: *filter,
                        state,
                    };
                }
                _ => {}
            }
        }
        Overlay::GitSyncDiff {
            project_path,
            report,
            selected,
            state,
        } => {
            let len = report.items.len();
            match code {
                KeyCode::Home | KeyCode::End | KeyCode::PageUp | KeyCode::PageDown => {
                    move_sync_viewport(state, len, code);
                }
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
                KeyCode::Char(' ') if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    if let Some(item) = report.items.get(cur) {
                        if !selected.remove(&item.relative_path) {
                            selected.insert(item.relative_path.clone());
                        }
                        if cur + 1 < len {
                            state.select(Some(cur + 1));
                        }
                    }
                }
                KeyCode::Char('a') if len > 0 => {
                    if selected.len() == len {
                        selected.clear();
                    } else {
                        selected.clear();
                        for item in &report.items {
                            selected.insert(item.relative_path.clone());
                        }
                    }
                }
                KeyCode::Char('d') | KeyCode::Enter if len > 0 => {
                    let cur = state.selected().unwrap_or(0);
                    if let Some(item) = report.items.get(cur).cloned() {
                        let local_root = report.local_root.clone();
                        let upstream = report.upstream.clone();
                        let return_to = Overlay::GitSyncDiff {
                            project_path: project_path.clone(),
                            report: report.clone(),
                            selected: selected.clone(),
                            state: state.clone(),
                        };
                        app.start_git_file_diff(local_root, upstream, item, return_to);
                    }
                }
                KeyCode::Char('p') => {
                    if report.behind_commits == 0 && report.conflict_count == 0 {
                        app.set_toast("✓ Branch is already up to date with upstream", false);
                    } else {
                        let (project_path, report) = (project_path.clone(), report.clone());
                        app.overlay = Overlay::ConfirmGitPull {
                            project_path,
                            report,
                        };
                    }
                }
                KeyCode::Char('c') => {
                    if report.local_dirty_count() == 0 {
                        app.set_toast("✓ No uncommitted local files to commit", false);
                    } else if selected.is_empty() {
                        let (project_path, report, selected) =
                            (project_path.clone(), report.clone(), selected.clone());
                        app.overlay = Overlay::GitCommitInput {
                            project_path,
                            report,
                            selected_paths: Vec::new(),
                            selected,
                            input: String::new(),
                        };
                    } else {
                        let selected_paths: Vec<String> = report
                            .items
                            .iter()
                            .filter(|i| {
                                selected.contains(&i.relative_path)
                                    && matches!(
                                        i.kind,
                                        GitSyncItemKind::LocalNew
                                            | GitSyncItemKind::LocalModified
                                            | GitSyncItemKind::LocalDeleted
                                    )
                            })
                            .map(|i| i.relative_path.clone())
                            .collect();
                        if selected_paths.is_empty() {
                            app.set_toast(
                                "▲ None of the selected files are local uncommitted edits",
                                true,
                            );
                        } else {
                            let (project_path, report, selected) =
                                (project_path.clone(), report.clone(), selected.clone());
                            app.overlay = Overlay::GitCommitInput {
                                project_path,
                                report,
                                selected_paths,
                                selected,
                                input: String::new(),
                            };
                        }
                    }
                }
                KeyCode::Char('u') => {
                    if report.ahead_commits == 0 {
                        if report.local_dirty_count() > 0 {
                            app.set_toast(
                                "▲ Commit local changes first with [c] before pushing",
                                true,
                            );
                        } else {
                            app.set_toast("✓ No local commits to push", false);
                        }
                    } else {
                        let (project_path, report) = (project_path.clone(), report.clone());
                        app.overlay = Overlay::ConfirmGitPush {
                            project_path,
                            report,
                        };
                    }
                }
                KeyCode::Char('r') => {
                    let project_path = project_path.clone();
                    app.overlay = Overlay::None;
                    app.start_git_diff(project_path);
                }
                _ => {}
            }
        }
        Overlay::ConfirmGitPull {
            project_path,
            report,
        } => {
            let (project_path, report) = (project_path.clone(), report.clone());
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    app.start_git_pull(project_path);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let mut state = TableState::default();
                    if !report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::GitSyncDiff {
                        project_path,
                        report,
                        selected: HashSet::new(),
                        state,
                    };
                }
                _ => {}
            }
        }
        Overlay::ConfirmGitPush {
            project_path,
            report,
        } => {
            let (project_path, report) = (project_path.clone(), report.clone());
            match code {
                KeyCode::Enter | KeyCode::Char('y') | KeyCode::Char('Y') => {
                    app.overlay = Overlay::None;
                    app.start_git_push(project_path);
                }
                KeyCode::Char('n') | KeyCode::Char('N') | KeyCode::Esc => {
                    let mut state = TableState::default();
                    if !report.items.is_empty() {
                        state.select(Some(0));
                    }
                    app.overlay = Overlay::GitSyncDiff {
                        project_path,
                        report,
                        selected: HashSet::new(),
                        state,
                    };
                }
                _ => {}
            }
        }
        Overlay::GitCommitInput {
            project_path,
            report,
            selected_paths,
            selected,
            input,
        } => match code {
            KeyCode::Esc => {
                let (project_path, report, selected) =
                    (project_path.clone(), report.clone(), selected.clone());
                let mut state = TableState::default();
                if !report.items.is_empty() {
                    state.select(Some(0));
                }
                app.overlay = Overlay::GitSyncDiff {
                    project_path,
                    report,
                    selected,
                    state,
                };
            }
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Enter => {
                let msg = input.trim().to_string();
                if msg.is_empty() {
                    app.set_toast("▲ Enter a commit message first", true);
                } else {
                    let (project_path, paths) = (project_path.clone(), selected_paths.clone());
                    app.overlay = Overlay::None;
                    app.start_git_commit(project_path, msg, paths);
                }
            }
            KeyCode::Char(c) => {
                input.push(c);
            }
            _ => {}
        },
        Overlay::RemotePassword {
            project_path,
            remote,
            input,
        } => match code {
            KeyCode::Esc => {
                app.overlay = Overlay::None;
            }
            KeyCode::Enter => {
                let project_path = project_path.clone();
                let mut remote = remote.clone();
                remote.auth.password = Some(input.clone());
                app.overlay = Overlay::None;
                app.start_remote_diff(project_path, remote);
            }
            KeyCode::Backspace => {
                input.pop();
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                input.push(ch);
            }
            _ => {}
        },
        Overlay::LinkRemote {
            project_path,
            project_name,
            candidates,
            state,
            custom_uri,
        } => {
            if let Some(uri) = custom_uri {
                match code {
                    KeyCode::Esc => {
                        *custom_uri = None;
                    }
                    KeyCode::Enter => match parse_remote_uri(uri, project_path) {
                        Ok(resolved) => {
                            let project_path = project_path.clone();
                            let _ = save_remote_link(
                                &project_path,
                                &resolved.target,
                                resolved.auth.password.as_deref(),
                            );
                            app.project_remotes
                                .insert(project_path.clone(), resolved.clone());
                            app.overlay = Overlay::None;
                            if resolved.target.requires_password_prompt {
                                app.overlay = Overlay::RemotePassword {
                                    project_path,
                                    remote: resolved,
                                    input: String::new(),
                                };
                            } else {
                                app.start_remote_diff(project_path, resolved);
                            }
                        }
                        Err(msg) => {
                            app.set_toast(format!("▲ {msg}"), true);
                        }
                    },
                    KeyCode::Backspace => {
                        uri.pop();
                    }
                    KeyCode::Char(ch) if !ch.is_control() => {
                        uri.push(ch);
                    }
                    _ => {}
                }
                return true;
            }

            let len = candidates.len();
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
                    let _ = project_name;
                    *custom_uri = Some(String::from("sftp://user@host/var/www/html"));
                }
                KeyCode::Enter => {
                    if let Some(idx) = state.selected()
                        && let Some(chosen) = candidates.get(idx).cloned()
                    {
                        let project_path = project_path.clone();
                        let _ = save_remote_link(
                            &project_path,
                            &chosen.target,
                            chosen.auth.password.as_deref(),
                        );
                        app.project_remotes
                            .insert(project_path.clone(), chosen.clone());
                        app.overlay = Overlay::None;
                        if chosen.target.requires_password_prompt && chosen.auth.password.is_none()
                        {
                            app.overlay = Overlay::RemotePassword {
                                project_path,
                                remote: chosen,
                                input: String::new(),
                            };
                        } else {
                            app.start_remote_diff(project_path, chosen);
                        }
                    }
                }
                _ => {}
            }
        }
        _ => return false,
    }
    true
}
