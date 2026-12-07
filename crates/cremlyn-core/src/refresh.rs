//! Previewable workstation refresh and optional kernel page-cache flush.

use std::env;
use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::error::CremlynError;
use crate::status::{
    DEFAULT_TOP_PROCESSES, MemoryStats, ProcessInfo, collect_memory_stats,
    collect_top_memory_processes,
};

/// Options controlling what a workstation refresh previews and executes.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct RefreshOptions {
    /// Clean safe user thumbnail cache (`~/.cache/thumbnails`).
    pub clean_thumbnails: bool,
    /// Reload `systemd --user` daemon state.
    pub reload_systemd_user: bool,
    /// Flush kernel page, dentry, and inode caches (`sync` + `/proc/sys/vm/drop_caches`).
    pub drop_ram_caches: bool,
}

impl Default for RefreshOptions {
    fn default() -> Self {
        Self {
            clean_thumbnails: true,
            reload_systemd_user: true,
            drop_ram_caches: false,
        }
    }
}

/// Single mutating step described in a [`RefreshPlan`].
#[derive(Debug, Clone, Serialize)]
pub struct PlannedAction {
    /// Human-readable description of the operation.
    pub summary: String,
    /// Whether this action requires root elevation (`sudo` or `pkexec`).
    pub requires_elevation: bool,
}

/// Read-only preview of what `cremlyn refresh` will inspect and modify.
#[derive(Debug, Clone, Serialize)]
pub struct RefreshPlan {
    /// Options used to build this plan.
    pub options: RefreshOptions,
    /// Current memory and swap breakdown prior to refresh.
    pub memory_before: MemoryStats,
    /// Top resident-memory processes currently running (helps spot lingering apps).
    pub top_memory_processes: Vec<ProcessInfo>,
    /// Failed `systemd --user` unit names, if any.
    pub failed_user_units: Vec<String>,
    /// Resolved thumbnail cache path, if present on disk.
    pub thumbnail_cache_path: Option<PathBuf>,
    /// Total bytes currently stored in the thumbnail cache.
    pub thumbnail_cache_bytes: u64,
    /// Total files currently stored in the thumbnail cache.
    pub thumbnail_file_count: usize,
    /// Ordered list of concrete actions that will run on confirmation.
    pub actions: Vec<PlannedAction>,
    /// True if any planned action requires privilege elevation.
    pub requires_elevation: bool,
}

/// Result summary returned after executing a [`RefreshPlan`].
#[derive(Debug, Clone, Serialize)]
pub struct RefreshReport {
    /// Memory snapshot taken before executing actions.
    pub memory_before: MemoryStats,
    /// Memory snapshot taken after executing actions.
    pub memory_after: MemoryStats,
    /// Bytes removed from the user thumbnail cache.
    pub thumbnails_freed_bytes: u64,
    /// Number of files removed from the user thumbnail cache.
    pub thumbnails_removed_files: usize,
    /// Whether `systemctl --user daemon-reload` succeeded.
    pub systemd_user_reloaded: bool,
    /// Whether kernel page caches (`/proc/sys/vm/drop_caches`) were flushed.
    pub ram_caches_dropped: bool,
    /// Non-fatal warnings encountered during refresh (e.g. headless systemd session).
    pub warnings: Vec<String>,
}

