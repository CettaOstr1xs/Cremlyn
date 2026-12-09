//! Full-screen interactive Butter (`#FFEFB3`) & Deep Forest Green (`#013E37`) TUI.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use cremlyn_core::{
    AgentTurn, AiEffort, AiModelPreset, AiProviderKeyStatus, AlertConfig, AlertFinding,
    AutoSnapshotOutcome, BloatCleanReport, BloatScan, BottleneckKind, BottleneckReport,
    ChatSessionSummary, ContainerInfo, DEFAULT_GEMINI_MODEL, DEFAULT_RETENTION_DAYS, DbCheckResult,
    GeminiGateway, GitActionReport, GitSyncItem, GitSyncItemKind, GitSyncReport, GpuCollector,
    GpuSnapshot, HistoryReport, HistoryStore, ListeningPort, LiveCollector, LocalhostPreset,
    ManagedDevServer, PendingToolApproval, ProcessDetail, ProcessInfo, ProjectDbConfig,
    ProjectInfo, PullReport, RefreshOptions, RefreshPlan, RefreshReport, RemoteAuth,
    RemoteProtocol, RemoteSource, RemoteTarget, ResolvedRemote, SavedDbProfile,
    SavedLocalhostProfile, SyncActivityKind, SyncActivityRecord, SyncDiffReport, SyncItem,
    SyncItemKind, SystemStatus, UploadReport, add_remote_ignore_pattern, apply_db_config_to_env,
    build_diagnostic_context, clean_bloat, curated_ai_models, default_api_key_path,
    default_db_path, default_systemd_user_dir, default_workspace_root,
    default_workspaces_config_path, detect_localhost_presets, detect_project_db_config,
    diagnose_bottleneck, diff_git_repo, diff_remote, discover_all_remotes, discover_project_remote,
    evaluate_alerts, execute_refresh, expand_tilde, git_commit_paths, git_pull_repo, git_push_repo,
    infer_port_from_args, inspect_process, list_ai_provider_keys, list_subdirectories,
    load_alert_config, load_db_profiles, load_localhost_profiles, load_theme_name,
    load_workspace_roots, matches_remote_ignore, new_chat_session_id, normalize_model,
    open_url_in_browser, parse_command_tokens, plan_refresh, preview_git_file_diff,
    preview_remote_file_diff, pull_remote_changes, read_podman_logs, read_unit_journal_logs,
    remove_ai_provider_key, reset_failed_user_unit, resolve_api_key, restart_user_unit,
    save_ai_provider_key, save_alert_config, save_db_profile, save_localhost_profile,
    save_remote_link, save_theme_name, save_workspace_roots, scan_bloat, scan_workspaces,
    send_desktop_notification, stop_podman_container, terminate_process, test_db_connection,
    throttle_process, timer_status, upload_pending,
};
use crossterm::event::{self, Event, KeyCode, KeyEventKind, KeyModifiers};
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::Marker;
use ratatui::text::{Line, Span};
use ratatui::widgets::canvas::{Canvas, Line as CanvasLine, Points};
use ratatui::widgets::{
    Block, BorderType, Borders, Cell, Clear, Paragraph, Row, Table, TableState, Wrap,
};

use crate::ui::{format_bytes, format_uptime};

/// Curated color themes for Cremlyn's interactive TUI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ThemeId {
    CremlynForest,
    WineSand,
    CoolTealIce,
    BlackLime,
    ObsidianSunburst,
    EspressoMango,
    PrismRainbow,
    MidnightCobalt,
    ObsidianAmber,
    NordicFrost,
    TwilightRose,
    MochaLavender,
    CrimsonForge,
    PhosphorMono,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ThemePalette {
    canvas: Color,
    forest: Color,
    border: Color,
    butter: Color,
    sage: Color,
    mint: Color,
    amber: Color,
    coral: Color,
}

impl ThemeId {
    const ALL: [ThemeId; 14] = [
        ThemeId::CremlynForest,
        ThemeId::WineSand,
        ThemeId::CoolTealIce,
        ThemeId::BlackLime,
        ThemeId::ObsidianSunburst,
        ThemeId::EspressoMango,
        ThemeId::PrismRainbow,
        ThemeId::MidnightCobalt,
        ThemeId::ObsidianAmber,
        ThemeId::NordicFrost,
        ThemeId::TwilightRose,
        ThemeId::MochaLavender,
        ThemeId::CrimsonForge,
        ThemeId::PhosphorMono,
    ];

    fn slug(self) -> &'static str {
        match self {
            Self::CremlynForest => "cremlyn",
            Self::WineSand => "wine-sand",
            Self::CoolTealIce => "cool-teal",
            Self::BlackLime => "black-lime",
            Self::ObsidianSunburst => "obsidian-sunburst",
            Self::EspressoMango => "espresso-mango",
            Self::PrismRainbow => "rainbow",
            Self::MidnightCobalt => "midnight",
            Self::ObsidianAmber => "obsidian",
            Self::NordicFrost => "nordic",
            Self::TwilightRose => "twilight",
            Self::MochaLavender => "mocha",
            Self::CrimsonForge => "crimson",
            Self::PhosphorMono => "mono",
        }
    }

    fn from_slug(slug: &str) -> Self {
        match slug.trim().to_ascii_lowercase().as_str() {
            "wine-sand" | "wine" => Self::WineSand,
            "cool-teal" | "teal-ice" => Self::CoolTealIce,
            "black-lime" | "lime" => Self::BlackLime,
            "obsidian-sunburst" | "sunburst" => Self::ObsidianSunburst,
            "espresso-mango" | "espresso" | "mango" => Self::EspressoMango,
            "rainbow" | "prism" => Self::PrismRainbow,
            "midnight" => Self::MidnightCobalt,
            "obsidian" => Self::ObsidianAmber,
            "nordic" => Self::NordicFrost,
            "twilight" | "sakura" => Self::TwilightRose,
            "mocha" | "catppuccin" => Self::MochaLavender,
            "crimson" => Self::CrimsonForge,
            "mono" | "phosphor" => Self::PhosphorMono,
            _ => Self::CremlynForest,
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::CremlynForest => "Cremlyn Forest",
            Self::WineSand => "Wine & Sand",
            Self::CoolTealIce => "Cool Teal & Ice",
            Self::BlackLime => "Black & Lime",
            Self::ObsidianSunburst => "Obsidian & Sunburst",
            Self::EspressoMango => "Espresso & Mango",
            Self::PrismRainbow => "Prism Rainbow",
            Self::MidnightCobalt => "Midnight Cobalt",
            Self::ObsidianAmber => "Obsidian Amber",
            Self::NordicFrost => "Nordic Frost",
            Self::TwilightRose => "Twilight Rose",
            Self::MochaLavender => "Mocha Lavender",
            Self::CrimsonForge => "Crimson Forge",
            Self::PhosphorMono => "Phosphor Mono",
        }
    }

    fn tagline(self) -> &'static str {
        match self {
            Self::CremlynForest => "Signature deep emerald observatory with warm butter highlights",
            Self::WineSand => "Rich wine red (#7F011F) paired with warm light sand (#F5EBD0)",
            Self::CoolTealIce => {
                "Vivid cool teal (#0096C7) contrasted with crisp icy white (#F1FAFE)"
            }
            Self::BlackLime => "Pure OLED black (#000000) charged with electric lime (#C6FF34)",
            Self::ObsidianSunburst => {
                "Deep obsidian purple (#3C1950) lit by sunburst yellow (#FFEB55)"
            }
            Self::EspressoMango => {
                "Dark espresso brown (#2C1F14) with mango orange (#FF9F1C) and vanilla (#FFF1D6)"
            }
            Self::PrismRainbow => {
                "Animated full-spectrum rainbow flowing across borders, waves & gauges"
            }
            Self::MidnightCobalt => "Cool cobalt-indigo telemetry deck with crisp ice-cyan accents",
            Self::ObsidianAmber => "Retro phosphor terminal in dark obsidian and molten gold",
            Self::NordicFrost => "Calm arctic slate palette with crisp frost and aurora tones",
            Self::TwilightRose => "Velvet twilight plum paired with warm blossom highlights",
            Self::MochaLavender => "Soft pastel lavender and pistachio on deep mocha night",
            Self::CrimsonForge => "Dark volcanic iron with ember highlights and warm ivory",
            Self::PhosphorMono => "Minimalist high-contrast monochrome instrument display",
        }
    }

    fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|&candidate| candidate == self)
            .unwrap_or(0)
    }

    fn palette(self) -> ThemePalette {
        match self {
            Self::CremlynForest => ThemePalette {
                canvas: Color::Rgb(4, 24, 21),
                forest: Color::Rgb(1, 62, 55),
                border: Color::Rgb(34, 122, 108),
                butter: Color::Rgb(255, 239, 179),
                sage: Color::Rgb(134, 176, 166),
                mint: Color::Rgb(92, 201, 154),
                amber: Color::Rgb(242, 193, 102),
                coral: Color::Rgb(232, 116, 97),
            },
            Self::WineSand => ThemePalette {
                canvas: Color::Rgb(44, 4, 14),
                forest: Color::Rgb(127, 1, 31),
                border: Color::Rgb(172, 56, 82),
                butter: Color::Rgb(245, 235, 208),
                sage: Color::Rgb(210, 178, 166),
                mint: Color::Rgb(176, 218, 182),
                amber: Color::Rgb(246, 204, 118),
                coral: Color::Rgb(252, 112, 128),
            },
            Self::CoolTealIce => ThemePalette {
                canvas: Color::Rgb(4, 34, 48),
                forest: Color::Rgb(6, 78, 108),
                border: Color::Rgb(0, 150, 199),
                butter: Color::Rgb(241, 250, 254),
                sage: Color::Rgb(172, 216, 234),
                mint: Color::Rgb(190, 248, 242),
                amber: Color::Rgb(252, 214, 122),
                coral: Color::Rgb(250, 120, 130),
            },
            Self::BlackLime => ThemePalette {
                canvas: Color::Rgb(0, 0, 0),
                forest: Color::Rgb(22, 30, 8),
                border: Color::Rgb(104, 146, 30),
                butter: Color::Rgb(198, 255, 52),
                sage: Color::Rgb(158, 178, 128),
                mint: Color::Rgb(156, 242, 92),
                amber: Color::Rgb(250, 214, 72),
                coral: Color::Rgb(255, 96, 96),
            },
            Self::ObsidianSunburst => ThemePalette {
                canvas: Color::Rgb(22, 8, 32),
                forest: Color::Rgb(60, 25, 80),
                border: Color::Rgb(128, 74, 164),
                butter: Color::Rgb(255, 235, 85),
                sage: Color::Rgb(194, 168, 216),
                mint: Color::Rgb(142, 226, 188),
                amber: Color::Rgb(255, 194, 82),
                coral: Color::Rgb(248, 108, 134),
            },
            Self::EspressoMango => ThemePalette {
                canvas: Color::Rgb(44, 31, 20),
                forest: Color::Rgb(76, 52, 32),
                border: Color::Rgb(178, 114, 44),
                butter: Color::Rgb(255, 241, 214),
                sage: Color::Rgb(204, 182, 156),
                mint: Color::Rgb(156, 218, 142),
                amber: Color::Rgb(255, 159, 28),
                coral: Color::Rgb(238, 102, 86),
            },
            Self::PrismRainbow => ThemePalette {
                canvas: Color::Rgb(10, 12, 16),
                forest: Color::Rgb(30, 34, 42),
                border: Color::Rgb(78, 214, 255),
                butter: Color::Rgb(255, 224, 92),
                sage: Color::Rgb(178, 186, 198),
                mint: Color::Rgb(86, 240, 154),
                amber: Color::Rgb(255, 152, 58),
                coral: Color::Rgb(255, 84, 112),
            },
            Self::MidnightCobalt => ThemePalette {
                canvas: Color::Rgb(7, 13, 28),
                forest: Color::Rgb(16, 32, 62),
                border: Color::Rgb(54, 96, 158),
                butter: Color::Rgb(182, 234, 255),
                sage: Color::Rgb(138, 168, 206),
                mint: Color::Rgb(86, 216, 206),
                amber: Color::Rgb(246, 198, 110),
                coral: Color::Rgb(242, 110, 126),
            },
            Self::ObsidianAmber => ThemePalette {
                canvas: Color::Rgb(13, 12, 11),
                forest: Color::Rgb(36, 30, 24),
                border: Color::Rgb(122, 98, 66),
                butter: Color::Rgb(255, 214, 128),
                sage: Color::Rgb(176, 164, 146),
                mint: Color::Rgb(152, 208, 132),
                amber: Color::Rgb(248, 168, 76),
                coral: Color::Rgb(236, 104, 88),
            },
            Self::NordicFrost => ThemePalette {
                canvas: Color::Rgb(22, 27, 36),
                forest: Color::Rgb(42, 52, 68),
                border: Color::Rgb(82, 104, 132),
                butter: Color::Rgb(228, 240, 250),
                sage: Color::Rgb(156, 174, 196),
                mint: Color::Rgb(136, 202, 198),
                amber: Color::Rgb(235, 203, 139),
                coral: Color::Rgb(218, 108, 118),
            },
            Self::TwilightRose => ThemePalette {
                canvas: Color::Rgb(22, 13, 24),
                forest: Color::Rgb(52, 26, 54),
                border: Color::Rgb(132, 74, 128),
                butter: Color::Rgb(255, 214, 228),
                sage: Color::Rgb(188, 154, 186),
                mint: Color::Rgb(134, 214, 184),
                amber: Color::Rgb(248, 192, 126),
                coral: Color::Rgb(242, 108, 136),
            },
            Self::MochaLavender => ThemePalette {
                canvas: Color::Rgb(20, 20, 32),
                forest: Color::Rgb(42, 42, 66),
                border: Color::Rgb(96, 100, 142),
                butter: Color::Rgb(206, 188, 255),
                sage: Color::Rgb(166, 174, 206),
                mint: Color::Rgb(160, 224, 164),
                amber: Color::Rgb(249, 202, 138),
                coral: Color::Rgb(242, 128, 150),
            },
            Self::CrimsonForge => ThemePalette {
                canvas: Color::Rgb(20, 10, 12),
                forest: Color::Rgb(54, 20, 24),
                border: Color::Rgb(138, 58, 64),
                butter: Color::Rgb(255, 224, 184),
                sage: Color::Rgb(188, 152, 150),
                mint: Color::Rgb(118, 202, 176),
                amber: Color::Rgb(248, 178, 92),
                coral: Color::Rgb(252, 106, 106),
            },
            Self::PhosphorMono => ThemePalette {
                canvas: Color::Rgb(10, 12, 12),
                forest: Color::Rgb(32, 36, 36),
                border: Color::Rgb(96, 102, 102),
                butter: Color::Rgb(242, 246, 246),
                sage: Color::Rgb(158, 166, 166),
                mint: Color::Rgb(206, 214, 214),
                amber: Color::Rgb(226, 206, 154),
                coral: Color::Rgb(228, 120, 120),
            },
        }
    }
}

thread_local! {
    static ACTIVE_THEME: std::cell::Cell<ThemeId> = const { std::cell::Cell::new(ThemeId::CremlynForest) };
}

#[inline]
fn active_theme() -> ThemeId {
    ACTIVE_THEME.with(std::cell::Cell::get)
}

#[inline]
fn set_active_theme(theme: ThemeId) {
    ACTIVE_THEME.with(|cell| cell.set(theme));
}

#[inline]
fn palette() -> ThemePalette {
    active_theme().palette()
}

fn color_hex(color: Color) -> String {
    match color {
        Color::Rgb(r, g, b) => format!("#{r:02X}{g:02X}{b:02X}"),
        _ => String::from("#------"),
    }
}

