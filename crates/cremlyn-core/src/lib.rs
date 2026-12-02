//! Core library for Cremlyn: Linux system observability and dev environment management.

pub mod bloat;
pub mod error;
pub mod refresh;
pub mod status;
pub mod store;
pub mod timer;

pub use bloat::{
    BloatCleanReport, BloatEntry, BloatKind, BloatScan, DEFAULT_MIN_BLOAT_MIB, clean_bloat,
    default_bloat_root, scan_bloat,
};
pub use error::CremlynError;
pub use refresh::{
    PlannedAction, RefreshOptions, RefreshPlan, RefreshReport, execute_refresh, plan_refresh,
};
pub use status::{
    BatteryStats, ContainerInfo, DEFAULT_TOP_PROCESSES, DiskStats, ListeningPort, LiveCollector,
    LoadAverage, MemoryStats, NetworkInfo, ProcessDetail, ProcessInfo, SystemStatus,
    collect_memory_stats, collect_status, collect_status_with_top, collect_top_memory_processes,
    inspect_process, terminate_process,
};
pub use store::{
    AUTO_BASELINE_COOLDOWN_SECS, AUTO_EVENT_COOLDOWN_SECS, AutoSnapshotOutcome,
    DEFAULT_HISTORY_LIMIT, DEFAULT_HISTORY_WINDOW, DEFAULT_RETENTION_DAYS, HistoryReport,
    HistoryStore, HistorySummary, SnapshotRecord, default_db_path, detect_anomaly_note,
    parse_window_secs,
};
pub use timer::{
    DEFAULT_TIMER_INTERVAL_MINS, TimerInstallPlan, TimerStatus, default_systemd_user_dir,
    install_timer, plan_timer_install, remove_timer, timer_status,
};
