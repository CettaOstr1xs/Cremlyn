//! SFTP / FTP / FTPS unuploaded file detection and confirmation-gated upload.
//!
//! Auto-discovers remote server configurations from:
//! - VS Code SFTP (`.vscode/sftp.json` inside a project)
//! - FileZilla (`~/.config/filezilla/sitemanager.xml`)
//! - Cremlyn's own linked remotes (`~/.config/cremlyn/remotes.json`, `0600` permissions)
//!
//! Credentials are strictly excluded from serialized output structs so secrets never leak
//! into `--json`, SQLite, terminal logs, or AI prompts.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::env;
use std::fmt;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::ToSocketAddrs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rustls::{ClientConfig, RootCertStore};
use serde::{Deserialize, Serialize};
use suppaftp::list::File as FtpListFile;
use suppaftp::types::FileType;
use suppaftp::{RustlsConnector, RustlsFtpStream, Status};

use crate::env::{expand_tilde, load_workspace_roots, scan_workspaces};
use crate::error::CremlynError;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 65-second tolerance accounts for POSIX `ls -l` minute-precision timestamps when sizes match.
const MTIME_TOLERANCE_SECS: i64 = 65;
const MAX_WALK_DEPTH: usize = 12;

const DEFAULT_IGNORE_SEGMENTS: &[&str] = &[
    ".git",
    ".vscode",
    ".idea",
    "target",
    "node_modules",
    ".venv",
    "venv",
    "__pycache__",
    ".next",
    ".nuxt",
    ".gradle",
    "vendor",
    ".cache",
    ".phpunit.cache",
    ".DS_Store",
    "Thumbs.db",
];

/// Supported remote transfer protocols.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RemoteProtocol {
    /// SSH File Transfer Protocol (port 22 by default).
    Sftp,
    /// Plain File Transfer Protocol (port 21 by default).
    Ftp,
    /// Explicit FTP over TLS (port 21 by default).
    Ftps,
}

impl RemoteProtocol {
    /// Short uppercase badge for UI tables.
    pub fn label(self) -> &'static str {
        match self {
            Self::Sftp => "sftp",
            Self::Ftp => "ftp",
            Self::Ftps => "ftps",
        }
    }

    /// Standard default TCP port for this protocol.
    pub fn default_port(self) -> u16 {
        match self {
            Self::Sftp => 22,
            Self::Ftp | Self::Ftps => 21,
        }
    }
}

/// Origin where a remote target configuration was discovered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteSource {
    /// Auto-discovered from `<project>/.vscode/sftp.json`.
    VsCodeSftp,
    /// Imported from `~/.config/filezilla/sitemanager.xml`.
    FileZilla,
    /// Configured or linked directly inside `~/.config/cremlyn/remotes.json`.
    CremlynConfig,
}

impl RemoteSource {
    /// Short human-readable label for UI display.
    pub fn label(self) -> &'static str {
        match self {
            Self::VsCodeSftp => "VS Code SFTP",
            Self::FileZilla => "FileZilla",
            Self::CremlynConfig => "Cremlyn",
        }
    }
}

/// Safe, serializable metadata describing a remote server target (never contains passwords).
#[derive(Debug, Clone, Serialize)]
pub struct RemoteTarget {
    /// Stable identifier for linking and selection.
    pub id: String,
    /// Display name (e.g., FileZilla site name or `host:/remote`).
    pub name: String,
    /// Where this configuration came from.
    pub source: RemoteSource,
    /// Transfer protocol (`sftp`, `ftp`, `ftps`).
    pub protocol: RemoteProtocol,
    /// Remote server hostname or IP.
    pub host: String,
    /// Remote TCP port.
    pub port: u16,
    /// Login username.
    pub username: String,
    /// Remote directory root (normalized with leading `/`, no trailing `/` except `/`).
    pub remote_path: String,
    /// Associated local project directory, if known.
    pub local_path: Option<PathBuf>,
    /// Optional SSH private key path (SFTP only).
    pub private_key_path: Option<PathBuf>,
    /// Extra ignore patterns from `.vscode/sftp.json` or custom config.
    pub ignore_patterns: Vec<String>,
    /// Whether a password was found in the source config (never exposes the password itself).
    pub has_saved_password: bool,
    /// True when authentication requires prompting the user at runtime (e.g. FileZilla master-password crypt).
    pub requires_password_prompt: bool,
}

/// In-memory authentication credentials (intentionally NOT `Serialize` and redacted in `Debug`).
#[derive(Clone, Default)]
pub struct RemoteAuth {
    /// Optional password for SFTP/FTP login.
    pub password: Option<String>,
    /// Optional passphrase for encrypted SSH private key.
    pub passphrase: Option<String>,
}

impl fmt::Debug for RemoteAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RemoteAuth")
            .field("password", &self.password.as_ref().map(|_| "[REDACTED]"))
            .field(
                "passphrase",
                &self.passphrase.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Combined remote target metadata and in-memory credentials.
#[derive(Debug, Clone)]
pub struct ResolvedRemote {
    /// Serializable remote target metadata.
    pub target: RemoteTarget,
    /// In-memory credentials (never serialized).
    pub auth: RemoteAuth,
}

/// Classification of a single file difference between local project and remote server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncItemKind {
    /// Exists on both sides, and the remote server copy is newer (pull before uploading!).
    RemoteNewer,
    /// Present on the remote server, missing locally (pull from server).
    RemoteNew,
    /// Present locally, missing on the remote server (upload to server).
    LocalNew,
    /// Exists on both sides, and the local copy is newer or has a different size (upload to server).
    LocalNewer,
}

/// Single file entry in a [`SyncDiffReport`].
#[derive(Debug, Clone, Serialize)]
pub struct SyncItem {
    /// Forward-slash relative path from project/remote root.
    pub relative_path: String,
    /// Difference category.
    pub kind: SyncItemKind,
    /// Local file size in bytes (when present locally).
    pub local_size: Option<u64>,
    /// Remote file size in bytes (when present remotely).
    pub remote_size: Option<u64>,
    /// Local modified Unix timestamp in seconds.
    pub local_mtime: Option<i64>,
    /// Remote modified Unix timestamp in seconds.
    pub remote_mtime: Option<i64>,
}

/// Read-only comparison report between a local project and a remote SFTP/FTP server.
#[derive(Debug, Clone, Serialize)]
pub struct SyncDiffReport {
    /// Remote target display name.
    pub target_name: String,
    /// Protocol used (`sftp`, `ftp`, `ftps`).
    pub protocol: RemoteProtocol,
    /// Remote host.
    pub host: String,
    /// Remote directory path.
    pub remote_path: String,
    /// Local project root directory.
    pub local_root: PathBuf,
    /// Ordered list of differences (`RemoteNewer`, `RemoteNew`, `LocalNew`, `LocalNewer`).
    pub items: Vec<SyncItem>,
    /// Count of files modified more recently on the remote server.
    pub remote_newer_count: usize,
    /// Count of files present only on the remote server (pull candidates).
    pub remote_new_count: usize,
    /// Count of local files missing on the server (upload candidates).
    pub local_new_count: usize,
    /// Count of local files newer/modified compared to the server (upload candidates).
    pub local_newer_count: usize,
    /// Count of matching unchanged files.
    pub unchanged_count: usize,
    /// Total remote files successfully scanned on the server.
    pub remote_file_count: usize,
    /// Total bytes across `LocalNew` + `LocalNewer` items ready to upload.
    pub upload_bytes: u64,
    /// Total bytes across `RemoteNew` + `RemoteNewer` items ready to pull.
    pub pull_bytes: u64,
}

impl SyncDiffReport {
    /// Total count of local files that have not been uploaded yet (`local_new + local_newer`).
    pub fn pending_upload_count(&self) -> usize {
        self.local_new_count + self.local_newer_count
    }

    /// Total count of remote files newer or missing locally (`remote_new + remote_newer`).
    pub fn pending_pull_count(&self) -> usize {
        self.remote_new_count + self.remote_newer_count
    }

    /// Return a filtered copy containing only items whose `relative_path` is in `selected`,
    /// with counts and transfer byte totals recomputed accurately.
    pub fn filter_paths(&self, selected: &HashSet<String>) -> Self {
        let items: Vec<SyncItem> = self
            .items
            .iter()
            .filter(|i| selected.contains(&i.relative_path))
            .cloned()
            .collect();
        let mut remote_newer_count = 0usize;
        let mut remote_new_count = 0usize;
        let mut local_new_count = 0usize;
        let mut local_newer_count = 0usize;
        let mut upload_bytes = 0u64;
        let mut pull_bytes = 0u64;
        for item in &items {
            match item.kind {
                SyncItemKind::RemoteNewer => {
                    remote_newer_count += 1;
                    pull_bytes = pull_bytes.saturating_add(item.remote_size.unwrap_or(0));
                }
                SyncItemKind::RemoteNew => {
                    remote_new_count += 1;
                    pull_bytes = pull_bytes.saturating_add(item.remote_size.unwrap_or(0));
                }
                SyncItemKind::LocalNew => {
                    local_new_count += 1;
                    upload_bytes = upload_bytes.saturating_add(item.local_size.unwrap_or(0));
                }
                SyncItemKind::LocalNewer => {
                    local_newer_count += 1;
                    upload_bytes = upload_bytes.saturating_add(item.local_size.unwrap_or(0));
                }
            }
        }
        Self {
            target_name: self.target_name.clone(),
            protocol: self.protocol,
            host: self.host.clone(),
            remote_path: self.remote_path.clone(),
            local_root: self.local_root.clone(),
            items,
            remote_newer_count,
            remote_new_count,
            local_new_count,
            local_newer_count,
            unchanged_count: self.unchanged_count,
            remote_file_count: self.remote_file_count,
            upload_bytes,
            pull_bytes,
        }
    }
}

/// Result returned after uploading pending files via [`upload_pending`].
#[derive(Debug, Clone, Serialize)]
pub struct UploadReport {
    /// Number of files successfully uploaded.
    pub uploaded_files: usize,
    /// Total bytes transferred.
    pub uploaded_bytes: u64,
    /// Number of missing remote directories created.
    pub created_dirs: usize,
    /// Non-fatal per-file errors encountered during transfer.
    pub errors: Vec<String>,
    /// Relative paths that succeeded during this upload run.
    #[serde(default)]
    pub uploaded_paths: Vec<String>,
}

/// Result returned after pulling remote changes to local via [`pull_remote_changes`].
#[derive(Debug, Clone, Serialize)]
pub struct PullReport {
    /// Number of files successfully downloaded from server to local.
    pub pulled_files: usize,
    /// Total bytes downloaded.
    pub pulled_bytes: u64,
    /// Number of local parent directories created.
    pub created_dirs: usize,
    /// Non-fatal per-file errors encountered during transfer.
    pub errors: Vec<String>,
    /// Relative paths that succeeded during this pull run.
    #[serde(default)]
    pub pulled_paths: Vec<String>,
}

#[derive(Debug, Clone)]
struct RemoteEntry {
    name: String,
    is_dir: bool,
    is_file: bool,
    size: u64,
    mtime: Option<i64>,
    /// True when POSIX `ls -l` omitted `HH:MM` (files older than 6 months, date-only precision).
    mtime_day_only: bool,
}

/// Simple metadata entry used by the pure diff engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct FileMeta {
    size: u64,
    mtime: Option<i64>,
    /// True when `mtime` only has calendar-day precision (e.g. `Aug 23  2024` from POSIX `ls -l`).
    mtime_day_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct StoredRemoteLink {
    local_path: PathBuf,
    name: String,
    protocol: RemoteProtocol,
    host: String,
    port: u16,
    username: String,
    remote_path: String,
    #[serde(default)]
    private_key_path: Option<PathBuf>,
    #[serde(default)]
    password: Option<String>,
    #[serde(default)]
    ignore_patterns: Vec<String>,
    #[serde(default)]
    source_hint: Option<RemoteSource>,
}

/// Default path for Cremlyn's persisted remote links (`~/.config/cremlyn/remotes.json`).
pub fn default_remotes_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("remotes.json");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("remotes.json");
    }
    PathBuf::from("remotes.json")
}

/// Default FileZilla Site Manager XML path (`~/.config/filezilla/sitemanager.xml`).
pub fn default_filezilla_sitemanager_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("filezilla").join("sitemanager.xml");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("filezilla")
            .join("sitemanager.xml");
    }
    PathBuf::from("sitemanager.xml")
}

/// Discover the primary remote configured for `project_root` (checking `.vscode/sftp.json`,
/// Cremlyn's `remotes.json`, and FileZilla sites with matching `LocalDir`).
pub fn discover_project_remote(project_root: &Path) -> Option<ResolvedRemote> {
    let canonical = fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());

    // 1. Project-local `.vscode/sftp.json`
    let vscode_cfg = canonical.join(".vscode").join("sftp.json");
    if let Ok(raw) = fs::read_to_string(&vscode_cfg)
        && let Some(first) = parse_vscode_sftp_json(&canonical, &raw).into_iter().next()
    {
        return Some(first);
    }

    // 2. Cremlyn persisted remote link (`~/.config/cremlyn/remotes.json`)
    if let Some(linked) = load_cremlyn_remotes()
        .into_iter()
        .find(|r| r.target.local_path.as_deref() == Some(canonical.as_path()))
    {
        return Some(linked);
    }

    // 3. FileZilla site with matching `LocalDir`
    load_filezilla_remotes()
        .into_iter()
        .find(|r| r.target.local_path.as_deref() == Some(canonical.as_path()))
}

/// Discover all remotes across watched projects (`.vscode/sftp.json`), FileZilla Site Manager,
/// and Cremlyn's saved links.
pub fn discover_all_remotes() -> Vec<ResolvedRemote> {
    let mut results = Vec::new();
    let mut seen_ids = HashSet::new();

    // 1. VS Code SFTP configs inside watched workspaces
    let scan = scan_workspaces(&load_workspace_roots(), &[]);
    for project in scan.projects {
        let cfg = project.path.join(".vscode").join("sftp.json");
        if let Ok(raw) = fs::read_to_string(&cfg) {
            for r in parse_vscode_sftp_json(&project.path, &raw) {
                if seen_ids.insert(r.target.id.clone()) {
                    results.push(r);
                }
            }
        }
    }

    // 2. Cremlyn linked remotes
    for r in load_cremlyn_remotes() {
        if seen_ids.insert(r.target.id.clone()) {
            results.push(r);
        }
    }

    // 3. FileZilla saved sites
    for r in load_filezilla_remotes() {
        if seen_ids.insert(r.target.id.clone()) {
            results.push(r);
        }
    }

    results
}

/// Load all saved sites from `~/.config/filezilla/sitemanager.xml`.
pub fn load_filezilla_remotes() -> Vec<ResolvedRemote> {
    let path = default_filezilla_sitemanager_path();
    let Ok(raw) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_filezilla_sitemanager(&raw)
}

