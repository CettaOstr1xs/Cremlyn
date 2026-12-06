//! Multi-vendor Linux GPU telemetry collector (Intel i915/xe, AMD amdgpu, NVIDIA).

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use serde::Serialize;

/// Display connector status reported under `/sys/class/drm/cardN-*`.
#[derive(Debug, Clone, Serialize)]
pub struct GpuDisplayInfo {
    /// Connector name (e.g., `eDP-1`, `HDMI-A-1`, `DP-1`).
    pub connector: String,
    /// Whether a monitor/panel is currently connected.
    pub connected: bool,
    /// Preferred/active display mode if exposed (e.g., `1920x1080`).
    pub mode: Option<String>,
}

/// Active user process holding a DRM GPU client (from `/proc/<pid>/fdinfo/*`).
#[derive(Debug, Clone, Serialize)]
pub struct GpuProcessInfo {
    /// Linux process ID.
    pub pid: u32,
    /// Process command name.
    pub name: String,
    /// Resident / system / VRAM memory attributed to this process on the GPU (bytes).
    pub memory_bytes: u64,
    /// Cumulative render engine execution time in nanoseconds (when exposed by driver).
    pub render_ns: u64,
}

/// Live snapshot for a single GPU adapter.
#[derive(Debug, Clone, Serialize)]
pub struct GpuSnapshot {
    /// DRM card identifier (e.g., `card1`, `nvidia0`).
    pub card_id: String,
    /// Human-readable GPU model name.
    pub name: String,
    /// Vendor label (`Intel`, `AMD`, `NVIDIA`, or hex vendor ID).
    pub vendor: String,
    /// Kernel driver name (e.g., `i915`, `xe`, `amdgpu`, `nvidia`).
    pub driver: String,
    /// PCI bus slot if available (e.g., `0000:00:02.0`).
    pub pci_slot: Option<String>,
    /// Live GPU busy/utilization percentage (`0.0..=100.0`), when available.
    pub busy_percent: Option<f32>,
    /// Current actual GPU core clock frequency in MHz.
    pub cur_freq_mhz: Option<u32>,
    /// Requested/target GPU clock frequency in MHz.
    pub req_freq_mhz: Option<u32>,
    /// Minimum configured GPU clock frequency in MHz.
    pub min_freq_mhz: Option<u32>,
    /// Maximum/boost GPU clock frequency in MHz.
    pub max_freq_mhz: Option<u32>,
    /// Dedicated VRAM used in bytes (discrete GPUs).
    pub vram_used_bytes: Option<u64>,
    /// Dedicated VRAM total in bytes (discrete GPUs).
    pub vram_total_bytes: Option<u64>,
    /// GPU temperature in Celsius (when exposed by GPU hwmon or `nvidia-smi`).
    pub temp_celsius: Option<f32>,
    /// GPU power draw in watts (when exposed by GPU hwmon or `nvidia-smi`).
    pub power_watts: Option<f32>,
    /// Runtime PM status (`active`, `suspended`, etc.).
    pub runtime_status: Option<String>,
    /// Active hardware throttle reasons (e.g., `thermal`, `pl1`, `prochot`).
    pub throttle_reasons: Vec<String>,
    /// Hardware command engines exposed by the GPU (e.g., `Render (rcs0)`, `Video (vcs0)`).
    pub engines: Vec<String>,
    /// Display connectors attached to this GPU.
    pub displays: Vec<GpuDisplayInfo>,
    /// Active user processes using this GPU via DRM fdinfo.
    pub processes: Vec<GpuProcessInfo>,
}

#[derive(Debug, Clone)]
struct CardMeta {
    card_id: String,
    card_path: PathBuf,
    name: String,
    vendor: String,
    driver: String,
    pci_slot: Option<String>,
    engines: Vec<String>,
}

