//! Full-screen interactive Butter (`#FFEFB3`) & Deep Forest Green (`#013E37`) TUI.

mod ai_providers;
mod animation;
mod chat;
mod chat_extensions;
mod chat_workspace;
mod history;
mod processes;
mod projects;
mod settings;
mod sync;
mod telemetry;
mod theme;
mod tools;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, atomic::AtomicBool};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use cremlyn_core::{
    AiEffort, AiModelPreset, AlertConfig, AlertFinding, AutoSnapshotOutcome, BloatScan,
    BottleneckReport, ChatSessionSummary, CustomAiProvider, DEFAULT_GEMINI_MODEL,
    DEFAULT_RETENTION_DAYS, DbCheckResult, GeminiGateway, GitSyncReport, GpuCollector, GpuSnapshot,
    HistoryReport, HistoryStore, ListeningPort, LiveCollector, LocalhostPreset, ManagedDevServer,
    PendingToolApproval, ProcessDetail, ProjectDbConfig, ProjectInfo, RefreshOptions, RefreshPlan,
    ResolvedRemote, SavedDbProfile, SavedLocalhostProfile, SyncActivityRecord, SyncDiffReport,
    SystemStatus, default_db_path, default_systemd_user_dir, default_workspace_root,
    diagnose_bottleneck, evaluate_alerts, inspect_process, load_alert_config, load_theme_name,
    load_workspace_roots, new_chat_session_id, timer_status,
};
use crossterm::event::{
    self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, KeyModifiers,
};
use crossterm::execute;
use ratatui::Frame;
use ratatui::layout::{Alignment, Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, BorderType, Borders, Clear, Paragraph, TableState};

use self::animation::{
    DASHBOARD_ENTRANCE_FRAME_MS, apply_overlay_pixel_dissolve, apply_overlay_pixel_reveal,
    apply_pixel_reveal, apply_rainbow_pass, capture_overlay_cells, lerp_color, play_exit_dissolve,
    play_splash_screen,
};
use self::chat::{
    ChatEntry, TYPING_TICK_MS, TypingAnimation, draw_ai_chat, draw_approve_tool_overlay,
    draw_chat_history_overlay, draw_effort_picker_overlay, draw_model_picker_overlay,
};
use self::history::{
    FlightFrame, HistoryTab, HistoryWindow, draw_flight_recorder_overlay, draw_history,
};
use self::processes::{draw_confirm_kill_overlay, draw_inspect_overlay, draw_processes};
use self::projects::{
    ProjectScanResult, WorkspacePicker, draw_database_config_overlay, draw_inspect_project_overlay,
    draw_localhost_overlay, draw_projects, draw_workspace_picker_overlay,
};
use self::settings::{
    SettingsTab, draw_help_overlay, draw_pause_menu_overlay, draw_settings_overlay,
};
use self::sync::{
    LastProjectSync, ProjectGitBadge, ProjectSyncBadge, SyncDiffFilter, SyncDiffView,
    SyncVerification, SyncWorkerMsg, draw_confirm_git_pull_overlay, draw_confirm_git_push_overlay,
    draw_confirm_pull_overlay, draw_confirm_upload_overlay, draw_file_diff_overlay,
    draw_git_commit_input_overlay, draw_git_sync_diff_overlay, draw_link_remote_overlay,
    draw_remote_password_overlay, draw_sync_diff_overlay, draw_sync_errors_overlay,
};
use self::telemetry::{
    draw_cores_and_power, draw_cpu_waveform, draw_dev_environment, draw_gpu,
    draw_memory_and_storage, draw_top_bar, ratio_percent,
};
use self::theme::{ThemeId, active_theme, palette, set_active_theme};
use self::tools::{
    DevOpsAction, DevOpsItem, MaintWorkerMsg, build_filtered_palette_items,
    draw_alerts_config_overlay, draw_bloat_cleaner_overlay, draw_command_palette_overlay,
    draw_dev_ops_overlay, draw_maintenance_overlay,
};

const HISTORY_CAP: usize = 90;
const FLIGHT_CAP: usize = 60;
const TUI_PROCESS_LIMIT: usize = 80;
const SLOW_REFRESH_EVERY_TICKS: u64 = 4;
const TOAST_DURATION: Duration = Duration::from_secs(4);
const SPEED_PRESETS_MS: &[u64] = &[500, 1_000, 2_000, 5_000];
const DIAMOND_PULSE: &[&str] = &["◇", "◈", "◆", "◈"];
const DIAMOND_WAVE: &[&str] = &["◆◇◇", "◈◆◇", "◇◈◆", "◇◇◈", "◇◈◇", "◈◇◇"];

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
    Help {
        scroll: usize,
    },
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
    ChatAttachment {
        name: String,
        thumbnail: Vec<[u8; 3]>,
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
        manager: ai_providers::ProviderManager,
        return_to_settings: bool,
    },
}