/// Build a read-only preview of a workstation refresh without mutating system state.
pub fn plan_refresh(options: RefreshOptions) -> RefreshPlan {
    let memory_before = collect_memory_stats();
    let top_memory_processes = collect_top_memory_processes(DEFAULT_TOP_PROCESSES);
    let failed_user_units = query_failed_user_units();

    let thumb_path = resolve_thumbnail_cache_dir().filter(|p| p.exists());
    let (thumbnail_cache_bytes, thumbnail_file_count) =
        thumb_path.as_deref().map(measure_dir).unwrap_or((0, 0));

    let mut actions = Vec::new();
    if options.clean_thumbnails {
        if let Some(ref path) = thumb_path
            && thumbnail_file_count > 0
        {
            actions.push(PlannedAction {
                summary: format!(
                    "Clean {} thumbnail files in {}",
                    thumbnail_file_count,
                    path.display()
                ),
                requires_elevation: false,
            });
        } else {
            actions.push(PlannedAction {
                summary: String::from("Thumbnail cache is already empty (nothing to delete)"),
                requires_elevation: false,
            });
        }
    }

    if options.reload_systemd_user {
        actions.push(PlannedAction {
            summary: String::from("Reload systemd user daemon (`systemctl --user daemon-reload`)"),
            requires_elevation: false,
        });
    }

    if options.drop_ram_caches {
        actions.push(PlannedAction {
            summary: String::from("Sync & drop kernel RAM caches (/proc/sys/vm/drop_caches = 3)"),
            requires_elevation: true,
        });
    }

    let requires_elevation = actions.iter().any(|action| action.requires_elevation);

    RefreshPlan {
        options,
        memory_before,
        top_memory_processes,
        failed_user_units,
        thumbnail_cache_path: thumb_path,
        thumbnail_cache_bytes,
        thumbnail_file_count,
        actions,
        requires_elevation,
    }
}

/// Execute a previously previewed [`RefreshPlan`] and return before/after metrics.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::CommandFailed`] if thumbnail cleanup or
/// privileged kernel cache flushing fails.
pub fn execute_refresh(plan: &RefreshPlan) -> Result<RefreshReport, CremlynError> {
    let mut warnings = Vec::new();
    let mut thumbnails_freed_bytes = 0u64;
    let mut thumbnails_removed_files = 0usize;
    let mut systemd_user_reloaded = false;
    let mut ram_caches_dropped = false;

    if plan.options.clean_thumbnails
        && let Some(ref thumb_dir) = plan.thumbnail_cache_path
    {
        let (freed, removed) = clean_thumbnails_dir(thumb_dir)?;
        thumbnails_freed_bytes = freed;
        thumbnails_removed_files = removed;
    }

    if plan.options.reload_systemd_user {
        match reload_systemd_user() {
            Ok(()) => systemd_user_reloaded = true,
            Err(err) => warnings.push(format!("systemd user reload skipped: {err}")),
        }
    }

    if plan.options.drop_ram_caches {
        drop_kernel_caches()?;
        ram_caches_dropped = true;
    }

    let memory_after = collect_memory_stats();

    Ok(RefreshReport {
        memory_before: plan.memory_before,
        memory_after,
        thumbnails_freed_bytes,
        thumbnails_removed_files,
        systemd_user_reloaded,
        ram_caches_dropped,
        warnings,
    })
}

fn resolve_thumbnail_cache_dir() -> Option<PathBuf> {
    if let Ok(xdg_cache) = env::var("XDG_CACHE_HOME")
        && !xdg_cache.is_empty()
    {
        return Some(PathBuf::from(xdg_cache).join("thumbnails"));
    }
    env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache").join("thumbnails"))
}

