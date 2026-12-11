//! Core library for Cremlyn: Linux system observability and dev environment management.

pub mod ai;
pub mod bloat;
pub mod database;
pub mod env;
pub mod error;
pub mod git_sync;
pub mod gpu;
pub mod localhost;
pub mod refresh;
pub mod remote;
pub mod status;
pub mod store;
pub mod timer;

pub use ai::{
    AgentTurn, AiEffort, AiModelPreset, AiProviderKeyStatus, AiReply, CustomAiProvider,
    CustomProviderDraft, DEFAULT_GEMINI_MODEL, EndpointKind, GeminiGateway, PendingToolApproval,
    ProviderProbeResult, ProviderProtocol, ProviderRoute, RedactionResult, ResolvedProviderRoute,
    ToolExecutionLog, ask_custom_ai_provider, build_diagnostic_context, curated_ai_models,
    default_ai_model_for_provider, default_api_key_path, list_ai_provider_keys,
    list_custom_ai_providers, normalize_model, probe_custom_ai_provider, redact_custom_ai_message,
    redact_secrets, remove_ai_provider_key, remove_custom_ai_provider, resolve_api_key,
    resolve_custom_provider_route, save_ai_provider_key, save_custom_ai_provider,
    save_custom_ai_provider_with_route, select_custom_ai_provider, selected_custom_ai_provider,
};
pub use bloat::{
    BloatCleanReport, BloatEntry, BloatKind, BloatScan, DEFAULT_MIN_BLOAT_MIB, clean_bloat,
    default_bloat_root, scan_bloat,
};
pub use database::{
    DbCheckResult, ProjectDbConfig, SavedDbProfile, apply_db_config_to_env,
    default_databases_config_path, detect_project_db_config, load_db_profiles,
    load_db_profiles_from, save_db_profile, save_db_profile_to, test_db_connection,
};
pub use env::{
    ProjectInfo, WorkspaceScan, default_workspace_root, default_workspaces_config_path,
    expand_tilde, list_subdirectories, load_workspace_roots, save_workspace_roots, scan_projects,
    scan_workspaces,
};
pub use error::CremlynError;
pub use git_sync::{
    GitActionReport, GitSyncItem, GitSyncItemKind, GitSyncReport, diff_git_repo,
    diff_git_repo_with_timestamps, git_commit_all, git_commit_paths, git_pull_repo, git_push_repo,
    preview_git_file_diff,
};
pub use gpu::{GpuCollector, GpuDisplayInfo, GpuProcessInfo, GpuSnapshot, collect_gpu_snapshots};
pub use localhost::{
    LocalhostPreset, ManagedDevServer, SavedLocalhostProfile, default_localhost_config_path,
    detect_localhost_presets, infer_port_from_args, load_localhost_profiles,
    load_localhost_profiles_from, open_url_in_browser, parse_command_tokens,
    save_localhost_profile, save_localhost_profile_to,
};
pub use refresh::{
    PlannedAction, RefreshOptions, RefreshPlan, RefreshReport, execute_refresh, plan_refresh,
    read_unit_journal_logs, reset_failed_user_unit, restart_user_unit,
};
pub use remote::{
    PullReport, RemoteAuth, RemoteProtocol, RemoteSource, RemoteTarget, ResolvedRemote,
    SyncDiffReport, SyncItem, SyncItemKind, UploadReport, add_remote_ignore_pattern,
    default_filezilla_sitemanager_path, default_remotes_config_path, diff_remote,
    discover_all_remotes, discover_project_remote, load_filezilla_remotes, matches_remote_ignore,
    parse_filezilla_sitemanager, parse_vscode_sftp_json, preview_remote_file_diff,
    pull_remote_changes, save_remote_link, upload_pending,
};
pub use status::{
    BatteryStats, BottleneckKind, BottleneckReport, ContainerInfo, CpuPowerInfo,
    DEFAULT_TOP_PROCESSES, DiskIoRate, DiskStats, ListeningPort, LiveCollector, LoadAverage,
    MemoryPressure, MemoryStats, NetTrafficRate, NetworkInfo, ProcessDetail, ProcessInfo,
    SystemStatus, ThermalReading, ToolchainInfo, ZramStats, collect_memory_stats, collect_status,
    collect_status_with_top, collect_top_memory_processes, diagnose_bottleneck, inspect_process,
    read_podman_logs, stop_podman_container, terminate_process, throttle_process,
};
pub use store::{
    AUTO_BASELINE_COOLDOWN_SECS, AUTO_EVENT_COOLDOWN_SECS, AlertConfig, AlertFinding,
    AutoSnapshotOutcome, ChatSessionSummary, DEFAULT_HISTORY_LIMIT, DEFAULT_HISTORY_WINDOW,
    DEFAULT_RETENTION_DAYS, HistoryReport, HistoryStore, HistorySummary, SnapshotRecord,
    StoredChatMessage, SyncActivityKind, SyncActivityRecord, default_alerts_config_path,
    default_db_path, default_theme_config_path, detect_anomaly_note, evaluate_alerts,
    load_alert_config, load_alert_config_from, load_theme_name, load_theme_name_from,
    new_chat_session_id, parse_window_secs, save_alert_config, save_alert_config_to,
    save_theme_name, save_theme_name_to, send_desktop_notification,
};
pub use timer::{
    DEFAULT_TIMER_INTERVAL_MINS, TimerInstallPlan, TimerStatus, default_systemd_user_dir,
    install_timer, plan_timer_install, remove_timer, timer_status,
};
