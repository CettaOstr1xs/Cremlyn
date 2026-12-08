//! Per-project database configuration detection, profile persistence, and pure-Rust connectivity checks.
//!
//! Parses non-secret database connection metadata from `.env` files, Laravel `config/database.php`,
//! Yii2/Yii3 config files (`common/config/main-local.php`, `config/db.php`), Compose manifests, and
//! hosting mirrors (e.g., `hwp (cPanel)/hwp/...`), while masking password values (`has_password`).

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use crate::env::is_non_app_mirror_dir;
use crate::error::CremlynError;

/// Detected or configured database connection settings for a project (passwords never stored/shown).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectDbConfig {
    /// Engine display name (`PostgreSQL`, `MySQL`, `MariaDB`, `SQLite`, `Redis`).
    pub engine: String,
    /// Hostname or IP address (empty for file-backed SQLite).
    pub host: String,
    /// Optional TCP port (`5432`, `3306`, `6379`, etc.).
    pub port: Option<u16>,
    /// Database schema name or relative SQLite file path.
    pub database: String,
    /// Username if specified.
    pub username: String,
    /// Whether a non-empty password was detected in the project's local config.
    pub has_password: bool,
    /// Human-readable origin of this detection (e.g. `.env`, `common/config/main-local.php`).
    pub source: String,
}

impl ProjectDbConfig {
    /// Default port for known network database engines.
    #[must_use]
    pub fn default_port_for_engine(engine: &str) -> Option<u16> {
        match engine.to_ascii_lowercase().as_str() {
            "postgresql" | "postgres" | "pgsql" => Some(5432),
            "mysql" | "mariadb" => Some(3306),
            "supabase" => Some(54321),
            "firebase" | "firestore" => Some(8080),
            "redis" => Some(6379),
            "mongodb" | "mongo" => Some(27017),
            _ => None,
        }
    }

    /// Normalize user-facing engine labels consistently across parsers and UI.
    #[must_use]
    pub fn normalize_engine(raw: &str) -> String {
        match raw.trim().to_ascii_lowercase().as_str() {
            "pgsql" | "postgres" | "postgresql" => String::from("PostgreSQL"),
            "mysql" | "mysqli" | "pdo_mysql" => String::from("MySQL"),
            "mariadb" => String::from("MariaDB"),
            "sqlite" | "sqlite3" => String::from("SQLite"),
            "firebase" | "firestore" => String::from("Firebase"),
            "supabase" => String::from("Supabase"),
            "redis" => String::from("Redis"),
            other if !other.is_empty() => raw.trim().to_string(),
            _ => String::from("PostgreSQL"),
        }
    }

    /// Cycle through curated local database engines in the interactive TUI editor.
    #[must_use]
    pub fn cycle_engine(current: &str, forward: bool) -> &'static str {
        const ENGINES: [&str; 6] = [
            "PostgreSQL",
            "MySQL",
            "MariaDB",
            "SQLite",
            "Firebase",
            "Supabase",
        ];
        let norm = Self::normalize_engine(current);
        let idx = ENGINES.iter().position(|&e| e == norm).unwrap_or(0);
        let next = if forward {
            (idx + 1) % ENGINES.len()
        } else {
            (idx + ENGINES.len() - 1) % ENGINES.len()
        };
        ENGINES[next]
    }
}

/// User-saved non-secret database override persisted in `~/.config/cremlyn/databases.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SavedDbProfile {
    /// Engine (`PostgreSQL`, `MySQL`, `MariaDB`, `SQLite`).
    pub engine: String,
    /// Hostname or IP.
    pub host: String,
    /// TCP port (`None` for SQLite).
    pub port: Option<u16>,
    /// Database name or SQLite file path.
    pub database: String,
    /// Database username.
    pub username: String,
}

impl SavedDbProfile {
    /// Convert a saved profile into a [`ProjectDbConfig`] annotated with `has_password`.
    #[must_use]
    pub fn to_config(&self, has_password: bool) -> ProjectDbConfig {
        ProjectDbConfig {
            engine: ProjectDbConfig::normalize_engine(&self.engine),
            host: self.host.clone(),
            port: self.port,
            database: self.database.clone(),
            username: self.username.clone(),
            has_password,
            source: String::from("Cremlyn profile"),
        }
    }
}

/// Outcome of a pure-Rust connectivity check against a project's configured database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DbCheckResult {
    /// Whether the target TCP socket accepted a connection or the SQLite file opened read-only.
    pub ok: bool,
    /// Concise status summary shown in the UI.
    pub message: String,
}

/// Resolve `~/.config/cremlyn/databases.json` respecting `$XDG_CONFIG_HOME`.
#[must_use]
pub fn default_databases_config_path() -> PathBuf {
    if let Ok(xdg) = env::var("XDG_CONFIG_HOME")
        && !xdg.is_empty()
    {
        return PathBuf::from(xdg).join("cremlyn").join("databases.json");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("databases.json");
    }
    PathBuf::from("databases.json")
}

/// Load saved per-project database profiles from the default XDG config path.
#[must_use]
pub fn load_db_profiles() -> BTreeMap<PathBuf, SavedDbProfile> {
    load_db_profiles_from(&default_databases_config_path())
}

/// Load saved per-project database profiles from `path`.
#[must_use]
pub fn load_db_profiles_from(path: &Path) -> BTreeMap<PathBuf, SavedDbProfile> {
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    let Ok(parsed) = serde_json::from_str::<BTreeMap<String, SavedDbProfile>>(&raw) else {
        return BTreeMap::new();
    };
    parsed
        .into_iter()
        .map(|(k, v)| (PathBuf::from(k), v))
        .collect()
}

/// Save a per-project database override to the default XDG config path.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] on failure.
pub fn save_db_profile(project_path: &Path, profile: &SavedDbProfile) -> Result<(), CremlynError> {
    save_db_profile_to(&default_databases_config_path(), project_path, profile)
}

/// Save a per-project database override to `config_path`.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::System`] on failure.
pub fn save_db_profile_to(
    config_path: &Path,
    project_path: &Path,
    profile: &SavedDbProfile,
) -> Result<(), CremlynError> {
    if let Some(parent) = config_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let key = fs::canonicalize(project_path).unwrap_or_else(|_| project_path.to_path_buf());
    let mut all = load_db_profiles_from(config_path);
    all.insert(key, profile.clone());
    let string_map: BTreeMap<String, SavedDbProfile> = all
        .into_iter()
        .map(|(p, v)| (p.to_string_lossy().into_owned(), v))
        .collect();
    let json = serde_json::to_string_pretty(&string_map)
        .map_err(|e| CremlynError::System(format!("failed to serialize databases.json: {e}")))?;
    fs::write(config_path, format!("{json}\n"))?;
    Ok(())
}

