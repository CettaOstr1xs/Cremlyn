//! Live host status snapshot collected from Linux system interfaces.

use std::collections::HashSet;
use std::env;
use std::fs;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::Instant;

use serde::Serialize;
use sysinfo::{
    CpuRefreshKind, Disks, MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessStatus,
    ProcessesToUpdate, RefreshKind, Signal, System, UpdateKind,
};

use crate::error::CremlynError;
use crate::gpu::GpuSnapshot;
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
    /// CPU frequency, governor, and scheduler task counts.
    pub cpu_power: CpuPowerInfo,
    /// Additional meaningful thermal zone readings (CPU, Board, Wi-Fi, NVMe, Skin).
    pub thermal_sensors: Vec<ThermalReading>,
    /// RAM, Linux page cache, and swap usage in bytes.
    pub memory: MemoryStats,
    /// Linux ZRAM swap compression statistics from `/sys/block/zram0/mm_stat`, if active.
    pub zram: Option<ZramStats>,
    /// Linux PSI memory pressure averages from `/proc/pressure/memory`, if exposed.
    pub memory_pressure: Option<MemoryPressure>,
    /// Linux PSI CPU pressure averages from `/proc/pressure/cpu`, if exposed.
    pub cpu_pressure: Option<MemoryPressure>,
    /// Linux PSI I/O pressure averages from `/proc/pressure/io`, if exposed.
    pub io_pressure: Option<MemoryPressure>,
    /// Count of processes currently blocked in Linux `D` (uninterruptible I/O sleep) state.
    pub uninterruptible_count: usize,
    /// Live primary block-device read/write throughput from `/proc/diskstats`.
    pub disk_io: Option<DiskIoRate>,
    /// Laptop battery charge and power state, if a battery is present.
    pub battery: Option<BatteryStats>,
    /// Primary active non-loopback IPv4 network interface, if connected.
    pub network: Option<NetworkInfo>,
    /// Live network interface RX/TX throughput from `/proc/net/dev`.
    pub net_traffic: Option<NetTrafficRate>,
    /// Detected developer toolchains installed on this workstation (Rust, Python, Git, etc.).
    pub toolchains: Vec<ToolchainInfo>,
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

/// CPU clock speed, governor, and kernel scheduler task summary.
#[derive(Debug, Clone, Default, Serialize)]
pub struct CpuPowerInfo {
    /// Average current frequency across online cores in MHz.
    pub cur_freq_mhz: Option<u32>,
    /// Maximum scaling frequency in MHz.
    pub max_freq_mhz: Option<u32>,
    /// Active cpufreq scaling governor (e.g. `powersave`, `performance`).
    pub governor: Option<String>,
    /// Currently runnable tasks reported by `/proc/loadavg`.
    pub running_tasks: u32,
    /// Total kernel tasks/threads reported by `/proc/loadavg`.
    pub total_tasks: u32,
}

/// Named thermal zone temperature reading from `/sys/class/thermal`.
#[derive(Debug, Clone, Serialize)]
pub struct ThermalReading {
    /// Friendly short sensor label (e.g. `CPU`, `Board`, `Wi-Fi`, `NVMe`).
    pub label: String,
    /// Sensor temperature in degrees Celsius.
    pub temp_celsius: f32,
}

/// ZRAM swap compression metrics from `/sys/block/zram0/mm_stat`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct ZramStats {
    /// Uncompressed data size stored in ZRAM (bytes).
    pub orig_bytes: u64,
    /// Compressed RAM consumed by ZRAM (bytes).
    pub compr_bytes: u64,
    /// Compression ratio (`orig / compr`).
    pub ratio: f32,
}

/// Linux Pressure Stall Information (PSI) for memory (`/proc/pressure/memory`).
#[derive(Debug, Clone, Copy, Serialize)]
pub struct MemoryPressure {
    /// Percentage of time at least one task stalled on memory over the last 10s.
    pub some_avg10: f32,
    /// Percentage of time at least one task stalled on memory over the last 60s.
    pub some_avg60: f32,
    /// Percentage of time all tasks stalled on memory over the last 10s.
    pub full_avg10: f32,
}

/// Live disk I/O throughput for the primary physical block device.
#[derive(Debug, Clone, Serialize)]
pub struct DiskIoRate {
    /// Block device name (e.g. `nvme0n1`, `sda`).
    pub device: String,
    /// Current read throughput in bytes/sec.
    pub read_bytes_per_sec: u64,
    /// Current write throughput in bytes/sec.
    pub write_bytes_per_sec: u64,
    /// Cumulative bytes read since boot.
    pub total_read_bytes: u64,
    /// Cumulative bytes written since boot.
    pub total_write_bytes: u64,
}

/// Live network traffic rate for the active network interface.
#[derive(Debug, Clone, Serialize)]
pub struct NetTrafficRate {
    /// Interface name (e.g. `wlan0`, `enp3s0`).
    pub interface: String,
    /// Current receive rate in bytes/sec.
    pub rx_bytes_per_sec: u64,
    /// Current transmit rate in bytes/sec.
    pub tx_bytes_per_sec: u64,
    /// Cumulative received bytes since boot.
    pub total_rx_bytes: u64,
    /// Cumulative transmitted bytes since boot.
    pub total_tx_bytes: u64,
}

/// Detected local developer toolchain summary.
#[derive(Debug, Clone, Serialize)]
pub struct ToolchainInfo {
    /// Short tool name (e.g. `Rust`, `Python`, `Node`, `Git`, `Podman`).
    pub name: String,
    /// Compact version string (e.g. `1.100`, `3.14`, `2.49`).
    pub version: String,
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
    /// Battery health percentage (`energy_full / energy_full_design * 100`).
    pub health_percent: Option<u8>,
    /// Charge cycle count exposed by firmware, if available.
    pub cycle_count: Option<u32>,
    /// Estimated minutes remaining (discharge or time-to-full), when live wattage is available.
    pub time_remaining_mins: Option<u32>,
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
    /// Live disk read + write throughput for this PID in bytes/sec (from `/proc/<pid>/io`).
    pub io_bytes_per_sec: u64,
    /// Current working directory resolved cleanly on demand for top processes.
    pub cwd: Option<String>,
    /// True when the process is blocked in uninterruptible disk sleep (`D`-state).
    pub is_d_state: bool,
}