/// Stateful, non-blocking GPU sampler for interactive TUI loops.
///
/// Caches static PCI/card metadata on creation and tracks Intel `rc6_residency_ms` deltas across
/// ticks to compute live zero-root GPU busy percentages.
#[derive(Debug)]
pub struct GpuCollector {
    cards: Vec<CardMeta>,
    prev_rc6: HashMap<String, (u64, Instant)>,
    cached_processes: Vec<GpuProcessInfo>,
    has_procs: bool,
    probe_nvidia_smi: bool,
}

impl Default for GpuCollector {
    fn default() -> Self {
        Self::new()
    }
}

impl GpuCollector {
    /// Discover DRM GPU cards on the local host and prime Intel RC6 residency baselines.
    pub fn new() -> Self {
        let cards = discover_drm_cards();
        let now = Instant::now();
        let mut prev_rc6 = HashMap::new();
        for card in &cards {
            if let Some(ms) = read_rc6_residency_ms(&card.card_path) {
                prev_rc6.insert(card.card_id.clone(), (ms, now));
            }
        }
        let probe_nvidia_smi = cards.is_empty() || cards.iter().any(|c| c.vendor == "NVIDIA");
        Self {
            cards,
            prev_rc6,
            cached_processes: Vec::new(),
            has_procs: false,
            probe_nvidia_smi,
        }
    }