/// Detect database configuration for `project_dir` (including nested app dirs in hosting mirrors).
///
/// Reads non-secret metadata only; passwords are never returned or stored.
#[must_use]
pub fn detect_project_db_config(project_dir: &Path) -> Option<ProjectDbConfig> {
    if let Some(cfg) = detect_db_in_dir(project_dir, None) {
        return Some(cfg);
    }

    let is_hosting_mirror = project_dir.join(".cpanel").is_dir()
        || project_dir.join("public_html").is_dir()
        || project_dir.join("htdocs").is_dir();
    if is_hosting_mirror && let Ok(entries) = fs::read_dir(project_dir) {
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let path = e.path();
                (!is_non_app_mirror_dir(&name) && path.is_dir()).then_some(path)
            })
            .collect();
        subdirs.sort();
        for sub in subdirs.into_iter().take(16) {
            let subname = sub.file_name().and_then(|n| n.to_str());
            if let Some(cfg) = detect_db_in_dir(&sub, subname) {
                return Some(cfg);
            }
        }
    }

    None
}

fn detect_db_in_dir(dir: &Path, subprefix: Option<&str>) -> Option<ProjectDbConfig> {
    let prefix_source = |name: &str| match subprefix {
        Some(sub) => format!("{sub}/{name}"),
        None => name.to_string(),
    };

    let env_cfg = [".env", ".env.local"]
        .iter()
        .find_map(|name| parse_env_db(dir, name, &prefix_source(name)));

    let yii_cfg = [
        "common/config/main-local.php",
        "config/db.php",
        "frontend/config/main-local.php",
        "backend/config/main-local.php",
    ]
    .iter()
    .find_map(|rel| parse_php_dsn_db(&dir.join(rel), &prefix_source(rel)));

    if let (Some(mut env_c), Some(yii_c)) = (env_cfg.clone(), yii_cfg.clone()) {
        // Combine Yii DSN driver details with concrete `.env` values when both are present.
        if env_c.database.is_empty() {
            env_c.database = yii_c.database;
        }
        if env_c.username.is_empty() {
            env_c.username = yii_c.username;
        }
        if env_c.host.is_empty() {
            env_c.host = yii_c.host;
        }
        if env_c.port.is_none() {
            env_c.port = yii_c.port;
        }
        env_c.has_password |= yii_c.has_password;
        env_c.source = format!("{} + {}", yii_c.source, env_c.source);
        return Some(env_c);
    }
    if let Some(cfg) = env_cfg.or(yii_cfg) {
        return Some(cfg);
    }

    if let Some(cfg) = parse_laravel_database_php(dir, &prefix_source("config/database.php")) {
        return Some(cfg);
    }

    if let Some(cfg) = parse_supabase_project(dir, subprefix) {
        return Some(cfg);
    }

    if let Some(cfg) = parse_firebase_project(dir, subprefix) {
        return Some(cfg);
    }

    for rel in ["compose.yaml", "docker-compose.yml"] {
        if let Some(cfg) = parse_compose_db(&dir.join(rel), &prefix_source(rel)) {
            return Some(cfg);
        }
    }

    if let Some(rel) = find_local_sqlite_file(dir) {
        return Some(ProjectDbConfig {
            engine: String::from("SQLite"),
            host: String::new(),
            port: None,
            database: prefix_source(&rel),
            username: String::new(),
            has_password: false,
            source: prefix_source(&rel),
        });
    }

    if let Some(cfg) = detect_db_from_manifests(dir, subprefix) {
        return Some(cfg);
    }

    None
}

fn parse_env_db(dir: &Path, filename: &str, source_label: &str) -> Option<ProjectDbConfig> {
    let raw = fs::read_to_string(dir.join(filename)).ok()?;
    let mut vars: BTreeMap<String, String> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let clean = trimmed.strip_prefix("export ").unwrap_or(trimmed);
        let Some((k, v)) = clean.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = strip_quotes(v.trim());
        vars.insert(key.to_string(), val);
    }

    if let Some(url) = vars.get("DATABASE_URL")
        && let Some(parsed) = parse_database_url(url, source_label)
    {
        return Some(parsed);
    }

    if let Some(parsed) = parse_env_supabase(&vars, source_label) {
        return Some(parsed);
    }

    if let Some(parsed) = parse_env_firebase(&vars, source_label) {
        return Some(parsed);
    }

    let conn = vars
        .get("DB_CONNECTION")
        .or_else(|| vars.get("DB_DRIVER"))
        .map(String::as_str)
        .unwrap_or("");
    let host = vars.get("DB_HOST").cloned().unwrap_or_default();
    let port_val = vars
        .get("DB_PORT")
        .and_then(|p| p.parse::<u16>().ok())
        .filter(|&p| p > 0);
    let mut database = vars
        .get("DB_DATABASE")
        .or_else(|| vars.get("DB_NAME"))
        .cloned()
        .unwrap_or_default();
    let username = vars
        .get("DB_USERNAME")
        .or_else(|| vars.get("DB_USER"))
        .cloned()
        .unwrap_or_default();
    let has_password = vars
        .get("DB_PASSWORD")
        .or_else(|| vars.get("DB_PASS"))
        .is_some_and(|p| !p.is_empty());

    if conn.is_empty() && host.is_empty() && database.is_empty() {
        return None;
    }

    let engine = ProjectDbConfig::normalize_engine(if conn.is_empty() {
        match port_val {
            Some(3306) => "MySQL",
            Some(6379) => "Redis",
            _ => "PostgreSQL",
        }
    } else {
        conn
    });

    if engine == "SQLite" {
        if database.is_empty() && dir.join("database/database.sqlite").is_file() {
            database = String::from("database/database.sqlite");
        }
        return Some(ProjectDbConfig {
            engine,
            host: String::new(),
            port: None,
            database,
            username: String::new(),
            has_password: false,
            source: source_label.to_string(),
        });
    }

    let resolved_port = port_val.or_else(|| ProjectDbConfig::default_port_for_engine(&engine));
    Some(ProjectDbConfig {
        engine,
        host: if host.is_empty() {
            String::from("127.0.0.1")
        } else {
            host
        },
        port: resolved_port,
        database,
        username,
        has_password,
        source: source_label.to_string(),
    })
}

