//! Live host status snapshot collected from Linux system interfaces.

use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;

use serde::Serialize;
use sysinfo::{
    CpuRefreshKind, Disks, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate,
    RefreshKind, Signal, System, UpdateKind,
};

use crate::error::CremlynError;
use crate::refresh::query_failed_user_units;

/// Default number of top processes included in a status snapshot.
pub const DEFAULT_TOP_PROCESSES: usize = 5;

/// Point-in-time snapshot of local workstation health, vitals, and dev environment state.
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
    /// 1-, 5-, and 15-minute system load averages.
    pub load_average: LoadAverage,
    /// Number of logical CPU cores.
    pub cpu_count: usize,
    /// Aggregate CPU utilization percentage (`0.0..=100.0`).
    pub cpu_usage_percent: f32,
    /// Per-logical-core CPU utilization percentages (`0.0..=100.0`).
    pub per_core_usage: Vec<f32>,
    /// CPU package temperature in degrees Celsius, if readable from sysfs.
    pub cpu_temp_celsius: Option<f32>,
    /// RAM, Linux page cache, and swap usage in bytes.
    pub memory: MemoryStats,
    /// Laptop battery charge and power state, if a battery is present.
    pub battery: Option<BatteryStats>,
    /// Primary active non-loopback IPv4 network interface, if connected.
    pub network: Option<NetworkInfo>,
    /// Root filesystem (`/`) capacity and available space in bytes, if mounted.
    pub root_disk: Option<DiskStats>,
    /// Mounted physical/user filesystems deduplicated by mount point.
    pub disks: Vec<DiskStats>,
    /// Local TCP listening sockets parsed from `ss -tlnpH`.
    pub listening_ports: Vec<ListeningPort>,
    /// Running Podman / Toolbox containers parsed from `podman ps`.
    pub containers: Vec<ContainerInfo>,
    /// Failed `systemd --user` unit names, if any.
    pub failed_user_units: Vec<String>,
    /// Total running process count currently visible in `/proc`.
    pub total_process_count: usize,
    /// Top processes ordered by resident memory usage descending.
    pub top_memory_processes: Vec<ProcessInfo>,
}

/// System load averages over 1, 5, and 15 minutes.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct LoadAverage {
    /// 1-minute load average.
    pub one: f64,
    /// 5-minute load average.
    pub five: f64,
    /// 15-minute load average.
    pub fifteen: f64,
}

/// Memory, cache, and swap usage in bytes.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct MemoryStats {
    /// Total installed physical memory in bytes.
    pub total_bytes: u64,
    /// Active/used physical memory in bytes (excluding reclaimable Linux caches).
    pub used_bytes: u64,
    /// Memory readily available for starting new applications without swapping.
    pub available_bytes: u64,
    /// Kernel page cache, buffers, and slab reclaimable cache in bytes.
    pub cached_bytes: u64,
    /// Total configured swap space in bytes.
    pub swap_total_bytes: u64,
    /// Currently used swap space in bytes.
    pub swap_used_bytes: u64,
}

/// Laptop battery metrics read from `/sys/class/power_supply`.
#[derive(Debug, Clone, Serialize)]
pub struct BatteryStats {
    /// Remaining charge percentage (`0..=100`).
    pub percent: u8,
    /// Kernel status string (e.g. `Charging`, `Discharging`, `Full`).
    pub status: String,
    /// Live power draw or charge rate in watts, when exposed by firmware.
    pub power_watts: Option<f32>,
}

/// Primary active network interface summary.
#[derive(Debug, Clone, Serialize)]
pub struct NetworkInfo {
    /// Interface name (e.g. `wlp0s20f3`, `enp3s0`).
    pub interface: String,
    /// Primary IPv4 address without CIDR mask.
    pub ipv4: String,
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

/// Local TCP listening port discovered via `ss`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ListeningPort {
    /// TCP port number.
    pub port: u16,
    /// Bind address (e.g. `127.0.0.1`, `0.0.0.0`, `::`).
    pub address: String,
    /// Owning process name when visible to the current user.
    pub process: Option<String>,
    /// Owning process PID when visible to the current user.
    pub pid: Option<u32>,
}

