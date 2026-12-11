//! Local SQLite persistence for workstation snapshots and historical trend queries.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};

use crate::ai::{AiReply, redact_secrets, session::ProviderSelection};
use crate::error::CremlynError;
use crate::gpu::GpuSnapshot;
use crate::status::SystemStatus;

/// Default retention window (in days) for automatic pruning of old snapshots.
pub const DEFAULT_RETENTION_DAYS: u64 = 30;

/// Default maximum snapshot rows returned by `cremlyn history`.
pub const DEFAULT_HISTORY_LIMIT: usize = 15;

/// Default lookback window spec for `cremlyn history`.
pub const DEFAULT_HISTORY_WINDOW: &str = "24h";

/// Minimum interval (seconds) between silent baseline snapshots during normal load (15 min).
pub const AUTO_BASELINE_COOLDOWN_SECS: i64 = 900;

/// Minimum interval (seconds) between anomaly/event-triggered snapshots (2 min).
pub const AUTO_EVENT_COOLDOWN_SECS: i64 = 120;

const SCHEMA_VERSION: i64 = 6;

/// Category of a persisted Remote (SFTP/FTP) or Git sync activity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncActivityKind {
    /// Pulled files from a remote SFTP/FTP server to local.
    RemotePull,
    /// Uploaded local files to a remote SFTP/FTP server.
    RemoteUpload,
    /// Pulled upstream commits in a Git repository.
    GitPull,
    /// Committed local changes in a Git repository.
    GitCommit,
    /// Pushed local commits to an upstream Git remote.
    GitPush,
}

impl SyncActivityKind {
    /// Stable lowercase database identifier.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::RemotePull => "remote_pull",
            Self::RemoteUpload => "remote_upload",
            Self::GitPull => "git_pull",
            Self::GitCommit => "git_commit",
            Self::GitPush => "git_push",
        }
    }

    /// Short display badge for TUI & CLI history tables.
    pub fn short_tag(self) -> &'static str {
        match self {
            Self::RemotePull => "↓ REM PULL",
            Self::RemoteUpload => "↑ REM PUSH",
            Self::GitPull => "↓ GIT PULL",
            Self::GitCommit => "◆ GIT COMM",
            Self::GitPush => "↑ GIT PUSH",
        }
    }

    fn from_db(raw: &str) -> Self {
        match raw {
            "remote_pull" => Self::RemotePull,
            "remote_upload" => Self::RemoteUpload,
            "git_pull" => Self::GitPull,
            "git_commit" => Self::GitCommit,
            "git_push" => Self::GitPush,
            _ => Self::RemoteUpload,
        }
    }
}

/// Persisted record of one Remote or Git sync action, including the exact affected files.
#[derive(Debug, Clone, Serialize)]
pub struct SyncActivityRecord {
    /// Auto-incrementing SQLite row ID.
    pub id: i64,
    /// UTC Unix epoch timestamp in seconds when the action completed.
    pub occurred_at: i64,
    /// Action category (`remote_pull`, `remote_upload`, `git_pull`, `git_commit`, `git_push`).
    pub kind: SyncActivityKind,
    /// Short project directory name (e.g. `clloo_files`, `Cremlyn`).
    pub project_name: String,
    /// Local project root path.
    pub project_path: String,
    /// Remote URI or Git branch/upstream label (credentials already redacted).
    pub target: String,
    /// Concise one-line action summary.
    pub summary: String,
    /// Exact relative file paths affected by this action.
    pub files: Vec<String>,
    /// Total bytes transferred (for SFTP/FTP actions; 0 for Git actions).
    pub bytes_transferred: u64,
}

/// Single persisted AI chat message row stored in SQLite.
#[derive(Debug, Clone, Serialize)]
pub struct StoredChatMessage {
    /// Auto-incrementing SQLite row ID.
    pub id: i64,
    /// Conversation session identifier grouping turns together.
    pub session_id: String,
    /// UTC Unix epoch timestamp in seconds.
    pub created_at: i64,
    /// Sender role (`"user"` or `"assistant"`).
    pub role: String,
    /// Plain-text message content.
    pub content: String,
    /// Model ID used for assistant replies, if applicable.
    pub model: Option<String>,
    /// Gemini Interactions API ID for multi-turn continuation, if applicable.
    pub interaction_id: Option<String>,
}

/// Summary of one saved AI chat conversation shown in `/history`.
#[derive(Debug, Clone, Serialize)]
pub struct ChatSessionSummary {
    /// Unique session identifier.
    pub session_id: String,
    /// Earliest message timestamp in this session (Unix seconds).
    pub started_at: i64,
    /// Latest message timestamp in this session (Unix seconds).
    pub last_message_at: i64,
    /// Total message count (user + assistant) in this session.
    pub message_count: usize,
    /// Short preview derived from the first user prompt.
    pub title: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatSession {
    pub id: String,
    pub workspace: Option<PathBuf>,
    pub provider: Option<ProviderSelection>,
    pub started_at: i64,
    pub updated_at: i64,
    pub parent_session_id: Option<String>,
    pub summary: Option<String>,
}

/// Generate a fresh unique session ID for a new AI conversation.
pub fn new_chat_session_id(prefix: &str) -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{millis}-{}-{sequence}", std::process::id())
}

/// Outcome of an automatic snapshot check during live monitoring.
#[derive(Debug, Clone)]
pub enum AutoSnapshotOutcome {
    /// Cooldown has not elapsed yet; nothing written to disk.
    Skipped,
    /// Periodic silent baseline snapshot was recorded.
    Baseline(SnapshotRecord),
    /// Anomaly/threshold event triggered an immediate snapshot.
    Event {
        /// Persisted snapshot row.
        record: SnapshotRecord,
        /// Human-readable trigger summary (e.g. `event: high ram (89%), cpu hot (83°C)`).
        reason: String,
    },
}

/// Single persisted workstation snapshot row.
#[derive(Debug, Clone, Serialize)]
pub struct SnapshotRecord {
    /// Auto-incrementing SQLite row ID.
    pub id: i64,
    /// UTC Unix epoch timestamp in seconds when captured.
    pub captured_at: i64,
    /// Hostname at capture time.
    pub hostname: String,
    /// Aggregate CPU utilization percentage.
    pub cpu_usage_percent: f32,
    /// CPU package temperature in Celsius, if available.
    pub cpu_temp_celsius: Option<f32>,
    /// 1-minute system load average.
    pub load_1m: f64,
    /// Total RAM in bytes.
    pub mem_total_bytes: u64,
    /// Active used RAM in bytes.
    pub mem_used_bytes: u64,
    /// Available RAM in bytes.
    pub mem_available_bytes: u64,
    /// Kernel page/slab cached RAM in bytes.
    pub mem_cached_bytes: u64,
    /// Total configured swap in bytes.
    pub swap_total_bytes: u64,
    /// Used swap in bytes.
    pub swap_used_bytes: u64,
    /// Root filesystem (`/`) total capacity in bytes, if present.
    pub root_disk_total_bytes: Option<u64>,
    /// Root filesystem (`/`) available space in bytes, if present.
    pub root_disk_avail_bytes: Option<u64>,
    /// Laptop battery charge percent, if present.
    pub battery_percent: Option<u8>,
    /// Count of failed `systemd --user` units at capture time.
    pub failed_user_units_count: usize,
    /// Top resident-memory process name, if any.
    pub top_process_name: Option<String>,
    /// Top resident-memory process RAM in bytes, if any.
    pub top_process_mem_bytes: Option<u64>,
    /// Optional user annotation (e.g. `before dnf update`).
    pub note: Option<String>,
}

/// Aggregate trend statistics across all snapshots within a query window.
#[derive(Debug, Clone, Serialize)]
pub struct HistorySummary {
    /// Total number of snapshots inside the requested time window.
    pub sample_count: usize,
    /// Earliest snapshot timestamp in the window (Unix seconds).
    pub first_captured_at: Option<i64>,
    /// Latest snapshot timestamp in the window (Unix seconds).
    pub last_captured_at: Option<i64>,
    /// Mean CPU usage percentage across the window.
    pub avg_cpu_percent: f32,
    /// Peak CPU usage percentage across the window.
    pub peak_cpu_percent: f32,
    /// Mean active RAM usage in bytes.
    pub avg_mem_used_bytes: u64,
    /// Peak active RAM usage in bytes.
    pub peak_mem_used_bytes: u64,
    /// Change in active RAM used (newest − oldest), when at least 2 samples exist.
    pub mem_delta_bytes: Option<i64>,
    /// Change in `/` disk used space (newest − oldest), when both ends have root disk stats.
    pub root_disk_used_delta_bytes: Option<i64>,
}