    /// Sample live GPU utilization, clocks, thermals, displays, and (when `refresh_slow`) DRM
    /// process clients.
    pub fn sample(&mut self, refresh_slow: bool) -> Vec<GpuSnapshot> {
        if refresh_slow || !self.has_procs {
            self.cached_processes = collect_drm_processes();
            self.has_procs = true;
        }

        let nvidia_stats = if self.probe_nvidia_smi {
            match query_nvidia_smi() {
                Some(rows) => rows,
                None => {
                    self.probe_nvidia_smi = false;
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        let now = Instant::now();
        let mut snapshots = Vec::new();

        for card in &self.cards {
            let mut snap = sample_drm_card(card, &mut self.prev_rc6, now);

            // Enrich NVIDIA DRM card with live nvidia-smi metrics when available.
            if card.vendor == "NVIDIA"
                && let Some(nv) = nvidia_stats.first()
            {
                if !nv.name.is_empty() {
                    snap.name = nv.name.clone();
                }
                snap.busy_percent = snap.busy_percent.or(nv.busy_percent);
                snap.vram_used_bytes = snap.vram_used_bytes.or(nv.vram_used_bytes);
                snap.vram_total_bytes = snap.vram_total_bytes.or(nv.vram_total_bytes);
                snap.temp_celsius = snap.temp_celsius.or(nv.temp_celsius);
                snap.power_watts = snap.power_watts.or(nv.power_watts);
                snap.cur_freq_mhz = snap.cur_freq_mhz.or(nv.cur_freq_mhz);
                snap.max_freq_mhz = snap.max_freq_mhz.or(nv.max_freq_mhz);
            }

            snap.processes = self.cached_processes.clone();
            snapshots.push(snap);
        }

        // If no DRM card was discovered but nvidia-smi works, still surface the NVIDIA GPU.
        if snapshots.is_empty() {
            for (idx, nv) in nvidia_stats.into_iter().enumerate() {
                snapshots.push(GpuSnapshot {
                    card_id: format!("nvidia{idx}"),
                    name: nv.name,
                    vendor: String::from("NVIDIA"),
                    driver: String::from("nvidia"),
                    pci_slot: None,
                    busy_percent: nv.busy_percent,
                    cur_freq_mhz: nv.cur_freq_mhz,
                    req_freq_mhz: None,
                    min_freq_mhz: None,
                    max_freq_mhz: nv.max_freq_mhz,
                    vram_used_bytes: nv.vram_used_bytes,
                    vram_total_bytes: nv.vram_total_bytes,
                    temp_celsius: nv.temp_celsius,
                    power_watts: nv.power_watts,
                    runtime_status: Some(String::from("active")),
                    throttle_reasons: Vec::new(),
                    engines: Vec::new(),
                    displays: Vec::new(),
                    processes: self.cached_processes.clone(),
                });
            }
        }

        snapshots
    }
}

/// Collect a one-shot snapshot of all detected GPUs on this workstation.
pub fn collect_gpu_snapshots() -> Vec<GpuSnapshot> {
    let mut collector = GpuCollector::new();
    collector.sample(true)
}

fn discover_drm_cards() -> Vec<CardMeta> {
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return Vec::new();
    };
    let mut cards = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_drm_card_name(&name) {
            continue;
        }
        let card_path = entry.path();
        let device_path = card_path.join("device");
        if !device_path.exists() {
            continue;
        }

        let vendor_hex = read_trimmed(&device_path.join("vendor")).unwrap_or_default();
        let vendor = vendor_name_from_hex(&vendor_hex);
        let uevent = fs::read_to_string(device_path.join("uevent")).unwrap_or_default();
        let driver = extract_uevent_field(&uevent, "DRIVER").unwrap_or_else(|| String::from("drm"));
        let pci_slot = extract_uevent_field(&uevent, "PCI_SLOT_NAME");

        let gpu_name = pci_slot
            .as_deref()
            .and_then(resolve_lspci_name)
            .unwrap_or_else(|| format!("{vendor} GPU ({driver})"));

        let engines = read_gpu_engines(&card_path);

        cards.push(CardMeta {
            card_id: name,
            card_path,
            name: gpu_name,
            vendor,
            driver,
            pci_slot,
            engines,
        });
    }

    cards.sort_by(|a, b| a.card_id.cmp(&b.card_id));
    cards
}

fn is_drm_card_name(name: &str) -> bool {
    name.strip_prefix("card")
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
}

fn vendor_name_from_hex(hex: &str) -> String {
    match hex.trim().to_ascii_lowercase().as_str() {
        "0x8086" => String::from("Intel"),
        "0x1002" | "0x1022" => String::from("AMD"),
        "0x10de" => String::from("NVIDIA"),
        "" => String::from("Unknown"),
        other => other.to_string(),
    }
}

fn extract_uevent_field(uevent: &str, key: &str) -> Option<String> {
    let prefix = format!("{key}=");
    uevent
        .lines()
        .find_map(|line| line.strip_prefix(&prefix))
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .map(ToString::to_string)
}

fn resolve_lspci_name(pci_slot: &str) -> Option<String> {
    let output = Command::new("lspci").args(["-s", pci_slot]).output().ok()?;
    if !output.status.success() {
        return None;
    }
    let line = String::from_utf8_lossy(&output.stdout)
        .lines()
        .next()?
        .trim()
        .to_string();
    parse_lspci_gpu_name(&line)
}

fn parse_lspci_gpu_name(line: &str) -> Option<String> {
    // Example: "00:02.0 VGA compatible controller: Intel Corporation TigerLake-LP GT2 [Iris Xe Graphics] (rev 01)"
    let after_colon = line.split_once(": ")?.1.trim();
    let without_rev = after_colon
        .rsplit_once(" (rev ")
        .map_or(after_colon, |(head, _)| head)
        .trim();
    let compact = without_rev
        .replace("Intel Corporation ", "Intel ")
        .replace("Advanced Micro Devices, Inc. [AMD/ATI] ", "AMD ")
        .replace("NVIDIA Corporation ", "NVIDIA ");
    (!compact.is_empty()).then_some(compact)
}

fn sample_drm_card(
    card: &CardMeta,
    prev_rc6: &mut HashMap<String, (u64, Instant)>,
    now: Instant,
) -> GpuSnapshot {
    let device_path = card.card_path.join("device");
    let gt0 = card.card_path.join("gt").join("gt0");

    // 1. Busy %: AMD `gpu_busy_percent` directly, or Intel `rc6_residency_ms` delta.
    let busy_percent = read_u64(&device_path.join("gpu_busy_percent"))
        .map(|v| (v as f32).clamp(0.0, 100.0))
        .or_else(|| {
            let cur_ms = read_rc6_residency_ms(&card.card_path)?;
            let pct = if let Some(&(prev_ms, prev_at)) = prev_rc6.get(&card.card_id) {
                let elapsed_ms = now.duration_since(prev_at).as_secs_f64() * 1000.0;
                if elapsed_ms >= 50.0 {
                    let idle_ms = cur_ms.saturating_sub(prev_ms) as f64;
                    let busy = (1.0 - (idle_ms / elapsed_ms)) * 100.0;
                    Some((busy as f32).clamp(0.0, 100.0))
                } else {
                    None
                }
            } else {
                None
            };
            prev_rc6.insert(card.card_id.clone(), (cur_ms, now));
            pct
        });

    // 2. Clocks (Intel `gt/gt0/rps_*` or `gt_*_freq_mhz`, plus AMD hwmon fallback).
    let hwmon = find_first_hwmon(&device_path);
    let cur_freq_mhz = read_u32(&card.card_path.join("gt_act_freq_mhz"))
        .or_else(|| read_u32(&gt0.join("rps_act_freq_mhz")))
        .or_else(|| {
            hwmon
                .as_ref()
                .and_then(|h| read_u64(&h.join("freq1_input")))
                .map(|hz| (hz / 1_000_000) as u32)
        });
    let req_freq_mhz = read_u32(&card.card_path.join("gt_cur_freq_mhz"))
        .or_else(|| read_u32(&gt0.join("rps_cur_freq_mhz")));
    let min_freq_mhz = read_u32(&card.card_path.join("gt_min_freq_mhz"))
        .or_else(|| read_u32(&gt0.join("rps_min_freq_mhz")));
    let max_freq_mhz = read_u32(&card.card_path.join("gt_max_freq_mhz"))
        .or_else(|| read_u32(&gt0.join("rps_max_freq_mhz")))
        .or_else(|| read_u32(&card.card_path.join("gt_RP0_freq_mhz")));

    // 3. Dedicated VRAM (AMD amdgpu).
    let vram_used_bytes = read_u64(&device_path.join("mem_info_vram_used"));
    let vram_total_bytes = read_u64(&device_path.join("mem_info_vram_total"));

    // 4. GPU hwmon temp & power (AMD / discrete GPUs).
    let temp_celsius = hwmon
        .as_ref()
        .and_then(|h| read_u64(&h.join("temp1_input")))
        .filter(|&m| (5_000..=130_000).contains(&m))
        .map(|m| m as f32 / 1000.0);
    let power_watts = hwmon
        .as_ref()
        .and_then(|h| {
            read_u64(&h.join("power1_average")).or_else(|| read_u64(&h.join("power1_input")))
        })
        .filter(|&uw| uw > 0)
        .map(|uw| uw as f32 / 1_000_000.0);

    let runtime_status = read_trimmed(&device_path.join("power").join("runtime_status"));
    let throttle_reasons = read_intel_throttle_reasons(&gt0);
    let displays = read_displays(&card.card_id, &card.card_path);

    GpuSnapshot {
        card_id: card.card_id.clone(),
        name: card.name.clone(),
        vendor: card.vendor.clone(),
        driver: card.driver.clone(),
        pci_slot: card.pci_slot.clone(),
        busy_percent,
        cur_freq_mhz,
        req_freq_mhz,
        min_freq_mhz,
        max_freq_mhz,
        vram_used_bytes,
        vram_total_bytes,
        temp_celsius,
        power_watts,
        runtime_status,
        throttle_reasons,
        engines: card.engines.clone(),
        displays,
        processes: Vec::new(),
    }
}

fn read_rc6_residency_ms(card_path: &Path) -> Option<u64> {
    read_u64(&card_path.join("gt").join("gt0").join("rc6_residency_ms"))
        .or_else(|| read_u64(&card_path.join("power").join("rc6_residency_ms")))
}

fn read_intel_throttle_reasons(gt0: &Path) -> Vec<String> {
    if read_u32(&gt0.join("throttle_reason_status")) != Some(1) {
        return Vec::new();
    }
    const FLAGS: &[(&str, &str)] = &[
        ("throttle_reason_thermal", "thermal"),
        ("throttle_reason_prochot", "prochot"),
        ("throttle_reason_pl1", "power-PL1"),
        ("throttle_reason_pl2", "power-PL2"),
        ("throttle_reason_pl4", "power-PL4"),
        ("throttle_reason_vr_tdc", "VR-current"),
        ("throttle_reason_vr_thermalert", "VR-thermal"),
        ("throttle_reason_ratl", "RATL"),
    ];
    FLAGS
        .iter()
        .filter(|(file, _)| read_u32(&gt0.join(file)) == Some(1))
        .map(|(_, label)| (*label).to_string())
        .collect()
}

fn read_gpu_engines(card_path: &Path) -> Vec<String> {
    let Ok(entries) = fs::read_dir(card_path.join("engine")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|n| friendly_engine_name(&n))
        .collect()
}

fn friendly_engine_name(raw: &str) -> String {
    if raw.starts_with("rcs") {
        format!("Render ({raw})")
    } else if raw.starts_with("ccs") {
        format!("Compute ({raw})")
    } else if raw.starts_with("bcs") {
        format!("Blitter ({raw})")
    } else if raw.starts_with("vcs") {
        format!("Video ({raw})")
    } else if raw.starts_with("vecs") {
        format!("Enhance ({raw})")
    } else {
        raw.to_string()
    }
}

fn read_displays(card_id: &str, card_path: &Path) -> Vec<GpuDisplayInfo> {
    let Ok(entries) = fs::read_dir(card_path) else {
        return Vec::new();
    };
    let prefix = format!("{card_id}-");
    let mut displays = Vec::new();

    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(connector) = name.strip_prefix(&prefix) else {
            continue;
        };
        let path = entry.path();
        let Some(status) = read_trimmed(&path.join("status")) else {
            continue;
        };
        let connected = status.eq_ignore_ascii_case("connected");
        let mode = if connected {
            fs::read_to_string(path.join("modes"))
                .ok()
                .and_then(|m| m.lines().next().map(|l| l.trim().to_string()))
                .filter(|s| !s.is_empty())
        } else {
            None
        };
        displays.push(GpuDisplayInfo {
            connector: connector.to_string(),
            connected,
            mode,
        });
    }

