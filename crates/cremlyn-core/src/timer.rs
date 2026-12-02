//! Management of Cremlyn's non-root `systemd --user` periodic snapshot timer.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::Serialize;

use crate::error::CremlynError;

/// Default periodic snapshot interval in minutes.
pub const DEFAULT_TIMER_INTERVAL_MINS: u64 = 15;

const SERVICE_FILE: &str = "cremlyn-snapshot.service";
const TIMER_FILE: &str = "cremlyn-snapshot.timer";

/// Previewable plan for installing the `systemd --user` snapshot service and timer.
#[derive(Debug, Clone, Serialize)]
pub struct TimerInstallPlan {
    /// Target directory (`~/.config/systemd/user`).
    pub unit_dir: PathBuf,
    /// Full path to the generated `.service` unit.
    pub service_path: PathBuf,
    /// Full path to the generated `.timer` unit.
    pub timer_path: PathBuf,
    /// Path to the `cremlyn` executable invoked by `ExecStart`.
    pub binary_path: PathBuf,
    /// Snapshot cadence in minutes.
    pub interval_mins: u64,
    /// Retention pruning window passed to `cremlyn snapshot`.
    pub retention_days: u64,
    /// Rendered contents of `cremlyn-snapshot.service`.
    pub service_unit: String,
    /// Rendered contents of `cremlyn-snapshot.timer`.
    pub timer_unit: String,
}

/// Live status of Cremlyn's `systemd --user` snapshot timer.
#[derive(Debug, Clone, Serialize)]
pub struct TimerStatus {
    /// Full path to `cremlyn-snapshot.service`.
    pub service_path: PathBuf,
    /// Full path to `cremlyn-snapshot.timer`.
    pub timer_path: PathBuf,
    /// True if both unit files exist on disk.
    pub installed: bool,
    /// Reported `systemctl --user is-enabled` state (e.g. `enabled`, `disabled`).
    pub enabled_state: String,
    /// Reported `systemctl --user is-active` state (e.g. `active`, `inactive`).
    pub active_state: String,
}

/// Resolve the user's `systemd --user` unit directory (`~/.config/systemd/user`).
pub fn default_systemd_user_dir() -> PathBuf {
    if let Ok(xdg_cfg) = env::var("XDG_CONFIG_HOME")
        && !xdg_cfg.is_empty()
    {
        return PathBuf::from(xdg_cfg).join("systemd").join("user");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("systemd")
            .join("user");
    }
    PathBuf::from(".config/systemd/user")
}

/// Build a read-only preview of the unit files that `install_timer` will write.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if `interval_mins == 0` or `binary_path` is empty.
pub fn plan_timer_install(
    unit_dir: &Path,
    binary_path: &Path,
    interval_mins: u64,
    retention_days: u64,
) -> Result<TimerInstallPlan, CremlynError> {
    if interval_mins == 0 {
        return Err(CremlynError::System(String::from(
            "timer interval must be at least 1 minute",
        )));
    }
    if binary_path.as_os_str().is_empty() {
        return Err(CremlynError::System(String::from(
            "binary path cannot be empty",
        )));
    }

    let exec_bin = binary_path.display().to_string();
    let service_unit = format!(
        "[Unit]\n\
         Description=Cremlyn periodic workstation snapshot\n\
         After=default.target\n\
         \n\
         [Service]\n\
         Type=oneshot\n\
         ExecStart={exec_bin} snapshot --retention-days {retention_days}\n\
         Nice=15\n\
         IOSchedulingClass=idle\n"
    );

    let timer_unit = format!(
        "[Unit]\n\
         Description=Run Cremlyn workstation snapshot every {interval_mins} minutes\n\
         \n\
         [Timer]\n\
         OnBootSec=2m\n\
         OnUnitActiveSec={interval_mins}m\n\
         Persistent=true\n\
         Unit={SERVICE_FILE}\n\
         \n\
         [Install]\n\
         WantedBy=timers.target\n"
    );

    Ok(TimerInstallPlan {
        unit_dir: unit_dir.to_path_buf(),
        service_path: unit_dir.join(SERVICE_FILE),
        timer_path: unit_dir.join(TIMER_FILE),
        binary_path: binary_path.to_path_buf(),
        interval_mins,
        retention_days,
        service_unit,
        timer_unit,
    })
}

