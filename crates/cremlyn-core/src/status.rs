//! Live host status snapshot collected from Linux system interfaces.

use std::path::Path;
use std::thread;

use serde::Serialize;
use sysinfo::{CpuRefreshKind, Disks, MemoryRefreshKind, RefreshKind, System};

/// Point-in-time snapshot of local workstation health and resources.
#[derive(Debug, Clone, Serialize)]
pub struct SystemStatus {
    /// Hostname reported by the kernel.
    pub hostname: String,
    /// Human-readable OS name and version (e.g. Fedora Linux 44).
    pub os_version: String,
    /// Running Linux kernel release string.
    pub kernel_version: String,
    /// Seconds elapsed since system boot.
    pub uptime_secs: u64,
    /// Number of logical CPU cores.
    pub cpu_count: usize,
    /// Aggregate CPU utilization percentage (`0.0..=100.0`).
    pub cpu_usage_percent: f32,
    /// RAM and swap usage in bytes.
    pub memory: MemoryStats,
    /// Root filesystem (`/`) capacity and available space in bytes, if mounted.
    pub root_disk: Option<DiskStats>,
}

/// Memory and swap usage in bytes.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct MemoryStats {
    /// Total installed physical memory in bytes.
    pub total_bytes: u64,
    /// Currently used physical memory in bytes.
    pub used_bytes: u64,
    /// Total configured swap space in bytes.
    pub swap_total_bytes: u64,
    /// Currently used swap space in bytes.
    pub swap_used_bytes: u64,
}

/// Filesystem capacity metrics in bytes.
#[derive(Debug, Clone, Serialize)]
pub struct DiskStats {
    /// Mount point path (e.g. `/`).
    pub mount_point: String,
    /// Total filesystem capacity in bytes.
    pub total_bytes: u64,
    /// Available space for non-root users in bytes.
    pub available_bytes: u64,
}

/// Collect a live snapshot of the local host's CPU, memory, and root disk.
pub fn collect_status() -> SystemStatus {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything()),
    );

    // sysinfo requires two CPU samples separated by its minimum interval for accurate usage.
    thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();

    let root_disk = Disks::new_with_refreshed_list()
        .list()
        .iter()
        .find(|disk| disk.mount_point() == Path::new("/"))
        .map(|disk| DiskStats {
            mount_point: disk.mount_point().display().to_string(),
            total_bytes: disk.total_space(),
            available_bytes: disk.available_space(),
        });

    SystemStatus {
        hostname: System::host_name().unwrap_or_else(|| String::from("unknown")),
        os_version: System::long_os_version().unwrap_or_else(|| String::from("unknown")),
        kernel_version: System::kernel_version().unwrap_or_else(|| String::from("unknown")),
        uptime_secs: System::uptime(),
        cpu_count: sys.cpus().len(),
        cpu_usage_percent: sys.global_cpu_usage(),
        memory: MemoryStats {
            total_bytes: sys.total_memory(),
            used_bytes: sys.used_memory(),
            swap_total_bytes: sys.total_swap(),
            swap_used_bytes: sys.used_swap(),
        },
        root_disk,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collect_status_reports_valid_host_invariants() -> Result<(), serde_json::Error> {
        let status = collect_status();

        assert!(!status.hostname.is_empty());
        assert!(status.cpu_count > 0);
        assert!(status.memory.total_bytes > 0);
        assert!(status.memory.used_bytes <= status.memory.total_bytes);

        if let Some(ref disk) = status.root_disk {
            assert_eq!(disk.mount_point, "/");
            assert!(disk.available_bytes <= disk.total_bytes);
        }

        let json = serde_json::to_string(&status)?;
        assert!(json.contains("\"hostname\""));
        Ok(())
    }
}