/// Complete response returned by [`HistoryStore::query_history`].
#[derive(Debug, Clone, Serialize)]
pub struct HistoryReport {
    /// Path to the queried SQLite database (or `:memory:` in tests).
    pub db_path: PathBuf,
    /// Query lookback window in seconds.
    pub window_secs: u64,
    /// Aggregate summary across all snapshots in the window.
    pub summary: HistorySummary,
    /// Most recent snapshots within the window (newest first, capped by `limit`).
    pub snapshots: Vec<SnapshotRecord>,
}

/// Embedded SQLite store for Cremlyn workstation history.
#[derive(Debug)]
pub struct HistoryStore {
    conn: Connection,
    path: PathBuf,
}

impl HistoryStore {
    /// Open (or create) the SQLite database at `path` with WAL mode and schema migration.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Io`] if parent directories cannot be created, or
    /// [`CremlynError::Database`] if SQLite initialization fails.
    pub fn open(path: &Path) -> Result<Self, CremlynError> {
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(path)?;
        let store = Self {
            conn,
            path: path.to_path_buf(),
        };
        store.configure_and_migrate(true)?;
        Ok(store)
    }

    /// Open an isolated in-memory SQLite database (primarily for unit tests).
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite initialization fails.
    pub fn open_in_memory() -> Result<Self, CremlynError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn,
            path: PathBuf::from(":memory:"),
        };
        store.configure_and_migrate(false)?;
        Ok(store)
    }

    /// Path of the opened SQLite database.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Insert a live [`SystemStatus`] snapshot and prune rows older than `retention_days`.
    ///
    /// Returns `(inserted_record, pruned_row_count)`.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the SQLite insert or prune fails.
    pub fn record_snapshot(
        &self,
        status: &SystemStatus,
        note: Option<&str>,
        retention_days: u64,
    ) -> Result<(SnapshotRecord, usize), CremlynError> {
        self.record_snapshot_at(status, note, retention_days, current_unix_secs())
    }

    /// Insert a snapshot with an explicit UTC timestamp (seconds) and prune older rows.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite operations fail.
    pub fn record_snapshot_at(
        &self,
        status: &SystemStatus,
        note: Option<&str>,
        retention_days: u64,
        captured_at: i64,
    ) -> Result<(SnapshotRecord, usize), CremlynError> {
        let top_proc = status.top_memory_processes.first();
        let top_name = top_proc.map(|p| p.name.clone());
        let top_mem = top_proc.map(|p| p.memory_bytes);
        let root_total = status.root_disk.as_ref().map(|d| d.total_bytes);
        let root_avail = status.root_disk.as_ref().map(|d| d.available_bytes);
        let battery_pct = status.battery.as_ref().map(|b| b.percent);
        let clean_note = note.map(str::trim).filter(|s| !s.is_empty());

        self.conn.execute(
            "INSERT INTO snapshots (
                captured_at, hostname, cpu_usage_percent, cpu_temp_celsius, load_1m,
                mem_total_bytes, mem_used_bytes, mem_available_bytes, mem_cached_bytes,
                swap_total_bytes, swap_used_bytes,
                root_disk_total_bytes, root_disk_avail_bytes,
                battery_percent, failed_user_units_count,
                top_process_name, top_process_mem_bytes, note
            ) VALUES (
                ?1, ?2, ?3, ?4, ?5,
                ?6, ?7, ?8, ?9,
                ?10, ?11,
                ?12, ?13,
                ?14, ?15,
                ?16, ?17, ?18
            )",
            params![
                captured_at,
                status.hostname,
                f64::from(status.cpu_usage_percent),
                status.cpu_temp_celsius.map(f64::from),
                status.load_average.one,
                u64_to_i64(status.memory.total_bytes),
                u64_to_i64(status.memory.used_bytes),
                u64_to_i64(status.memory.available_bytes),
                u64_to_i64(status.memory.cached_bytes),
                u64_to_i64(status.memory.swap_total_bytes),
                u64_to_i64(status.memory.swap_used_bytes),
                root_total.map(u64_to_i64),
                root_avail.map(u64_to_i64),
                battery_pct.map(i64::from),
                status.failed_user_units.len() as i64,
                top_name,
                top_mem.map(u64_to_i64),
                clean_note,
            ],
        )?;

        let id = self.conn.last_insert_rowid();
        let pruned = self.prune_older_than(captured_at, retention_days)?;

        let record = SnapshotRecord {
            id,
            captured_at,
            hostname: status.hostname.clone(),
            cpu_usage_percent: status.cpu_usage_percent,
            cpu_temp_celsius: status.cpu_temp_celsius,
            load_1m: status.load_average.one,
            mem_total_bytes: status.memory.total_bytes,
            mem_used_bytes: status.memory.used_bytes,
            mem_available_bytes: status.memory.available_bytes,
            mem_cached_bytes: status.memory.cached_bytes,
            swap_total_bytes: status.memory.swap_total_bytes,
            swap_used_bytes: status.memory.swap_used_bytes,
            root_disk_total_bytes: root_total,
            root_disk_avail_bytes: root_avail,
            battery_percent: battery_pct,
            failed_user_units_count: status.failed_user_units.len(),
            top_process_name: top_name,
            top_process_mem_bytes: top_mem,
            note: clean_note.map(ToString::to_string),
        };

        Ok((record, pruned))
    }

    /// Conditionally capture a silent baseline snapshot (every 15m) or an immediate
    /// event snapshot (2m cooldown) when a system anomaly threshold is crossed.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite queries or inserts fail.
    pub fn maybe_record_auto_snapshot(
        &self,
        status: &SystemStatus,
        retention_days: u64,
    ) -> Result<AutoSnapshotOutcome, CremlynError> {
        self.maybe_record_auto_snapshot_at(status, retention_days, current_unix_secs())
    }

    /// Deterministic variant of [`Self::maybe_record_auto_snapshot`] using an explicit timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite queries or inserts fail.
    pub fn maybe_record_auto_snapshot_at(
        &self,
        status: &SystemStatus,
        retention_days: u64,
        now_secs: i64,
    ) -> Result<AutoSnapshotOutcome, CremlynError> {
        let last_captured: Option<i64> =
            self.conn
                .query_row("SELECT MAX(captured_at) FROM snapshots", [], |row| {
                    row.get(0)
                })?;

        let elapsed = last_captured
            .map(|prev| now_secs.saturating_sub(prev))
            .unwrap_or(i64::MAX);

        if let Some(reason) = detect_anomaly_note(status) {
            if elapsed >= AUTO_EVENT_COOLDOWN_SECS {
                let (record, _) =
                    self.record_snapshot_at(status, Some(&reason), retention_days, now_secs)?;
                return Ok(AutoSnapshotOutcome::Event { record, reason });
            }
            return Ok(AutoSnapshotOutcome::Skipped);
        }

        if elapsed >= AUTO_BASELINE_COOLDOWN_SECS {
            let (record, _) =
                self.record_snapshot_at(status, Some("auto"), retention_days, now_secs)?;
            return Ok(AutoSnapshotOutcome::Baseline(record));
        }

        Ok(AutoSnapshotOutcome::Skipped)
    }

    /// Query historical snapshots within the last `window_secs`, returning aggregate trends
    /// plus up to `limit` newest rows.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite queries fail.
    pub fn query_history(
        &self,
        window_secs: u64,
        limit: usize,
    ) -> Result<HistoryReport, CremlynError> {
        self.query_history_at(window_secs, limit, current_unix_secs())
    }

    /// Query historical snapshots relative to an explicit `now_secs` timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if SQLite queries fail.
    pub fn query_history_at(
        &self,
        window_secs: u64,
        limit: usize,
        now_secs: i64,
    ) -> Result<HistoryReport, CremlynError> {
        let cutoff = now_secs.saturating_sub(u64_to_i64(window_secs));

        let mut stmt = self.conn.prepare(
            "SELECT
                id, captured_at, hostname, cpu_usage_percent, cpu_temp_celsius, load_1m,
                mem_total_bytes, mem_used_bytes, mem_available_bytes, mem_cached_bytes,
                swap_total_bytes, swap_used_bytes,
                root_disk_total_bytes, root_disk_avail_bytes,
                battery_percent, failed_user_units_count,
                top_process_name, top_process_mem_bytes, note
             FROM snapshots
             WHERE captured_at >= ?1
             ORDER BY captured_at DESC, id DESC",
        )?;

        let all_rows: Vec<SnapshotRecord> = stmt
            .query_map(params![cutoff], row_to_snapshot)?
            .collect::<Result<Vec<_>, _>>()?;

        let summary = compute_summary(&all_rows);
        let snapshots = all_rows.into_iter().take(limit).collect();

        Ok(HistoryReport {
            db_path: self.path.clone(),
            window_secs,
            summary,
            snapshots,
        })
    }

    pub fn get_chat_session(&self, id: &str) -> Result<Option<ChatSession>, CremlynError> {
        let found = self.conn.query_row(
            "SELECT workspace, provider_json, started_at, updated_at, parent_session_id, summary FROM chat_sessions WHERE id = ?1",
            [id], |row| {
                let workspace: Option<String> = row.get(0)?;
                let provider: Option<String> = row.get(1)?;
                let provider = provider.map(|raw| serde_json::from_str(&raw)).transpose()
                    .map_err(|err| rusqlite::Error::FromSqlConversionFailure(1, rusqlite::types::Type::Text, Box::new(err)))?;
                Ok(ChatSession {
                    id: id.to_owned(), workspace: workspace.map(PathBuf::from), provider,
                    started_at: row.get(2)?, updated_at: row.get(3)?, parent_session_id: row.get(4)?,
                    summary: row.get(5)?,
                })
            },
        ).optional()?;
        Ok(found)
    }

    /// Pins the provider before the first message is sent.
    pub fn bind_chat_session(
        &self,
        id: &str,
        workspace: Option<&Path>,
        provider: &ProviderSelection,
    ) -> Result<(), CremlynError> {
        let provider_json =
            serde_json::to_string(provider).map_err(|err| CremlynError::Ai(err.to_string()))?;
        self.conn.execute(
            "INSERT INTO chat_sessions (id, workspace, provider_json, started_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?4) ON CONFLICT(id) DO NOTHING",
            params![
                id,
                workspace.map(|p| p.to_string_lossy()),
                provider_json,
                current_unix_secs()
            ],
        )?;
        let session = self
            .get_chat_session(id)?
            .ok_or_else(|| CremlynError::Ai(String::from("chat session is unavailable")))?;
        if session.provider.as_ref() != Some(provider) || session.workspace.as_deref() != workspace
        {
            return Err(CremlynError::Ai(String::from(
                "conversation uses a different or unknown provider or workspace; fork before sending",
            )));
        }
        Ok(())
    }

    pub fn save_chat_summary(&self, id: &str, summary: &str) -> Result<(), CremlynError> {
        self.conn.execute(
            "UPDATE chat_sessions SET summary = ?2 WHERE id = ?1",
            params![id, redact_secrets(summary).text],
        )?;
        Ok(())
    }

    pub fn record_completed_turn(&self, id: &str, reply: &AiReply) -> Result<(), CremlynError> {
        self.record_chat_message(
            id,
            "assistant",
            &redact_secrets(&reply.text).text,
            Some(&reply.model),
            reply.interaction_id.as_deref(),
        )?;
        Ok(())
    }

    pub fn record_chat_exchange(
        &self,
        id: &str,
        prompt: &str,
        reply: &AiReply,
    ) -> Result<(), CremlynError> {
        let tx = self.conn.unchecked_transaction()?;
        let now = current_unix_secs();
        tx.execute(
            "INSERT INTO chat_sessions (id, started_at, updated_at) VALUES (?1, ?2, ?2)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at",
            params![id, now],
        )?;
        tx.execute(
            "INSERT INTO chat_messages (session_id, created_at, role, content, model, interaction_id)
             VALUES (?1, ?2, 'user', ?3, NULL, NULL), (?1, ?2, 'assistant', ?4, ?5, ?6)",
            params![id, now, redact_secrets(prompt).text, redact_secrets(&reply.text).text, reply.model, reply.interaction_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn chat_context(
        &self,
        id: &str,
        budget: usize,
    ) -> Result<crate::ai::session::ConversationContext, CremlynError> {
        let tx = self.conn.unchecked_transaction()?;
        let (summary, position): (Option<String>, Option<i64>) = tx
            .query_row(
                "SELECT summary, compacted_through FROM chat_sessions WHERE id=?1",
                [id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?
            .unwrap_or_default();
        let rows: Vec<(i64, String, String)> = {
            let mut statement = tx.prepare(
                "SELECT id, role, content FROM chat_messages
                 WHERE session_id = ?1 AND id > ?2 AND role IN ('user','assistant')
                 ORDER BY id",
            )?;
            statement
                .query_map(params![id, position.unwrap_or(0)], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?))
                })?
                .collect::<Result<_, _>>()?
        };
        let messages = rows
            .iter()
            .map(|(_, role, text)| (role.clone(), text.clone()))
            .collect::<Vec<_>>();
        let context =
            crate::ai::session::build_conversation_context(&messages, summary.as_deref(), budget);
        let compacted = rows.len().saturating_sub(context.messages.len());
        if let Some(summary) = &context.summary
            && let Some((through, _, _)) = compacted.checked_sub(1).and_then(|idx| rows.get(idx))
        {
            tx.execute(
                "UPDATE chat_sessions SET summary=?2, compacted_through=?3 WHERE id=?1",
                params![id, summary, through],
            )?;
        }
        tx.commit()?;
        Ok(context)
    }

    pub fn fork_chat_session(
        &self,
        parent: &str,
        through_message_id: Option<i64>,
        provider: Option<&ProviderSelection>,
    ) -> Result<String, CremlynError> {
        let tx = self.conn.unchecked_transaction()?;
        let source = self
            .get_chat_session(parent)?
            .ok_or_else(|| CremlynError::Ai(String::from("conversation is unavailable")))?;
        if let Some(through) = through_message_id {
            let valid = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM chat_messages WHERE id = ?1 AND session_id = ?2)",
                params![through, parent],
                |row| row.get::<_, bool>(0),
            )?;
            if !valid {
                return Err(CremlynError::Ai(String::from(
                    "message does not belong to the source conversation",
                )));
            }
        }
        let id = new_chat_session_id("fork");
        let route = provider
            .or(source.provider.as_ref())
            .map(serde_json::to_string)
            .transpose()
            .map_err(|err| CremlynError::Ai(err.to_string()))?;
        tx.execute(
            "INSERT INTO chat_sessions (id, workspace, provider_json, started_at, updated_at, parent_session_id)
             VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
            params![id, source.workspace.as_ref().map(|p| p.to_string_lossy()), route, current_unix_secs(), parent],
        )?;
        tx.execute(
            "INSERT INTO chat_messages (session_id, created_at, role, content, model, interaction_id)
             SELECT ?1, created_at, role, content, model, NULL FROM chat_messages
             WHERE session_id = ?2 AND (?3 IS NULL OR id <= ?3) ORDER BY id",
            params![id, parent, through_message_id],
        )?;
        tx.commit()?;
        Ok(id)
    }

    /// Persist a single chat message (`"user"` or `"assistant"`) under `session_id` in SQLite.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the insert fails.
    pub fn record_chat_message(
        &self,
        session_id: &str,
        role: &str,
        content: &str,
        model: Option<&str>,
        interaction_id: Option<&str>,
    ) -> Result<StoredChatMessage, CremlynError> {
        let created_at = current_unix_secs();
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO chat_sessions (id, started_at, updated_at) VALUES (?1, ?2, ?2)
             ON CONFLICT(id) DO UPDATE SET updated_at = excluded.updated_at",
            params![session_id, created_at],
        )?;
        tx.execute(
            "INSERT INTO chat_messages (session_id, created_at, role, content, model, interaction_id)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![session_id, created_at, role, content, model, interaction_id],
        )?;
        let id = tx.last_insert_rowid();
        tx.commit()?;
        Ok(StoredChatMessage {
            id,
            session_id: session_id.to_string(),
            created_at,
            role: role.to_string(),
            content: content.to_string(),
            model: model.map(ToString::to_string),
            interaction_id: interaction_id.map(ToString::to_string),
        })
    }

    /// List past AI chat sessions ordered most-recently-active first.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the query fails.
    pub fn list_chat_sessions(
        &self,
        limit: usize,
    ) -> Result<Vec<ChatSessionSummary>, CremlynError> {
        let mut stmt = self.conn.prepare(
            "SELECT
                m.session_id,
                MIN(m.created_at) AS started_at,
                MAX(m.created_at) AS last_message_at,
                COUNT(*)          AS msg_count,
                COALESCE(
                    (SELECT u.content FROM chat_messages u
                     WHERE u.session_id = m.session_id AND u.role = 'user'
                     ORDER BY u.id ASC LIMIT 1),
                    (SELECT a.content FROM chat_messages a
                     WHERE a.session_id = m.session_id
                     ORDER BY a.id ASC LIMIT 1),
                    'Untitled chat'
                ) AS title
             FROM chat_messages m
             GROUP BY m.session_id
             ORDER BY last_message_at DESC, MAX(m.id) DESC
             LIMIT ?1",
        )?;

        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let count: i64 = row.get(3)?;
                let raw_title: String = row.get(4)?;
                let first_line = raw_title
                    .lines()
                    .next()
                    .unwrap_or(&raw_title)
                    .trim()
                    .to_string();
                Ok(ChatSessionSummary {
                    session_id: row.get(0)?,
                    started_at: row.get(1)?,
                    last_message_at: row.get(2)?,
                    message_count: usize::try_from(count).unwrap_or(0),
                    title: first_line,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(rows)
    }

    /// Load up to `limit` messages for a specific `session_id` in chronological order.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the query fails.
    pub fn load_chat_session(
        &self,
        session_id: &str,
        limit: usize,
    ) -> Result<Vec<StoredChatMessage>, CremlynError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, session_id, created_at, role, content, model, interaction_id
             FROM chat_messages
             WHERE session_id = ?1
             ORDER BY id DESC
             LIMIT ?2",
        )?;
        let mut rows: Vec<StoredChatMessage> = stmt
            .query_map(params![session_id, limit as i64], |row| {
                Ok(StoredChatMessage {
                    id: row.get(0)?,
                    session_id: row.get(1)?,
                    created_at: row.get(2)?,
                    role: row.get(3)?,
                    content: row.get(4)?,
                    model: row.get(5)?,
                    interaction_id: row.get(6)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Delete all messages belonging to a specific `session_id`.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the delete fails.
    pub fn delete_chat_session(&self, session_id: &str) -> Result<usize, CremlynError> {
        let tx = self.conn.unchecked_transaction()?;
        let deleted = tx.execute(
            "DELETE FROM chat_messages WHERE session_id = ?1",
            params![session_id],
        )?;
        tx.execute(
            "DELETE FROM chat_sessions WHERE id = ?1",
            params![session_id],
        )?;
        tx.commit()?;
        Ok(deleted)
    }

    fn prune_older_than(&self, now_secs: i64, retention_days: u64) -> Result<usize, CremlynError> {
        if retention_days == 0 {
            return Ok(0);
        }
        let retention_secs = retention_days.saturating_mul(86_400);
        let cutoff = now_secs.saturating_sub(u64_to_i64(retention_secs));
        let deleted = self.conn.execute(
            "DELETE FROM snapshots WHERE captured_at < ?1",
            params![cutoff],
        )?;
        Ok(deleted)
    }

    /// Record one completed Remote (SFTP/FTP) or Git sync activity along with its affected files.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the SQLite insert fails.
    #[allow(clippy::too_many_arguments)]
    pub fn record_sync_activity(
        &self,
        kind: SyncActivityKind,
        project_name: &str,
        project_path: &Path,
        target: &str,
        summary: &str,
        files: &[String],
        bytes_transferred: u64,
    ) -> Result<SyncActivityRecord, CremlynError> {
        self.record_sync_activity_at(
            kind,
            project_name,
            project_path,
            target,
            summary,
            files,
            bytes_transferred,
            current_unix_secs(),
        )
    }

    /// Deterministic variant of [`Self::record_sync_activity`] using an explicit Unix timestamp.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the SQLite insert fails.
    #[allow(clippy::too_many_arguments)]
    pub fn record_sync_activity_at(
        &self,
        kind: SyncActivityKind,
        project_name: &str,
        project_path: &Path,
        target: &str,
        summary: &str,
        files: &[String],
        bytes_transferred: u64,
        occurred_at: i64,
    ) -> Result<SyncActivityRecord, CremlynError> {
        let path_str = project_path.display().to_string();
        let files_json = serde_json::to_string(files).unwrap_or_else(|_| String::from("[]"));
        self.conn.execute(
            "INSERT INTO sync_activities (
                occurred_at, kind, project_name, project_path, target, summary, files_json, bytes_transferred
            ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                occurred_at,
                kind.as_str(),
                project_name,
                path_str,
                target,
                summary,
                files_json,
                u64_to_i64(bytes_transferred),
            ],
        )?;
        let id = self.conn.last_insert_rowid();
        Ok(SyncActivityRecord {
            id,
            occurred_at,
            kind,
            project_name: project_name.to_string(),
            project_path: path_str,
            target: target.to_string(),
            summary: summary.to_string(),
            files: files.to_vec(),
            bytes_transferred,
        })
    }

    /// Return the most recent Remote and Git sync activities (newest first).
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Database`] if the SQLite query fails.
    pub fn list_sync_activities(
        &self,
        limit: usize,
    ) -> Result<Vec<SyncActivityRecord>, CremlynError> {
        let mut stmt = self.conn.prepare(
            "SELECT
                id, occurred_at, kind, project_name, project_path, target, summary, files_json, bytes_transferred
             FROM sync_activities
             ORDER BY occurred_at DESC, id DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![limit as i64], |row| {
                let kind_raw: String = row.get(2)?;
                let files_json: String = row.get(7)?;
                let files: Vec<String> = serde_json::from_str(&files_json).unwrap_or_default();
                let bytes_raw: i64 = row.get(8)?;
                Ok(SyncActivityRecord {
                    id: row.get(0)?,
                    occurred_at: row.get(1)?,
                    kind: SyncActivityKind::from_db(&kind_raw),
                    project_name: row.get(3)?,
                    project_path: row.get(4)?,
                    target: row.get(5)?,
                    summary: row.get(6)?,
                    files,
                    bytes_transferred: bytes_raw.max(0) as u64,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    fn configure_and_migrate(&self, enable_wal: bool) -> Result<(), CremlynError> {
        if enable_wal {
            self.conn.pragma_update(None, "journal_mode", "WAL")?;
            self.conn.pragma_update(None, "synchronous", "NORMAL")?;
        }
        self.conn.pragma_update(None, "busy_timeout", 5_000i64)?;
        self.conn.pragma_update(None, "foreign_keys", "ON")?;

        let version: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |row| row.get(0))?;

        if version < 1 {
            self.conn.execute_batch(
                "BEGIN;
                CREATE TABLE IF NOT EXISTS snapshots (
                    id                      INTEGER PRIMARY KEY AUTOINCREMENT,
                    captured_at             INTEGER NOT NULL,
                    hostname                TEXT    NOT NULL,
                    cpu_usage_percent       REAL    NOT NULL,
                    cpu_temp_celsius        REAL,
                    load_1m                 REAL    NOT NULL,
                    mem_total_bytes         INTEGER NOT NULL,
                    mem_used_bytes          INTEGER NOT NULL,
                    mem_available_bytes     INTEGER NOT NULL,
                    mem_cached_bytes        INTEGER NOT NULL,
                    swap_total_bytes        INTEGER NOT NULL,
                    swap_used_bytes         INTEGER NOT NULL,
                    root_disk_total_bytes   INTEGER,
                    root_disk_avail_bytes   INTEGER,
                    battery_percent         INTEGER,
                    failed_user_units_count INTEGER NOT NULL,
                    top_process_name        TEXT,
                    top_process_mem_bytes   INTEGER,
                    note                    TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_snapshots_captured_at
                    ON snapshots(captured_at);
                PRAGMA user_version = 1;
                COMMIT;",
            )?;
        }

        if version < 2 {
            self.conn.execute_batch(
                "BEGIN;
                CREATE TABLE IF NOT EXISTS chat_messages (
                    id             INTEGER PRIMARY KEY AUTOINCREMENT,
                    created_at     INTEGER NOT NULL,
                    role           TEXT    NOT NULL,
                    content        TEXT    NOT NULL,
                    model          TEXT,
                    interaction_id TEXT
                );
                CREATE INDEX IF NOT EXISTS idx_chat_messages_created_at
                    ON chat_messages(created_at);
                PRAGMA user_version = 2;
                COMMIT;",
            )?;
        }

        if version < 3 {
            self.conn.execute_batch(
                "BEGIN;
                ALTER TABLE chat_messages ADD COLUMN session_id TEXT NOT NULL DEFAULT 'legacy';
                CREATE INDEX IF NOT EXISTS idx_chat_messages_session_id
                    ON chat_messages(session_id, id);
                PRAGMA user_version = 3;
                COMMIT;",
            )?;
        }

        if version < 4 {
            self.conn.execute_batch(
                "BEGIN;
                CREATE TABLE IF NOT EXISTS sync_activities (
                    id                INTEGER PRIMARY KEY AUTOINCREMENT,
                    occurred_at       INTEGER NOT NULL,
                    kind              TEXT    NOT NULL,
                    project_name      TEXT    NOT NULL,
                    project_path      TEXT    NOT NULL,
                    target            TEXT    NOT NULL,
                    summary           TEXT    NOT NULL,
                    files_json        TEXT    NOT NULL,
                    bytes_transferred INTEGER NOT NULL DEFAULT 0
                );
                CREATE INDEX IF NOT EXISTS idx_sync_activities_occurred_at
                    ON sync_activities(occurred_at DESC, id DESC);
                PRAGMA user_version = 4;
                COMMIT;",
            )?;
        }

        if version < 5 {
            self.conn.execute_batch(
                "BEGIN;
                 CREATE TABLE IF NOT EXISTS chat_sessions (
                     id TEXT PRIMARY KEY,
                     workspace TEXT,
                     provider_json TEXT,
                     started_at INTEGER NOT NULL,
                     updated_at INTEGER NOT NULL,
                     parent_session_id TEXT,
                     summary TEXT,
                     compacted_through INTEGER
                 );
                 INSERT OR IGNORE INTO chat_sessions (id, started_at, updated_at)
                 SELECT session_id, MIN(created_at), MAX(created_at) FROM chat_messages GROUP BY session_id;
                 PRAGMA user_version = 5;
                 COMMIT;",
            )?;
        }

        if version < SCHEMA_VERSION {
            let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
            let current: i64 = tx.pragma_query_value(None, "user_version", |row| row.get(0))?;
            if current < SCHEMA_VERSION {
                // Early schema-5 builds shipped before the compaction cursor was added.
                let has_cursor: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM pragma_table_info('chat_sessions')
                                   WHERE name = 'compacted_through')",
                    [],
                    |row| row.get(0),
                )?;
                if !has_cursor {
                    tx.execute(
                        "ALTER TABLE chat_sessions ADD COLUMN compacted_through INTEGER",
                        [],
                    )?;
                }
                tx.pragma_update(None, "user_version", SCHEMA_VERSION)?;
            }
            tx.commit()?;
        }

        Ok(())
    }
}

/// Detect whether `status` crosses any high-load or health anomaly thresholds.
///
/// Returns `Some("event: ...")` describing all active alerts, or `None` when healthy.
pub fn detect_anomaly_note(status: &SystemStatus) -> Option<String> {
    let mut alerts = Vec::new();

    if status.memory.total_bytes > 0 {
        let ram_pct = (status.memory.used_bytes as f64 / status.memory.total_bytes as f64) * 100.0;
        if ram_pct >= 85.0 {
            alerts.push(format!("high ram ({ram_pct:.0}%)"));
        }
    }

    if status.cpu_usage_percent >= 85.0 {
        alerts.push(format!("high cpu ({:.0}%)", status.cpu_usage_percent));
    }

    if let Some(temp) = status.cpu_temp_celsius
        && temp >= 80.0
    {
        alerts.push(format!("cpu hot ({temp:.0}°C)"));
    }

    if status.memory.swap_total_bytes > 0 {
        let swap_pct =
            (status.memory.swap_used_bytes as f64 / status.memory.swap_total_bytes as f64) * 100.0;
        if swap_pct >= 80.0 {
            alerts.push(format!("high swap ({swap_pct:.0}%)"));
        }
    }

    if let Some(ref bat) = status.battery
        && bat.percent <= 15
        && bat.status.eq_ignore_ascii_case("discharging")
    {
        alerts.push(format!("low battery ({}%)", bat.percent));
    }

    if !status.failed_user_units.is_empty() {
        alerts.push(format!("failed units ({})", status.failed_user_units.len()));
    }

    (!alerts.is_empty()).then(|| format!("event: {}", alerts.join(", ")))
}

/// Configurable resource & thermal alert thresholds persisted to `~/.config/cremlyn/alerts.json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertConfig {
    /// CPU usage percentage threshold (`0.0..=100.0`).
    pub cpu_percent: f64,
    /// RAM usage percentage threshold (`0.0..=100.0`).
    pub ram_percent: f64,
    /// CPU package temperature threshold in Celsius.
    pub cpu_temp_c: f64,
    /// Swap usage percentage threshold (`0.0..=100.0`).
    pub swap_percent: f64,
    /// Root/filesystem usage percentage threshold (`0.0..=100.0`).
    pub disk_percent: f64,
    /// GPU temperature threshold in Celsius.
    pub gpu_temp_c: f64,
    /// Emit desktop notifications via `notify-send` when thresholds are crossed.
    pub desktop_notify: bool,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            cpu_percent: 85.0,
            ram_percent: 85.0,
            cpu_temp_c: 80.0,
            swap_percent: 80.0,
            disk_percent: 90.0,
            gpu_temp_c: 85.0,
            desktop_notify: false,
        }
    }
}

/// Single active threshold alert with an optional offending process or mount point.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AlertFinding {
    /// Stable alert category identifier (for cooldown tracking).
    pub kind: &'static str,
    /// Short pill label (e.g. `CPU 94%`).
    pub label: String,
    /// Detailed explanation including current value vs threshold.
    pub detail: String,
    /// Highest-impact offender (process + PID or disk mount), when identifiable.
    pub offender: Option<String>,
}

/// Resolve Cremlyn's XDG alert threshold config path (`~/.config/cremlyn/alerts.json`).
pub fn default_alerts_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("alerts.json");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("alerts.json");
    }
    PathBuf::from("alerts.json")
}