    displays.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| a.connector.cmp(&b.connector))
    });
    displays
}

fn find_first_hwmon(device_path: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(device_path.join("hwmon")).ok()?;
    let mut dirs: Vec<PathBuf> = entries
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    dirs.sort();
    dirs.into_iter().next()
}

/// Scan readable user `/proc/<pid>/fdinfo/*` files for DRM GPU client memory & render usage.
fn collect_drm_processes() -> Vec<GpuProcessInfo> {
    let Ok(proc_entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut results = Vec::new();

    for entry in proc_entries.flatten() {
        let fname = entry.file_name();
        let pid_str = fname.to_string_lossy();
        let Ok(pid) = pid_str.parse::<u32>() else {
            continue;
        };
        let fd_dir = entry.path().join("fd");
        let Ok(fds) = fs::read_dir(&fd_dir) else {
            continue;
        };
        let fdinfo_dir = entry.path().join("fdinfo");

        let mut seen_clients = HashSet::new();
        let mut total_mem = 0u64;
        let mut total_render_ns = 0u64;
        let mut is_drm_user = false;

        for fd_entry in fds.flatten() {
            // Fast pre-filter: skip sockets/pipes/regular files so we only read fdinfo for DRM nodes.
            let Ok(target) = fs::read_link(fd_entry.path()) else {
                continue;
            };
            if !target.to_string_lossy().starts_with("/dev/dri/") {
                continue;
            }
            let Ok(content) = fs::read_to_string(fdinfo_dir.join(fd_entry.file_name())) else {
                continue;
            };
            if !content.contains("drm-driver:") {
                continue;
            }
            if let Some(parsed) = parse_drm_fdinfo(&content) {
                if let Some(cid) = parsed.client_id
                    && !seen_clients.insert(cid)
                {
                    continue;
                }
                is_drm_user = true;
                total_mem = total_mem.saturating_add(parsed.memory_bytes);
                total_render_ns = total_render_ns.saturating_add(parsed.render_ns);
            }
        }

        if is_drm_user {
            let name =
                read_trimmed(&entry.path().join("comm")).unwrap_or_else(|| format!("pid-{pid}"));
            results.push(GpuProcessInfo {
                pid,
                name,
                memory_bytes: total_mem,
                render_ns: total_render_ns,
            });
        }
    }

    results.sort_by(|a, b| {
        b.memory_bytes
            .cmp(&a.memory_bytes)
            .then_with(|| b.render_ns.cmp(&a.render_ns))
            .then_with(|| a.pid.cmp(&b.pid))
    });
    results.truncate(15);
    results
}

struct ParsedFdInfo {
    client_id: Option<String>,
    memory_bytes: u64,
    render_ns: u64,
}

fn parse_drm_fdinfo(content: &str) -> Option<ParsedFdInfo> {
    let mut has_driver = false;
    let mut client_id = None;
    let mut resident_bytes = 0u64;
    let mut total_bytes = 0u64;
    let mut render_ns = 0u64;

    for line in content.lines() {
        let Some((key, val)) = line.split_once(':') else {
            continue;
        };
        let key = key.trim();
        let val = val.trim();
        match key {
            "drm-driver" => has_driver = true,
            "drm-client-id" => client_id = Some(val.to_string()),
            "drm-resident-system" | "drm-resident-vram" | "drm-resident-local0" => {
                resident_bytes = resident_bytes.saturating_add(parse_fdinfo_bytes(val));
            }
            "drm-memory-system" | "drm-memory-vram" | "drm-total-system" | "drm-total-vram" => {
                total_bytes = total_bytes.saturating_add(parse_fdinfo_bytes(val));
            }
            "drm-engine-render" | "drm-engine-gfx" | "drm-engine-rcs" => {
                render_ns = render_ns.saturating_add(parse_fdinfo_ns(val));
            }
            _ => {}
        }
    }

    if !has_driver {
        return None;
    }

    Some(ParsedFdInfo {
        client_id,
        memory_bytes: if resident_bytes > 0 {
            resident_bytes
        } else {
            total_bytes
        },
        render_ns,
    })
}

fn parse_fdinfo_bytes(raw: &str) -> u64 {
    let mut parts = raw.split_whitespace();
    let Some(num) = parts.next().and_then(|v| v.parse::<u64>().ok()) else {
        return 0;
    };
    match parts.next() {
        Some("KiB") => num.saturating_mul(1024),
        Some("MiB") => num.saturating_mul(1024 * 1024),
        Some("GiB") => num.saturating_mul(1024 * 1024 * 1024),
        _ => num,
    }
}

fn parse_fdinfo_ns(raw: &str) -> u64 {
    raw.split_whitespace()
        .next()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0)
}