/// High-level root cause classification computed by [`diagnose_bottleneck`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BottleneckKind {
    /// Kernel pressures, I/O wait, memory, and thermals are balanced.
    Healthy,
    /// Uninterruptible `D`-state tasks blocked on storage/kernel I/O.
    DStateFreeze,
    /// Block I/O saturation or high PSI I/O stall latency.
    DiskIoStall,
    /// Heavy RAM / ZRAM paging and memory stall pressure.
    MemoryThrash,
    /// CPU or GPU thermal/power frequency clamp.
    ThermalThrottle,
    /// High runnable queue / CPU PSI contention.
    CpuSaturation,
}

/// Plain-English live system bottleneck diagnosis synthesized from PSI, I/O, ZRAM, and thermals.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct BottleneckReport {
    /// Primary bottleneck category.
    pub kind: BottleneckKind,
    /// Normalized severity score (`0..=100`).
    pub severity_score: u8,
    /// Short dashboard headline (e.g. `DISK I/O STALL`).
    pub headline: String,
    /// Concise root-cause metric breakdown.
    pub cause: String,
    /// Highest-impact culprit process or subsystem, if known.
    pub culprit: Option<String>,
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
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage(),
        );
    }

    // sysinfo requires two CPU samples separated by its minimum interval for accurate usage.
    thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL);
    sys.refresh_cpu_usage();
    if top_n > 0 {
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing()
                .with_cpu()
                .with_memory()
                .with_disk_usage(),
        );
    }

    let disks = collect_disks();
    let root_disk = disks.iter().find(|disk| disk.mount_point == "/").cloned();
    let load = System::load_average();
    let thermal_sensors = collect_thermal_sensors();
    let cpu_temp_celsius =
        select_preferred_cpu_temp_from_readings(&thermal_sensors).or_else(collect_cpu_temp_celsius);
    let network = collect_primary_network();
    let disk_io =
        read_primary_disk_totals().map(|(device, total_read_bytes, total_write_bytes)| {
            DiskIoRate {
                device,
                read_bytes_per_sec: 0,
                write_bytes_per_sec: 0,
                total_read_bytes,
                total_write_bytes,
            }
        });
    let net_traffic = read_net_totals(network.as_ref().map(|n| n.interface.as_str())).map(
        |(interface, total_rx_bytes, total_tx_bytes)| NetTrafficRate {
            interface,
            rx_bytes_per_sec: 0,
            tx_bytes_per_sec: 0,
            total_rx_bytes,
            total_tx_bytes,
        },
    );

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
        cpu_temp_celsius,
        cpu_power: collect_cpu_power_info(),
        thermal_sensors,
        memory: collect_memory_stats_with_fallback(&sys),
        zram: collect_zram_stats(),
        memory_pressure: collect_memory_pressure(),
        cpu_pressure: read_pressure_file("/proc/pressure/cpu"),
        io_pressure: read_pressure_file("/proc/pressure/io"),
        uninterruptible_count: count_d_state_processes(&sys),
        disk_io,
        battery: collect_battery(),
        network,
        net_traffic,
        toolchains: collect_toolchains(),
        root_disk,
        disks,
        listening_ports: collect_listening_ports(),
        containers: collect_running_containers(),
        failed_user_units: query_failed_user_units(),
        total_process_count: sys.processes().len(),
        top_memory_processes: collect_top_processes(
            &sys,
            top_n,
            sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.as_secs_f64(),
        ),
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
    toolchains: Vec<ToolchainInfo>,
    prev_disk: Option<(String, u64, u64, Instant)>,
    prev_net: Option<(String, u64, u64, Instant)>,
    prev_proc_at: Option<Instant>,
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
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_disk_usage(),
            );
        }

        let now = Instant::now();
        let prev_disk = read_primary_disk_totals().map(|(d, r, w)| (d, r, w, now));
        let prev_net = read_net_totals(None).map(|(i, rx, tx)| (i, rx, tx, now));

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
            toolchains: Vec::new(),
            prev_disk,
            prev_net,
            prev_proc_at: Some(now),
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
        let now = Instant::now();
        let proc_elapsed = self
            .prev_proc_at
            .map_or(0.0, |prev| now.duration_since(prev).as_secs_f64());
        self.prev_proc_at = Some(now);
        if self.max_processes > 0 {
            self.sys.refresh_processes_specifics(
                ProcessesToUpdate::All,
                true,
                ProcessRefreshKind::nothing()
                    .with_cpu()
                    .with_memory()
                    .with_disk_usage(),
            );
        }

        if refresh_slow || !self.has_slow_sample {
            self.disks = collect_disks();
            self.network = collect_primary_network();
            self.containers = collect_running_containers();
            self.failed_user_units = query_failed_user_units();
            if !self.has_slow_sample {
                self.toolchains = collect_toolchains();
            }
            self.has_slow_sample = true;
        }
        // `ss -tlnpH` is fast (~2ms); sample every tick so newly launched dev servers appear immediately.
        self.listening_ports = collect_listening_ports();

        let disk_io = read_primary_disk_totals().map(|(device, total_r, total_w)| {
            let (read_bps, write_bps) = match &self.prev_disk {
                Some((prev_dev, prev_r, prev_w, prev_at)) if prev_dev == &device => {
                    let secs = now.duration_since(*prev_at).as_secs_f64();
                    if secs >= 0.05 {
                        (
                            (total_r.saturating_sub(*prev_r) as f64 / secs) as u64,
                            (total_w.saturating_sub(*prev_w) as f64 / secs) as u64,
                        )
                    } else {
                        (0, 0)
                    }
                }
                _ => (0, 0),
            };
            self.prev_disk = Some((device.clone(), total_r, total_w, now));
            DiskIoRate {
                device,
                read_bytes_per_sec: read_bps,
                write_bytes_per_sec: write_bps,
                total_read_bytes: total_r,
                total_write_bytes: total_w,
            }
        });

        let preferred_iface = self.network.as_ref().map(|n| n.interface.as_str());
        let net_traffic = read_net_totals(preferred_iface).map(|(iface, total_rx, total_tx)| {
            let (rx_bps, tx_bps) = match &self.prev_net {
                Some((prev_if, prev_rx, prev_tx, prev_at)) if prev_if == &iface => {
                    let secs = now.duration_since(*prev_at).as_secs_f64();
                    if secs >= 0.05 {
                        (
                            (total_rx.saturating_sub(*prev_rx) as f64 / secs) as u64,
                            (total_tx.saturating_sub(*prev_tx) as f64 / secs) as u64,
                        )
                    } else {
                        (0, 0)
                    }
                }
                _ => (0, 0),
            };
            self.prev_net = Some((iface.clone(), total_rx, total_tx, now));
            NetTrafficRate {
                interface: iface,
                rx_bytes_per_sec: rx_bps,
                tx_bytes_per_sec: tx_bps,
                total_rx_bytes: total_rx,
                total_tx_bytes: total_tx,
            }
        });

        let root_disk = self
            .disks
            .iter()
            .find(|disk| disk.mount_point == "/")
            .cloned();
        let load = System::load_average();
        let thermal_sensors = collect_thermal_sensors();
        let cpu_temp_celsius = select_preferred_cpu_temp_from_readings(&thermal_sensors)
            .or_else(collect_cpu_temp_celsius);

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
            cpu_temp_celsius,
            cpu_power: collect_cpu_power_info(),
            thermal_sensors,
            memory: collect_memory_stats_with_fallback(&self.sys),
            zram: collect_zram_stats(),
            memory_pressure: collect_memory_pressure(),
            cpu_pressure: read_pressure_file("/proc/pressure/cpu"),
            io_pressure: read_pressure_file("/proc/pressure/io"),
            uninterruptible_count: count_d_state_processes(&self.sys),
            disk_io,
            battery: collect_battery(),
            network: self.network.clone(),
            net_traffic,
            toolchains: self.toolchains.clone(),
            root_disk,
            disks: self.disks.clone(),
            listening_ports: self.listening_ports.clone(),
            containers: self.containers.clone(),
            failed_user_units: self.failed_user_units.clone(),
            total_process_count: self.sys.processes().len(),
            top_memory_processes: collect_top_processes(
                &self.sys,
                self.max_processes,
                proc_elapsed,
            ),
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
fn ensure_mutable_pid(pid: u32) -> Result<(), CremlynError> {
    if pid <= 1 {
        return Err(CremlynError::System(String::from(
            "refusing to modify init/kernel PID <= 1",
        )));
    }
    if pid == std::process::id() {
        return Err(CremlynError::System(String::from(
            "refusing to modify cremlyn itself",
        )));
    }
    Ok(())
}