const HISTORY_CAP: usize = 90;
const FLIGHT_CAP: usize = 60;
const TUI_PROCESS_LIMIT: usize = 80;
const SLOW_REFRESH_EVERY_TICKS: u64 = 4;
const TOAST_DURATION: Duration = Duration::from_secs(4);
const TYPING_TICK_MS: u64 = 25;
const SPEED_PRESETS_MS: &[u64] = &[500, 1_000, 2_000, 5_000];
const DIAMOND_PULSE: &[&str] = &["◇", "◈", "◆", "◈"];
const DIAMOND_WAVE: &[&str] = &["◆◇◇", "◈◆◇", "◇◈◆", "◇◇◈", "◇◈◇", "◈◇◇"];
const SPLASH_DURATION: Duration = Duration::from_millis(2_600);
const SPLASH_FADE_DURATION: Duration = Duration::from_millis(720);
const SPLASH_FRAME_MS: u64 = 25;
const DASHBOARD_ENTRANCE_DURATION: Duration = Duration::from_millis(1_100);
const TAB_REVEAL_DURATION: Duration = Duration::from_millis(560);
const OVERLAY_REVEAL_DURATION: Duration = Duration::from_millis(480);
const EXIT_FADE_DURATION: Duration = Duration::from_millis(520);
const DASHBOARD_ENTRANCE_FRAME_MS: u64 = 20;
const VISUAL_TICK_MS: u64 = 50;
const SPLASH_LOGO: &[&str] = &[
    "▄█████▄ ██████▄ ▄██████ ██▄   ▄██ ██     ██    ██ ██▄   ██ ",
    "██░░░░░░██░░░██░██░░░░░░████▄████░██░     ▀█▄▄█▀░░██▀█▄ ██░",
    "██░     █████▀░░█████▀  ██░▀█▀░██░██░      ░██░░░ ██░▀█▄██░",
    "██░     ██░░▀█▄ ██░░░░░ ██░ ░░░██░██░       ██░   ██░ ░▀██░",
    "▀█████▀ ██░  ██░▀██████ ██░    ██░▀█████    ██░   ██░   ██░",
    " ░░░░░░░ ░░   ░░ ░░░░░░░ ░░     ░░ ░░░░░░    ░░    ░░    ░░",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RightTab {
    Processes,
    Gpu,
    Projects,
    AiChat,
    History,
}

impl RightTab {
    fn next(self) -> Self {
        match self {
            Self::Processes => Self::Gpu,
            Self::Gpu => Self::Projects,
            Self::Projects => Self::AiChat,
            Self::AiChat => Self::History,
            Self::History => Self::Processes,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SortMode {
    Memory,
    Cpu,
    Io,
}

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
struct WorkspacePicker {
    mode: WorkspacePickerMode,
    state: TableState,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProjectSyncBadge {
    Checking,
    Status { pull: usize, push: usize },
    Synced,
    Error,
}

/// Row filter for the `◆ SERVER SYNC` overlay so legacy server-only files can be hidden or acted
/// on separately instead of forcing a pull of the whole remote tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SyncDiffFilter {
    All,
    PullFirst,
    ServerOnly,
    ToUpload,
}

impl SyncDiffFilter {
    fn next(self) -> Self {
        match self {
            Self::All => Self::PullFirst,
            Self::PullFirst => Self::ServerOnly,
            Self::ServerOnly => Self::ToUpload,
            Self::ToUpload => Self::All,
        }
    }

    fn label(self) -> &'static str {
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
    fn matches(self, kind: SyncItemKind) -> bool {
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
fn filtered_sync_indices(report: &SyncDiffReport, filter: SyncDiffFilter) -> Vec<usize> {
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
fn fit_sync_footer(chips: &[(String, u8)], budget: usize) -> String {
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
fn default_sync_filter(report: &SyncDiffReport) -> SyncDiffFilter {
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
fn scoped_sync_report(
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
enum ProjectGitBadge {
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
    fn from_report(report: &GitSyncReport) -> Self {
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
enum LastProjectSync {
    Remote,
    Git,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryTab {
    Vitals,
    SyncLog,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HistoryWindow {
    Hours24,
    Days7,
    Days30,
}

impl HistoryWindow {
    fn label(self) -> &'static str {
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

    fn next(self) -> Self {
        match self {
            Self::Hours24 => Self::Days7,
            Self::Days7 => Self::Days30,
            Self::Days30 => Self::Hours24,
        }
    }
}

struct ProjectScanResult {
    projects: Vec<ProjectInfo>,
    remotes: HashMap<PathBuf, ResolvedRemote>,
    dbs: HashMap<PathBuf, ProjectDbConfig>,
    announce_count: bool,
}

enum SyncWorkerMsg {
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

#[derive(Debug, Clone)]
enum Overlay {
    None,
    Inspect(ProcessDetail),
    InspectProject(ProjectInfo),
    ManageWorkspaces(WorkspacePicker),
    SyncDiff {
        project_path: PathBuf,
        remote: ResolvedRemote,
        report: SyncDiffReport,
        selected: HashSet<String>,
        filter: SyncDiffFilter,
        state: TableState,
    },
    /// Full list of per-file transfer errors, so a partially failed pull/upload can be inspected
    /// instead of vanishing into a one-line toast.
    SyncErrors {
        project_path: PathBuf,
        target_name: String,
        errors: Vec<String>,
        state: TableState,
    },
    ConfirmUpload {
        project_path: PathBuf,
        remote: ResolvedRemote,
        report: SyncDiffReport,
        return_report: SyncDiffReport,
        selected: HashSet<String>,
        filter: SyncDiffFilter,
    },
    ConfirmPull {
        project_path: PathBuf,
        remote: ResolvedRemote,
        report: SyncDiffReport,
        return_report: SyncDiffReport,
        selected: HashSet<String>,
        filter: SyncDiffFilter,
    },
    GitSyncDiff {
        project_path: PathBuf,
        report: GitSyncReport,
        selected: HashSet<String>,
        state: TableState,
    },
    ConfirmGitPull {
        project_path: PathBuf,
        report: GitSyncReport,
    },
    ConfirmGitPush {
        project_path: PathBuf,
        report: GitSyncReport,
    },
    GitCommitInput {
        project_path: PathBuf,
        report: GitSyncReport,
        selected_paths: Vec<String>,
        selected: HashSet<String>,
        input: String,
    },
    FileDiff {
        title: String,
        subtitle: String,
        lines: Vec<String>,
        scroll: u16,
        return_to: Box<Overlay>,
    },
    Help,
    RemotePassword {
        project_path: PathBuf,
        remote: ResolvedRemote,
        input: String,
    },
    LinkRemote {
        project_path: PathBuf,
        project_name: String,
        candidates: Vec<ResolvedRemote>,
        state: TableState,
        custom_uri: Option<String>,
    },
    ConfirmKill {
        pid: u32,
        name: String,
    },
    ApproveTool(PendingToolApproval),
    ChatHistory {
        sessions: Vec<ChatSessionSummary>,
        state: TableState,
    },
    ModelPicker {
        presets: Vec<AiModelPreset>,
        state: TableState,
        custom_input: Option<String>,
    },
    EffortPicker {
        state: TableState,
    },
    BloatCleaner {
        scope_label: String,
        root: PathBuf,
        scan: Option<BloatScan>,
        selected: HashSet<PathBuf>,
        state: TableState,
        pending_confirm: bool,
    },
    Maintenance {
        options: RefreshOptions,
        plan: RefreshPlan,
        selected_row: usize,
        pending_confirm: bool,
    },
    DevOps {
        items: Vec<DevOpsItem>,
        state: TableState,
        pending_confirm: Option<DevOpsAction>,
    },
    LogView {
        title: String,
        subtitle: String,
        lines: Vec<String>,
        scroll: u16,
        return_to: Box<Overlay>,
    },
    AlertsConfig {
        config: AlertConfig,
        selected_row: usize,
        dirty: bool,
    },
    CommandPalette {
        query: String,
        state: TableState,
    },
    FlightRecorder {
        cursor: usize,
        show_peak: bool,
    },
    PauseMenu {
        selected: usize,
    },
    Settings {
        tab: SettingsTab,
        selected_row: usize,
        theme_idx: usize,
    },
    Localhost {
        project_name: String,
        project_path: PathBuf,
        stacks: Vec<String>,
        presets: Vec<LocalhostPreset>,
        selected: usize,
        custom_input: Option<String>,
    },
    DatabaseConfig {
        project_name: String,
        project_path: PathBuf,
        config: ProjectDbConfig,
        selected_field: usize,
        editing: bool,
        pending_env_confirm: bool,
    },
    AiKeys {
        providers: Vec<AiProviderKeyStatus>,
        selected: usize,
        key_input: Option<String>,
        return_to_settings: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SettingsTab {
    General,
    Appearance,
}

#[derive(Debug, Clone)]
struct FlightFrame {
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

struct ProcessGroupRow {
    label: String,
    is_project: bool,
    lead_pid: u32,
    count: usize,
    memory_bytes: u64,
    cpu_usage_percent: f32,
    io_bytes_per_sec: u64,
    ports: Vec<u16>,
    has_d_state: bool,
}

#[derive(Debug, Clone)]
enum DevOpsItem {
    Port(ListeningPort),
    Container(ContainerInfo),
    FailedUnit(String),
}

#[derive(Debug, Clone)]
enum DevOpsAction {
    KillPortPid { pid: u32, label: String },
    StopContainer(String),
    RestartUnit(String),
    ResetFailedUnit(String),
}

enum MaintWorkerMsg {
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

struct PaletteItem {
    category: &'static str,
    label: String,
    hint: &'static str,
    target: PaletteTarget,
}

enum ChatWorkerMsg {
    Progress(String),
    Done(Box<std::result::Result<AgentTurn, String>>),
}

struct TypingAnimation {
    full_text: String,
    total_chars: usize,
    shown_chars: usize,
    chars_per_tick: usize,
    last_step: Instant,
}

impl TypingAnimation {
    fn new(full_text: String) -> Self {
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

struct Toast {
    message: String,
    is_error: bool,
    shown_at: Instant,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChatRole {
    User,
    Assistant,
    Tool,
    System,
}

#[derive(Debug, Clone)]
struct ChatEntry {
    role: ChatRole,
    text: String,
}

fn clamp_table_selection(state: &mut TableState, len: usize) {
    if len == 0 {
        state.select(None);
    } else {
        let clamped = state.selected().map_or(0, |idx| idx.min(len - 1));
        state.select(Some(clamped));
    }
}

fn step_table_selection(state: &mut TableState, len: usize, delta: isize) {
    if len == 0 {
        state.select(None);
        return;
    }
    let cur = state.selected().unwrap_or(0) as isize;
    let next = (cur + delta).clamp(0, len.saturating_sub(1) as isize) as usize;
    state.select(Some(next));
}

struct App {
    status: SystemStatus,
    cpu_history: VecDeque<f64>,
    ram_history: VecDeque<f64>,
    net_history: VecDeque<u64>,
    net_tx_history: VecDeque<u64>,
    gpus: Vec<GpuSnapshot>,
    gpu_idx: usize,
    gpu_history: VecDeque<f64>,
    known_ports: HashSet<u16>,
    observatory_summary: String,
    sort_mode: SortMode,
    group_processes: bool,
    filter_query: String,
    filter_active: bool,
    overlay: Overlay,
    toast: Option<Toast>,
    table_state: TableState,
    right_tab: RightTab,
    workspace_roots: Vec<PathBuf>,
    projects: Vec<ProjectInfo>,
    projects_loaded: bool,
    project_table_state: TableState,
    project_remotes: HashMap<PathBuf, ResolvedRemote>,
    project_sync_badges: HashMap<PathBuf, ProjectSyncBadge>,
    project_sync_cache: HashMap<PathBuf, (ResolvedRemote, SyncDiffReport)>,
    /// Per-file errors from the most recent pull/upload, kept so `[e]` can open the full list
    /// instead of losing them when the toast expires.
    sync_errors: Vec<String>,
    project_git_badges: HashMap<PathBuf, ProjectGitBadge>,
    project_git_cache: HashMap<PathBuf, GitSyncReport>,
    project_last_sync: HashMap<PathBuf, LastProjectSync>,
    project_scan_rx: Option<Receiver<ProjectScanResult>>,
    sync_rx: Option<Receiver<SyncWorkerMsg>>,
    sync_status_text: Option<String>,
    speed_idx: usize,
    tick_count: u64,
    chat_session_id: String,
    chat_input: String,
    chat_cursor: usize,
    chat_messages: Vec<ChatEntry>,
    chat_scroll_from_bottom: u16,
    chat_thinking: bool,
    chat_progress_text: String,
    chat_typing: Option<TypingAnimation>,
    chat_model: String,
    chat_effort: AiEffort,
    chat_has_key: bool,
    chat_interaction_id: Option<String>,
    chat_rx: Option<Receiver<ChatWorkerMsg>>,
    history_tab: HistoryTab,
    history_window: HistoryWindow,
    history_report: Option<HistoryReport>,
    history_vitals_state: TableState,
    history_activities: Vec<SyncActivityRecord>,
    history_sync_state: TableState,
    history_file_scroll: u16,
    alert_config: AlertConfig,
    active_alerts: Vec<AlertFinding>,
    last_notified_alerts: HashMap<&'static str, Instant>,
    flight_ring: VecDeque<FlightFrame>,
    peak_flight: Option<FlightFrame>,
    bottleneck: BottleneckReport,
    maint_rx: Option<Receiver<MaintWorkerMsg>>,
    entrance_start: Option<Instant>,
    tab_reveal_start: Option<Instant>,
    anim_frame: usize,
    disp_cpu: f64,
    disp_cores: Vec<f64>,
    core_peaks: Vec<f64>,
    disp_ram: f64,
    disp_swap: f64,
    disp_gpu: f64,
    last_visual_step: Instant,
    ui_phase: usize,
    animations_enabled: bool,
    overlay_reveal_start: Option<Instant>,
    overlay_close_start: Option<Instant>,
    last_overlay_cells: Vec<(u16, u16, ratatui::buffer::Cell)>,
    last_overlay_kind: Option<std::mem::Discriminant<Overlay>>,
    saved_theme: ThemeId,
    localhost_profiles: BTreeMap<PathBuf, SavedLocalhostProfile>,
    dev_servers: HashMap<PathBuf, ManagedDevServer>,
    project_dbs: HashMap<PathBuf, ProjectDbConfig>,
    db_profiles: BTreeMap<PathBuf, SavedDbProfile>,
    db_test_results: HashMap<PathBuf, DbCheckResult>,
}

impl App {
    fn new(initial: SystemStatus, interval_secs: u64) -> Self {
        let target_ms = interval_secs.saturating_mul(1_000);
        let speed_idx = SPEED_PRESETS_MS
            .iter()
            .position(|&ms| ms >= target_ms)
            .unwrap_or(SPEED_PRESETS_MS.len() - 1);

        let gateway = GeminiGateway::from_env(None).ok();
        let chat_model = gateway
            .as_ref()
            .map(|g| g.model().to_string())
            .unwrap_or_else(|| String::from(DEFAULT_GEMINI_MODEL));
        let chat_has_key = gateway.is_some() || resolve_api_key().is_some();

        let known_ports: HashSet<u16> = initial.listening_ports.iter().map(|p| p.port).collect();
        let initial_bottleneck = diagnose_bottleneck(&initial, &[]);

        let init_cpu = f64::from(initial.cpu_usage_percent).clamp(0.0, 100.0);
        let init_cores: Vec<f64> = initial
            .per_core_usage
            .iter()
            .map(|&v| f64::from(v).clamp(0.0, 100.0))
            .collect();
        let init_ram =
            ratio_percent(initial.memory.used_bytes, initial.memory.total_bytes).clamp(0.0, 100.0);
        let init_swap = if initial.memory.swap_total_bytes > 0 {
            ratio_percent(
                initial.memory.swap_used_bytes,
                initial.memory.swap_total_bytes,
            )
            .clamp(0.0, 100.0)
        } else {
            0.0
        };

        let mut app = Self {
            status: initial,
            cpu_history: VecDeque::with_capacity(HISTORY_CAP),
            ram_history: VecDeque::with_capacity(HISTORY_CAP),
            net_history: VecDeque::with_capacity(32),
            net_tx_history: VecDeque::with_capacity(32),
            gpus: Vec::new(),
            gpu_idx: 0,
            gpu_history: VecDeque::with_capacity(HISTORY_CAP),
            known_ports,
            observatory_summary: String::from("local sqlite · ready"),
            sort_mode: SortMode::Memory,
            group_processes: false,
            filter_query: String::new(),
            filter_active: false,
            overlay: Overlay::None,
            toast: None,
            table_state: TableState::default(),
            right_tab: RightTab::Processes,
            workspace_roots: load_workspace_roots(),
            projects: Vec::new(),
            projects_loaded: false,
            project_table_state: TableState::default(),
            project_remotes: HashMap::new(),
            project_sync_badges: HashMap::new(),
            project_sync_cache: HashMap::new(),
            sync_errors: Vec::new(),
            project_git_badges: HashMap::new(),
            project_git_cache: HashMap::new(),
            project_last_sync: HashMap::new(),
            project_scan_rx: None,
            sync_rx: None,
            sync_status_text: None,
            speed_idx,
            tick_count: 0,
            chat_session_id: new_chat_session_id("tui"),
            chat_input: String::new(),
            chat_cursor: 0,
            chat_messages: Vec::new(),
            chat_scroll_from_bottom: 0,
            chat_thinking: false,
            chat_progress_text: String::new(),
            chat_typing: None,
            chat_model,
            chat_effort: AiEffort::default(),
            chat_has_key,
            chat_interaction_id: None,
            chat_rx: None,
            history_tab: HistoryTab::Vitals,
            history_window: HistoryWindow::Hours24,
            history_report: None,
            history_vitals_state: TableState::default(),
            history_activities: Vec::new(),
            history_sync_state: TableState::default(),
            history_file_scroll: 0,
            alert_config: load_alert_config(),
            active_alerts: Vec::new(),
            last_notified_alerts: HashMap::new(),
            flight_ring: VecDeque::with_capacity(FLIGHT_CAP),
            peak_flight: None,
            bottleneck: initial_bottleneck,
            maint_rx: None,
            entrance_start: None,
            tab_reveal_start: None,
            anim_frame: 0,
            disp_cpu: init_cpu,
            disp_cores: init_cores.clone(),
            core_peaks: init_cores,
            disp_ram: init_ram,
            disp_swap: init_swap,
            disp_gpu: 0.0,
            last_visual_step: Instant::now(),
            ui_phase: 0,
            animations_enabled: false,
            overlay_reveal_start: None,
            overlay_close_start: None,
            last_overlay_cells: Vec::new(),
            last_overlay_kind: None,
            saved_theme: active_theme(),
            localhost_profiles: BTreeMap::new(),
            dev_servers: HashMap::new(),
            project_dbs: HashMap::new(),
            db_profiles: BTreeMap::new(),
            db_test_results: HashMap::new(),
        };
        app.refresh_alerts(false);
        app.record_history();
        app.clamp_selection();
        app
    }

    /// Kick off a non-blocking background scan of all watched workspace folders and their remotes.
    ///
    /// Replaces any older in-flight scan receiver so rapid folder toggles never block the UI thread
    /// and stale results are dropped automatically.
    fn start_project_refresh(&mut self, announce_count: bool) {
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

    fn poll_project_scan(&mut self) -> bool {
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

    fn trigger_project_sync(&mut self, project: &ProjectInfo) {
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

    fn start_remote_diff(&mut self, project_path: PathBuf, mut remote: ResolvedRemote) {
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
            let res = diff_remote(&remote.target, &remote.auth, &project_path)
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
            let res = diff_git_repo(&project_path)
                .map(Box::new)
                .map_err(|e| e.to_string());
            let _ = tx.send(SyncWorkerMsg::GitDiff {
                project_path,
                result: res,
            });
        });
    }

    fn trigger_git_sync(&mut self, project: &ProjectInfo) {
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
            let refreshed = diff_git_repo(&project_path).ok().map(Box::new);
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
            let refreshed = diff_git_repo(&project_path).ok().map(Box::new);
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
            let refreshed = diff_git_repo(&project_path).ok().map(Box::new);
            let _ = tx.send(SyncWorkerMsg::GitAction {
                project_path,
                reopen_modal: false,
                result: res,
                refreshed,
            });
        });
    }

    fn switch_right_tab(&mut self, tab: RightTab, store: Option<&HistoryStore>) {
        if tab != self.right_tab {
            self.tab_reveal_start = Some(Instant::now());
        }
        if tab == RightTab::History && self.right_tab == RightTab::Projects {
            self.history_tab = HistoryTab::SyncLog;
        }
        self.right_tab = tab;
        match tab {
            RightTab::Projects => self.ensure_projects_loaded(),
            RightTab::AiChat => self.chat_scroll_from_bottom = 0,
            RightTab::History => self.refresh_history_tab(store),
            RightTab::Processes | RightTab::Gpu => {}
        }
    }

    fn filtered_history_snapshots(&self) -> Vec<&cremlyn_core::SnapshotRecord> {
        let q = if self.right_tab == RightTab::History {
            self.filter_query.as_str()
        } else {
            ""
        };
        filter_history_snapshots(self.history_report.as_ref(), q)
    }

    fn filtered_history_activities(&self) -> Vec<&SyncActivityRecord> {
        let q = if self.right_tab == RightTab::History {
            self.filter_query.as_str()
        } else {
            ""
        };
        filter_history_activities(&self.history_activities, q)
    }

    fn clamp_history_selection(&mut self) {
        let snap_len = self.filtered_history_snapshots().len();
        clamp_table_selection(&mut self.history_vitals_state, snap_len);
        let prev_sync = self.history_sync_state.selected();
        let act_len = self.filtered_history_activities().len();
        clamp_table_selection(&mut self.history_sync_state, act_len);
        if self.history_sync_state.selected() != prev_sync || act_len == 0 {
            self.history_file_scroll = 0;
        }
    }

    fn refresh_history_tab(&mut self, store: Option<&HistoryStore>) {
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

    fn move_history_selection(&mut self, delta: isize) {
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

    fn select_history_edge(&mut self, first: bool) {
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

    fn scroll_history_files(&mut self, delta: i16) {
        if self.history_tab != HistoryTab::SyncLog {
            let step = if delta > 0 { 5 } else { -5 };
            self.move_history_selection(step);
            return;
        }
        if delta < 0 {
            self.history_file_scroll = self
                .history_file_scroll
                .saturating_sub(delta.unsigned_abs());
            return;
        }
        let file_len = self
            .history_sync_state
            .selected()
            .and_then(|idx| self.filtered_history_activities().get(idx).copied())
            .map_or(0, |a| a.files.len());
        let max_scroll = file_len.saturating_sub(1) as u16;
        self.history_file_scroll = self
            .history_file_scroll
            .saturating_add(delta as u16)
            .min(max_scroll);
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

    fn refresh_alerts(&mut self, notify: bool) {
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

    fn open_bloat_cleaner(&mut self, scope_label: String, root: PathBuf) {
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

    fn open_maintenance_overlay(&mut self) {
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

    fn open_dev_ops_overlay(&mut self) {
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

    fn open_alerts_overlay(&mut self) {
        self.overlay = Overlay::AlertsConfig {
            config: self.alert_config.clone(),
            selected_row: 0,
            dirty: false,
        };
    }

    fn open_command_palette(&mut self) {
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
            PaletteTarget::OpenHelp => self.overlay = Overlay::Help,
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

    fn poll_maint_worker(&mut self) -> bool {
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

    fn poll_sync_worker(&mut self, store: Option<&HistoryStore>) {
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

    fn open_workspace_picker(&mut self) {
        let mut state = TableState::default();
        if !self.workspace_roots.is_empty() {
            state.select(Some(0));
        }
        self.overlay = Overlay::ManageWorkspaces(WorkspacePicker {
            mode: WorkspacePickerMode::Saved,
            state,
        });
    }

    fn ensure_projects_loaded(&mut self) {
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

    fn selected_project(&self) -> Option<ProjectInfo> {
        let idx = self.project_table_state.selected()?;
        match self.visible_project_rows().get(idx) {
            Some(ProjectListRow::Project(p)) => Some((*p).clone()),
            _ => None,
        }
    }

    fn load_saved_localhost_profiles(&mut self) {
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

    fn open_database_config_overlay(&mut self, project: &ProjectInfo) {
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

    fn open_localhost_overlay(&mut self, project: &ProjectInfo) {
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

    fn stop_all_dev_servers(&mut self) {
        for (_, mut server) in self.dev_servers.drain() {
            server.stop();
        }
    }

    fn poll_dev_servers(&mut self) -> bool {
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

    fn clamp_project_selection(&mut self) {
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

    fn move_project_selection(&mut self, delta: isize) {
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

    fn select_first_project(&mut self) {
        if let Some(&first) = self.project_row_indices().first() {
            self.project_table_state.select(Some(first));
        }
    }

    fn select_last_project(&mut self) {
        if let Some(&last) = self.project_row_indices().last() {
            self.project_table_state.select(Some(last));
        }
    }

    fn tick_typing(&mut self) {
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

    fn finish_typing(&mut self) {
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

    fn start_entrance_animation(&mut self) {
        self.animations_enabled = true;
        self.entrance_start = Some(Instant::now());
    }

    fn anim_progress(slot: Option<Instant>, dur: Duration) -> Option<f64> {
        let elapsed = slot?.elapsed();
        (elapsed < dur).then(|| {
            let t = (elapsed.as_secs_f64() / dur.as_secs_f64()).clamp(0.0, 1.0);
            // Smoothstep easing so pixel wipes accelerate gently and settle softly.
            t * t * (3.0 - 2.0 * t)
        })
    }

    fn is_animating(&self) -> bool {
        Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION).is_some()
            || Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION).is_some()
            || Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION).is_some()
            || Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION).is_some()
    }

    fn refresh_animations(&mut self) {
        if Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION).is_none() {
            self.entrance_start = None;
        }
        if Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION).is_none() {
            self.tab_reveal_start = None;
        }
        if Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION).is_none() {
            self.overlay_reveal_start = None;
        }
        if self.overlay_close_start.is_some()
            && Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION).is_none()
        {
            self.overlay_close_start = None;
            if matches!(self.overlay, Overlay::None) {
                self.last_overlay_cells.clear();
            }
        }
        let next_kind =
            (!matches!(self.overlay, Overlay::None)).then(|| std::mem::discriminant(&self.overlay));
        if next_kind != self.last_overlay_kind {
            if next_kind.is_some() {
                self.overlay_close_start = None;
                self.last_overlay_cells.clear();
                if self.animations_enabled {
                    self.overlay_reveal_start = Some(Instant::now());
                }
            } else {
                self.overlay_reveal_start = None;
                if self.animations_enabled && !self.last_overlay_cells.is_empty() {
                    self.overlay_close_start = Some(Instant::now());
                } else {
                    self.last_overlay_cells.clear();
                }
            }
            self.last_overlay_kind = next_kind;
        }
    }

    fn entrance_progress(&self) -> Option<f64> {
        Self::anim_progress(self.entrance_start, DASHBOARD_ENTRANCE_DURATION)
    }

    fn tab_reveal_progress(&self) -> Option<f64> {
        Self::anim_progress(self.tab_reveal_start, TAB_REVEAL_DURATION)
    }

    fn overlay_reveal_progress(&self) -> Option<f64> {
        Self::anim_progress(self.overlay_reveal_start, OVERLAY_REVEAL_DURATION)
    }

    fn overlay_close_progress(&self) -> Option<f64> {
        Self::anim_progress(self.overlay_close_start, OVERLAY_REVEAL_DURATION)
    }

    fn target_ram_pct(&self) -> f64 {
        ratio_percent(
            self.status.memory.used_bytes,
            self.status.memory.total_bytes,
        )
        .clamp(0.0, 100.0)
    }

    fn target_swap_pct(&self) -> f64 {
        if self.status.memory.swap_total_bytes == 0 {
            0.0
        } else {
            ratio_percent(
                self.status.memory.swap_used_bytes,
                self.status.memory.swap_total_bytes,
            )
            .clamp(0.0, 100.0)
        }
    }

    fn target_gpu_pct(&self) -> f64 {
        self.gpus.get(self.gpu_idx).map_or(0.0, |g| {
            if let Some(busy) = g.busy_percent {
                f64::from(busy).clamp(0.0, 100.0)
            } else if let (Some(cur), Some(max)) = (g.cur_freq_mhz, g.max_freq_mhz)
                && max > 0
            {
                ((f64::from(cur) / f64::from(max)) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        })
    }

    fn ease_metric(current: &mut f64, target: f64) {
        let diff = target - *current;
        if diff.abs() < 0.25 {
            *current = target;
        } else {
            *current += diff * 0.36;
        }
    }

    /// Advance smoothed dashboard gauges, decaying core peaks, and heartbeat/glow phase by one step.
    fn step_visuals(&mut self) {
        self.ui_phase = self.ui_phase.wrapping_add(1);

        let target_cpu = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        let target_ram = self.target_ram_pct();
        let target_swap = self.target_swap_pct();
        let target_gpu = self.target_gpu_pct();
        Self::ease_metric(&mut self.disp_cpu, target_cpu);
        Self::ease_metric(&mut self.disp_ram, target_ram);
        Self::ease_metric(&mut self.disp_swap, target_swap);
        Self::ease_metric(&mut self.disp_gpu, target_gpu);

        let core_len = self.status.per_core_usage.len();
        if self.disp_cores.len() != core_len {
            self.disp_cores = self
                .status
                .per_core_usage
                .iter()
                .map(|&v| f64::from(v).clamp(0.0, 100.0))
                .collect();
            self.core_peaks = self.disp_cores.clone();
        } else {
            for (i, &raw) in self.status.per_core_usage.iter().enumerate() {
                let target = f64::from(raw).clamp(0.0, 100.0);
                Self::ease_metric(&mut self.disp_cores[i], target);
                let peak = &mut self.core_peaks[i];
                if self.disp_cores[i] >= *peak {
                    *peak = self.disp_cores[i];
                } else {
                    *peak = (*peak - 1.4).max(self.disp_cores[i]);
                }
            }
        }
    }

    fn metrics_settling(&self) -> bool {
        let cpu_target = f64::from(self.status.cpu_usage_percent).clamp(0.0, 100.0);
        if (self.disp_cpu - cpu_target).abs() >= 0.25
            || (self.disp_ram - self.target_ram_pct()).abs() >= 0.25
            || (self.disp_swap - self.target_swap_pct()).abs() >= 0.25
            || (self.disp_gpu - self.target_gpu_pct()).abs() >= 0.25
        {
            return true;
        }
        self.status
            .per_core_usage
            .iter()
            .enumerate()
            .any(|(i, &raw)| {
                let target = f64::from(raw).clamp(0.0, 100.0);
                let cur = self.disp_cores.get(i).copied().unwrap_or(target);
                let peak = self.core_peaks.get(i).copied().unwrap_or(cur);
                (cur - target).abs() >= 0.25 || (peak - cur) >= 1.5
            })
    }

    fn visual_cadence(&self) -> Duration {
        if self.is_animating() || self.metrics_settling() || active_theme() == ThemeId::PrismRainbow
        {
            Duration::from_millis(VISUAL_TICK_MS)
        } else if self.disp_cpu >= 65.0 || self.bottleneck.kind != BottleneckKind::Healthy {
            Duration::from_millis(120)
        } else if self.disp_cpu >= 25.0 {
            Duration::from_millis(220)
        } else {
            Duration::from_millis(380)
        }
    }

    fn tick_visuals(&mut self) -> bool {
        let cadence = self.visual_cadence();
        if self.last_visual_step.elapsed() < cadence {
            return false;
        }
        self.last_visual_step = Instant::now();
        self.step_visuals();
        true
    }

    fn load_chat_session(&mut self, store: &HistoryStore, session_id: &str) {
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
                    if let Some(id) = row.interaction_id {
                        self.chat_interaction_id = Some(id);
                    }
                    if let Some(model) = row.model {
                        self.chat_model = model;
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

    fn poll_ai_reply(&mut self, store: Option<&HistoryStore>) {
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
                        self.chat_model = reply.model.clone();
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
                                Some(&reply.model),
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

    fn open_model_picker(&mut self) {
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

    fn open_ai_keys_overlay(&mut self, return_to_settings: bool) {
        self.overlay = Overlay::AiKeys {
            providers: list_ai_provider_keys(),
            selected: 0,
            key_input: None,
            return_to_settings,
        };
    }

    fn refresh_chat_key_status(&mut self) {
        self.chat_has_key =
            GeminiGateway::from_env(Some(&self.chat_model)).is_ok() || resolve_api_key().is_some();
    }

    fn apply_model_selection(&mut self, raw: &str) {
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

    fn submit_chat_input(&mut self, store: Option<&HistoryStore>) {
        let raw = self.chat_input.trim().to_string();
        if raw.is_empty() {
            return;
        }
        self.chat_input.clear();
        self.chat_cursor = 0;
        self.chat_scroll_from_bottom = 0;

        if raw.eq_ignore_ascii_case("/new") || raw.eq_ignore_ascii_case("/clear") {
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

    fn interval(&self) -> Duration {
        Duration::from_millis(SPEED_PRESETS_MS[self.speed_idx])
    }

    fn update_gpus(&mut self, next_gpus: Vec<GpuSnapshot>) {
        self.gpus = next_gpus;
        if self.gpu_idx >= self.gpus.len() {
            self.gpu_idx = 0;
        }
        let sample = self.gpus.get(self.gpu_idx).map_or(0.0, |g| {
            if let Some(busy) = g.busy_percent {
                f64::from(busy).clamp(0.0, 100.0)
            } else if let (Some(cur), Some(max)) = (g.cur_freq_mhz, g.max_freq_mhz)
                && max > 0
            {
                ((f64::from(cur) / f64::from(max)) * 100.0).clamp(0.0, 100.0)
            } else {
                0.0
            }
        });
        if self.gpu_history.len() == HISTORY_CAP {
            self.gpu_history.pop_front();
        }
        self.gpu_history.push_back(sample);
        if self.gpu_history.len() == 1 {
            self.disp_gpu = sample;
        }
        self.refresh_alerts(true);
    }

    fn update(&mut self, next: SystemStatus) {
        let next_ports: HashSet<u16> = next.listening_ports.iter().map(|p| p.port).collect();
        // Notify user immediately when a local dev/user port opens or closes.
        if let Some(opened) = next
            .listening_ports
            .iter()
            .find(|p| !self.known_ports.contains(&p.port) && is_user_or_dev_port(p))
        {
            let label = opened
                .process
                .as_deref()
                .unwrap_or_else(|| well_known_port_label(opened.port));
            self.set_toast(format!("● Port :{} opened ({label})", opened.port), false);
        } else if let Some(&closed_port) = self
            .known_ports
            .iter()
            .find(|&&port| !next_ports.contains(&port) && port >= 1024 && port != 5355)
        {
            self.set_toast(format!("○ Port :{closed_port} closed"), false);
        }
        self.known_ports = next_ports;

        self.status = next;
        self.tick_count = self.tick_count.saturating_add(1);
        self.record_history();
        self.refresh_alerts(true);
        self.clamp_selection();
        if let Some(ref toast) = self.toast
            && toast.shown_at.elapsed() >= TOAST_DURATION
        {
            self.toast = None;
        }
    }

    fn set_toast(&mut self, message: impl Into<String>, is_error: bool) {
        self.toast = Some(Toast {
            message: message.into(),
            is_error,
            shown_at: Instant::now(),
        });
    }

    fn refresh_observatory_summary(&mut self, store: Option<&HistoryStore>) {
        self.observatory_summary = compute_observatory_summary(store);
    }

    fn record_history(&mut self) {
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

    fn match_project_for_cwd(&self, cwd: Option<&str>) -> Option<&str> {
        match_project_name(&self.projects, cwd)
    }

    fn visible_processes(&self) -> Vec<&ProcessInfo> {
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

    fn grouped_processes(&self) -> Vec<ProcessGroupRow> {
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

    fn selected_process(&self) -> Option<ProcessInfo> {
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

    fn clamp_selection(&mut self) {
        let len = self.process_row_count();
        clamp_table_selection(&mut self.table_state, len);
    }

    fn move_selection(&mut self, delta: isize) {
        let len = self.process_row_count();
        step_table_selection(&mut self.table_state, len, delta);
    }

    fn select_first(&mut self) {
        if self.process_row_count() > 0 {
            self.table_state.select(Some(0));
        }
    }

    fn select_last(&mut self) {
        let len = self.process_row_count();
        if len > 0 {
            self.table_state.select(Some(len - 1));
        }
    }

    fn throttle_selected_process(&mut self, throttle: bool) {
        let Some(proc_) = self.selected_process() else {
            self.set_toast("▲ No process selected", true);
            return;
        };
        match throttle_process(proc_.pid, throttle) {
            Ok(msg) => self.set_toast(format!("✓ {} — {msg}", proc_.name), false),
            Err(err) => self.set_toast(format!("▲ {err}"), true),
        }
    }

    fn open_flight_recorder(&mut self) {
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

    fn faster(&mut self) {
        if self.speed_idx > 0 {
            self.speed_idx -= 1;
        }
    }

    fn slower(&mut self) {
        if self.speed_idx + 1 < SPEED_PRESETS_MS.len() {
            self.speed_idx += 1;
        }
    }
}

enum TelemetryCmd {
    Sample { refresh_slow: bool },
    Shutdown,
}

struct TelemetryUpdate {
    status: SystemStatus,
    gpus: Vec<GpuSnapshot>,
    auto_snapshot_toast: Option<String>,
    observatory_summary: Option<String>,
}

fn compute_observatory_summary(store: Option<&HistoryStore>) -> String {
    let timer = timer_status(&default_systemd_user_dir());
    let timer_label = if timer.active_state == "active" {
        "timer: active"
    } else if timer.installed {
        "timer: stopped"
    } else {
        "timer: off"
    };

    let hist_part = match store.and_then(|s| s.query_history(86_400, 30).ok()) {
        Some(report) if report.summary.sample_count > 0 => {
            let peak_temp = report
                .snapshots
                .iter()
                .filter_map(|s| s.cpu_temp_celsius)
                .fold(None, |acc: Option<f32>, t| {
                    Some(acc.map_or(t, |cur| cur.max(t)))
                });
            let temp_str = peak_temp
                .map(|t| format!(" · peak {t:.0}°C"))
                .unwrap_or_default();
            format!(
                "{} snaps (24h avg {:.0}%{})",
                report.summary.sample_count, report.summary.avg_cpu_percent, temp_str
            )
        }
        Some(_) => String::from("0 snaps (24h)"),
        None => String::from("sqlite unavailable"),
    };

    format!("{hist_part} · {timer_label}")
}

struct BootSample {
    collector: LiveCollector,
    gpu_collector: GpuCollector,
    initial: SystemStatus,
    gpus: Vec<GpuSnapshot>,
}

/// Launch the full-screen interactive Cremlyn observatory TUI.
pub fn run_tui(initial_interval_secs: u64) -> Result<()> {
    let initial_theme = load_theme_name()
        .as_deref()
        .map(ThemeId::from_slug)
        .unwrap_or(ThemeId::CremlynForest);
    set_active_theme(initial_theme);

    let (boot_tx, boot_rx) = mpsc::channel::<BootSample>();
    thread::spawn(move || {
        let mut collector = LiveCollector::new(TUI_PROCESS_LIMIT);
        let mut gpu_collector = GpuCollector::new();
        // Prime one short interval so the first dashboard frame has real CPU/GPU deltas.
        std::thread::sleep(Duration::from_millis(200));
        let initial = collector.sample(true);
        let gpus = gpu_collector.sample(true);
        let _ = boot_tx.send(BootSample {
            collector,
            gpu_collector,
            initial,
            gpus,
        });
    });

    let mut terminal = ratatui::init();
    let splash_res = play_splash_screen(&mut terminal, &boot_rx);
    let boot = match splash_res {
        Ok(Some(b)) => b,
        Ok(None) => {
            ratatui::restore();
            return Ok(());
        }
        Err(err) => {
            ratatui::restore();
            return Err(err);
        }
    };

    let mut collector = boot.collector;
    let mut gpu_collector = boot.gpu_collector;
    let mut app = App::new(boot.initial, initial_interval_secs);
    app.update_gpus(boot.gpus);
    app.start_entrance_animation();

    // Best-effort local SQLite store for silent 15m baselines, anomaly captures, and /history archive.
    // Chat always starts fresh on launch; users can load any past thread via `/history`.
    let store = HistoryStore::open(&default_db_path()).ok();
    record_auto_snapshot_if_due(store.as_ref(), &mut app);
    app.refresh_observatory_summary(store.as_ref());
    app.load_saved_localhost_profiles();
    app.ensure_projects_loaded();

    // Move ongoing telemetry sampling (`LiveCollector`, `GpuCollector`, auto-snapshots, systemd timer)
    // onto a dedicated background worker so typing in AI Chat never pauses when the refresh interval hits.
    let (cmd_tx, cmd_rx) = mpsc::channel::<TelemetryCmd>();
    let (upd_tx, upd_rx) = mpsc::channel::<TelemetryUpdate>();
    let worker_handle = thread::spawn(move || {
        let worker_store = HistoryStore::open(&default_db_path()).ok();
        while let Ok(cmd) = cmd_rx.recv() {
            match cmd {
                TelemetryCmd::Shutdown => break,
                TelemetryCmd::Sample { refresh_slow } => {
                    let status = collector.sample(refresh_slow);
                    let gpus = gpu_collector.sample(refresh_slow);
                    let mut auto_snapshot_toast = None;
                    let mut observatory_summary = None;
                    if refresh_slow {
                        if let Some(ref s) = worker_store
                            && let Ok(AutoSnapshotOutcome::Event { reason, .. }) =
                                s.maybe_record_auto_snapshot(&status, DEFAULT_RETENTION_DAYS)
                        {
                            auto_snapshot_toast = Some(format!("● Auto-snapshot saved ({reason})"));
                        }
                        observatory_summary =
                            Some(compute_observatory_summary(worker_store.as_ref()));
                    }
                    if upd_tx
                        .send(TelemetryUpdate {
                            status,
                            gpus,
                            auto_snapshot_toast,
                            observatory_summary,
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            }
        }
    });

    let run_result = event_loop(&mut terminal, &cmd_tx, &upd_rx, store.as_ref(), &mut app);
    app.stop_all_dev_servers();
    let _ = cmd_tx.send(TelemetryCmd::Shutdown);
    if run_result.is_ok() {
        let _ = play_exit_dissolve(&mut terminal, &mut app);
    }
    // Restore terminal cleanly after exit dissolve (or immediately on error) without blocking on worker shutdown.
    ratatui::restore();
    drop(worker_handle);
    run_result
}

fn play_exit_dissolve(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> Result<()> {
    let start = Instant::now();
    loop {
        let elapsed = start.elapsed();
        if elapsed >= EXIT_FADE_DURATION {
            break;
        }
        let fade = (elapsed.as_secs_f64() / EXIT_FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0);
        let smooth_fade = fade * fade * (3.0 - 2.0 * fade);
        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, app);
            apply_pixel_reveal(frame.buffer_mut(), area, 1.0 - smooth_fade);
        })?;
        if event::poll(Duration::from_millis(DASHBOARD_ENTRANCE_FRAME_MS))? {
            while event::poll(Duration::ZERO)? {
                let _ = event::read()?;
            }
            break;
        }
    }
    Ok(())
}

fn play_splash_screen(
    terminal: &mut ratatui::DefaultTerminal,
    boot_rx: &Receiver<BootSample>,
) -> Result<Option<BootSample>> {
    let start = Instant::now();
    let mut frame_idx: usize = 0;
    let mut boot: Option<BootSample> = None;
    let mut user_skipped = false;
    let mut fade_start: Option<Instant> = None;

    loop {
        if boot.is_none() {
            match boot_rx.try_recv() {
                Ok(sample) => boot = Some(sample),
                Err(mpsc::TryRecvError::Empty) => {}
                Err(mpsc::TryRecvError::Disconnected) => {
                    let mut collector = LiveCollector::new(TUI_PROCESS_LIMIT);
                    let mut gpu_collector = GpuCollector::new();
                    let initial = collector.sample(true);
                    let gpus = gpu_collector.sample(true);
                    boot = Some(BootSample {
                        collector,
                        gpu_collector,
                        initial,
                        gpus,
                    });
                }
            }
        }

        let elapsed = start.elapsed();
        if fade_start.is_none() && (elapsed >= SPLASH_DURATION || user_skipped) && boot.is_some() {
            fade_start = Some(Instant::now());
        }

        let fade = match fade_start {
            Some(fs) => {
                let fade_elapsed = fs.elapsed();
                if fade_elapsed >= SPLASH_FADE_DURATION {
                    return Ok(boot);
                }
                (fade_elapsed.as_secs_f64() / SPLASH_FADE_DURATION.as_secs_f64()).clamp(0.0, 1.0)
            }
            None => 0.0,
        };

        let progress = if fade_start.is_some() {
            1.0
        } else {
            (elapsed.as_secs_f64() / SPLASH_DURATION.as_secs_f64()).clamp(0.0, 1.0)
        };

        let telemetry_ready = boot.is_some();
        let hostname = boot.as_ref().map(|b| b.initial.hostname.as_str());
        terminal.draw(|frame| {
            draw_splash(frame, progress, fade, frame_idx, telemetry_ready, hostname);
        })?;

        if event::poll(Duration::from_millis(SPLASH_FRAME_MS))? {
            loop {
                if let Event::Key(key) = event::read()?
                    && key.kind == KeyEventKind::Press
                {
                    if key.code == KeyCode::Char('q')
                        || (key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL))
                    {
                        return Ok(None);
                    }
                    // Second key press during fade-out jumps straight into the dashboard.
                    if fade_start.is_some() && boot.is_some() {
                        return Ok(boot);
                    }
                    user_skipped = true;
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
        }

        frame_idx = frame_idx.wrapping_add(1);
    }
}

fn lerp_color(from: Color, to: Color, t: f64) -> Color {
    let t = t.clamp(0.0, 1.0);
    match (from, to) {
        (Color::Rgb(r1, g1, b1), Color::Rgb(r2, g2, b2)) => {
            let mix = |a: u8, b: u8| -> u8 {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
                    .round()
                    .clamp(0.0, 255.0) as u8
            };
            Color::Rgb(mix(r1, r2), mix(g1, g2), mix(b1, b2))
        }
        _ => {
            if t < 0.5 {
                from
            } else {
                to
            }
        }
    }
}

fn draw_splash(
    frame: &mut Frame<'_>,
    progress: f64,
    fade: f64,
    frame_idx: usize,
    telemetry_ready: bool,
    hostname: Option<&str>,
) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(palette().canvas)),
        area,
    );

    let fade = fade.clamp(0.0, 1.0);
    let tone = |color: Color| -> Color { lerp_color(color, palette().canvas, fade) };

    let wave = DIAMOND_WAVE[frame_idx % DIAMOND_WAVE.len()];
    let pulse = DIAMOND_PULSE[(frame_idx / 2) % DIAMOND_PULSE.len()];
    let compact_logo = area.width < 63 || area.height < 19;
    let bar_width = (area.width.saturating_sub(14) as usize).clamp(16, 48);

    let mut lines: Vec<Line<'static>> = Vec::with_capacity(16);
    if compact_logo {
        lines.push(Line::from(vec![
            Span::styled(
                format!("{pulse} "),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(
                format!("CREMLYN OBSERVATORY · v{}", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(tone(palette().sage))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {pulse}"),
                Style::default().fg(tone(palette().mint)),
            ),
        ]));
    } else {
        lines.push(Line::from(vec![
            Span::styled("░▒▓ ", Style::default().fg(tone(palette().forest))),
            Span::styled(
                format!("{pulse} "),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(
                format!("CREMLYN OBSERVATORY · v{}", env!("CARGO_PKG_VERSION")),
                Style::default()
                    .fg(tone(palette().sage))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {pulse}"),
                Style::default().fg(tone(palette().mint)),
            ),
            Span::styled(" ▓▒░", Style::default().fg(tone(palette().forest))),
        ]));
    }
    lines.push(Line::raw(""));

    if compact_logo {
        let color = if progress >= 0.6 {
            palette().butter
        } else {
            palette().mint
        };
        lines.push(Line::from(Span::styled(
            format!("{pulse}  C R E M L Y N  {pulse}"),
            Style::default()
                .fg(tone(color))
                .add_modifier(Modifier::BOLD),
        )));
    } else {
        // Materialize the sculpted wordmark via a 4x4 Bayer pixel wipe and isometric drop-shadow.
        const BAYER_4X4: [[u8; 4]; 4] =
            [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
        let p = progress.clamp(0.0, 1.0);
        let ease = p * p * (3.0 - 2.0 * p);
        let sweep = ease * 1.26;
        let glint = ((frame_idx % 28) as f64) / 20.0 - 0.2;
        for (row_idx, row_text) in SPLASH_LOGO.iter().enumerate() {
            let char_count = row_text.chars().count().max(1);
            let spans: Vec<Span<'static>> = row_text
                .chars()
                .enumerate()
                .map(|(col, ch)| {
                    if ch == ' ' {
                        return Span::raw(" ");
                    }
                    let nx = col as f64 / char_count as f64;
                    let ny = row_idx as f64 / 6.0;
                    let dither = f64::from(BAYER_4X4[row_idx & 3][col & 3]) / 16.0;
                    let threshold = 0.66 * (0.82 * nx + 0.18 * ny) + 0.34 * dither;

                    if ch == '░' {
                        return if progress >= 0.82 || sweep >= threshold {
                            Span::styled("░", Style::default().fg(tone(palette().forest)))
                        } else {
                            Span::raw(" ")
                        };
                    }

                    if progress >= 0.82 {
                        let diag = nx * 0.85 + ny * 0.15;
                        let color = if (diag - glint).abs() < 0.06 {
                            palette().mint
                        } else {
                            palette().butter
                        };
                        return Span::styled(
                            ch.to_string(),
                            Style::default()
                                .fg(tone(color))
                                .add_modifier(Modifier::BOLD),
                        );
                    }

                    if sweep >= threshold {
                        let edge_glow = sweep - threshold < 0.14;
                        let color = if edge_glow {
                            palette().butter
                        } else {
                            palette().mint
                        };
                        Span::styled(
                            ch.to_string(),
                            Style::default()
                                .fg(tone(color))
                                .add_modifier(Modifier::BOLD),
                        )
                    } else if sweep >= threshold - 0.18 {
                        let edge = (sweep - (threshold - 0.18)) / 0.18;
                        let (sym, color) = if edge > 0.68 {
                            ("◈", palette().butter)
                        } else if edge > 0.36 {
                            ("▓", palette().mint)
                        } else {
                            ("▒", palette().border)
                        };
                        Span::styled(sym, Style::default().fg(tone(color)))
                    } else {
                        Span::styled("·", Style::default().fg(tone(palette().forest)))
                    }
                })
                .collect();
            lines.push(Line::from(spans));
        }
    }

    lines.push(Line::raw(""));
    lines.push(Line::from(Span::styled(
        "Linux System & Dev Workspace Observatory",
        Style::default().fg(tone(palette().sage)),
    )));
    lines.push(Line::raw(""));

    let filled = ((progress * bar_width as f64).round() as usize).min(bar_width);
    let pct = (progress * 100.0).round() as u8;
    let tip = usize::from(filled > 0 && filled < bar_width);
    let mint_len = filled.saturating_sub(tip);
    let rest_len = bar_width.saturating_sub(filled);
    lines.push(Line::from(vec![
        Span::styled(
            "━".repeat(mint_len),
            Style::default().fg(tone(palette().mint)),
        ),
        Span::styled(
            if tip == 1 { "◆" } else { "" },
            Style::default().fg(tone(palette().butter)),
        ),
        Span::styled(
            "─".repeat(rest_len),
            Style::default().fg(tone(palette().forest)),
        ),
        Span::styled(
            format!(" {pct:>3}%"),
            Style::default()
                .fg(tone(palette().butter))
                .add_modifier(Modifier::BOLD),
        ),
    ]));
    lines.push(Line::raw(""));

    let stage1 = if telemetry_ready {
        let host = hostname.unwrap_or("workstation");
        Line::from(vec![
            Span::styled(
                "✓ ",
                Style::default()
                    .fg(tone(palette().mint))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!("Live host telemetry ready ({host})"),
                Style::default().fg(tone(palette().sage)),
            ),
        ])
    } else {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Sampling live CPU & process deltas...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    };
    let stage2 = if progress >= 0.62 {
        Line::from(vec![
            Span::styled(
                "✓ ",
                Style::default()
                    .fg(tone(palette().mint))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "GPU adapters & thermal sensors linked",
                Style::default().fg(tone(palette().sage)),
            ),
        ])
    } else if progress >= 0.25 {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Probing GPU adapters & sensors...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    } else {
        Line::from(Span::styled(
            "· GPU adapters & thermal sensors",
            Style::default().fg(tone(palette().forest)),
        ))
    };
    let stage3 = if progress >= 0.90 {
        Line::from(vec![
            Span::styled(
                "◆ ",
                Style::default()
                    .fg(tone(palette().butter))
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "Entering Cremlyn dashboard",
                Style::default()
                    .fg(tone(palette().butter))
                    .add_modifier(Modifier::BOLD),
            ),
        ])
    } else if progress >= 0.55 {
        Line::from(vec![
            Span::styled(
                format!("{wave} "),
                Style::default().fg(tone(palette().butter)),
            ),
            Span::styled(
                "Loading SQLite history & workspaces...",
                Style::default().fg(tone(palette().butter)),
            ),
        ])
    } else {
        Line::from(Span::styled(
            "· SQLite history & workspace tree",
            Style::default().fg(tone(palette().forest)),
        ))
    };

    lines.push(stage1);
    lines.push(stage2);
    lines.push(stage3);

    let content_h = (lines.len() as u16).min(area.height);
    let content_w = area.width.saturating_sub(2).min(68).max(area.width.min(24));
    let popup = centered_fixed_rect(content_w, content_h, area);
    frame.render_widget(Paragraph::new(lines).alignment(Alignment::Center), popup);
    if active_theme() == ThemeId::PrismRainbow {
        apply_rainbow_pass(frame.buffer_mut(), area, frame_idx as f64 * 0.8, fade);
    }
}

fn event_loop(
    terminal: &mut ratatui::DefaultTerminal,
    telemetry_tx: &mpsc::Sender<TelemetryCmd>,
    telemetry_rx: &Receiver<TelemetryUpdate>,
    store: Option<&HistoryStore>,
    app: &mut App,
) -> Result<()> {
    let mut last_tick = Instant::now();
    let mut telemetry_in_flight = false;
    let mut needs_redraw = true;

    loop {
        // Non-blocking drain of completed background telemetry samples (0ms on UI thread).
        while let Ok(update) = telemetry_rx.try_recv() {
            app.update(update.status);
            app.update_gpus(update.gpus);
            if let Some(summary) = update.observatory_summary {
                app.observatory_summary = summary;
            }
            if let Some(toast_msg) = update.auto_snapshot_toast {
                app.set_toast(toast_msg, false);
            }
            telemetry_in_flight = false;
            last_tick = Instant::now();
            needs_redraw = true;
        }

        let was_busy = app.chat_thinking
            || app.sync_rx.is_some()
            || app.project_scan_rx.is_some()
            || app.maint_rx.is_some()
            || app.chat_typing.is_some()
            || app.is_animating();
        let mut force_refresh = false;
        app.poll_ai_reply(store);
        app.poll_sync_worker(store);
        if app.poll_maint_worker() {
            needs_redraw = true;
            force_refresh = true;
        }
        if app.poll_project_scan() {
            needs_redraw = true;
        }
        if app.poll_dev_servers() {
            needs_redraw = true;
        }
        app.tick_typing();
        app.refresh_animations();
        if app.tick_visuals() {
            needs_redraw = true;
        }
        let is_busy = app.chat_thinking
            || app.sync_rx.is_some()
            || app.project_scan_rx.is_some()
            || app.maint_rx.is_some()
            || app.chat_typing.is_some()
            || app.is_animating();
        if was_busy || is_busy {
            needs_redraw = true;
        }

        if needs_redraw {
            terminal.draw(|frame| draw_dashboard(frame, app))?;
            needs_redraw = false;
        }

        let tick_remaining = app.interval().saturating_sub(last_tick.elapsed());
        let timeout = if app.is_animating() || app.metrics_settling() {
            tick_remaining.min(Duration::from_millis(DASHBOARD_ENTRANCE_FRAME_MS))
        } else if app.chat_typing.is_some() {
            tick_remaining.min(Duration::from_millis(TYPING_TICK_MS))
        } else if telemetry_in_flight {
            Duration::from_millis(25)
        } else if app.chat_thinking
            || app.sync_rx.is_some()
            || app.project_scan_rx.is_some()
            || app.maint_rx.is_some()
        {
            tick_remaining.min(Duration::from_millis(100))
        } else {
            tick_remaining.min(app.visual_cadence())
        };

        if event::poll(timeout)? {
            let mut should_exit = false;
            // Drain all queued input events before redrawing so fast typing never lags behind.
            loop {
                match event::read()? {
                    Event::Key(key) if key.kind == KeyEventKind::Press => {
                        needs_redraw = true;
                        if key.code == KeyCode::Char('c')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            should_exit = true;
                            break;
                        }
                        if key.code == KeyCode::Char('k')
                            && key.modifiers.contains(KeyModifiers::CONTROL)
                        {
                            app.open_command_palette();
                            if !event::poll(Duration::ZERO)? {
                                break;
                            }
                            continue;
                        }
                        let mut req_refresh = false;
                        if handle_key(app, store, key.code, &mut req_refresh) {
                            should_exit = true;
                            break;
                        }
                        if req_refresh {
                            force_refresh = true;
                        }
                    }
                    Event::Resize(_, _) => {
                        needs_redraw = true;
                    }
                    _ => {}
                }
                if !event::poll(Duration::ZERO)? {
                    break;
                }
            }
            if should_exit {
                break;
            }
        }

        if force_refresh && !telemetry_in_flight {
            if telemetry_tx
                .send(TelemetryCmd::Sample { refresh_slow: true })
                .is_ok()
            {
                telemetry_in_flight = true;
            }
            last_tick = Instant::now();
        }

        if !telemetry_in_flight && last_tick.elapsed() >= app.interval() {
            let refresh_slow = (app.tick_count + 1).is_multiple_of(SLOW_REFRESH_EVERY_TICKS);
            if telemetry_tx
                .send(TelemetryCmd::Sample { refresh_slow })
                .is_ok()
            {
                telemetry_in_flight = true;
            }
        }
    }

    Ok(())
}

fn record_auto_snapshot_if_due(store: Option<&HistoryStore>, app: &mut App) {
    let Some(store) = store else {
        return;
    };
    if let Ok(AutoSnapshotOutcome::Event { reason, .. }) =
        store.maybe_record_auto_snapshot(&app.status, DEFAULT_RETENTION_DAYS)
    {
        app.set_toast(format!("● Auto-snapshot saved ({reason})"), false);
    }
}

/// Returns `true` when the application should exit.
fn handle_key(
    app: &mut App,
    store: Option<&HistoryStore>,
    code: KeyCode,
    request_refresh: &mut bool,
) -> bool {
    let has_selected_project = app.selected_project().is_some();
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
            return false;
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
            return false;
        }
        Overlay::InspectProject(project) => {
            match code {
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
            }
            return false;
        }
        Overlay::ManageWorkspaces(picker) => {
            let mut picker = picker.clone();
            handle_workspace_picker_key(app, &mut picker, code);
            return false;
        }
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
            return false;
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
            return false;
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
            return false;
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
            return false;
        }
        Overlay::GitSyncDiff {
            project_path,
            report,
            selected,
            state,
        } => {
            let len = report.items.len();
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
            return false;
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
            return false;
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
            return false;
        }
        Overlay::GitCommitInput {
            project_path,
            report,
            selected_paths,
            selected,
            input,
        } => {
            match code {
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
            }
            return false;
        }
        Overlay::FileDiff {
            lines,
            scroll,
            return_to,
            ..
        }
        | Overlay::LogView {
            lines,
            scroll,
            return_to,
            ..
        } => {
            let max_scroll = lines.len().saturating_sub(1) as u16;
            match code {
                KeyCode::Esc | KeyCode::Char('q') | KeyCode::Enter => {
                    let prev = (**return_to).clone();
                    app.overlay = prev;
                }
                KeyCode::Down | KeyCode::Char('j') => {
                    *scroll = scroll.saturating_add(1).min(max_scroll);
                }
                KeyCode::Up | KeyCode::Char('k') => {
                    *scroll = scroll.saturating_sub(1);
                }
                KeyCode::PageDown => {
                    *scroll = scroll.saturating_add(15).min(max_scroll);
                }
                KeyCode::PageUp => {
                    *scroll = scroll.saturating_sub(15);
                }
                KeyCode::Home | KeyCode::Char('g') => {
                    *scroll = 0;
                }
                KeyCode::End | KeyCode::Char('G') => {
                    *scroll = max_scroll;
                }
                _ => {}
            }
            return false;
        }
        Overlay::Help => {
            if matches!(
                code,
                KeyCode::Esc
                    | KeyCode::Char('q')
                    | KeyCode::Char('?')
                    | KeyCode::F(1)
                    | KeyCode::Enter
            ) {
                app.overlay = Overlay::None;
            }
            return false;
        }
        Overlay::RemotePassword {
            project_path,
            remote,
            input,
        } => {
            match code {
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
            }
            return false;
        }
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
                return false;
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
            return false;
        }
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
            return false;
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
            return false;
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
                return false;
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
            return false;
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
            return false;
        }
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
                return false;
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
            return false;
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
                return false;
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
            return false;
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
                return false;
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
            return false;
        }
        Overlay::AlertsConfig {
            config,
            selected_row,
            dirty,
        } => {
            match code {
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
                        KeyCode::Right
                            | KeyCode::Char('+')
                            | KeyCode::Char('=')
                            | KeyCode::Char(' ')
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
            }
            return false;
        }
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
            return false;
        }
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
            return false;
        }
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
                    app.overlay = Overlay::Help;
                }
                KeyCode::Enter | KeyCode::Char(' ') => match idx {
                    0 => {
                        app.overlay = Overlay::Settings {
                            tab: SettingsTab::General,
                            selected_row: 0,
                            theme_idx: app.saved_theme.index(),
                        };
                    }
                    1 => app.overlay = Overlay::Help,
                    _ => return true,
                },
                _ => {}
            }
            return false;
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
                        let mut row = (*selected_row).min(8);
                        match code {
                            KeyCode::Up | KeyCode::Char('k') => {
                                row = row.saturating_sub(1);
                                *selected_row = row;
                            }
                            KeyCode::Down | KeyCode::Char('j') => {
                                row = (row + 1).min(8);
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
            return false;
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
                return false;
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
            return false;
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
                return false;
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
                return false;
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
            return false;
        }
        Overlay::AiKeys {
            providers,
            selected,
            key_input,
            return_to_settings,
        } => {
            if let Some(buf) = key_input.as_mut() {
                match code {
                    KeyCode::Esc => {
                        *key_input = None;
                    }
                    KeyCode::Backspace => {
                        buf.pop();
                    }
                    KeyCode::Enter => {
                        if let Some(prov) = providers.get(*selected) {
                            let id = prov.id;
                            let label = prov.label;
                            let trimmed = buf.trim().to_string();
                            match save_ai_provider_key(id, &trimmed) {
                                Ok(saved_path) => {
                                    *key_input = None;
                                    *providers = list_ai_provider_keys();
                                    app.refresh_chat_key_status();
                                    app.set_toast(
                                        format!(
                                            "✓ Saved {label} API key to {}",
                                            compact_home_path(&saved_path)
                                        ),
                                        false,
                                    );
                                }
                                Err(err) => {
                                    app.set_toast(format!("▲ {err}"), true);
                                }
                            }
                        }
                    }
                    KeyCode::Char(ch) if !ch.is_control() => {
                        buf.push(ch);
                    }
                    _ => {}
                }
                return false;
            }
            let len = providers.len();
            match code {
                KeyCode::Esc | KeyCode::Char('q') => {
                    if *return_to_settings {
                        app.overlay = Overlay::Settings {
                            tab: SettingsTab::General,
                            selected_row: 5,
                            theme_idx: app.saved_theme.index(),
                        };
                    } else {
                        app.overlay = Overlay::None;
                    }
                }
                KeyCode::Down | KeyCode::Char('j') if len > 0 => {
                    *selected = (*selected + 1).min(len - 1);
                }
                KeyCode::Up | KeyCode::Char('k') if len > 0 => {
                    *selected = selected.saturating_sub(1);
                }
                KeyCode::Enter | KeyCode::Char('e') | KeyCode::Char(' ') => {
                    *key_input = Some(String::new());
                }
                KeyCode::Char('x') => {
                    if let Some(prov) = providers.get(*selected) {
                        let id = prov.id;
                        let label = prov.label;
                        match remove_ai_provider_key(id) {
                            Ok(true) => {
                                *providers = list_ai_provider_keys();
                                app.refresh_chat_key_status();
                                app.set_toast(format!("✓ Removed saved {label} key file"), false);
                            }
                            Ok(false) => {
                                app.set_toast(
                                    format!("No saved {label} key file to remove"),
                                    false,
                                );
                            }
                            Err(err) => {
                                app.set_toast(format!("▲ {err}"), true);
                            }
                        }
                    }
                }
                _ => {}
            }
            return false;
        }
        Overlay::None => {}
    }

    if app.right_tab == RightTab::AiChat {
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
        return false;
    }

    if app.filter_active {
        match code {
            KeyCode::Esc => {
                app.filter_query.clear();
                app.filter_active = false;
                app.clamp_selection();
                app.clamp_project_selection();
                app.clamp_history_selection();
            }
            KeyCode::Enter => {
                app.filter_active = false;
            }
            KeyCode::Backspace => {
                app.filter_query.pop();
                app.clamp_selection();
                app.clamp_project_selection();
                app.clamp_history_selection();
            }
            KeyCode::Char(ch) if !ch.is_control() => {
                app.filter_query.push(ch);
                app.clamp_selection();
                app.clamp_project_selection();
                app.clamp_history_selection();
            }
            _ => {}
        }
        return false;
    }

    match code {
        KeyCode::Char('q') => return true,
        KeyCode::Esc => {
            if !app.filter_query.is_empty() {
                app.filter_query.clear();
                app.clamp_selection();
                app.clamp_project_selection();
                app.clamp_history_selection();
            } else {
                app.overlay = Overlay::PauseMenu { selected: 0 };
            }
        }
        KeyCode::Char('1') | KeyCode::Char('p') => {
            app.switch_right_tab(RightTab::Processes, store);
        }
        KeyCode::Char('2') | KeyCode::Char('v') => {
            app.switch_right_tab(RightTab::Gpu, store);
        }
        KeyCode::Char('3') | KeyCode::Char('e') => {
            app.switch_right_tab(RightTab::Projects, store);
        }
        KeyCode::Char('4') | KeyCode::Char('a') => {
            app.switch_right_tab(RightTab::AiChat, store);
        }
        KeyCode::Char('5') | KeyCode::Char('h') => {
            app.switch_right_tab(RightTab::History, store);
        }
        KeyCode::Tab => {
            app.switch_right_tab(app.right_tab.next(), store);
        }
        KeyCode::Left if app.right_tab == RightTab::Gpu && app.gpus.len() > 1 => {
            app.gpu_idx = if app.gpu_idx == 0 {
                app.gpus.len() - 1
            } else {
                app.gpu_idx - 1
            };
            app.gpu_history.clear();
        }
        KeyCode::Right if app.right_tab == RightTab::Gpu && app.gpus.len() > 1 => {
            app.gpu_idx = (app.gpu_idx + 1) % app.gpus.len();
            app.gpu_history.clear();
        }
        KeyCode::Left | KeyCode::Right if app.right_tab == RightTab::History => {
            app.toggle_history_subtab();
        }
        KeyCode::Char('w') if app.right_tab == RightTab::History => {
            app.history_window = app.history_window.next();
            app.refresh_history_tab(store);
        }
        KeyCode::Char('?') | KeyCode::F(1) => {
            app.overlay = Overlay::Help;
        }
        KeyCode::Char(':') => {
            app.open_command_palette();
        }
        KeyCode::Char('o') => {
            app.open_dev_ops_overlay();
        }
        KeyCode::Char('!') => {
            app.open_alerts_overlay();
        }
        KeyCode::Char('B') => {
            let root = app
                .workspace_roots
                .first()
                .cloned()
                .unwrap_or_else(default_workspace_root);
            app.open_bloat_cleaner(compact_home_path(&root), root);
        }
        KeyCode::Char('M') => {
            app.open_maintenance_overlay();
        }
        KeyCode::Char('F') => {
            app.open_flight_recorder();
        }
        KeyCode::Char('/') => {
            app.filter_active = true;
        }
        KeyCode::Enter => match app.right_tab {
            RightTab::Processes => {
                if let Some(proc_) = app.selected_process() {
                    if let Some(detail) = inspect_process(proc_.pid) {
                        app.overlay = Overlay::Inspect(detail);
                    } else {
                        app.set_toast(format!("▲ Process {} already exited", proc_.pid), true);
                    }
                }
            }
            RightTab::Projects => {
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
            RightTab::History => {
                app.ask_ai_about_selected_history(store);
            }
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Char('b') if app.right_tab == RightTab::Projects => {
            if let Some(proj) = app.selected_project() {
                app.open_bloat_cleaner(proj.name, proj.path);
            }
        }
        KeyCode::Char('x') if app.right_tab == RightTab::Processes => {
            if let Some(proc_) = app.selected_process() {
                app.overlay = Overlay::ConfirmKill {
                    pid: proc_.pid,
                    name: proc_.name,
                };
            }
        }
        KeyCode::Char('f') if app.right_tab == RightTab::Projects => {
            app.open_workspace_picker();
        }
        KeyCode::Char('s') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                app.trigger_project_sync(&project);
            }
        }
        KeyCode::Char('g') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                app.trigger_git_sync(&project);
            }
        }
        KeyCode::Char('l') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                app.open_localhost_overlay(&project);
            }
        }
        KeyCode::Char('L') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                app.quick_toggle_localhost(&project);
            }
        }
        KeyCode::Char('d') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                app.open_database_config_overlay(&project);
            }
        }
        KeyCode::Char('t') if app.right_tab == RightTab::Projects => {
            if let Some(project) = app.selected_project() {
                if let Some(cfg) = app.effective_project_db(&project.path) {
                    app.test_project_db(&project.path, &cfg);
                } else {
                    app.open_database_config_overlay(&project);
                }
            }
        }
        KeyCode::Down | KeyCode::Char('j') => match app.right_tab {
            RightTab::Processes => app.move_selection(1),
            RightTab::Projects => app.move_project_selection(1),
            RightTab::History => app.move_history_selection(1),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Up | KeyCode::Char('k') => match app.right_tab {
            RightTab::Processes => app.move_selection(-1),
            RightTab::Projects => app.move_project_selection(-1),
            RightTab::History => app.move_history_selection(-1),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::PageDown => match app.right_tab {
            RightTab::Processes => app.move_selection(10),
            RightTab::Projects => app.move_project_selection(10),
            RightTab::History => app.scroll_history_files(5),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::PageUp => match app.right_tab {
            RightTab::Processes => app.move_selection(-10),
            RightTab::Projects => app.move_project_selection(-10),
            RightTab::History => app.scroll_history_files(-5),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Home => match app.right_tab {
            RightTab::Processes => app.select_first(),
            RightTab::Projects => app.select_first_project(),
            RightTab::History => app.select_history_edge(true),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Char('g') if app.right_tab == RightTab::Processes => app.select_first(),
        KeyCode::End | KeyCode::Char('G') => match app.right_tab {
            RightTab::Processes => app.select_last(),
            RightTab::Projects => app.select_last_project(),
            RightTab::History => app.select_history_edge(false),
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Char('m') if app.right_tab == RightTab::Processes => {
            app.sort_mode = SortMode::Memory;
            app.clamp_selection();
        }
        KeyCode::Char('c') if app.right_tab == RightTab::Processes => {
            app.sort_mode = SortMode::Cpu;
            app.clamp_selection();
        }
        KeyCode::Char('i') if app.right_tab == RightTab::Processes => {
            app.sort_mode = SortMode::Io;
            app.clamp_selection();
        }
        KeyCode::Char('t') if app.right_tab == RightTab::Processes => {
            app.group_processes = !app.group_processes;
            app.clamp_selection();
        }
        KeyCode::Char('n') if app.right_tab == RightTab::Processes => {
            app.throttle_selected_process(true);
        }
        KeyCode::Char('N') if app.right_tab == RightTab::Processes => {
            app.throttle_selected_process(false);
        }
        KeyCode::Char('+') | KeyCode::Char('=') => app.faster(),
        KeyCode::Char('-') | KeyCode::Char('_') => app.slower(),
        KeyCode::Char('r') => {
            *request_refresh = true;
            if app.right_tab == RightTab::Projects {
                app.start_project_refresh(true);
                app.set_toast("◇ Rescanning project folders...", false);
            } else if app.right_tab == RightTab::History {
                app.refresh_history_tab(store);
                app.set_toast("◇ Reloaded history log", false);
            }
        }
        _ => {}
    }

    false
}

fn draw_dashboard(frame: &mut Frame<'_>, app: &mut App) {
    let area = frame.area();
    frame.render_widget(
        Block::default().style(Style::default().bg(palette().canvas)),
        area,
    );

    let root = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(1),
            Constraint::Percentage(34),
            Constraint::Min(10),
            Constraint::Length(1),
        ])
        .split(area);

    draw_top_bar(frame, root[0], app);

    let upper = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(63), Constraint::Percentage(37)])
        .split(root[1]);

    draw_cpu_waveform(frame, upper[0], app);
    draw_cores_and_power(frame, upper[1], app);

    let lower = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(42), Constraint::Percentage(58)])
        .split(root[2]);

    let left_stack = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(60), Constraint::Percentage(40)])
        .split(lower[0]);

    draw_memory_and_storage(frame, left_stack[0], app);
    draw_dev_environment(frame, left_stack[1], app);

    let right_stack = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Length(1), Constraint::Min(6)])
        .split(lower[1]);
    draw_right_tabs(frame, right_stack[0], app);
    match app.right_tab {
        RightTab::Processes => draw_processes(frame, right_stack[1], app),
        RightTab::Gpu => draw_gpu(frame, right_stack[1], app),
        RightTab::Projects => draw_projects(frame, right_stack[1], app),
        RightTab::AiChat => draw_ai_chat(frame, right_stack[1], app),
        RightTab::History => draw_history(frame, right_stack[1], app),
    }

    let entrance_progress = app.entrance_progress();
    if entrance_progress.is_none()
        && let Some(tab_progress) = app.tab_reveal_progress()
    {
        apply_pixel_reveal(frame.buffer_mut(), right_stack[1], tab_progress);
    }

    draw_footer_bar(frame, root[3], app);

    let overlay_progress = app.overlay_reveal_progress();
    let overlay_close_progress = app.overlay_close_progress();
    let has_overlay = !matches!(app.overlay, Overlay::None);
    let capture_overlay = app.animations_enabled && has_overlay;
    let overlay_bg = (capture_overlay || (has_overlay && overlay_progress.is_some()))
        .then(|| frame.buffer_mut().clone());
    let has_selected_project = app.selected_project().is_some();
    if let Overlay::Settings {
        tab,
        selected_row,
        theme_idx,
    } = app.overlay
    {
        draw_settings_overlay(frame, area, app, tab, selected_row, theme_idx);
    } else if let Overlay::PauseMenu { selected } = app.overlay {
        draw_pause_menu_overlay(frame, area, app, selected);
    } else if let Overlay::Localhost {
        ref project_name,
        ref project_path,
        ref stacks,
        ref presets,
        selected,
        ref custom_input,
    } = app.overlay
    {
        let project_name = project_name.clone();
        let project_path = project_path.clone();
        let stacks = stacks.clone();
        let presets = presets.clone();
        let custom_input = custom_input.clone();
        draw_localhost_overlay(
            frame,
            area,
            app,
            &project_name,
            &project_path,
            &stacks,
            &presets,
            selected,
            custom_input.as_deref(),
        );
    } else if let Overlay::DatabaseConfig {
        ref project_name,
        ref project_path,
        ref config,
        selected_field,
        editing,
        pending_env_confirm,
    } = app.overlay
    {
        let project_name = project_name.clone();
        let project_path = project_path.clone();
        let config = config.clone();
        draw_database_config_overlay(
            frame,
            area,
            app,
            &project_name,
            &project_path,
            &config,
            selected_field,
            editing,
            pending_env_confirm,
        );
    } else if let Overlay::AiKeys {
        ref providers,
        selected,
        ref key_input,
        ..
    } = app.overlay
    {
        let providers = providers.clone();
        let key_input = key_input.clone();
        draw_ai_keys_overlay(frame, area, &providers, selected, key_input.as_deref());
    } else {
        let sync_error_count = app.sync_errors.len();
        match &mut app.overlay {
            Overlay::None => {}
            Overlay::Inspect(detail) => {
                let detail = detail.clone();
                draw_inspect_overlay(frame, area, &detail, app);
            }
            Overlay::InspectProject(project) => {
                let project = project.clone();
                draw_inspect_project_overlay(frame, area, &project);
            }
            Overlay::ManageWorkspaces(picker) => {
                let mut picker = picker.clone();
                draw_workspace_picker_overlay(frame, area, &mut picker, &app.workspace_roots);
                app.overlay = Overlay::ManageWorkspaces(picker);
            }
            Overlay::SyncDiff {
                remote,
                report,
                selected,
                filter,
                state,
                ..
            } => {
                let remote = remote.clone();
                let report = report.clone();
                let selected = selected.clone();
                let filter = *filter;
                let error_count = sync_error_count;
                draw_sync_diff_overlay(
                    frame,
                    area,
                    &remote,
                    &report,
                    SyncDiffView {
                        selected: &selected,
                        filter,
                        error_count,
                    },
                    state,
                );
            }
            Overlay::SyncErrors {
                target_name,
                errors,
                state,
                ..
            } => {
                let target_name = target_name.clone();
                let errors = errors.clone();
                draw_sync_errors_overlay(frame, area, &target_name, &errors, state);
            }
            Overlay::ConfirmUpload { remote, report, .. } => {
                let remote = remote.clone();
                let report = report.clone();
                draw_confirm_upload_overlay(frame, area, &remote, &report);
            }
            Overlay::ConfirmPull { remote, report, .. } => {
                let remote = remote.clone();
                let report = report.clone();
                draw_confirm_pull_overlay(frame, area, &remote, &report);
            }
            Overlay::GitSyncDiff {
                report,
                selected,
                state,
                ..
            } => {
                let report = report.clone();
                let selected = selected.clone();
                draw_git_sync_diff_overlay(frame, area, &report, &selected, state);
            }
            Overlay::ConfirmGitPull { report, .. } => {
                let report = report.clone();
                draw_confirm_git_pull_overlay(frame, area, &report);
            }
            Overlay::ConfirmGitPush { report, .. } => {
                let report = report.clone();
                draw_confirm_git_push_overlay(frame, area, &report);
            }
            Overlay::GitCommitInput {
                report,
                selected_paths,
                input,
                ..
            } => {
                let report = report.clone();
                let selected_paths = selected_paths.clone();
                let input = input.clone();
                draw_git_commit_input_overlay(frame, area, &report, &selected_paths, &input);
            }
            Overlay::FileDiff {
                title,
                subtitle,
                lines,
                scroll,
                ..
            } => {
                let title = title.clone();
                let subtitle = subtitle.clone();
                let lines = lines.clone();
                let scroll = *scroll;
                draw_file_diff_overlay(frame, area, &title, &subtitle, &lines, scroll);
            }
            Overlay::Help => {
                draw_help_overlay(frame, area);
            }
            Overlay::RemotePassword { remote, input, .. } => {
                let remote = remote.clone();
                let input = input.clone();
                draw_remote_password_overlay(frame, area, &remote, &input);
            }
            Overlay::LinkRemote {
                project_name,
                candidates,
                state,
                custom_uri,
                ..
            } => {
                let project_name = project_name.clone();
                let candidates = candidates.clone();
                let custom_uri = custom_uri.clone();
                draw_link_remote_overlay(
                    frame,
                    area,
                    &project_name,
                    &candidates,
                    state,
                    custom_uri.as_deref(),
                );
            }
            Overlay::ConfirmKill { pid, name } => {
                let (pid, name) = (*pid, name.clone());
                draw_confirm_kill_overlay(frame, area, pid, &name);
            }
            Overlay::ApproveTool(pending) => {
                let pending = pending.clone();
                draw_approve_tool_overlay(frame, area, &pending);
            }
            Overlay::ChatHistory { sessions, state } => {
                draw_chat_history_overlay(frame, area, sessions, state);
            }
            Overlay::ModelPicker {
                presets,
                state,
                custom_input,
            } => {
                draw_model_picker_overlay(
                    frame,
                    area,
                    presets,
                    &app.chat_model,
                    custom_input.as_deref(),
                    state,
                );
            }
            Overlay::EffortPicker { state } => {
                draw_effort_picker_overlay(frame, area, app.chat_effort, state);
            }
            Overlay::BloatCleaner {
                scope_label,
                scan,
                selected,
                state,
                pending_confirm,
                ..
            } => {
                draw_bloat_cleaner_overlay(
                    frame,
                    area,
                    scope_label,
                    scan.as_ref(),
                    selected,
                    state,
                    *pending_confirm,
                    app.anim_frame,
                );
            }
            Overlay::Maintenance {
                options,
                plan,
                selected_row,
                pending_confirm,
            } => {
                draw_maintenance_overlay(
                    frame,
                    area,
                    *options,
                    plan,
                    *selected_row,
                    *pending_confirm,
                );
            }
            Overlay::DevOps {
                items,
                state,
                pending_confirm,
            } => {
                draw_dev_ops_overlay(frame, area, items, state, pending_confirm.as_ref());
            }
            Overlay::LogView {
                title,
                subtitle,
                lines,
                scroll,
                ..
            } => {
                draw_text_viewer_overlay(
                    frame, area, "LOGS", title, subtitle, lines, *scroll, false,
                );
            }
            Overlay::AlertsConfig {
                config,
                selected_row,
                dirty,
            } => {
                let active = evaluate_alerts(&app.status, &app.gpus, config);
                draw_alerts_config_overlay(frame, area, config, &active, *selected_row, *dirty);
            }
            Overlay::CommandPalette { query, state } => {
                let items = build_filtered_palette_items(
                    &app.projects,
                    &app.project_remotes,
                    has_selected_project,
                    query,
                );
                draw_command_palette_overlay(frame, area, query, &items, state);
            }
            Overlay::FlightRecorder { cursor, show_peak } => {
                draw_flight_recorder_overlay(
                    frame,
                    area,
                    &app.flight_ring,
                    app.peak_flight.as_ref(),
                    &app.projects,
                    *cursor,
                    *show_peak,
                );
            }
            Overlay::PauseMenu { .. }
            | Overlay::Settings { .. }
            | Overlay::Localhost { .. }
            | Overlay::DatabaseConfig { .. }
            | Overlay::AiKeys { .. } => {}
        }
    }

    if capture_overlay && let Some(bg) = overlay_bg.as_ref() {
        app.last_overlay_cells = capture_overlay_cells(frame.buffer_mut(), bg, area);
    }

    if let (Some(progress), Some(bg)) = (overlay_progress, overlay_bg.as_ref()) {
        apply_overlay_pixel_reveal(frame.buffer_mut(), bg, area, progress);
    } else if matches!(app.overlay, Overlay::None)
        && let Some(close_progress) = overlay_close_progress
        && !app.last_overlay_cells.is_empty()
    {
        apply_overlay_pixel_dissolve(
            frame.buffer_mut(),
            &app.last_overlay_cells,
            area,
            close_progress,
        );
    }

    if active_theme() == ThemeId::PrismRainbow {
        apply_rainbow_pass(frame.buffer_mut(), area, app.ui_phase as f64, 0.0);
    }

    if let Some(progress) = entrance_progress {
        apply_pixel_reveal(frame.buffer_mut(), area, progress);
    }
}

fn rainbow_rgb(t: f64) -> Color {
    let tau = std::f64::consts::TAU;
    let wave = |offset: f64| -> u8 {
        let v = 0.5 + 0.5 * (tau * (t + offset)).cos();
        (78.0 + v * 177.0).round().clamp(0.0, 255.0) as u8
    };
    Color::Rgb(wave(0.0), wave(0.333), wave(0.667))
}

fn is_rainbow_symbol(sym: &str) -> bool {
    let Some(ch) = sym.chars().next() else {
        return false;
    };
    if ('\u{2800}'..='\u{28FF}').contains(&ch) {
        return ch != '\u{2800}';
    }
    matches!(
        ch,
        '╭' | '─'
            | '╮'
            | '│'
            | '╰'
            | '╯'
            | '╔'
            | '═'
            | '╗'
            | '╚'
            | '╝'
            | '║'
            | '━'
            | '▀'
            | '▄'
            | '█'
            | '░'
            | '▒'
            | '▓'
            | '▰'
            | '▁'
            | '▂'
            | '▃'
            | '▅'
            | '▆'
            | '▇'
            | '◆'
            | '◈'
            | '◇'
            | '▸'
            | '●'
            | '✓'
            | '↑'
            | '↓'
    )
}

fn apply_rainbow_pass(buf: &mut ratatui::buffer::Buffer, area: Rect, phase: f64, fade: f64) {
    let canvas = palette().canvas;
    let fade = fade.clamp(0.0, 1.0);
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if cell.fg == canvas || !is_rainbow_symbol(cell.symbol()) {
                continue;
            }
            let hue =
                ((f64::from(x) * 0.022) + (f64::from(y) * 0.045) - phase * 0.045).rem_euclid(1.0);
            let mut rgb = rainbow_rgb(hue);
            if fade > 0.0 {
                rgb = lerp_color(rgb, canvas, fade);
            }
            cell.set_fg(rgb);
        }
    }
}

enum RadialPixelState {
    ShowOverlay,
    Shimmer(&'static str, Color),
    ShowBg,
}

fn overlay_pixel_state(area: Rect, x: u16, y: u16, sweep: f64) -> RadialPixelState {
    const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    let half_w = f64::from(area.width.max(1)) / 2.0;
    let half_h = f64::from(area.height.max(1)) / 2.0;
    let cx = f64::from(area.left()) + half_w;
    let cy = f64::from(area.top()) + half_h;
    let dx = ((f64::from(x) - cx).abs() / half_w).min(1.0);
    let dy = ((f64::from(y) - cy).abs() / half_h).min(1.0);
    let radial = (dx * 0.55 + dy * 0.45).clamp(0.0, 1.0);
    let dither = f64::from(BAYER_4X4[(y as usize) & 3][(x as usize) & 3]) / 16.0;
    let threshold = 0.60 * radial + 0.40 * dither;
    if sweep >= threshold {
        RadialPixelState::ShowOverlay
    } else if sweep >= threshold - 0.24 {
        let edge = (sweep - (threshold - 0.24)) / 0.24;
        if edge > 0.72 {
            RadialPixelState::Shimmer("◈", palette().butter)
        } else if edge > 0.46 {
            RadialPixelState::Shimmer("▓", palette().mint)
        } else if edge > 0.22 {
            RadialPixelState::Shimmer("▒", palette().border)
        } else {
            RadialPixelState::Shimmer("░", palette().forest)
        }
    } else {
        RadialPixelState::ShowBg
    }
}

fn capture_overlay_cells(
    buf: &ratatui::buffer::Buffer,
    bg: &ratatui::buffer::Buffer,
    area: Rect,
) -> Vec<(u16, u16, ratatui::buffer::Cell)> {
    let mut cells = Vec::new();
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            if let (Some(cell), Some(prev)) = (buf.cell((x, y)), bg.cell((x, y)))
                && cell != prev
            {
                cells.push((x, y, cell.clone()));
            }
        }
    }
    cells
}

fn apply_overlay_pixel_reveal(
    buf: &mut ratatui::buffer::Buffer,
    bg: &ratatui::buffer::Buffer,
    area: Rect,
    progress: f64,
) {
    if area.width == 0 || area.height == 0 || progress >= 1.0 {
        return;
    }
    let sweep = progress.clamp(0.0, 1.0) * 1.24;
    for y in area.top()..area.bottom() {
        for x in area.left()..area.right() {
            let (Some(cell), Some(prev)) = (buf.cell_mut((x, y)), bg.cell((x, y))) else {
                continue;
            };
            if cell == prev {
                continue;
            }
            match overlay_pixel_state(area, x, y, sweep) {
                RadialPixelState::ShowOverlay => {}
                RadialPixelState::Shimmer(glyph, color) => {
                    cell.set_symbol(glyph);
                    cell.set_fg(color);
                    cell.set_bg(palette().canvas);
                }
                RadialPixelState::ShowBg => *cell = prev.clone(),
            }
        }
    }
}

fn apply_overlay_pixel_dissolve(
    buf: &mut ratatui::buffer::Buffer,
    cells: &[(u16, u16, ratatui::buffer::Cell)],
    area: Rect,
    close_progress: f64,
) {
    if area.width == 0 || area.height == 0 || close_progress >= 1.0 {
        return;
    }
    let sweep = (1.0 - close_progress.clamp(0.0, 1.0)) * 1.24;
    for (x, y, saved) in cells {
        let Some(cell) = buf.cell_mut((*x, *y)) else {
            continue;
        };
        match overlay_pixel_state(area, *x, *y, sweep) {
            RadialPixelState::ShowOverlay => *cell = saved.clone(),
            RadialPixelState::Shimmer(glyph, color) => {
                cell.set_symbol(glyph);
                cell.set_fg(color);
                cell.set_bg(palette().canvas);
            }
            RadialPixelState::ShowBg => {}
        }
    }
}

fn apply_pixel_reveal(buf: &mut ratatui::buffer::Buffer, area: Rect, progress: f64) {
    const BAYER_4X4: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    if area.width == 0 || area.height == 0 || progress >= 1.0 {
        return;
    }

    let w = f64::from(area.width.max(1));
    let h = f64::from(area.height.max(1));
    let sweep = progress.clamp(0.0, 1.0) * 1.24;

    for y in area.top()..area.bottom() {
        let ny = f64::from(y - area.top()) / h;
        for x in area.left()..area.right() {
            let nx = f64::from(x - area.left()) / w;
            let dither = f64::from(BAYER_4X4[(y as usize) & 3][(x as usize) & 3]) / 16.0;
            let threshold = 0.54 * (0.65 * nx + 0.35 * ny) + 0.46 * dither;
            if sweep >= threshold {
                continue;
            }
            let Some(cell) = buf.cell_mut((x, y)) else {
                continue;
            };
            if sweep < threshold - 0.22 {
                cell.set_symbol(" ");
                cell.set_fg(palette().canvas);
                cell.set_bg(palette().canvas);
            } else {
                let edge = (sweep - (threshold - 0.22)) / 0.22;
                let (glyph, color) = if edge > 0.68 {
                    let sym = if ((x as usize) ^ (y as usize)).is_multiple_of(3) {
                        "◈"
                    } else {
                        "▓"
                    };
                    (sym, palette().butter)
                } else if edge > 0.32 {
                    ("▒", palette().mint)
                } else {
                    ("░", palette().forest)
                };
                cell.set_symbol(glyph);
                cell.set_fg(color);
                cell.set_bg(palette().canvas);
            }
        }
    }
}

fn draw_top_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let os_clean = clean_os_name(&app.status.os_version);
    let health = if !app.active_alerts.is_empty() {
        let lbl = if app.active_alerts.len() == 1 {
            format!(" ▲ {} ", app.active_alerts[0].label)
        } else {
            format!(
                " ▲ {} ALERTS ({}) ",
                app.active_alerts.len(),
                app.active_alerts[0].label
            )
        };
        Span::styled(
            lbl,
            Style::default()
                .fg(palette().canvas)
                .bg(palette().coral)
                .add_modifier(Modifier::BOLD),
        )
    } else if app.status.failed_user_units.is_empty() {
        Span::styled(
            " ● HEALTHY ",
            Style::default()
                .fg(palette().mint)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        )
    } else {
        Span::styled(
            format!(" ▲ {} FAILED ", app.status.failed_user_units.len()),
            Style::default()
                .fg(palette().amber)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        )
    };

    let pulse_glyph = DIAMOND_PULSE[app.ui_phase % DIAMOND_PULSE.len()];
    let pulse_color = if app.disp_cpu >= 85.0 {
        palette().coral
    } else if app.disp_cpu >= 65.0 {
        palette().amber
    } else {
        palette().mint
    };
    let left = Line::from(vec![
        Span::styled(
            " ◆ CREMLYN ",
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {pulse_glyph}"),
            Style::default()
                .fg(pulse_color)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} ", app.status.hostname),
            Style::default()
                .fg(palette().butter)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("· {os_clean} · {} ", app.status.kernel_version),
            Style::default().fg(palette().sage).bg(palette().forest),
        ),
    ]);

    let right = Line::from(vec![
        health,
        Span::styled(
            format!(" · Up {} ", format_uptime(app.status.uptime_secs)),
            Style::default().fg(palette().butter).bg(palette().forest),
        ),
        Span::styled(
            format!("· {}ms ", SPEED_PRESETS_MS[app.speed_idx]),
            Style::default().fg(palette().sage).bg(palette().forest),
        ),
    ]);

    let bg = Block::default().style(Style::default().bg(palette().forest));
    frame.render_widget(bg, area);

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Min(20), Constraint::Length(44)])
        .split(area);
    frame.render_widget(Paragraph::new(left), cols[0]);
    frame.render_widget(Paragraph::new(right).alignment(Alignment::Right), cols[1]);
}

fn draw_cpu_waveform(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let cpu = app.disp_cpu.clamp(0.0, 100.0);
    let temp_span = match app.status.cpu_temp_celsius {
        Some(t) => Span::styled(
            format!(" · {t:.0}°C "),
            Style::default()
                .fg(temp_color(t))
                .add_modifier(Modifier::BOLD),
        ),
        None => Span::raw(" "),
    };

    let title_left = Line::from(vec![
        Span::styled(
            " ▸ CPU WAVEFORM ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{cpu:>4.1}%"),
            Style::default()
                .fg(level_color(cpu))
                .add_modifier(Modifier::BOLD),
        ),
        temp_span,
    ]);

    let title_right = Line::from(vec![Span::styled(
        format!(
            " Load {:.2} {:.2} {:.2} ",
            app.status.load_average.one,
            app.status.load_average.five,
            app.status.load_average.fifteen,
        ),
        Style::default().fg(palette().sage),
    )]);

    let radar_color = match app.bottleneck.kind {
        BottleneckKind::Healthy => palette().mint,
        BottleneckKind::CpuSaturation | BottleneckKind::ThermalThrottle => palette().amber,
        BottleneckKind::DiskIoStall
        | BottleneckKind::MemoryThrash
        | BottleneckKind::DStateFreeze => palette().coral,
    };
    let max_radar = usize::from(area.width).saturating_sub(18).max(16);
    let radar_msg = match &app.bottleneck.culprit {
        Some(culprit) => format!("{} · {culprit}", app.bottleneck.headline),
        None => app.bottleneck.headline.clone(),
    };
    let mut bottom_spans = vec![
        Span::styled(
            " ◆ RADAR: ",
            Style::default()
                .fg(radar_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", truncate(&radar_msg, max_radar)),
            Style::default().fg(if app.bottleneck.kind == BottleneckKind::Healthy {
                palette().sage
            } else {
                palette().butter
            }),
        ),
    ];
    if app.peak_flight.is_some() {
        bottom_spans.push(Span::styled(
            " · [F] hitch ",
            Style::default()
                .fg(palette().amber)
                .add_modifier(Modifier::BOLD),
        ));
    }

    let cpu_accent = if matches!(app.bottleneck.kind, BottleneckKind::DStateFreeze) || cpu >= 92.0 {
        Some(palette().coral)
    } else if matches!(
        app.bottleneck.kind,
        BottleneckKind::CpuSaturation | BottleneckKind::ThermalThrottle
    ) || cpu >= 82.0
        || app.status.cpu_temp_celsius.is_some_and(|t| t >= 85.0)
    {
        Some(palette().amber)
    } else {
        None
    };

    let block = reactive_card_block(title_left, cpu_accent, app.ui_phase)
        .title_top(title_right.alignment(Alignment::Right))
        .title_bottom(Line::from(bottom_spans).alignment(Alignment::Left));

    let samples: Vec<f64> = app.cpu_history.iter().copied().collect();
    let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
    let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;

    // Mirrored oscilloscope-style Braille waveform in Butter & Mint (inspired by btop's signature look).
    let canvas = Canvas::default()
        .block(block)
        .background_color(palette().canvas)
        .marker(Marker::Braille)
        .x_bounds([0.0, max_x])
        .y_bounds([-100.0, 100.0])
        .paint(move |ctx| {
            // Subtle center axis rail
            ctx.draw(&CanvasLine {
                x1: 0.0,
                y1: 0.0,
                x2: max_x,
                y2: 0.0,
                color: palette().forest,
            });

            let mut calm_pts = Vec::new();
            let mut warm_pts = Vec::new();
            let mut hot_pts = Vec::new();

            for (i, &val) in samples.iter().enumerate() {
                let x = offset + i as f64;
                let amp = val.clamp(2.0, 100.0);
                // Fill vertical mirrored column in steps so the waveform has rich Braille density.
                let steps = ((amp / 8.0).ceil() as usize).max(1);
                for s in 0..=steps {
                    let y = (s as f64 / steps as f64) * amp;
                    if val >= 85.0 {
                        hot_pts.push((x, y));
                        hot_pts.push((x, -y));
                    } else if val >= 60.0 {
                        warm_pts.push((x, y));
                        warm_pts.push((x, -y));
                    } else {
                        calm_pts.push((x, y));
                        calm_pts.push((x, -y));
                    }
                }
            }

            if !calm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &calm_pts,
                    color: palette().butter,
                });
            }
            if !warm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &warm_pts,
                    color: palette().amber,
                });
            }
            if !hot_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &hot_pts,
                    color: palette().coral,
                });
            }
        });

    frame.render_widget(canvas, area);
}

fn draw_cores_and_power(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title_left = Line::from(vec![Span::styled(
        format!(" ▸ CORES ({}) & POWER ", app.status.cpu_count),
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);

    let mut right_spans = Vec::new();
    if let Some(mhz) = app.status.cpu_power.cur_freq_mhz {
        right_spans.push(Span::styled(
            format!(" {:.2} GHz", f64::from(mhz) / 1000.0),
            Style::default()
                .fg(palette().mint)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(ref gov) = app.status.cpu_power.governor {
        let prefix = if right_spans.is_empty() { " " } else { " · " };
        right_spans.push(Span::styled(
            format!("{prefix}{gov}"),
            Style::default().fg(palette().sage),
        ));
    }
    if !right_spans.is_empty() {
        right_spans.push(Span::raw(" "));
    }

    let core_hot = app.status.cpu_temp_celsius.is_some_and(|t| t >= 85.0)
        || app
            .status
            .per_core_usage
            .iter()
            .any(|&v| f64::from(v) >= 90.0);
    let core_accent = core_hot.then_some(palette().amber);

    let mut block = reactive_card_block(title_left, core_accent, app.ui_phase);
    if !right_spans.is_empty() {
        block = block.title_top(Line::from(right_spans).alignment(Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let mut lines = Vec::new();
    let cores = &app.status.per_core_usage;
    let smoothed_core = |idx: usize, raw: f32| -> (f64, f64) {
        let fallback = f64::from(raw).clamp(0.0, 100.0);
        let val = app.disp_cores.get(idx).copied().unwrap_or(fallback);
        let peak = app.core_peaks.get(idx).copied().unwrap_or(val);
        (val, peak)
    };
    let two_cols = inner_w >= 34 && cores.len() >= 4;
    let bar_rows_needed = if two_cols {
        cores.len().div_ceil(2)
    } else {
        cores.len()
    };
    let reserve_power = usize::from(app.status.battery.is_some()) * 2;
    let use_heatmap =
        cores.len() > 12 || (cores.len() >= 4 && inner_h < bar_rows_needed + reserve_power);

    if use_heatmap && !cores.is_empty() {
        let grid_cols = if inner_w >= 48 {
            4
        } else if inner_w >= 36 {
            3
        } else {
            2
        };
        let cell_w = (inner_w / grid_cols).max(8);
        for row_idx in 0..cores.len().div_ceil(grid_cols) {
            let mut spans = Vec::new();
            for col_idx in 0..grid_cols {
                let core_idx = row_idx * grid_cols + col_idx;
                if let Some(&raw) = cores.get(core_idx) {
                    let (val, peak) = smoothed_core(core_idx, raw);
                    spans.extend(heatmap_cell_spans(
                        core_idx,
                        val,
                        peak,
                        cell_w,
                        col_idx + 1 < grid_cols,
                    ));
                }
            }
            lines.push(Line::from(spans));
        }
    } else {
        let bar_len = if two_cols {
            // Stretch across the full container width: 2 * ("C0  " [4] + bar + " 100%" [5]) + gap [2] = 20
            (inner_w.saturating_sub(20) / 2).clamp(4, 40)
        } else {
            inner_w.saturating_sub(11).clamp(6, 56)
        };

        if two_cols {
            let half = cores.len().div_ceil(2);
            for row_idx in 0..half {
                let mut spans = Vec::new();
                let (left_val, left_peak) = smoothed_core(row_idx, cores[row_idx]);
                spans.push(Span::styled(
                    format!("C{row_idx:<2} "),
                    Style::default().fg(palette().sage),
                ));
                spans.extend(core_bar_spans(left_val, left_peak, bar_len));
                spans.push(Span::styled(
                    format!("{left_val:>4.0}%  "),
                    Style::default().fg(level_color(left_val)),
                ));

                if let Some(&right_raw) = cores.get(row_idx + half) {
                    let right_idx = row_idx + half;
                    let (right_val, right_peak) = smoothed_core(right_idx, right_raw);
                    spans.push(Span::styled(
                        format!("C{right_idx:<2} "),
                        Style::default().fg(palette().sage),
                    ));
                    spans.extend(core_bar_spans(right_val, right_peak, bar_len));
                    spans.push(Span::styled(
                        format!("{right_val:>4.0}%"),
                        Style::default().fg(level_color(right_val)),
                    ));
                }
                lines.push(Line::from(spans));
            }
        } else {
            for (idx, &raw) in cores.iter().enumerate() {
                let (val, peak) = smoothed_core(idx, raw);
                let mut spans = vec![Span::styled(
                    format!("C{idx:<2} "),
                    Style::default().fg(palette().sage),
                )];
                spans.extend(core_bar_spans(val, peak, bar_len));
                spans.push(Span::styled(
                    format!(" {val:>4.0}%"),
                    Style::default().fg(level_color(val)),
                ));
                lines.push(Line::from(spans));
            }
        }
    }

    // Battery & power draw section
    if let Some(ref bat) = app.status.battery
        && lines.len() + 1 < inner_h
    {
        if lines.len() + 2 <= inner_h {
            lines.push(Line::raw(""));
        }
        let power = bat
            .power_watts
            .map(|w| format!(" · {w:.1}W"))
            .unwrap_or_default();
        let right_label = format!(" {:>3}% {}{}", bat.percent, bat.status, power);
        let bat_bar_len = inner_w
            .saturating_sub(4 + right_label.chars().count())
            .clamp(6, 42);
        let mut bat_spans = vec![Span::styled(
            "BAT ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )];
        bat_spans.extend(battery_bar_spans(bat.percent, bat_bar_len));
        bat_spans.push(Span::styled(
            format!(" {:>3}% ", bat.percent),
            Style::default()
                .fg(battery_color(bat.percent))
                .add_modifier(Modifier::BOLD),
        ));
        bat_spans.push(Span::styled(
            format!("{}{}", bat.status, power),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(bat_spans));

        // Battery health, cycle count & ETA row when space allows
        if lines.len() < inner_h {
            let mut meta = Vec::new();
            if let Some(health) = bat.health_percent {
                meta.push(format!("Health {health}%"));
            }
            if let Some(cycles) = bat.cycle_count {
                meta.push(format!("{cycles} cycles"));
            }
            if let Some(mins) = bat.time_remaining_mins {
                let verb = if bat.status.eq_ignore_ascii_case("charging") {
                    "to full"
                } else {
                    "left"
                };
                meta.push(format!("~{} {verb}", format_eta(mins)));
            }
            if !meta.is_empty() {
                lines.push(Line::from(vec![
                    Span::styled("PWR ", Style::default().fg(palette().sage)),
                    Span::styled(
                        truncate(&meta.join(" · "), inner_w.saturating_sub(4)),
                        Style::default().fg(palette().butter),
                    ),
                ]));
            }
        }
    }

    // Thermal sensors breakdown row when vertical space allows
    if !app.status.thermal_sensors.is_empty() && lines.len() < inner_h {
        if lines.len() + 2 < inner_h {
            lines.push(Line::raw(""));
        }
        let mut therm_spans = vec![Span::styled(
            "THM ",
            Style::default()
                .fg(palette().sage)
                .add_modifier(Modifier::BOLD),
        )];
        for (idx, sensor) in app.status.thermal_sensors.iter().enumerate() {
            if idx > 0 {
                therm_spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
            }
            therm_spans.push(Span::styled(
                format!("{} ", sensor.label),
                Style::default().fg(palette().sage),
            ));
            therm_spans.push(Span::styled(
                format!("{:.0}°C", sensor.temp_celsius),
                Style::default()
                    .fg(temp_color(sensor.temp_celsius))
                    .add_modifier(Modifier::BOLD),
            ));
        }
        lines.push(Line::from(therm_spans));
    }

    // Scheduler / Clock boost summary row when vertical space allows
    if lines.len() < inner_h {
        let mut info_parts = Vec::new();
        if app.status.cpu_power.total_tasks > 0 {
            info_parts.push(format!(
                "{} run / {} thr",
                app.status.cpu_power.running_tasks, app.status.cpu_power.total_tasks
            ));
        }
        if let Some(max_mhz) = app.status.cpu_power.max_freq_mhz {
            info_parts.push(format!("Max {:.2} GHz", f64::from(max_mhz) / 1000.0));
        }
        info_parts.push(format!("Load {:.2}", app.status.load_average.one));

        lines.push(Line::from(vec![
            Span::styled("SYS ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&info_parts.join(" · "), inner_w.saturating_sub(4)),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_memory_and_storage(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let mem = &app.status.memory;
    let raw_used_pct = ratio_percent(mem.used_bytes, mem.total_bytes);
    let used_pct = app.disp_ram.clamp(0.0, 100.0);
    let cache_pct = ratio_percent(mem.cached_bytes, mem.total_bytes);
    let avail_pct = ratio_percent(mem.available_bytes, mem.total_bytes);

    let title_left = Line::from(vec![
        Span::styled(
            " ▸ MEMORY & STORAGE ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", format_bytes(mem.total_bytes)),
            Style::default().fg(palette().sage),
        ),
    ]);

    let mem_accent = if matches!(
        app.bottleneck.kind,
        BottleneckKind::DiskIoStall | BottleneckKind::MemoryThrash | BottleneckKind::DStateFreeze
    ) || raw_used_pct >= 92.0
    {
        Some(palette().coral)
    } else if raw_used_pct >= 84.0 {
        Some(palette().amber)
    } else {
        None
    };

    let mut block = reactive_card_block(title_left, mem_accent, app.ui_phase);
    let mut psi_spans = Vec::new();
    if let Some(p) = app.status.cpu_pressure {
        psi_spans.push(Span::styled("C ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(p) = app.status.io_pressure {
        if !psi_spans.is_empty() {
            psi_spans.push(Span::styled("·", Style::default().fg(palette().border)));
        }
        psi_spans.push(Span::styled("IO ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(p) = app.status.memory_pressure {
        if !psi_spans.is_empty() {
            psi_spans.push(Span::styled("·", Style::default().fg(palette().border)));
        }
        psi_spans.push(Span::styled("M ", Style::default().fg(palette().sage)));
        psi_spans.push(Span::styled(
            format!("{:.0}%", p.some_avg10),
            Style::default()
                .fg(pressure_color(p.some_avg10))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if app.status.uninterruptible_count > 0 {
        psi_spans.push(Span::styled(
            format!(" D:{}", app.status.uninterruptible_count),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if !psi_spans.is_empty() {
        psi_spans.insert(
            0,
            Span::styled(" PSI ", Style::default().fg(palette().sage)),
        );
        psi_spans.push(Span::raw(" "));
        block = block.title_top(Line::from(psi_spans).alignment(Alignment::Right));
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let label_w: usize = if inner_w >= 58 {
        10
    } else if inner_w >= 46 {
        8
    } else {
        6
    };
    // Dynamic full-width bar: label_w + bar_w + " 100.0% " (8) + "330.2 GiB free" (15)
    let bar_w = inner_w.saturating_sub(label_w + 23).clamp(8, 56);
    let mut lines = Vec::new();

    // RAM Used
    let mut used_row = vec![Span::styled(
        format!("{:<label_w$}", "USED"),
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )];
    used_row.extend(mini_bar_spans(used_pct, bar_w));
    used_row.push(Span::styled(
        format!(" {:>4.1}% ", used_pct),
        Style::default()
            .fg(level_color(used_pct))
            .add_modifier(Modifier::BOLD),
    ));
    used_row.push(Span::styled(
        format_bytes(mem.used_bytes),
        Style::default().fg(palette().butter),
    ));
    lines.push(Line::from(used_row));

    // RAM Cached
    let mut cache_row = vec![Span::styled(
        format!("{:<label_w$}", "CACHE"),
        Style::default().fg(palette().sage),
    )];
    cache_row.extend(colored_bar_spans(cache_pct, bar_w, palette().mint));
    cache_row.push(Span::styled(
        format!(" {:>4.1}% ", cache_pct),
        Style::default().fg(palette().mint),
    ));
    cache_row.push(Span::styled(
        format_bytes(mem.cached_bytes),
        Style::default().fg(palette().sage),
    ));
    lines.push(Line::from(cache_row));

    // RAM Available
    let mut avail_row = vec![Span::styled(
        format!("{:<label_w$}", "AVAIL"),
        Style::default().fg(palette().sage),
    )];
    avail_row.extend(colored_bar_spans(avail_pct, bar_w, palette().butter));
    avail_row.push(Span::styled(
        format!(" {:>4.1}% ", avail_pct),
        Style::default().fg(palette().butter),
    ));
    avail_row.push(Span::styled(
        format_bytes(mem.available_bytes),
        Style::default().fg(palette().sage),
    ));
    lines.push(Line::from(avail_row));

    let storage_rows = usize::from(mem.swap_total_bytes > 0) + app.status.disks.len();
    let extra_rows =
        usize::from(app.status.zram.is_some()) + usize::from(app.status.disk_io.is_some());
    let min_for_trend = 3 + storage_rows + extra_rows + 3; // data rows + 3 rows reserved for RAM TREND
    if inner_h > min_for_trend {
        lines.push(Line::raw(""));
    }

    if mem.swap_total_bytes > 0 {
        let swap_pct = app.disp_swap.clamp(0.0, 100.0);
        let mut s = vec![Span::styled(
            format!("{:<label_w$}", "SWAP"),
            Style::default().fg(palette().sage),
        )];
        s.extend(mini_bar_spans(swap_pct, bar_w));
        s.push(Span::styled(
            format!(" {:>4.1}% ", swap_pct),
            Style::default().fg(level_color(swap_pct)),
        ));
        s.push(Span::styled(
            format_bytes(mem.swap_used_bytes),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(s));
        if !app.status.disks.is_empty() && inner_h > min_for_trend + 1 {
            lines.push(Line::raw(""));
        }
    }

    let mount_max = label_w.saturating_sub(1).max(5);
    for disk in &app.status.disks {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        let pct = ratio_percent(used, disk.total_bytes);
        let mount = truncate(&disk.mount_point, mount_max);
        let mut d = vec![Span::styled(
            format!("{mount:<label_w$}"),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )];
        d.extend(mini_bar_spans(pct, bar_w));
        d.push(Span::styled(
            format!(" {:>4.1}% ", pct),
            Style::default().fg(level_color(pct)),
        ));
        d.push(Span::styled(
            format!("{} free", format_bytes(disk.available_bytes)),
            Style::default().fg(palette().sage),
        ));
        lines.push(Line::from(d));
    }

    // ZRAM compression efficiency row
    if let Some(zram) = app.status.zram
        && lines.len() < inner_h
    {
        if inner_h > min_for_trend + 2 {
            lines.push(Line::raw(""));
        }
        let saved = zram.orig_bytes.saturating_sub(zram.compr_bytes);
        lines.push(Line::from(vec![
            Span::styled(
                format!("{:<label_w$}", "ZRAM"),
                Style::default().fg(palette().sage),
            ),
            Span::styled(
                format!(
                    "{} → {} ",
                    format_bytes(zram.orig_bytes),
                    format_bytes(zram.compr_bytes)
                ),
                Style::default().fg(palette().butter),
            ),
            Span::styled(
                format!("({:.1}x · saved {})", zram.ratio, format_bytes(saved)),
                Style::default().fg(palette().mint),
            ),
        ]));
    }

    // Live Disk I/O throughput row
    if let Some(ref io) = app.status.disk_io
        && lines.len() < inner_h
    {
        let mut spans = vec![
            Span::styled(
                format!("{:<label_w$}", "DISK IO"),
                Style::default().fg(palette().sage),
            ),
            Span::styled(
                format!("{} ", io.device),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("R ", Style::default().fg(palette().sage)),
            Span::styled(
                format_rate(io.read_bytes_per_sec),
                Style::default()
                    .fg(palette().mint)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled("  W ", Style::default().fg(palette().sage)),
            Span::styled(
                format_rate(io.write_bytes_per_sec),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
        ];
        if inner_w >= 58 {
            spans.push(Span::styled(
                format!(
                    "  (tot R {} / W {})",
                    format_bytes(io.total_read_bytes),
                    format_bytes(io.total_write_bytes)
                ),
                Style::default().fg(palette().sage),
            ));
        }
        lines.push(Line::from(spans));
    }

    let top_rows = lines.len().min(inner_h) as u16;
    let remaining_h = inner.height.saturating_sub(top_rows);

    if remaining_h >= 2 {
        let chunks = Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Length(top_rows),
                Constraint::Length(1),
                Constraint::Min(1),
            ])
            .split(inner);

        frame.render_widget(Paragraph::new(lines), chunks[0]);

        let peak_ram = app.ram_history.iter().copied().fold(used_pct, f64::max);
        let header_line = format!("─ RAM TREND · peak {peak_ram:.1}% ");
        let fill_len = inner_w.saturating_sub(header_line.chars().count());
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled(header_line, Style::default().fg(palette().sage)),
                Span::styled("─".repeat(fill_len), Style::default().fg(palette().forest)),
            ])),
            chunks[1],
        );

        let samples: Vec<f64> = app.ram_history.iter().copied().collect();
        let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
        let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;
        let ram_canvas = Canvas::default()
            .background_color(palette().canvas)
            .marker(Marker::Braille)
            .x_bounds([0.0, max_x])
            .y_bounds([0.0, 100.0])
            .paint(move |ctx| {
                ctx.draw(&CanvasLine {
                    x1: 0.0,
                    y1: 50.0,
                    x2: max_x,
                    y2: 50.0,
                    color: palette().forest,
                });
                let mut calm_pts = Vec::new();
                let mut warm_pts = Vec::new();
                let mut hot_pts = Vec::new();
                for (i, &val) in samples.iter().enumerate() {
                    let x = offset + i as f64;
                    let steps = ((val / 10.0).ceil() as usize).max(1);
                    for s in 0..=steps {
                        let y = (val * (s as f64 / steps as f64)).clamp(1.0, 100.0);
                        if val >= 85.0 {
                            hot_pts.push((x, y));
                        } else if val >= 68.0 {
                            warm_pts.push((x, y));
                        } else {
                            calm_pts.push((x, y));
                        }
                    }
                }
                if !calm_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &calm_pts,
                        color: palette().mint,
                    });
                }
                if !warm_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &warm_pts,
                        color: palette().butter,
                    });
                }
                if !hot_pts.is_empty() {
                    ctx.draw(&Points {
                        coords: &hot_pts,
                        color: palette().coral,
                    });
                }
            });
        frame.render_widget(ram_canvas, chunks[2]);
    } else {
        frame.render_widget(Paragraph::new(lines), inner);
    }
}

fn draw_dev_environment(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let title_left = Line::from(vec![Span::styled(
        " ▸ DEV ENVIRONMENT ",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let dev_accent = (!app.status.failed_user_units.is_empty()).then_some(palette().amber);
    let mut block = reactive_card_block(title_left, dev_accent, app.ui_phase);
    if let Some(ref net) = app.status.net_traffic {
        block = block.title_top(
            Line::from(vec![
                Span::styled(" ↓ ", Style::default().fg(palette().mint)),
                Span::styled(
                    format_rate(net.rx_bytes_per_sec),
                    Style::default()
                        .fg(palette().mint)
                        .add_modifier(Modifier::BOLD),
                ),
                Span::styled("  ↑ ", Style::default().fg(palette().butter)),
                Span::styled(
                    format!("{} ", format_rate(net.tx_bytes_per_sec)),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
            ])
            .alignment(Alignment::Right),
        );
    }
    let inner = block.inner(area);
    frame.render_widget(block, area);

    let inner_w = usize::from(inner.width);
    let inner_h = usize::from(inner.height);
    let max_val = inner_w.saturating_sub(10).max(8);
    let mut lines = Vec::new();

    // Network interface + live throughput + sparkline
    let net_str = app
        .status
        .network
        .as_ref()
        .map(|n| format!("{} · {}", n.interface, n.ipv4))
        .unwrap_or_else(|| String::from("offline / local"));
    let mut net_spans = vec![
        Span::styled("NET       ", Style::default().fg(palette().sage)),
        Span::styled(
            truncate(&net_str, max_val),
            Style::default().fg(palette().mint),
        ),
    ];
    if let Some(ref traffic) = app.status.net_traffic
        && inner_w >= 54
    {
        net_spans.push(Span::styled(
            format!(
                "  (tot ↓{} ↑{})",
                format_bytes(traffic.total_rx_bytes),
                format_bytes(traffic.total_tx_bytes)
            ),
            Style::default().fg(palette().sage),
        ));
    }
    lines.push(Line::from(net_spans));

    if let Some(ref traffic) = app.status.net_traffic
        && lines.len() + 4 < inner_h
    {
        let spark_w = (inner_w.saturating_sub(34) / 2).clamp(5, 16);
        let rx_spark = sparkline_string(&app.net_history, spark_w);
        let tx_spark = sparkline_string(&app.net_tx_history, spark_w);
        lines.push(Line::from(vec![
            Span::styled("TRAFFIC   ", Style::default().fg(palette().sage)),
            Span::styled(
                format!("↓{:<9}", format_rate(traffic.rx_bytes_per_sec)),
                Style::default().fg(palette().mint),
            ),
            Span::styled(rx_spark, Style::default().fg(palette().mint)),
            Span::styled(
                format!(" ↑{:<9}", format_rate(traffic.tx_bytes_per_sec)),
                Style::default().fg(palette().butter),
            ),
            Span::styled(tx_spark, Style::default().fg(palette().butter)),
        ]));
    }

    // Listening Ports — prioritize user-owned & dev ports (e.g. :8080, :3000) first so active
    // localhost servers are always visible even when many system sockets are open.
    let per_row = if inner_w >= 58 { 3 } else { 2 };
    let max_port_rows = if inner_h >= 12 { 4 } else { 3 };
    let ordered_ports = prioritized_ports(&app.status.listening_ports);
    if ordered_ports.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PORTS     ", Style::default().fg(palette().sage)),
            Span::styled("none listening", Style::default().fg(palette().sage)),
        ]));
    } else {
        let total_ports = ordered_ports.len();
        let max_shown = per_row * max_port_rows;
        let overflow = total_ports.saturating_sub(max_shown);
        let port_label_padded = format!("{:<10}", format!("PORTS {total_ports}"));

        let chunks: Vec<&[&ListeningPort]> =
            ordered_ports.chunks(per_row).take(max_port_rows).collect();
        let last_row_idx = chunks.len().saturating_sub(1);

        for (row_i, chunk) in chunks.into_iter().enumerate() {
            let mut spans = vec![Span::styled(
                if row_i == 0 {
                    port_label_padded.clone()
                } else {
                    String::from("          ")
                },
                Style::default().fg(palette().sage),
            )];
            for (idx, p) in chunk.iter().enumerate() {
                if idx > 0 {
                    spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
                }
                let proc_name = p
                    .process
                    .as_deref()
                    .unwrap_or_else(|| well_known_port_label(p.port));
                let is_dev = is_user_or_dev_port(p);
                if is_dev {
                    spans.push(Span::styled("●", Style::default().fg(palette().mint)));
                }
                spans.push(Span::styled(
                    format!(":{}", p.port),
                    Style::default()
                        .fg(if is_dev {
                            palette().butter
                        } else {
                            palette().sage
                        })
                        .add_modifier(Modifier::BOLD),
                ));
                spans.push(Span::styled(
                    format!(" {}", truncate(proc_name, 10)),
                    Style::default().fg(if is_dev {
                        palette().mint
                    } else {
                        palette().sage
                    }),
                ));
            }
            if row_i == last_row_idx && overflow > 0 {
                spans.push(Span::styled(
                    format!(" +{overflow} more"),
                    Style::default()
                        .fg(palette().amber)
                        .add_modifier(Modifier::BOLD),
                ));
            }
            lines.push(Line::from(spans));
        }
    }

    // Podman / Toolbox Containers
    if app.status.containers.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("PODMAN    ", Style::default().fg(palette().sage)),
            Span::styled(
                "0 running (podman / docker)",
                Style::default().fg(palette().sage),
            ),
        ]));
    } else {
        let names: Vec<String> = app
            .status
            .containers
            .iter()
            .map(|c| {
                if c.is_toolbox {
                    format!("{} [tb]", c.name)
                } else {
                    c.name.clone()
                }
            })
            .collect();
        let summary = format!("{} up · {}", app.status.containers.len(), names.join(", "));
        lines.push(Line::from(vec![
            Span::styled("PODMAN    ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&summary, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    // Systemd user health
    if app.status.failed_user_units.is_empty() {
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(palette().sage)),
            Span::styled(
                "✓ all user units healthy",
                Style::default().fg(palette().mint),
            ),
        ]));
    } else {
        let failed = format!(
            "▲ {} failed: {}",
            app.status.failed_user_units.len(),
            app.status.failed_user_units.join(", ")
        );
        lines.push(Line::from(vec![
            Span::styled("SYSTEMD   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&failed, max_val),
                Style::default().fg(palette().amber),
            ),
        ]));
    }

    // Detected developer toolchains strip
    if !app.status.toolchains.is_empty() && lines.len() < inner_h {
        if lines.len() + 3 < inner_h {
            lines.push(Line::raw(""));
        }
        let stack_summary = app
            .status
            .toolchains
            .iter()
            .map(|t| format!("{} {}", t.name, t.version))
            .collect::<Vec<_>>()
            .join(" · ");
        lines.push(Line::from(vec![
            Span::styled("STACK     ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&stack_summary, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    // Workspace projects quick summary
    if app.projects_loaded && lines.len() < inner_h {
        let dirty = app
            .projects
            .iter()
            .filter(|p| p.git_dirty_count > 0)
            .count();
        let summary = if app.projects.is_empty() {
            String::from("0 repos · press [3] to view")
        } else if dirty > 0 {
            format!(
                "{} repo(s) · {} dirty · press [3] or [e]",
                app.projects.len(),
                dirty
            )
        } else {
            format!(
                "{} repo(s) · all clean · press [3] or [e]",
                app.projects.len()
            )
        };
        lines.push(Line::from(vec![
            Span::styled("PROJECTS  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&summary, max_val),
                Style::default().fg(if dirty > 0 {
                    palette().amber
                } else {
                    palette().mint
                }),
            ),
        ]));
    }

    // Cremlyn SQLite history & background timer status
    if lines.len() < inner_h {
        lines.push(Line::from(vec![
            Span::styled("HISTORY   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&app.observatory_summary, max_val),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(lines), inner);
}

fn draw_processes(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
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

fn draw_right_tabs(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let tab_span = |label: &str, active: bool| -> Span<'static> {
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

    let (l1, l2, l3, l4, l5) = if area.width < 60 {
        ("1 PROC", "2 GPU", "3 PROJ", "4 AI", "5 HIST")
    } else {
        (
            "1 PROCESSES",
            "2 GPU",
            "3 PROJECTS",
            "4 AI CHAT",
            "5 HISTORY",
        )
    };

    let tabs = Line::from(vec![
        tab_span(l1, app.right_tab == RightTab::Processes),
        Span::styled(" ", Style::default().bg(palette().canvas)),
        tab_span(l2, app.right_tab == RightTab::Gpu),
        Span::styled(" ", Style::default().bg(palette().canvas)),
        tab_span(l3, app.right_tab == RightTab::Projects),
        Span::styled(" ", Style::default().bg(palette().canvas)),
        tab_span(l4, app.right_tab == RightTab::AiChat),
        Span::styled(" ", Style::default().bg(palette().canvas)),
        tab_span(l5, app.right_tab == RightTab::History),
    ]);

    if area.width >= 68 {
        let hint = Line::from(Span::styled("Tab ↹ ", Style::default().fg(palette().sage)));
        let cols = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Min(60), Constraint::Length(8)])
            .split(area);
        frame.render_widget(Paragraph::new(tabs), cols[0]);
        frame.render_widget(Paragraph::new(hint).alignment(Alignment::Right), cols[1]);
    } else {
        frame.render_widget(Paragraph::new(tabs), area);
    }
}

fn draw_gpu(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let Some(gpu) = app.gpus.get(app.gpu_idx) else {
        let block = card_block(Line::from(Span::styled(
            " ▸ GPU MONITOR ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No DRM or NVIDIA GPU telemetry exposed in /sys/class/drm.",
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            inner,
        );
        return;
    };

    let sections = if area.height >= 20 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Percentage(34),
                Constraint::Length(10),
                Constraint::Min(5),
            ])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([
                Constraint::Min(4),
                Constraint::Length(5),
                Constraint::Min(3),
            ])
            .split(area)
    };

    // 1. Live GPU Activity Braille Waveform
    let busy_val = app.disp_gpu.clamp(0.0, 100.0);

    let clock_str = match (gpu.cur_freq_mhz, gpu.max_freq_mhz) {
        (Some(cur), Some(max)) => format!(" · {cur}/{max} MHz"),
        (Some(cur), None) => format!(" · {cur} MHz"),
        _ => String::new(),
    };
    let wave_left = Line::from(vec![
        Span::styled(
            " ▸ GPU WAVEFORM ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{busy_val:>4.1}%"),
            Style::default()
                .fg(level_color(busy_val))
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(format!("{clock_str} "), Style::default().fg(palette().mint)),
    ]);

    let state_label = gpu.runtime_status.as_deref().unwrap_or("ready");
    let switch_hint = if app.gpus.len() > 1 {
        format!(" [{}/{} ←/→]", app.gpu_idx + 1, app.gpus.len())
    } else {
        String::new()
    };
    let wave_right = Line::from(Span::styled(
        format!(
            " {} ({}) · {state_label}{switch_hint} ",
            gpu.vendor, gpu.driver
        ),
        Style::default().fg(palette().sage),
    ));

    let gpu_accent =
        if !gpu.throttle_reasons.is_empty() || gpu.temp_celsius.is_some_and(|t| t >= 88.0) {
            Some(palette().coral)
        } else if gpu.temp_celsius.is_some_and(|t| t >= 78.0) {
            Some(palette().amber)
        } else {
            None
        };

    let wave_block = reactive_card_block(wave_left, gpu_accent, app.ui_phase)
        .title_top(wave_right.alignment(Alignment::Right));
    let samples: Vec<f64> = app.gpu_history.iter().copied().collect();
    let max_x = (HISTORY_CAP.saturating_sub(1)) as f64;
    let offset = HISTORY_CAP.saturating_sub(samples.len()) as f64;

    let canvas = Canvas::default()
        .block(wave_block)
        .background_color(palette().canvas)
        .marker(Marker::Braille)
        .x_bounds([0.0, max_x])
        .y_bounds([0.0, 100.0])
        .paint(move |ctx| {
            ctx.draw(&CanvasLine {
                x1: 0.0,
                y1: 50.0,
                x2: max_x,
                y2: 50.0,
                color: palette().forest,
            });
            let mut calm_pts = Vec::new();
            let mut warm_pts = Vec::new();
            let mut hot_pts = Vec::new();

            for (i, &val) in samples.iter().enumerate() {
                let x = offset + i as f64;
                let steps = ((val / 8.0).ceil() as usize).max(1);
                for s in 0..=steps {
                    let y = (val * (s as f64 / steps as f64)).clamp(1.0, 100.0);
                    if val >= 85.0 {
                        hot_pts.push((x, y));
                    } else if val >= 60.0 {
                        warm_pts.push((x, y));
                    } else {
                        calm_pts.push((x, y));
                    }
                }
            }
            if !calm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &calm_pts,
                    color: palette().mint,
                });
            }
            if !warm_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &warm_pts,
                    color: palette().butter,
                });
            }
            if !hot_pts.is_empty() {
                ctx.draw(&Points {
                    coords: &hot_pts,
                    color: palette().coral,
                });
            }
        });
    frame.render_widget(canvas, sections[0]);

    // 2. GPU Hardware, Clocks, VRAM/Shared, Throttle & Displays
    let hw_title = Line::from(vec![
        Span::styled(
            " ▸ GPU TELEMETRY ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("{} ", gpu.card_id),
            Style::default().fg(palette().sage),
        ),
    ]);
    let mut hw_block = card_block(hw_title);
    if let Some(ref slot) = gpu.pci_slot {
        hw_block = hw_block.title_top(
            Line::from(Span::styled(
                format!(" PCI {slot} "),
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );
    }
    let hw_inner = hw_block.inner(sections[1]);
    frame.render_widget(hw_block, sections[1]);

    let hw_w = usize::from(hw_inner.width);
    let max_val = hw_w.saturating_sub(11).max(12);
    let bar_w = hw_w.saturating_sub(34).clamp(8, 44);
    let mut hw_lines = Vec::new();

    hw_lines.push(Line::from(vec![
        Span::styled("MODEL     ", Style::default().fg(palette().sage)),
        Span::styled(
            truncate(&gpu.name, max_val),
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
    ]));

    // Busy bar
    let mut busy_row = vec![Span::styled(
        "BUSY      ",
        Style::default().fg(palette().sage),
    )];
    busy_row.extend(mini_bar_spans(busy_val, bar_w));
    let busy_src = if gpu.busy_percent.is_some() {
        "RC6 / hardware"
    } else {
        "clock estimate"
    };
    busy_row.push(Span::styled(
        format!(" {:>5.1}% ", busy_val),
        Style::default()
            .fg(level_color(busy_val))
            .add_modifier(Modifier::BOLD),
    ));
    busy_row.push(Span::styled(busy_src, Style::default().fg(palette().sage)));
    hw_lines.push(Line::from(busy_row));

    // Clock bar
    if let (Some(cur), Some(max)) = (gpu.cur_freq_mhz, gpu.max_freq_mhz) {
        let clk_pct = if max > 0 {
            (f64::from(cur) / f64::from(max)) * 100.0
        } else {
            0.0
        };
        let mut clk_row = vec![Span::styled(
            "CLOCK     ",
            Style::default().fg(palette().sage),
        )];
        clk_row.extend(colored_bar_spans(clk_pct, bar_w, palette().mint));
        let req = gpu
            .req_freq_mhz
            .map(|r| format!(" (req {r})"))
            .unwrap_or_default();
        clk_row.push(Span::styled(
            format!(" {cur:>4} / {max} MHz"),
            Style::default().fg(palette().butter),
        ));
        clk_row.push(Span::styled(req, Style::default().fg(palette().sage)));
        hw_lines.push(Line::from(clk_row));
    }

    // VRAM (discrete) or Shared Memory (integrated)
    if let (Some(used), Some(total)) = (gpu.vram_used_bytes, gpu.vram_total_bytes) {
        let vram_pct = ratio_percent(used, total);
        let mut vr = vec![Span::styled(
            "VRAM      ",
            Style::default().fg(palette().sage),
        )];
        vr.extend(mini_bar_spans(vram_pct, bar_w));
        vr.push(Span::styled(
            format!(" {:>4.1}% ", vram_pct),
            Style::default().fg(level_color(vram_pct)),
        ));
        vr.push(Span::styled(
            format!("{} / {}", format_bytes(used), format_bytes(total)),
            Style::default().fg(palette().butter),
        ));
        hw_lines.push(Line::from(vr));
    } else {
        hw_lines.push(Line::from(vec![
            Span::styled("MEMORY    ", Style::default().fg(palette().sage)),
            Span::styled("Shared System RAM", Style::default().fg(palette().butter)),
            Span::styled(
                format!(
                    " (Integrated iGPU · {} host RAM available)",
                    format_bytes(app.status.memory.available_bytes)
                ),
                Style::default().fg(palette().sage),
            ),
        ]));
    }

    // Thermals, Power & Throttle status
    let mut stat_spans = vec![Span::styled(
        "STATUS    ",
        Style::default().fg(palette().sage),
    )];
    if gpu.throttle_reasons.is_empty() {
        stat_spans.push(Span::styled(
            "✓ no throttling",
            Style::default().fg(palette().mint),
        ));
    } else {
        stat_spans.push(Span::styled(
            format!("▲ throttled: {}", gpu.throttle_reasons.join(", ")),
            Style::default()
                .fg(palette().coral)
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(t) = gpu.temp_celsius {
        stat_spans.push(Span::styled(" · ", Style::default().fg(palette().border)));
        stat_spans.push(Span::styled(
            format!("{t:.0}°C"),
            Style::default()
                .fg(temp_color(t))
                .add_modifier(Modifier::BOLD),
        ));
    }
    if let Some(w) = gpu.power_watts {
        stat_spans.push(Span::styled(
            format!(" · {w:.1}W"),
            Style::default().fg(palette().butter),
        ));
    }
    hw_lines.push(Line::from(stat_spans));

    // Hardware Engines
    if !gpu.engines.is_empty() {
        hw_lines.push(Line::from(vec![
            Span::styled("ENGINES   ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&gpu.engines.join(" · "), max_val),
                Style::default().fg(palette().mint),
            ),
        ]));
    }

    // Displays
    if !gpu.displays.is_empty() {
        let connected: Vec<String> = gpu
            .displays
            .iter()
            .filter(|d| d.connected)
            .map(|d| match &d.mode {
                Some(m) => format!("● {} ({m})", d.connector),
                None => format!("● {}", d.connector),
            })
            .collect();
        let disconn = gpu.displays.iter().filter(|d| !d.connected).count();
        let mut disp_text = if connected.is_empty() {
            String::from("no active display")
        } else {
            connected.join(" · ")
        };
        if disconn > 0 {
            disp_text.push_str(&format!(" · {disconn} disconnected"));
        }
        hw_lines.push(Line::from(vec![
            Span::styled("DISPLAYS  ", Style::default().fg(palette().sage)),
            Span::styled(
                truncate(&disp_text, max_val),
                Style::default().fg(palette().butter),
            ),
        ]));
    }

    frame.render_widget(Paragraph::new(hw_lines), hw_inner);

    // 3. Active GPU Clients Table (from /proc/<pid>/fdinfo)
    let proc_title = Line::from(vec![
        Span::styled(
            " ▸ GPU CLIENTS ",
            Style::default()
                .fg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!("({} active) ", gpu.processes.len()),
            Style::default().fg(palette().sage),
        ),
    ]);
    let proc_block = card_block(proc_title);

    if gpu.processes.is_empty() {
        let p_inner = proc_block.inner(sections[2]);
        frame.render_widget(proc_block, sections[2]);
        frame.render_widget(
            Paragraph::new(vec![
                Line::raw(""),
                Line::from(Span::styled(
                    "  No user DRM render clients currently active (apps like Brave, GNOME Shell, or games appear here).",
                    Style::default().fg(palette().sage),
                )),
            ])
            .wrap(Wrap { trim: true }),
            p_inner,
        );
    } else {
        let rows: Vec<Row<'_>> = gpu
            .processes
            .iter()
            .map(|p| {
                let mem = if p.memory_bytes > 0 {
                    format_bytes(p.memory_bytes)
                } else {
                    String::from("shared")
                };
                let render = if p.render_ns > 0 {
                    format_duration_ns(p.render_ns)
                } else {
                    String::from("—")
                };
                Row::new(vec![
                    Cell::from(format!("{:>6}", p.pid)).style(Style::default().fg(palette().sage)),
                    Cell::from(truncate(&p.name, 26)).style(
                        Style::default()
                            .fg(palette().butter)
                            .add_modifier(Modifier::BOLD),
                    ),
                    Cell::from(format!("{mem:>10}")).style(Style::default().fg(palette().mint)),
                    Cell::from(format!("{render:>10}")).style(Style::default().fg(palette().sage)),
                ])
            })
            .collect();

        let header = Row::new(vec![
            Cell::from("   PID"),
            Cell::from("CLIENT PROCESS"),
            Cell::from("   GPU MEM"),
            Cell::from("    RENDER"),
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
                Constraint::Min(16),
                Constraint::Length(11),
                Constraint::Length(11),
            ],
        )
        .header(header)
        .block(proc_block);

        frame.render_widget(table, sections[2]);
    }
}

enum ProjectListRow<'a> {
    FolderHeader { label: String, count: usize },
    Project(&'a ProjectInfo),
}

fn draw_projects(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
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

fn draw_ai_chat(frame: &mut Frame<'_>, area: Rect, app: &App) {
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
            format!(" {} · effort:{} ", app.chat_model, app.chat_effort.label()),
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
                    " type a question, /new, /model, /effort, /history, or /diag",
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
                " — web, code, files & Linux.",
                Style::default().fg(palette().sage),
            ),
        ]));
        lines.push(Line::raw(""));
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
        if !app.chat_has_key {
            lines.push(Line::raw(""));
            lines.push(Line::from(vec![
                Span::styled(
                    "  ▲ No AI API key detected: ",
                    Style::default().fg(palette().amber),
                ),
                Span::styled(
                    "export GEMINI_API_KEY / OPENAI_API_KEY / ANTHROPIC_API_KEY / DEEPSEEK_API_KEY",
                    Style::default().fg(palette().butter),
                ),
            ]));
            lines.push(Line::from(vec![
                Span::styled("    or save keys to ", Style::default().fg(palette().sage)),
                Span::styled(
                    default_api_key_path().parent().map_or_else(
                        || String::from("~/.config/cremlyn/{gemini,openai,anthropic,deepseek}.key"),
                        |dir| {
                            format!(
                                "{}/{{gemini,openai,anthropic,deepseek}}.key",
                                compact_home_path(dir)
                            )
                        },
                    ),
                    Style::default().fg(palette().butter),
                ),
            ]));
        }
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

fn draw_footer_bar(frame: &mut Frame<'_>, area: Rect, app: &App) {
    let key = |k: &str| {
        Span::styled(
            format!(" {k} "),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        )
    };
    let desc = |d: &str| {
        Span::styled(
            format!(" {d}  "),
            Style::default().fg(palette().butter).bg(palette().forest),
        )
    };

    if app.right_tab == RightTab::AiChat {
        let line = Line::from(vec![
            Span::styled(" ", Style::default().bg(palette().forest)),
            key("/help / F1"),
            desc("commands & feature hints"),
            key("Tab"),
            desc("next tab"),
            key("Esc"),
            desc("back"),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(palette().forest)),
            area,
        );
        return;
    }

    if app.filter_active {
        let line = Line::from(vec![
            Span::styled(" ", Style::default().bg(palette().forest)),
            key("FILTER"),
            Span::styled(
                format!(" {}█  ", app.filter_query),
                Style::default()
                    .fg(palette().butter)
                    .bg(palette().forest)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                "[Enter] apply · [Esc] clear",
                Style::default().fg(palette().sage).bg(palette().forest),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(palette().forest)),
            area,
        );
        return;
    }

    if let Some(ref sync_msg) = app.sync_status_text {
        let wave = DIAMOND_WAVE[app.anim_frame % DIAMOND_WAVE.len()];
        let line = Line::from(vec![
            Span::styled(
                format!(" {wave} "),
                Style::default()
                    .fg(palette().forest)
                    .bg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(
                format!(" {sync_msg} "),
                Style::default()
                    .fg(palette().mint)
                    .bg(palette().forest)
                    .add_modifier(Modifier::BOLD),
            ),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(palette().forest)),
            area,
        );
        return;
    }

    if let Some(ref toast) = app.toast {
        let fg = if toast.is_error {
            palette().coral
        } else {
            palette().mint
        };
        let line = Line::from(vec![Span::styled(
            format!(" {} ", toast.message),
            Style::default()
                .fg(fg)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD),
        )]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(palette().forest)),
            area,
        );
        return;
    }

    if app.right_tab == RightTab::Projects {
        let line = Line::from(vec![
            Span::styled(" ", Style::default().bg(palette().forest)),
            key("l"),
            desc("localhost"),
            key("L"),
            desc("run/stop"),
            key("d"),
            desc("database"),
            key("t"),
            desc("test db"),
            key("g"),
            desc("git"),
            key("s"),
            desc("remote"),
            key("?"),
            desc("help"),
        ]);
        frame.render_widget(
            Paragraph::new(line).style(Style::default().bg(palette().forest)),
            area,
        );
        return;
    }

    let line = Line::from(vec![
        Span::styled(" ", Style::default().bg(palette().forest)),
        key("Esc"),
        desc("menu"),
        key("?"),
        desc("feature hints & commands"),
        key("Ctrl+K / :"),
        desc("palette"),
        key("q"),
        desc("quit"),
    ]);

    frame.render_widget(
        Paragraph::new(line).style(Style::default().bg(palette().forest)),
        area,
    );
}

fn draw_inspect_overlay(frame: &mut Frame<'_>, area: Rect, detail: &ProcessDetail, app: &App) {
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

fn draw_confirm_kill_overlay(frame: &mut Frame<'_>, area: Rect, pid: u32, name: &str) {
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

fn draw_approve_tool_overlay(frame: &mut Frame<'_>, area: Rect, pending: &PendingToolApproval) {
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

fn draw_inspect_project_overlay(frame: &mut Frame<'_>, area: Rect, project: &ProjectInfo) {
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
fn draw_localhost_overlay(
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
fn draw_database_config_overlay(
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

fn draw_workspace_picker_overlay(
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

fn compact_home_path(path: &std::path::Path) -> String {
    if let Some(home) = std::env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        if let Ok(rel) = path.strip_prefix(&home_path) {
            if rel.as_os_str().is_empty() {
                return String::from("~");
            }
            return format!("~/{}", rel.display());
        }
    }
    path.display().to_string()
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
fn prune_synced_paths_from_cache(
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
struct SyncDiffView<'a> {
    selected: &'a HashSet<String>,
    filter: SyncDiffFilter,
    error_count: usize,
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

fn draw_sync_diff_overlay(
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
    } = view;
    let popup = centered_fixed_rect(94, 24, area);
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
            format!(" ↓ {pending_pull} ON SERVER · PULL FIRST "),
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
    chips.push((String::from("[Esc]"), 0));
    // 94-wide popup minus borders and the surrounding padding.
    let footer = Line::from(vec![Span::styled(
        format!(" {} ", fit_sync_footer(&chips, 88)),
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
        .constraints([Constraint::Length(3), Constraint::Min(4)])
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
                (Some(l), Some(r)) if l == r => format!("{} (diff)", format_bytes(l)),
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
                Cell::from(truncate(&item.relative_path, 48)).style(Style::default().fg(
                    if matches!(item.kind, SyncItemKind::RemoteNewer) {
                        palette().coral
                    } else {
                        palette().butter
                    },
                )),
                Cell::from(format!("{size_str:>18}")).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("SEL"),
        Cell::from("  CHANGE"),
        Cell::from("FILE PATH"),
        Cell::from("       LOCAL / SRV"),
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
            Constraint::Min(24),
            Constraint::Length(20),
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

fn draw_sync_errors_overlay(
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

fn draw_confirm_upload_overlay(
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

fn draw_confirm_pull_overlay(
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

fn draw_git_sync_diff_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    report: &GitSyncReport,
    selected: &HashSet<String>,
    state: &mut TableState,
) {
    let popup = centered_fixed_rect(94, 24, area);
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
                Cell::from(truncate(&item.relative_path, 44))
                    .style(Style::default().fg(path_color)),
                Cell::from(truncate(&item.detail, 26)).style(Style::default().fg(palette().sage)),
            ])
        })
        .collect();

    let header = Row::new(vec![
        Cell::from("SEL"),
        Cell::from("  CHANGE"),
        Cell::from("FILE PATH"),
        Cell::from("STATUS"),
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
            Constraint::Min(26),
            Constraint::Length(26),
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

fn draw_confirm_git_pull_overlay(frame: &mut Frame<'_>, area: Rect, report: &GitSyncReport) {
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

fn draw_confirm_git_push_overlay(frame: &mut Frame<'_>, area: Rect, report: &GitSyncReport) {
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

fn draw_git_commit_input_overlay(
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

fn draw_file_diff_overlay(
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

#[allow(clippy::too_many_arguments)]
fn draw_text_viewer_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    kind_label: &str,
    item_title: &str,
    subtitle: &str,
    lines: &[String],
    scroll: u16,
    highlight_diff: bool,
) {
    let w = area.width.saturating_sub(4).clamp(60, 104);
    let h = area.height.saturating_sub(4).clamp(12, 28);
    let popup = centered_fixed_rect(w, h, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![
        Span::styled(
            format!(" ◆ {kind_label} · {} ", truncate(item_title, 44)),
            Style::default()
                .fg(palette().forest)
                .bg(palette().butter)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(
            format!(" {} ", truncate(subtitle, 32)),
            Style::default().fg(palette().mint),
        ),
    ]);
    let total = lines.len();
    let footer = Line::from(vec![Span::styled(
        format!(
            " line {}/{} · [↑↓/PgUp/PgDn] scroll · [Esc/q] back ",
            (scroll as usize + 1).min(total.max(1)),
            total.max(1)
        ),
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

    let styled_lines: Vec<Line<'_>> = lines
        .iter()
        .map(|raw| {
            let style = if highlight_diff {
                if raw.starts_with("=== ") {
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD)
                } else if raw.starts_with("+++ ") || raw.starts_with("--- ") {
                    Style::default()
                        .fg(palette().sage)
                        .add_modifier(Modifier::BOLD)
                } else if raw.starts_with("@@") {
                    Style::default().fg(palette().butter)
                } else if raw.starts_with('+') {
                    Style::default().fg(palette().mint)
                } else if raw.starts_with('-') {
                    Style::default().fg(palette().coral)
                } else {
                    Style::default().fg(Color::Rgb(220, 232, 228))
                }
            } else {
                let lower = raw.to_ascii_lowercase();
                if lower.contains("error") || lower.contains("failed") || lower.contains("fatal") {
                    Style::default().fg(palette().coral)
                } else if lower.contains("warn") {
                    Style::default().fg(palette().amber)
                } else {
                    Style::default().fg(Color::Rgb(220, 232, 228))
                }
            };
            Line::from(Span::styled(raw.as_str(), style))
        })
        .collect();

    frame.render_widget(Paragraph::new(styled_lines).scroll((scroll, 0)), inner);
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

fn draw_history(frame: &mut Frame<'_>, area: Rect, app: &mut App) {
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
            draw_history_sync_log_tab(
                frame,
                inner,
                &filtered_acts,
                &mut app.history_sync_state,
                app.history_file_scroll,
            );
        }
    }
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

fn draw_pause_menu_overlay(frame: &mut Frame<'_>, area: Rect, app: &App, selected: usize) {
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

fn draw_settings_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    app: &App,
    tab: SettingsTab,
    selected_row: usize,
    theme_idx: usize,
) {
    dim_buffer(frame.buffer_mut(), area, 0.62);

    let w = area.width.saturating_sub(4).clamp(80, 106);
    let h = area.height.saturating_sub(4).clamp(21, 27);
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
            let rows: [(&str, String, &str); 9] = [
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
                    "Set Up AI API Keys",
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
            frame.render_widget(Paragraph::new(lines), body_chunks[1]);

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

fn draw_help_overlay(frame: &mut Frame<'_>, area: Rect) {
    let w = area.width.saturating_sub(4).clamp(68, 98);
    let h = area.height.saturating_sub(4).clamp(22, 29);
    let popup = centered_fixed_rect(w, h, area);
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
    let footer = Line::from(Span::styled(
        " [Esc / q / ? / F1] close ",
        Style::default().fg(palette().sage),
    ));
    let block = Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().butter))
        .style(Style::default().bg(palette().canvas))
        .title(title)
        .title_bottom(footer.alignment(Alignment::Right));

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let section = |label: &str| {
        Line::from(vec![Span::styled(
            format!("  {label}"),
            Style::default()
                .fg(palette().amber)
                .add_modifier(Modifier::BOLD),
        )])
    };
    let row = |k: &str, desc: &str| {
        Line::from(vec![
            Span::styled(
                format!("  {k:<11}"),
                Style::default()
                    .fg(palette().butter)
                    .add_modifier(Modifier::BOLD),
            ),
            Span::styled(desc.to_string(), Style::default().fg(palette().sage)),
        ])
    };

    let left_lines = vec![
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
        Line::raw(""),
        section("PROCESSES (1) & GPU (2)"),
        row("↑↓ / j k", "Move selection"),
        row("Enter / x", "Inspect details / kill process"),
        row("m / c / i", "Sort by RAM / CPU / Disk I/O"),
        row("t / n / N", "Group by Project / Throttle / Restore PID"),
        row("← / →", "Switch GPU adapter"),
    ];

    let right_lines = vec![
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
        Line::raw(""),
        section("HISTORY (5)"),
        row("← / → / w", "Vitals / Sync Log · 24h / 7d / 30d"),
        row("Enter", "Send selected event/spike to AI Chat"),
        row("PgUp / Dn", "Scroll affected files list"),
        Line::raw(""),
        section("AI CHAT (4)"),
        row("/diag", "Analyze live system state"),
        row("/preview", "Inspect redacted payload"),
        row("/model", "Switch AI model"),
        row("/effort", "Set reasoning effort"),
        row("/new", "Start fresh thread"),
        row("/history", "Browse saved threads"),
        row("/help", "Open commands overlay"),
    ];

    let cols = Layout::default()
        .direction(Direction::Horizontal)
        .constraints([Constraint::Percentage(50), Constraint::Percentage(50)])
        .split(inner);

    frame.render_widget(Paragraph::new(left_lines), cols[0]);
    frame.render_widget(Paragraph::new(right_lines), cols[1]);
}

#[allow(clippy::too_many_arguments)]
fn draw_bloat_cleaner_overlay(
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

fn draw_maintenance_overlay(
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

fn draw_dev_ops_overlay(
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

fn draw_alerts_config_overlay(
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

fn build_filtered_palette_items(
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

fn draw_command_palette_overlay(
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

fn match_project_name<'a>(projects: &'a [ProjectInfo], cwd: Option<&str>) -> Option<&'a str> {
    let cwd_path = Path::new(cwd?);
    projects
        .iter()
        .filter(|proj| cwd_path.starts_with(&proj.path))
        .max_by_key(|proj| proj.path.as_os_str().len())
        .map(|proj| proj.name.as_str())
}

fn draw_flight_recorder_overlay(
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
    activities: &[&SyncActivityRecord],
    state: &mut TableState,
    file_scroll: u16,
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

    let chunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([Constraint::Percentage(52), Constraint::Percentage(48)])
        .split(area);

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
    frame.render_stateful_widget(table, chunks[0], state);

    // Bottom detail pane: shows the exact list of files affected by the highlighted activity!
    let selected_act = state
        .selected()
        .and_then(|idx| activities.get(idx).copied())
        .or_else(|| activities.first().copied());
    if let Some(act) = selected_act {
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
        let detail_block = Block::default()
            .borders(Borders::TOP)
            .border_style(Style::default().fg(palette().border))
            .title(detail_title);
        let detail_inner = detail_block.inner(chunks[1]);
        frame.render_widget(detail_block, chunks[1]);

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
            for path in &act.files {
                file_lines.push(Line::from(vec![
                    Span::styled(prefix.0, Style::default().fg(prefix.1)),
                    Span::styled(
                        path.as_str(),
                        Style::default().fg(Color::Rgb(228, 240, 235)),
                    ),
                ]));
            }
        }
        frame.render_widget(
            Paragraph::new(file_lines).scroll((file_scroll, 0)),
            detail_inner,
        );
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

fn draw_remote_password_overlay(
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

fn draw_link_remote_overlay(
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

fn draw_ai_keys_overlay(
    frame: &mut Frame<'_>,
    area: Rect,
    providers: &[AiProviderKeyStatus],
    selected: usize,
    key_input: Option<&str>,
) {
    let popup = centered_fixed_rect(92, 16, area);
    frame.render_widget(Clear, popup);

    let title = Line::from(vec![Span::styled(
        " ◆ AI API KEYS SETUP ",
        Style::default()
            .fg(palette().forest)
            .bg(palette().butter)
            .add_modifier(Modifier::BOLD),
    )]);
    let footer_text = if key_input.is_some() {
        " [Enter] save key (0600) · [Esc] cancel "
    } else {
        " [↑↓] provider · [Enter/e] set key · [x] remove saved .key · [Esc] back "
    };
    let block = card_block(title)
        .border_style(Style::default().fg(palette().butter))
        .title_bottom(
            Line::from(Span::styled(
                footer_text,
                Style::default().fg(palette().sage),
            ))
            .alignment(Alignment::Right),
        );

    let inner = block.inner(popup);
    frame.render_widget(block, popup);

    let sections = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(2),
            Constraint::Min(5),
            Constraint::Length(3),
        ])
        .split(inner);

    frame.render_widget(
        Paragraph::new(Line::from(vec![
            Span::styled("  Providers: ", Style::default().fg(palette().sage)),
            Span::styled(
                "Gemini · ChatGPT (OpenAI) · Claude (Anthropic) · DeepSeek  (keys stored 0600 under ~/.config/cremlyn/)",
                Style::default().fg(palette().butter),
            ),
        ])),
        sections[0],
    );

    let mut rows_lines = Vec::with_capacity(providers.len());
    for (idx, prov) in providers.iter().enumerate() {
        let is_sel = idx == selected;
        let marker = if is_sel { "▸" } else { " " };
        let (status_badge, status_color) = match (&prov.source, &prov.masked_preview) {
            (Some(src), Some(preview)) => (format!("✓ {src} · {preview}"), palette().mint),
            (Some(src), None) => (format!("✓ {src}"), palette().mint),
            (None, _) => (String::from("○ not set"), palette().amber),
        };
        let label_style = if is_sel {
            Style::default()
                .fg(palette().butter)
                .bg(palette().forest)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette().mint)
        };
        rows_lines.push(Line::from(vec![
            Span::styled(format!(" {marker} {:<18}", prov.label), label_style),
            Span::styled(
                format!(" {:<28}", status_badge),
                Style::default().fg(status_color),
            ),
            Span::styled(
                format!(
                    " {} | {}",
                    prov.env_hint,
                    compact_home_path(&prov.file_path)
                ),
                Style::default().fg(palette().sage),
            ),
        ]));
    }
    frame.render_widget(Paragraph::new(rows_lines), sections[1]);

    if let Some(buf) = key_input {
        let active_label = providers.get(selected).map_or("Provider", |p| p.label);
        let masked: String = "•".repeat(buf.chars().count().min(48));
        let input_box = Block::default()
            .borders(Borders::ALL)
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(palette().amber))
            .title(Span::styled(
                format!(" PASTE / TYPE {active_label} KEY (input masked) "),
                Style::default()
                    .fg(palette().amber)
                    .add_modifier(Modifier::BOLD),
            ));
        let input_inner = input_box.inner(sections[2]);
        frame.render_widget(input_box, sections[2]);
        frame.render_widget(
            Paragraph::new(Line::from(vec![
                Span::styled("  key: ", Style::default().fg(palette().sage)),
                Span::styled(
                    format!("{masked}█"),
                    Style::default()
                        .fg(palette().butter)
                        .add_modifier(Modifier::BOLD),
                ),
            ])),
            input_inner,
        );
    } else {
        frame.render_widget(
            Paragraph::new(vec![
                Line::from(Span::styled(
                    "  Tip: After setting an OpenAI/Claude/DeepSeek key, enter any model ID via `/model` -> [c].",
                    Style::default().fg(palette().sage),
                )),
                Line::from(Span::styled(
                    "  Press [Enter] on any provider row to enter or update its local `.key` file.",
                    Style::default().fg(palette().sage),
                )),
            ]),
            sections[2],
        );
    }
}

fn draw_model_picker_overlay(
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

fn draw_effort_picker_overlay(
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

fn draw_chat_history_overlay(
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
fn layout_chat_input(input: &str, cursor: usize, inner_w: usize) -> (Vec<Line<'static>>, usize) {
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
fn push_user_bubble(lines: &mut Vec<Line<'static>>, text: &str, view_width: usize) {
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
fn push_ai_message(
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
fn parse_inline_markdown(text: &str, base_color: Color) -> Vec<Span<'static>> {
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

fn centered_fixed_rect(width: u16, height: u16, area: Rect) -> Rect {
    let popup_w = width.min(area.width.saturating_sub(2).max(1));
    let popup_h = height.min(area.height.saturating_sub(2).max(1));
    let x = area.x + area.width.saturating_sub(popup_w) / 2;
    let y = area.y + area.height.saturating_sub(popup_h) / 2;
    Rect::new(x, y, popup_w, popup_h)
}

fn format_relative_age(epoch_secs: i64) -> String {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(epoch_secs);
    let diff = now.saturating_sub(epoch_secs).max(0);
    if diff < 60 {
        String::from("now")
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn centered_rect(percent_x: u16, percent_y: u16, area: Rect) -> Rect {
    let vertical = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - percent_y) / 2),
            Constraint::Percentage(percent_y),
            Constraint::Percentage((100 - percent_y) / 2),
        ])
        .split(area);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - percent_x) / 2),
            Constraint::Percentage(percent_x),
            Constraint::Percentage((100 - percent_x) / 2),
        ])
        .split(vertical[1])[1]
}

fn card_block(title: Line<'_>) -> Block<'_> {
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(palette().border))
        .style(Style::default().bg(palette().canvas))
        .title(title)
}

fn reactive_card_block(title: Line<'_>, accent: Option<Color>, phase: usize) -> Block<'_> {
    let Some(target) = accent else {
        return card_block(title);
    };
    const PULSE: [f64; 6] = [0.24, 0.38, 0.56, 0.72, 0.56, 0.38];
    let border_color = lerp_color(palette().border, target, PULSE[phase % PULSE.len()]);
    Block::default()
        .borders(Borders::ALL)
        .border_type(BorderType::Rounded)
        .border_style(Style::default().fg(border_color))
        .style(Style::default().bg(palette().canvas))
        .title(title)
}

/// Core utilization gauge (`mini_bar_spans`) with a decaying Butter peak-hold tick (`│`) in trailing headroom.
fn core_bar_spans(percent: f64, peak_percent: f64, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let peak = peak_percent.clamp(clamped, 100.0);
    if peak - clamped <= 3.0 {
        return mini_bar_spans(clamped, width);
    }

    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let peak_idx = (((peak / 100.0) * width as f64).round() as usize)
        .saturating_sub(1)
        .min(width.saturating_sub(1));

    if peak_idx < lit || width.saturating_sub(lit) == 0 {
        return mini_bar_spans(clamped, width);
    }

    let mut spans = Vec::with_capacity(6);
    if lit > 0 {
        // Reuse the filled portion + needle from `mini_bar_spans`, stripping its trailing empty run.
        let mut base = mini_bar_spans(clamped, width);
        if width > lit {
            base.pop();
        }
        spans.extend(base);
    }

    let before_peak = peak_idx.saturating_sub(lit);
    let after_peak = width.saturating_sub(peak_idx + 1);
    if before_peak > 0 {
        spans.push(Span::styled(
            "┄".repeat(before_peak),
            Style::default().fg(palette().forest),
        ));
    }
    spans.push(Span::styled(
        "│",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    ));
    if after_peak > 0 {
        spans.push(Span::styled(
            "┄".repeat(after_peak),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

fn heatmap_cell_spans(
    core_idx: usize,
    percent: f64,
    peak_percent: f64,
    cell_width: usize,
    pad_right: bool,
) -> Vec<Span<'static>> {
    let val = percent.clamp(0.0, 100.0);
    let glyph = if peak_percent - val >= 14.0 && val < 70.0 {
        "◈"
    } else if val >= 85.0 {
        "█"
    } else if val >= 60.0 {
        "▓"
    } else if val >= 30.0 {
        "▒"
    } else if val >= 5.0 {
        "░"
    } else {
        "·"
    };
    let glyph_color = if glyph == "◈" {
        palette().butter
    } else {
        level_color(val)
    };
    let label = format!("C{core_idx:<2}");
    let pct = format!("{val:>3.0}%");
    let used = label.len() + 1 + pct.len();
    let tail = if pad_right {
        cell_width.saturating_sub(used).max(1)
    } else {
        0
    };
    let mut spans = vec![
        Span::styled(label, Style::default().fg(palette().sage)),
        Span::styled(
            glyph,
            Style::default()
                .fg(glyph_color)
                .add_modifier(Modifier::BOLD),
        ),
        Span::styled(pct, Style::default().fg(level_color(val))),
    ];
    if tail > 0 {
        spans.push(Span::raw(" ".repeat(tail)));
    }
    spans
}

/// Signature Cremlyn gradient telemetry meter (`▰▰▰▰◆┄┄┄┄`) with Mint -> Butter -> Amber -> Coral ramp.
fn mini_bar_spans(percent: f64, width: usize) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let empty = width.saturating_sub(lit);

    if lit == 0 {
        return vec![Span::styled(
            "┄".repeat(width),
            Style::default().fg(palette().forest),
        )];
    }

    let body_count = lit.saturating_sub(1);
    let mut spans = Vec::with_capacity(5);
    let mut run_color: Option<Color> = None;
    let mut run_len = 0usize;

    for i in 0..body_count {
        let pos_pct = ((i + 1) as f64 / width as f64) * 100.0;
        let seg_color = if pos_pct >= 85.0 {
            palette().coral
        } else if pos_pct >= 65.0 {
            palette().amber
        } else if pos_pct >= 35.0 {
            palette().butter
        } else {
            palette().mint
        };
        if run_color == Some(seg_color) {
            run_len += 1;
        } else {
            if let Some(c) = run_color {
                spans.push(Span::styled("▰".repeat(run_len), Style::default().fg(c)));
            }
            run_color = Some(seg_color);
            run_len = 1;
        }
    }
    if let Some(c) = run_color {
        spans.push(Span::styled("▰".repeat(run_len), Style::default().fg(c)));
    }

    // Cremlyn's signature diamond needle tip at the live reading position.
    let tip_color = if clamped >= 85.0 {
        palette().coral
    } else if clamped >= 65.0 {
        palette().amber
    } else {
        palette().butter
    };
    spans.push(Span::styled(
        "◆",
        Style::default().fg(tip_color).add_modifier(Modifier::BOLD),
    ));
    if empty > 0 {
        spans.push(Span::styled(
            "┄".repeat(empty),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

/// Single-accent Cremlyn telemetry meter (`▰▰▰▰◆┄┄┄┄`) for dedicated categories (Cache, Avail, Clock, Battery).
fn colored_bar_spans(percent: f64, width: usize, color: Color) -> Vec<Span<'static>> {
    if width == 0 {
        return Vec::new();
    }
    let clamped = percent.clamp(0.0, 100.0);
    let lit = ((clamped / 100.0) * width as f64).round() as usize;
    let lit = if clamped > 0.5 { lit.max(1) } else { 0 }.min(width);
    let empty = width.saturating_sub(lit);

    if lit == 0 {
        return vec![Span::styled(
            "┄".repeat(width),
            Style::default().fg(palette().forest),
        )];
    }

    let body = "▰".repeat(lit.saturating_sub(1));
    let mut spans = Vec::with_capacity(3);
    if !body.is_empty() {
        spans.push(Span::styled(body, Style::default().fg(color)));
    }
    spans.push(Span::styled(
        "◆",
        Style::default()
            .fg(palette().butter)
            .add_modifier(Modifier::BOLD),
    ));
    if empty > 0 {
        spans.push(Span::styled(
            "┄".repeat(empty),
            Style::default().fg(palette().forest),
        ));
    }
    spans
}

fn battery_bar_spans(percent: u8, width: usize) -> Vec<Span<'static>> {
    colored_bar_spans(f64::from(percent.min(100)), width, battery_color(percent))
}

fn share_bar_string(percent: f64) -> String {
    const SLOTS: usize = 8;
    let scaled = ((percent / 35.0).clamp(0.0, 1.0) * SLOTS as f64).round() as usize;
    let lit = if percent > 0.2 { scaled.max(1) } else { 0 }.min(SLOTS);
    format!("{}{}", "▪".repeat(lit), "·".repeat(SLOTS - lit))
}

fn level_color(percent: f64) -> Color {
    if percent >= 85.0 {
        palette().coral
    } else if percent >= 65.0 {
        palette().amber
    } else {
        palette().butter
    }
}

fn temp_color(temp_c: f32) -> Color {
    if temp_c >= 80.0 {
        palette().coral
    } else if temp_c >= 65.0 {
        palette().amber
    } else {
        palette().mint
    }
}

fn pressure_color(avg10: f32) -> Color {
    if avg10 >= 20.0 {
        palette().coral
    } else if avg10 >= 5.0 {
        palette().amber
    } else {
        palette().mint
    }
}

fn format_rate(bytes_per_sec: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes_per_sec as f64;
    if b >= MIB {
        format!("{:.1} MiB/s", b / MIB)
    } else if b >= KIB {
        format!("{:.0} KiB/s", b / KIB)
    } else {
        format!("{bytes_per_sec} B/s")
    }
}

fn format_eta(mins: u32) -> String {
    let h = mins / 60;
    let m = mins % 60;
    if h > 0 {
        format!("{h}h {m:02}m")
    } else {
        format!("{m}m")
    }
}

fn is_user_or_dev_port(p: &ListeningPort) -> bool {
    p.pid.is_some() || (p.port >= 1024 && p.port != 5355)
}

fn prioritized_ports(ports: &[ListeningPort]) -> Vec<&ListeningPort> {
    let mut ordered: Vec<&ListeningPort> = ports.iter().collect();
    ordered.sort_by(|a, b| {
        let rank = |p: &ListeningPort| -> u8 {
            if p.pid.is_some() {
                0
            } else if p.port >= 1024 && p.port != 5355 {
                1
            } else {
                2
            }
        };
        rank(a).cmp(&rank(b)).then_with(|| a.port.cmp(&b.port))
    });
    ordered
}

fn format_duration_ns(ns: u64) -> String {
    let ms = ns as f64 / 1_000_000.0;
    if ms >= 60_000.0 {
        format!("{:.1}m", ms / 60_000.0)
    } else if ms >= 1_000.0 {
        format!("{:.1}s", ms / 1_000.0)
    } else {
        format!("{ms:.0}ms")
    }
}

fn well_known_port_label(port: u16) -> &'static str {
    match port {
        22 => "ssh",
        53 => "dns",
        80 => "http",
        443 => "https",
        631 => "cups",
        3000 => "dev-http",
        3306 => "mysql",
        5173 => "vite",
        5355 => "llmnr",
        5432 => "postgres",
        6379 => "redis",
        8000 | 8080 => "http-alt",
        27017 => "mongodb",
        _ => "tcp",
    }
}

fn sparkline_string(samples: &VecDeque<u64>, width: usize) -> String {
    const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];
    if width == 0 {
        return String::new();
    }
    let slice: Vec<u64> = if samples.len() > width {
        samples
            .iter()
            .skip(samples.len() - width)
            .copied()
            .collect()
    } else {
        samples.iter().copied().collect()
    };
    let peak = slice.iter().copied().max().unwrap_or(0).max(1);
    let pad = width.saturating_sub(slice.len());
    let mut out = "▁".repeat(pad);
    for val in slice {
        let idx = (((val as f64 / peak as f64) * 7.0).round() as usize).min(7);
        out.push(BLOCKS[idx]);
    }
    out
}

fn battery_color(percent: u8) -> Color {
    if percent <= 20 {
        palette().coral
    } else if percent <= 40 {
        palette().amber
    } else {
        palette().mint
    }
}

fn ratio_percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64 / total as f64) * 100.0
    }
}

fn clean_os_name(raw: &str) -> String {
    raw.strip_prefix("Linux (")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw)
        .to_string()
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".repeat(max_chars);
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use cremlyn_core::{
        BatteryStats, ContainerInfo, CpuPowerInfo, DiskIoRate, DiskStats, ListeningPort,
        LoadAverage, MemoryPressure, MemoryStats, NetTrafficRate, NetworkInfo, ThermalReading,
        ToolchainInfo, ZramStats,
    };
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    fn sample_status() -> SystemStatus {
        SystemStatus {
            hostname: String::from("fedora-box"),
            os_version: String::from("Linux (Fedora Linux 44)"),
            kernel_version: String::from("7.3.6-200.fc44.x86_64"),
            uptime_secs: 7_200,
            load_average: LoadAverage {
                one: 0.45,
                five: 0.39,
                fifteen: 0.31,
            },
            cpu_count: 8,
            cpu_usage_percent: 18.4,
            per_core_usage: vec![12.0, 24.0, 8.0, 31.0, 15.0, 19.0, 22.0, 16.0],
            cpu_temp_celsius: Some(58.0),
            cpu_power: CpuPowerInfo {
                cur_freq_mhz: Some(2_840),
                max_freq_mhz: Some(4_400),
                governor: Some(String::from("powersave")),
                running_tasks: 2,
                total_tasks: 1_840,
            },
            thermal_sensors: vec![
                ThermalReading {
                    label: String::from("CPU"),
                    temp_celsius: 58.0,
                },
                ThermalReading {
                    label: String::from("Wi-Fi"),
                    temp_celsius: 36.0,
                },
                ThermalReading {
                    label: String::from("Board"),
                    temp_celsius: 45.0,
                },
            ],
            memory: MemoryStats {
                total_bytes: 8 * 1024 * 1024 * 1024,
                used_bytes: 5 * 1024 * 1024 * 1024,
                available_bytes: 3 * 1024 * 1024 * 1024,
                cached_bytes: 2 * 1024 * 1024 * 1024,
                swap_total_bytes: 8 * 1024 * 1024 * 1024,
                swap_used_bytes: 2 * 1024 * 1024 * 1024,
            },
            zram: Some(ZramStats {
                orig_bytes: 3 * 1024 * 1024 * 1024,
                compr_bytes: 1024 * 1024 * 1024,
                ratio: 3.0,
            }),
            memory_pressure: Some(MemoryPressure {
                some_avg10: 0.4,
                some_avg60: 0.2,
                full_avg10: 0.0,
            }),
            cpu_pressure: Some(MemoryPressure {
                some_avg10: 1.2,
                some_avg60: 0.8,
                full_avg10: 0.0,
            }),
            io_pressure: Some(MemoryPressure {
                some_avg10: 0.6,
                some_avg60: 0.3,
                full_avg10: 0.0,
            }),
            uninterruptible_count: 0,
            disk_io: Some(DiskIoRate {
                device: String::from("nvme0n1"),
                read_bytes_per_sec: 12 * 1024 * 1024,
                write_bytes_per_sec: 3 * 1024 * 1024,
                total_read_bytes: 12 * 1024 * 1024 * 1024,
                total_write_bytes: 7 * 1024 * 1024 * 1024,
            }),
            battery: Some(BatteryStats {
                percent: 96,
                status: String::from("Full"),
                power_watts: Some(9.5),
                health_percent: Some(100),
                cycle_count: Some(55),
                time_remaining_mins: Some(165),
            }),
            network: Some(NetworkInfo {
                interface: String::from("wlp0s20f3"),
                ipv4: String::from("192.168.1.58"),
            }),
            net_traffic: Some(NetTrafficRate {
                interface: String::from("wlp0s20f3"),
                rx_bytes_per_sec: 512 * 1024,
                tx_bytes_per_sec: 64 * 1024,
                total_rx_bytes: 400 * 1024 * 1024,
                total_tx_bytes: 45 * 1024 * 1024,
            }),
            toolchains: vec![
                ToolchainInfo {
                    name: String::from("Rust"),
                    version: String::from("1.100"),
                },
                ToolchainInfo {
                    name: String::from("Git"),
                    version: String::from("2.49"),
                },
            ],
            root_disk: Some(DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 320 * 1024 * 1024 * 1024,
            }),
            disks: vec![DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 320 * 1024 * 1024 * 1024,
            }],
            listening_ports: vec![ListeningPort {
                port: 5432,
                address: String::from("127.0.0.1"),
                process: Some(String::from("postgres")),
                pid: Some(1234),
            }],
            containers: vec![ContainerInfo {
                name: String::from("fedora-toolbox-44"),
                status: String::from("Up 1 hour"),
                image: String::from("fedora-toolbox:44"),
                is_toolbox: true,
            }],
            failed_user_units: Vec::new(),
            total_process_count: 185,
            top_memory_processes: vec![
                ProcessInfo {
                    pid: 100,
                    name: String::from("brave"),
                    memory_bytes: 1_200 * 1024 * 1024,
                    cpu_usage_percent: 4.5,
                    io_bytes_per_sec: 128 * 1024,
                    cwd: None,
                    is_d_state: false,
                },
                ProcessInfo {
                    pid: 200,
                    name: String::from("cargo"),
                    memory_bytes: 400 * 1024 * 1024,
                    cpu_usage_percent: 62.0,
                    io_bytes_per_sec: 18 * 1024 * 1024,
                    cwd: None,
                    is_d_state: false,
                },
            ],
        }
    }

    #[test]
    fn tui_renders_full_dashboard_across_standard_and_compact_sizes()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        for (w, h) in [(180, 50), (130, 36), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend)?;
            terminal.draw(|frame| draw_dashboard(frame, &mut app))?;

            let buf = terminal.backend().buffer();
            let rendered: String = buf.content().iter().map(|c| c.symbol()).collect();
            assert!(rendered.contains("CREMLYN"));
            assert!(rendered.contains("CPU WAVEFORM"));
            assert!(rendered.contains("MEMORY & STORAGE"));
            assert!(rendered.contains("DEV ENVIRONMENT"));
            assert!(rendered.contains("PROCESSES"));
            if w >= 180 {
                assert!(rendered.contains("2.84 GHz"));
                assert!(rendered.contains("55 cycles"));
                assert!(rendered.contains("ZRAM"));
                assert!(rendered.contains("DISK IO"));
                assert!(rendered.contains("RAM TREND"));
                assert!(rendered.contains("TRAFFIC"));
                assert!(rendered.contains("Rust 1.100"));
                assert!(rendered.contains("HISTORY"));
            }
        }
        Ok(())
    }

    #[test]
    fn app_navigation_sort_filter_and_speed_controls_behave_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        assert_eq!(app.visible_processes()[0].name, "brave");

        app.sort_mode = SortMode::Cpu;
        assert_eq!(app.visible_processes()[0].name, "cargo");

        // Filter by name and by PID
        app.filter_query = String::from("bra");
        app.clamp_selection();
        assert_eq!(app.visible_processes().len(), 1);
        assert_eq!(app.visible_processes()[0].name, "brave");

        app.filter_query = String::from("200");
        app.clamp_selection();
        assert_eq!(app.visible_processes().len(), 1);
        assert_eq!(app.visible_processes()[0].pid, 200);

        app.filter_query.clear();
        app.clamp_selection();

        app.move_selection(1);
        assert_eq!(app.table_state.selected(), Some(1));
        app.move_selection(50);
        assert_eq!(app.table_state.selected(), Some(1));
        app.select_first();
        assert_eq!(app.table_state.selected(), Some(0));

        app.faster();
        assert_eq!(app.interval(), Duration::from_millis(500));
        app.slower();
        assert_eq!(app.interval(), Duration::from_millis(1_000));

        // Verify overlays render cleanly without panicking
        app.overlay = Overlay::Inspect(ProcessDetail {
            pid: 100,
            parent_pid: Some(1),
            name: String::from("brave"),
            cmdline: String::from("/usr/bin/brave-browser --enable-features=UseOzonePlatform"),
            cwd: Some(String::from("/home/cee")),
            exe: Some(String::from("/usr/bin/brave-browser")),
            memory_bytes: 1_200 * 1024 * 1024,
            run_time_secs: 600,
        });
        let backend = TestBackend::new(100, 30);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("INSPECT"));

        app.overlay = Overlay::ConfirmKill {
            pid: 100,
            name: String::from("brave"),
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let confirm_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(confirm_rendered.contains("CONFIRM SIGTERM"));

        // Verify AI chat pane renders cleanly (both welcome screen and /preview output)
        app.overlay = Overlay::None;
        app.right_tab = RightTab::AiChat;
        assert!(app.chat_messages.is_empty());
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let chat_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(chat_rendered.contains("CREMLYN AI"));
        assert!(chat_rendered.contains("/history"));

        app.chat_input = String::from("/preview");
        app.submit_chat_input(None);
        assert_eq!(app.chat_messages.len(), 1);
        assert!(
            app.chat_messages[0]
                .text
                .contains("Redacted payload preview")
        );

        let md_spans = parse_inline_markdown("High **Swap** from `agy` process", palette().butter);
        let joined: String = md_spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(!joined.contains("**"));
        assert!(!joined.contains('`'));
        assert!(joined.contains("Swap"));
        assert!(joined.contains("agy"));

        app.overlay = Overlay::ApproveTool(PendingToolApproval {
            interaction_id: String::from("v1_test"),
            model: String::from(DEFAULT_GEMINI_MODEL),
            call_id: String::from("fc_1"),
            tool_name: String::from("clean_dev_bloat"),
            arguments: serde_json::json!({}),
            action_title: String::from("Clean Dev Build Bloat"),
            impact_preview: String::from("Delete 1 build artifact dir (899 MiB)"),
            tools_so_far: Vec::new(),
            redactions_applied: 0,
            continuation_messages: None,
        });
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let approve_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(approve_rendered.contains("AI PERMISSION REQUIRED"));
        assert!(approve_rendered.contains("Allow & Run"));
        Ok(())
    }

    #[test]
    fn confirm_kill_shows_buttons_even_on_compact_80x24_terminal()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        app.overlay = Overlay::ConfirmKill {
            pid: 12508,
            name: String::from("kilo"),
        };
        let backend = TestBackend::new(80, 24);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("CONFIRM SIGTERM"));
        assert!(rendered.contains("kilo (PID 12508)"));
        assert!(rendered.contains("Confirm"));
        assert!(rendered.contains("Cancel"));
        Ok(())
    }

    #[test]
    fn typing_animation_reveals_incrementally_and_skips_cleanly() {
        let mut app = App::new(sample_status(), 1);
        app.chat_messages.push(ChatEntry {
            role: ChatRole::Assistant,
            text: String::new(),
        });
        app.chat_typing = Some(TypingAnimation::new(String::from(
            "Fedora workstation healthy with 5.0 GiB used.",
        )));

        app.tick_typing();
        assert!(app.chat_typing.is_some());
        assert!(!app.chat_messages[0].text.is_empty());
        assert!(app.chat_messages[0].text.len() < 45);

        app.finish_typing();
        assert!(app.chat_typing.is_none());
        assert_eq!(
            app.chat_messages[0].text,
            "Fedora workstation healthy with 5.0 GiB used."
        );
    }

    #[test]
    fn projects_tab_and_chat_history_modal_render_cleanly() -> Result<(), Box<dyn std::error::Error>>
    {
        let mut app = App::new(sample_status(), 1);
        app.projects_loaded = true;
        app.projects = vec![ProjectInfo {
            name: String::from("Cremlyn"),
            path: PathBuf::from("/home/cee/Personal.Projects/Cremlyn"),
            stacks: vec![String::from("Rust")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 2,
            active_ports: vec![3000],
            artifact_dirs: vec![String::from("target")],
        }];
        app.clamp_project_selection();
        app.right_tab = RightTab::Projects;

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let proj_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(proj_rendered.contains("DEV PROJECTS"));
        assert!(proj_rendered.contains("Cremlyn"));
        assert!(proj_rendered.contains("Rust"));

        app.overlay = Overlay::InspectProject(app.projects[0].clone());
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let detail_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(detail_rendered.contains("PROJECT · Cremlyn"));

        let mut state = TableState::default();
        state.select(Some(0));
        app.overlay = Overlay::ChatHistory {
            sessions: vec![ChatSessionSummary {
                session_id: String::from("tui-1"),
                started_at: 1_700_000_000,
                last_message_at: 1_700_000_120,
                message_count: 4,
                title: String::from("analyze fedora bloat"),
            }],
            state,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let hist_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(hist_rendered.contains("CHAT HISTORY"));
        assert!(hist_rendered.contains("analyze fedora bloat"));

        app.open_workspace_picker();
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let picker_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(picker_rendered.contains("PROJECT FOLDERS"));

        // Verify SyncDiff, ConfirmUpload, and RemotePassword modals render cleanly
        let demo_remote = ResolvedRemote {
            target: RemoteTarget {
                id: String::from("vscode:demo"),
                name: String::from("Prod PHP"),
                source: RemoteSource::VsCodeSftp,
                protocol: RemoteProtocol::Sftp,
                host: String::from("example.com"),
                port: 22,
                username: String::from("deploy"),
                remote_path: String::from("/var/www/html"),
                local_path: Some(PathBuf::from("/tmp/demo")),
                private_key_path: None,
                ignore_patterns: Vec::new(),
                has_saved_password: false,
                requires_password_prompt: false,
            },
            auth: RemoteAuth::default(),
        };
        let demo_report = SyncDiffReport {
            target_name: String::from("Prod PHP"),
            protocol: RemoteProtocol::Sftp,
            host: String::from("example.com"),
            remote_path: String::from("/var/www/html"),
            local_root: PathBuf::from("/tmp/demo"),
            items: vec![
                cremlyn_core::SyncItem {
                    relative_path: String::from("colleague.php"),
                    kind: SyncItemKind::RemoteNewer,
                    local_size: Some(900),
                    remote_size: Some(1_100),
                    local_mtime: None,
                    remote_mtime: None,
                },
                cremlyn_core::SyncItem {
                    relative_path: String::from("index.php"),
                    kind: SyncItemKind::LocalNew,
                    local_size: Some(1_024),
                    remote_size: None,
                    local_mtime: None,
                    remote_mtime: None,
                },
            ],
            remote_newer_count: 1,
            remote_new_count: 0,
            local_new_count: 1,
            local_newer_count: 0,
            unchanged_count: 4,
            remote_file_count: 5,
            upload_bytes: 1_024,
            pull_bytes: 1_100,
        };
        let mut sync_state = TableState::default();
        sync_state.select(Some(0));
        app.overlay = Overlay::SyncDiff {
            project_path: PathBuf::from("/tmp/demo"),
            remote: demo_remote.clone(),
            report: demo_report.clone(),
            selected: HashSet::new(),
            state: sync_state,
            filter: SyncDiffFilter::All,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let sync_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(sync_rendered.contains("SERVER SYNC"));
        assert!(sync_rendered.contains("colleague.php"));
        assert!(sync_rendered.contains("index.php"));

        app.overlay = Overlay::ConfirmPull {
            project_path: PathBuf::from("/tmp/demo"),
            remote: demo_remote.clone(),
            report: demo_report.clone(),
            return_report: demo_report.clone(),
            selected: HashSet::new(),
            filter: SyncDiffFilter::All,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let pull_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(pull_rendered.contains("CONFIRM PULL FROM SERVER"));
        assert!(pull_rendered.contains("Pull to Local"));

        app.overlay = Overlay::ConfirmUpload {
            project_path: PathBuf::from("/tmp/demo"),
            remote: demo_remote.clone(),
            report: demo_report.clone(),
            return_report: demo_report,
            selected: HashSet::new(),
            filter: SyncDiffFilter::All,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let up_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(up_rendered.contains("CONFIRM SERVER UPLOAD"));
        assert!(up_rendered.contains("Upload Now"));

        app.overlay = Overlay::RemotePassword {
            project_path: PathBuf::from("/tmp/demo"),
            remote: demo_remote,
            input: String::from("secret"),
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let pw_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(pw_rendered.contains("REMOTE PASSWORD"));
        assert!(!pw_rendered.contains("secret"));

        // Server-only files (`remote_newer_count == 0`) show SERVER-ONLY instead of PULL FIRST,
        // and partial sync results prune only succeeded paths from cache.
        let srv_only_path = PathBuf::from("/tmp/srv-only-demo");
        let srv_only_report = SyncDiffReport {
            target_name: String::from("mpsi"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: srv_only_path.clone(),
            items: vec![
                cremlyn_core::SyncItem {
                    relative_path: String::from("images/old1.jpg"),
                    kind: SyncItemKind::RemoteNew,
                    local_size: None,
                    remote_size: Some(300_000),
                    local_mtime: None,
                    remote_mtime: None,
                },
                cremlyn_core::SyncItem {
                    relative_path: String::from("images/old2.jpg"),
                    kind: SyncItemKind::RemoteNew,
                    local_size: None,
                    remote_size: Some(150_000),
                    local_mtime: None,
                    remote_mtime: None,
                },
            ],
            remote_newer_count: 0,
            remote_new_count: 2,
            local_new_count: 0,
            local_newer_count: 0,
            unchanged_count: 10,
            remote_file_count: 12,
            upload_bytes: 0,
            pull_bytes: 450_000,
        };
        let mut srv_state = TableState::default();
        srv_state.select(Some(0));
        app.overlay = Overlay::SyncDiff {
            project_path: srv_only_path.clone(),
            remote: ResolvedRemote {
                target: RemoteTarget {
                    id: String::from("vscode:mpsi"),
                    name: String::from("mpsi"),
                    source: RemoteSource::VsCodeSftp,
                    protocol: RemoteProtocol::Ftp,
                    host: String::from("example.com"),
                    port: 21,
                    username: String::from("u1"),
                    remote_path: String::from("/html"),
                    local_path: Some(srv_only_path.clone()),
                    private_key_path: None,
                    ignore_patterns: Vec::new(),
                    has_saved_password: true,
                    requires_password_prompt: false,
                },
                auth: RemoteAuth::default(),
            },
            report: srv_only_report.clone(),
            selected: HashSet::new(),
            state: srv_state,
            filter: SyncDiffFilter::All,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let srv_only_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(srv_only_buf.contains("SERVER-ONLY"));
        assert!(!srv_only_buf.contains("PULL FIRST"));

        app.project_sync_cache.insert(
            srv_only_path.clone(),
            (
                ResolvedRemote {
                    target: RemoteTarget {
                        id: String::from("vscode:mpsi"),
                        name: String::from("mpsi"),
                        source: RemoteSource::VsCodeSftp,
                        protocol: RemoteProtocol::Ftp,
                        host: String::from("example.com"),
                        port: 21,
                        username: String::from("u1"),
                        remote_path: String::from("/html"),
                        local_path: Some(srv_only_path.clone()),
                        private_key_path: None,
                        ignore_patterns: Vec::new(),
                        has_saved_password: true,
                        requires_password_prompt: false,
                    },
                    auth: RemoteAuth::default(),
                },
                srv_only_report,
            ),
        );
        let next_badge = prune_synced_paths_from_cache(
            &mut app.project_sync_cache,
            &srv_only_path,
            &[String::from("images/old1.jpg")],
        );
        assert_eq!(next_badge, ProjectSyncBadge::Status { pull: 1, push: 0 });
        let (_, cached_after) = &app.project_sync_cache[&srv_only_path];
        assert_eq!(cached_after.items.len(), 1);
        assert_eq!(cached_after.items[0].relative_path, "images/old2.jpg");
        assert_eq!(cached_after.unchanged_count, 11);
        Ok(())
    }

    #[test]
    fn port_8080_is_prioritized_rendered_and_triggers_open_toast()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut status = sample_status();
        status.listening_ports = vec![
            ListeningPort {
                port: 53,
                address: String::from("127.0.0.53"),
                process: None,
                pid: None,
            },
            ListeningPort {
                port: 631,
                address: String::from("127.0.0.1"),
                process: None,
                pid: None,
            },
            ListeningPort {
                port: 3306,
                address: String::from("127.0.0.1"),
                process: None,
                pid: None,
            },
            ListeningPort {
                port: 4096,
                address: String::from("127.0.0.1"),
                process: Some(String::from("kilo")),
                pid: Some(200),
            },
            ListeningPort {
                port: 5355,
                address: String::from("0.0.0.0"),
                process: None,
                pid: None,
            },
            ListeningPort {
                port: 5432,
                address: String::from("127.0.0.1"),
                process: None,
                pid: None,
            },
        ];
        let mut app = App::new(status.clone(), 1);

        // Simulate launching a localhost:8080 server while Cremlyn is running
        status.listening_ports.push(ListeningPort {
            port: 8080,
            address: String::from("127.0.0.1"),
            process: Some(String::from("node")),
            pid: Some(9090),
        });
        app.update(status);

        // Must notify the user via toast
        let toast_msg = app.toast.as_ref().map(|t| t.message.as_str()).unwrap_or("");
        assert!(toast_msg.contains(":8080"));
        assert!(toast_msg.contains("opened"));

        // Must appear in DEV ENVIRONMENT even on compact 100x28 terminal with 7 total ports
        let backend = TestBackend::new(100, 28);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains(":8080"));
        assert!(rendered.contains("node"));
        Ok(())
    }

    #[test]
    fn gpu_tab_renders_waveform_hardware_and_clients_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        use cremlyn_core::{GpuDisplayInfo, GpuProcessInfo};

        let mut app = App::new(sample_status(), 1);
        app.update_gpus(vec![GpuSnapshot {
            card_id: String::from("card1"),
            name: String::from("Intel TigerLake-LP GT2 [Iris Xe Graphics]"),
            vendor: String::from("Intel"),
            driver: String::from("i915"),
            pci_slot: Some(String::from("0000:00:02.0")),
            busy_percent: Some(24.5),
            cur_freq_mhz: Some(650),
            req_freq_mhz: Some(700),
            min_freq_mhz: Some(100),
            max_freq_mhz: Some(1300),
            vram_used_bytes: None,
            vram_total_bytes: None,
            temp_celsius: None,
            power_watts: None,
            runtime_status: Some(String::from("active")),
            throttle_reasons: Vec::new(),
            engines: vec![String::from("Render (rcs0)"), String::from("Video (vcs0)")],
            displays: vec![GpuDisplayInfo {
                connector: String::from("eDP-1"),
                connected: true,
                mode: Some(String::from("1920x1080")),
            }],
            processes: vec![GpuProcessInfo {
                pid: 4242,
                name: String::from("brave"),
                memory_bytes: 128 * 1024 * 1024,
                render_ns: 4_500_000_000,
            }],
        }]);
        app.right_tab = RightTab::Gpu;

        for (w, h) in [(180, 50), (120, 36), (80, 24)] {
            let backend = TestBackend::new(w, h);
            let mut terminal = Terminal::new(backend)?;
            terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
            let rendered: String = terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .map(|c| c.symbol())
                .collect();
            assert!(rendered.contains("GPU WAVEFORM"));
            assert!(rendered.contains("Iris Xe"));
            assert!(rendered.contains("GPU CLIENTS"));
            if w >= 120 {
                assert!(rendered.contains("brave"));
                assert!(rendered.contains("eDP-1"));
            }
        }
        Ok(())
    }

    #[test]
    fn project_folder_grouping_skips_headers_and_enter_reopens_cached_sync()
    -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        app.workspace_roots = vec![PathBuf::from("/tmp/personal"), PathBuf::from("/tmp/work")];
        app.projects_loaded = true;
        app.projects = vec![
            ProjectInfo {
                name: String::from("Cremlyn"),
                path: PathBuf::from("/tmp/personal/Cremlyn"),
                stacks: vec![String::from("Rust")],
                git_branch: Some(String::from("main")),
                git_dirty_count: 1,
                active_ports: Vec::new(),
                artifact_dirs: vec![String::from("target")],
            },
            ProjectInfo {
                name: String::from("hwp"),
                path: PathBuf::from("/tmp/work/hwp"),
                stacks: vec![String::from("PHP"), String::from("Container")],
                git_branch: Some(String::from("master")),
                git_dirty_count: 3,
                active_ports: Vec::new(),
                artifact_dirs: Vec::new(),
            },
        ];
        app.right_tab = RightTab::Projects;
        app.clamp_project_selection();

        // First selectable row skips header 0 and selects row 1 (`Cremlyn`)
        assert_eq!(
            app.selected_project().map(|p| p.name),
            Some(String::from("Cremlyn"))
        );
        // Moving down skips the `/tmp/work` header and lands on `hwp`
        app.move_project_selection(1);
        assert_eq!(
            app.selected_project().map(|p| p.name),
            Some(String::from("hwp"))
        );

        // Cache a sync report for `hwp`, then press Enter -> opens SyncDiff immediately!
        let hwp_path = PathBuf::from("/tmp/work/hwp");
        let cached_remote = ResolvedRemote {
            target: RemoteTarget {
                id: String::from("vscode:hwp"),
                name: String::from("HWP cPanel"),
                source: RemoteSource::VsCodeSftp,
                protocol: RemoteProtocol::Ftp,
                host: String::from("example.com"),
                port: 21,
                username: String::from("u"),
                remote_path: String::from("/"),
                local_path: Some(hwp_path.clone()),
                private_key_path: None,
                ignore_patterns: Vec::new(),
                has_saved_password: true,
                requires_password_prompt: false,
            },
            auth: RemoteAuth::default(),
        };
        let cached_report = SyncDiffReport {
            target_name: String::from("HWP cPanel"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/"),
            local_root: hwp_path.clone(),
            items: Vec::new(),
            remote_newer_count: 0,
            remote_new_count: 0,
            local_new_count: 0,
            local_newer_count: 0,
            unchanged_count: 42,
            remote_file_count: 42,
            upload_bytes: 0,
            pull_bytes: 0,
        };
        app.project_sync_cache
            .insert(hwp_path, (cached_remote, cached_report));

        let mut req_refresh = false;
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::SyncDiff { .. }));

        // Closing modal and moving back up to unsynced `Cremlyn` opens InspectProject on Enter
        app.overlay = Overlay::None;
        app.move_project_selection(-1);
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::InspectProject(_)));

        // Verify folder headers render cleanly
        app.overlay = Overlay::None;
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("◇ /tmp/personal"));
        assert!(rendered.contains("◇ /tmp/work"));
        Ok(())
    }

    #[test]
    fn ai_chat_cursor_multiline_wrapping_and_no_badges() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        app.right_tab = RightTab::AiChat;
        let mut req_refresh = false;

        for ch in "helo world".chars() {
            handle_key(&mut app, None, KeyCode::Char(ch), &mut req_refresh);
        }
        // Move cursor left 7 positions to sit on 'o' in "helo", insert 'l' -> "hello world"
        for _ in 0..7 {
            handle_key(&mut app, None, KeyCode::Left, &mut req_refresh);
        }
        handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
        assert_eq!(app.chat_input, "hello world");

        // Move right 1 and Delete -> removes 'o' -> "hell world", then re-insert 'o'
        handle_key(&mut app, None, KeyCode::Right, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Backspace, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Char('o'), &mut req_refresh);
        assert_eq!(app.chat_input, "hello world");

        // Multi-line wrapping for a long prompt expands cleanly beyond 1 line
        let long_msg = "this is a much longer chat message that should automatically wrap across multiple lines in the prompt box";
        let (wrapped, cur_row) = layout_chat_input(long_msg, long_msg.len(), 24);
        assert!(wrapped.len() >= 4);
        assert_eq!(cur_row, wrapped.len() - 1);

        // Verify chat bubbles render cleanly without `YOU` or `AI` badges
        app.chat_input = long_msg.to_string();
        app.chat_cursor = 10;
        app.chat_messages = vec![
            ChatEntry {
                role: ChatRole::User,
                text: String::from("check my system"),
            },
            ChatEntry {
                role: ChatRole::Assistant,
                text: String::from("Everything looks healthy."),
            },
        ];

        let mut bubble_lines = Vec::new();
        push_user_bubble(&mut bubble_lines, "check my system", 60);
        push_ai_message(&mut bubble_lines, "Everything looks healthy.", 60, false);
        let bubble_text: String = bubble_lines
            .iter()
            .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
            .collect();
        assert!(!bubble_text.contains("YOU"));
        assert!(!bubble_text.contains(" AI "));

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("check my system"));
        assert!(rendered.contains("Everything looks healthy."));
        assert!(!rendered.contains(" YOU "));

        // Verify `/model` opens the interactive ModelPicker modal and selects cleanly on Enter
        app.chat_input = String::from("/model");
        app.chat_cursor = app.chat_input.len();
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::ModelPicker { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let model_modal: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(model_modal.contains("SELECT AI MODEL"));
        assert!(model_modal.contains("gemini-3.5-flash-lite"));
        assert!(!model_modal.contains("NVIDIA NIM"));
        assert!(!model_modal.contains("OpenRouter"));
        assert!(!model_modal.contains("AIHubMix"));
        handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::None));

        // Verify `/effort` opens EffortPicker and switches effort level on Enter
        app.chat_input = String::from("/effort");
        app.chat_cursor = app.chat_input.len();
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::EffortPicker { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let effort_modal: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(effort_modal.contains("REASONING EFFORT"));
        handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert_eq!(app.chat_effort, AiEffort::Medium);

        // Verify live dynamic progress text renders instead of hardcoded copy
        app.chat_thinking = true;
        app.chat_progress_text = String::from("Scanning your workspace projects & git status...");
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let live_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(live_rendered.contains("Scanning your workspace projects"));
        assert!(!live_rendered.contains("Running diagnostics & analyzing"));

        // Verify `/new` starts a brand-new conversation session cleanly
        let old_session = app.chat_session_id.clone();
        app.chat_thinking = false;
        app.chat_input = String::from("/new");
        app.chat_cursor = app.chat_input.len();
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert_ne!(app.chat_session_id, old_session);
        assert_eq!(app.chat_messages.len(), 1);
        assert!(app.chat_messages[0].text.contains("new conversation"));
        Ok(())
    }

    #[test]
    fn git_sync_overlays_and_cached_reopen_render_cleanly() -> Result<(), Box<dyn std::error::Error>>
    {
        use cremlyn_core::GitSyncItem;

        let mut app = App::new(sample_status(), 1);
        app.workspace_roots = vec![PathBuf::from("/tmp/personal")];
        app.projects_loaded = true;
        let repo_path = PathBuf::from("/tmp/personal/Cremlyn");
        app.projects = vec![ProjectInfo {
            name: String::from("Cremlyn"),
            path: repo_path.clone(),
            stacks: vec![String::from("Rust")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 2,
            active_ports: Vec::new(),
            artifact_dirs: vec![String::from("target")],
        }];
        app.right_tab = RightTab::Projects;
        app.clamp_project_selection();

        let report = GitSyncReport {
            repo_name: String::from("Cremlyn"),
            local_root: repo_path.clone(),
            branch: String::from("main"),
            upstream: Some(String::from("origin/main")),
            remote_url: Some(String::from("https://github.com/example/cremlyn.git")),
            fetch_warning: None,
            ahead_commits: 1,
            behind_commits: 2,
            conflict_count: 1,
            remote_new_count: 1,
            remote_modified_count: 0,
            remote_deleted_count: 0,
            local_new_count: 1,
            local_modified_count: 1,
            local_deleted_count: 0,
            local_committed_count: 0,
            items: vec![
                GitSyncItem {
                    relative_path: String::from("src/shared.rs"),
                    kind: GitSyncItemKind::Conflict,
                    detail: String::from("unstaged mod + remote · pull first"),
                },
                GitSyncItem {
                    relative_path: String::from("docs/guide.md"),
                    kind: GitSyncItemKind::RemoteNew,
                    detail: String::from("incoming · pull"),
                },
                GitSyncItem {
                    relative_path: String::from("src/new_file.rs"),
                    kind: GitSyncItemKind::LocalNew,
                    detail: String::from("untracked"),
                },
                GitSyncItem {
                    relative_path: String::from("src/main.rs"),
                    kind: GitSyncItemKind::LocalModified,
                    detail: String::from("unstaged mod"),
                },
            ],
        };
        app.project_git_badges
            .insert(repo_path.clone(), ProjectGitBadge::from_report(&report));
        app.project_git_cache
            .insert(repo_path.clone(), report.clone());
        app.project_last_sync
            .insert(repo_path.clone(), LastProjectSync::Git);

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;

        // Badge in GIT column shows conflict count
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let table_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(table_rendered.contains("!1 conf"));

        // Pressing Enter reopens cached GitSyncDiff modal
        let mut req_refresh = false;
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let diff_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(diff_rendered.contains("GIT SYNC"));
        assert!(diff_rendered.contains("CONFLICT"));
        assert!(diff_rendered.contains("PULL FIRST"));
        assert!(diff_rendered.contains("src/shared.rs"));
        assert!(diff_rendered.contains("LOC NEW"));
        assert!(diff_rendered.contains("LOC MOD"));

        // Pressing `p` opens ConfirmGitPull, `Esc` returns to GitSyncDiff
        handle_key(&mut app, None, KeyCode::Char('p'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::ConfirmGitPull { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let pull_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(pull_rendered.contains("CONFIRM GIT PULL"));
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));

        // Verify Space toggles selection and `[c]` passes only selected dirty file to GitCommitInput
        // Row 2 is `src/new_file.rs` (`LocalNew`)
        handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Char(' '), &mut req_refresh);
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let sel_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(sel_rendered.contains("1 SELECTED"));
        assert!(sel_rendered.contains("[✓]"));

        handle_key(&mut app, None, KeyCode::Char('c'), &mut req_refresh);
        match &app.overlay {
            Overlay::GitCommitInput { selected_paths, .. } => {
                assert_eq!(selected_paths, &vec![String::from("src/new_file.rs")]);
            }
            other => return Err(format!("expected GitCommitInput, got {other:?}").into()),
        }
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);

        // Verify FileDiff overlay renders color-coded diff and Esc returns to GitSyncDiff
        let prev = app.overlay.clone();
        app.overlay = Overlay::FileDiff {
            title: String::from("src/shared.rs"),
            subtitle: String::from("git · origin/main"),
            lines: vec![
                String::from("--- a/src/shared.rs"),
                String::from("+++ b/src/shared.rs"),
                String::from("@@ -1 +1 @@"),
                String::from("-old line"),
                String::from("+new line"),
            ],
            scroll: 0,
            return_to: Box::new(prev),
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let fdiff_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(fdiff_rendered.contains("FILE DIFF"));
        assert!(fdiff_rendered.contains("+new line"));
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));

        handle_key(&mut app, None, KeyCode::Char('u'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::ConfirmGitPush { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let push_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(push_rendered.contains("CONFIRM GIT PUSH"));
        assert!(push_rendered.contains("pull with [p] first"));
        Ok(())
    }

    #[test]
    fn history_overlay_renders_vitals_sparklines_and_sync_activity_files()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        let st = sample_status();
        store.record_snapshot(&st, Some("event: high cpu (88%)"), 30)?;
        store.record_sync_activity(
            SyncActivityKind::RemotePull,
            "clloo_files",
            Path::new("/tmp/clloo_files"),
            "sftp://103.127.99.237/html/pro",
            "Pulled 2 file(s) (46.2 KiB)",
            &[
                String::from("backend/views/template/emailindex.php"),
                String::from("backend/config/main.php"),
            ],
            47_308,
        )?;

        let mut app = App::new(st, 1);
        app.right_tab = RightTab::Projects;
        let mut req_refresh = false;

        // Verify swapped GPU (2) and Projects (3) tab order + History (5) right beside AI Chat (4)
        handle_key(&mut app, Some(&store), KeyCode::Char('2'), &mut req_refresh);
        assert_eq!(app.right_tab, RightTab::Gpu);
        handle_key(&mut app, Some(&store), KeyCode::Char('3'), &mut req_refresh);
        assert_eq!(app.right_tab, RightTab::Projects);

        // Pressing `h` on Projects switches to `5 HISTORY` tab defaulting to Sync Log
        handle_key(&mut app, Some(&store), KeyCode::Char('h'), &mut req_refresh);
        assert_eq!(app.right_tab, RightTab::History);
        assert_eq!(app.history_tab, HistoryTab::SyncLog);
        assert!(app.tab_reveal_start.is_some());
        // Fast-forward past tab transition to inspect settled content
        app.tab_reveal_start = None;

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let sync_log_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(sync_log_rendered.contains("2 GPU"));
        assert!(sync_log_rendered.contains("3 PROJECTS"));
        assert!(sync_log_rendered.contains("5 HISTORY"));
        assert!(sync_log_rendered.contains("REM PULL"));
        assert!(sync_log_rendered.contains("clloo_files"));
        assert!(sync_log_rendered.contains("backend/views/template/emailindex.php"));
        assert!(sync_log_rendered.contains("feature hints & commands"));
        assert!(!sync_log_rendered.contains("inspect"));

        // Pressing `Right` switches to Vitals inside History tab, `w` cycles to 7d
        handle_key(&mut app, Some(&store), KeyCode::Right, &mut req_refresh);
        handle_key(&mut app, Some(&store), KeyCode::Char('w'), &mut req_refresh);
        assert_eq!(app.history_tab, HistoryTab::Vitals);
        assert_eq!(app.history_window, HistoryWindow::Days7);

        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let vitals_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(vitals_rendered.contains("7d"));
        assert!(vitals_rendered.contains("event: high cpu"));

        // Pressing `?` opens the commands & shortcuts overlay, `Esc` closes it
        handle_key(&mut app, Some(&store), KeyCode::Char('?'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::Help));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let help_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(help_rendered.contains("COMMANDS & SHORTCUTS"));
        assert!(help_rendered.contains("DEV PROJECTS (3)"));
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::None));
        Ok(())
    }

    #[test]
    fn splash_screen_animates_fades_and_adapts_to_compact_sizes() -> Result<()> {
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;

        terminal.draw(|frame| draw_splash(frame, 0.15, 0.0, 2, false, None))?;
        let early: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(early.contains("CREMLYN OBSERVATORY"));
        assert!(early.contains("Linux System & Dev Workspace Observatory"));
        assert!(early.contains("Sampling live CPU & process deltas"));
        assert!(early.contains('░') || early.contains('▒') || early.contains('▓'));

        terminal.draw(|frame| draw_splash(frame, 1.0, 0.0, 48, true, Some("fedora-dev")))?;
        let settled: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(settled.contains("100%"));
        assert!(settled.contains("fedora-dev"));
        assert!(settled.contains("Entering Cremlyn dashboard"));
        assert!(!settled.contains("[any key] skip"));
        assert!(!settled.contains("[q] quit"));

        // At fade = 1.0 every cell dims cleanly to the CANVAS background color.
        terminal.draw(|frame| draw_splash(frame, 1.0, 1.0, 60, true, Some("fedora-dev")))?;
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .all(|c| c.fg == palette().canvas || c.symbol() == " ")
        );

        let compact_backend = TestBackend::new(50, 16);
        let mut compact_term = Terminal::new(compact_backend)?;
        compact_term.draw(|frame| draw_splash(frame, 0.7, 0.0, 10, true, Some("fedora-dev")))?;
        let compact: String = compact_term
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(compact.contains("C R E M L Y N"));
        Ok(())
    }

    #[test]
    fn dashboard_pixel_entrance_reveals_cells_and_completes_cleanly() -> Result<()> {
        let mut app = App::new(sample_status(), 1);
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;

        // Mid-reveal frame draws pixelated transition glyphs across the dither frontier.
        terminal.draw(|frame| {
            draw_dashboard(frame, &mut app);
            let area = frame.area();
            apply_pixel_reveal(frame.buffer_mut(), area, 0.35);
        })?;
        let mid_symbols: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            mid_symbols.contains('░') || mid_symbols.contains('▒') || mid_symbols.contains('▓')
        );

        // Switching tabs schedules the tab-pane pixel transition while leaving left panes intact.
        app.switch_right_tab(RightTab::Gpu, None);
        assert!(app.tab_reveal_start.is_some());
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let tab_mid: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(tab_mid.contains("CREMLYN"));
        assert!(tab_mid.contains('░') || tab_mid.contains('▒') || tab_mid.contains('▓'));

        // Settled frame (progress >= 1.0) shows the full dashboard cleanly.
        app.tab_reveal_start = None;
        terminal.draw(|frame| {
            draw_dashboard(frame, &mut app);
            let area = frame.area();
            apply_pixel_reveal(frame.buffer_mut(), area, 1.0);
        })?;
        let settled: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(settled.contains("CREMLYN"));
        assert!(settled.contains("1 PROCESSES"));
        Ok(())
    }

    #[test]
    fn command_palette_dev_ops_alerts_maintenance_and_history_bridge_work() -> Result<()> {
        let mut st = sample_status();
        st.cpu_usage_percent = 93.0;
        st.failed_user_units = vec![String::from("waybar.service")];
        st.containers = vec![cremlyn_core::ContainerInfo {
            name: String::from("fedora-dev"),
            status: String::from("Up 2 hours"),
            image: String::from("fedora-toolbox:44"),
            is_toolbox: true,
        }];

        let store = HistoryStore::open_in_memory()?;
        store.record_sync_activity_at(
            SyncActivityKind::RemotePull,
            "clloo_files",
            Path::new("/home/cee/Documents/clloo_files"),
            "sftp://103.127.99.237/html/pro",
            "Pulled 1 file (4.2 KiB)",
            &[String::from("backend/views/emailindex.php")],
            4_300,
            1_796_300_100,
        )?;
        store.record_sync_activity_at(
            SyncActivityKind::GitCommit,
            "Cremlyn",
            Path::new("/home/cee/Personal.Projects/Cremlyn"),
            "main",
            "update dashboard",
            &[String::from("crates/cremlyn-cli/src/tui.rs")],
            0,
            1_796_300_200,
        )?;

        let mut app = App::new(st, 1);
        let mut req_refresh = false;
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;

        // 1. Alert pill shows breached CPU% in top bar, and `[!]` opens Threshold Alerts with top offender.
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let top_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(top_rendered.contains("CPU 93%"));

        // 2. `:` opens Command Palette; typing `alerts` + Enter opens AlertsConfig.
        handle_key(&mut app, Some(&store), KeyCode::Char(':'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::CommandPalette { .. }));
        for ch in "alerts".chars() {
            handle_key(&mut app, Some(&store), KeyCode::Char(ch), &mut req_refresh);
        }
        handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::AlertsConfig { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let alerts_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(alerts_buf.contains("THRESHOLD ALERTS"));
        assert!(alerts_buf.contains("Desktop Notifications"));
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

        // 3. `o` opens Dev Services (failed unit, podman/toolbox container, listening port) + confirms kill.
        handle_key(&mut app, Some(&store), KeyCode::Char('o'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::DevOps { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let ops_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(ops_buf.contains("DEV SERVICES"));
        assert!(ops_buf.contains("waybar.service"));
        assert!(ops_buf.contains("fedora-dev"));
        handle_key(&mut app, Some(&store), KeyCode::Char('x'), &mut req_refresh);
        assert!(matches!(
            app.overlay,
            Overlay::DevOps {
                pending_confirm: Some(DevOpsAction::ResetFailedUnit(_)),
                ..
            }
        ));
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

        // 4. `M` opens Workstation Maintenance preview & `BloatCleaner` renders selective entries.
        handle_key(&mut app, Some(&store), KeyCode::Char('M'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::Maintenance { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let maint_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(maint_buf.contains("WORKSTATION MAINTENANCE"));
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

        let bloat_path = PathBuf::from("/tmp/demo/target");
        app.overlay = Overlay::BloatCleaner {
            scope_label: String::from("demo"),
            root: PathBuf::from("/tmp/demo"),
            scan: Some(BloatScan {
                root: PathBuf::from("/tmp/demo"),
                min_bytes: 0,
                entries: vec![cremlyn_core::BloatEntry {
                    path: bloat_path.clone(),
                    project: String::from("demo"),
                    kind: cremlyn_core::BloatKind::RustTarget,
                    size_bytes: 64 * 1024 * 1024,
                    file_count: 120,
                }],
                total_bytes: 64 * 1024 * 1024,
            }),
            selected: [bloat_path].into_iter().collect(),
            state: TableState::default(),
            pending_confirm: false,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let bloat_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(bloat_buf.contains("BLOAT CLEANER"));
        assert!(bloat_buf.contains("Rust target"));
        handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

        // 5. History `/` filtering narrows Sync Log by file path, and `Enter` hands event off to AI Chat.
        handle_key(&mut app, Some(&store), KeyCode::Char('5'), &mut req_refresh);
        app.tab_reveal_start = None;
        app.history_tab = HistoryTab::SyncLog;
        handle_key(&mut app, Some(&store), KeyCode::Char('/'), &mut req_refresh);
        for ch in "emailindex".chars() {
            handle_key(&mut app, Some(&store), KeyCode::Char(ch), &mut req_refresh);
        }
        handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
        assert_eq!(app.filtered_history_activities().len(), 1);
        assert_eq!(
            app.filtered_history_activities()[0].project_name,
            "clloo_files"
        );

        handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
        assert_eq!(app.right_tab, RightTab::AiChat);
        assert!(
            app.chat_messages
                .iter()
                .any(|m| m.text.contains("clloo_files") || m.text.contains("API key"))
        );
        Ok(())
    }

    #[test]
    fn bottleneck_radar_project_process_grouping_and_flight_recorder_work() -> Result<()> {
        let mut st = sample_status();
        st.top_memory_processes = vec![
            ProcessInfo {
                pid: 301,
                name: String::from("cargo"),
                memory_bytes: 256 * 1024 * 1024,
                cpu_usage_percent: 90.0,
                io_bytes_per_sec: 140 * 1024 * 1024,
                cwd: Some(String::from("/home/cee/Personal.Projects/Cremlyn")),
                is_d_state: false,
            },
            ProcessInfo {
                pid: 302,
                name: String::from("rustc"),
                memory_bytes: 512 * 1024 * 1024,
                cpu_usage_percent: 160.0,
                io_bytes_per_sec: 12 * 1024 * 1024,
                cwd: Some(String::from(
                    "/home/cee/Personal.Projects/Cremlyn/crates/cremlyn-cli",
                )),
                is_d_state: false,
            },
            ProcessInfo {
                pid: 401,
                name: String::from("firefox"),
                memory_bytes: 900 * 1024 * 1024,
                cpu_usage_percent: 5.0,
                io_bytes_per_sec: 0,
                cwd: Some(String::from("/home/cee")),
                is_d_state: false,
            },
        ];

        let mut app = App::new(st.clone(), 1);
        app.projects = vec![ProjectInfo {
            name: String::from("Cremlyn"),
            path: PathBuf::from("/home/cee/Personal.Projects/Cremlyn"),
            stacks: vec![String::from("Rust")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 1,
            active_ports: vec![],
            artifact_dirs: vec![String::from("target")],
        }];

        // Toggle project grouping `[t]` & Disk I/O sorting `[i]`
        let mut req_refresh = false;
        handle_key(&mut app, None, KeyCode::Char('t'), &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Char('i'), &mut req_refresh);
        assert!(app.group_processes);
        assert_eq!(app.sort_mode, SortMode::Io);

        let groups = app.grouped_processes();
        assert_eq!(groups[0].label, "Cremlyn");
        assert_eq!(groups[0].count, 2);
        assert!(groups[0].is_project);
        assert_eq!(groups[0].io_bytes_per_sec, 152 * 1024 * 1024);

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let grouped_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(grouped_buf.contains("sort: IO"));
        assert!(grouped_buf.contains("grouped [t]"));
        assert!(grouped_buf.contains("RADAR:"));
        assert!(grouped_buf.contains("Cremlyn"));

        // Inject an I/O stall tick -> captures Peak Flight Hitch, even after host calms down later!
        let mut spike = st.clone();
        spike.io_pressure = Some(MemoryPressure {
            some_avg10: 38.0,
            some_avg60: 15.0,
            full_avg10: 6.0,
        });
        spike.top_memory_processes = app.status.top_memory_processes.clone();
        app.update(spike);
        assert!(app.peak_flight.is_some());

        // Host recovers afterwards, yet Flight Recorder `[F]` preserves the captured peak hitch!
        app.update(st);
        handle_key(&mut app, None, KeyCode::Char('F'), &mut req_refresh);
        assert!(matches!(
            app.overlay,
            Overlay::FlightRecorder {
                show_peak: true,
                ..
            }
        ));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let flight_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(flight_buf.contains("FLIGHT RECORDER"));
        assert!(flight_buf.contains("PEAK HITCH"));
        assert!(flight_buf.contains("DISK I/O STALL"));
        assert!(flight_buf.contains("Cremlyn"));

        // `Enter` in Flight Recorder hands the captured hitch frame straight to AI Chat!
        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert_eq!(app.right_tab, RightTab::AiChat);
        assert!(!app.chat_messages.is_empty());
        Ok(())
    }

    #[test]
    fn visual_smoothing_heatmap_dual_spark_overlay_unfold_and_reactive_glow() -> Result<()> {
        let mut st = sample_status();
        st.cpu_usage_percent = 18.0;
        st.per_core_usage = vec![15.0, 20.0, 12.0, 18.0];
        st.net_traffic = Some(NetTrafficRate {
            interface: String::from("enp0s3"),
            rx_bytes_per_sec: 120_000,
            tx_bytes_per_sec: 48_000,
            total_rx_bytes: 5_000_000,
            total_tx_bytes: 2_000_000,
        });

        let mut app = App::new(st.clone(), 1);
        app.workspace_roots.clear();
        app.projects_loaded = true;

        // 1. Metric jump triggers eased interpolation + peak-hold trail when core drops back down.
        let mut jump = st.clone();
        jump.cpu_usage_percent = 94.0;
        jump.per_core_usage = vec![92.0, 25.0, 15.0, 20.0];
        jump.failed_user_units = vec![String::from("broken.service")];
        app.update(jump);
        app.step_visuals();
        assert!(app.disp_cpu > 25.0 && app.disp_cpu < 94.0);
        assert!(app.disp_cores[0] > 20.0 && app.disp_cores[0] < 92.0);
        assert_eq!(app.net_history.back().copied(), Some(120_000));
        assert_eq!(app.net_tx_history.back().copied(), Some(48_000));

        // Let disp_cores[0] climb near peak, then drop target -> core_peaks[0] leaves peak-hold marker.
        for _ in 0..8 {
            app.step_visuals();
        }
        let peak_before_drop = app.core_peaks[0];
        let mut cooldown = st.clone();
        cooldown.cpu_usage_percent = 24.0;
        cooldown.per_core_usage = vec![18.0, 20.0, 12.0, 18.0];
        app.update(cooldown);
        for _ in 0..6 {
            app.step_visuals();
        }
        assert!(app.core_peaks[0] > app.disp_cores[0] + 4.0);
        assert!(peak_before_drop >= app.core_peaks[0]);
        let peak_spans = core_bar_spans(app.disp_cores[0], app.core_peaks[0], 12);
        assert!(peak_spans.iter().any(|s| s.content == "│"));

        // 2. Reactive border accent pulses away from default calm BORDER under failure/load.
        let reactive_line: String = peak_spans.iter().map(|s| s.content.as_ref()).collect();
        assert!(reactive_line.contains('│'));
        let mut anomaly = st.clone();
        anomaly.cpu_usage_percent = 95.0;
        anomaly.failed_user_units = vec![String::from("broken.service")];
        anomaly.per_core_usage = (0..16).map(|i| ((i * 6 + 10) % 98) as f32).collect();
        let mut hi_app = App::new(anomaly, 1);
        hi_app.workspace_roots.clear();
        hi_app.projects_loaded = true;
        hi_app.ui_phase = 2;

        // 3. 16-core workstation renders full 16 cores in compact heatmap + dual RX/TX sparklines.
        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        let buf_str: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(buf_str.contains("C15"));
        assert!(buf_str.contains("TRAFFIC"));
        // Calm outer top-right clock text still present alongside reactive CORAL/AMBER borders.
        let has_reactive_border = terminal.backend().buffer().content().iter().any(|c| {
            matches!(c.fg, Color::Rgb(r, _, _) if r > 80)
                && (c.symbol() == "╭" || c.symbol() == "─")
        });
        assert!(has_reactive_border);

        // 4. Overlay pixel-unfold animates modal region cleanly while keeping outer canvas/dashboard intact.
        let bg = terminal.backend().buffer().clone();
        hi_app.overlay = Overlay::Help;
        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, &mut hi_app);
            apply_overlay_pixel_reveal(frame.buffer_mut(), &bg, area, 0.35);
        })?;
        let mid_overlay: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            mid_overlay.contains('◈')
                || mid_overlay.contains('▓')
                || mid_overlay.contains('▒')
                || mid_overlay.contains('░')
        );
        assert!(mid_overlay.contains("CREMLYN"));

        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, &mut hi_app);
            apply_overlay_pixel_reveal(frame.buffer_mut(), &bg, area, 1.0);
        })?;
        let final_overlay: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(final_overlay.contains("COMMANDS & SHORTCUTS"));

        // 5. Closing an overlay captures modal cells and dissolves inward cleanly.
        hi_app.animations_enabled = true;
        hi_app.refresh_animations();
        hi_app.overlay_reveal_start = None;
        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        assert!(!hi_app.last_overlay_cells.is_empty());

        hi_app.overlay = Overlay::None;
        hi_app.refresh_animations();
        assert!(hi_app.overlay_close_progress().is_some());
        let captured = hi_app.last_overlay_cells.clone();
        hi_app.overlay_close_start = None;

        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, &mut hi_app);
            apply_overlay_pixel_dissolve(frame.buffer_mut(), &captured, area, 0.45);
        })?;
        let mid_close: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(
            mid_close.contains('◈')
                || mid_close.contains('▓')
                || mid_close.contains('▒')
                || mid_close.contains('░')
        );
        assert!(mid_close.contains("CREMLYN"));

        terminal.draw(|frame| {
            let area = frame.area();
            draw_dashboard(frame, &mut hi_app);
            apply_overlay_pixel_dissolve(frame.buffer_mut(), &captured, area, 1.0);
        })?;
        let done_close: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(!done_close.contains("COMMANDS & SHORTCUTS"));
        assert!(done_close.contains("C15"));

        // 6. Pressing Esc on main dashboard opens the Horizontal Row Pause Menu -> Settings / Help / Quit.
        let mut req_refresh = false;
        assert!(matches!(hi_app.overlay, Overlay::None));
        assert!(!handle_key(
            &mut hi_app,
            None,
            KeyCode::Esc,
            &mut req_refresh
        ));
        assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));

        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        let menu_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(menu_buf.contains("▄▀▀"));
        assert!(menu_buf.contains("█▄█"));
        assert!(menu_buf.contains("▄▀▄"));
        assert!(!menu_buf.contains("preferences · refresh"));
        assert!(menu_buf.contains("Esc resume"));

        // Vertical Down moves to HELP & SHORTCUTS, Up back to Settings.
        handle_key(&mut hi_app, None, KeyCode::Down, &mut req_refresh);
        assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 1 }));
        handle_key(&mut hi_app, None, KeyCode::Up, &mut req_refresh);
        assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));
        handle_key(&mut hi_app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(
            hi_app.overlay,
            Overlay::Settings {
                tab: SettingsTab::General,
                selected_row: 0,
                ..
            }
        ));
        let prev_speed = hi_app.speed_idx;
        handle_key(&mut hi_app, None, KeyCode::Right, &mut req_refresh);
        assert_ne!(hi_app.speed_idx, prev_speed);
        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        let settings_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(settings_buf.contains("SECTIONS"));
        assert!(settings_buf.contains("GENERAL PREFERENCES"));
        assert!(settings_buf.contains("1 GENERAL"));
        assert!(settings_buf.contains("2 APPEARANCE"));

        // Switch to Appearance tab, preview Wine & Sand live, and verify Esc reverts cleanly.
        handle_key(&mut hi_app, None, KeyCode::Tab, &mut req_refresh);
        assert!(matches!(
            hi_app.overlay,
            Overlay::Settings {
                tab: SettingsTab::Appearance,
                ..
            }
        ));
        handle_key(&mut hi_app, None, KeyCode::Down, &mut req_refresh);
        assert_eq!(active_theme(), ThemeId::WineSand);
        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        let appearance_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(appearance_buf.contains("COLOR THEMES (14)"));
        assert!(appearance_buf.contains("WINE & SAND"));
        assert!(appearance_buf.contains("#7F011F"));
        assert!(appearance_buf.contains("#F5EBD0"));
        assert!(appearance_buf.contains("PREVIEW"));
        assert!(
            terminal
                .backend()
                .buffer()
                .content()
                .iter()
                .any(|c| c.bg == ThemeId::WineSand.palette().canvas)
        );
        assert!(ThemeId::from_slug("espresso-mango") == ThemeId::EspressoMango);
        assert!(ThemeId::from_slug("rainbow") == ThemeId::PrismRainbow);

        // Animated Prism Rainbow spans full R/G/B spectrum hues across borders & gauges (not monochrome purple).
        set_active_theme(ThemeId::PrismRainbow);
        hi_app.overlay = Overlay::None;
        hi_app.ui_phase = 5;
        terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
        let mut has_red = false;
        let mut has_green = false;
        let mut has_blue = false;
        for c in terminal.backend().buffer().content() {
            if c.symbol() == "─"
                && let Color::Rgb(r, g, b) = c.fg
            {
                if r > 200 && g < 150 {
                    has_red = true;
                }
                if g > 200 && b < 160 {
                    has_green = true;
                }
                if b > 200 && r < 150 {
                    has_blue = true;
                }
            }
        }
        assert!(has_red && has_green && has_blue);
        set_active_theme(ThemeId::CremlynForest);

        handle_key(&mut hi_app, None, KeyCode::Esc, &mut req_refresh);
        assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));
        assert_eq!(active_theme(), ThemeId::CremlynForest);

        // Pressing Up wraps cleanly to QUIT and Enter signals exit.
        handle_key(&mut hi_app, None, KeyCode::Up, &mut req_refresh);
        assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 2 }));
        assert!(handle_key(
            &mut hi_app,
            None,
            KeyCode::Enter,
            &mut req_refresh
        ));

        Ok(())
    }

    #[test]
    fn projects_localhost_runner_handles_laravel_yii2_and_one_tap_lifecycle() -> Result<()> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("cremlyn-localhost-tui-{nanos}"));
        let laravel_dir = root.join("app-laravel");
        let yii2_dir = root.join("yii2-portal");
        std::fs::create_dir_all(yii2_dir.join("frontend/web"))?;
        std::fs::create_dir_all(yii2_dir.join("backend/web"))?;
        std::fs::create_dir_all(&laravel_dir)?;
        std::fs::write(laravel_dir.join("artisan"), "#!/usr/bin/env php\n")?;
        std::fs::write(
            laravel_dir.join("composer.json"),
            r#"{"require":{"laravel/framework":"^11.0"}}"#,
        )?;
        std::fs::write(yii2_dir.join("yii"), "#!/usr/bin/env php\n")?;
        std::fs::write(
            yii2_dir.join("composer.json"),
            r#"{"require":{"yiisoft/yii2":"^2.0"}}"#,
        )?;

        let mut app = App::new(sample_status(), 2);
        app.right_tab = RightTab::Projects;
        app.workspace_roots = vec![root.clone()];
        app.projects_loaded = true;
        app.projects = vec![
            ProjectInfo {
                name: String::from("app-laravel"),
                path: laravel_dir.clone(),
                stacks: vec![String::from("Laravel"), String::from("PHP")],
                git_branch: Some(String::from("main")),
                git_dirty_count: 0,
                active_ports: Vec::new(),
                artifact_dirs: Vec::new(),
            },
            ProjectInfo {
                name: String::from("yii2-portal"),
                path: yii2_dir.clone(),
                stacks: vec![String::from("Yii"), String::from("PHP")],
                git_branch: Some(String::from("main")),
                git_dirty_count: 0,
                active_ports: Vec::new(),
                artifact_dirs: Vec::new(),
            },
        ];
        app.clamp_project_selection();

        let backend = ratatui::backend::TestBackend::new(130, 36);
        let mut terminal = ratatui::Terminal::new(backend)?;
        let mut req_refresh = false;

        // Open Localhost overlay for Laravel project via `l`
        handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::Localhost { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered_laravel: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered_laravel.contains("LOCALHOST · app-laravel"));
        assert!(rendered_laravel.contains("Laravel Artisan Serve"));
        assert!(rendered_laravel.contains("php artisan serve"));

        // Enter custom command editor via `e`, verify box renders, then cancel with Esc.
        handle_key(&mut app, None, KeyCode::Char('e'), &mut req_refresh);
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered_edit: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered_edit.contains("CUSTOM COMMAND"));
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::None));

        // Move to Yii2 project and verify frontend/backend presets render cleanly.
        handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
        handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered_yii: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered_yii.contains("Yii2 Advanced Frontend"));
        assert!(rendered_yii.contains("Yii2 Advanced Backend"));
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);

        // Bind a safe long-running test command in-memory to exercise one-tap `L` start & stop.
        app.localhost_profiles.insert(
            yii2_dir.clone(),
            SavedLocalhostProfile {
                label: String::from("Test Sleeper"),
                program: String::from("sleep"),
                args: vec![String::from("30")],
                port: Some(8088),
                working_dir: None,
            },
        );
        handle_key(&mut app, None, KeyCode::Char('L'), &mut req_refresh);
        assert!(app.dev_servers.contains_key(&yii2_dir));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered_live: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered_live.contains(":8088"));

        // Pressing `L` again stops the server and cleans up.
        handle_key(&mut app, None, KeyCode::Char('L'), &mut req_refresh);
        assert!(!app.dev_servers.contains_key(&yii2_dir));
        app.stop_all_dev_servers();
        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn projects_tab_separates_database_config_panel_and_editor_modal() -> Result<()> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = std::env::temp_dir().join(format!("cremlyn-db-tui-{nanos}"));
        let proj_dir = root.join("api-app");
        std::fs::create_dir_all(&proj_dir)?;
        std::fs::write(
            proj_dir.join(".env"),
            "DB_CONNECTION=pgsql\nDB_HOST=127.0.0.1\nDB_PORT=5432\nDB_DATABASE=clloo_db\nDB_USERNAME=postgres\nDB_PASSWORD=hiddenpw\n",
        )?;

        let mut app = App::new(sample_status(), 2);
        app.right_tab = RightTab::Projects;
        app.workspace_roots = vec![root.clone()];
        app.projects_loaded = true;
        app.projects = vec![ProjectInfo {
            name: String::from("api-app"),
            path: proj_dir.clone(),
            stacks: vec![String::from("Laravel"), String::from("PHP")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 0,
            active_ports: Vec::new(),
            artifact_dirs: Vec::new(),
        }];
        if let Some(detected) = detect_project_db_config(&proj_dir) {
            app.project_dbs.insert(proj_dir.clone(), detected);
        }
        app.clamp_project_selection();

        let backend = ratatui::backend::TestBackend::new(130, 36);
        let mut terminal = ratatui::Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("DEV PROJECTS"));
        assert!(rendered.contains("DATABASE CONFIGURATION"));
        assert!(rendered.contains("PostgreSQL"));
        assert!(rendered.contains("clloo_db"));
        assert!(rendered.contains("set (masked)"));
        assert!(!rendered.contains("hiddenpw"));

        let mut req_refresh = false;
        handle_key(&mut app, None, KeyCode::Char('d'), &mut req_refresh);
        assert!(matches!(app.overlay, Overlay::DatabaseConfig { .. }));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let modal_rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(modal_rendered.contains("DATABASE CONFIG · api-app"));
        assert!(modal_rendered.contains("ENGINE"));
        assert!(modal_rendered.contains("HOST"));

        // Cycling engine on row 0 switches PostgreSQL -> MySQL and updates port 5432 -> 3306.
        handle_key(&mut app, None, KeyCode::Right, &mut req_refresh);
        if let Overlay::DatabaseConfig { ref config, .. } = app.overlay {
            assert_eq!(config.engine, "MySQL");
            assert_eq!(config.port, Some(3306));
        } else {
            return Err(anyhow::anyhow!("expected DatabaseConfig overlay"));
        }

        // Pressing `w` opens confirmation prompt rather than writing `.env` immediately.
        handle_key(&mut app, None, KeyCode::Char('w'), &mut req_refresh);
        assert!(matches!(
            app.overlay,
            Overlay::DatabaseConfig {
                pending_env_confirm: true,
                ..
            }
        ));

        let _ = std::fs::remove_dir_all(&root);
        Ok(())
    }

    #[test]
    fn settings_ai_keys_overlay_and_clean_model_picker_work() -> Result<()> {
        let mut app = App::new(sample_status(), 2);
        app.right_tab = RightTab::AiChat;
        let backend = ratatui::backend::TestBackend::new(120, 34);
        let mut terminal = ratatui::Terminal::new(backend)?;
        let mut req_refresh = false;

        // 1. `/model` picker stays clean (only 4 Gemini presets; no unconfigured OpenAI/Claude/DeepSeek dummy list)
        app.open_model_picker();
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let picker_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(picker_buf.contains("gemini-3.5-flash-lite"));
        assert!(!picker_buf.contains("claude-sonnet-4-20250514"));
        assert!(!picker_buf.contains("deepseek-reasoner"));

        // 2. Settings General has `Set Up AI API Keys` row (`row 5`) opening `Overlay::AiKeys`
        app.overlay = Overlay::Settings {
            tab: SettingsTab::General,
            selected_row: 5,
            theme_idx: 0,
        };
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let settings_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(settings_buf.contains("Set Up AI API Keys"));

        handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
        assert!(matches!(
            app.overlay,
            Overlay::AiKeys {
                return_to_settings: true,
                ..
            }
        ));
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let keys_buf: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(keys_buf.contains("AI API KEYS SETUP"));
        assert!(keys_buf.contains("Google Gemini"));
        assert!(keys_buf.contains("OpenAI ChatGPT"));
        assert!(keys_buf.contains("Anthropic Claude"));
        assert!(keys_buf.contains("DeepSeek"));

        // Pressing Esc closes AiKeys back to Settings General
        handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
        assert!(matches!(
            app.overlay,
            Overlay::Settings {
                tab: SettingsTab::General,
                selected_row: 5,
                ..
            }
        ));
        Ok(())
    }

    #[test]
    fn sync_diff_filter_cycles_and_matches_item_kinds() {
        assert_eq!(SyncDiffFilter::All.next(), SyncDiffFilter::PullFirst);
        assert_eq!(SyncDiffFilter::PullFirst.next(), SyncDiffFilter::ServerOnly);
        assert_eq!(SyncDiffFilter::ServerOnly.next(), SyncDiffFilter::ToUpload);
        assert_eq!(SyncDiffFilter::ToUpload.next(), SyncDiffFilter::All);

        assert_eq!(SyncDiffFilter::All.label(), "ALL");
        assert_eq!(SyncDiffFilter::PullFirst.label(), "PULL FIRST");
        assert_eq!(SyncDiffFilter::ServerOnly.label(), "SRV ONLY");
        assert_eq!(SyncDiffFilter::ToUpload.label(), "TO UPLOAD");

        assert!(SyncDiffFilter::All.matches(SyncItemKind::RemoteNewer));
        assert!(SyncDiffFilter::All.matches(SyncItemKind::RemoteNew));
        assert!(SyncDiffFilter::All.matches(SyncItemKind::LocalNew));
        assert!(SyncDiffFilter::All.matches(SyncItemKind::LocalNewer));

        // Conflicts only: a newer remote copy is the only thing that must be pulled first.
        assert!(SyncDiffFilter::PullFirst.matches(SyncItemKind::RemoteNewer));
        assert!(!SyncDiffFilter::PullFirst.matches(SyncItemKind::RemoteNew));
        assert!(!SyncDiffFilter::PullFirst.matches(SyncItemKind::LocalNew));

        // Legacy server-only files, so they no longer block an upload.
        assert!(SyncDiffFilter::ServerOnly.matches(SyncItemKind::RemoteNew));
        assert!(!SyncDiffFilter::ServerOnly.matches(SyncItemKind::RemoteNewer));

        assert!(SyncDiffFilter::ToUpload.matches(SyncItemKind::LocalNew));
        assert!(SyncDiffFilter::ToUpload.matches(SyncItemKind::LocalNewer));
        assert!(!SyncDiffFilter::ToUpload.matches(SyncItemKind::RemoteNew));
    }

    #[test]
    fn sync_diff_filter_indices_follow_the_active_filter() {
        let report = SyncDiffReport {
            target_name: String::from("mpsi"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: PathBuf::from("/tmp/demo"),
            items: vec![
                test_sync_item("srv-mod.php", SyncItemKind::RemoteNewer),
                test_sync_item("srv-new.php", SyncItemKind::RemoteNew),
                test_sync_item("loc-new.php", SyncItemKind::LocalNew),
                test_sync_item("loc-mod.php", SyncItemKind::LocalNewer),
            ],
            remote_newer_count: 1,
            remote_new_count: 1,
            local_new_count: 1,
            local_newer_count: 1,
            unchanged_count: 4,
            remote_file_count: 958,
            upload_bytes: 2_048,
            pull_bytes: 4_096,
        };

        assert_eq!(
            filtered_sync_indices(&report, SyncDiffFilter::All),
            vec![0, 1, 2, 3]
        );
        assert_eq!(
            filtered_sync_indices(&report, SyncDiffFilter::PullFirst),
            vec![0]
        );
        assert_eq!(
            filtered_sync_indices(&report, SyncDiffFilter::ServerOnly),
            vec![1]
        );
        assert_eq!(
            filtered_sync_indices(&report, SyncDiffFilter::ToUpload),
            vec![2, 3]
        );
    }

    fn test_sync_item(path: &str, kind: SyncItemKind) -> SyncItem {
        SyncItem {
            relative_path: String::from(path),
            kind,
            local_size: Some(1_024),
            remote_size: Some(2_048),
            local_mtime: None,
            remote_mtime: None,
        }
    }

    #[test]
    fn scoped_sync_report_honours_filter_and_selection() {
        let report = SyncDiffReport {
            target_name: String::from("mpsi"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: PathBuf::from("/tmp/demo"),
            items: vec![
                test_sync_item("srv-mod.php", SyncItemKind::RemoteNewer),
                test_sync_item("legacy1.jpg", SyncItemKind::RemoteNew),
                test_sync_item("legacy2.jpg", SyncItemKind::RemoteNew),
                test_sync_item("loc-mod.php", SyncItemKind::LocalNewer),
            ],
            remote_newer_count: 1,
            remote_new_count: 2,
            local_new_count: 0,
            local_newer_count: 1,
            unchanged_count: 950,
            remote_file_count: 958,
            upload_bytes: 1_024,
            pull_bytes: 3_072,
        };

        // Unfiltered + no selection: everything pending stays in scope (legacy behaviour).
        let all = filtered_sync_indices(&report, SyncDiffFilter::All);
        let scoped = scoped_sync_report(&report, &all, &HashSet::new());
        assert_eq!(scoped.pending_pull_count(), 3);
        assert_eq!(scoped.pending_upload_count(), 1);

        // `PULL FIRST` alone must scope a pull to the one genuine conflict, not the 2 legacy files.
        let pull_first = filtered_sync_indices(&report, SyncDiffFilter::PullFirst);
        let scoped = scoped_sync_report(&report, &pull_first, &HashSet::new());
        assert_eq!(scoped.pending_pull_count(), 1);
        assert_eq!(scoped.items.len(), 1);
        assert_eq!(scoped.items[0].relative_path, "srv-mod.php");
        assert_eq!(scoped.pending_upload_count(), 0);

        // `SRV ONLY` scopes a pull to legacy server files only, leaving uploads untouched.
        let srv_only = filtered_sync_indices(&report, SyncDiffFilter::ServerOnly);
        let scoped = scoped_sync_report(&report, &srv_only, &HashSet::new());
        assert_eq!(scoped.pending_pull_count(), 2);
        assert_eq!(scoped.pending_upload_count(), 0);

        // An explicit selection can never escape the active filter.
        let mut selected = HashSet::new();
        selected.insert(String::from("loc-mod.php"));
        let pull_first = filtered_sync_indices(&report, SyncDiffFilter::PullFirst);
        let scoped = scoped_sync_report(&report, &pull_first, &selected);
        assert!(scoped.items.is_empty());

        // Under `TO UPLOAD`, the selected local file is the one in scope.
        let to_upload = filtered_sync_indices(&report, SyncDiffFilter::ToUpload);
        let scoped = scoped_sync_report(&report, &to_upload, &selected);
        assert_eq!(scoped.pending_upload_count(), 1);
        assert_eq!(scoped.items[0].relative_path, "loc-mod.php");
    }

    #[test]
    fn sync_diff_overlay_renders_only_filtered_rows() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        let project_path = PathBuf::from("/tmp/demo");
        let report = SyncDiffReport {
            target_name: String::from("mpsi"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: project_path.clone(),
            items: vec![
                test_sync_item("colleague.php", SyncItemKind::RemoteNewer),
                test_sync_item("legacy-power-tool.jpg", SyncItemKind::RemoteNew),
            ],
            remote_newer_count: 1,
            remote_new_count: 1,
            local_new_count: 0,
            local_newer_count: 0,
            unchanged_count: 956,
            remote_file_count: 958,
            upload_bytes: 0,
            pull_bytes: 2_048,
        };
        let remote = ResolvedRemote {
            target: RemoteTarget {
                id: String::from("vscode:mpsi"),
                name: String::from("mpsi"),
                source: RemoteSource::VsCodeSftp,
                protocol: RemoteProtocol::Ftp,
                host: String::from("example.com"),
                port: 21,
                username: String::from("u1"),
                remote_path: String::from("/html"),
                local_path: Some(project_path.clone()),
                private_key_path: None,
                ignore_patterns: Vec::new(),
                has_saved_password: true,
                requires_password_prompt: false,
            },
            auth: RemoteAuth::default(),
        };
        app.project_sync_cache
            .insert(project_path.clone(), (remote.clone(), report.clone()));

        let mut state = TableState::default();
        state.select(Some(0));
        app.overlay = Overlay::SyncDiff {
            project_path: project_path.clone(),
            remote,
            report: report.clone(),
            selected: HashSet::new(),
            filter: SyncDiffFilter::PullFirst,
            state,
        };

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        // The chip advertises the active filter and the conflict row is visible...
        assert!(rendered.contains("PULL FIRST"));
        assert!(rendered.contains("colleague.php"));
        // ...while the 958 legacy server-only files stay out of the way.
        assert!(!rendered.contains("legacy-power-tool.jpg"));
        // ...and the FILTER line explains what is being hidden instead of silently dropping rows.
        assert!(rendered.contains("FILTER"));
        assert!(rendered.contains("showing 1/2"), "{rendered}");
        assert!(rendered.contains("1 hidden"), "{rendered}");
        Ok(())
    }

    #[test]
    fn default_sync_filter_keeps_legacy_server_only_rows_out_of_the_way() {
        // Reproduces the mpsi project: 344 legacy server-only files (JSON/cPanel assets, uploads)
        // alongside 70 real local changes and no server conflict. The overlay must open on
        // TO UPLOAD, not on a wall of SRV NEW rows the user cannot act on.
        let mut report = SyncDiffReport {
            target_name: String::from("mpsi"),
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: PathBuf::from("/tmp/demo"),
            items: Vec::new(),
            remote_newer_count: 0,
            remote_new_count: 344,
            local_new_count: 1,
            local_newer_count: 69,
            unchanged_count: 545,
            remote_file_count: 958,
            upload_bytes: 1_024,
            pull_bytes: 0,
        };
        assert_eq!(default_sync_filter(&report), SyncDiffFilter::ToUpload);

        // A genuine conflict always wins: show everything, the user must see it.
        report.remote_newer_count = 2;
        assert_eq!(default_sync_filter(&report), SyncDiffFilter::All);

        // Nothing to push and no conflict: there is nothing to hide.
        report.remote_newer_count = 0;
        report.local_new_count = 0;
        report.local_newer_count = 0;
        assert_eq!(default_sync_filter(&report), SyncDiffFilter::All);
    }

    #[test]
    fn sync_footer_fit_drops_low_priority_hints_first() {
        // Display order, with a drop priority (0 = never drop).
        let chips = vec![
            (String::from("[Space] pick"), 4u8),
            (String::from("[a] all"), 5u8),
            (String::from("[f] TO UPLOAD"), 0u8),
            (String::from("[d] diff"), 3u8),
            (String::from("[i] ignore"), 2u8),
            (String::from("[p] pull (344)"), 0u8),
            (String::from("[u] upload (70)"), 0u8),
            (String::from("[r] recheck"), 1u8),
            (String::from("[Esc]"), 0u8),
        ];
        // Roomy popup: every chip is shown in display order.
        assert_eq!(
            fit_sync_footer(&chips, 200),
            chips
                .iter()
                .map(|(t, _)| t.as_str())
                .collect::<Vec<_>>()
                .join(" · ")
        );

        // Real popup width (94 cols minus borders/spaces): filler hints go, keepers stay.
        let fitted = fit_sync_footer(&chips, 88);
        assert!(
            fitted.chars().count() <= 88,
            "got {} chars: {fitted}",
            fitted.chars().count()
        );
        assert!(fitted.contains("[f] TO UPLOAD"), "{fitted}");
        assert!(fitted.contains("[p] pull (344)"), "{fitted}");
        assert!(fitted.contains("[u] upload (70)"), "{fitted}");
        assert!(fitted.contains("[Esc]"), "{fitted}");
        // The first things to go are the least useful hints.
        assert!(!fitted.contains("[a] all"), "{fitted}");

        // Never panics or returns an empty line, even with an impossible budget.
        assert!(fit_sync_footer(&chips, 1).contains("[Esc]"));
        assert_eq!(fit_sync_footer(&[], 40), "");
    }

    #[test]
    fn sync_errors_overlay_lists_every_failed_file() -> Result<(), Box<dyn std::error::Error>> {
        let mut app = App::new(sample_status(), 1);
        let mut state = TableState::default();
        state.select(Some(0));
        app.overlay = Overlay::SyncErrors {
            project_path: PathBuf::from("/tmp/demo"),
            target_name: String::from("mpsi"),
            errors: vec![
                String::from("images/old1.jpg: download failed (connection reset)"),
                String::from("assets/app.js: remote cwd failed"),
            ],
            state,
        };

        let backend = TestBackend::new(120, 36);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("SYNC ERRORS"));
        assert!(rendered.contains("images/old1.jpg"));
        assert!(rendered.contains("assets/app.js"));
        Ok(())
    }
}