fn parse_database_url(raw_url: &str, source_label: &str) -> Option<ProjectDbConfig> {
    let (scheme, rest) = raw_url.split_once("://")?;
    let engine = ProjectDbConfig::normalize_engine(scheme.split('+').next().unwrap_or(scheme));
    if engine == "SQLite" {
        let path = rest.strip_prefix('/').unwrap_or(rest).to_string();
        return Some(ProjectDbConfig {
            engine,
            host: String::new(),
            port: None,
            database: path,
            username: String::new(),
            has_password: false,
            source: source_label.to_string(),
        });
    }
    let (authority_and_creds, path_part) = match rest.split_once('/') {
        Some((a, p)) => (a, p.split('?').next().unwrap_or("").to_string()),
        None => (rest, String::new()),
    };
    let (creds, host_port) = match authority_and_creds.rsplit_once('@') {
        Some((c, hp)) => (Some(c), hp),
        None => (None, authority_and_creds),
    };
    let (username, has_password) = match creds {
        Some(c) => match c.split_once(':') {
            Some((u, p)) => (u.to_string(), !p.is_empty()),
            None => (c.to_string(), false),
        },
        None => (String::new(), false),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (
            h.to_string(),
            p.parse::<u16>()
                .ok()
                .or_else(|| ProjectDbConfig::default_port_for_engine(&engine)),
        ),
        _ => (
            host_port.to_string(),
            ProjectDbConfig::default_port_for_engine(&engine),
        ),
    };
    Some(ProjectDbConfig {
        engine,
        host: if host.is_empty() {
            String::from("127.0.0.1")
        } else {
            host
        },
        port,
        database: path_part,
        username,
        has_password,
        source: source_label.to_string(),
    })
}

fn parse_php_dsn_db(path: &Path, source_label: &str) -> Option<ProjectDbConfig> {
    let raw = fs::read_to_string(path).ok()?;
    let lower = raw.to_ascii_lowercase();
    let dsn_prefix = ["pgsql:", "mysql:", "sqlite:"].iter().find_map(|prefix| {
        lower
            .find(prefix)
            .map(|idx| (&raw[idx..], &lower[idx..], *prefix))
    });

    let (_, slice_lower, prefix) = dsn_prefix?;
    let engine = ProjectDbConfig::normalize_engine(prefix.trim_end_matches(':'));
    let line_end = slice_lower.find('\n').unwrap_or(slice_lower.len());
    let dsn_segment = &dsn_prefix?.0[..line_end];

    if engine == "SQLite" {
        let db_path = dsn_segment
            .split_once("sqlite:")
            .map(|(_, rhs)| trim_php_token(rhs))
            .unwrap_or_default();
        return Some(ProjectDbConfig {
            engine,
            host: String::new(),
            port: None,
            database: db_path,
            username: String::new(),
            has_password: false,
            source: source_label.to_string(),
        });
    }

    let host = extract_dsn_param(dsn_segment, "host").unwrap_or_else(|| String::from("127.0.0.1"));
    let port = extract_dsn_param(dsn_segment, "port")
        .and_then(|p| p.parse::<u16>().ok())
        .or_else(|| ProjectDbConfig::default_port_for_engine(&engine));
    let database = extract_dsn_param(dsn_segment, "dbname").unwrap_or_default();
    let username = extract_php_array_string(&raw, "username").unwrap_or_default();
    let has_password = extract_php_array_string(&raw, "password").is_some_and(|p| !p.is_empty());

    Some(ProjectDbConfig {
        engine,
        host,
        port,
        database,
        username,
        has_password,
        source: source_label.to_string(),
    })
}

fn parse_laravel_database_php(dir: &Path, source_label: &str) -> Option<ProjectDbConfig> {
    let raw = fs::read_to_string(dir.join("config/database.php")).ok()?;
    let lower = raw.to_ascii_lowercase();
    let idx = lower.find("'default'")?;
    let line = &raw[idx..].lines().next()?;
    let engine = if line.contains("pgsql") {
        "PostgreSQL"
    } else if line.contains("mariadb") {
        "MariaDB"
    } else if line.contains("mysql") {
        "MySQL"
    } else if line.contains("sqlite") {
        "SQLite"
    } else {
        return None;
    };
    let is_sqlite = engine == "SQLite";
    Some(ProjectDbConfig {
        engine: engine.to_string(),
        host: if is_sqlite {
            String::new()
        } else {
            String::from("127.0.0.1")
        },
        port: ProjectDbConfig::default_port_for_engine(engine),
        database: if is_sqlite {
            String::from("database/database.sqlite")
        } else {
            String::new()
        },
        username: String::new(),
        has_password: false,
        source: source_label.to_string(),
    })
}

fn parse_compose_db(path: &Path, source_label: &str) -> Option<ProjectDbConfig> {
    let raw = fs::read_to_string(path).ok()?;
    let lower = raw.to_ascii_lowercase();
    let engine = if lower.contains("image: postgres") || lower.contains("image: \"postgres") {
        "PostgreSQL"
    } else if lower.contains("image: mariadb") || lower.contains("image: \"mariadb") {
        "MariaDB"
    } else if lower.contains("image: mysql") || lower.contains("image: \"mysql") {
        "MySQL"
    } else {
        return None;
    };
    let database =
        extract_compose_env(&raw, &["POSTGRES_DB", "MYSQL_DATABASE", "MARIADB_DATABASE"])
            .unwrap_or_default();
    let username = extract_compose_env(&raw, &["POSTGRES_USER", "MYSQL_USER", "MARIADB_USER"])
        .unwrap_or_default();
    let has_password = extract_compose_env(
        &raw,
        &[
            "POSTGRES_PASSWORD",
            "MYSQL_PASSWORD",
            "MYSQL_ROOT_PASSWORD",
            "MARIADB_PASSWORD",
        ],
    )
    .is_some_and(|p| !p.is_empty());

    Some(ProjectDbConfig {
        engine: engine.to_string(),
        host: String::from("127.0.0.1"),
        port: ProjectDbConfig::default_port_for_engine(engine),
        database,
        username,
        has_password,
        source: source_label.to_string(),
    })
}

fn extract_compose_env(raw: &str, keys: &[&str]) -> Option<String> {
    for line in raw.lines() {
        let clean = line.trim().trim_start_matches('-').trim();
        for key in keys {
            if let Some(rest) = clean.strip_prefix(key)
                && let Some(val) = rest
                    .trim_start()
                    .strip_prefix(':')
                    .or_else(|| rest.trim_start().strip_prefix('='))
            {
                let v = strip_quotes(val.trim());
                if !v.is_empty() {
                    return Some(v);
                }
            }
        }
    }
    None
}