pub(crate) fn query_failed_user_units() -> Vec<String> {
    let Ok(output) = Command::new("systemctl")
        .args(["--user", "--failed", "--no-legend", "--plain"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_failed_units(&stdout)
}

fn parse_failed_units(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .filter_map(|line| {
            let trimmed = line.trim().trim_start_matches('●').trim();
            let unit = trimmed.split_whitespace().next()?;
            (!unit.is_empty()).then(|| unit.to_string())
        })
        .collect()
}

fn reload_systemd_user() -> Result<(), CremlynError> {
    let output = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(CremlynError::CommandFailed {
        command: String::from("systemctl --user daemon-reload"),
        detail: if detail.is_empty() {
            format!("exit status {}", output.status)
        } else {
            detail
        },
    })
}

fn drop_kernel_caches() -> Result<(), CremlynError> {
    // Hardcoded command with zero interpolated input: flush buffers before dropping caches.
    const DROP_CMD: &str = "sync && printf '3\\n' > /proc/sys/vm/drop_caches";

    let elevator = pick_elevator()?;
    let status = Command::new(elevator)
        .args(["sh", "-c", DROP_CMD])
        .status()?;

    if status.success() {
        Ok(())
    } else {
        Err(CremlynError::CommandFailed {
            command: format!("{elevator} sh -c \"{DROP_CMD}\""),
            detail: format!("exit status {status}"),
        })
    }
}

fn validate_systemd_unit_name(unit: &str) -> Result<&str, CremlynError> {
    let trimmed = unit.trim();
    if trimmed.is_empty() || trimmed.len() > 128 || trimmed.starts_with('-') {
        return Err(CremlynError::System(format!(
            "invalid systemd unit name: `{unit}`"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '_' | ':' | '-'))
    {
        return Err(CremlynError::System(format!(
            "unsupported characters in systemd unit name: `{unit}`"
        )));
    }
    Ok(trimmed)
}

fn run_systemctl_user(verb: &str, unit: &str) -> Result<String, CremlynError> {
    let unit = validate_systemd_unit_name(unit)?;
    let output = Command::new("systemctl")
        .args(["--user", verb, unit])
        .output()?;
    if output.status.success() {
        return Ok(format!("systemctl --user {verb} {unit} completed"));
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(CremlynError::CommandFailed {
        command: format!("systemctl --user {verb} {unit}"),
        detail: if detail.is_empty() {
            format!("exit status {}", output.status)
        } else {
            detail
        },
    })
}

/// Read recent `journalctl --user` log lines for a single user unit without executing a shell.
///
/// # Errors
///
/// Returns [`CremlynError::System`] on invalid unit names, or [`CremlynError::Io`] if
/// `journalctl` fails to launch.
pub fn read_unit_journal_logs(unit: &str, max_lines: usize) -> Result<Vec<String>, CremlynError> {
    let unit = validate_systemd_unit_name(unit)?;
    let count = max_lines.clamp(1, 200).to_string();
    let output = Command::new("journalctl")
        .args([
            "--user",
            "-u",
            unit,
            "-n",
            &count,
            "--no-pager",
            "-o",
            "short-iso",
        ])
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut lines: Vec<String> = stdout
        .lines()
        .map(str::trim_end)
        .filter(|l| !l.is_empty())
        .map(ToString::to_string)
        .collect();
    if lines.is_empty() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !output.status.success() && !stderr.is_empty() {
            return Err(CremlynError::CommandFailed {
                command: format!("journalctl --user -u {unit}"),
                detail: stderr,
            });
        }
        lines.push(format!("(no user journal entries found for {unit})"));
    }
    Ok(lines)
}

/// Restart a `systemd --user` unit safely via `systemctl --user restart <unit>`.
pub fn restart_user_unit(unit: &str) -> Result<String, CremlynError> {
    run_systemctl_user("restart", unit)
}

/// Clear the failed state of a `systemd --user` unit (`systemctl --user reset-failed <unit>`).
pub fn reset_failed_user_unit(unit: &str) -> Result<String, CremlynError> {
    run_systemctl_user("reset-failed", unit)
}

fn pick_elevator() -> Result<&'static str, CremlynError> {
    if Path::new("/usr/bin/sudo").exists() {
        Ok("sudo")
    } else if Path::new("/usr/bin/pkexec").exists() {
        Ok("pkexec")
    } else {
        Err(CremlynError::System(String::from(
            "neither sudo nor pkexec found for privileged cache flush",
        )))
    }
}

fn measure_dir(dir: &Path) -> (u64, usize) {
    let Ok(meta) = fs::symlink_metadata(dir) else {
        return (0, 0);
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return (0, 0);
    }

    let mut total_bytes = 0u64;
    let mut file_count = 0usize;
    let mut stack = vec![dir.to_path_buf()];

    while let Some(current) = stack.pop() {
        let Ok(entries) = fs::read_dir(&current) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(entry.path());
            } else if ft.is_file() {
                file_count += 1;
                if let Ok(m) = entry.metadata() {
                    total_bytes = total_bytes.saturating_add(m.len());
                }
            }
        }
    }

    (total_bytes, file_count)
}

fn clean_thumbnails_dir(dir: &Path) -> Result<(u64, usize), CremlynError> {
    if dir.file_name() != Some(OsStr::new("thumbnails")) {
        return Err(CremlynError::System(format!(
            "refusing to clean unexpected directory: {}",
            dir.display()
        )));
    }

    let meta = match fs::symlink_metadata(dir) {
        Ok(m) => m,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok((0, 0)),
        Err(err) => return Err(CremlynError::Io(err)),
    };
    if meta.file_type().is_symlink() || !meta.is_dir() {
        return Err(CremlynError::System(format!(
            "refusing to clean non-directory or symlink: {}",
            dir.display()
        )));
    }

    clean_children_recursive(dir)
}

fn clean_children_recursive(dir: &Path) -> Result<(u64, usize), CremlynError> {
    let mut freed_bytes = 0u64;
    let mut removed_files = 0usize;

    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        let ft = entry.file_type()?;
        if ft.is_symlink() {
            // Never traverse outside the cache directory via symlinks.
            continue;
        }
        if ft.is_dir() {
            let (child_bytes, child_files) = clean_children_recursive(&path)?;
            freed_bytes = freed_bytes.saturating_add(child_bytes);
            removed_files += child_files;
            let _ = fs::remove_dir(&path);
        } else if ft.is_file() {
            let len = entry.metadata().map(|m| m.len()).unwrap_or(0);
            fs::remove_file(&path)?;
            freed_bytes = freed_bytes.saturating_add(len);
            removed_files += 1;
        }
    }

    Ok((freed_bytes, removed_files))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_root(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        env::temp_dir().join(format!("cremlyn-{label}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn parse_failed_units_handles_plain_and_bullet_rows() {
        let sample = "\
  foo.service loaded failed failed Foo Service
● bar.timer   loaded failed failed Bar Timer

";
        assert_eq!(parse_failed_units(sample), vec!["foo.service", "bar.timer"]);
        assert!(parse_failed_units("   \n").is_empty());
    }

    #[test]
    fn clean_thumbnails_dir_removes_nested_files_and_rejects_wrong_name()
    -> Result<(), Box<dyn std::error::Error>> {
        let root = unique_temp_root("thumbs");
        let thumbs = root.join("thumbnails");
        let normal = thumbs.join("normal");
        fs::create_dir_all(&normal)?;
        fs::write(normal.join("a.png"), [1u8; 128])?;
        fs::write(thumbs.join("b.png"), [2u8; 64])?;

        assert_eq!(measure_dir(&thumbs), (192, 2));

        let (freed, removed) = clean_thumbnails_dir(&thumbs)?;
        assert_eq!(freed, 192);
        assert_eq!(removed, 2);
        assert_eq!(measure_dir(&thumbs), (0, 0));

        // Guardrail: never clean a directory not named `thumbnails`.
        assert!(clean_thumbnails_dir(&root).is_err());

        fs::remove_dir_all(&root)?;
        Ok(())
    }

    #[test]
    fn plan_refresh_tracks_elevation_flag() {
        let safe_plan = plan_refresh(RefreshOptions::default());
        assert!(!safe_plan.requires_elevation);
        assert!(!safe_plan.actions.is_empty());

        let ram_plan = plan_refresh(RefreshOptions {
            drop_ram_caches: true,
            ..RefreshOptions::default()
        });
        assert!(ram_plan.requires_elevation);
    }

    #[test]
    fn validate_systemd_unit_name_enforces_strict_allowlist() {
        assert!(validate_systemd_unit_name("cremlyn-snapshot.timer").is_ok());
        assert!(validate_systemd_unit_name("user@1000.service").is_ok());
        assert!(validate_systemd_unit_name("").is_err());
        assert!(validate_systemd_unit_name("--help").is_err());
        assert!(validate_systemd_unit_name("foo;rm -rf").is_err());
        assert!(validate_systemd_unit_name("../evil.service").is_err());
    }
}