/// Running Podman or Toolbox container summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ContainerInfo {
    /// Container name.
    pub name: String,
    /// Human-readable runtime status (e.g. `Up 2 hours`).
    pub status: String,
    /// Image reference.
    pub image: String,
    /// True if this container looks like a Fedora Toolbox container.
    pub is_toolbox: bool,
}

/// Summary of a single running process.
#[derive(Debug, Clone, Serialize)]
pub struct ProcessInfo {
    /// Linux process ID.
    pub pid: u32,
    /// Process command name.
    pub name: String,
    /// Resident memory usage in bytes.
    pub memory_bytes: u64,
    /// CPU utilization percentage (may exceed 100% on multi-core workloads).
    pub cpu_usage_percent: f32,
}

/// Collect a live snapshot of the local host with default top-process count.
pub fn collect_status() -> SystemStatus {
    collect_status_with_top(DEFAULT_TOP_PROCESSES)
}

/// Collect a live snapshot of host vitals, dev environment state, and top `top_n` RAM processes.
pub fn collect_status_with_top(top_n: usize) -> SystemStatus {
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_cpu(CpuRefreshKind::everything())
            .with_memory(MemoryRefreshKind::everything()),
    );

    if top_n > 0 {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
    }

    // sysinfo requires two CPU samples separated by its minimum interval for accurate usage.
    thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();
    if top_n > 0 {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cpu().with_memory(),
        );
    }

    let disks = collect_disks();
    let root_disk = disks.iter().find(|disk| disk.mount_point == "/").cloned();
    let load = System::load_average();

    SystemStatus {
        hostname: System::host_name().unwrap_or_else(|| String::from("unknown")),
        os_version: System::long_os_version().unwrap_or_else(|| String::from("unknown")),
        kernel_version: System::kernel_version().unwrap_or_else(|| String::from("unknown")),
        uptime_secs: System::uptime(),
        load_average: LoadAverage {
            one: load.one,
            five: load.five,
            fifteen: load.fifteen,
        },
        cpu_count: sys.cpus().len(),
        cpu_usage_percent: sys.global_cpu_usage(),
        per_core_usage: sys.cpus().iter().map(sysinfo::Cpu::cpu_usage).collect(),
        cpu_temp_celsius: collect_cpu_temp_celsius(),
        memory: collect_memory_stats_with_fallback(&sys),
        battery: collect_battery(),
        network: collect_primary_network(),
        root_disk,
        disks,
        listening_ports: collect_listening_ports(),
        containers: collect_running_containers(),
        failed_user_units: query_failed_user_units(),
        total_process_count: sys.processes().len(),
        top_memory_processes: collect_top_processes(&sys, top_n),
    }
}

/// Persistent, non-blocking telemetry sampler for interactive TUI loops.
///
/// Reuses a single [`sysinfo::System`] instance across ticks so CPU and process deltas are
/// computed immediately without blocking sleeps, while caching slower probes (`ss`, `podman`,
/// `systemctl`, `ip`, disks) until the caller requests a slow refresh.
#[derive(Debug)]
pub struct LiveCollector {
    sys: System,
    max_processes: usize,
    hostname: String,
    os_version: String,
    kernel_version: String,
    network: Option<NetworkInfo>,
    disks: Vec<DiskStats>,
    listening_ports: Vec<ListeningPort>,
    containers: Vec<ContainerInfo>,
    failed_user_units: Vec<String>,
    has_slow_sample: bool,
}