/// Load user alert thresholds from `~/.config/cremlyn/alerts.json`, falling back to defaults.
pub fn load_alert_config() -> AlertConfig {
    load_alert_config_from(&default_alerts_config_path())
}

/// Load user alert thresholds from an explicit JSON file path, falling back to defaults.
pub fn load_alert_config_from(path: &Path) -> AlertConfig {
    let Ok(raw) = fs::read_to_string(path) else {
        return AlertConfig::default();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Save user alert thresholds to `~/.config/cremlyn/alerts.json`.
pub fn save_alert_config(config: &AlertConfig) -> Result<(), CremlynError> {
    save_alert_config_to(&default_alerts_config_path(), config)
}

/// Save user alert thresholds to an explicit JSON file path.
pub fn save_alert_config_to(path: &Path, config: &AlertConfig) -> Result<(), CremlynError> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(config)
        .map_err(|e| CremlynError::System(format!("failed to serialize alert config: {e}")))?;
    fs::write(path, json)?;
    Ok(())
}

/// Resolve Cremlyn's XDG appearance theme config path (`~/.config/cremlyn/theme.txt`).
pub fn default_theme_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("theme.txt");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("theme.txt");
    }
    PathBuf::from("theme.txt")
}

/// Load the persisted theme identifier from `~/.config/cremlyn/theme.txt`, if present.
pub fn load_theme_name() -> Option<String> {
    load_theme_name_from(&default_theme_config_path())
}