pub fn terminate_process(pid: u32) -> Result<(), CremlynError> {
    ensure_mutable_pid(pid)?;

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

fn validate_container_name(name: &str) -> Result<&str, CremlynError> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.len() > 128
        || !trimmed
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric())
    {
        return Err(CremlynError::System(format!(
            "invalid container name: `{name}`"
        )));
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-'))
    {
        return Err(CremlynError::System(format!(
            "unsupported characters in container name: `{name}`"
        )));
    }
    Ok(trimmed)
}

/// Check whether `bin` exists as an executable file on `$PATH` without invoking a shell.
#[must_use]
pub(crate) fn command_exists(bin: &str) -> bool {
    let Some(path_var) = env::var_os("PATH") else {
        return false;
    };
    env::split_paths(&path_var).any(|dir| dir.join(bin).is_file())
}

fn active_container_runtimes() -> Vec<&'static str> {
    ["podman", "docker"]
        .into_iter()
        .filter(|rt| command_exists(rt))
        .collect()
}

/// Read recent log lines from a Podman/Toolbox or Docker container (`<runtime> logs --tail <N>`).
///
/// # Errors
///
/// Returns [`CremlynError::System`] on invalid container names, [`CremlynError::Io`] if
/// no container runtime can be spawned, or [`CremlynError::CommandFailed`] if `logs` fails.
pub fn read_podman_logs(container: &str, max_lines: usize) -> Result<Vec<String>, CremlynError> {
    let name = validate_container_name(container)?;
    let tail = max_lines.clamp(1, 200).to_string();
    let runtimes = active_container_runtimes();
    let candidates: &[&str] = if runtimes.is_empty() {
        &["podman"]
    } else {
        &runtimes
    };

    let mut last_err = None;
    for &runtime in candidates {
        match Command::new(runtime)
            .args(["logs", "--tail", &tail, name])
            .output()
        {
            Ok(output) if output.status.success() => {
                let mut lines: Vec<String> = String::from_utf8_lossy(&output.stdout)
                    .lines()
                    .chain(String::from_utf8_lossy(&output.stderr).lines())
                    .map(str::trim_end)
                    .filter(|l| !l.is_empty())
                    .map(ToString::to_string)
                    .collect();
                if lines.is_empty() {
                    lines.push(format!("(no container log output for {name})"));
                }
                return Ok(lines);
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                last_err = Some(CremlynError::CommandFailed {
                    command: format!("{runtime} logs --tail {tail} {name}"),
                    detail: if stderr.is_empty() {
                        format!("exit status {}", output.status)
                    } else {
                        stderr
                    },
                });
            }
            Err(err) => {
                last_err = Some(CremlynError::Io(err));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| CremlynError::System(String::from("no container runtime"))))
}

/// Gracefully stop a running Podman, Toolbox, or Docker container (`<runtime> stop <name>`).
pub fn stop_podman_container(container: &str) -> Result<String, CremlynError> {
    let name = validate_container_name(container)?;
    let runtimes = active_container_runtimes();
    let candidates: &[&str] = if runtimes.is_empty() {
        &["podman"]
    } else {
        &runtimes
    };

    let mut last_err = None;
    for &runtime in candidates {
        match Command::new(runtime).args(["stop", name]).output() {
            Ok(output) if output.status.success() => {
                return Ok(format!("Stopped container {name} ({runtime})"));
            }
            Ok(output) => {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                last_err = Some(CremlynError::CommandFailed {
                    command: format!("{runtime} stop {name}"),
                    detail: if stderr.is_empty() {
                        format!("exit status {}", output.status)
                    } else {
                        stderr
                    },
                });
            }
            Err(err) => {
                last_err = Some(CremlynError::Io(err));
            }
        }
    }

    Err(last_err.unwrap_or_else(|| CremlynError::System(String::from("no container runtime"))))
}

/// Deprioritize (`renice +15` + `ionice idle`) or restore normal CPU/I/O priority for a PID.
///
/// Useful for keeping noisy builds or file indexers from starving interactive responsiveness
/// without killing them.
pub fn throttle_process(pid: u32, throttle: bool) -> Result<String, CremlynError> {
    ensure_mutable_pid(pid)?;
    let pid_str = pid.to_string();
    let nice_val = if throttle { "15" } else { "0" };
    let nice_out = Command::new("renice")
        .args(["-n", nice_val, "-p", &pid_str])
        .output()?;
    if !nice_out.status.success() {
        let stderr = String::from_utf8_lossy(&nice_out.stderr).trim().to_string();
        return Err(CremlynError::CommandFailed {
            command: format!("renice -n {nice_val} -p {pid}"),
            detail: if stderr.is_empty() {
                format!("exit status {}", nice_out.status)
            } else {
                stderr
            },
        });
    }

    let io_args: &[&str] = if throttle {
        &["-c", "3", "-p", &pid_str]
    } else {
        &["-c", "2", "-n", "4", "-p", &pid_str]
    };
    let io_note = match Command::new("ionice").args(io_args).output() {
        Ok(out) if out.status.success() => {
            if throttle {
                "CPU nice +15 · IO idle"
            } else {
                "CPU nice 0 · IO best-effort"
            }
        }
        _ => {
            if throttle {
                "CPU nice +15"
            } else {
                "CPU nice 0"
            }
        }
    };
    Ok(format!("Updated PID {pid}: {io_note}"))
}

/// Synthesize a plain-English live bottleneck verdict from PSI stalls, disk I/O, ZRAM, and thermals.
pub fn diagnose_bottleneck(status: &SystemStatus, gpus: &[GpuSnapshot]) -> BottleneckReport {
    let io_some = status.io_pressure.map_or(0.0, |p| p.some_avg10);
    let mem_some = status.memory_pressure.map_or(0.0, |p| p.some_avg10);
    let cpu_some = status.cpu_pressure.map_or(0.0, |p| p.some_avg10);
    let disk_bps = status.disk_io.as_ref().map_or(0, |d| {
        d.read_bytes_per_sec.saturating_add(d.write_bytes_per_sec)
    });
    let ram_pct = if status.memory.total_bytes > 0 {
        (status.memory.used_bytes as f64 / status.memory.total_bytes as f64) * 100.0
    } else {
        0.0
    };
    let zram_gib = status
        .zram
        .map_or(0.0, |z| z.orig_bytes as f64 / (1024.0 * 1024.0 * 1024.0));

    let top_io = status
        .top_memory_processes
        .iter()
        .max_by_key(|p| p.io_bytes_per_sec);
    let top_cpu = status
        .top_memory_processes
        .iter()
        .max_by(|a, b| a.cpu_usage_percent.total_cmp(&b.cpu_usage_percent));
    let top_ram = status
        .top_memory_processes
        .iter()
        .max_by_key(|p| p.memory_bytes);

    if status.uninterruptible_count >= 2 || (status.uninterruptible_count >= 1 && io_some >= 15.0) {
        let culprit = status
            .top_memory_processes
            .iter()
            .find(|p| p.is_d_state)
            .or(top_io)
            .map(|p| format!("{} (PID {})", p.name, p.pid));
        let score = (55 + (status.uninterruptible_count as u8).saturating_mul(12)).min(99);
        return BottleneckReport {
            kind: BottleneckKind::DStateFreeze,
            severity_score: score,
            headline: format!(
                "D-STATE I/O FREEZE ({} blocked)",
                status.uninterruptible_count
            ),
            cause: format!(
                "{} task(s) stuck in uninterruptible sleep · PSI io {io_some:.0}%",
                status.uninterruptible_count
            ),
            culprit,
        };
    }

    if io_some >= 18.0 || (disk_bps >= 80 * 1024 * 1024 && io_some >= 8.0) {
        let culprit = top_io.filter(|p| p.io_bytes_per_sec > 0).map(|p| {
            let mib = p.io_bytes_per_sec as f64 / (1024.0 * 1024.0);
            format!("{} (PID {}, {mib:.1} MiB/s)", p.name, p.pid)
        });
        let score = (45.0 + io_some as f64 * 0.9).round().clamp(45.0, 99.0) as u8;
        let total_mib = disk_bps as f64 / (1024.0 * 1024.0);
        return BottleneckReport {
            kind: BottleneckKind::DiskIoStall,
            severity_score: score,
            headline: format!("DISK I/O STALL (PSI {io_some:.0}%)"),
            cause: format!("Storage queue saturating tasks · {total_mib:.1} MiB/s active"),
            culprit,
        };
    }

    if mem_some >= 14.0 || (ram_pct >= 88.0 && zram_gib >= 1.0) {
        let culprit = top_ram.map(|p| {
            let mib = p.memory_bytes as f64 / (1024.0 * 1024.0);
            format!("{} (PID {}, {mib:.0} MiB)", p.name, p.pid)
        });
        let score = (50.0 + mem_some as f64 * 1.1).round().clamp(50.0, 99.0) as u8;
        return BottleneckReport {
            kind: BottleneckKind::MemoryThrash,
            severity_score: score,
            headline: format!("MEMORY THRASH (RAM {ram_pct:.0}% · PSI {mem_some:.0}%)"),
            cause: format!("Heavy paging / ZRAM {zram_gib:.1} GiB pressure stalling tasks"),
            culprit,
        };
    }

    let cpu_throttled = status.cpu_temp_celsius.is_some_and(|t| t >= 86.0)
        && matches!(
            (status.cpu_power.cur_freq_mhz, status.cpu_power.max_freq_mhz),
            (Some(cur), Some(max)) if max > 0 && cur.saturating_mul(100) < max.saturating_mul(75)
        );
    let hot_gpu = gpus
        .iter()
        .find(|g| !g.throttle_reasons.is_empty() || g.temp_celsius.is_some_and(|t| t >= 88.0));
    if cpu_throttled || hot_gpu.is_some() {
        let cause = if cpu_throttled {
            let temp = status.cpu_temp_celsius.unwrap_or(0.0);
            let cur = status.cpu_power.cur_freq_mhz.unwrap_or(0);
            let max = status.cpu_power.max_freq_mhz.unwrap_or(0);
            format!("CPU @ {temp:.0} C clamping frequency ({cur}/{max} MHz)")
        } else if let Some(gpu) = hot_gpu {
            let reasons = if gpu.throttle_reasons.is_empty() {
                format!("{:.0} C", gpu.temp_celsius.unwrap_or(0.0))
            } else {
                gpu.throttle_reasons.join(", ")
            };
            format!("GPU `{}` throttling ({reasons})", gpu.name)
        } else {
            String::from("Thermal or power limit active")
        };
        return BottleneckReport {
            kind: BottleneckKind::ThermalThrottle,
            severity_score: 76,
            headline: String::from("THERMAL / POWER THROTTLE"),
            cause,
            culprit: top_cpu
                .map(|p| format!("{} (PID {}, {:.0}%)", p.name, p.pid, p.cpu_usage_percent)),
        };
    }

    if cpu_some >= 22.0
        || (status.cpu_usage_percent >= 88.0
            && usize::try_from(status.cpu_power.running_tasks).unwrap_or(0) > status.cpu_count * 2)
    {
        let culprit = top_cpu.map(|p| {
            format!(
                "{} (PID {}, {:.0}% CPU)",
                p.name, p.pid, p.cpu_usage_percent
            )
        });
        let score = (45.0 + cpu_some as f64 * 0.8 + f64::from(status.cpu_usage_percent) * 0.2)
            .round()
            .clamp(45.0, 99.0) as u8;
        return BottleneckReport {
            kind: BottleneckKind::CpuSaturation,
            severity_score: score,
            headline: format!(
                "CPU SATURATION ({:.0}% · PSI {cpu_some:.0}%)",
                status.cpu_usage_percent
            ),
            cause: format!(
                "{} runnable tasks competing for {} threads",
                status.cpu_power.running_tasks, status.cpu_count
            ),
            culprit,
        };
    }

    let baseline = ((f64::from(status.cpu_usage_percent) * 0.25)
        + (ram_pct * 0.15)
        + f64::from(io_some + mem_some + cpu_some))
    .round()
    .clamp(0.0, 42.0) as u8;
    BottleneckReport {
        kind: BottleneckKind::Healthy,
        severity_score: baseline,
        headline: String::from("BALANCED · NO BOTTLENECK"),
        cause: format!("PSI cpu {cpu_some:.1}% · io {io_some:.1}% · mem {mem_some:.1}%"),
        culprit: None,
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
        ProcessRefreshKind::nothing()
            .with_cpu()
            .with_memory()
            .with_disk_usage(),
    );
    collect_top_processes(&sys, limit, 0.0)
}

fn count_d_state_processes(sys: &System) -> usize {
    sys.processes()
        .values()
        .filter(|p| matches!(p.status(), ProcessStatus::UninterruptibleDiskSleep))
        .count()
}

fn collect_top_processes(sys: &System, limit: usize, elapsed_secs: f64) -> Vec<ProcessInfo> {
    if limit == 0 {
        return Vec::new();
    }
    let all: Vec<ProcessInfo> = sys
        .processes()
        .values()
        .map(|proc_| {
            let du = proc_.disk_usage();
            let io_bytes = du.read_bytes.saturating_add(du.written_bytes);
            let io_bytes_per_sec = if elapsed_secs >= 0.05 {
                (io_bytes as f64 / elapsed_secs) as u64
            } else {
                0
            };
            ProcessInfo {
                pid: proc_.pid().as_u32(),
                name: proc_.name().to_string_lossy().into_owned(),
                memory_bytes: proc_.memory(),
                cpu_usage_percent: proc_.cpu_usage(),
                io_bytes_per_sec,
                cwd: None,
                is_d_state: matches!(proc_.status(), ProcessStatus::UninterruptibleDiskSleep),
            }
        })
        .collect();

    // Ensure heavy Disk I/O, hot CPU, and D-state processes always survive truncation even if
    // their resident memory is smaller than browser/IDE workers.
    let mut selected = Vec::with_capacity(limit);
    let mut seen = HashSet::with_capacity(limit);
    let mut push_unique = |p: &ProcessInfo| {
        if selected.len() < limit && seen.insert(p.pid) {
            selected.push(p.clone());
        }
    };

    for p in all.iter().filter(|p| p.is_d_state) {
        push_unique(p);
    }

    let mut by_io = all.clone();
    by_io.sort_by(|a, b| {
        b.io_bytes_per_sec
            .cmp(&a.io_bytes_per_sec)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    for p in by_io
        .iter()
        .filter(|p| p.io_bytes_per_sec >= 64 * 1024)
        .take(limit / 4)
    {
        push_unique(p);
    }

    let mut by_cpu = all.clone();
    by_cpu.sort_by(|a, b| {
        b.cpu_usage_percent
            .total_cmp(&a.cpu_usage_percent)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    for p in by_cpu
        .iter()
        .filter(|p| p.cpu_usage_percent >= 5.0)
        .take(limit / 4)
    {
        push_unique(p);
    }

    let mut by_ram = all;
    by_ram.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| a.pid.cmp(&b.pid))
    });
    for p in &by_ram {
        push_unique(p);
    }

    // Resolve cwd once only for the bounded visible slice (<0.2ms for ~80 PIDs).
    for p in &mut selected {
        p.cwd = fs::read_link(format!("/proc/{}/cwd", p.pid))
            .ok()
            .map(|path| path.to_string_lossy().into_owned());
    }

    selected
}

fn select_preferred_cpu_temp_from_readings(sensors: &[ThermalReading]) -> Option<f32> {
    sensors
        .iter()
        .find(|s| s.label == "CPU")
        .or_else(|| sensors.first())
        .map(|s| s.temp_celsius)
}

fn collect_thermal_sensors() -> Vec<ThermalReading> {
    let Ok(entries) = fs::read_dir("/sys/class/thermal") else {
        return Vec::new();
    };
    let mut raw = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !entry
            .file_name()
            .to_string_lossy()
            .starts_with("thermal_zone")
        {
            continue;
        }
        let Ok(zone_type) = fs::read_to_string(path.join("type")) else {
            continue;
        };
        let Ok(raw_temp) = fs::read_to_string(path.join("temp")) else {
            continue;
        };
        if let Ok(millideg) = raw_temp.trim().parse::<i64>()
            && (5_000..=130_000).contains(&millideg)
        {
            raw.push((zone_type.trim().to_string(), millideg as f32 / 1000.0));
        }
    }
    classify_thermal_sensors(&raw)
}

fn classify_thermal_sensors(raw: &[(String, f32)]) -> Vec<ThermalReading> {
    let mut picked: Vec<(u8, ThermalReading)> = Vec::new();
    let mut seen_labels = HashSet::new();

    for (kind, temp) in raw {
        let lower = kind.to_ascii_lowercase();
        let (prio, label) = if lower == "x86_pkg_temp"
            || lower == "k10temp"
            || lower == "coretemp"
            || lower == "cpu_thermal"
        {
            (0u8, "CPU")
        } else if lower == "tcpu" {
            (1u8, "TCPU")
        } else if lower.contains("nvme") {
            (2u8, "NVMe")
        } else if lower.contains("iwlwifi") || lower.contains("wifi") {
            (3u8, "Wi-Fi")
        } else if lower == "acpitz" {
            (4u8, "Board")
        } else if lower == "sen1" {
            (5u8, "Skin1")
        } else if lower == "sen2" {
            (6u8, "Skin2")
        } else {
            continue;
        };

        if seen_labels.insert(label) {
            picked.push((
                prio,
                ThermalReading {
                    label: label.to_string(),
                    temp_celsius: *temp,
                },
            ));
        }
    }

    picked.sort_by_key(|(prio, _)| *prio);
    // Avoid duplicating CPU + TCPU if both exist; keep the top 4 distinct zones.
    let has_pkg = picked.iter().any(|(_, r)| r.label == "CPU");
    let mut result: Vec<ThermalReading> = picked
        .into_iter()
        .filter(|(_, r)| !(has_pkg && r.label == "TCPU"))
        .map(|(_, r)| r)
        .collect();
    result.truncate(4);
    result
}

fn collect_cpu_power_info() -> CpuPowerInfo {
    let mut cur_sum_khz = 0u64;
    let mut cur_count = 0u64;
    let mut max_khz = 0u64;

    if let Ok(entries) = fs::read_dir("/sys/devices/system/cpu") {
        for entry in entries.flatten() {
            let name = entry.file_name();
            let s = name.to_string_lossy();
            if !s.starts_with("cpu") || !s[3..].bytes().all(|b| b.is_ascii_digit()) {
                continue;
            }
            let cpufreq = entry.path().join("cpufreq");
            if let Some(cur) = read_sysfs_u64(&cpufreq.join("scaling_cur_freq"))
                && cur > 0
            {
                cur_sum_khz = cur_sum_khz.saturating_add(cur);
                cur_count += 1;
            }
            if let Some(max) = read_sysfs_u64(&cpufreq.join("scaling_max_freq")) {
                max_khz = max_khz.max(max);
            }
        }
    }

    let governor = fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());

    let (running_tasks, total_tasks) = fs::read_to_string("/proc/loadavg")
        .ok()
        .and_then(|raw| parse_loadavg_tasks(&raw))
        .unwrap_or((0, 0));

    CpuPowerInfo {
        cur_freq_mhz: (cur_count > 0).then_some(((cur_sum_khz / cur_count) / 1000) as u32),
        max_freq_mhz: (max_khz > 0).then_some((max_khz / 1000) as u32),
        governor,
        running_tasks,
        total_tasks,
    }
}