fn extract_dsn_param(segment: &str, key: &str) -> Option<String> {
    let needle = format!("{key}=");
    let idx = segment.find(&needle)?;
    let rhs = &segment[idx + needle.len()..];
    let end = rhs
        .find([';', '\'', '"', ' ', ',', ')'])
        .unwrap_or(rhs.len());
    let val = rhs[..end].trim();
    if val.is_empty() || val.contains('$') || val.contains('{') {
        None
    } else {
        Some(val.to_string())
    }
}

fn extract_php_array_string(raw: &str, key: &str) -> Option<String> {
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("//") || trimmed.starts_with('#') || trimmed.starts_with('*') {
            continue;
        }
        let quoted_single = format!("'{key}'");
        let quoted_double = format!("\"{key}\"");
        let after_key = trimmed
            .find(&quoted_single)
            .map(|i| &trimmed[i + quoted_single.len()..])
            .or_else(|| {
                trimmed
                    .find(&quoted_double)
                    .map(|i| &trimmed[i + quoted_double.len()..])
            });
        let Some(rest) = after_key else {
            continue;
        };
        let Some((_, rhs)) = rest.split_once("=>") else {
            continue;
        };
        let candidate = rhs.trim().trim_end_matches(',');
        if (candidate.starts_with('\'') && candidate.ends_with('\''))
            || (candidate.starts_with('"') && candidate.ends_with('"'))
        {
            return Some(strip_quotes(candidate));
        }
    }
    None
}

fn trim_php_token(raw: &str) -> String {
    let end = raw.find(['\'', '"', ';', ',', ')']).unwrap_or(raw.len());
    raw[..end].trim().to_string()
}

fn parse_env_supabase(
    vars: &BTreeMap<String, String>,
    source_label: &str,
) -> Option<ProjectDbConfig> {
    let url = [
        "SUPABASE_URL",
        "NEXT_PUBLIC_SUPABASE_URL",
        "VITE_SUPABASE_URL",
        "PUBLIC_SUPABASE_URL",
    ]
    .iter()
    .find_map(|k| vars.get(*k))?;
    if url.trim().is_empty() {
        return None;
    }

    let clean = url
        .trim()
        .strip_prefix("https://")
        .or_else(|| url.trim().strip_prefix("http://"))
        .unwrap_or(url.trim());
    let is_https = url.trim().starts_with("https://");
    let authority = clean.split('/').next().unwrap_or("");
    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse::<u16>().ok()),
        _ => (
            authority.to_string(),
            Some(if is_https { 443 } else { 54321 }),
        ),
    };
    let project_ref = host
        .strip_suffix(".supabase.co")
        .map(str::to_string)
        .unwrap_or_else(|| String::from("local-supabase"));
    let has_key = [
        "SUPABASE_ANON_KEY",
        "NEXT_PUBLIC_SUPABASE_ANON_KEY",
        "VITE_SUPABASE_ANON_KEY",
        "SUPABASE_SERVICE_ROLE_KEY",
        "SUPABASE_KEY",
    ]
    .iter()
    .any(|k| vars.get(*k).is_some_and(|v| !v.is_empty()));

    Some(ProjectDbConfig {
        engine: String::from("Supabase"),
        host: if host.is_empty() {
            String::from("127.0.0.1")
        } else {
            host
        },
        port,
        database: project_ref,
        username: String::from("anon/service"),
        has_password: has_key,
        source: source_label.to_string(),
    })
}

fn parse_env_firebase(
    vars: &BTreeMap<String, String>,
    source_label: &str,
) -> Option<ProjectDbConfig> {
    let project_id = [
        "FIREBASE_PROJECT_ID",
        "NEXT_PUBLIC_FIREBASE_PROJECT_ID",
        "VITE_FIREBASE_PROJECT_ID",
        "GCLOUD_PROJECT",
        "GOOGLE_CLOUD_PROJECT",
    ]
    .iter()
    .find_map(|k| vars.get(*k).filter(|v| !v.is_empty()).cloned());

    let emulator = vars
        .get("FIRESTORE_EMULATOR_HOST")
        .or_else(|| vars.get("FIREBASE_DATABASE_EMULATOR_HOST"))
        .filter(|v| !v.is_empty())
        .cloned();

    if project_id.is_none() && emulator.is_none() {
        return None;
    }

    let (host, port) = match emulator.as_deref().and_then(|hp| hp.rsplit_once(':')) {
        Some((h, p)) if p.parse::<u16>().is_ok() => (h.to_string(), p.parse::<u16>().ok()),
        Some(_) => (
            emulator.unwrap_or_else(|| String::from("127.0.0.1")),
            Some(8080),
        ),
        None => (String::from("firestore.googleapis.com"), Some(443)),
    };
    let has_key = [
        "FIREBASE_API_KEY",
        "NEXT_PUBLIC_FIREBASE_API_KEY",
        "VITE_FIREBASE_API_KEY",
        "GOOGLE_APPLICATION_CREDENTIALS",
    ]
    .iter()
    .any(|k| vars.get(*k).is_some_and(|v| !v.is_empty()));

    Some(ProjectDbConfig {
        engine: String::from("Firebase"),
        host,
        port,
        database: project_id.unwrap_or_else(|| String::from("emulator-project")),
        username: if port == Some(443) {
            String::from("Cloud Firestore")
        } else {
            String::from("Firebase Emulator")
        },
        has_password: has_key,
        source: source_label.to_string(),
    })
}

fn parse_supabase_project(dir: &Path, subprefix: Option<&str>) -> Option<ProjectDbConfig> {
    let cfg_path = dir.join("supabase").join("config.toml");
    let raw = fs::read_to_string(&cfg_path).ok()?;
    let mut project_id = String::new();
    let mut section = String::new();
    let mut api_port: Option<u16> = None;
    let mut db_port: Option<u16> = None;

    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            section = trimmed[1..trimmed.len() - 1].trim().to_ascii_lowercase();
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = strip_quotes(v.trim());
        if section.is_empty() && key == "project_id" {
            project_id = val;
        } else if section == "api" && key == "port" {
            api_port = val.parse::<u16>().ok();
        } else if section == "db" && key == "port" {
            db_port = val.parse::<u16>().ok();
        }
    }

    let source = match subprefix {
        Some(sub) => format!("{sub}/supabase/config.toml"),
        None => String::from("supabase/config.toml"),
    };
    Some(ProjectDbConfig {
        engine: String::from("Supabase"),
        host: String::from("127.0.0.1"),
        port: api_port.or(db_port).or(Some(54321)),
        database: if project_id.is_empty() {
            dir.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("local-supabase")
                .to_string()
        } else {
            project_id
        },
        username: String::from("postgres"),
        has_password: false,
        source,
    })
}