struct Toast {
    message: String,
    is_error: bool,
    shown_at: Instant,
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
    sync_verify_rx: Option<Receiver<SyncVerification>>,
    sync_verify_progress: Option<(usize, usize)>,
    sync_verify_active: Option<Arc<AtomicBool>>,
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
    custom_chat_provider: Option<CustomAiProvider>,
    chat_effort: AiEffort,
    chat_has_key: bool,
    chat_interaction_id: Option<String>,
    chat_turn: Option<cremlyn_core::ai::TurnHandle>,
    chat_mode: cremlyn_core::ai::AgentMode,
    chat_draft: Option<usize>,
    chat_turn_prompt: Option<String>,
    chat_approval_id: Option<String>,
    chat_permission_scroll: u16,
    chat_undo: Option<cremlyn_core::ai::patch::PatchPreview>,
    chat_queued: Option<String>,
    chat_workspace: Option<PathBuf>,
    chat_active_path: Option<PathBuf>,
    chat_children: Option<cremlyn_core::ai::subagents::SubagentCoordinator>,
    chat_attachments: cremlyn_core::ai::attachments::AttachmentQueue,
    chat_pending_attachment: Option<cremlyn_core::ai::attachments::AttachmentPreview>,
    history_tab: HistoryTab,
    history_window: HistoryWindow,
    history_report: Option<HistoryReport>,
    history_vitals_state: TableState,
    history_activities: Vec<SyncActivityRecord>,
    history_sync_state: TableState,
    history_file_scroll: usize,
    history_sync_panes: [Rect; 2],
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
        let custom_chat_provider = chat::load_active_custom_provider();
        let custom_chat = custom_chat_provider.is_some();
        let chat_has_key = gateway.is_some() || custom_chat_provider.is_some();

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
            sync_verify_rx: None,
            sync_verify_progress: None,
            sync_verify_active: None,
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
            custom_chat_provider,
            chat_effort: AiEffort::default(),
            chat_has_key,
            chat_interaction_id: None,
            chat_turn: None,
            chat_mode: if custom_chat {
                cremlyn_core::ai::AgentMode::Chat
            } else {
                cremlyn_core::ai::AgentMode::Diagnose
            },
            chat_draft: None,
            chat_turn_prompt: None,
            chat_approval_id: None,
            chat_queued: None,
            chat_workspace: None,
            chat_active_path: None,
            chat_permission_scroll: 0,
            chat_undo: None,
            chat_children: None,
            chat_attachments: cremlyn_core::ai::attachments::AttachmentQueue::default(),
            chat_pending_attachment: None,
            history_tab: HistoryTab::Vitals,
            history_window: HistoryWindow::Hours24,
            history_report: None,
            history_vitals_state: TableState::default(),
            history_activities: Vec::new(),
            history_sync_state: TableState::default(),
            history_file_scroll: 0,
            history_sync_panes: [Rect::default(); 2],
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
    let _ = execute!(terminal.backend_mut(), DisableMouseCapture);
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
    let mut history_mouse_enabled = false;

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
        needs_redraw |= ai_providers::poll_provider_probe(app);
        needs_redraw |= chat_extensions::poll_children(app, store);
        app.poll_sync_worker(store);
        if app.poll_sync_verification() {
            needs_redraw = true;
        }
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

        let wants_history_mouse = app.wants_history_mouse();
        if wants_history_mouse != history_mouse_enabled {
            if wants_history_mouse {
                execute!(terminal.backend_mut(), EnableMouseCapture)?;
            } else {
                execute!(terminal.backend_mut(), DisableMouseCapture)?;
            }
            history_mouse_enabled = wants_history_mouse;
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
                    Event::Mouse(mouse) => {
                        needs_redraw |= app.handle_history_mouse(mouse);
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
    if !matches!(app.overlay, Overlay::None) {
        if handle_text_viewer_key(app, code)
            || processes::handle_overlay_key(app, code, request_refresh)
            || projects::handle_overlay_key(app, code)
            || sync::handle_overlay_key(app, code)
            || chat::handle_overlay_key(app, code, store)
            || tools::handle_overlay_key(app, code, store, request_refresh)
            || history::handle_overlay_key(app, code, store)
        {
            return false;
        }
        return settings::handle_menu_key(app, code);
    }

    if app.right_tab == RightTab::AiChat {
        chat::handle_chat_key(app, store, code);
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

    if (app.right_tab == RightTab::Projects && projects::handle_tab_key(app, code))
        || (app.right_tab == RightTab::History && history::handle_tab_key(app, code, store))
    {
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
        KeyCode::Char('?') | KeyCode::F(1) => {
            app.overlay = Overlay::Help { scroll: 0 };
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
            RightTab::Projects | RightTab::History => {}
            RightTab::Gpu | RightTab::AiChat => {}
        },
        KeyCode::Char('x') if app.right_tab == RightTab::Processes => {
            if let Some(proc_) = app.selected_process() {
                app.overlay = Overlay::ConfirmKill {
                    pid: proc_.pid,
                    name: proc_.name,
                };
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
    } else if let Overlay::AiKeys { manager, .. } = &app.overlay {
        ai_providers::draw_ai_keys_overlay(frame, area, manager, app.custom_chat_provider.as_ref());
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
                        progress: app.sync_verify_progress,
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
            Overlay::Help { scroll } => {
                draw_help_overlay(frame, area, scroll);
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
            Overlay::ChatAttachment { name, thumbnail } => {
                chat_workspace::draw_attachment_preview(frame, area, name, thumbnail);
            }
            Overlay::ApproveTool(pending) => {
                let pending = pending.clone();
                draw_approve_tool_overlay(frame, area, &pending, app.chat_permission_scroll);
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

fn handle_text_viewer_key(app: &mut App, code: KeyCode) -> bool {
    match &mut app.overlay {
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
        }
        _ => return false,
    }
    true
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
mod tests;