fn parse_loadavg_tasks(raw: &str) -> Option<(u32, u32)> {
    let tasks = raw.split_whitespace().nth(3)?;
    let (running, total) = tasks.split_once('/')?;
    Some((running.parse().ok()?, total.parse().ok()?))
}

fn collect_zram_stats() -> Option<ZramStats> {
    let raw = fs::read_to_string("/sys/block/zram0/mm_stat").ok()?;
    parse_zram_mm_stat(&raw)
}

fn parse_zram_mm_stat(raw: &str) -> Option<ZramStats> {
    let mut parts = raw.split_whitespace();
    let orig_bytes = parts.next()?.parse::<u64>().ok()?;
    let compr_bytes = parts.next()?.parse::<u64>().ok()?;
    if orig_bytes == 0 || compr_bytes == 0 {
        return None;
    }
    Some(ZramStats {
        orig_bytes,
        compr_bytes,
        ratio: orig_bytes as f32 / compr_bytes as f32,
    })
}

fn collect_memory_pressure() -> Option<MemoryPressure> {
    read_pressure_file("/proc/pressure/memory")
}

fn read_pressure_file(path: &str) -> Option<MemoryPressure> {
    let raw = fs::read_to_string(path).ok()?;
    parse_memory_pressure(&raw)
}