fn parse_firebase_project(dir: &Path, subprefix: Option<&str>) -> Option<ProjectDbConfig> {
    let mut sources = Vec::new();
    let mut project_id = String::new();
    let mut emulator_port: Option<u16> = None;
    let mut has_secret_config = false;

    let rc_path = dir.join(".firebaserc");
    if let Ok(raw) = fs::read_to_string(&rc_path) {
        sources.push(".firebaserc");
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(def) = val
                .get("projects")
                .and_then(|p| p.get("default"))
                .and_then(|s| s.as_str())
        {
            project_id = def.to_string();
        }
    }

    let fb_json_path = dir.join("firebase.json");
    if let Ok(raw) = fs::read_to_string(&fb_json_path) {
        sources.push("firebase.json");
        if let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(emus) = val.get("emulators")
        {
            emulator_port = emus
                .get("firestore")
                .and_then(|f| f.get("port"))
                .and_then(serde_json::Value::as_u64)
                .or_else(|| {
                    emus.get("database")
                        .and_then(|d| d.get("port"))
                        .and_then(serde_json::Value::as_u64)
                })
                .and_then(|p| u16::try_from(p).ok());
        }
    }

    for rel in ["android/app/google-services.json", "google-services.json"] {
        let gs = dir.join(rel);
        if let Ok(raw) = fs::read_to_string(&gs)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw)
            && let Some(pid) = val
                .get("project_info")
                .and_then(|i| i.get("project_id"))
                .and_then(|s| s.as_str())
        {
            if project_id.is_empty() {
                project_id = pid.to_string();
            }
            has_secret_config = true;
            sources.push(rel);
            break;
        }
    }

    let dart_opts = dir.join("lib").join("firebase_options.dart");
    if let Ok(raw) = fs::read_to_string(&dart_opts) {
        if let Some(pid) = extract_quoted_field(&raw, "projectId:") {
            if project_id.is_empty() {
                project_id = pid;
            }
            has_secret_config = true;
        }
        sources.push("lib/firebase_options.dart");
    }

    if sources.is_empty() {
        return None;
    }

    let source_label = sources.join(" + ");
    let source = match subprefix {
        Some(sub) => format!("{sub}/{source_label}"),
        None => source_label,
    };
    let (host, port, mode_label) = match emulator_port {
        Some(p) => (
            String::from("127.0.0.1"),
            Some(p),
            String::from("Firebase Emulator"),
        ),
        None => (
            String::from("firestore.googleapis.com"),
            Some(443),
            String::from("Cloud Firestore"),
        ),
    };

    Some(ProjectDbConfig {
        engine: String::from("Firebase"),
        host,
        port,
        database: if project_id.is_empty() {
            String::from("(default)")
        } else {
            project_id
        },
        username: mode_label,
        has_password: has_secret_config,
        source,
    })
}

fn extract_quoted_field(raw: &str, label: &str) -> Option<String> {
    let idx = raw.find(label)?;
    let rest = raw[idx + label.len()..].trim_start();
    let quote = rest.chars().next().filter(|&q| q == '\'' || q == '"')?;
    let tail = &rest[1..];
    let end = tail.find(quote)?;
    Some(tail[..end].to_string())
}

fn find_local_sqlite_file(dir: &Path) -> Option<String> {
    for rel in [
        "database/database.sqlite",
        "db.sqlite3",
        "storage/app.db",
        "data/app.db",
    ] {
        if dir.join(rel).is_file() {
            return Some(rel.to_string());
        }
    }
    for subdir_rel in ["", "database", "db", "data", "storage"] {
        let base = if subdir_rel.is_empty() {
            dir.to_path_buf()
        } else {
            dir.join(subdir_rel)
        };
        let Ok(entries) = fs::read_dir(&base) else {
            continue;
        };
        let mut candidates: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let p = e.path();
                if !p.is_file() {
                    return None;
                }
                let ext = p.extension().and_then(|x| x.to_str())?.to_ascii_lowercase();
                if matches!(ext.as_str(), "sqlite" | "sqlite3" | "db") {
                    let name = e.file_name().to_string_lossy().into_owned();
                    return Some(if subdir_rel.is_empty() {
                        name
                    } else {
                        format!("{subdir_rel}/{name}")
                    });
                }
                None
            })
            .collect();
        candidates.sort();
        if let Some(first) = candidates.into_iter().next() {
            return Some(first);
        }
    }
    None
}