impl LiveCollector {
    /// Initialize a persistent collector and prime its first CPU/process baseline.
    pub fn new(max_processes: usize) -> Self {
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::everything())
                .with_memory(MemoryRefreshKind::everything()),
        );
        if max_processes > 0 {
            sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
        }

        Self {
            sys,
            max_processes,
            hostname: System::host_name().unwrap_or_else(|| String::from("unknown")),
            os_version: System::long_os_version().unwrap_or_else(|| String::from("unknown")),
            kernel_version: System::kernel_version().unwrap_or_else(|| String::from("unknown")),
            network: None,
            disks: Vec::new(),
            listening_ports: Vec::new(),
            containers: Vec::new(),
            failed_user_units: Vec::new(),
            has_slow_sample: false,
        }
    }

    /// Sample live CPU, memory, battery, temperature, and process metrics without sleeping.
    ///
    /// When `refresh_slow` is `true` (or on the very first call), also refreshes disks,
    /// network, listening ports, Podman/Toolbox containers, and failed user systemd units.
    pub fn sample(&mut self, refresh_slow: bool) -> SystemStatus {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();
        if self.max_processes > 0 {
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing().with_cpu().with_memory(),
            );
        }

        if refresh_slow || !self.has_slow_sample {
            self.disks = collect_disks();
            self.network = collect_primary_network();
            self.listening_ports = collect_listening_ports();
            self.containers = collect_running_containers();
            self.failed_user_units = query_failed_user_units();
            self.has_slow_sample = true;
        }

        let root_disk = self
            .disks
            .iter()
            .find(|disk| disk.mount_point == "/")
            .cloned();
        let load = System::load_average();

        SystemStatus {
            hostname: self.hostname.clone(),
            os_version: self.os_version.clone(),
            kernel_version: self.kernel_version.clone(),
            uptime_secs: System::uptime(),
            load_average: LoadAverage {
                one: load.one,
                five: load.five,
                fifteen: load.fifteen,
            },
            cpu_count: self.sys.cpus().len(),
            cpu_usage_percent: self.sys.global_cpu_usage(),
            per_core_usage: self
                .sys
                .cpus()
                .iter()
                .map(sysinfo::Cpu::cpu_usage)
                .collect(),
            cpu_temp_celsius: collect_cpu_temp_celsius(),
            memory: collect_memory_stats_with_fallback(&self.sys),
            battery: collect_battery(),
            network: self.network.clone(),
            root_disk,
            disks: self.disks.clone(),
            listening_ports: self.listening_ports.clone(),
            containers: self.containers.clone(),
            failed_user_units: self.failed_user_units.clone(),
            total_process_count: self.sys.processes().len(),
            top_memory_processes: collect_top_processes(&self.sys, self.max_processes),
        }
    }
}

/// Detailed metadata fetched on demand for a single process.
#[derive(Debug, Clone, Serialize)]
pub struct ProcessDetail {
    /// Linux process ID.
    pub pid: u32,
    /// Parent process ID, if available.
    pub parent_pid: Option<u32>,
    /// Process command name.
    pub name: String,
    /// Full command-line invocation (without environment variables).
    pub cmdline: String,
    /// Current working directory of the process, when readable by the current user.
    pub cwd: Option<String>,
    /// Executable path on disk, when readable by the current user.
    pub exe: Option<String>,
    /// Resident memory usage in bytes.
    pub memory_bytes: u64,
    /// Process runtime in seconds.
    pub run_time_secs: u64,
}

/// Inspect a single process by PID on demand (reads cmdline, cwd, exe, memory, runtime).
pub fn inspect_process(pid: u32) -> Option<ProcessDetail> {
    let target = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing()
            .with_memory()
            .with_cmd(UpdateKind::Always)
            .with_cwd(UpdateKind::Always)
            .with_exe(UpdateKind::Always),
    );
    let proc_ = sys.process(target)?;
    let cmd_parts: Vec<String> = proc_
        .cmd()
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    let name = proc_.name().to_string_lossy().into_owned();
    let cmdline = if cmd_parts.is_empty() {
        name.clone()
    } else {
        cmd_parts.join(" ")
    };

    Some(ProcessDetail {
        pid,
        parent_pid: proc_.parent().map(Pid::as_u32),
        name,
        cmdline,
        cwd: proc_.cwd().map(|p| p.display().to_string()),
        exe: proc_.exe().map(|p| p.display().to_string()),
        memory_bytes: proc_.memory(),
        run_time_secs: proc_.run_time(),
    })
}

/// Send `SIGTERM` to a user process, refusing critical PIDs (`<= 1`) and Cremlyn itself.
///
/// # Errors
///
/// Returns [`CremlynError::System`] if the PID is protected, does not exist, or the OS
/// rejects the signal (for example, permission denied on another user's process).
pub fn terminate_process(pid: u32) -> Result<(), CremlynError> {
    if pid <= 1 {
        return Err(CremlynError::System(String::from(
            "refusing to terminate init/kernel PID <= 1",
        )));
    }
    if pid == std::process::id() {
        return Err(CremlynError::System(String::from(
            "refusing to terminate cremlyn itself",
        )));
    }

    let target = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing(),
    );
    let Some(proc_) = sys.process(target) else {
        return Err(CremlynError::System(format!("process {pid} not found")));
    };

    match proc_.kill_with(Signal::Term) {
        Some(true) => Ok(()),
        Some(false) => Err(CremlynError::System(format!(
            "permission denied or unable to signal PID {pid}"
        ))),
        None => Err(CremlynError::System(String::from(
            "SIGTERM is not supported on this platform",
        ))),
    }
}