fn parse_memory_pressure(raw: &str) -> Option<MemoryPressure> {
    let mut some_avg10 = None;
    let mut some_avg60 = None;
    let mut full_avg10 = None;

    for line in raw.lines() {
        let mut parts = line.split_whitespace();
        let kind = parts.next()?;
        for token in parts {
            let Some((k, v)) = token.split_once('=') else {
                continue;
            };
            let Ok(val) = v.parse::<f32>() else {
                continue;
            };
            match (kind, k) {
                ("some", "avg10") => some_avg10 = Some(val),
                ("some", "avg60") => some_avg60 = Some(val),
                ("full", "avg10") => full_avg10 = Some(val),
                _ => {}
            }
        }
    }

    Some(MemoryPressure {
        some_avg10: some_avg10?,
        some_avg60: some_avg60.unwrap_or(0.0),
        full_avg10: full_avg10.unwrap_or(0.0),
    })
}

fn read_primary_disk_totals() -> Option<(String, u64, u64)> {
    let raw = fs::read_to_string("/proc/diskstats").ok()?;
    parse_primary_diskstats(&raw)
}

fn parse_primary_diskstats(raw: &str) -> Option<(String, u64, u64)> {
    let mut best: Option<(String, u64, u64)> = None;

    for line in raw.lines() {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 10 {
            continue;
        }
        let dev = cols[2];
        if !is_primary_block_device(dev) {
            continue;
        }
        let sectors_read = cols[5].parse::<u64>().ok()?;
        let sectors_written = cols[9].parse::<u64>().ok()?;
        let read_bytes = sectors_read.saturating_mul(512);
        let write_bytes = sectors_written.saturating_mul(512);
        let activity = read_bytes.saturating_add(write_bytes);
        if best
            .as_ref()
            .is_none_or(|(_, r, w)| activity > r.saturating_add(*w))
        {
            best = Some((dev.to_string(), read_bytes, write_bytes));
        }
    }

    best
}