/// Save or update a project-to-remote link in `~/.config/cremlyn/remotes.json` (`0600` on Unix).
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::Remote`] if persisting fails.
pub fn save_remote_link(
    local_root: &Path,
    target: &RemoteTarget,
    password: Option<&str>,
) -> Result<(), CremlynError> {
    save_remote_link_to(&default_remotes_config_path(), local_root, target, password)
}

fn save_remote_link_to(
    config_path: &Path,
    local_root: &Path,
    target: &RemoteTarget,
    password: Option<&str>,
) -> Result<(), CremlynError> {
    let canonical = fs::canonicalize(local_root).unwrap_or_else(|_| local_root.to_path_buf());
    let mut links = load_stored_links_from(config_path);
    links.retain(|l| l.local_path != canonical);

    links.push(StoredRemoteLink {
        local_path: canonical,
        name: target.name.clone(),
        protocol: target.protocol,
        host: target.host.clone(),
        port: target.port,
        username: target.username.clone(),
        remote_path: normalize_remote_path(&target.remote_path),
        private_key_path: target.private_key_path.clone(),
        password: password.map(ToString::to_string),
        ignore_patterns: target.ignore_patterns.clone(),
        source_hint: Some(target.source),
    });

    if let Some(parent) = config_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let json = serde_json::to_string_pretty(&links)
        .map_err(|e| CremlynError::Remote(format!("failed to encode remotes config: {e}")))?;
    fs::write(config_path, json)?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(config_path, fs::Permissions::from_mode(0o600));
    }

    Ok(())
}

fn load_cremlyn_remotes() -> Vec<ResolvedRemote> {
    load_cremlyn_remotes_from(&default_remotes_config_path())
}

fn load_cremlyn_remotes_from(config_path: &Path) -> Vec<ResolvedRemote> {
    load_stored_links_from(config_path)
        .into_iter()
        .map(|link| {
            let has_saved_password = link.password.as_deref().is_some_and(|p| !p.is_empty());
            let requires_password_prompt =
                !has_saved_password && link.protocol != RemoteProtocol::Sftp;
            let id = format!(
                "cremlyn:{}:{}:{}:{}",
                link.protocol.label(),
                link.host,
                link.port,
                link.local_path.display()
            );
            ResolvedRemote {
                target: RemoteTarget {
                    id,
                    name: link.name,
                    source: link.source_hint.unwrap_or(RemoteSource::CremlynConfig),
                    protocol: link.protocol,
                    host: link.host,
                    port: link.port,
                    username: link.username,
                    remote_path: normalize_remote_path(&link.remote_path),
                    local_path: Some(link.local_path),
                    private_key_path: link.private_key_path,
                    ignore_patterns: link.ignore_patterns,
                    has_saved_password,
                    requires_password_prompt,
                },
                auth: RemoteAuth {
                    password: link.password,
                    passphrase: None,
                },
            }
        })
        .collect()
}

fn load_stored_links_from(config_path: &Path) -> Vec<StoredRemoteLink> {
    let Ok(raw) = fs::read_to_string(config_path) else {
        return Vec::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

/// Parse a VS Code SFTP `.vscode/sftp.json` file (supporting JSONC comments, trailing commas,
/// `profiles`/`defaultProfile`, `context`, `ignore`, `ignoreFile`, and `.sftpignore`).
pub fn parse_vscode_sftp_json(project_root: &Path, raw: &str) -> Vec<ResolvedRemote> {
    let cleaned = strip_jsonc(raw);
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&cleaned) else {
        return Vec::new();
    };

    let objects: Vec<&serde_json::Value> = match &val {
        serde_json::Value::Object(_) => vec![&val],
        serde_json::Value::Array(arr) => arr.iter().filter(|v| v.is_object()).collect(),
        _ => return Vec::new(),
    };

    let canonical_project =
        fs::canonicalize(project_root).unwrap_or_else(|_| project_root.to_path_buf());
    let mut out = Vec::new();
    for (idx, raw_obj) in objects.into_iter().enumerate() {
        let merged = merge_vscode_default_profile(raw_obj);
        let obj = &merged;

        let Some(host) = obj
            .get("host")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            continue;
        };

        let proto_raw = obj
            .get("protocol")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("sftp")
            .to_ascii_lowercase();
        let secure = obj
            .get("secure")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let protocol = match proto_raw.as_str() {
            "ftp" if secure => RemoteProtocol::Ftps,
            "ftp" => RemoteProtocol::Ftp,
            "ftps" => RemoteProtocol::Ftps,
            _ => RemoteProtocol::Sftp,
        };

        let port = obj
            .get("port")
            .and_then(serde_json::Value::as_u64)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or_else(|| protocol.default_port());

        let username = obj
            .get("username")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let remote_path = normalize_remote_path(
            obj.get("remotePath")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("/"),
        );

        let name = obj
            .get("name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{host}:{remote_path}"));

        let private_key_path = obj
            .get("privateKeyPath")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(expand_tilde);

        let password = obj
            .get("password")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);
        let passphrase = obj
            .get("passphrase")
            .and_then(serde_json::Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string);

        let mut ignore_patterns: Vec<String> = obj
            .get("ignore")
            .and_then(serde_json::Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(serde_json::Value::as_str)
                    .map(ToString::to_string)
                    .collect()
            })
            .unwrap_or_default();

        // Support VS Code SFTP's `"ignoreFile"` (e.g. `".gitignore"` or `".sftpignore"`).
        if let Some(ignore_file) = obj
            .get("ignoreFile")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let path = canonical_project.join(ignore_file);
            ignore_patterns.extend(load_ignore_file_lines(&path));
        }

        // Auto-load `<project>/.sftpignore` if present.
        let sftpignore_path = canonical_project.join(".sftpignore");
        if sftpignore_path.is_file() {
            ignore_patterns.extend(load_ignore_file_lines(&sftpignore_path));
        }

        // Support VS Code SFTP's `"context"` (local subfolder mapped to `remotePath`).
        let effective_local = obj
            .get("context")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "." && *s != "./")
            .map(|ctx| {
                let candidate = canonical_project.join(ctx.trim_start_matches("./"));
                fs::canonicalize(&candidate).unwrap_or(candidate)
            })
            .unwrap_or_else(|| canonical_project.clone());

        let has_saved_password = password.is_some();
        let requires_password_prompt = !has_saved_password && protocol != RemoteProtocol::Sftp;

        let id = format!(
            "vscode:{}:{}:{}:{}",
            effective_local.display(),
            host,
            port,
            idx
        );

        out.push(ResolvedRemote {
            target: RemoteTarget {
                id,
                name,
                source: RemoteSource::VsCodeSftp,
                protocol,
                host: host.to_string(),
                port,
                username,
                remote_path,
                local_path: Some(effective_local),
                private_key_path,
                ignore_patterns,
                has_saved_password,
                requires_password_prompt,
            },
            auth: RemoteAuth {
                password,
                passphrase,
            },
        });
    }

    out
}

/// Merge VS Code SFTP `"profiles"` + `"defaultProfile"` overrides onto the base config object.
fn merge_vscode_default_profile(raw_obj: &serde_json::Value) -> serde_json::Value {
    let Some(base_map) = raw_obj.as_object() else {
        return raw_obj.clone();
    };
    let Some(profiles) = base_map
        .get("profiles")
        .and_then(serde_json::Value::as_object)
    else {
        return raw_obj.clone();
    };
    let profile_obj = base_map
        .get("defaultProfile")
        .and_then(serde_json::Value::as_str)
        .and_then(|name| profiles.get(name))
        .or_else(|| profiles.values().next())
        .and_then(serde_json::Value::as_object);

    let Some(overrides) = profile_obj else {
        return raw_obj.clone();
    };

    let mut merged = base_map.clone();
    for (k, v) in overrides {
        if k == "ignore"
            && let (Some(base_arr), Some(ov_arr)) = (
                merged.get("ignore").and_then(serde_json::Value::as_array),
                v.as_array(),
            )
        {
            let mut combined = base_arr.clone();
            combined.extend(ov_arr.iter().cloned());
            merged.insert(k.clone(), serde_json::Value::Array(combined));
        } else {
            merged.insert(k.clone(), v.clone());
        }
    }
    serde_json::Value::Object(merged)
}

fn load_ignore_file_lines(path: &Path) -> Vec<String> {
    let Ok(content) = fs::read_to_string(path) else {
        return Vec::new();
    };
    content
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .map(ToString::to_string)
        .collect()
}

/// Parse FileZilla's `sitemanager.xml` into [`ResolvedRemote`] entries.
pub fn parse_filezilla_sitemanager(raw: &str) -> Vec<ResolvedRemote> {
    let mut results = Vec::new();
    let mut cursor = raw;
    let mut idx = 0usize;

    while let Some(start) = cursor.find("<Server>") {
        let after_start = &cursor[start + "<Server>".len()..];
        let Some(end) = after_start.find("</Server>") else {
            break;
        };
        let block = &after_start[..end];
        cursor = &after_start[end + "</Server>".len()..];

        let Some(host) = extract_xml_tag(block, "Host").filter(|s| !s.is_empty()) else {
            continue;
        };
        let proto_code = extract_xml_tag(block, "Protocol").unwrap_or_default();
        let protocol = match proto_code.as_str() {
            "1" => RemoteProtocol::Sftp,
            "3" | "4" => RemoteProtocol::Ftps,
            _ => RemoteProtocol::Ftp,
        };
        let port = extract_xml_tag(block, "Port")
            .and_then(|p| p.parse::<u16>().ok())
            .unwrap_or_else(|| protocol.default_port());
        let username = extract_xml_tag(block, "User").unwrap_or_default();
        let remote_path = extract_xml_tag(block, "RemoteDir")
            .map(|r| decode_filezilla_remote_dir(&r))
            .unwrap_or_else(|| String::from("/"));
        let local_path = extract_xml_tag(block, "LocalDir")
            .filter(|s| !s.is_empty())
            .map(|p| {
                let expanded = expand_tilde(&p);
                fs::canonicalize(&expanded).unwrap_or(expanded)
            });
        let name = extract_xml_tag(block, "Name")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("{host}:{remote_path}"));

        let (password, is_crypt) = extract_filezilla_pass(block);
        let has_saved_password = password.is_some();
        let requires_password_prompt =
            is_crypt || (!has_saved_password && protocol != RemoteProtocol::Sftp);

        let id = format!("filezilla:{}:{}:{}:{}", protocol.label(), host, port, idx);
        idx += 1;

        results.push(ResolvedRemote {
            target: RemoteTarget {
                id,
                name,
                source: RemoteSource::FileZilla,
                protocol,
                host,
                port,
                username,
                remote_path,
                local_path,
                private_key_path: None,
                ignore_patterns: Vec::new(),
                has_saved_password,
                requires_password_prompt,
            },
            auth: RemoteAuth {
                password,
                passphrase: None,
            },
        });
    }

    results
}

/// Compare `local_root` against the remote server described by `target` and `auth`.
///
/// # Errors
///
/// Returns [`CremlynError::Remote`] or [`CremlynError::Io`] on network, auth, or filesystem errors.
pub fn diff_remote(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
) -> Result<SyncDiffReport, CremlynError> {
    diff_remote_inner(target, auth, local_root, false)
}

/// Scan every common same-size SFTP file, including files whose metadata matches.
pub fn diff_remote_full(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
) -> Result<SyncDiffReport, CremlynError> {
    diff_remote_inner(target, auth, local_root, true)
}

fn diff_remote_inner(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    full: bool,
) -> Result<SyncDiffReport, CremlynError> {
    let mut canonical_local = fs::canonicalize(local_root)?;
    // Honor VS Code SFTP `"context"` subfolder when configured under `local_root`.
    if target.source == RemoteSource::VsCodeSftp
        && let Some(ref ctx_path) = target.local_path
        && ctx_path.starts_with(&canonical_local)
        && ctx_path.is_dir()
    {
        canonical_local = ctx_path.clone();
    }
    if !canonical_local.is_dir() {
        return Err(CremlynError::Remote(format!(
            "local project path is not a directory: {}",
            canonical_local.display()
        )));
    }

    let local_files = collect_local_files(&canonical_local, &target.ignore_patterns)?;
    let (mut remote_files, ssh_shell_available) = match target.protocol {
        RemoteProtocol::Sftp => list_remote_sftp(target, auth)?,
        RemoteProtocol::Ftp => (list_remote_ftp(target, auth)?, false),
        RemoteProtocol::Ftps => (list_remote_ftps(target, auth)?, false),
    };
    let remote_file_count = remote_files.len();

    // Auto-correct systematic FTP/SFTP server timezone offsets (e.g. +07:00 vs UTC) before diffing.
    adjust_remote_tz_offset(&local_files, &mut remote_files);

    let (mut items, mut unchanged_count) = compute_sync_diff(&local_files, &remote_files);

    if full && target.protocol == RemoteProtocol::Sftp {
        include_matching_metadata_candidates(
            &mut items,
            &local_files,
            &remote_files,
            &mut unchanged_count,
        );
    }
    if !full && target.protocol == RemoteProtocol::Sftp {
        let cache = load_verified_cache(target, &canonical_local);
        apply_verified_cache(
            &canonical_local,
            &mut items,
            &remote_files,
            &cache,
            &mut unchanged_count,
        );
    }

    // Eliminate false `LOC MOD` / `SRV MOD` on identical-size files caused by FTP upload mtime
    // resets or `git checkout` by verifying content equality for same-size mtime-only candidates.
    verify_same_size_diffs(
        target,
        auth,
        &canonical_local,
        ssh_shell_available,
        &mut items,
        &mut unchanged_count,
    );

    let mut remote_newer_count = 0usize;
    let mut remote_new_count = 0usize;
    let mut local_new_count = 0usize;
    let mut local_newer_count = 0usize;
    let mut upload_bytes = 0u64;
    let mut pull_bytes = 0u64;

    for item in &items {
        match item.kind {
            SyncItemKind::RemoteNewer => {
                remote_newer_count += 1;
                pull_bytes = pull_bytes.saturating_add(item.remote_size.unwrap_or(0));
            }
            SyncItemKind::RemoteNew => {
                remote_new_count += 1;
                pull_bytes = pull_bytes.saturating_add(item.remote_size.unwrap_or(0));
            }
            SyncItemKind::LocalNew => {
                local_new_count += 1;
                upload_bytes = upload_bytes.saturating_add(item.local_size.unwrap_or(0));
            }
            SyncItemKind::LocalNewer => {
                local_newer_count += 1;
                upload_bytes = upload_bytes.saturating_add(item.local_size.unwrap_or(0));
            }
        }
    }

    Ok(SyncDiffReport {
        target_name: target.name.clone(),
        protocol: target.protocol,
        host: target.host.clone(),
        remote_path: target.remote_path.clone(),
        local_root: canonical_local,
        items,
        remote_newer_count,
        remote_new_count,
        local_new_count,
        local_newer_count,
        unchanged_count,
        remote_file_count,
        upload_bytes,
        pull_bytes,
    })
}

fn include_matching_metadata_candidates(
    items: &mut Vec<SyncItem>,
    local: &BTreeMap<String, FileMeta>,
    remote: &BTreeMap<String, FileMeta>,
    unchanged: &mut usize,
) {
    let already: HashSet<String> = items
        .iter()
        .map(|item| item.relative_path.clone())
        .collect();
    for (path, local_meta) in local {
        let Some(remote_meta) = remote.get(path) else {
            continue;
        };
        if !already.contains(path) && local_meta.size == remote_meta.size {
            items.push(SyncItem {
                relative_path: path.clone(),
                kind: SyncItemKind::RemoteNewer,
                local_size: Some(local_meta.size),
                remote_size: Some(remote_meta.size),
                local_mtime: local_meta.mtime,
                remote_mtime: remote_meta.mtime,
            });
            *unchanged = unchanged.saturating_sub(1);
        }
    }
}

/// Upload all `LocalNew` and `LocalNewer` entries from `diff` to `target`.
///
/// Never deletes remote files and never overwrites `RemoteNewer` entries.
///
/// # Errors
///
/// Returns [`CremlynError::Remote`] if connecting or authenticating fails.
pub fn upload_pending(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    diff: &SyncDiffReport,
) -> Result<UploadReport, CremlynError> {
    let to_upload: Vec<&SyncItem> = diff
        .items
        .iter()
        .filter(|i| matches!(i.kind, SyncItemKind::LocalNew | SyncItemKind::LocalNewer))
        .collect();

    if to_upload.is_empty() {
        return Ok(UploadReport {
            uploaded_files: 0,
            uploaded_bytes: 0,
            created_dirs: 0,
            errors: Vec::new(),
            uploaded_paths: Vec::new(),
        });
    }

    match target.protocol {
        RemoteProtocol::Sftp => upload_sftp(target, auth, &diff.local_root, &to_upload),
        RemoteProtocol::Ftp => upload_ftp(target, auth, &diff.local_root, &to_upload),
        RemoteProtocol::Ftps => upload_ftps(target, auth, &diff.local_root, &to_upload),
    }
}

/// Download all `RemoteNew` and `RemoteNewer` entries from `target` into `diff.local_root`.
///
/// Never deletes local files.
///
/// # Errors
///
/// Returns [`CremlynError::Remote`] or [`CremlynError::Io`] if connecting or writing fails.
pub fn pull_remote_changes(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    diff: &SyncDiffReport,
) -> Result<PullReport, CremlynError> {
    let to_pull: Vec<&SyncItem> = diff
        .items
        .iter()
        .filter(|i| matches!(i.kind, SyncItemKind::RemoteNew | SyncItemKind::RemoteNewer))
        .collect();

    if to_pull.is_empty() {
        return Ok(PullReport {
            pulled_files: 0,
            pulled_bytes: 0,
            created_dirs: 0,
            errors: Vec::new(),
            pulled_paths: Vec::new(),
        });
    }

    match target.protocol {
        RemoteProtocol::Sftp => pull_sftp(target, auth, &diff.local_root, &to_pull),
        RemoteProtocol::Ftp => pull_ftp(target, auth, &diff.local_root, &to_pull),
        RemoteProtocol::Ftps => pull_ftps(target, auth, &diff.local_root, &to_pull),
    }
}

/// Preview a unified text diff between the local file and remote server copy for one [`SyncItem`].
///
/// Downloads at most 512 KiB into a temporary file (immediately cleaned up) and uses `git diff --no-index`
/// to compute an accurate unified diff. Never modifies any project file.
///
/// # Errors
///
/// Returns [`CremlynError::Remote`] or [`CremlynError::Io`] on network or file read errors.
pub fn preview_remote_file_diff(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    item: &SyncItem,
) -> Result<String, CremlynError> {
    const MAX_PREVIEW_BYTES: u64 = 512 * 1024;
    const MAX_PREVIEW_LINES: usize = 400;

    let size_hint = item.local_size.max(item.remote_size).unwrap_or(0);
    if size_hint > MAX_PREVIEW_BYTES {
        return Ok(format!(
            "File is too large for inline diff preview ({} KiB > 512 KiB limit).\nPath: {}",
            size_hint / 1024,
            item.relative_path
        ));
    }

    let local_path = local_root.join(&item.relative_path);
    match item.kind {
        SyncItemKind::LocalNew => {
            let bytes = fs::read(&local_path)?;
            if is_probably_binary(&bytes) {
                return Ok(format!(
                    "Binary file (new local file, {} bytes): {}",
                    bytes.len(),
                    item.relative_path
                ));
            }
            let text = String::from_utf8_lossy(&bytes);
            Ok(format_single_sided_preview(
                &format!("+++ local/{} (new local file)", item.relative_path),
                '+',
                &text,
                MAX_PREVIEW_LINES,
            ))
        }
        SyncItemKind::RemoteNew => {
            let remote_bytes = fetch_single_remote_bytes(target, auth, &item.relative_path)?;
            if is_probably_binary(&remote_bytes) {
                return Ok(format!(
                    "Binary file (new on server, {} bytes): {}",
                    remote_bytes.len(),
                    item.relative_path
                ));
            }
            let text = String::from_utf8_lossy(&remote_bytes);
            Ok(format_single_sided_preview(
                &format!("+++ remote/{} (new on server)", item.relative_path),
                '+',
                &text,
                MAX_PREVIEW_LINES,
            ))
        }
        SyncItemKind::LocalNewer | SyncItemKind::RemoteNewer => {
            let local_bytes = fs::read(&local_path)?;
            let remote_bytes = fetch_single_remote_bytes(target, auth, &item.relative_path)?;
            if local_bytes == remote_bytes {
                return Ok(format!(
                    "✓ Identical content ({} bytes) — only timestamps differ.",
                    local_bytes.len()
                ));
            }
            if is_probably_binary(&local_bytes) || is_probably_binary(&remote_bytes) {
                return Ok(format!(
                    "Binary files differ (local {} bytes vs remote {} bytes): {}",
                    local_bytes.len(),
                    remote_bytes.len(),
                    item.relative_path
                ));
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let tmp_dir =
                env::temp_dir().join(format!("cremlyn-diff-{}-{nanos}", std::process::id()));
            fs::create_dir_all(&tmp_dir)?;
            let remote_tmp = tmp_dir.join("remote");
            let local_tmp = tmp_dir.join("local");
            fs::write(&remote_tmp, &remote_bytes)?;
            fs::write(&local_tmp, &local_bytes)?;

            let diff_out = Command::new("git")
                .args(["diff", "--no-index", "--no-color", "--unified=3", "--"])
                .arg(&remote_tmp)
                .arg(&local_tmp)
                .env("LC_ALL", "C")
                .output();
            let _ = fs::remove_dir_all(&tmp_dir);

            let output = diff_out
                .map_err(|e| CremlynError::Remote(format!("failed to run git diff: {e}")))?;
            let raw = String::from_utf8_lossy(&output.stdout);
            let mut lines = Vec::new();
            for line in raw.lines() {
                if line.starts_with("diff --git ") || line.starts_with("index ") {
                    continue;
                }
                if line.starts_with("--- ") {
                    lines.push(format!("--- remote/{}", item.relative_path));
                } else if line.starts_with("+++ ") {
                    lines.push(format!("+++ local/{}", item.relative_path));
                } else {
                    lines.push(line.to_string());
                }
                if lines.len() >= MAX_PREVIEW_LINES {
                    lines.push(String::from("... (diff truncated at 400 lines)"));
                    break;
                }
            }
            if lines.is_empty() {
                Ok(String::from("No textual differences detected."))
            } else {
                Ok(lines.join("\n"))
            }
        }
    }
}

fn fetch_single_remote_bytes(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    relative_path: &str,
) -> Result<Vec<u8>, CremlynError> {
    let base = normalize_remote_path(&target.remote_path);
    match target.protocol {
        RemoteProtocol::Sftp => {
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let tmp_file = env::temp_dir().join(format!(
                "cremlyn-sftp-preview-{}-{nanos}",
                std::process::id()
            ));
            let remote_file = join_remote_path(&base, relative_path);
            let qr = sftp_quote(&remote_file)?;
            let ql = sftp_quote(&tmp_file.display().to_string())?;
            let batch = format!("get {qr} {ql}\n");
            let res = run_sftp_batch(target, auth, &batch);
            let bytes = fs::read(&tmp_file);
            let _ = fs::remove_file(&tmp_file);
            res?;
            bytes.map_err(CremlynError::Io)
        }
        RemoteProtocol::Ftp | RemoteProtocol::Ftps => {
            let use_tls = target.protocol == RemoteProtocol::Ftps;
            let mut ftp = connect_ftp(target, auth, use_tls)?;
            let rel_path = Path::new(relative_path);
            let filename = rel_path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .ok_or_else(|| CremlynError::Remote(String::from("invalid remote filename")))?;
            let mut target_dir = base;
            if let Some(parent_rel) = rel_path.parent() {
                for comp in parent_rel.components() {
                    let seg = comp.as_os_str().to_string_lossy();
                    if !seg.is_empty() && seg != "." {
                        target_dir = join_remote_path(&target_dir, &seg);
                    }
                }
            }
            ftp.cwd(&target_dir)
                .map_err(|e| CremlynError::Remote(format!("FTP cwd `{target_dir}` failed: {e}")))?;
            let cursor = ftp
                .retr_as_buffer(&filename)
                .map_err(|e| CremlynError::Remote(format!("FTP download failed: {e}")))?;
            let _ = ftp.quit();
            Ok(cursor.into_inner())
        }
    }
}

fn is_probably_binary(bytes: &[u8]) -> bool {
    bytes.iter().take(8192).any(|&b| b == 0)
}

fn format_single_sided_preview(header: &str, prefix: char, text: &str, max_lines: usize) -> String {
    let mut out = vec![header.to_string(), String::from("@@ new file @@")];
    for (idx, line) in text.lines().enumerate() {
        if idx >= max_lines {
            out.push(format!("... (truncated at {max_lines} lines)"));
            break;
        }
        out.push(format!("{prefix}{line}"));
    }
    out.join("\n")
}

/// Check whether `relative_path` matches Cremlyn's default or custom remote ignore rules.
pub fn matches_remote_ignore(relative_path: &str, custom_patterns: &[String]) -> bool {
    is_ignored_rel_path(relative_path, custom_patterns)
}

/// Append a glob/path ignore pattern to `<local_root>/.vscode/sftp.json` (inside its `"ignore"`
/// array when present) or `<local_root>/.sftpignore`, returning the path of the updated file.
///
/// # Errors
///
/// Returns [`CremlynError::Remote`] or [`CremlynError::Io`] if the pattern is empty or writing fails.
pub fn add_remote_ignore_pattern(
    local_root: &Path,
    pattern: &str,
) -> Result<PathBuf, CremlynError> {
    let pat = pattern.trim();
    if pat.is_empty() || pat.contains('\n') || pat.contains('\r') {
        return Err(CremlynError::Remote(String::from("invalid ignore pattern")));
    }

    let vscode_cfg = local_root.join(".vscode").join("sftp.json");
    if vscode_cfg.is_file() {
        let raw = fs::read_to_string(&vscode_cfg)?;
        if let Some(updated) = insert_pattern_into_sftp_json(&raw, pat) {
            fs::write(&vscode_cfg, updated)?;
            return Ok(vscode_cfg);
        }
    }

    let ignore_file = local_root.join(".sftpignore");
    let existing = fs::read_to_string(&ignore_file).unwrap_or_default();
    if existing.lines().any(|l| l.trim() == pat) {
        return Ok(ignore_file);
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(pat);
    next.push('\n');
    fs::write(&ignore_file, next)?;
    Ok(ignore_file)
}

fn insert_pattern_into_sftp_json(raw: &str, pattern: &str) -> Option<String> {
    let key_pos = raw.find("\"ignore\"")?;
    let after_key = &raw[key_pos + "\"ignore\"".len()..];
    let bracket_rel = after_key.find('[')?;
    let open_idx = key_pos + "\"ignore\"".len() + bracket_rel;

    // Locate matching closing `]` while skipping JSON string literals.
    let bytes = raw.as_bytes();
    let mut i = open_idx + 1;
    let mut in_str = false;
    let mut escaped = false;
    let mut close_idx = None;
    while i < bytes.len() {
        let b = bytes[i];
        if in_str {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_str = false;
            }
        } else if b == b'"' {
            in_str = true;
        } else if b == b']' {
            close_idx = Some(i);
            break;
        }
        i += 1;
    }
    let close_idx = close_idx?;

    let quoted_pat = serde_json::to_string(pattern).ok()?;
    let inner = &raw[open_idx + 1..close_idx];
    if inner.contains(&quoted_pat) {
        return Some(raw.to_string());
    }

    // Detect indentation from the closing bracket line or existing entries.
    let close_line_start = raw[..close_idx].rfind('\n').map_or(0, |p| p + 1);
    let close_indent: String = raw[close_line_start..close_idx]
        .chars()
        .take_while(|c| *c == ' ' || *c == '\t')
        .collect();
    let entry_indent = format!("{close_indent}    ");

    let trimmed_inner = inner.trim_end();
    let prefix_end = open_idx + 1 + trimmed_inner.len();
    let needs_comma = !trimmed_inner.is_empty() && !trimmed_inner.ends_with(',');

    let mut out = String::with_capacity(raw.len() + quoted_pat.len() + 24);
    out.push_str(&raw[..prefix_end]);
    if needs_comma {
        out.push(',');
    }
    out.push('\n');
    out.push_str(&entry_indent);
    out.push_str(&quoted_pat);
    out.push('\n');
    out.push_str(&close_indent);
    out.push_str(&raw[close_idx..]);
    Some(out)
}

// ---------------------------------------------------------------------------
// SFTP driver (native OpenSSH `/usr/bin/sftp` batch mode — zero C builds,
// supports ~/.ssh/config, ssh-agent, SSH keys, and memory-only SSH_ASKPASS)
// ---------------------------------------------------------------------------

struct AskpassGuard {
    path: PathBuf,
}

impl AskpassGuard {
    fn create() -> Result<Self, CremlynError> {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let path =
            env::temp_dir().join(format!("cremlyn-askpass-{}-{nanos}.sh", std::process::id()));
        // Secret is passed only via env var `CREMLYN_SFTP_SECRET`, never written to disk.
        let script = "#!/bin/sh\nprintf '%s\\n' \"$CREMLYN_SFTP_SECRET\"\n";
        fs::write(&path, script)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700))?;
        }
        Ok(Self { path })
    }
}

impl Drop for AskpassGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn sftp_quote(path: &str) -> Result<String, CremlynError> {
    if path.contains('\n') || path.contains('\r') || path.contains('\0') {
        return Err(CremlynError::Remote(String::from(
            "path contains invalid control characters for SFTP batch mode",
        )));
    }
    let escaped = path.replace('\\', "\\\\").replace('"', "\\\"");
    Ok(format!("\"{escaped}\""))
}

fn sh_single_quote(s: &str) -> Result<String, CremlynError> {
    if s.contains('\0') || s.contains('\n') || s.contains('\r') {
        return Err(CremlynError::Remote(String::from(
            "path contains invalid control characters",
        )));
    }
    Ok(format!("'{}'", s.replace('\'', "'\\''")))
}

/// Fast single-round-trip remote tree scan over SSH (`find ... -printf '%T@ %s %P\n'`).
///
/// Returns `Some(files)` when the server allows SSH exec with GNU `find`, scanning thousands of
/// files in ~0.5-1.5s with a single handshake. Returns `None` on SFTP-only chroots or non-GNU
/// `find` so the caller seamlessly falls back to SFTP batch mode.
fn try_list_remote_ssh_find(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    base: &str,
) -> Option<BTreeMap<String, FileMeta>> {
    let secret = auth.password.as_deref().or(auth.passphrase.as_deref());
    let _guard = if secret.is_some() {
        AskpassGuard::create().ok()?
    } else {
        // Only hold a dummy None when key/agent auth is used
        return run_ssh_find_cmd(target, None, None, base);
    };
    run_ssh_find_cmd(target, secret, Some(&_guard.path), base)
}

fn run_ssh_find_cmd(
    target: &RemoteTarget,
    secret: Option<&str>,
    askpass_path: Option<&Path>,
    base: &str,
) -> Option<BTreeMap<String, FileMeta>> {
    let quoted_base = sh_single_quote(base).ok()?;
    let mut prune_names: Vec<String> = DEFAULT_IGNORE_SEGMENTS
        .iter()
        .map(|s| (*s).to_string())
        .collect();
    for pat in &target.ignore_patterns {
        if let Some(seg) = extract_simple_prune_segment(pat)
            && !prune_names.contains(&seg)
        {
            prune_names.push(seg);
        }
    }
    let prune_expr = prune_names
        .iter()
        .map(|seg| format!("-name '{seg}'"))
        .collect::<Vec<_>>()
        .join(" -o ");
    // `-H` follows symlinks on the root `base` itself (common on cPanel/deploy targets).
    let remote_cmd = format!(
        "find -H {quoted_base} -maxdepth {MAX_WALK_DEPTH} \\( {prune_expr} \\) -prune -o -type f -printf '%T@ %s %P\\n'"
    );

    let mut cmd = Command::new("ssh");
    cmd.env("TZ", "UTC").env("LC_ALL", "C");
    cmd.args([
        "-p",
        &target.port.to_string(),
        "-o",
        "ConnectTimeout=15",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-T",
    ]);

    if let Some(ref key_path) = target.private_key_path
        && key_path.is_file()
    {
        cmd.arg("-i").arg(key_path);
    }

    if let (Some(sec), Some(ap)) = (secret, askpass_path) {
        cmd.args(["-o", "BatchMode=no"]);
        cmd.env("SSH_ASKPASS", ap);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("CREMLYN_SFTP_SECRET", sec);
        cmd.env("DISPLAY", ":0");
    } else {
        cmd.args(["-o", "BatchMode=yes"]);
    }

    let destination = if target.username.is_empty() {
        target.host.clone()
    } else {
        format!("{}@{}", target.username, target.host)
    };
    cmd.arg(destination).arg(remote_cmd);
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let output = cmd.output().ok()?;
    if !output.status.success() {
        return None;
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut files = BTreeMap::new();

    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let (rel, meta) = parse_find_printf_line(line)?;
        if !is_ignored_rel_path(&rel, &target.ignore_patterns) {
            files.insert(rel, meta);
        }
    }

    // If `find` returned 0 files (e.g. unexpected chroot/symlink behavior), double-check via SFTP.
    if files.is_empty() {
        return None;
    }
    Some(files)
}

/// Extract a safe literal single-segment directory name for server-side `find -prune`.
fn extract_simple_prune_segment(raw: &str) -> Option<String> {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed.starts_with('!') || trimmed.contains('{') {
        return None;
    }
    let stripped = trimmed
        .trim_start_matches("**/")
        .trim_end_matches("/**")
        .trim_end_matches('/');
    if stripped.is_empty()
        || stripped.contains('/')
        || stripped.contains('*')
        || stripped.contains('?')
        || stripped.contains('[')
    {
        return None;
    }
    if stripped
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
    {
        Some(stripped.to_string())
    } else {
        None
    }
}

fn parse_find_printf_line(line: &str) -> Option<(String, FileMeta)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let (mtime_tok, rest) = trimmed.split_once(' ')?;
    let (size_tok, rel_raw) = rest.split_once(' ')?;
    let mtime = mtime_tok.split('.').next()?.parse::<i64>().ok();
    let size = size_tok.parse::<u64>().ok()?;
    let rel = rel_raw.trim_start_matches("./").trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    Some((
        rel.to_string(),
        FileMeta {
            size,
            mtime,
            mtime_day_only: false,
        },
    ))
}

struct ControlSocketGuard {
    path: PathBuf,
    destination: String,
    port: u16,
}

impl Drop for ControlSocketGuard {
    fn drop(&mut self) {
        let _ = Command::new("ssh")
            .args([
                "-S",
                &self.path.display().to_string(),
                "-p",
                &self.port.to_string(),
                "-O",
                "exit",
                &self.destination,
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let _ = fs::remove_file(&self.path);
    }
}

fn run_sftp_batch(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    batch_commands: &str,
) -> Result<String, CremlynError> {
    run_sftp_batch_with_ctl(target, auth, batch_commands, None)
}

fn run_sftp_batch_with_ctl(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    batch_commands: &str,
    ctl_path: Option<&Path>,
) -> Result<String, CremlynError> {
    let secret = auth.password.as_deref().or(auth.passphrase.as_deref());
    let _guard = if secret.is_some() {
        Some(AskpassGuard::create()?)
    } else {
        None
    };

    let mut cmd = Command::new("sftp");
    // Force UTC and POSIX C locale so `ls -ln` timestamps are deterministic English UTC.
    cmd.env("TZ", "UTC").env("LC_ALL", "C");
    cmd.args([
        "-b",
        "-",
        "-P",
        &target.port.to_string(),
        "-o",
        "ConnectTimeout=15",
        "-o",
        "StrictHostKeyChecking=accept-new",
    ]);

    if let Some(ctl) = ctl_path {
        cmd.args([
            "-o",
            "ControlMaster=auto",
            "-o",
            &format!("ControlPath={}", ctl.display()),
            "-o",
            "ControlPersist=20",
        ]);
    }

    if let Some(ref key_path) = target.private_key_path
        && key_path.is_file()
    {
        cmd.arg("-i").arg(key_path);
    }

    if let (Some(sec), Some(guard)) = (secret, _guard.as_ref()) {
        cmd.args(["-o", "BatchMode=no"]);
        cmd.env("SSH_ASKPASS", &guard.path);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("CREMLYN_SFTP_SECRET", sec);
        // Ensure OpenSSH does not try to open /dev/tty instead of SSH_ASKPASS.
        cmd.env("DISPLAY", ":0");
    } else {
        cmd.args(["-o", "BatchMode=yes"]);
    }

    let destination = if target.username.is_empty() {
        target.host.clone()
    } else {
        format!("{}@{}", target.username, target.host)
    };
    cmd.arg(destination);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| CremlynError::Remote(format!("failed to launch `sftp`: {e}")))?;

    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(batch_commands.as_bytes())?;
    }

    let output = child.wait_with_output()?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        let detail = if stderr.is_empty() {
            format!("exit status {}", output.status)
        } else {
            stderr
        };
        return Err(CremlynError::Remote(format!(
            "SFTP failed for {}:{}: {detail}",
            target.host, target.port
        )));
    }

    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn list_remote_sftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
) -> Result<(BTreeMap<String, FileMeta>, bool), CremlynError> {
    let base = normalize_remote_path(&target.remote_path);

    // Fast path: 1 single SSH round-trip using GNU `find -printf` (~10-30x faster!).
    if let Some(files) = try_list_remote_ssh_find(target, auth, &base) {
        return Ok((files, true));
    }

    // Fallback for SFTP-only chroots: reuse one SSH ControlMaster socket across all BFS depths.
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let ctl_path = env::temp_dir().join(format!("cremlyn-sftp-ctl-{}-{nanos}", std::process::id()));
    let destination = if target.username.is_empty() {
        target.host.clone()
    } else {
        format!("{}@{}", target.username, target.host)
    };
    let _ctl_guard = ControlSocketGuard {
        path: ctl_path.clone(),
        destination,
        port: target.port,
    };

    type SftpFrontierItem = (String, String, usize);
    let mut files = BTreeMap::new();
    let mut frontier: Vec<SftpFrontierItem> = vec![(base, String::new(), 0)];
    let now = current_unix_secs();
    // Stay under OpenSSH's default `MaxSessions 10` while multiplexing over one ControlMaster socket.
    const MAX_SFTP_WORKERS: usize = 6;

    while !frontier.is_empty() {
        let worker_count = if frontier.len() <= 2 {
            1
        } else {
            frontier.len().min(MAX_SFTP_WORKERS)
        };
        let chunk_size = frontier.len().div_ceil(worker_count);
        let mut chunks: Vec<Vec<SftpFrontierItem>> = Vec::with_capacity(worker_count);
        let mut iter = frontier.into_iter();
        while chunks.len() < worker_count {
            let chunk: Vec<_> = iter.by_ref().take(chunk_size).collect();
            if chunk.is_empty() {
                break;
            }
            chunks.push(chunk);
        }

        // Build per-worker `-ls -lan <dir>` batches (1 round-trip per dir, includes dotfiles).
        let mut jobs: Vec<(Vec<SftpFrontierItem>, String)> = Vec::with_capacity(chunks.len());
        for chunk in chunks {
            let mut batch = String::new();
            for (remote_dir, _, depth) in &chunk {
                let quoted = sftp_quote(remote_dir)?;
                if *depth == 0 {
                    batch.push_str(&format!("ls -lan {quoted}\n"));
                } else {
                    batch.push_str(&format!("-ls -lan {quoted}\n"));
                }
            }
            jobs.push((chunk, batch));
        }

        let job_results: Vec<Result<(Vec<SftpFrontierItem>, String), CremlynError>> =
            if jobs.len() == 1 {
                let Some((chunk, batch)) = jobs.into_iter().next() else {
                    break;
                };
                vec![
                    run_sftp_batch_with_ctl(target, auth, &batch, Some(&ctl_path))
                        .map(|stdout| (chunk, stdout)),
                ]
            } else {
                thread::scope(|scope| {
                    let handles: Vec<_> = jobs
                        .into_iter()
                        .map(|(chunk, batch)| {
                            let ctl_ref = &ctl_path;
                            scope.spawn(move || {
                                run_sftp_batch_with_ctl(target, auth, &batch, Some(ctl_ref))
                                    .map(|stdout| (chunk, stdout))
                            })
                        })
                        .collect();
                    handles
                        .into_iter()
                        .map(|h| {
                            h.join().unwrap_or_else(|_| {
                                Err(CremlynError::Remote(String::from("SFTP worker panicked")))
                            })
                        })
                        .collect()
                })
            };

        let mut next_frontier = Vec::new();
        for res in job_results {
            let (chunk, stdout) = res?;
            let sections = split_sftp_ls_sections(&stdout);

            for (idx, (remote_dir, rel_prefix, depth)) in chunk.into_iter().enumerate() {
                if depth > MAX_WALK_DEPTH {
                    continue;
                }
                let Some(lines) = sections.get(idx) else {
                    continue;
                };
                let mut parsed_any = false;
                let mut sample_unparsed: Option<&str> = None;

                for line in lines {
                    let Some(entry) = parse_posix_ls_line(line, &remote_dir, now) else {
                        if sample_unparsed.is_none()
                            && !line.trim().is_empty()
                            && !line.trim_start().starts_with("total ")
                        {
                            sample_unparsed = Some(line.trim());
                        }
                        continue;
                    };
                    parsed_any = true;
                    if entry.name == "." || entry.name == ".." {
                        continue;
                    }
                    let rel = if rel_prefix.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{rel_prefix}/{}", entry.name)
                    };
                    if is_ignored_rel_path(&rel, &target.ignore_patterns) {
                        continue;
                    }
                    if entry.is_dir {
                        if depth < MAX_WALK_DEPTH {
                            next_frontier.push((
                                join_remote_path(&remote_dir, &entry.name),
                                rel,
                                depth + 1,
                            ));
                        }
                    } else if entry.is_file {
                        files.insert(
                            rel,
                            FileMeta {
                                size: entry.size,
                                mtime: entry.mtime,
                                mtime_day_only: entry.mtime_day_only,
                            },
                        );
                    }
                }

                if depth == 0
                    && !parsed_any
                    && let Some(sample) = sample_unparsed
                {
                    return Err(CremlynError::Remote(format!(
                        "unable to parse SFTP directory listing in `{remote_dir}` (sample: `{sample}`)"
                    )));
                }
            }
        }

        frontier = next_frontier;
    }

    Ok((files, false))
}

/// Split OpenSSH `sftp -b -` stdout into per-`ls` command sections (ignoring `cd` echo lines).
fn split_sftp_ls_sections(stdout: &str) -> Vec<Vec<String>> {
    let mut sections: Vec<Vec<String>> = Vec::new();
    let mut capturing = false;

    for line in stdout.lines() {
        let trimmed = line.trim();
        if let Some(after_prompt) = trimmed.strip_prefix("sftp>") {
            let cmd = after_prompt.trim().trim_start_matches('-');
            if cmd.starts_with("ls") {
                sections.push(Vec::new());
                capturing = true;
            } else {
                capturing = false;
            }
            continue;
        }
        if !capturing || trimmed.is_empty() {
            continue;
        }
        if let Some(current) = sections.last_mut() {
            current.push(line.to_string());
        }
    }
    sections
}

fn pull_sftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<PullReport, CremlynError> {
    let base = normalize_remote_path(&target.remote_path);
    let mut created_dirs = 0usize;
    let mut batch = String::new();
    let mut expected_files: Vec<(PathBuf, String)> = Vec::new();
    let mut errors = Vec::new();

    for item in items {
        let local_path = local_root.join(&item.relative_path);
        if let Some(parent) = local_path.parent()
            && !parent.exists()
        {
            match fs::create_dir_all(parent) {
                Ok(()) => created_dirs += 1,
                Err(err) => {
                    errors.push(format!(
                        "{}: local mkdir failed ({err})",
                        item.relative_path
                    ));
                    continue;
                }
            }
        }
        let remote_file = join_remote_path(&base, &item.relative_path);
        let q_remote = sftp_quote(&remote_file)?;
        let q_local = sftp_quote(&local_path.display().to_string())?;
        batch.push_str(&format!("get -p {q_remote} {q_local}\n"));
        expected_files.push((local_path, item.relative_path.clone()));
    }

    if !expected_files.is_empty() {
        run_sftp_batch(target, auth, &batch)?;
    }

    let mut pulled_files = 0usize;
    let mut pulled_bytes = 0u64;
    let mut pulled_paths = Vec::new();
    for (local_path, rel) in expected_files {
        match fs::metadata(&local_path) {
            Ok(meta) => {
                pulled_files += 1;
                pulled_bytes = pulled_bytes.saturating_add(meta.len());
                pulled_paths.push(rel);
            }
            Err(err) => errors.push(format!("{rel}: not downloaded ({err})")),
        }
    }

    Ok(PullReport {
        pulled_files,
        pulled_bytes,
        created_dirs,
        errors,
        pulled_paths,
    })
}

fn upload_sftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<UploadReport, CremlynError> {
    let base = normalize_remote_path(&target.remote_path);
    let mut ensured_dirs = HashSet::new();
    let mut created_dirs = 0usize;
    let mut batch = String::new();
    let mut uploaded_files = 0usize;
    let mut uploaded_bytes = 0u64;
    let mut uploaded_paths = Vec::new();
    let mut errors = Vec::new();

    for item in items {
        let local_path = local_root.join(&item.relative_path);
        if !local_path.is_file() {
            errors.push(format!("{}: local file missing", item.relative_path));
            continue;
        }
        if let Some(parent_rel) = Path::new(&item.relative_path).parent() {
            let mut cur_remote = base.clone();
            for comp in parent_rel.components() {
                let seg = comp.as_os_str().to_string_lossy();
                if seg.is_empty() || seg == "." {
                    continue;
                }
                cur_remote = join_remote_path(&cur_remote, &seg);
                if ensured_dirs.insert(cur_remote.clone()) {
                    let q = sftp_quote(&cur_remote)?;
                    batch.push_str(&format!("-mkdir {q}\n"));
                    created_dirs += 1;
                }
            }
        }

        let remote_file = join_remote_path(&base, &item.relative_path);
        let q_local = sftp_quote(&local_path.display().to_string())?;
        let q_remote = sftp_quote(&remote_file)?;
        batch.push_str(&format!("put -p {q_local} {q_remote}\n"));
        uploaded_files += 1;
        uploaded_bytes = uploaded_bytes.saturating_add(item.local_size.unwrap_or(0));
        uploaded_paths.push(item.relative_path.clone());
    }

    if uploaded_files > 0 {
        run_sftp_batch(target, auth, &batch)?;
    }

    Ok(UploadReport {
        uploaded_files,
        uploaded_bytes,
        created_dirs,
        errors,
        uploaded_paths,
    })
}

// ---------------------------------------------------------------------------
// FTP & FTPS driver (suppaftp)
// ---------------------------------------------------------------------------

fn build_rustls_connector() -> RustlsConnector {
    let mut root_store = RootCertStore::empty();
    root_store.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let config = ClientConfig::builder()
        .with_root_certificates(root_store)
        .with_no_client_auth();
    RustlsConnector::from(Arc::new(config))
}

fn connect_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    use_tls: bool,
) -> Result<RustlsFtpStream, CremlynError> {
    let addr = resolve_socket_addr(&target.host, target.port)?;
    let ftp = RustlsFtpStream::connect_timeout(addr, CONNECT_TIMEOUT)
        .map_err(|e| CremlynError::Remote(format!("FTP connect failed: {e}")))?;
    let mut stream = if use_tls {
        ftp.into_secure(build_rustls_connector(), &target.host)
            .map_err(|e| CremlynError::Remote(format!("FTPS TLS upgrade failed: {e}")))?
    } else {
        ftp
    };
    let pass = auth.password.as_deref().unwrap_or("");
    stream.login(target.username.as_str(), pass).map_err(|e| {
        CremlynError::Remote(format!("FTP login failed for {}: {e}", target.username))
    })?;
    let _ = stream.transfer_type(FileType::Binary);
    Ok(stream)
}

fn list_remote_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
) -> Result<BTreeMap<String, FileMeta>, CremlynError> {
    list_remote_ftp_parallel(target, auth, false)
}

fn list_remote_ftps(
    target: &RemoteTarget,
    auth: &RemoteAuth,
) -> Result<BTreeMap<String, FileMeta>, CremlynError> {
    list_remote_ftp_parallel(target, auth, true)
}

/// Fast FTP/FTPS directory scanner: probes `MLSD` support once on depth 0 and fans out
/// subdirectories across up to 3 parallel FTP worker connections (falling back to 1 cleanly
/// if the server limits concurrent logins).
fn list_remote_ftp_parallel(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    use_tls: bool,
) -> Result<BTreeMap<String, FileMeta>, CremlynError> {
    let mut primary = connect_ftp(target, auth, use_tls)?;
    let base = normalize_remote_path(&target.remote_path);
    let effective_base = if primary.cwd(&base).is_ok() {
        base
    } else if base != "/" {
        let relative = base.trim_start_matches('/');
        if primary.cwd(relative).is_ok() {
            primary.pwd().unwrap_or(base)
        } else {
            let _ = primary.quit();
            return Err(CremlynError::Remote(format!(
                "unable to open remote FTP directory `{base}`"
            )));
        }
    } else {
        let _ = primary.quit();
        return Err(CremlynError::Remote(format!(
            "unable to open remote FTP directory `{base}`"
        )));
    };

    let now = current_unix_secs();
    let mut mlsd_supported: Option<bool> = None;
    let root_entries =
        list_ftp_entries(&mut primary, &effective_base, 0, now, &mut mlsd_supported)?;

    let mut files = BTreeMap::new();
    let mut initial_queue: VecDeque<(String, String, usize)> = VecDeque::new();

    for entry in root_entries {
        if entry.name == "." || entry.name == ".." {
            continue;
        }
        if is_ignored_rel_path(&entry.name, &target.ignore_patterns) {
            continue;
        }
        if entry.is_dir {
            initial_queue.push_back((
                join_remote_path(&effective_base, &entry.name),
                entry.name,
                1,
            ));
        } else if entry.is_file {
            files.insert(
                entry.name,
                FileMeta {
                    size: entry.size,
                    mtime: entry.mtime,
                    mtime_day_only: entry.mtime_day_only,
                },
            );
        }
    }

    if initial_queue.is_empty() {
        let _ = primary.quit();
        return Ok(files);
    }

    // Small directory count: keep everything on the already-open primary connection.
    if initial_queue.len() < 3 {
        let mut mlsd_flag = mlsd_supported;
        while let Some((dir, rel_prefix, depth)) = initial_queue.pop_front() {
            if depth > MAX_WALK_DEPTH {
                continue;
            }
            if primary.cwd(&dir).is_err() {
                continue;
            }
            let Ok(entries) = list_ftp_entries(&mut primary, &dir, depth, now, &mut mlsd_flag)
            else {
                continue;
            };
            for entry in entries {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                let rel = format!("{rel_prefix}/{}", entry.name);
                if is_ignored_rel_path(&rel, &target.ignore_patterns) {
                    continue;
                }
                if entry.is_dir {
                    if depth < MAX_WALK_DEPTH {
                        initial_queue.push_back((
                            join_remote_path(&dir, &entry.name),
                            rel,
                            depth + 1,
                        ));
                    }
                } else if entry.is_file {
                    files.insert(
                        rel,
                        FileMeta {
                            size: entry.size,
                            mtime: entry.mtime,
                            mtime_day_only: entry.mtime_day_only,
                        },
                    );
                }
            }
        }
        let _ = primary.quit();
        return Ok(files);
    }

    // Parallel BFS across up to 3 connections (primary + up to 2 helper connections).
    let extra_workers = initial_queue.len().min(3) - 1;
    let queue = Arc::new(Mutex::new(initial_queue));
    let shared_files = Arc::new(Mutex::new(files));
    let active_workers = Arc::new(Mutex::new(0usize));

    let mut handles = Vec::new();
    for _ in 0..extra_workers {
        let t = target.clone();
        let a = auth.clone();
        let q = Arc::clone(&queue);
        let f = Arc::clone(&shared_files);
        let active = Arc::clone(&active_workers);
        handles.push(thread::spawn(move || {
            // If server enforces a strict 1-connection limit, gracefully exit this helper.
            let Ok(mut conn) = connect_ftp(&t, &a, use_tls) else {
                return;
            };
            drain_ftp_queue(
                &mut conn,
                &t.ignore_patterns,
                now,
                mlsd_supported,
                &q,
                &f,
                &active,
            );
            let _ = conn.quit();
        }));
    }

    drain_ftp_queue(
        &mut primary,
        &target.ignore_patterns,
        now,
        mlsd_supported,
        &queue,
        &shared_files,
        &active_workers,
    );
    let _ = primary.quit();

    for h in handles {
        let _ = h.join();
    }

    let result = match shared_files.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };
    Ok(result)
}

fn drain_ftp_queue(
    ftp: &mut RustlsFtpStream,
    ignore_patterns: &[String],
    now: i64,
    mut mlsd_supported: Option<bool>,
    queue: &Mutex<VecDeque<(String, String, usize)>>,
    shared_files: &Mutex<BTreeMap<String, FileMeta>>,
    active_workers: &Mutex<usize>,
) {
    loop {
        let next_job = {
            let mut q = match queue.lock() {
                Ok(g) => g,
                Err(_) => return,
            };
            if let Some(job) = q.pop_front() {
                if let Ok(mut act) = active_workers.lock() {
                    *act += 1;
                }
                Some(job)
            } else {
                None
            }
        };

        let Some((dir, rel_prefix, depth)) = next_job else {
            let still_active = active_workers.lock().map_or(0, |a| *a);
            if still_active == 0 {
                break;
            }
            thread::sleep(Duration::from_millis(15));
            continue;
        };

        let mut local_subdirs = Vec::new();
        let mut local_files = Vec::new();

        if depth <= MAX_WALK_DEPTH
            && ftp.cwd(&dir).is_ok()
            && let Ok(entries) = list_ftp_entries(ftp, &dir, depth, now, &mut mlsd_supported)
        {
            for entry in entries {
                if entry.name == "." || entry.name == ".." {
                    continue;
                }
                let rel = format!("{rel_prefix}/{}", entry.name);
                if is_ignored_rel_path(&rel, ignore_patterns) {
                    continue;
                }
                if entry.is_dir {
                    if depth < MAX_WALK_DEPTH {
                        local_subdirs.push((join_remote_path(&dir, &entry.name), rel, depth + 1));
                    }
                } else if entry.is_file {
                    local_files.push((
                        rel,
                        FileMeta {
                            size: entry.size,
                            mtime: entry.mtime,
                            mtime_day_only: entry.mtime_day_only,
                        },
                    ));
                }
            }
        }

        if !local_files.is_empty()
            && let Ok(mut map) = shared_files.lock()
        {
            for (k, v) in local_files {
                map.insert(k, v);
            }
        }

        if !local_subdirs.is_empty()
            && let Ok(mut q) = queue.lock()
        {
            for item in local_subdirs {
                q.push_back(item);
            }
        }

        if let Ok(mut act) = active_workers.lock() {
            *act = act.saturating_sub(1);
        }
    }
}

/// Prefer RFC 3659 `MLSD` (probed once and cached via `mlsd_supported`), falling back to resilient `LIST`.
fn list_ftp_entries(
    ftp: &mut RustlsFtpStream,
    remote_dir: &str,
    depth: usize,
    now_secs: i64,
    mlsd_supported: &mut Option<bool>,
) -> Result<Vec<RemoteEntry>, CremlynError> {
    if *mlsd_supported != Some(false) {
        match ftp.mlsd(None) {
            Ok(mlsd_lines) => {
                *mlsd_supported = Some(true);
                let parsed: Vec<RemoteEntry> = mlsd_lines
                    .iter()
                    .filter_map(|line| parse_mlsd_line(line))
                    .collect();
                if !parsed.is_empty() || mlsd_lines.is_empty() {
                    return Ok(parsed);
                }
            }
            Err(_) => {
                *mlsd_supported = Some(false);
            }
        }
    }

    let list_lines = match ftp.list(None) {
        Ok(lines) => lines,
        Err(err) if depth == 0 => {
            return Err(CremlynError::Remote(format!(
                "FTP LIST failed in `{remote_dir}`: {err}"
            )));
        }
        Err(_) => return Ok(Vec::new()),
    };

    let mut parsed = Vec::new();
    let mut sample_unparsed: Option<&str> = None;

    for line in &list_lines {
        if let Some(entry) = parse_posix_ls_line(line, remote_dir, now_secs).or_else(|| {
            FtpListFile::try_from(line.as_str())
                .ok()
                .map(|f| RemoteEntry {
                    name: f.name().to_string(),
                    is_dir: f.is_directory(),
                    is_file: f.is_file(),
                    size: f.size() as u64,
                    mtime: f
                        .modified()
                        .duration_since(UNIX_EPOCH)
                        .ok()
                        .and_then(|d| i64::try_from(d.as_secs()).ok()),
                    mtime_day_only: false,
                })
        }) {
            parsed.push(entry);
        } else if sample_unparsed.is_none()
            && !line.trim().is_empty()
            && !line.trim_start().starts_with("total ")
        {
            sample_unparsed = Some(line.trim());
        }
    }

    if depth == 0
        && parsed.is_empty()
        && let Some(sample) = sample_unparsed
    {
        return Err(CremlynError::Remote(format!(
            "unable to parse FTP directory listing in `{remote_dir}` (sample: `{sample}`)"
        )));
    }

    Ok(parsed)
}

fn ftp_target_dir_and_name(base: &str, relative_path: &str) -> Option<(String, String)> {
    let rel_path = Path::new(relative_path);
    let filename = rel_path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())?;
    let mut target_dir = base.to_string();
    if let Some(parent_rel) = rel_path.parent() {
        for comp in parent_rel.components() {
            let seg = comp.as_os_str().to_string_lossy();
            if !seg.is_empty() && seg != "." {
                target_dir = join_remote_path(&target_dir, &seg);
            }
        }
    }
    Some((target_dir, filename))
}

fn ftp_cwd_cached(
    ftp: &mut RustlsFtpStream,
    cur_dir: &mut Option<String>,
    target_dir: &str,
) -> Result<(), String> {
    if cur_dir.as_deref() == Some(target_dir) {
        return Ok(());
    }
    let rel_dir = target_dir.trim_start_matches('/');
    let ok = ftp.cwd(target_dir).is_ok() || (!rel_dir.is_empty() && ftp.cwd(rel_dir).is_ok());
    if ok {
        *cur_dir = Some(target_dir.to_string());
        Ok(())
    } else {
        *cur_dir = None;
        Err(String::from("remote cwd failed"))
    }
}

fn ftp_ensure_dirs(
    ftp: &mut RustlsFtpStream,
    base: &str,
    relative_path: &str,
    ensured_dirs: &mut HashSet<String>,
    cur_dir: &mut Option<String>,
) -> usize {
    let mut created = 0usize;
    let Some(parent_rel) = Path::new(relative_path).parent() else {
        return 0;
    };
    let mut dir = base.to_string();
    for comp in parent_rel.components() {
        let seg = comp.as_os_str().to_string_lossy();
        if seg.is_empty() || seg == "." {
            continue;
        }
        dir = join_remote_path(&dir, &seg);
        if ensured_dirs.insert(dir.clone()) {
            let rel_dir = dir.trim_start_matches('/');
            if ftp.cwd(&dir).is_ok() || (!rel_dir.is_empty() && ftp.cwd(rel_dir).is_ok()) {
                *cur_dir = Some(dir.clone());
            } else {
                *cur_dir = None;
                if ftp.mkdir(&dir).is_ok() {
                    created += 1;
                }
            }
        }
    }
    created
}

fn pull_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<PullReport, CremlynError> {
    let ftp = connect_ftp(target, auth, false)?;
    Ok(pull_ftp_stream(
        target,
        auth,
        false,
        ftp,
        &target.remote_path,
        local_root,
        items,
    ))
}

fn pull_ftps(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<PullReport, CremlynError> {
    let ftp = connect_ftp(target, auth, true)?;
    Ok(pull_ftp_stream(
        target,
        auth,
        true,
        ftp,
        &target.remote_path,
        local_root,
        items,
    ))
}

fn pull_ftp_stream(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    use_tls: bool,
    mut ftp: RustlsFtpStream,
    remote_root: &str,
    local_root: &Path,
    items: &[&SyncItem],
) -> PullReport {
    let base = normalize_remote_path(remote_root);
    let mut pulled_files = 0usize;
    let mut pulled_bytes = 0u64;
    let mut created_dirs = 0usize;
    let mut pulled_paths = Vec::new();
    let mut errors = Vec::new();

    // Group adjacent transfers by directory so one `CWD` covers a whole folder.
    let mut ordered: Vec<(String, String, &SyncItem)> = items
        .iter()
        .filter_map(|item| {
            ftp_target_dir_and_name(&base, &item.relative_path)
                .map(|(dir, name)| (dir, name, *item))
        })
        .collect();
    ordered.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.2.relative_path.cmp(&b.2.relative_path))
    });

    let mut cur_dir: Option<String> = None;

    for (target_dir, filename, item) in ordered {
        let local_path = local_root.join(&item.relative_path);
        if let Some(parent) = local_path.parent()
            && !parent.exists()
        {
            match fs::create_dir_all(parent) {
                Ok(()) => created_dirs += 1,
                Err(err) => {
                    errors.push(format!(
                        "{}: local mkdir failed ({err})",
                        item.relative_path
                    ));
                    continue;
                }
            }
        }

        let mut downloaded = None;
        let mut last_err = String::new();
        for attempt in 0..2 {
            if let Err(err) = ftp_cwd_cached(&mut ftp, &mut cur_dir, &target_dir) {
                last_err = err;
            } else {
                match ftp.retr_as_buffer(&filename) {
                    Ok(cursor) => {
                        downloaded = Some(cursor.into_inner());
                        break;
                    }
                    Err(err) => {
                        cur_dir = None;
                        last_err = format!("download failed ({err})");
                    }
                }
            }
            if attempt == 0
                && let Ok(fresh) = connect_ftp(target, auth, use_tls)
            {
                let _ = ftp.quit();
                ftp = fresh;
                cur_dir = None;
            } else {
                break;
            }
        }

        let Some(data) = downloaded else {
            errors.push(format!("{}: {last_err}", item.relative_path));
            continue;
        };

        let len = data.len() as u64;
        match fs::write(&local_path, data) {
            Ok(()) => {
                if let Some(rm) = item.remote_mtime
                    && rm > 0
                    && let Ok(file) = File::options().write(true).open(&local_path)
                {
                    let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(rm as u64));
                }
                pulled_files += 1;
                pulled_bytes = pulled_bytes.saturating_add(len);
                pulled_paths.push(item.relative_path.clone());
            }
            Err(err) => {
                errors.push(format!(
                    "{}: local write failed ({err})",
                    item.relative_path
                ));
            }
        }
    }

    let _ = ftp.quit();
    PullReport {
        pulled_files,
        pulled_bytes,
        created_dirs,
        errors,
        pulled_paths,
    }
}

fn upload_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<UploadReport, CremlynError> {
    let ftp = connect_ftp(target, auth, false)?;
    Ok(upload_ftp_stream(
        target,
        auth,
        false,
        ftp,
        &target.remote_path,
        local_root,
        items,
    ))
}

fn upload_ftps(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    items: &[&SyncItem],
) -> Result<UploadReport, CremlynError> {
    let ftp = connect_ftp(target, auth, true)?;
    Ok(upload_ftp_stream(
        target,
        auth,
        true,
        ftp,
        &target.remote_path,
        local_root,
        items,
    ))
}

fn upload_ftp_stream(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    use_tls: bool,
    mut ftp: RustlsFtpStream,
    remote_root: &str,
    local_root: &Path,
    items: &[&SyncItem],
) -> UploadReport {
    let base = normalize_remote_path(remote_root);
    let mut ensured_dirs = HashSet::new();
    let mut uploaded_files = 0usize;
    let mut uploaded_bytes = 0u64;
    let mut created_dirs = 0usize;
    let mut uploaded_paths = Vec::new();
    let mut errors = Vec::new();
    let mut cur_dir: Option<String> = None;

    for item in items {
        let local_path = local_root.join(&item.relative_path);
        let Some((target_dir, filename)) = ftp_target_dir_and_name(&base, &item.relative_path)
        else {
            continue;
        };

        let mut uploaded = None;
        let mut last_err = String::new();
        for attempt in 0..2 {
            created_dirs += ftp_ensure_dirs(
                &mut ftp,
                &base,
                &item.relative_path,
                &mut ensured_dirs,
                &mut cur_dir,
            );
            if let Err(err) = ftp_cwd_cached(&mut ftp, &mut cur_dir, &target_dir) {
                last_err = err;
            } else {
                match File::open(&local_path) {
                    Ok(mut reader) => match ftp.put_file(&filename, &mut reader) {
                        Ok(bytes) => {
                            uploaded = Some(bytes);
                            break;
                        }
                        Err(err) => {
                            cur_dir = None;
                            last_err = format!("upload failed ({err})");
                        }
                    },
                    Err(err) => {
                        last_err = format!("local read failed ({err})");
                        break;
                    }
                }
            }
            if attempt == 0
                && let Ok(fresh) = connect_ftp(target, auth, use_tls)
            {
                let _ = ftp.quit();
                ftp = fresh;
                cur_dir = None;
            } else {
                break;
            }
        }

        match uploaded {
            Some(bytes) => {
                uploaded_files += 1;
                uploaded_bytes = uploaded_bytes.saturating_add(bytes);
                uploaded_paths.push(item.relative_path.clone());
            }
            None => errors.push(format!("{}: {last_err}", item.relative_path)),
        }
    }

    let _ = ftp.quit();
    UploadReport {
        uploaded_files,
        uploaded_bytes,
        created_dirs,
        errors,
        uploaded_paths,
    }
}

// ---------------------------------------------------------------------------
// Local walk, ignore rules, and pure diff computation
// ---------------------------------------------------------------------------

fn collect_local_files(
    root: &Path,
    ignore_patterns: &[String],
) -> Result<BTreeMap<String, FileMeta>, CremlynError> {
    let mut files = BTreeMap::new();
    let mut stack = vec![(root.to_path_buf(), String::new(), 0usize)];

    while let Some((dir, prefix, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let rel = if prefix.is_empty() {
                name
            } else {
                format!("{prefix}/{name}")
            };
            if is_ignored_rel_path(&rel, ignore_patterns) {
                continue;
            }
            if ft.is_dir() {
                stack.push((entry.path(), rel, depth + 1));
            } else if ft.is_file()
                && let Ok(meta) = entry.metadata()
            {
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .and_then(|d| i64::try_from(d.as_secs()).ok());
                files.insert(
                    rel,
                    FileMeta {
                        size: meta.len(),
                        mtime,
                        mtime_day_only: false,
                    },
                );
            }
        }
    }

    Ok(files)
}

fn is_ignored_rel_path(rel_path: &str, custom_patterns: &[String]) -> bool {
    let norm_owned = rel_path.replace('\\', "/");
    let path = norm_owned.trim_start_matches("./").trim_start_matches('/');
    if path.is_empty() {
        return false;
    }

    for segment in path.split('/') {
        if DEFAULT_IGNORE_SEGMENTS.contains(&segment)
            || segment == ".env"
            || segment.starts_with(".env.")
        {
            return true;
        }
    }

    let path_segs: Vec<&str> = path.split('/').collect();
    let mut ignored = false;

    for raw_pattern in custom_patterns {
        let trimmed = raw_pattern.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (negated, body) = match trimmed.strip_prefix('!') {
            Some(rest) => (true, rest.trim()),
            None => (false, trimmed),
        };
        if body.is_empty() {
            continue;
        }
        for expanded in expand_glob_braces(&body.replace('\\', "/")) {
            if matches_ignore_glob(&expanded, &path_segs) {
                ignored = !negated;
                break;
            }
        }
    }

    ignored
}

/// Expand single-level `{a,b,c}` brace globs (e.g. `**/*.{md,log}` → `["**/*.md", "**/*.log"]`).
fn expand_glob_braces(pattern: &str) -> Vec<String> {
    let Some(open) = pattern.find('{') else {
        return vec![pattern.to_string()];
    };
    let Some(close_rel) = pattern[open + 1..].find('}') else {
        return vec![pattern.to_string()];
    };
    let close = open + 1 + close_rel;
    let prefix = &pattern[..open];
    let suffix = &pattern[close + 1..];
    pattern[open + 1..close]
        .split(',')
        .map(|alt| format!("{prefix}{}{suffix}", alt.trim()))
        .collect()
}

/// Match a VS Code SFTP / gitignore glob pattern against a slash-split relative path.
fn matches_ignore_glob(raw_pat: &str, path_segs: &[&str]) -> bool {
    let had_leading_slash = raw_pat.starts_with('/') || raw_pat.starts_with("./");
    let cleaned = raw_pat
        .trim_start_matches("./")
        .trim_start_matches('/')
        .trim_end_matches('/');
    if cleaned.is_empty() {
        return false;
    }

    // Unanchored single-segment pattern (e.g. `*.log`, `gsap-public`, `.*`, `access-logs`)
    // matches any path component (so both the directory itself and everything inside it match).
    if !had_leading_slash && !cleaned.contains('/') {
        return path_segs.iter().any(|seg| glob_match_segment(cleaned, seg));
    }

    let pat_segs: Vec<&str> = cleaned.split('/').filter(|s| !s.is_empty()).collect();
    if pat_segs.is_empty() {
        return false;
    }

    // Direct full-path match
    if match_path_segments(&pat_segs, path_segs) {
        return true;
    }

    // If pattern ends with `/**` (e.g. `public_html/assets/**` or `**/vendor/**`),
    // also match the directory itself (`public_html/assets`, `vendor`) so tree walks prune early.
    if pat_segs.last() == Some(&"**") && pat_segs.len() > 1 {
        let dir_pat = &pat_segs[..pat_segs.len() - 1];
        if match_path_segments(dir_pat, path_segs) {
            return true;
        }
    }

    // Directory-prefix semantics: if the pattern matches any ancestor directory of `path_segs`,
    // every file inside that ignored directory is also ignored.
    for prefix_len in 1..path_segs.len() {
        if match_path_segments(&pat_segs, &path_segs[..prefix_len]) {
            return true;
        }
    }

    false
}

/// Iterative DP segment-level glob matcher (`**` matches 0+ segments; `*`, `?`, `[...]` within a segment).
fn match_path_segments(pat: &[&str], path: &[&str]) -> bool {
    let p_len = pat.len();
    let s_len = path.len();
    let mut prev = vec![false; s_len + 1];
    prev[0] = true;

    for &p_seg in pat {
        let mut curr = vec![false; s_len + 1];
        if p_seg == "**" {
            curr[0] = prev[0];
            for j in 1..=s_len {
                curr[j] = prev[j] || curr[j - 1];
            }
        } else {
            for j in 1..=s_len {
                if prev[j - 1] && glob_match_segment(p_seg, path[j - 1]) {
                    curr[j] = true;
                }
            }
        }
        prev = curr;
    }

    let _ = p_len;
    prev[s_len]
}

/// Single path-segment glob matcher supporting `*`, `?`, and `[abc]` / `[a-z]` character classes.
fn glob_match_segment(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if pi < p.len() && p[pi] == '?' {
            pi += 1;
            ti += 1;
        } else if pi < p.len()
            && p[pi] == '['
            && let Some((matched, next_pi)) = match_char_class(&p, pi, t[ti])
            && matched
        {
            pi = next_pi;
            ti += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut idx = start + 1;
    if idx >= p.len() {
        return None;
    }
    let negated = matches!(p[idx], '!' | '^');
    if negated {
        idx += 1;
    }
    let mut found = false;
    let mut first = true;
    while idx < p.len() {
        if p[idx] == ']' && !first {
            let ok = if negated { !found } else { found };
            return Some((ok, idx + 1));
        }
        first = false;
        if idx + 2 < p.len() && p[idx + 1] == '-' && p[idx + 2] != ']' {
            if ch >= p[idx] && ch <= p[idx + 2] {
                found = true;
            }
            idx += 3;
        } else {
            if ch == p[idx] {
                found = true;
            }
            idx += 1;
        }
    }
    None
}

fn compute_sync_diff(
    local: &BTreeMap<String, FileMeta>,
    remote: &BTreeMap<String, FileMeta>,
) -> (Vec<SyncItem>, usize) {
    let mut items = Vec::new();
    let mut unchanged = 0usize;

    for (rel, lmeta) in local {
        match remote.get(rel) {
            None => items.push(SyncItem {
                relative_path: rel.clone(),
                kind: SyncItemKind::LocalNew,
                local_size: Some(lmeta.size),
                remote_size: None,
                local_mtime: lmeta.mtime,
                remote_mtime: None,
            }),
            Some(rmeta) => {
                let size_diff = lmeta.size != rmeta.size;
                // POSIX `ls -l` omits HH:MM for files older than ~6 months (`Aug 23  2024` ->
                // 00:00 UTC). Allow full-day + timezone spread (-14h..+38h) so unchanged older
                // files with matching byte sizes are never flagged as locally modified.
                let (remote_is_newer, local_is_newer) = match (lmeta.mtime, rmeta.mtime) {
                    (Some(lm), Some(rm)) if rmeta.mtime_day_only => (
                        rm.saturating_sub(14 * 3_600) > lm,
                        lm > rm.saturating_add(38 * 3_600),
                    ),
                    (Some(lm), Some(rm)) => (
                        rm > lm.saturating_add(MTIME_TOLERANCE_SECS),
                        lm > rm.saturating_add(MTIME_TOLERANCE_SECS),
                    ),
                    _ => (false, false),
                };

                if remote_is_newer {
                    items.push(SyncItem {
                        relative_path: rel.clone(),
                        kind: SyncItemKind::RemoteNewer,
                        local_size: Some(lmeta.size),
                        remote_size: Some(rmeta.size),
                        local_mtime: lmeta.mtime,
                        remote_mtime: rmeta.mtime,
                    });
                } else if size_diff || local_is_newer {
                    items.push(SyncItem {
                        relative_path: rel.clone(),
                        kind: SyncItemKind::LocalNewer,
                        local_size: Some(lmeta.size),
                        remote_size: Some(rmeta.size),
                        local_mtime: lmeta.mtime,
                        remote_mtime: rmeta.mtime,
                    });
                } else {
                    unchanged += 1;
                }
            }
        }
    }

    for (rel, rmeta) in remote {
        if !local.contains_key(rel) {
            items.push(SyncItem {
                relative_path: rel.clone(),
                kind: SyncItemKind::RemoteNew,
                local_size: None,
                remote_size: Some(rmeta.size),
                local_mtime: None,
                remote_mtime: rmeta.mtime,
            });
        }
    }

    // Surface remote/colleague changes FIRST so users see what to pull before uploading!
    items.sort_by(|a, b| {
        let rank = |k: SyncItemKind| match k {
            SyncItemKind::RemoteNewer => 0u8,
            SyncItemKind::RemoteNew => 1u8,
            SyncItemKind::LocalNew => 2u8,
            SyncItemKind::LocalNewer => 3u8,
        };
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.relative_path.cmp(&b.relative_path))
    });

    (items, unchanged)
}

/// Detect and remove a constant server timezone offset (multiple of 30 minutes, e.g. `+07:00`)
/// across same-size files so `LIST` / local-time servers do not trigger mass mtime false positives.
fn adjust_remote_tz_offset(
    local: &BTreeMap<String, FileMeta>,
    remote: &mut BTreeMap<String, FileMeta>,
) {
    let mut buckets: BTreeMap<i64, usize> = BTreeMap::new();
    let mut same_size_total = 0usize;

    for (rel, lmeta) in local {
        if let Some(rmeta) = remote.get(rel)
            && !rmeta.mtime_day_only
            && lmeta.size == rmeta.size
            && let (Some(lm), Some(rm)) = (lmeta.mtime, rmeta.mtime)
        {
            same_size_total += 1;
            let delta = rm.saturating_sub(lm);
            if delta.abs() <= 14 * 3_600 {
                let snapped = ((delta as f64 / 1_800.0).round() as i64) * 1_800;
                if (delta - snapped).abs() <= 90 {
                    *buckets.entry(snapped).or_insert(0) += 1;
                }
            }
        }
    }

    if same_size_total < 5 {
        return;
    }

    let Some((&best_offset, &best_count)) = buckets.iter().max_by_key(|(_, c)| *c) else {
        return;
    };

    if best_offset != 0 && best_count >= 5 && best_count * 10 >= same_size_total * 4 {
        for meta in remote.values_mut() {
            if !meta.mtime_day_only
                && let Some(rm) = meta.mtime
            {
                meta.mtime = Some(rm.saturating_sub(best_offset));
            }
        }
    }
}

/// Verify same-size `LocalNewer` / `RemoteNewer` candidates against actual remote content so
/// timestamp-only drift (FTP upload resets, `git checkout`, etc.) never shows unchanged files.
fn verify_same_size_diffs(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    ssh_shell_available: bool,
    items: &mut Vec<SyncItem>,
    unchanged_count: &mut usize,
) {
    let candidates: Vec<(String, u64)> = items
        .iter()
        .filter(|item| {
            matches!(
                item.kind,
                SyncItemKind::LocalNewer | SyncItemKind::RemoteNewer
            ) && item.local_size.is_some()
                && item.local_size == item.remote_size
        })
        .map(|item| (item.relative_path.clone(), item.local_size.unwrap_or(0)))
        .collect();

    if candidates.is_empty() {
        return;
    }

    let identical: HashSet<String> = match target.protocol {
        RemoteProtocol::Sftp => {
            verify_same_size_sftp(target, auth, local_root, ssh_shell_available, &candidates)
        }
        RemoteProtocol::Ftp => verify_same_size_ftp(target, auth, local_root, &candidates, false),
        RemoteProtocol::Ftps => verify_same_size_ftp(target, auth, local_root, &candidates, true),
    };

    if identical.is_empty() {
        return;
    }

    let before = items.len();
    items.retain(|item| !identical.contains(&item.relative_path));
    *unchanged_count = unchanged_count.saturating_add(before.saturating_sub(items.len()));
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct VerifiedCacheEntry {
    size: u64,
    local_modified_ns: u128,
    remote_modified: i64,
}

static VERIFIED_CACHE_LOCK: Mutex<()> = Mutex::new(());

fn apply_verified_cache(
    root: &Path,
    items: &mut Vec<SyncItem>,
    remote_files: &BTreeMap<String, FileMeta>,
    cache: &BTreeMap<String, VerifiedCacheEntry>,
    unchanged: &mut usize,
) {
    let before = items.len();
    items.retain(|item| {
        let precise = remote_files
            .get(&item.relative_path)
            .is_some_and(|m| !m.mtime_day_only);
        !precise
            || verified_cache_entry(root, item)
                .is_none_or(|entry| cache.get(&item.relative_path) != Some(&entry))
    });
    *unchanged += before - items.len();
}

fn verified_cache_entry(root: &Path, item: &SyncItem) -> Option<VerifiedCacheEntry> {
    if !matches!(
        item.kind,
        SyncItemKind::RemoteNewer | SyncItemKind::LocalNewer
    ) {
        return None;
    }
    let size = item.local_size?;
    if item.remote_size? != size {
        return None;
    }
    let remote_modified = item.remote_mtime?;
    // A midnight value can be a day-only SFTP listing; do not cache uncertain timestamps.
    if remote_modified.rem_euclid(86_400) == 0 {
        return None;
    }
    let meta = fs::metadata(root.join(&item.relative_path)).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    if meta.len() != size || i64::try_from(modified.as_secs()).ok()? != item.local_mtime? {
        return None;
    }
    Some(VerifiedCacheEntry {
        size,
        local_modified_ns: modified.as_nanos(),
        remote_modified,
    })
}

fn verified_cache_path(target: &RemoteTarget, root: &Path) -> Option<PathBuf> {
    let cache_root = env::var_os("XDG_CACHE_HOME")
        .filter(|v| Path::new(v).is_absolute())
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))?;
    let key = serde_json::to_vec(&(
        "sftp-v1",
        &target.host,
        target.port,
        &target.username,
        &target.remote_path,
        root,
    ))
    .ok()?;
    Some(
        cache_root
            .join("cremlyn")
            .join("sync")
            .join(format!("{}.json", sha256_hex(&key))),
    )
}

fn load_verified_cache(target: &RemoteTarget, root: &Path) -> BTreeMap<String, VerifiedCacheEntry> {
    verified_cache_path(target, root)
        .and_then(|p| read_verified_cache_file(&p).ok())
        .unwrap_or_default()
}

fn read_verified_cache_file(path: &Path) -> std::io::Result<BTreeMap<String, VerifiedCacheEntry>> {
    serde_json::from_slice(&fs::read(path)?).map_err(std::io::Error::other)
}

fn write_verified_cache_file(
    path: &Path,
    entries: &BTreeMap<String, VerifiedCacheEntry>,
) -> std::io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| std::io::Error::other("invalid sync cache path"))?;
    fs::create_dir_all(parent)?;
    let bytes = serde_json::to_vec(entries).map_err(std::io::Error::other)?;
    let unique = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let temp = parent.join(format!(".sync-{}-{unique}.tmp", std::process::id()));
    let result = (|| {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&temp)?;
        file.write_all(&bytes)?;
        fs::rename(&temp, path)
    })();
    let _ = fs::remove_file(temp);
    result
}

/// Remove saved content comparisons for this server and local project.
pub fn clear_verified_sftp_cache(target: &RemoteTarget, root: &Path) -> std::io::Result<()> {
    let _guard = VERIFIED_CACHE_LOCK
        .lock()
        .map_err(|_| std::io::Error::other("sync cache lock poisoned"))?;
    let root = fs::canonicalize(root)?;
    if let Some(path) = verified_cache_path(target, &root) {
        match fs::remove_file(path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

/// Verify and persist only comparisons whose local metadata stayed stable throughout the transfer.
pub fn verify_and_cache_sftp_contents(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    root: &Path,
    items: &[SyncItem],
    active: &AtomicBool,
) -> (HashSet<String>, Option<String>) {
    let before: BTreeMap<String, VerifiedCacheEntry> = items
        .iter()
        .filter_map(|item| {
            verified_cache_entry(root, item).map(|entry| (item.relative_path.clone(), entry))
        })
        .collect();
    let paths: Vec<String> = items.iter().map(|i| i.relative_path.clone()).collect();
    let identical = verify_sftp_contents(target, auth, root, &paths);
    let stable: BTreeMap<String, VerifiedCacheEntry> = items
        .iter()
        .filter_map(|item| {
            let entry = before.get(&item.relative_path)?;
            if identical.contains(&item.relative_path)
                && verified_cache_entry(root, item).as_ref() == Some(entry)
            {
                Some((item.relative_path.clone(), entry.clone()))
            } else {
                None
            }
        })
        .collect();
    let result = (|| -> std::io::Result<()> {
        if stable.is_empty() {
            return Ok(());
        }
        let _guard = VERIFIED_CACHE_LOCK
            .lock()
            .map_err(|_| std::io::Error::other("sync cache lock poisoned"))?;
        if !active.load(Ordering::SeqCst) {
            return Ok(());
        }
        let path = verified_cache_path(target, root)
            .ok_or_else(|| std::io::Error::other("no user cache directory"))?;
        let mut entries = load_verified_cache(target, root);
        entries.extend(stable);
        write_verified_cache_file(&path, &entries)
    })();
    (identical, result.err().map(|error| error.to_string()))
}

fn verify_same_size_sftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    ssh_shell_available: bool,
    candidates: &[(String, u64)],
) -> HashSet<String> {
    let base = normalize_remote_path(&target.remote_path);

    // Fast path: 1-round-trip remote `sha256sum` over SSH (skipped on SFTP-only chroots).
    if ssh_shell_available
        && let Some(verified) =
            try_verify_sftp_ssh_sha256(target, auth, &base, local_root, candidates)
    {
        return verified;
    }

    // SFTP-only servers require downloads; limit work to keep interactive scans responsive.
    let selected = sftp_verify_candidates(candidates);
    verify_sftp_contents(target, auth, local_root, &selected)
}

/// Compare the given SFTP paths with local files. Only byte-identical paths are returned.
pub fn verify_sftp_contents(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    selected: &[String],
) -> HashSet<String> {
    let base = normalize_remote_path(&target.remote_path);
    if selected.is_empty() {
        return HashSet::new();
    }

    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_dir = env::temp_dir().join(format!("cremlyn-verify-{}-{nanos}", std::process::id()));
    if fs::DirBuilder::new().mode(0o700).create(&tmp_dir).is_err() {
        return HashSet::new();
    }

    let mut identical = HashSet::new();
    {
        let mut batch = String::new();
        let mut pairs = Vec::new();
        for (idx, rel) in selected.iter().enumerate() {
            let remote_file = join_remote_path(&base, rel);
            let tmp_file = tmp_dir.join(format!("f{idx}"));
            if let (Ok(qr), Ok(ql)) = (
                sftp_quote(&remote_file),
                sftp_quote(&tmp_file.display().to_string()),
            ) {
                batch.push_str(&format!("-get {qr} {ql}\n"));
                pairs.push((rel, tmp_file));
            }
        }
        if !pairs.is_empty() && run_sftp_batch(target, auth, &batch).is_ok() {
            for (rel, tmp_file) in &pairs {
                if files_equal(&local_root.join(rel), tmp_file).unwrap_or(false) {
                    identical.insert((*rel).clone());
                }
            }
        }
        for (_, tmp_file) in pairs {
            let _ = fs::remove_file(tmp_file);
        }
    }

    let _ = fs::remove_dir_all(&tmp_dir);
    identical
}

fn sftp_verify_candidates(candidates: &[(String, u64)]) -> Vec<String> {
    select_verify_candidates(candidates, 32, 256 * 1024, 2 * 1024 * 1024)
}

fn files_equal(left: &Path, right: &Path) -> std::io::Result<bool> {
    let mut a = File::open(left)?;
    let mut b = File::open(right)?;
    let len = a.metadata()?.len();
    if len != b.metadata()?.len() {
        return Ok(false);
    }
    let mut remaining = len;
    let mut x = [0u8; 65536];
    let mut y = [0u8; 65536];
    while remaining > 0 {
        let size = remaining.min(x.len() as u64) as usize;
        a.read_exact(&mut x[..size])?;
        b.read_exact(&mut y[..size])?;
        if x[..size] != y[..size] {
            return Ok(false);
        }
        remaining -= size as u64;
    }
    Ok(true)
}

fn try_verify_sftp_ssh_sha256(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    base: &str,
    local_root: &Path,
    candidates: &[(String, u64)],
) -> Option<HashSet<String>> {
    let secret = auth.password.as_deref().or(auth.passphrase.as_deref());
    let guard = if secret.is_some() {
        Some(AskpassGuard::create().ok()?)
    } else {
        None
    };

    let mut remote_hashes: BTreeMap<String, String> = BTreeMap::new();
    let quoted_base = sh_single_quote(base).ok()?;

    // Single SSH connection piping NUL-delimited paths into `xargs -0 sha256sum` so even
    // thousands of candidates verify in one round-trip without hitting sshd MaxStartups.
    let mut nul_payload = Vec::with_capacity(candidates.len() * 32);
    for (rel, _) in candidates {
        if rel.contains('\0') {
            return None;
        }
        nul_payload.extend_from_slice(rel.as_bytes());
        nul_payload.push(0);
    }

    let remote_cmd = format!("cd {quoted_base} && xargs -0 sha256sum --");
    let mut cmd = Command::new("ssh");
    cmd.env("TZ", "UTC").env("LC_ALL", "C");
    cmd.args([
        "-p",
        &target.port.to_string(),
        "-o",
        "ConnectTimeout=15",
        "-o",
        "StrictHostKeyChecking=accept-new",
        "-T",
    ]);
    if let Some(ref key_path) = target.private_key_path
        && key_path.is_file()
    {
        cmd.arg("-i").arg(key_path);
    }
    if let (Some(sec), Some(g)) = (secret, guard.as_ref()) {
        cmd.args(["-o", "BatchMode=no"]);
        cmd.env("SSH_ASKPASS", &g.path);
        cmd.env("SSH_ASKPASS_REQUIRE", "force");
        cmd.env("CREMLYN_SFTP_SECRET", sec);
        cmd.env("DISPLAY", ":0");
    } else {
        cmd.args(["-o", "BatchMode=yes"]);
    }
    let destination = if target.username.is_empty() {
        target.host.clone()
    } else {
        format!("{}@{}", target.username, target.host)
    };
    cmd.arg(destination).arg(remote_cmd);
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd.spawn().ok()?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(&nul_payload);
    }
    let output = child.wait_with_output().ok()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() && stdout.trim().is_empty() {
        return None;
    }
    for line in stdout.lines() {
        if let Some((hex, rel)) = parse_sha256sum_line(line) {
            remote_hashes.insert(rel, hex);
        }
    }

    if remote_hashes.is_empty() {
        return None;
    }

    let mut identical = HashSet::new();
    for (rel, remote_hex) in remote_hashes {
        if let Ok(local_bytes) = fs::read(local_root.join(&rel))
            && sha256_hex(&local_bytes) == remote_hex
        {
            identical.insert(rel);
        }
    }
    Some(identical)
}

fn parse_sha256sum_line(line: &str) -> Option<(String, String)> {
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let body = trimmed.strip_prefix('\\').unwrap_or(trimmed);
    let (hex, rest) = body.split_once(' ')?;
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let rel = rest
        .strip_prefix(' ')
        .or_else(|| rest.strip_prefix('*'))
        .unwrap_or(rest)
        .trim_start_matches("./");
    if rel.is_empty() {
        return None;
    }
    Some((hex.to_ascii_lowercase(), rel.to_string()))
}

/// Extract a SHA-256 hex digest from a `SITE XSHA256` reply payload.
///
/// Servers disagree on the shape: cPanel/ProFTPD answer `213 SHA256 <offset>-<hex> <path>`,
/// Pure-FTPd answers `213 <hex>`, and some answer with `250`. Any whitespace-separated token that
/// is exactly 64 hex characters — optionally carrying a `<digits>-` byte offset prefix — is
/// accepted; anything else means the server did not actually answer with a digest.
fn extract_ftp_sha256_digest(line: &str) -> Option<String> {
    for token in line.split_whitespace() {
        let candidate = match token.split_once('-') {
            Some((offset, rest))
                if !offset.is_empty() && offset.bytes().all(|b| b.is_ascii_digit()) =>
            {
                rest
            }
            _ => token,
        };
        if candidate.len() == 64 && candidate.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(candidate.to_ascii_lowercase());
        }
    }
    None
}

/// Pack smallest same-size candidates first up to the byte/file budget, then sort by path
/// so remote directory walks stay cache-friendly across workers.
fn select_verify_candidates(
    candidates: &[(String, u64)],
    max_files: usize,
    max_file_bytes: u64,
    max_total_bytes: u64,
) -> Vec<String> {
    let mut small_first: Vec<(&str, u64)> = candidates
        .iter()
        .filter(|(_, sz)| *sz <= max_file_bytes)
        .map(|(rel, sz)| (rel.as_str(), *sz))
        .collect();
    small_first.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(b.0)));

    let mut selected = Vec::new();
    let mut budget = 0u64;
    for (rel, sz) in small_first {
        if selected.len() >= max_files || budget.saturating_add(sz) > max_total_bytes {
            break;
        }
        budget = budget.saturating_add(sz);
        selected.push(rel.to_string());
    }
    selected.sort();
    selected
}

/// Prove which same-size candidates are byte-identical without transferring their contents.
///
/// Fast path first: ask the server for a SHA-256 digest per file (`SITE XSHA256`, supported by
/// cPanel/ProFTPD and Pure-FTPd). Anything the server answers for is decided — equal digests go
/// into the verified set, different digests stay flagged as modified. Whatever the server cannot
/// answer (older vsftpd, chroot without the extension, dropped link) falls back to the budgeted
/// byte-compare download below.
fn verify_same_size_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    candidates: &[(String, u64)],
    use_tls: bool,
) -> HashSet<String> {
    let (mut identical, undecided) =
        try_verify_ftp_sha256(target, auth, local_root, candidates, use_tls);
    if undecided.is_empty() {
        return identical;
    }
    let remaining: Vec<(String, u64)> = candidates
        .iter()
        .filter(|(rel, _)| undecided.contains(rel))
        .cloned()
        .collect();
    identical.extend(download_compare_ftp(
        target, auth, local_root, &remaining, use_tls,
    ));
    identical
}

/// Ask the server for a SHA-256 digest per candidate via the `XSHA256` site extension.
///
/// Returns `(identical, undecided)`. `identical` holds paths proven byte-equal to the local copy;
/// `undecided` holds paths the server could not answer for, so the caller can fall back to
/// downloading that remainder. A digest that differs is decided too — it is simply not identical,
/// which is how a genuine remote modification is confirmed without transferring the file.
fn try_verify_ftp_sha256(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    candidates: &[(String, u64)],
    use_tls: bool,
) -> (HashSet<String>, HashSet<String>) {
    /// Guard against thousands of round trips on a huge tree; the rest falls back to downloads.
    const MAX_PROBES: usize = 2_000;

    let mut identical = HashSet::new();
    let mut undecided: HashSet<String> = candidates.iter().map(|(rel, _)| rel.clone()).collect();
    if candidates.is_empty() {
        return (identical, undecided);
    }

    let base = normalize_remote_path(&target.remote_path);
    let mut ordered: Vec<(String, String, String)> = candidates
        .iter()
        .filter_map(|(rel, _)| {
            ftp_target_dir_and_name(&base, rel).map(|(dir, name)| (dir, name, rel.clone()))
        })
        .collect();
    ordered.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(&b.2)));
    if ordered.is_empty() {
        return (identical, undecided);
    }

    let Ok(mut ftp) = connect_ftp(target, auth, use_tls) else {
        return (identical, undecided);
    };
    let mut cur_dir: Option<String> = None;
    let mut decided: HashSet<String> = HashSet::new();

    for (probe, (target_dir, filename, rel)) in ordered.iter().enumerate() {
        if probe >= MAX_PROBES {
            break;
        }
        let Ok(local_bytes) = fs::read(local_root.join(rel)) else {
            continue;
        };
        let local_hex = sha256_hex(&local_bytes);
        drop(local_bytes);

        if ftp_cwd_cached(&mut ftp, &mut cur_dir, target_dir).is_err() {
            break;
        }
        let reply = ftp.custom_command(
            format!("XSHA256 {filename}"),
            &[
                Status::File,
                Status::CommandOk,
                Status::RequestedFileActionOk,
            ],
        );
        let Ok(response) = reply else {
            // Extension unsupported or the link dropped: stop probing, download the remainder.
            break;
        };
        if let Some(remote_hex) =
            extract_ftp_sha256_digest(&String::from_utf8_lossy(&response.body))
        {
            decided.insert(rel.clone());
            if remote_hex == local_hex {
                identical.insert(rel.clone());
            }
        }
    }
    let _ = ftp.quit();

    undecided.retain(|rel| !decided.contains(rel));
    (identical, undecided)
}

/// Budgeted fallback: download same-size candidates and compare bytes (no server digest support).
fn download_compare_ftp(
    target: &RemoteTarget,
    auth: &RemoteAuth,
    local_root: &Path,
    candidates: &[(String, u64)],
    use_tls: bool,
) -> HashSet<String> {
    const MAX_FILES: usize = 250;
    const MAX_FILE_BYTES: u64 = 512 * 1024;
    const MAX_TOTAL_BYTES: u64 = 12 * 1024 * 1024;

    let selected = select_verify_candidates(candidates, MAX_FILES, MAX_FILE_BYTES, MAX_TOTAL_BYTES);
    if selected.is_empty() {
        return HashSet::new();
    }

    let base = normalize_remote_path(&target.remote_path);
    let queue = Arc::new(Mutex::new(VecDeque::from(selected)));
    let identical = Arc::new(Mutex::new(HashSet::new()));
    let workers = queue.lock().map_or(1, |q| q.len()).min(3);

    let mut handles = Vec::new();
    for _ in 0..workers {
        let t = target.clone();
        let a = auth.clone();
        let base_c = base.clone();
        let root_c = local_root.to_path_buf();
        let q = Arc::clone(&queue);
        let id = Arc::clone(&identical);
        handles.push(thread::spawn(move || {
            let Ok(mut ftp) = connect_ftp(&t, &a, use_tls) else {
                return;
            };
            let mut cur_dir: Option<String> = None;
            loop {
                let next = q.lock().ok().and_then(|mut g| g.pop_front());
                let Some(rel) = next else {
                    break;
                };
                let Some((target_dir, filename)) = ftp_target_dir_and_name(&base_c, &rel) else {
                    continue;
                };
                for attempt in 0..2 {
                    if ftp_cwd_cached(&mut ftp, &mut cur_dir, &target_dir).is_ok()
                        && let Ok(cursor) = ftp.retr_as_buffer(&filename)
                    {
                        if let Ok(local_bytes) = fs::read(root_c.join(&rel))
                            && cursor.into_inner() == local_bytes
                            && let Ok(mut set) = id.lock()
                        {
                            set.insert(rel);
                        }
                        break;
                    }
                    cur_dir = None;
                    if attempt == 0
                        && let Ok(fresh) = connect_ftp(&t, &a, use_tls)
                    {
                        let _ = ftp.quit();
                        ftp = fresh;
                    } else {
                        break;
                    }
                }
            }
            let _ = ftp.quit();
        }));
    }

    for h in handles {
        let _ = h.join();
    }

    match identical.lock() {
        Ok(mut guard) => std::mem::take(&mut *guard),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 hex digest (zero external crates).
pub(crate) fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (slot, word_bytes) in w[..16].iter_mut().zip(chunk.as_chunks::<4>().0) {
            *slot = u32::from_be_bytes(*word_bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut hex = String::with_capacity(64);
    for word in h {
        hex.push_str(&format!("{word:08x}"));
    }
    hex
}

// ---------------------------------------------------------------------------
// Resilient MLSD & POSIX `ls -l` parsers (handles ACL `+`/`.`, `?` links,
// ISO dates, full SFTP path prefixes, and UTC epoch conversion)
// ---------------------------------------------------------------------------

fn parse_mlsd_line(line: &str) -> Option<RemoteEntry> {
    let (facts_part, name_part) = line.trim_end_matches(['\r', '\n']).split_once(' ')?;
    let name = name_part.trim_start();
    if name.is_empty() || name == "." || name == ".." {
        return None;
    }

    let mut is_dir = false;
    let mut is_file = false;
    let mut size = 0u64;
    let mut mtime = None;

    for fact in facts_part.split(';') {
        let Some((k, v)) = fact.split_once('=') else {
            continue;
        };
        match k.to_ascii_lowercase().as_str() {
            "type" => match v.to_ascii_lowercase().as_str() {
                "file" => is_file = true,
                "dir" => is_dir = true,
                "cdir" | "pdir" => return None,
                _ => {}
            },
            "size" => size = v.parse::<u64>().unwrap_or(0),
            "modify" => mtime = parse_mlsd_timestamp(v),
            _ => {}
        }
    }

    (is_file || is_dir).then(|| RemoteEntry {
        name: name.to_string(),
        is_dir,
        is_file,
        size,
        mtime,
        mtime_day_only: false,
    })
}

fn parse_mlsd_timestamp(raw: &str) -> Option<i64> {
    let digits = raw.split('.').next()?;
    if digits.len() < 14 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = digits[0..4].parse().ok()?;
    let month: u32 = digits[4..6].parse().ok()?;
    let day: u32 = digits[6..8].parse().ok()?;
    let hour: u32 = digits[8..10].parse().ok()?;
    let min: u32 = digits[10..12].parse().ok()?;
    let sec: u32 = digits[12..14].parse().ok()?;
    utc_to_unix_secs(year, month, day, hour, min, sec)
}

fn parse_posix_ls_line(line: &str, remote_dir: &str, now_secs: i64) -> Option<RemoteEntry> {
    let trimmed = line.trim_end_matches(['\r', '\n']).trim_start();
    if trimmed.len() < 20 || trimmed.starts_with("total ") {
        return None;
    }

    let first = trimmed.as_bytes()[0];
    let (is_file, is_dir) = match first {
        b'-' => (true, false),
        b'd' => (false, true),
        _ => return None, // Skip symlinks, sockets, devices
    };

    // Walk whitespace-separated tokens while tracking byte offsets so spaces in filenames survive!
    let mut tokens: Vec<(usize, usize, &str)> = Vec::new();
    let bytes = trimmed.as_bytes();
    let mut i = 0;
    while i < bytes.len() && tokens.len() < 9 {
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        tokens.push((start, i, &trimmed[start..i]));
    }

    if tokens.len() < 8 {
        return None;
    }
    // Validate permission string (e.g., `-rw-r--r--`, `drwxr-xr-x+`, `-rw-r--r--.`)
    if tokens[0].2.len() < 9 {
        return None;
    }

    // Col 4 is byte size (handle occasional missing group column gracefully by checking col 4 then col 3)
    let (size, date_idx) = if let Ok(sz) = tokens[4].2.parse::<u64>() {
        (sz, 5usize)
    } else if let Ok(sz) = tokens[3].2.parse::<u64>() {
        (sz, 4usize)
    } else {
        return None;
    };

    // Detect ISO (`2026-12-03 10:20`) vs POSIX (`Dec  3 10:20` / `Dec  3 2025`)
    let (mtime, mtime_day_only, name_start) = if tokens.get(date_idx)?.2.contains('-') {
        // ISO date: 2 tokens (`YYYY-MM-DD`, `HH:MM[:SS]`)
        let date_tok = tokens.get(date_idx)?.2;
        let time_tok = tokens.get(date_idx + 1)?.2;
        let mtime = parse_iso_ls_datetime(date_tok, time_tok);
        let name_tok = tokens.get(date_idx + 2)?;
        (mtime, false, name_tok.0)
    } else {
        // POSIX date: 3 tokens (`MMM`, `DD`, `HH:MM` or `YYYY`)
        let mon_tok = tokens.get(date_idx)?.2;
        let day_tok = tokens.get(date_idx + 1)?.2;
        let yr_or_time = tokens.get(date_idx + 2)?.2;
        let (mtime, day_only) =
            match parse_posix_ls_datetime(mon_tok, day_tok, yr_or_time, now_secs) {
                Some((ts, is_day_only)) => (Some(ts), is_day_only),
                None => (None, false),
            };
        let name_tok = tokens.get(date_idx + 3)?;
        (mtime, day_only, name_tok.0)
    };

    let raw_name = trimmed[name_start..].trim();
    if raw_name.is_empty() {
        return None;
    }
    let bare_name = strip_remote_dir_prefix(raw_name, remote_dir);
    if bare_name.is_empty() || bare_name == "." || bare_name == ".." {
        return None;
    }

    Some(RemoteEntry {
        name: bare_name.to_string(),
        is_dir,
        is_file,
        size,
        mtime,
        mtime_day_only,
    })
}

fn strip_remote_dir_prefix<'a>(raw_name: &'a str, remote_dir: &str) -> &'a str {
    let dir_clean = remote_dir.trim_end_matches('/');
    if !dir_clean.is_empty()
        && let Some(rest) = raw_name.strip_prefix(dir_clean)
        && let Some(bare) = rest.strip_prefix('/')
        && !bare.is_empty()
    {
        return bare;
    }
    raw_name.rsplit('/').next().unwrap_or(raw_name)
}

fn parse_iso_ls_datetime(date_tok: &str, time_tok: &str) -> Option<i64> {
    let mut d = date_tok.split('-');
    let year: i32 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    let mut t = time_tok.split(':');
    let hour: u32 = t.next()?.parse().ok()?;
    let min: u32 = t.next()?.parse().ok()?;
    let sec: u32 = t.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    utc_to_unix_secs(year, month, day, hour, min, sec)
}

fn parse_posix_ls_datetime(
    mon_tok: &str,
    day_tok: &str,
    yr_or_time: &str,
    now_secs: i64,
) -> Option<(i64, bool)> {
    let month = match mon_tok.to_ascii_lowercase().as_str() {
        "jan" => 1u32,
        "feb" => 2,
        "mar" => 3,
        "apr" => 4,
        "may" => 5,
        "jun" => 6,
        "jul" => 7,
        "aug" => 8,
        "sep" => 9,
        "oct" => 10,
        "nov" => 11,
        "dec" => 12,
        _ => return None,
    };
    let day: u32 = day_tok.parse().ok()?;
    if let Some((h_str, m_str)) = yr_or_time.split_once(':') {
        let hour: u32 = h_str.parse().ok()?;
        let min: u32 = m_str.parse().ok()?;
        let (cur_year, _, _) = unix_secs_to_ymd(now_secs);
        let mut ts = utc_to_unix_secs(cur_year, month, day, hour, min, 0)?;
        // If parsed timestamp appears more than 2 days in the future, it belongs to last year.
        if ts > now_secs.saturating_add(2 * 86_400) {
            ts = utc_to_unix_secs(cur_year - 1, month, day, hour, min, 0)?;
        }
        Some((ts, false))
    } else {
        let year: i32 = yr_or_time.parse().ok()?;
        Some((utc_to_unix_secs(year, month, day, 0, 0, 0)?, true))
    }
}

/// Howard Hinnant civil-to-days conversion (UTC Unix epoch seconds, zero external crates).
fn utc_to_unix_secs(year: i32, month: u32, day: u32, hour: u32, min: u32, sec: u32) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 || sec > 60 {
        return None;
    }
    let y = i64::from(year) - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = (y - era * 400) as u64;
    let m = u64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + (doe as i64) - 719_468;
    Some(days * 86_400 + i64::from(hour) * 3_600 + i64::from(min) * 60 + i64::from(sec))
}

fn unix_secs_to_ymd(secs: i64) -> (i32, u32, u32) {
    let z = secs.div_euclid(86_400) + 719_468;
    let era = z.div_euclid(146_097);
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (y + i64::from(m <= 2)) as i32;
    (year, m, d)
}

fn current_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Network & config parsing helpers (JSONC, FileZilla XML, Base64, paths)
// ---------------------------------------------------------------------------

fn resolve_socket_addr(host: &str, port: u16) -> Result<std::net::SocketAddr, CremlynError> {
    (host, port)
        .to_socket_addrs()
        .map_err(|e| CremlynError::Remote(format!("DNS lookup failed for `{host}`: {e}")))?
        .next()
        .ok_or_else(|| CremlynError::Remote(format!("could not resolve host `{host}`")))
}

fn normalize_remote_path(raw: &str) -> String {
    let trimmed = raw.trim().replace('\\', "/");
    if trimmed.is_empty() || trimmed == "/" {
        return String::from("/");
    }
    let with_slash = if trimmed.starts_with('/') {
        trimmed
    } else {
        format!("/{trimmed}")
    };
    with_slash.trim_end_matches('/').to_string()
}

fn join_remote_path(base: &str, child: &str) -> String {
    let clean_child = child.trim_start_matches('/');
    if base == "/" {
        format!("/{clean_child}")
    } else {
        format!("{}/{clean_child}", base.trim_end_matches('/'))
    }
}

/// Strip `//` line comments, `/* ... */` block comments, and trailing commas from VS Code JSONC.
fn strip_jsonc(raw: &str) -> String {
    let chars: Vec<char> = raw.chars().collect();
    let mut no_comments = String::with_capacity(raw.len());
    let mut i = 0;
    let mut in_string = false;
    let mut escaped = false;

    while i < chars.len() {
        let ch = chars[i];
        if in_string {
            no_comments.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            i += 1;
            continue;
        }

        if ch == '"' {
            in_string = true;
            no_comments.push(ch);
            i += 1;
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            i += 2;
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }

        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '*' {
            i += 2;
            while i + 1 < chars.len() && !(chars[i] == '*' && chars[i + 1] == '/') {
                i += 1;
            }
            i = (i + 2).min(chars.len());
            continue;
        }

        no_comments.push(ch);
        i += 1;
    }

    // Remove trailing commas before `}` or `]` outside strings.
    let bytes: Vec<char> = no_comments.chars().collect();
    let mut out = String::with_capacity(no_comments.len());
    let mut j = 0;
    in_string = false;
    escaped = false;

    while j < bytes.len() {
        let ch = bytes[j];
        if in_string {
            out.push(ch);
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            j += 1;
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            j += 1;
            continue;
        }
        if ch == ',' {
            let mut look = j + 1;
            while look < bytes.len() && bytes[look].is_whitespace() {
                look += 1;
            }
            if look < bytes.len() && matches!(bytes[look], '}' | ']') {
                j += 1;
                continue;
            }
        }
        out.push(ch);
        j += 1;
    }

    out
}

fn extract_xml_tag(block: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let rest = &block[start..];
    let end = rest.find(&close)?;
    Some(unescape_xml(rest[..end].trim()))
}

fn extract_filezilla_pass(block: &str) -> (Option<String>, bool) {
    let Some(pos) = block.find("<Pass") else {
        return (None, false);
    };
    let rest = &block[pos..];
    let Some(gt) = rest.find('>') else {
        return (None, false);
    };
    let header = &rest[..gt];
    let after_open = &rest[gt + 1..];
    let Some(close) = after_open.find("</Pass>") else {
        return (None, false);
    };
    let body = after_open[..close].trim();

    if header.contains("encoding=\"crypt\"") {
        return (None, true);
    }
    if body.is_empty() {
        return (None, false);
    }
    if header.contains("encoding=\"base64\"") {
        (decode_base64_utf8(body), false)
    } else {
        (Some(unescape_xml(body)), false)
    }
}

/// Decode FileZilla's encoded `<RemoteDir>` format (`"1 0 3 var 3 www 4 html"` → `"/var/www/html"`).
fn decode_filezilla_remote_dir(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::from("/");
    }
    if trimmed.starts_with('/') {
        return normalize_remote_path(trimmed);
    }

    // Format: `<type> <prefix_len> [<prefix>] (<seg_len> <seg>)*`
    let mut chars = trimmed.chars().peekable();
    let _server_type = read_ws_token(&mut chars);
    let prefix_len: usize = read_ws_token(&mut chars)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if prefix_len > 0 {
        skip_spaces(&mut chars);
        for _ in 0..prefix_len {
            let _ = chars.next();
        }
    }

    let mut segments = Vec::new();
    while let Some(len_tok) = read_ws_token(&mut chars) {
        let Ok(seg_len) = len_tok.parse::<usize>() else {
            break;
        };
        skip_spaces(&mut chars);
        let mut seg = String::with_capacity(seg_len);
        for _ in 0..seg_len {
            if let Some(ch) = chars.next() {
                seg.push(ch);
            }
        }
        if !seg.is_empty() {
            segments.push(seg);
        }
    }

    if segments.is_empty() {
        String::from("/")
    } else {
        format!("/{}", segments.join("/"))
    }
}

fn skip_spaces(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while chars.peek().is_some_and(|c| c.is_whitespace()) {
        chars.next();
    }
}

fn read_ws_token(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<String> {
    skip_spaces(chars);
    let mut tok = String::new();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            break;
        }
        tok.push(ch);
        chars.next();
    }
    (!tok.is_empty()).then_some(tok)
}

fn unescape_xml(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
}

fn decode_base64_utf8(input: &str) -> Option<String> {
    let mut buf = Vec::with_capacity(input.len() * 3 / 4);
    let mut val = 0u32;
    let mut bits = 0u32;

    for byte in input.bytes() {
        if byte.is_ascii_whitespace() || byte == b'=' {
            continue;
        }
        let sextet = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        val = (val << 6) | u32::from(sextet);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            buf.push(((val >> bits) & 0xFF) as u8);
        }
    }
    String::from_utf8(buf).ok()
}

/// Format current Unix time helper (used by tests).
#[cfg(test)]
fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_vscode_sftp_jsonc_with_comments_and_ignores() {
        let raw = r#"
        {
            // Production web server
            "name": "Prod PHP",
            "host": "example.com",
            "protocol": "sftp",
            "port": 2222,
            "username": "deploy",
            "remotePath": "/var/www/html/",
            "privateKeyPath": "~/.ssh/id_ed25519",
            "ignore": [
                ".git",
                "*.log",
                "cache/",
            ],
        }
        "#;
        let parsed = parse_vscode_sftp_json(Path::new("/tmp/my-app"), raw);
        assert_eq!(parsed.len(), 1);
        let r = &parsed[0];
        assert_eq!(r.target.name, "Prod PHP");
        assert_eq!(r.target.protocol, RemoteProtocol::Sftp);
        assert_eq!(r.target.host, "example.com");
        assert_eq!(r.target.port, 2222);
        assert_eq!(r.target.remote_path, "/var/www/html");
        assert_eq!(r.target.ignore_patterns, vec![".git", "*.log", "cache/"]);
        assert!(!r.target.requires_password_prompt);
    }

    #[test]
    fn parses_filezilla_sitemanager_xml_protocols_paths_and_passwords() {
        let xml = r#"
        <?xml version="1.0" encoding="UTF-8"?>
        <FileZilla3>
            <Servers>
                <Server>
                    <Host>ftp.example.com</Host>
                    <Port>21</Port>
                    <Protocol>4</Protocol>
                    <User>webuser</User>
                    <Pass encoding="base64">c2VjcmV0MTIz</Pass>
                    <Name>Shared Hosting</Name>
                    <LocalDir>/tmp/site</LocalDir>
                    <RemoteDir>1 0 11 public_html 3 app</RemoteDir>
                </Server>
                <Server>
                    <Host>vps.example.com</Host>
                    <Port>22</Port>
                    <Protocol>1</Protocol>
                    <User>root</User>
                    <Pass encoding="crypt">enc_blob</Pass>
                    <Name>Locked VPS</Name>
                    <RemoteDir>1 0 3 var 3 www</RemoteDir>
                </Server>
            </Servers>
        </FileZilla3>
        "#;

        let sites = parse_filezilla_sitemanager(xml);
        assert_eq!(sites.len(), 2);

        assert_eq!(sites[0].target.name, "Shared Hosting");
        assert_eq!(sites[0].target.protocol, RemoteProtocol::Ftps);
        assert_eq!(sites[0].target.remote_path, "/public_html/app");
        assert_eq!(sites[0].auth.password.as_deref(), Some("secret123"));
        assert!(!sites[0].target.requires_password_prompt);

        assert_eq!(sites[1].target.name, "Locked VPS");
        assert_eq!(sites[1].target.protocol, RemoteProtocol::Sftp);
        assert_eq!(sites[1].target.remote_path, "/var/www");
        assert!(sites[1].auth.password.is_none());
        assert!(sites[1].target.requires_password_prompt);

        // Verify passwords are NEVER serialized into JSON output
        let json = serde_json::to_string(&sites[0].target).unwrap_or_default();
        assert!(!json.contains("secret123"));
    }

    #[test]
    fn diff_engine_detects_remote_newer_remote_new_local_new_and_local_newer() {
        let now = now_unix_secs();
        let mut local = BTreeMap::new();
        let mut remote = BTreeMap::new();

        // Colleague edited `header.php` more recently on the server (RemoteNewer)
        local.insert(
            String::from("header.php"),
            FileMeta {
                size: 1000,
                mtime: Some(now - 600),
                mtime_day_only: false,
            },
        );
        remote.insert(
            String::from("header.php"),
            FileMeta {
                size: 1120,
                mtime: Some(now - 60),
                mtime_day_only: false,
            },
        );
        // Colleague added `colleague.php` on the server (RemoteNew)
        remote.insert(
            String::from("colleague.php"),
            FileMeta {
                size: 4096,
                mtime: Some(now - 120),
                mtime_day_only: false,
            },
        );
        // New local file (LocalNew)
        local.insert(
            String::from("index.php"),
            FileMeta {
                size: 1200,
                mtime: Some(now),
                mtime_day_only: false,
            },
        );
        // Modified locally by size (LocalNewer)
        local.insert(
            String::from("style.css"),
            FileMeta {
                size: 900,
                mtime: Some(now - 100),
                mtime_day_only: false,
            },
        );
        remote.insert(
            String::from("style.css"),
            FileMeta {
                size: 850,
                mtime: Some(now - 100),
                mtime_day_only: false,
            },
        );
        // Unchanged within 65s POSIX ls -l tolerance
        local.insert(
            String::from("logo.png"),
            FileMeta {
                size: 5000,
                mtime: Some(now),
                mtime_day_only: false,
            },
        );
        remote.insert(
            String::from("logo.png"),
            FileMeta {
                size: 5000,
                mtime: Some(now - 40),
                mtime_day_only: false,
            },
        );
        // Unchanged 2024 file where POSIX `ls -l` omitted HH:MM (`Aug 23  2024` -> 00:00 UTC)
        let aug23_midnight = utc_to_unix_secs(2024, 8, 23, 0, 0, 0);
        let aug23_local = utc_to_unix_secs(2024, 8, 23, 9, 5, 48);
        local.insert(
            String::from("assets/old.js"),
            FileMeta {
                size: 784,
                mtime: aug23_local,
                mtime_day_only: false,
            },
        );
        remote.insert(
            String::from("assets/old.js"),
            FileMeta {
                size: 784,
                mtime: aug23_midnight,
                mtime_day_only: true,
            },
        );

        let (items, unchanged) = compute_sync_diff(&local, &remote);
        assert_eq!(unchanged, 2);
        assert_eq!(items.len(), 4);
        // Remote changes MUST appear first so colleague work is spotted before uploading
        assert_eq!(items[0].relative_path, "header.php");
        assert_eq!(items[0].kind, SyncItemKind::RemoteNewer);
        assert_eq!(items[1].relative_path, "colleague.php");
        assert_eq!(items[1].kind, SyncItemKind::RemoteNew);
        assert_eq!(items[2].relative_path, "index.php");
        assert_eq!(items[2].kind, SyncItemKind::LocalNew);
        assert_eq!(items[3].relative_path, "style.css");
        assert_eq!(items[3].kind, SyncItemKind::LocalNewer);

        let custom = vec![
            String::from("*.log"),
            String::from("dist/"),
            String::from("**/storage/**"),
        ];
        assert!(is_ignored_rel_path(".env", &custom));
        assert!(is_ignored_rel_path(".env.production", &custom));
        assert!(is_ignored_rel_path(".git/HEAD", &custom));
        assert!(is_ignored_rel_path("debug.log", &custom));
        assert!(is_ignored_rel_path("dist/bundle.js", &custom));
        assert!(is_ignored_rel_path("app/storage/cache.dat", &custom));
        assert!(!is_ignored_rel_path("src/index.php", &custom));
    }

    #[test]
    fn parses_mlsd_and_resilient_posix_ls_including_sftp_full_paths_and_acls() {
        let mlsd = "type=file;size=2048;modify=20261203102030; my file.php\r\n";
        let m = parse_mlsd_line(mlsd);
        assert!(m.is_some());
        if let Some(e) = m {
            assert_eq!(e.name, "my file.php");
            assert!(e.is_file);
            assert_eq!(e.size, 2048);
            assert!(e.mtime.is_some());
        }

        let now = utc_to_unix_secs(2026, 12, 3, 12, 0, 0).unwrap_or(0);
        // SFTP full-path + `?` link count + ACL `+` suffix
        let sftp_line =
            "-rw-r--r--+   ? 1000     1000         1234 Dec  3 10:20 /var/www/html/index.php";
        let p = parse_posix_ls_line(sftp_line, "/var/www/html", now);
        assert!(p.is_some());
        if let Some(e) = p {
            assert_eq!(e.name, "index.php");
            assert!(e.is_file);
            assert_eq!(e.size, 1234);
            assert_eq!(e.mtime, utc_to_unix_secs(2026, 12, 3, 10, 20, 0));
        }

        // ISO date + SELinux `.` suffix + spaces in filename
        let iso_line = "drwxr-xr-x. 2 www-data www-data 4096 2026-12-03 09:15 my assets";
        let d = parse_posix_ls_line(iso_line, "/public_html", now);
        assert!(d.is_some());
        if let Some(e) = d {
            assert_eq!(e.name, "my assets");
            assert!(e.is_dir);
        }

        // SFTP batch output with `cd` + `ls -ln` ignores `cd` prompts cleanly
        let stdout = "\
sftp> cd \"/var/www/html\"
sftp> ls -ln
-rw-r--r--    1 1000     1000         1234 Dec  3 10:20 index.php
drwxr-xr-x    2 1000     1000         4096 Dec  3 10:20 assets
sftp> -cd \"/var/www/html/assets\"
sftp> -ls -ln
-rw-r--r--    1 1000     1000          512 Dec  3 10:15 app.css
";
        let sections = split_sftp_ls_sections(stdout);
        assert_eq!(sections.len(), 2);
        assert_eq!(sections[0].len(), 2);
        assert_eq!(sections[1].len(), 1);

        let find_line = "1796269800.123456 2048 app/Http/My Controller.php";
        let parsed_find = parse_find_printf_line(find_line);
        assert!(parsed_find.is_some());
        if let Some((rel, meta)) = parsed_find {
            assert_eq!(rel, "app/Http/My Controller.php");
            assert_eq!(meta.size, 2048);
            assert_eq!(meta.mtime, Some(1_796_269_800));
        }
    }

    #[test]
    fn full_glob_matcher_handles_vscode_sftp_patterns_and_negation() {
        let patterns: Vec<String> = [
            "**/main-local.php",
            "public_html/assets/**",
            "hwp/frontend/web/images/uploads/**",
            "**/runtime/**",
            "**/.gemini/**",
            "**/foo/bar/**",
            "docs/*",
            "*.{md,log}",
            "!README.md",
            "gsap-public",
            "access-logs",
            "www",
        ]
        .iter()
        .map(|s| (*s).to_string())
        .collect();

        assert!(is_ignored_rel_path(
            "hwp/common/config/main-local.php",
            &patterns
        ));
        assert!(is_ignored_rel_path("public_html/assets", &patterns));
        assert!(is_ignored_rel_path(
            "public_html/assets/abc123/app.js",
            &patterns
        ));
        assert!(!is_ignored_rel_path(
            "other/public_html/assets/app.js",
            &patterns
        ));
        assert!(is_ignored_rel_path(
            "hwp/frontend/web/images/uploads/hero.png",
            &patterns
        ));
        assert!(is_ignored_rel_path("hwp/backend/runtime", &patterns));
        assert!(is_ignored_rel_path(
            "hwp/backend/runtime/logs/app.log",
            &patterns
        ));
        assert!(is_ignored_rel_path(".gemini/settings.json", &patterns));
        assert!(is_ignored_rel_path("x/foo/bar/baz.php", &patterns));
        assert!(is_ignored_rel_path(
            "docs/superpowers/plans/plan.txt",
            &patterns
        ));
        assert!(is_ignored_rel_path("AGENTS.md", &patterns));
        assert!(!is_ignored_rel_path("README.md", &patterns));
        assert!(is_ignored_rel_path("gsap-public/dist/gsap.js", &patterns));
        assert!(is_ignored_rel_path("access-logs", &patterns));
        assert!(is_ignored_rel_path("www/index.php", &patterns));
        assert!(!is_ignored_rel_path(
            "hwp/backend/views/contact-message/index.php",
            &patterns
        ));
    }

    #[test]
    fn tz_offset_correction_and_sha256_work_accurately() {
        // FIPS 180-4 SHA-256 test vectors
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let parsed = parse_sha256sum_line(
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad  hwp/index.php",
        );
        assert_eq!(
            parsed,
            Some((
                String::from("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"),
                String::from("hwp/index.php")
            ))
        );

        // Server reporting +07:00 (+25200s) local time across 6 identical-size files
        let base = 1_796_200_000i64;
        let mut local = BTreeMap::new();
        let mut remote = BTreeMap::new();
        for i in 0..6 {
            let name = format!("f{i}.php");
            local.insert(
                name.clone(),
                FileMeta {
                    size: 1000 + i as u64,
                    mtime: Some(base + i * 100),
                    mtime_day_only: false,
                },
            );
            remote.insert(
                name,
                FileMeta {
                    size: 1000 + i as u64,
                    mtime: Some(base + i * 100 + 25_200),
                    mtime_day_only: false,
                },
            );
        }
        adjust_remote_tz_offset(&local, &mut remote);
        let (items, unchanged) = compute_sync_diff(&local, &remote);
        assert!(items.is_empty());
        assert_eq!(unchanged, 6);
    }

    #[test]
    fn parses_vscode_sftp_profiles_and_context() {
        let raw = r#"{
            "host": "base.example.com",
            "protocol": "ftp",
            "defaultProfile": "prod",
            "ignore": ["**/vendor/**"],
            "profiles": {
                "prod": {
                    "host": "prod.example.com",
                    "context": "hwp",
                    "ignore": ["docs/*"]
                }
            }
        }"#;
        let parsed = parse_vscode_sftp_json(Path::new("/tmp/proj"), raw);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].target.host, "prod.example.com");
        assert_eq!(
            parsed[0].target.local_path,
            Some(PathBuf::from("/tmp/proj/hwp"))
        );
        assert_eq!(
            parsed[0].target.ignore_patterns,
            vec!["**/vendor/**", "docs/*"]
        );
    }

    #[test]
    fn filter_paths_and_add_remote_ignore_pattern_work_cleanly()
    -> Result<(), Box<dyn std::error::Error>> {
        let report = SyncDiffReport {
            target_name: String::from("Clloo"),
            protocol: RemoteProtocol::Sftp,
            host: String::from("example.com"),
            remote_path: String::from("/html"),
            local_root: PathBuf::from("/tmp/clloo"),
            items: vec![
                SyncItem {
                    relative_path: String::from("a.php"),
                    kind: SyncItemKind::LocalNew,
                    local_size: Some(100),
                    remote_size: None,
                    local_mtime: None,
                    remote_mtime: None,
                },
                SyncItem {
                    relative_path: String::from("b.php"),
                    kind: SyncItemKind::LocalNewer,
                    local_size: Some(250),
                    remote_size: Some(200),
                    local_mtime: None,
                    remote_mtime: None,
                },
                SyncItem {
                    relative_path: String::from("c.php"),
                    kind: SyncItemKind::RemoteNewer,
                    local_size: Some(300),
                    remote_size: Some(350),
                    local_mtime: None,
                    remote_mtime: None,
                },
            ],
            remote_newer_count: 1,
            remote_new_count: 0,
            local_new_count: 1,
            local_newer_count: 1,
            unchanged_count: 10,
            remote_file_count: 12,
            upload_bytes: 350,
            pull_bytes: 350,
        };
        let selected: HashSet<String> = [String::from("b.php")].into_iter().collect();
        let filtered = report.filter_paths(&selected);
        assert_eq!(filtered.items.len(), 1);
        assert_eq!(filtered.pending_upload_count(), 1);
        assert_eq!(filtered.pending_pull_count(), 0);
        assert_eq!(filtered.upload_bytes, 250);
        assert_eq!(filtered.pull_bytes, 0);

        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let dir = env::temp_dir().join(format!("cremlyn-ign-{}-{nanos}", std::process::id()));
        fs::create_dir_all(dir.join(".vscode"))?;
        let sftp_json = dir.join(".vscode").join("sftp.json");
        fs::write(
            &sftp_json,
            "{\n    \"host\": \"example.com\",\n    \"ignore\": [\n        \"**/.git\"\n    ]\n}\n",
        )?;

        let saved = add_remote_ignore_pattern(&dir, "**/assets/plugins")?;
        assert_eq!(saved, sftp_json);
        let raw = fs::read_to_string(&sftp_json)?;
        let parsed = parse_vscode_sftp_json(&dir, &raw);
        assert_eq!(
            parsed[0].target.ignore_patterns,
            vec!["**/.git", "**/assets/plugins"]
        );
        // Duplicate pattern is idempotent
        let _ = add_remote_ignore_pattern(&dir, "**/assets/plugins")?;
        let raw2 = fs::read_to_string(&sftp_json)?;
        assert_eq!(raw, raw2);

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn verified_cache_requires_matching_remote_and_local_metadata()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = env::temp_dir().join(format!("cremlyn-cache-test-{}", std::process::id()));
        fs::create_dir_all(&root)?;
        let file = root.join("file.php");
        fs::write(&file, b"same")?;
        let item = SyncItem {
            relative_path: "file.php".into(),
            kind: SyncItemKind::RemoteNewer,
            local_size: Some(4),
            remote_size: Some(4),
            local_mtime: Some(
                fs::metadata(&file)?
                    .modified()?
                    .duration_since(UNIX_EPOCH)?
                    .as_secs() as i64,
            ),
            remote_mtime: Some(1_796_999_999),
        };
        let entry = verified_cache_entry(&root, &item).expect("metadata available");
        assert_eq!(Some(entry.clone()), verified_cache_entry(&root, &item));
        let cache_file = root.join("cache/verified.json");
        let entries = BTreeMap::from([(item.relative_path.clone(), entry.clone())]);
        write_verified_cache_file(&cache_file, &entries)?;
        assert_eq!(read_verified_cache_file(&cache_file)?, entries);
        let remote = BTreeMap::from([(
            item.relative_path.clone(),
            FileMeta {
                size: 4,
                mtime: item.remote_mtime,
                mtime_day_only: false,
            },
        )]);
        let mut candidates = vec![item.clone()];
        let mut unchanged = 0;
        apply_verified_cache(
            &root,
            &mut candidates,
            &remote,
            &read_verified_cache_file(&cache_file)?,
            &mut unchanged,
        );
        assert!(candidates.is_empty());
        assert_eq!(unchanged, 1);
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&cache_file)?.permissions().mode() & 0o777,
            0o600
        );
        let mut changed_remote = item.clone();
        changed_remote.remote_mtime = Some(1_797_000_000);
        assert_ne!(
            Some(entry.clone()),
            verified_cache_entry(&root, &changed_remote)
        );
        let mut stale = vec![changed_remote];
        apply_verified_cache(&root, &mut stale, &remote, &entries, &mut unchanged);
        assert_eq!(stale.len(), 1);
        fs::write(&file, b"longer")?;
        assert_ne!(Some(entry), verified_cache_entry(&root, &item));
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn full_recheck_includes_files_with_identical_metadata() {
        let meta = FileMeta {
            size: 4,
            mtime: Some(1_796_999_999),
            mtime_day_only: false,
        };
        let local = BTreeMap::from([(String::from("same-size.php"), meta.clone())]);
        let remote = BTreeMap::from([(String::from("same-size.php"), meta)]);
        let (mut items, mut unchanged) = compute_sync_diff(&local, &remote);
        assert!(items.is_empty());
        include_matching_metadata_candidates(&mut items, &local, &remote, &mut unchanged);
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].relative_path, "same-size.php");
        assert_eq!(unchanged, 0);
    }

    #[test]
    fn sftp_verification_limits_work_for_large_projects() {
        let mut candidates: Vec<(String, u64)> =
            (0..301).map(|i| (format!("file-{i}"), 60_000)).collect();
        candidates.push((String::from("large"), 10_000_000));
        let selected = sftp_verify_candidates(&candidates);
        assert_eq!(selected.len(), 32);
        assert!(!selected.iter().any(|name| name == "large"));
    }

    #[test]
    fn file_comparison_checks_content_across_buffer_boundaries()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = env::temp_dir().join(format!(
            "cremlyn-compare-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        fs::create_dir(&dir)?;
        let a = dir.join("a");
        let b = dir.join("b");
        let bytes = vec![7; 70_000];
        fs::write(&a, &bytes)?;
        fs::write(&b, &bytes)?;
        assert!(files_equal(&a, &b)?);
        let mut changed = bytes;
        changed[69_999] = 8;
        fs::write(&b, changed)?;
        assert!(!files_equal(&a, &b)?);
        fs::write(&b, [])?;
        assert!(!files_equal(&a, &b)?);
        fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[test]
    fn select_verify_candidates_and_ftp_target_helpers_work_cleanly() {
        let candidates = vec![
            (String::from("z/big.webp"), 400_000),
            (String::from("b/medium.php"), 1_500),
            (String::from("a/tiny.js"), 400),
            (String::from("c/too_large.bin"), 900_000),
        ];
        // Packs smallest first (`a/tiny.js` + `b/medium.php`) inside 5_000B budget, sorted by path
        let chosen = select_verify_candidates(&candidates, 10, 512 * 1024, 5_000);
        assert_eq!(chosen, vec!["a/tiny.js", "b/medium.php"]);

        assert_eq!(
            ftp_target_dir_and_name(
                "/domains/mpsi/public_html",
                "frontend/web/images/power-tool-&-accessories/pic.webp",
            ),
            Some((
                String::from(
                    "/domains/mpsi/public_html/frontend/web/images/power-tool-&-accessories"
                ),
                String::from("pic.webp"),
            ))
        );
    }

    #[test]
    fn extract_ftp_sha256_digest_parses_cpanel_and_pureftpd_replies() {
        let hex = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

        // cPanel/ProFTPD `SITE XSHA256` replies with a byte-offset prefix plus the path.
        assert_eq!(
            extract_ftp_sha256_digest(&format!("213 SHA256 0-{hex} ./app.php")),
            Some(String::from(hex))
        );
        // Pure-FTPd replies with the bare digest after the status code.
        assert_eq!(
            extract_ftp_sha256_digest(&format!("213 {hex}")),
            Some(String::from(hex))
        );
        // Some servers use 250 for the same payload.
        assert_eq!(
            extract_ftp_sha256_digest(&format!("250 {hex}")),
            Some(String::from(hex))
        );
        // Digest is normalised to lowercase regardless of server casing.
        assert_eq!(
            extract_ftp_sha256_digest(&format!("213 {}", hex.to_uppercase())),
            Some(String::from(hex))
        );

        // An MD5-length digest must not be mistaken for a SHA-256 one.
        assert_eq!(
            extract_ftp_sha256_digest("213 d41d8cd98f00b204e9800998ecf8427e"),
            None
        );
        // Unsupported command and junk replies stay undecided.
        assert_eq!(
            extract_ftp_sha256_digest("500 XSHA256: command not understood"),
            None
        );
        assert_eq!(extract_ftp_sha256_digest("213 OK"), None);
        assert_eq!(extract_ftp_sha256_digest(""), None);
    }
}