/// Collect current memory, Linux cache, and swap statistics quickly without sleeping.
pub fn collect_memory_stats() -> MemoryStats {
    let sys = System::new_with_specifics(
        RefreshKind::nothing().with_memory(MemoryRefreshKind::everything()),
    );
    collect_memory_stats_with_fallback(&sys)
}

/// Collect top `limit` processes by resident memory usage without a CPU sleep interval.
pub fn collect_top_memory_processes(limit: usize) -> Vec<ProcessInfo> {
    if limit == 0 {
        return Vec::new();
    }
    let mut sys = System::new();
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_memory(),
    );
    collect_top_processes(&sys, limit)
}

fn collect_top_processes(sys: &System, limit: usize) -> Vec<ProcessInfo> {
    if limit == 0 {
        return Vec::new();
    }
    let mut procs: Vec<ProcessInfo> = sys
        .processes()
        .values()
        .map(|proc_| ProcessInfo {
            pid: proc_.pid().as_u32(),
            name: proc_.name().to_string_lossy().into_owned(),
            memory_bytes: proc_.memory(),
            cpu_usage_percent: proc_.cpu_usage(),
        })
        .collect();

    procs.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    procs.truncate(limit);
    procs
}

fn collect_cpu_temp_celsius() -> Option<f32> {
    let entries = fs::read_dir("/sys/class/thermal").ok()?;
    let mut readings = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with("thermal_zone") {
            continue;
        }
        let Ok(zone_type) = fs::read_to_string(path.join("type")) else {
            continue;
        };
        let Ok(raw_temp) = fs::read_to_string(path.join("temp")) else {
            continue;
        };
        if let Ok(millideg) = raw_temp.trim().parse::<i64>()
            && millideg > 1_000
            && millideg < 150_000
        {
            readings.push((zone_type.trim().to_string(), millideg as f32 / 1000.0));
        }
    }

    select_preferred_cpu_temp(&readings)
}

fn select_preferred_cpu_temp(readings: &[(String, f32)]) -> Option<f32> {
    const PRIORITY: &[&str] = &[
        "x86_pkg_temp",
        "k10temp",
        "TCPU",
        "cpu_thermal",
        "coretemp",
        "acpitz",
    ];
    for wanted in PRIORITY {
        if let Some((_, temp)) = readings
            .iter()
            .find(|(kind, _)| kind.eq_ignore_ascii_case(wanted))
        {
            return Some(*temp);
        }
    }
    readings.first().map(|(_, temp)| *temp)
}

fn collect_battery() -> Option<BatteryStats> {
    let entries = fs::read_dir("/sys/class/power_supply").ok()?;
    let mut candidates: Vec<_> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with("BAT"))
        })
        .collect();
    candidates.sort();

    let bat_dir = candidates.into_iter().next()?;
    let capacity = fs::read_to_string(bat_dir.join("capacity"))
        .ok()?
        .trim()
        .parse::<u8>()
        .ok()?
        .min(100);
    let status = fs::read_to_string(bat_dir.join("status"))
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| String::from("Unknown"));

    let power_watts = read_sysfs_u64(&bat_dir.join("power_now"))
        .filter(|&uw| uw > 0)
        .map(|uw| uw as f32 / 1_000_000.0)
        .or_else(|| {
            let current = read_sysfs_u64(&bat_dir.join("current_now"))?;
            let voltage = read_sysfs_u64(&bat_dir.join("voltage_now"))?;
            let watts = (current as f64 * voltage as f64) / 1_000_000_000_000.0;
            (watts > 0.05).then_some(watts as f32)
        });

    Some(BatteryStats {
        percent: capacity,
        status,
        power_watts,
    })
}

fn read_sysfs_u64(path: &Path) -> Option<u64> {
    fs::read_to_string(path).ok()?.trim().parse::<u64>().ok()
}