fn detect_db_from_manifests(dir: &Path, subprefix: Option<&str>) -> Option<ProjectDbConfig> {
    let prefix = |name: &str| match subprefix {
        Some(sub) => format!("{sub}/{name}"),
        None => name.to_string(),
    };

    let cargo_raw = fs::read_to_string(dir.join("Cargo.toml")).ok();
    let pkg_raw = fs::read_to_string(dir.join("package.json")).ok();
    let pubspec_raw = fs::read_to_string(dir.join("pubspec.yaml")).ok();
    let py_raw = fs::read_to_string(dir.join("pyproject.toml"))
        .or_else(|_| fs::read_to_string(dir.join("requirements.txt")))
        .ok();

    let all_manifests = [
        ("Cargo.toml", cargo_raw.as_deref()),
        ("pubspec.yaml", pubspec_raw.as_deref()),
        ("package.json", pkg_raw.as_deref()),
        ("pyproject/requirements", py_raw.as_deref()),
    ];

    for (src_name, maybe_raw) in all_manifests {
        let Some(raw) = maybe_raw else {
            continue;
        };
        let lower = raw.to_ascii_lowercase();
        let source = prefix(src_name);

        if lower.contains("supabase_flutter")
            || lower.contains("@supabase/supabase-js")
            || lower.contains("\"supabase\"")
            || lower.contains("supabase =")
            || lower.contains("postgrest")
        {
            return Some(ProjectDbConfig {
                engine: String::from("Supabase"),
                host: String::from("127.0.0.1"),
                port: Some(54321),
                database: dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("supabase")
                    .to_string(),
                username: String::from("anon/service"),
                has_password: false,
                source,
            });
        }

        if lower.contains("cloud_firestore")
            || lower.contains("firebase_core")
            || lower.contains("firebase_database")
            || lower.contains("\"firebase\"")
            || lower.contains("firebase-admin")
            || lower.contains("@angular/fire")
        {
            let has_secrets_asset = lower.contains("secrets.json")
                || dir.join("secrets.json").is_file()
                || dir.join("assets/secrets.json").is_file();
            return Some(ProjectDbConfig {
                engine: String::from("Firebase"),
                host: String::from("firestore.googleapis.com"),
                port: Some(443),
                database: dir
                    .file_name()
                    .and_then(|n| n.to_str())
                    .unwrap_or("firebase")
                    .to_string(),
                username: String::from("Cloud Firestore"),
                has_password: has_secrets_asset,
                source,
            });
        }

        if lower.contains("rusqlite")
            || lower.contains("better-sqlite3")
            || lower.contains("\"sqlite3\"")
            || lower.contains("sqflite")
            || lower.contains("drift")
            || lower.contains("aiosqlite")
            || (lower.contains("sqlx") && lower.contains("sqlite"))
            || (lower.contains("diesel") && lower.contains("sqlite"))
        {
            let (db_path, src_note) = match find_xdg_sqlite_db(dir, cargo_raw.as_deref()) {
                Some(xdg_path) => (xdg_path, format!("{source} · XDG data")),
                None => (
                    String::from("(runtime XDG/local SQLite)"),
                    format!("{source} (embedded)"),
                ),
            };
            return Some(ProjectDbConfig {
                engine: String::from("SQLite"),
                host: String::new(),
                port: None,
                database: db_path,
                username: String::new(),
                has_password: false,
                source: src_note,
            });
        }

        if lower.contains("tokio-postgres")
            || (lower.contains("sqlx") && lower.contains("postgres"))
            || lower.contains("psycopg")
            || lower.contains("\"pg\"")
        {
            return Some(ProjectDbConfig {
                engine: String::from("PostgreSQL"),
                host: String::from("127.0.0.1"),
                port: Some(5432),
                database: String::new(),
                username: String::from("postgres"),
                has_password: false,
                source,
            });
        }

        if lower.contains("mysql_async")
            || lower.contains("mysql2")
            || lower.contains("pymysql")
            || lower.contains("aiomysql")
        {
            return Some(ProjectDbConfig {
                engine: String::from("MySQL"),
                host: String::from("127.0.0.1"),
                port: Some(3306),
                database: String::new(),
                username: String::from("root"),
                has_password: false,
                source,
            });
        }
    }

    None
}

fn find_xdg_sqlite_db(project_dir: &Path, cargo_raw: Option<&str>) -> Option<String> {
    let mut slugs = Vec::new();
    if let Some(cargo) = cargo_raw
        && let Some(pkg_name) = extract_cargo_package_name(cargo)
    {
        slugs.push(pkg_name.to_ascii_lowercase());
    }
    if let Some(dir_name) = project_dir.file_name().and_then(|n| n.to_str()) {
        let lower = dir_name.to_ascii_lowercase();
        if !slugs.contains(&lower) {
            slugs.push(lower);
        }
    }

    let data_home = if let Ok(xdg) = env::var("XDG_DATA_HOME")
        && !xdg.is_empty()
    {
        PathBuf::from(xdg)
    } else {
        let home = env::var_os("HOME")?;
        PathBuf::from(home).join(".local").join("share")
    };

    for slug in slugs {
        let dir = data_home.join(&slug);
        if !dir.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            let mut db_files: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| {
                    p.is_file()
                        && p.extension()
                            .and_then(|x| x.to_str())
                            .is_some_and(|e| matches!(e, "db" | "sqlite" | "sqlite3"))
                })
                .collect();
            db_files.sort();
            if let Some(first) = db_files.into_iter().next() {
                if let Some(home) = env::var_os("HOME")
                    && let Ok(rel) = first.strip_prefix(&home)
                {
                    return Some(format!("~/{}", rel.display()));
                }
                return Some(first.display().to_string());
            }
        }
    }
    None
}

fn extract_cargo_package_name(raw: &str) -> Option<String> {
    let mut in_pkg = false;
    for line in raw.lines() {
        let trimmed = line.split('#').next().unwrap_or("").trim();
        if trimmed.starts_with('[') {
            in_pkg = trimmed == "[package]";
            continue;
        }
        if in_pkg
            && let Some((k, v)) = trimmed.split_once('=')
            && k.trim() == "name"
        {
            let name = strip_quotes(v.trim());
            if !name.is_empty() {
                return Some(name);
            }
        }
    }
    None
}

fn strip_quotes(raw: &str) -> String {
    let t = raw.trim();
    if t.len() >= 2
        && ((t.starts_with('"') && t.ends_with('"')) || (t.starts_with('\'') && t.ends_with('\'')))
    {
        return t[1..t.len() - 1].to_string();
    }
    t.to_string()
}

/// Write or update non-secret DB keys in `<project_dir>/.env` (updating subapp `.env` if nested).
///
/// Only touches `DB_CONNECTION`, `DB_HOST`, `DB_PORT`, `DB_DATABASE`, and `DB_USERNAME`; leaves
/// existing secrets such as `DB_PASSWORD` and `APP_KEY` untouched.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] if writing `.env` fails.
pub fn apply_db_config_to_env(
    project_dir: &Path,
    cfg: &ProjectDbConfig,
) -> Result<PathBuf, CremlynError> {
    let target = resolve_env_file_for_project(project_dir);
    let existing = fs::read_to_string(&target).unwrap_or_default();

    let lower_engine = cfg.engine.to_ascii_lowercase();
    let driver = match lower_engine.as_str() {
        "postgresql" | "postgres" | "pgsql" => "pgsql",
        "mariadb" => "mariadb",
        "mysql" => "mysql",
        "sqlite" | "sqlite3" => "sqlite",
        other => other,
    };

    let updates: Vec<(&str, String)> = if driver == "sqlite" {
        vec![
            ("DB_CONNECTION", String::from("sqlite")),
            ("DB_DATABASE", cfg.database.clone()),
        ]
    } else if driver == "firebase" {
        let mut pairs = vec![("FIREBASE_PROJECT_ID", cfg.database.clone())];
        if cfg.host == "127.0.0.1" || cfg.host == "localhost" {
            let port = cfg.port.unwrap_or(8080);
            pairs.push(("FIRESTORE_EMULATOR_HOST", format!("{}:{port}", cfg.host)));
        }
        pairs
    } else if driver == "supabase" {
        let scheme = if cfg.port == Some(443) {
            "https"
        } else {
            "http"
        };
        let url = match cfg.port {
            Some(443) | None => format!("{scheme}://{}", cfg.host),
            Some(p) => format!("{scheme}://{}:{p}", cfg.host),
        };
        vec![("SUPABASE_URL", url)]
    } else {
        vec![
            ("DB_CONNECTION", driver.to_string()),
            ("DB_HOST", cfg.host.clone()),
            (
                "DB_PORT",
                cfg.port
                    .or_else(|| ProjectDbConfig::default_port_for_engine(&cfg.engine))
                    .map_or_else(String::new, |p| p.to_string()),
            ),
            ("DB_DATABASE", cfg.database.clone()),
            ("DB_USERNAME", cfg.username.clone()),
        ]
    };

    let mut lines: Vec<String> = existing.lines().map(ToOwned::to_owned).collect();
    for (key, val) in updates {
        let formatted = format!("{key}={val}");
        if let Some(slot) = lines.iter_mut().find(|line| {
            let trimmed = line.trim_start();
            trimmed
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='))
        }) {
            *slot = formatted;
        } else {
            lines.push(formatted);
        }
    }

    let body = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    fs::write(&target, body)?;
    Ok(target)
}