/// Load a persisted theme identifier from an explicit path.
pub fn load_theme_name_from(path: &Path) -> Option<String> {
    let raw = fs::read_to_string(path).ok()?;
    let trimmed = raw.trim().to_ascii_lowercase();
    (!trimmed.is_empty()).then_some(trimmed)
}

/// Persist the chosen theme identifier to `~/.config/cremlyn/theme.txt`.
pub fn save_theme_name(theme_id: &str) -> Result<(), CremlynError> {
    save_theme_name_to(&default_theme_config_path(), theme_id)
}

/// Persist a chosen theme identifier to an explicit path.
pub fn save_theme_name_to(path: &Path, theme_id: &str) -> Result<(), CremlynError> {
    let clean = theme_id.trim().to_ascii_lowercase();
    if clean.is_empty()
        || !clean
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err(CremlynError::System(format!(
            "invalid theme identifier: {theme_id}"
        )));
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{clean}\n"))?;
    Ok(())
}

/// Evaluate active threshold alerts against live host status & GPUs, attributing top offenders.
pub fn evaluate_alerts(
    status: &SystemStatus,
    gpus: &[GpuSnapshot],
    cfg: &AlertConfig,
) -> Vec<AlertFinding> {
    let mut findings = Vec::new();

    if f64::from(status.cpu_usage_percent) >= cfg.cpu_percent {
        let offender = status
            .top_memory_processes
            .iter()
            .max_by(|a, b| a.cpu_usage_percent.total_cmp(&b.cpu_usage_percent))
            .map(|p| {
                format!(
                    "{} (PID {}, {:.0}% CPU)",
                    p.name, p.pid, p.cpu_usage_percent
                )
            });
        findings.push(AlertFinding {
            kind: "cpu",
            label: format!("CPU {:.0}%", status.cpu_usage_percent),
            detail: format!(
                "CPU usage {:.1}% >= {:.0}% threshold",
                status.cpu_usage_percent, cfg.cpu_percent
            ),
            offender,
        });
    }

    if status.memory.total_bytes > 0 {
        let ram_pct = (status.memory.used_bytes as f64 / status.memory.total_bytes as f64) * 100.0;
        if ram_pct >= cfg.ram_percent {
            let offender = status
                .top_memory_processes
                .iter()
                .max_by_key(|p| p.memory_bytes)
                .map(|p| {
                    let mib = p.memory_bytes as f64 / (1024.0 * 1024.0);
                    format!("{} (PID {}, {mib:.0} MiB)", p.name, p.pid)
                });
            findings.push(AlertFinding {
                kind: "ram",
                label: format!("RAM {ram_pct:.0}%"),
                detail: format!(
                    "RAM usage {ram_pct:.1}% >= {:.0}% threshold",
                    cfg.ram_percent
                ),
                offender,
            });
        }
    }

    if let Some(temp) = status.cpu_temp_celsius
        && f64::from(temp) >= cfg.cpu_temp_c
    {
        findings.push(AlertFinding {
            kind: "cpu_temp",
            label: format!("CPU {temp:.0}C"),
            detail: format!(
                "CPU temperature {temp:.1} C >= {:.0} C threshold",
                cfg.cpu_temp_c
            ),
            offender: None,
        });
    }

    if status.memory.swap_total_bytes > 0 {
        let swap_pct =
            (status.memory.swap_used_bytes as f64 / status.memory.swap_total_bytes as f64) * 100.0;
        if swap_pct >= cfg.swap_percent {
            findings.push(AlertFinding {
                kind: "swap",
                label: format!("SWAP {swap_pct:.0}%"),
                detail: format!(
                    "Swap usage {swap_pct:.1}% >= {:.0}% threshold",
                    cfg.swap_percent
                ),
                offender: None,
            });
        }
    }

    if let Some((mount, used_pct)) = status
        .disks
        .iter()
        .filter(|d| d.total_bytes > 0)
        .map(|d| {
            let used = d.total_bytes.saturating_sub(d.available_bytes);
            let pct = (used as f64 / d.total_bytes as f64) * 100.0;
            (d.mount_point.as_str(), pct)
        })
        .max_by(|a, b| a.1.total_cmp(&b.1))
        && used_pct >= cfg.disk_percent
    {
        findings.push(AlertFinding {
            kind: "disk",
            label: format!("DISK {used_pct:.0}%"),
            detail: format!(
                "Mount `{mount}` {used_pct:.1}% full >= {:.0}% threshold",
                cfg.disk_percent
            ),
            offender: Some(mount.to_string()),
        });
    }

    if let Some((gpu_name, temp)) = gpus
        .iter()
        .filter_map(|g| g.temp_celsius.map(|t| (g.name.as_str(), t)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        && f64::from(temp) >= cfg.gpu_temp_c
    {
        findings.push(AlertFinding {
            kind: "gpu_temp",
            label: format!("GPU {temp:.0}C"),
            detail: format!(
                "GPU `{gpu_name}` {temp:.1} C >= {:.0} C threshold",
                cfg.gpu_temp_c
            ),
            offender: Some(gpu_name.to_string()),
        });
    }

    if !status.failed_user_units.is_empty() {
        findings.push(AlertFinding {
            kind: "units",
            label: format!("{} UNIT FAIL", status.failed_user_units.len()),
            detail: format!(
                "{} failed systemd user unit(s): {}",
                status.failed_user_units.len(),
                status.failed_user_units.join(", ")
            ),
            offender: status.failed_user_units.first().cloned(),
        });
    }

    findings
}

/// Best-effort desktop notification via `notify-send`; silently ignored if unavailable.
pub fn send_desktop_notification(summary: &str, body: &str) {
    let _ = Command::new("notify-send")
        .args(["--app-name=Cremlyn", "--urgency=normal", summary, body])
        .spawn();
}

/// Resolve Cremlyn's XDG data database path (`~/.local/share/cremlyn/cremlyn.db`).
pub fn default_db_path() -> PathBuf {
    if let Ok(xdg_data) = env::var("XDG_DATA_HOME")
        && !xdg_data.is_empty()
    {
        return PathBuf::from(xdg_data).join("cremlyn").join("cremlyn.db");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("cremlyn")
            .join("cremlyn.db");
    }
    PathBuf::from("cremlyn.db")
}

/// Parse a compact duration string like `30m`, `24h`, `7d`, or `2w` into seconds.
///
/// # Errors
///
/// Returns [`CremlynError::System`] when the value is empty, zero, or uses an unsupported unit.
pub fn parse_window_secs(spec: &str) -> Result<u64, CremlynError> {
    let trimmed = spec.trim();
    if trimmed.len() < 2 {
        return Err(CremlynError::System(format!(
            "invalid duration `{spec}` (expected e.g. 30m, 24h, 7d, 30d)"
        )));
    }
    let (num_part, unit_part) = trimmed.split_at(trimmed.len() - 1);
    let value: u64 = num_part.parse().map_err(|_| {
        CremlynError::System(format!(
            "invalid duration `{spec}` (expected e.g. 30m, 24h, 7d, 30d)"
        ))
    })?;
    if value == 0 {
        return Err(CremlynError::System(String::from(
            "duration must be greater than zero",
        )));
    }
    let multiplier = match unit_part {
        "m" | "M" => 60,
        "h" | "H" => 3_600,
        "d" | "D" => 86_400,
        "w" | "W" => 604_800,
        _ => {
            return Err(CremlynError::System(format!(
                "unsupported duration unit `{unit_part}` (use m, h, d, or w)"
            )));
        }
    };
    Ok(value.saturating_mul(multiplier))
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| u64_to_i64(d.as_secs()))
        .unwrap_or(0)
}

fn u64_to_i64(value: u64) -> i64 {
    i64::try_from(value).unwrap_or(i64::MAX)
}

fn i64_to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

fn row_to_snapshot(row: &rusqlite::Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    let cpu: f64 = row.get(3)?;
    let temp: Option<f64> = row.get(4)?;
    let battery: Option<i64> = row.get(14)?;
    let failed: i64 = row.get(15)?;
    let root_total: Option<i64> = row.get(12)?;
    let root_avail: Option<i64> = row.get(13)?;
    let top_mem: Option<i64> = row.get(17)?;

    Ok(SnapshotRecord {
        id: row.get(0)?,
        captured_at: row.get(1)?,
        hostname: row.get(2)?,
        cpu_usage_percent: cpu as f32,
        cpu_temp_celsius: temp.map(|t| t as f32),
        load_1m: row.get(5)?,
        mem_total_bytes: i64_to_u64(row.get(6)?),
        mem_used_bytes: i64_to_u64(row.get(7)?),
        mem_available_bytes: i64_to_u64(row.get(8)?),
        mem_cached_bytes: i64_to_u64(row.get(9)?),
        swap_total_bytes: i64_to_u64(row.get(10)?),
        swap_used_bytes: i64_to_u64(row.get(11)?),
        root_disk_total_bytes: root_total.map(i64_to_u64),
        root_disk_avail_bytes: root_avail.map(i64_to_u64),
        battery_percent: battery.and_then(|b| u8::try_from(b).ok()),
        failed_user_units_count: usize::try_from(failed).unwrap_or(0),
        top_process_name: row.get(16)?,
        top_process_mem_bytes: top_mem.map(i64_to_u64),
        note: row.get(18)?,
    })
}

fn compute_summary(newest_first: &[SnapshotRecord]) -> HistorySummary {
    let count = newest_first.len();
    if count == 0 {
        return HistorySummary {
            sample_count: 0,
            first_captured_at: None,
            last_captured_at: None,
            avg_cpu_percent: 0.0,
            peak_cpu_percent: 0.0,
            avg_mem_used_bytes: 0,
            peak_mem_used_bytes: 0,
            mem_delta_bytes: None,
            root_disk_used_delta_bytes: None,
        };
    }

    let mut cpu_sum = 0.0f64;
    let mut cpu_peak = 0.0f32;
    let mut mem_sum = 0u128;
    let mut mem_peak = 0u64;

    for row in newest_first {
        cpu_sum += f64::from(row.cpu_usage_percent);
        cpu_peak = cpu_peak.max(row.cpu_usage_percent);
        mem_sum = mem_sum.saturating_add(u128::from(row.mem_used_bytes));
        mem_peak = mem_peak.max(row.mem_used_bytes);
    }

    let newest = &newest_first[0];
    let oldest = &newest_first[count - 1];

    let mem_delta_bytes = (count >= 2)
        .then(|| i128::from(newest.mem_used_bytes) - i128::from(oldest.mem_used_bytes))
        .and_then(|d| i64::try_from(d).ok());

    let root_disk_used_delta_bytes = if count >= 2 {
        match (
            newest.root_disk_total_bytes,
            newest.root_disk_avail_bytes,
            oldest.root_disk_total_bytes,
            oldest.root_disk_avail_bytes,
        ) {
            (Some(nt), Some(na), Some(ot), Some(oa)) => {
                let newest_used = nt.saturating_sub(na);
                let oldest_used = ot.saturating_sub(oa);
                i64::try_from(i128::from(newest_used) - i128::from(oldest_used)).ok()
            }
            _ => None,
        }
    } else {
        None
    };

    HistorySummary {
        sample_count: count,
        first_captured_at: Some(oldest.captured_at),
        last_captured_at: Some(newest.captured_at),
        avg_cpu_percent: (cpu_sum / count as f64) as f32,
        peak_cpu_percent: cpu_peak,
        avg_mem_used_bytes: (mem_sum / count as u128) as u64,
        peak_mem_used_bytes: mem_peak,
        mem_delta_bytes,
        root_disk_used_delta_bytes,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn chat_session_migration_and_fork_preserve_history_without_remote_handles()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        store.record_chat_message("legacy", "user", "Remember cobalt", None, None)?;
        store.record_chat_message(
            "legacy",
            "assistant",
            "I will",
            Some("m"),
            Some("remote-id"),
        )?;
        store
            .conn
            .execute_batch("DROP TABLE chat_sessions; PRAGMA user_version = 4;")?;
        store.configure_and_migrate(false)?;
        let legacy = store
            .get_chat_session("legacy")?
            .ok_or("missing legacy metadata")?;
        assert!(legacy.provider.is_none());
        let id = store.fork_chat_session("legacy", None, None)?;
        let fork = store
            .get_chat_session(&id)?
            .ok_or("missing fork metadata")?;
        assert_eq!(fork.parent_session_id.as_deref(), Some("legacy"));
        let rows = store.load_chat_session(&id, 80)?;
        assert_eq!(rows[0].content, "Remember cobalt");
        assert!(rows.iter().all(|row| row.interaction_id.is_none()));
        assert_eq!(store.load_chat_session("legacy", 80)?.len(), 2);
        Ok(())
    }

    #[test]
    fn early_schema_five_can_resume_and_send_after_upgrade()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        let provider = ProviderSelection::Builtin {
            model: String::from("test-model"),
        };
        store.bind_chat_session("existing", None, &provider)?;
        store.record_chat_message("existing", "user", "Keep this message", None, None)?;
        store.conn.execute_batch(
            "ALTER TABLE chat_sessions DROP COLUMN compacted_through; PRAGMA user_version = 5;",
        )?;

        store.configure_and_migrate(false)?;
        let context = store.chat_context("existing", 1024)?;
        assert_eq!(context.messages[0].1, "Keep this message");
        store.bind_chat_session("new", None, &provider)?;
        assert!(store.chat_context("new", 1024)?.messages.is_empty());
        Ok(())
    }

    use super::*;
    use crate::status::{BatteryStats, DiskStats, LoadAverage, MemoryStats, ProcessInfo};

    fn fake_status(cpu: f32, mem_used_gib: u64, disk_avail_gib: u64) -> SystemStatus {
        const GIB: u64 = 1024 * 1024 * 1024;
        SystemStatus {
            hostname: String::from("fedora-test"),
            os_version: String::from("Fedora Linux 44"),
            kernel_version: String::from("7.3.6"),
            uptime_secs: 3_600,
            load_average: LoadAverage {
                one: 0.5,
                five: 0.4,
                fifteen: 0.3,
            },
            cpu_count: 8,
            cpu_usage_percent: cpu,
            per_core_usage: vec![cpu; 8],
            cpu_temp_celsius: Some(55.0),
            cpu_power: Default::default(),
            thermal_sensors: Vec::new(),
            memory: MemoryStats {
                total_bytes: 8 * GIB,
                used_bytes: mem_used_gib * GIB,
                available_bytes: (8 - mem_used_gib) * GIB,
                cached_bytes: 2 * GIB,
                swap_total_bytes: 8 * GIB,
                swap_used_bytes: GIB,
            },
            zram: None,
            memory_pressure: None,
            cpu_pressure: None,
            io_pressure: None,
            uninterruptible_count: 0,
            disk_io: None,
            battery: Some(BatteryStats {
                percent: 90,
                status: String::from("Discharging"),
                power_watts: Some(10.0),
                health_percent: Some(100),
                cycle_count: Some(55),
                time_remaining_mins: Some(140),
            }),
            network: None,
            net_traffic: None,
            toolchains: Vec::new(),
            root_disk: Some(DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * GIB,
                available_bytes: disk_avail_gib * GIB,
            }),
            disks: Vec::new(),
            listening_ports: Vec::new(),
            containers: Vec::new(),
            failed_user_units: Vec::new(),
            total_process_count: 100,
            top_memory_processes: vec![ProcessInfo {
                pid: 42,
                name: String::from("brave"),
                memory_bytes: GIB,
                cpu_usage_percent: 3.0,
                io_bytes_per_sec: 0,
                cwd: None,
                is_d_state: false,
            }],
        }
    }

    #[test]
    fn record_query_and_prune_compute_expected_trends() -> Result<(), Box<dyn std::error::Error>> {
        const GIB: i64 = 1024 * 1024 * 1024;
        let store = HistoryStore::open_in_memory()?;
        let now = 1_800_000_000i64;

        // 40 days old -> should be pruned when saving a new snapshot with 30-day retention
        let (_, pruned0) = store.record_snapshot_at(
            &fake_status(10.0, 3, 350),
            Some("ancient"),
            30,
            now - 40 * 86_400,
        )?;
        assert_eq!(pruned0, 0);

        // 2 hours ago
        let (_, pruned1) = store.record_snapshot_at(
            &fake_status(20.0, 4, 340),
            Some("before work"),
            30,
            now - 7_200,
        )?;
        assert_eq!(pruned1, 1);

        // Now (RAM grew +2 GiB, disk available dropped 5 GiB -> disk used grew +5 GiB)
        let (latest, pruned2) =
            store.record_snapshot_at(&fake_status(40.0, 6, 335), Some("after build"), 30, now)?;
        assert_eq!(pruned2, 0);
        assert_eq!(latest.note.as_deref(), Some("after build"));

        let report = store.query_history_at(86_400, 10, now)?;
        assert_eq!(report.summary.sample_count, 2);
        assert!((report.summary.avg_cpu_percent - 30.0).abs() < 0.01);
        assert!((report.summary.peak_cpu_percent - 40.0).abs() < 0.01);
        assert_eq!(report.summary.mem_delta_bytes, Some(2 * GIB));
        assert_eq!(report.summary.root_disk_used_delta_bytes, Some(5 * GIB));
        assert_eq!(report.snapshots.len(), 2);
        assert_eq!(report.snapshots[0].note.as_deref(), Some("after build"));
        Ok(())
    }

    #[test]
    fn parse_window_secs_handles_valid_and_invalid_specs() {
        assert_eq!(parse_window_secs("30m").ok(), Some(1_800));
        assert_eq!(parse_window_secs("24h").ok(), Some(86_400));
        assert_eq!(parse_window_secs("7d").ok(), Some(604_800));
        assert_eq!(parse_window_secs("2w").ok(), Some(1_209_600));
        assert!(parse_window_secs("0h").is_err());
        assert!(parse_window_secs("abc").is_err());
        assert!(parse_window_secs("12x").is_err());
    }

    #[test]
    fn auto_snapshot_throttles_baseline_and_captures_anomalies()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        let t0 = 1_800_000_000i64;

        // First healthy sample -> records silent baseline
        let healthy = fake_status(20.0, 4, 340);
        assert!(detect_anomaly_note(&healthy).is_none());
        let first = store.maybe_record_auto_snapshot_at(&healthy, 30, t0)?;
        assert!(matches!(first, AutoSnapshotOutcome::Baseline(_)));

        // Healthy sample 5m later -> skipped (< 15m baseline cooldown)
        let skipped = store.maybe_record_auto_snapshot_at(&healthy, 30, t0 + 300)?;
        assert!(matches!(skipped, AutoSnapshotOutcome::Skipped));

        // High RAM + hot CPU 3m after t0 -> captured immediately (>= 2m event cooldown)
        let mut spike = fake_status(90.0, 7, 340);
        spike.cpu_temp_celsius = Some(84.0);
        let note = detect_anomaly_note(&spike);
        assert!(note.as_deref().is_some_and(|n| n.contains("high ram")
            && n.contains("high cpu")
            && n.contains("cpu hot")));

        let event = store.maybe_record_auto_snapshot_at(&spike, 30, t0 + 180)?;
        assert!(matches!(event, AutoSnapshotOutcome::Event { .. }));

        // Another spike 30s later -> skipped (< 2m event cooldown)
        let throttled = store.maybe_record_auto_snapshot_at(&spike, 30, t0 + 210)?;
        assert!(matches!(throttled, AutoSnapshotOutcome::Skipped));

        // Healthy sample 16m after last capture -> records next baseline
        let next_base = store.maybe_record_auto_snapshot_at(&healthy, 30, t0 + 180 + 960)?;
        assert!(matches!(next_base, AutoSnapshotOutcome::Baseline(_)));

        let hist = store.query_history_at(86_400, 10, t0 + 180 + 960)?;
        assert_eq!(hist.summary.sample_count, 3);
        Ok(())
    }

    #[test]
    fn chat_sessions_list_load_and_delete_cleanly() -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        store.record_chat_message("s-1", "user", "first question", None, None)?;
        store.record_chat_message(
            "s-1",
            "assistant",
            "first answer",
            Some("gemini-3.5-flash-lite"),
            Some("v1_int_1"),
        )?;
        store.record_chat_message("s-2", "user", "second thread", None, None)?;

        let sessions = store.list_chat_sessions(10)?;
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].session_id, "s-2");
        assert_eq!(sessions[0].title, "second thread");
        assert_eq!(sessions[1].session_id, "s-1");
        assert_eq!(sessions[1].message_count, 2);

        let loaded = store.load_chat_session("s-1", 50)?;
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].role, "user");
        assert_eq!(loaded[1].interaction_id.as_deref(), Some("v1_int_1"));

        let removed = store.delete_chat_session("s-1")?;
        assert_eq!(removed, 2);
        assert_eq!(store.list_chat_sessions(10)?.len(), 1);
        Ok(())
    }

    #[test]
    fn sync_activities_persist_and_list_files_in_reverse_chronological_order()
    -> Result<(), Box<dyn std::error::Error>> {
        let store = HistoryStore::open_in_memory()?;
        store.record_sync_activity_at(
            SyncActivityKind::RemotePull,
            "clloo_files",
            Path::new("/home/cee/Documents/clloo_files"),
            "sftp://103.127.99.237/html/pro",
            "Pulled 2 file(s) (48.2 KiB)",
            &[
                String::from("backend/views/template/emailindex.php"),
                String::from("backend/config/main.php"),
            ],
            49_356,
            1_796_300_000,
        )?;
        store.record_sync_activity_at(
            SyncActivityKind::GitCommit,
            "Cremlyn",
            Path::new("/home/cee/Personal.Projects/Cremlyn"),
            "main -> origin/main",
            "[main abc1234] add history overlay",
            &[String::from("crates/cremlyn-cli/src/tui.rs")],
            0,
            1_796_300_300,
        )?;

        let list = store.list_sync_activities(10)?;
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].kind, SyncActivityKind::GitCommit);
        assert_eq!(list[0].project_name, "Cremlyn");
        assert_eq!(list[0].files, vec!["crates/cremlyn-cli/src/tui.rs"]);
        assert_eq!(list[1].kind, SyncActivityKind::RemotePull);
        assert_eq!(list[1].files.len(), 2);
        assert_eq!(list[1].files[0], "backend/views/template/emailindex.php");
        assert_eq!(list[1].bytes_transferred, 49_356);
        Ok(())
    }

    #[test]
    fn alert_config_roundtrips_and_evaluates_top_offenders()
    -> Result<(), Box<dyn std::error::Error>> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let cfg_path = env::temp_dir().join(format!("cremlyn-alerts-{nanos}.json"));

        let custom = AlertConfig {
            cpu_percent: 70.0,
            ram_percent: 60.0,
            disk_percent: 80.0,
            desktop_notify: true,
            ..AlertConfig::default()
        };
        save_alert_config_to(&cfg_path, &custom)?;
        let reloaded = load_alert_config_from(&cfg_path);
        assert_eq!(reloaded, custom);
        let _ = fs::remove_file(&cfg_path);

        let mut st = fake_status(78.0, 6, 40);
        st.top_memory_processes = vec![
            ProcessInfo {
                pid: 4242,
                name: String::from("cargo"),
                memory_bytes: 2 * 1024 * 1024 * 1024,
                cpu_usage_percent: 142.0,
                io_bytes_per_sec: 0,
                cwd: None,
                is_d_state: false,
            },
            ProcessInfo {
                pid: 1001,
                name: String::from("gnome-shell"),
                memory_bytes: 512 * 1024 * 1024,
                cpu_usage_percent: 8.0,
                io_bytes_per_sec: 0,
                cwd: None,
                is_d_state: false,
            },
        ];

        let findings = evaluate_alerts(&st, &[], &reloaded);
        assert!(findings.iter().any(|f| {
            f.kind == "cpu" && f.offender.as_deref().is_some_and(|o| o.contains("cargo"))
        }));
        assert!(findings.iter().any(|f| f.kind == "ram"));
        Ok(())
    }

    #[test]
    fn theme_config_roundtrips_and_rejects_invalid_slugs() -> Result<(), Box<dyn std::error::Error>>
    {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let theme_path = env::temp_dir().join(format!("cremlyn-theme-{nanos}.txt"));

        assert_eq!(load_theme_name_from(&theme_path), None);
        save_theme_name_to(&theme_path, "Midnight")?;
        assert_eq!(
            load_theme_name_from(&theme_path).as_deref(),
            Some("midnight")
        );
        assert!(save_theme_name_to(&theme_path, "../bad path").is_err());

        let _ = fs::remove_file(&theme_path);
        Ok(())
    }
}