fn collect_primary_network() -> Option<NetworkInfo> {
    let output = Command::new("ip")
        .args(["-brief", "-4", "addr", "show"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ip_brief(&stdout)
}

fn parse_ip_brief(stdout: &str) -> Option<NetworkInfo> {
    for line in stdout.lines() {
        let mut parts = line.split_whitespace();
        let iface = parts.next()?;
        let state = parts.next()?;
        let addr_cidr = parts.next()?;
        if iface == "lo" || !state.eq_ignore_ascii_case("UP") {
            continue;
        }
        let ipv4 = addr_cidr.split('/').next().unwrap_or(addr_cidr);
        return Some(NetworkInfo {
            interface: iface.to_string(),
            ipv4: ipv4.to_string(),
        });
    }
    None
}

fn collect_listening_ports() -> Vec<ListeningPort> {
    let Ok(output) = Command::new("ss").args(["-tlnpH"]).output() else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_ss_listening_ports(&stdout)
}

fn parse_ss_listening_ports(stdout: &str) -> Vec<ListeningPort> {
    let mut seen = HashSet::new();
    let mut ports = Vec::new();

    for line in stdout.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 4 || cols[0] != "LISTEN" {
            continue;
        }
        let Some((address, port)) = split_host_port(cols[3]) else {
            continue;
        };
        let (process, pid) = cols
            .get(5..)
            .map(|rest| parse_ss_users(&rest.join(" ")))
            .unwrap_or((None, None));

        if seen.insert((port, process.clone())) {
            ports.push(ListeningPort {
                port,
                address,
                process,
                pid,
            });
        }
    }

    ports.sort_by(|a, b| a.port.cmp(&b.port).then_with(|| a.process.cmp(&b.process)));
    ports
}

fn split_host_port(endpoint: &str) -> Option<(String, u16)> {
    let (host, port_str) = endpoint.rsplit_once(':')?;
    let port = port_str.parse::<u16>().ok()?;
    let clean_host = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .split('%')
        .next()
        .unwrap_or(host);
    Some((clean_host.to_string(), port))
}

fn parse_ss_users(field: &str) -> (Option<String>, Option<u32>) {
    let process = field
        .split('"')
        .nth(1)
        .filter(|name| !name.is_empty())
        .map(ToString::to_string);
    let pid = field
        .split("pid=")
        .nth(1)
        .and_then(|tail| tail.split([',', ')']).next())
        .and_then(|num| num.parse::<u32>().ok());
    (process, pid)
}

fn collect_running_containers() -> Vec<ContainerInfo> {
    let Ok(output) = Command::new("podman")
        .args(["ps", "--format", "{{.Names}}\t{{.Status}}\t{{.Image}}"])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_podman_ps(&stdout)
}

fn parse_podman_ps(stdout: &str) -> Vec<ContainerInfo> {
    stdout
        .lines()
        .filter_map(|line| {
            let mut cols = line.splitn(3, '\t');
            let name = cols.next()?.trim();
            if name.is_empty() {
                return None;
            }
            let status = cols.next().unwrap_or("").trim();
            let image = cols.next().unwrap_or("").trim();
            let lower_name = name.to_ascii_lowercase();
            let lower_image = image.to_ascii_lowercase();
            let is_toolbox = lower_name.contains("toolbox") || lower_image.contains("toolbox");
            Some(ContainerInfo {
                name: name.to_string(),
                status: status.to_string(),
                image: image.to_string(),
                is_toolbox,
            })
        })
        .collect()
}

fn collect_disks() -> Vec<DiskStats> {
    let disk_list = Disks::new_with_refreshed_list();
    let mut raw: Vec<(String, String, u64, u64)> = disk_list
        .list()
        .iter()
        .filter(|disk| disk.total_space() > 0)
        .map(|disk| {
            (
                disk.mount_point().display().to_string(),
                disk.name().to_string_lossy().into_owned(),
                disk.total_space(),
                disk.available_space(),
            )
        })
        .filter(|(mount, _, _, _)| !mount.is_empty())
        .collect();

    // Sort `/` first so btrfs subvolumes or bind mounts sharing `/`s block device deduplicate cleanly.
    raw.sort_by(|a, b| {
        let a_not_root = a.0 != "/";
        let b_not_root = b.0 != "/";
        a_not_root.cmp(&b_not_root).then_with(|| a.0.cmp(&b.0))
    });

    let mut seen_mounts = HashSet::new();
    let mut seen_devices = HashSet::new();
    let mut disks = Vec::new();

    for (mount, device, total_bytes, available_bytes) in raw {
        if mount != "/" && !device.is_empty() && seen_devices.contains(&device) {
            continue;
        }
        if seen_mounts.insert(mount.clone()) {
            if !device.is_empty() {
                seen_devices.insert(device);
            }
            disks.push(DiskStats {
                mount_point: mount,
                total_bytes,
                available_bytes,
            });
        }
    }

    disks
}

fn collect_memory_stats_with_fallback(sys: &System) -> MemoryStats {
    if let Ok(raw) = fs::read_to_string(Path::new("/proc/meminfo"))
        && let Some(parsed) = parse_proc_meminfo(&raw)
    {
        return parsed;
    }

    let total = sys.total_memory();
    let used = sys.used_memory();
    let available = sys.available_memory();
    MemoryStats {
        total_bytes: total,
        used_bytes: used,
        available_bytes: available,
        cached_bytes: total.saturating_sub(used).saturating_sub(sys.free_memory()),
        swap_total_bytes: sys.total_swap(),
        swap_used_bytes: sys.used_swap(),
    }
}

/// Parse Linux `/proc/meminfo` into [`MemoryStats`], returning `None` if `MemTotal` is absent.
pub(crate) fn parse_proc_meminfo(contents: &str) -> Option<MemoryStats> {
    let mut mem_total = None;
    let mut mem_free = 0u64;
    let mut mem_available = None;
    let mut buffers = 0u64;
    let mut cached = 0u64;
    let mut sreclaimable = 0u64;
    let mut swap_total = 0u64;
    let mut swap_free = 0u64;

    for line in contents.lines() {
        let Some((key, rest)) = line.split_once(':') else {
            continue;
        };
        let Some(kb) = rest
            .split_whitespace()
            .next()
            .and_then(|val| val.parse::<u64>().ok())
        else {
            continue;
        };
        let bytes = kb.saturating_mul(1024);
        match key {
            "MemTotal" => mem_total = Some(bytes),
            "MemFree" => mem_free = bytes,
            "MemAvailable" => mem_available = Some(bytes),
            "Buffers" => buffers = bytes,
            "Cached" => cached = bytes,
            "SReclaimable" => sreclaimable = bytes,
            "SwapTotal" => swap_total = bytes,
            "SwapFree" => swap_free = bytes,
            _ => {}
        }
    }

    let total_bytes = mem_total?;
    let cached_bytes = buffers.saturating_add(cached).saturating_add(sreclaimable);
    let available_bytes = mem_available.unwrap_or_else(|| mem_free.saturating_add(cached_bytes));
    let used_bytes = total_bytes.saturating_sub(available_bytes);
    let swap_used_bytes = swap_total.saturating_sub(swap_free);

    Some(MemoryStats {
        total_bytes,
        used_bytes,
        available_bytes,
        cached_bytes,
        swap_total_bytes: swap_total,
        swap_used_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_proc_meminfo_extracts_active_cache_and_swap() {
        let sample = "\
MemTotal:        7874280 kB
MemFree:          206268 kB
MemAvailable:    2592904 kB
Buffers:             572 kB
Cached:          2948376 kB
SwapTotal:       7873532 kB
SwapFree:        4181764 kB
SReclaimable:     300768 kB
";
        let stats = parse_proc_meminfo(sample);
        assert!(stats.is_some());
        if let Some(m) = stats {
            assert_eq!(m.total_bytes, 7_874_280 * 1024);
            assert_eq!(m.available_bytes, 2_592_904 * 1024);
            assert_eq!(m.used_bytes, (7_874_280 - 2_592_904) * 1024);
            assert_eq!(m.cached_bytes, (572 + 2_948_376 + 300_768) * 1024);
            assert_eq!(m.swap_total_bytes, 7_873_532 * 1024);
            assert_eq!(m.swap_used_bytes, (7_873_532 - 4_181_764) * 1024);
        }
    }

    #[test]
    fn parse_proc_meminfo_returns_none_without_mem_total() {
        assert!(parse_proc_meminfo("MemFree: 1000 kB\n").is_none());
    }

    #[test]
    fn select_preferred_cpu_temp_picks_package_sensor_first() {
        let readings = vec![
            (String::from("acpitz"), 46.0),
            (String::from("iwlwifi_1"), 41.0),
            (String::from("x86_pkg_temp"), 62.0),
        ];
        assert_eq!(select_preferred_cpu_temp(&readings), Some(62.0));
        assert_eq!(select_preferred_cpu_temp(&[]), None);
    }

    #[test]
    fn parse_ip_brief_skips_loopback_and_picks_up_interface() {
        let sample = "\
lo               UNKNOWN        127.0.0.1/8
wlp0s20f3        UP             192.168.1.58/24
";
        let net = parse_ip_brief(sample);
        assert!(net.is_some());
        if let Some(info) = net {
            assert_eq!(info.interface, "wlp0s20f3");
            assert_eq!(info.ipv4, "192.168.1.58");
        }
    }

    #[test]
    fn parse_ss_listening_ports_parses_and_deduplicates_v4_v6() {
        let sample = "\
LISTEN 0 4096 127.0.0.1:5432 0.0.0.0:* users:((\"postgres\",pid=1012,fd=6))
LISTEN 0 4096 [::1]:5432 [::]:* users:((\"postgres\",pid=1012,fd=7))
LISTEN 0 511 *:3000 *:* users:((\"node\",pid=2204,fd=19))
LISTEN 0 128 127.0.0.53%lo:53 0.0.0.0:*
";
        let ports = parse_ss_listening_ports(sample);
        assert_eq!(ports.len(), 3);
        assert_eq!(ports[0].port, 53);
        assert_eq!(ports[0].address, "127.0.0.53");
        assert_eq!(ports[0].process, None);
        assert_eq!(ports[1].port, 3000);
        assert_eq!(ports[1].process.as_deref(), Some("node"));
        assert_eq!(ports[1].pid, Some(2204));
        assert_eq!(ports[2].port, 5432);
        assert_eq!(ports[2].process.as_deref(), Some("postgres"));
    }

    #[test]
    fn parse_podman_ps_detects_toolbox_and_regular_containers() {
        let sample = "\
fedora-toolbox-44\tUp 2 hours\tregistry.fedoraproject.org/fedora-toolbox:44
pg-dev\tUp 45 minutes\tdocker.io/library/postgres:16
";
        let containers = parse_podman_ps(sample);
        assert_eq!(containers.len(), 2);
        assert!(containers[0].is_toolbox);
        assert_eq!(containers[0].name, "fedora-toolbox-44");
        assert!(!containers[1].is_toolbox);
        assert_eq!(containers[1].name, "pg-dev");
    }

    #[test]
    fn collect_status_reports_valid_host_invariants() -> Result<(), serde_json::Error> {
        let status = collect_status();

        assert!(!status.hostname.is_empty());
        assert!(status.cpu_count > 0);
        assert_eq!(status.per_core_usage.len(), status.cpu_count);
        assert!(status.memory.total_bytes > 0);
        assert!(status.memory.used_bytes <= status.memory.total_bytes);
        assert!(status.memory.available_bytes <= status.memory.total_bytes);
        assert!(status.top_memory_processes.len() <= DEFAULT_TOP_PROCESSES);

        if let Some(ref disk) = status.root_disk {
            assert_eq!(disk.mount_point, "/");
            assert!(disk.available_bytes <= disk.total_bytes);
        }

        let json = serde_json::to_string(&status)?;
        assert!(json.contains("\"hostname\""));
        assert!(json.contains("\"listening_ports\""));
        assert!(json.contains("\"containers\""));
        Ok(())
    }

    #[test]
    fn inspect_and_terminate_process_enforce_safety_guardrails() {
        let self_pid = std::process::id();
        let detail = inspect_process(self_pid);
        assert!(detail.is_some());
        if let Some(d) = detail {
            assert_eq!(d.pid, self_pid);
            assert!(!d.cmdline.is_empty());
        }

        assert!(terminate_process(0).is_err());
        assert!(terminate_process(1).is_err());
        assert!(terminate_process(self_pid).is_err());
    }
}