fn is_primary_block_device(dev: &str) -> bool {
    if dev.starts_with("nvme") {
        // Whole NVMe namespaces look like `nvme0n1` (no `p<N>` partition suffix).
        return !dev.contains('p');
    }
    if (dev.starts_with("sd") || dev.starts_with("vd") || dev.starts_with("hd"))
        && dev.len() >= 3
        && !dev.bytes().last().is_some_and(|b| b.is_ascii_digit())
    {
        return true;
    }
    if dev.starts_with("mmcblk") && !dev.contains('p') {
        return true;
    }
    false
}

fn read_net_totals(preferred_iface: Option<&str>) -> Option<(String, u64, u64)> {
    let raw = fs::read_to_string("/proc/net/dev").ok()?;
    parse_proc_net_dev(&raw, preferred_iface)
}

fn parse_proc_net_dev(raw: &str, preferred_iface: Option<&str>) -> Option<(String, u64, u64)> {
    let mut fallback: Option<(String, u64, u64)> = None;

    for line in raw.lines().skip(2) {
        let Some((iface_raw, rest)) = line.split_once(':') else {
            continue;
        };
        let iface = iface_raw.trim();
        if iface == "lo" || iface.is_empty() {
            continue;
        }
        let cols: Vec<&str> = rest.split_whitespace().collect();
        if cols.len() < 9 {
            continue;
        }
        let rx_bytes = cols[0].parse::<u64>().ok()?;
        let tx_bytes = cols[8].parse::<u64>().ok()?;

        if preferred_iface == Some(iface) {
            return Some((iface.to_string(), rx_bytes, tx_bytes));
        }
        let traffic = rx_bytes.saturating_add(tx_bytes);
        if fallback
            .as_ref()
            .is_none_or(|(_, r, t)| traffic > r.saturating_add(*t))
        {
            fallback = Some((iface.to_string(), rx_bytes, tx_bytes));
        }
    }

    fallback
}