fn resolve_env_file_for_project(project_dir: &Path) -> PathBuf {
    if project_dir.join(".env").is_file() {
        return project_dir.join(".env");
    }
    let is_hosting_mirror = project_dir.join(".cpanel").is_dir()
        || project_dir.join("public_html").is_dir()
        || project_dir.join("htdocs").is_dir();
    if is_hosting_mirror && let Ok(entries) = fs::read_dir(project_dir) {
        let mut subdirs: Vec<PathBuf> = entries
            .filter_map(Result::ok)
            .filter_map(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                let path = e.path();
                (!is_non_app_mirror_dir(&name) && path.is_dir()).then_some(path)
            })
            .collect();
        subdirs.sort();
        for sub in subdirs {
            if sub.join(".env").is_file() {
                return sub.join(".env");
            }
        }
    }
    project_dir.join(".env")
}

/// Test pure-Rust reachability against `cfg`: SQLite file readability or TCP socket handshake.
#[must_use]
pub fn test_db_connection(project_dir: &Path, cfg: &ProjectDbConfig) -> DbCheckResult {
    if cfg.engine.eq_ignore_ascii_case("SQLite") {
        let rel = if cfg.database.is_empty() {
            Path::new("database/database.sqlite")
        } else {
            Path::new(&cfg.database)
        };
        let expanded = crate::env::expand_tilde(&rel.to_string_lossy());
        let target = if expanded.is_absolute() {
            expanded
        } else {
            project_dir.join(&expanded)
        };
        if !target.is_file() {
            return DbCheckResult {
                ok: false,
                message: format!("SQLite file missing: {}", target.display()),
            };
        }
        return match Connection::open_with_flags(&target, OpenFlags::SQLITE_OPEN_READ_ONLY) {
            Ok(_) => DbCheckResult {
                ok: true,
                message: format!("SQLite readable ({})", rel.display()),
            },
            Err(err) => DbCheckResult {
                ok: false,
                message: format!("SQLite open error: {err}"),
            },
        };
    }

    let host = if cfg.host.trim().is_empty() {
        "127.0.0.1"
    } else {
        cfg.host.trim()
    };
    let port = cfg.port.or_else(|| {
        if cfg.engine.eq_ignore_ascii_case("Firebase") {
            Some(if host == "127.0.0.1" || host == "localhost" {
                8080
            } else {
                443
            })
        } else if cfg.engine.eq_ignore_ascii_case("Supabase") {
            Some(if host == "127.0.0.1" || host == "localhost" {
                54321
            } else {
                443
            })
        } else {
            ProjectDbConfig::default_port_for_engine(&cfg.engine)
        }
    });
    let Some(port) = port else {
        return DbCheckResult {
            ok: false,
            message: String::from("no TCP port configured to test"),
        };
    };
    let Ok(mut addrs) = (host, port).to_socket_addrs() else {
        return DbCheckResult {
            ok: false,
            message: format!("could not resolve `{host}:{port}`"),
        };
    };
    let Some(addr): Option<SocketAddr> = addrs.next() else {
        return DbCheckResult {
            ok: false,
            message: format!("no socket address found for `{host}:{port}`"),
        };
    };

    let started = Instant::now();
    match TcpStream::connect_timeout(&addr, Duration::from_millis(800)) {
        Ok(_) => {
            let ms = started.elapsed().as_millis();
            DbCheckResult {
                ok: true,
                message: format!("{} reachable at {host}:{port} ({ms}ms)", cfg.engine),
            }
        }
        Err(err) => DbCheckResult {
            ok: false,
            message: format!("{} unreachable at {host}:{port} ({err})", cfg.engine),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = env::temp_dir().join(format!("cremlyn-db-{tag}-{nanos}"));
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn detects_laravel_env_without_exposing_password() -> Result<(), Box<dyn std::error::Error>> {
        let dir = temp_dir("laravel")?;
        fs::write(
            dir.join(".env"),
            "APP_KEY=secret_key\nDB_CONNECTION=pgsql\nDB_HOST=127.0.0.1\nDB_PORT=5432\nDB_DATABASE=clloo_local\nDB_USERNAME=postgres\nDB_PASSWORD=super_secret_pw\n",
        )?;

        let cfg = detect_project_db_config(&dir).ok_or("expected db config")?;
        assert_eq!(cfg.engine, "PostgreSQL");
        assert_eq!(cfg.host, "127.0.0.1");
        assert_eq!(cfg.port, Some(5432));
        assert_eq!(cfg.database, "clloo_local");
        assert_eq!(cfg.username, "postgres");
        assert!(cfg.has_password);
        let serialized = serde_json::to_string(&cfg)?;
        assert!(!serialized.contains("super_secret_pw"));

        // Updating non-secret DB fields preserves APP_KEY and DB_PASSWORD cleanly.
        let mut updated = cfg.clone();
        updated.database = String::from("clloo_v2");
        apply_db_config_to_env(&dir, &updated)?;
        let raw_after = fs::read_to_string(dir.join(".env"))?;
        assert!(raw_after.contains("DB_DATABASE=clloo_v2"));
        assert!(raw_after.contains("DB_PASSWORD=super_secret_pw"));
        assert!(raw_after.contains("APP_KEY=secret_key"));

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn detects_cpanel_nested_yii2_dsn_and_masks_password() -> Result<(), Box<dyn std::error::Error>>
    {
        let mirror = temp_dir("cpanel")?;
        fs::create_dir_all(mirror.join(".cpanel"))?;
        fs::create_dir_all(mirror.join("public_html"))?;
        fs::create_dir_all(mirror.join("hwp/common/config"))?;
        fs::write(
            mirror.join("hwp/common/config/main-local.php"),
            "<?php return ['components' => ['db' => [\n'dsn' => 'mysql:host=localhost;port=3306;dbname=hwptech_db',\n'username' => 'hwpuser',\n'password' => 'topsecret99',\n]]];\n",
        )?;

        let cfg = detect_project_db_config(&mirror).ok_or("expected nested yii2 db config")?;
        assert_eq!(cfg.engine, "MySQL");
        assert_eq!(cfg.host, "localhost");
        assert_eq!(cfg.port, Some(3306));
        assert_eq!(cfg.database, "hwptech_db");
        assert_eq!(cfg.username, "hwpuser");
        assert!(cfg.has_password);
        assert!(cfg.source.contains("hwp/common/config/main-local.php"));

        let _ = fs::remove_dir_all(&mirror);
        Ok(())
    }

    #[test]
    fn tests_live_tcp_and_sqlite_and_profile_roundtrip() -> Result<(), Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let bound_port = listener.local_addr()?.port();

        let dir = temp_dir("conn")?;
        let sqlite_file = dir.join("app.sqlite");
        let conn = Connection::open(&sqlite_file)?;
        conn.execute("CREATE TABLE demo (id INTEGER PRIMARY KEY)", [])?;
        drop(conn);

        let tcp_cfg = ProjectDbConfig {
            engine: String::from("PostgreSQL"),
            host: String::from("127.0.0.1"),
            port: Some(bound_port),
            database: String::from("demo"),
            username: String::from("postgres"),
            has_password: false,
            source: String::from("test"),
        };
        let tcp_res = test_db_connection(&dir, &tcp_cfg);
        assert!(tcp_res.ok, "expected tcp ok: {}", tcp_res.message);

        let sqlite_cfg = ProjectDbConfig {
            engine: String::from("SQLite"),
            host: String::new(),
            port: None,
            database: String::from("app.sqlite"),
            username: String::new(),
            has_password: false,
            source: String::from("test"),
        };
        let sqlite_res = test_db_connection(&dir, &sqlite_cfg);
        assert!(sqlite_res.ok, "expected sqlite ok: {}", sqlite_res.message);

        let cfg_file = dir.join("databases.json");
        save_db_profile_to(
            &cfg_file,
            &dir,
            &SavedDbProfile {
                engine: String::from("PostgreSQL"),
                host: String::from("127.0.0.1"),
                port: Some(5432),
                database: String::from("cremlyn_dev"),
                username: String::from("cee"),
            },
        )?;
        let loaded = load_db_profiles_from(&cfg_file);
        let canonical = fs::canonicalize(&dir)?;
        assert_eq!(
            loaded.get(&canonical).map(|p| p.database.as_str()),
            Some("cremlyn_dev")
        );

        let _ = fs::remove_dir_all(&dir);
        Ok(())
    }

    #[test]
    fn detects_firebase_supabase_and_rust_rusqlite_projects()
    -> Result<(), Box<dyn std::error::Error>> {
        // 1. Firebase Flutter project (pubspec.yaml + .firebaserc + firebase.json emulator)
        let fb_dir = temp_dir("firebase")?;
        fs::write(
            fb_dir.join("pubspec.yaml"),
            "name: bookery\ndependencies:\n  firebase_core: ^2.0\n  cloud_firestore: ^4.0\n",
        )?;
        fs::write(
            fb_dir.join(".firebaserc"),
            r#"{"projects":{"default":"bookery-prod-42"}}"#,
        )?;
        fs::write(
            fb_dir.join("firebase.json"),
            r#"{"emulators":{"firestore":{"port":8095}}}"#,
        )?;
        let fb_cfg = detect_project_db_config(&fb_dir).ok_or("expected Firebase config")?;
        assert_eq!(fb_cfg.engine, "Firebase");
        assert_eq!(fb_cfg.database, "bookery-prod-42");
        assert_eq!(fb_cfg.port, Some(8095));
        let _ = fs::remove_dir_all(&fb_dir);

        // 2. Supabase Next/Node project (supabase/config.toml + .env overrides)
        let sb_dir = temp_dir("supabase")?;
        fs::create_dir_all(sb_dir.join("supabase"))?;
        fs::write(
            sb_dir.join("supabase/config.toml"),
            "project_id = \"my-sb-ref\"\n[api]\nport = 54321\n[db]\nport = 54322\n",
        )?;
        let sb_local = detect_project_db_config(&sb_dir).ok_or("expected Supabase local config")?;
        assert_eq!(sb_local.engine, "Supabase");
        assert_eq!(sb_local.database, "my-sb-ref");
        assert_eq!(sb_local.port, Some(54321));

        fs::write(
            sb_dir.join(".env"),
            "SUPABASE_URL=https://xyzref.supabase.co\nSUPABASE_ANON_KEY=secret_anon_tok\n",
        )?;
        let sb_cloud = detect_project_db_config(&sb_dir).ok_or("expected Supabase .env config")?;
        assert_eq!(sb_cloud.engine, "Supabase");
        assert_eq!(sb_cloud.host, "xyzref.supabase.co");
        assert_eq!(sb_cloud.database, "xyzref");
        assert_eq!(sb_cloud.port, Some(443));
        assert!(sb_cloud.has_password);
        let _ = fs::remove_dir_all(&sb_dir);

        // 3. Rust `rusqlite` workspace (like Cremlyn itself!)
        let rs_dir = temp_dir("cremlyn-rust")?;
        fs::write(
            rs_dir.join("Cargo.toml"),
            "[package]\nname = \"nonexistent-sqlite-app-xyz\"\n\n[dependencies]\nrusqlite = \"0.38\"\n",
        )?;
        let rs_cfg = detect_project_db_config(&rs_dir).ok_or("expected Rust SQLite detection")?;
        assert_eq!(rs_cfg.engine, "SQLite");
        assert!(rs_cfg.source.contains("Cargo.toml"));
        let _ = fs::remove_dir_all(&rs_dir);

        Ok(())
    }
}