/// Write unit files, verify syntax when possible, reload `systemd --user`, and enable the timer.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] or [`CremlynError::CommandFailed`] if writing or enabling fails.
pub fn install_timer(plan: &TimerInstallPlan) -> Result<TimerStatus, CremlynError> {
    fs::create_dir_all(&plan.unit_dir)?;
    fs::write(&plan.service_path, &plan.service_unit)?;
    fs::write(&plan.timer_path, &plan.timer_unit)?;

    // Validate generated units with systemd-analyze when available (ignore missing binary).
    if let Ok(output) = Command::new("systemd-analyze")
        .args(["--user", "verify"])
        .arg(&plan.service_path)
        .arg(&plan.timer_path)
        .output()
        && !output.status.success()
    {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if !stderr.is_empty() && !stderr.contains("Failed to connect to bus") {
            return Err(CremlynError::CommandFailed {
                command: String::from("systemd-analyze --user verify"),
                detail: stderr,
            });
        }
    }

    run_systemctl_user(&["daemon-reload"])?;
    run_systemctl_user(&["enable", "--now", TIMER_FILE])?;

    Ok(timer_status(&plan.unit_dir))
}

/// Inspect whether Cremlyn's user timer is installed, enabled, and active.
pub fn timer_status(unit_dir: &Path) -> TimerStatus {
    let service_path = unit_dir.join(SERVICE_FILE);
    let timer_path = unit_dir.join(TIMER_FILE);
    let installed = service_path.is_file() && timer_path.is_file();

    let enabled_state = query_systemctl_state(&["is-enabled", TIMER_FILE]);
    let active_state = query_systemctl_state(&["is-active", TIMER_FILE]);

    TimerStatus {
        service_path,
        timer_path,
        installed,
        enabled_state,
        active_state,
    }
}

/// Disable and remove Cremlyn's `systemd --user` snapshot timer and service files.
///
/// # Errors
///
/// Returns [`CremlynError::Io`] if existing unit files cannot be deleted.
pub fn remove_timer(unit_dir: &Path) -> Result<TimerStatus, CremlynError> {
    // Ignore disable errors if unit was already disabled or systemd bus is absent.
    let _ = Command::new("systemctl")
        .args(["--user", "disable", "--now", TIMER_FILE])
        .output();

    for file in [unit_dir.join(TIMER_FILE), unit_dir.join(SERVICE_FILE)] {
        if file.is_file() {
            fs::remove_file(file)?;
        }
    }

    let _ = Command::new("systemctl")
        .args(["--user", "daemon-reload"])
        .output();

    Ok(timer_status(unit_dir))
}

fn run_systemctl_user(args: &[&str]) -> Result<(), CremlynError> {
    let output = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .output()?;
    if output.status.success() {
        return Ok(());
    }
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    Err(CremlynError::CommandFailed {
        command: format!("systemctl --user {}", args.join(" ")),
        detail: if detail.is_empty() {
            format!("exit status {}", output.status)
        } else {
            detail
        },
    })
}

fn query_systemctl_state(args: &[&str]) -> String {
    let Ok(output) = Command::new("systemctl").arg("--user").args(args).output() else {
        return String::from("unavailable");
    };
    let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if !stdout.is_empty() {
        return stdout;
    }
    String::from("inactive")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plan_timer_install_generates_valid_units_and_rejects_zero_interval()
    -> Result<(), Box<dyn std::error::Error>> {
        let dir = Path::new("/tmp/cremlyn-systemd-test");
        let bin = Path::new("/home/cee/.cargo/bin/cremlyn");

        assert!(plan_timer_install(dir, bin, 0, 30).is_err());

        let plan = plan_timer_install(dir, bin, 15, 30)?;
        assert!(
            plan.service_unit
                .contains("ExecStart=/home/cee/.cargo/bin/cremlyn snapshot --retention-days 30")
        );
        assert!(plan.service_unit.contains("Type=oneshot"));
        assert!(plan.timer_unit.contains("OnUnitActiveSec=15m"));
        assert!(plan.timer_unit.contains("Persistent=true"));
        assert!(plan.timer_unit.contains("WantedBy=timers.target"));
        Ok(())
    }
}