fn collect_toolchains() -> Vec<ToolchainInfo> {
    let candidates: &[(&str, &str, &[&str])] = &[
        ("Rust", "rustc", &["--version"]),
        ("Python", "python3", &["--version"]),
        ("Node", "node", &["--version"]),
        ("Go", "go", &["version"]),
        ("Git", "git", &["--version"]),
        ("Podman", "podman", &["--version"]),
        ("Docker", "docker", &["--version"]),
    ];

    let mut found = Vec::new();
    for &(label, bin, args) in candidates {
        let Ok(out) = Command::new(bin).args(args).output() else {
            continue;
        };
        if !out.status.success() {
            continue;
        }
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(ver) = extract_compact_version(&text) {
            found.push(ToolchainInfo {
                name: label.to_string(),
                version: ver,
            });
        }
    }
    found
}

fn extract_compact_version(raw: &str) -> Option<String> {
    let line = raw.lines().next()?.trim();
    for token in line.split_whitespace() {
        let cleaned = token.trim_start_matches(['v', 'g', 'o']);
        let parts: Vec<&str> = cleaned.split('.').collect();
        if parts.len() >= 2
            && !parts[0].is_empty()
            && parts[0].bytes().all(|b| b.is_ascii_digit())
            && !parts[1].is_empty()
            && parts[1].bytes().take_while(|b| b.is_ascii_digit()).count() > 0
        {
            let minor: String = parts[1].chars().take_while(char::is_ascii_digit).collect();
            return Some(format!("{}.{minor}", parts[0]));
        }
    }
    None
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

    let power_uw = read_sysfs_u64(&bat_dir.join("power_now"))
        .filter(|&uw| uw > 0)
        .or_else(|| {
            let current = read_sysfs_u64(&bat_dir.join("current_now"))?;
            let voltage = read_sysfs_u64(&bat_dir.join("voltage_now"))?;
            let uw = (u128::from(current) * u128::from(voltage)) / 1_000_000;
            u64::try_from(uw).ok().filter(|&v| v > 50_000)
        });
    let power_watts = power_uw.map(|uw| uw as f32 / 1_000_000.0);

    let energy_now = read_sysfs_u64(&bat_dir.join("energy_now"));
    let energy_full = read_sysfs_u64(&bat_dir.join("energy_full"));
    let energy_design = read_sysfs_u64(&bat_dir.join("energy_full_design"));

    let health_percent = match (energy_full, energy_design) {
        (Some(full), Some(design)) if design > 0 => {
            Some(((full.saturating_mul(100)) / design).min(100) as u8)
        }
        _ => match (
            read_sysfs_u64(&bat_dir.join("charge_full")),
            read_sysfs_u64(&bat_dir.join("charge_full_design")),
        ) {
            (Some(full), Some(design)) if design > 0 => {
                Some(((full.saturating_mul(100)) / design).min(100) as u8)
            }
            _ => None,
        },
    };

    let cycle_count = read_sysfs_u64(&bat_dir.join("cycle_count"))
        .and_then(|c| u32::try_from(c).ok())
        .filter(|&c| c > 0);

    let time_remaining_mins = match (power_uw, energy_now, energy_full, status.as_str()) {
        (Some(uw), Some(now), _, "Discharging") if uw > 100_000 => {
            let mins = ((now as f64 / uw as f64) * 60.0).round() as u32;
            (mins > 0 && mins < 48 * 60).then_some(mins)
        }
        (Some(uw), Some(now), Some(full), "Charging") if uw > 100_000 && full > now => {
            let mins = (((full - now) as f64 / uw as f64) * 60.0).round() as u32;
            (mins > 0 && mins < 24 * 60).then_some(mins)
        }
        _ => None,
    };

    Some(BatteryStats {
        percent: capacity,
        status,
        power_watts,
        health_percent,
        cycle_count,
        time_remaining_mins,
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
    let mut seen = HashSet::new();
    let mut all = Vec::new();
    for runtime in active_container_runtimes() {
        let Ok(output) = Command::new(runtime)
            .args(["ps", "--format", "{{.Names}}\t{{.Status}}\t{{.Image}}"])
            .output()
        else {
            continue;
        };
        if !output.status.success() {
            continue;
        }
        let stdout = String::from_utf8_lossy(&output.stdout);
        for info in parse_podman_ps(&stdout) {
            if seen.insert(info.name.clone()) {
                all.push(info);
            }
        }
    }
    all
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

    #[test]
    fn parses_zram_pressure_diskstats_net_and_toolchains() {
        let zram = parse_zram_mm_stat(
            "3886567424 1289949216 1333030912 0 1709678592 19029 147827 19748 50428\n",
        );
        assert!(zram.is_some());
        if let Some(z) = zram {
            assert_eq!(z.orig_bytes, 3_886_567_424);
            assert!(z.ratio > 2.9 && z.ratio < 3.2);
        }

        let psi = parse_memory_pressure(
            "some avg10=1.25 avg60=0.80 avg300=0.40 total=6868773\n\
             full avg10=0.15 avg60=0.10 avg300=0.05 total=6373717\n",
        );
        assert!(psi.is_some());
        if let Some(p) = psi {
            assert!((p.some_avg10 - 1.25).abs() < 0.01);
            assert!((p.full_avg10 - 0.15).abs() < 0.01);
        }

        let disk = parse_primary_diskstats(
            " 259 0 nvme0n1 444020 43120 2000 814067 318326 77467 1000 245077 0 0 0\n\
             259 1 nvme0n1p1 268 1138 99999 1670 2 0 99999 0 0 0 0\n\
             251 0 zram0 100 0 50000 0 100 0 50000 0 0 0 0\n",
        );
        assert_eq!(
            disk,
            Some((String::from("nvme0n1"), 2000 * 512, 1000 * 512))
        );

        let net = parse_proc_net_dev(
            "Inter-| Receive | Transmit\n\
             face |bytes packets errs drop fifo frame compressed multicast|bytes packets\n\
               lo: 9999 10 0 0 0 0 0 0 9999 10\n\
             wlan0: 123456 100 0 0 0 0 0 0 654321 50\n",
            Some("wlan0"),
        );
        assert_eq!(net, Some((String::from("wlan0"), 123_456, 654_321)));

        assert_eq!(
            parse_loadavg_tasks("0.78 0.77 0.74 2/1862 118\n"),
            Some((2, 1862))
        );
        assert_eq!(
            extract_compact_version("rustc 1.100.1 (abc 2026-01-01)"),
            Some(String::from("1.100"))
        );
        assert_eq!(
            extract_compact_version("v22.14.0"),
            Some(String::from("22.14"))
        );
    }

    #[test]
    fn validate_container_name_rejects_flags_and_whitespace() {
        assert!(validate_container_name("fedora-toolbox-44").is_ok());
        assert!(validate_container_name("db_dev.1").is_ok());
        assert!(validate_container_name("-it").is_err());
        assert!(validate_container_name("bad name").is_err());
        assert!(validate_container_name("box;id").is_err());
        assert!(validate_container_name("").is_err());
    }

    #[test]
    fn throttle_process_enforces_pid_guard_and_bottleneck_diagnoses_io_and_ram() {
        assert!(throttle_process(1, true).is_err());
        assert!(throttle_process(std::process::id(), true).is_err());

        let mut st = collect_status_with_top(0);
        st.uninterruptible_count = 0;
        st.io_pressure = Some(MemoryPressure {
            some_avg10: 36.0,
            some_avg60: 20.0,
            full_avg10: 5.0,
        });
        st.cpu_pressure = Some(MemoryPressure {
            some_avg10: 2.0,
            some_avg60: 1.0,
            full_avg10: 0.0,
        });
        st.memory_pressure = Some(MemoryPressure {
            some_avg10: 1.0,
            some_avg60: 0.5,
            full_avg10: 0.0,
        });
        st.top_memory_processes = vec![ProcessInfo {
            pid: 9999,
            name: String::from("btrfs-worker"),
            memory_bytes: 64 * 1024 * 1024,
            cpu_usage_percent: 12.0,
            io_bytes_per_sec: 180 * 1024 * 1024,
            cwd: None,
            is_d_state: false,
        }];
        let io_report = diagnose_bottleneck(&st, &[]);
        assert_eq!(io_report.kind, BottleneckKind::DiskIoStall);
        assert!(
            io_report
                .culprit
                .as_deref()
                .is_some_and(|c| c.contains("btrfs-worker"))
        );

        st.io_pressure = Some(MemoryPressure {
            some_avg10: 1.0,
            some_avg60: 1.0,
            full_avg10: 0.0,
        });
        st.memory_pressure = Some(MemoryPressure {
            some_avg10: 28.0,
            some_avg60: 15.0,
            full_avg10: 4.0,
        });
        let mem_report = diagnose_bottleneck(&st, &[]);
        assert_eq!(mem_report.kind, BottleneckKind::MemoryThrash);
    }
}