#[derive(Debug, Clone)]
struct NvidiaSmiRow {
    name: String,
    busy_percent: Option<f32>,
    vram_used_bytes: Option<u64>,
    vram_total_bytes: Option<u64>,
    temp_celsius: Option<f32>,
    power_watts: Option<f32>,
    cur_freq_mhz: Option<u32>,
    max_freq_mhz: Option<u32>,
}

fn query_nvidia_smi() -> Option<Vec<NvidiaSmiRow>> {
    let output = Command::new("nvidia-smi")
        .args([
            "--query-gpu=name,utilization.gpu,memory.used,memory.total,temperature.gpu,power.draw,clocks.gr,clocks.max.gr",
            "--format=csv,noheader,nounits",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return Some(Vec::new());
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Some(parse_nvidia_smi_csv(&stdout))
}

fn parse_nvidia_smi_csv(stdout: &str) -> Vec<NvidiaSmiRow> {
    let mut rows = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split(',').map(str::trim).collect();
        if cols.len() < 8 {
            continue;
        }
        rows.push(NvidiaSmiRow {
            name: cols[0].to_string(),
            busy_percent: cols[1].parse::<f32>().ok(),
            vram_used_bytes: cols[2]
                .parse::<u64>()
                .ok()
                .map(|m| m.saturating_mul(1024 * 1024)),
            vram_total_bytes: cols[3]
                .parse::<u64>()
                .ok()
                .map(|m| m.saturating_mul(1024 * 1024)),
            temp_celsius: cols[4].parse::<f32>().ok(),
            power_watts: cols[5].parse::<f32>().ok(),
            cur_freq_mhz: cols[6].parse::<u32>().ok(),
            max_freq_mhz: cols[7].parse::<u32>().ok(),
        });
    }
    rows
}

fn read_trimmed(path: &Path) -> Option<String> {
    fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_u64(path: &Path) -> Option<u64> {
    read_trimmed(path)?.parse::<u64>().ok()
}

fn read_u32(path: &Path) -> Option<u32> {
    read_trimmed(path)?.parse::<u32>().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lspci_gpu_name_and_drm_card_names() {
        assert!(is_drm_card_name("card0"));
        assert!(is_drm_card_name("card1"));
        assert!(!is_drm_card_name("card1-eDP-1"));
        assert!(!is_drm_card_name("renderD128"));

        let line = "00:02.0 VGA compatible controller: Intel Corporation TigerLake-LP GT2 [Iris Xe Graphics] (rev 01)";
        assert_eq!(
            parse_lspci_gpu_name(line).as_deref(),
            Some("Intel TigerLake-LP GT2 [Iris Xe Graphics]")
        );
    }

    #[test]
    fn parses_drm_fdinfo_memory_and_render_ns() {
        let sample = "\
pos:\t0
flags:\t02100002
drm-driver:\ti915
drm-client-id:\t42
drm-engine-render:\t123456789 ns
drm-resident-system:\t16384 KiB
drm-total-system:\t32768 KiB
";
        let parsed = parse_drm_fdinfo(sample);
        assert!(parsed.is_some());
        if let Some(p) = parsed {
            assert_eq!(p.client_id.as_deref(), Some("42"));
            assert_eq!(p.memory_bytes, 16_384 * 1024);
            assert_eq!(p.render_ns, 123_456_789);
        }
    }

    #[test]
    fn parses_nvidia_smi_csv_rows() {
        let sample = "NVIDIA GeForce RTX 4070, 34, 2048, 12288, 56, 48.5, 1920, 2475\n";
        let rows = parse_nvidia_smi_csv(sample);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].name, "NVIDIA GeForce RTX 4070");
        assert_eq!(rows[0].busy_percent, Some(34.0));
        assert_eq!(rows[0].vram_used_bytes, Some(2048 * 1024 * 1024));
        assert_eq!(rows[0].cur_freq_mhz, Some(1920));
    }

    #[test]
    fn discovers_local_gpu_without_panicking() {
        let snaps = collect_gpu_snapshots();
        // On Linux workstations with DRM, at least one card should be discovered cleanly.
        for snap in &snaps {
            assert!(!snap.card_id.is_empty());
            assert!(!snap.name.is_empty());
        }
    }
}
