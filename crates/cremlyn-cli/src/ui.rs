//! Butter (`#FFEFB3`) & Deep Forest Green (`#013E37`) terminal UI for Cremlyn.

use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use cremlyn_core::{
    AiReply, BloatCleanReport, BloatScan, ContainerInfo, GitSyncItemKind, GitSyncReport,
    HistoryReport, ListeningPort, MemoryStats, ProcessInfo, PullReport, RedactionResult,
    RefreshPlan, RefreshReport, RemoteTarget, SnapshotRecord, SyncDiffReport, SyncItemKind,
    SystemStatus, TimerInstallPlan, TimerStatus, UploadReport, WorkspaceScan,
};

const PANEL_WIDTH: usize = 78;
const INNER_WIDTH: usize = PANEL_WIDTH - 4; // "│ " + content + " │"
const LEFT_COL_INNER: usize = 35;
const RIGHT_COL_INNER: usize = INNER_WIDTH - LEFT_COL_INNER - 3; // " │ " separator
const BAR_WIDTH: usize = 20;

const BYTES_PER_MIB: f64 = 1024.0 * 1024.0;
const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;

/// TrueColor ANSI palette anchored on Butter (`#FFEFB3`) and Deep Forest Green (`#013E37`).
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    enabled: bool,
}

impl Palette {
    /// Detect whether color output should be enabled for `stdout`.
    pub fn detect() -> Self {
        let no_color = env::var_os("NO_COLOR").is_some();
        Self {
            enabled: !no_color && io::stdout().is_terminal(),
        }
    }

    #[cfg(test)]
    fn plain() -> Self {
        Self { enabled: false }
    }

    fn paint(self, seq: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{seq}m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    /// Butter (`#FFEFB3`) bold foreground.
    fn butter_bold(self, text: &str) -> String {
        self.paint("1;38;2;255;239;179", text)
    }

    /// Butter (`#FFEFB3`) regular foreground.
    fn butter(self, text: &str) -> String {
        self.paint("38;2;255;239;179", text)
    }

    /// Inverted brand pill: Deep Forest (`#013E37`) bold ink on Butter (`#FFEFB3`) background.
    fn brand_pill(self, text: &str) -> String {
        self.paint("1;38;2;1;62;55;48;2;255;239;179", text)
    }

    /// Header bar text on Deep Forest (`#013E37`) background.
    fn on_forest(self, fg_seq: &str, text: &str) -> String {
        if self.enabled {
            format!("\x1b[{fg_seq};48;2;1;62;55m{text}\x1b[0m")
        } else {
            text.to_string()
        }
    }

    /// Luminous pine border derived from `#013E37`.
    fn border(self, text: &str) -> String {
        self.paint("38;2;34;122;108", text)
    }

    /// Soft sage for labels, rails, and secondary details.
    fn sage(self, text: &str) -> String {
        self.paint("38;2;134;176;166", text)
    }

    /// Emerald mint for healthy states and low-utilization bars.
    fn mint(self, text: &str) -> String {
        self.paint("38;2;92;201;154", text)
    }

    /// Warm butter-amber for medium thresholds and warnings.
    fn amber(self, text: &str) -> String {
        self.paint("38;2;242;193;102", text)
    }

    /// Warm terracotta coral for high/critical thresholds.
    fn coral(self, text: &str) -> String {
        self.paint("38;2;232;116;97", text)
    }

    fn level_color(self, percent: f64, text: &str) -> String {
        if percent >= 85.0 {
            self.coral(text)
        } else if percent >= 65.0 {
            self.amber(text)
        } else {
            self.butter(text)
        }
    }

    fn temp_color(self, temp_c: f32, text: &str) -> String {
        if temp_c >= 80.0 {
            self.coral(text)
        } else if temp_c >= 65.0 {
            self.amber(text)
        } else {
            self.mint(text)
        }
    }

    fn battery_color(self, percent: u8, text: &str) -> String {
        if percent <= 20 {
            self.coral(text)
        } else if percent <= 40 {
            self.amber(text)
        } else {
            self.mint(text)
        }
    }
}

/// Render the Butter & Forest Green `cremlyn` observatory dashboard to `out`.
pub fn render_status(
    out: &mut impl Write,
    status: &SystemStatus,
    palette: Palette,
    watch_secs: Option<u64>,
) -> io::Result<()> {
    write_frame_top(out, palette)?;

    let health_badge = if status.failed_user_units.is_empty() {
        palette.on_forest("1;38;2;92;201;154", " ● HEALTHY ")
    } else {
        palette.on_forest(
            "1;38;2;242;193;102",
            &format!(" ▲ {} FAILED ", status.failed_user_units.len()),
        )
    };
    write_hero_banner(out, "SYSTEM OBSERVATORY", &health_badge, palette)?;

    // Two-column identity & environment strip
    write_split_top(out, palette)?;

    let os_clean = clean_os_name(&status.os_version);
    let net_text = status
        .network
        .as_ref()
        .map(|n| format!("{} · {}", truncate(&n.interface, 12), n.ipv4))
        .unwrap_or_else(|| String::from("offline / local"));
    let load_text = format!(
        "{:.2} {:.2} {:.2}",
        status.load_average.one, status.load_average.five, status.load_average.fifteen
    );

    write_split_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("HOST"),
            palette.butter_bold(&truncate(&status.hostname, LEFT_COL_INNER - 6))
        ),
        &format!(
            "{}  {}",
            palette.sage("KERNEL"),
            palette.butter(&truncate(&status.kernel_version, RIGHT_COL_INNER - 8))
        ),
        palette,
    )?;
    write_split_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("OS  "),
            palette.butter(&truncate(&os_clean, LEFT_COL_INNER - 6))
        ),
        &format!(
            "{}  {}",
            palette.sage("UPTIME"),
            palette.butter(&truncate(
                &format_uptime(status.uptime_secs),
                RIGHT_COL_INNER - 8
            ))
        ),
        palette,
    )?;
    write_split_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("NET "),
            palette.mint(&truncate(&net_text, LEFT_COL_INNER - 6))
        ),
        &format!(
            "{}  {}",
            palette.sage("LOAD  "),
            palette.butter(&truncate(&load_text, RIGHT_COL_INNER - 8))
        ),
        palette,
    )?;

    write_split_merge_section(out, "SYSTEM VITALS", palette)?;

    // CPU + temperature
    let cpu_pct = f64::from(status.cpu_usage_percent).clamp(0.0, 100.0);
    let temp_part = status
        .cpu_temp_celsius
        .map(|t| format!(" · {}", palette.temp_color(t, &format!("{t:.0}°C"))))
        .unwrap_or_default();
    let cpu_line = format!(
        "{}  {}  {}  {}{}",
        palette.butter_bold("CPU "),
        smooth_bar(cpu_pct, palette),
        palette.level_color(cpu_pct, &format!("{cpu_pct:>5.1}%")),
        palette.sage(&format!("{} cores", status.cpu_count)),
        temp_part,
    );
    write_row(out, &cpu_line, palette)?;

    // RAM + cache/available breakdown
    let ram_pct = ratio_percent(status.memory.used_bytes, status.memory.total_bytes);
    let ram_line = format!(
        "{}  {}  {}  {} {}",
        palette.butter_bold("RAM "),
        smooth_bar(ram_pct, palette),
        palette.level_color(ram_pct, &format!("{ram_pct:>5.1}%")),
        palette.butter(&format!(
            "{}/{}",
            format_bytes_compact(status.memory.used_bytes),
            format_bytes(status.memory.total_bytes)
        )),
        palette.sage(&format!(
            "(cache {} · free {})",
            format_bytes_compact(status.memory.cached_bytes),
            format_bytes_compact(status.memory.available_bytes),
        )),
    );
    write_row(out, &ram_line, palette)?;

    // Swap
    if status.memory.swap_total_bytes > 0 {
        let swap_pct = ratio_percent(
            status.memory.swap_used_bytes,
            status.memory.swap_total_bytes,
        );
        let swap_line = format!(
            "{}  {}  {}  {}",
            palette.butter_bold("SWAP"),
            smooth_bar(swap_pct, palette),
            palette.level_color(swap_pct, &format!("{swap_pct:>5.1}%")),
            palette.sage(&format!(
                "{} / {}",
                format_bytes(status.memory.swap_used_bytes),
                format_bytes(status.memory.swap_total_bytes)
            )),
        );
        write_row(out, &swap_line, palette)?;
    }

    // Battery
    if let Some(ref bat) = status.battery {
        let bat_pct = f64::from(bat.percent);
        let power_str = bat
            .power_watts
            .map(|w| format!(" · {w:.1}W"))
            .unwrap_or_default();
        let bat_line = format!(
            "{}  {}  {}  {}{}",
            palette.butter_bold("BAT "),
            battery_bar(bat.percent, palette),
            palette.battery_color(bat.percent, &format!("{bat_pct:>5.0}%")),
            palette.butter(&bat.status),
            palette.sage(&power_str),
        );
        write_row(out, &bat_line, palette)?;
    }

    // Disks
    for disk in &status.disks {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        let disk_pct = ratio_percent(used, disk.total_bytes);
        let label = format!("{:<4}", truncate(&disk.mount_point, 4));
        let disk_line = format!(
            "{}  {}  {}  {} {}",
            palette.butter_bold(&label),
            smooth_bar(disk_pct, palette),
            palette.level_color(disk_pct, &format!("{disk_pct:>5.1}%")),
            palette.butter(&format!(
                "{}/{}",
                format_bytes_compact(used),
                format_bytes(disk.total_bytes)
            )),
            palette.sage(&format!(
                "({} free)",
                format_bytes_compact(disk.available_bytes)
            )),
        );
        write_row(out, &disk_line, palette)?;
    }

    // Dev Environment Bridge section
    write_section(out, "DEV ENVIRONMENT", palette)?;

    let ports_summary = format_ports_summary(&status.listening_ports, INNER_WIDTH - 12, palette);
    write_row(
        out,
        &format!("{}  {}", palette.sage("PORTS     "), ports_summary),
        palette,
    )?;

    let containers_summary =
        format_containers_summary(&status.containers, INNER_WIDTH - 12, palette);
    write_row(
        out,
        &format!("{}  {}", palette.sage("CONTAINERS"), containers_summary),
        palette,
    )?;

    let systemd_summary = if status.failed_user_units.is_empty() {
        format!(
            "{} {}",
            palette.mint("✓"),
            palette.sage("All user units healthy")
        )
    } else {
        format!(
            "{} {}",
            palette.amber("▲"),
            palette.amber(&truncate(
                &format!(
                    "{} failed: {}",
                    status.failed_user_units.len(),
                    status.failed_user_units.join(", ")
                ),
                INNER_WIDTH - 14
            ))
        )
    };
    write_row(
        out,
        &format!("{}  {}", palette.sage("SYSTEMD   "), systemd_summary),
        palette,
    )?;

    // Top Processes (RAM) with proportional mini share bars
    if !status.top_memory_processes.is_empty() {
        write_section(out, "TOP PROCESSES · RAM", palette)?;
        write_process_table(
            out,
            &status.top_memory_processes,
            status.memory.total_bytes,
            palette,
        )?;
    }

    let footer = match watch_secs {
        Some(secs) => format!("LIVE {secs}s · Ctrl+C to exit"),
        None => String::from("cremlyn --watch · cremlyn refresh · cremlyn refresh --ram"),
    };
    write_footer_border(out, &footer, palette)?;

    Ok(())
}

/// Render the read-only preview card before executing `cremlyn refresh`.
pub fn render_refresh_plan(
    out: &mut impl Write,
    plan: &RefreshPlan,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = if plan.requires_elevation {
        palette.on_forest("1;38;2;242;193;102", " ▲ SUDO REQUIRED ")
    } else {
        palette.on_forest("1;38;2;92;201;154", " ● SAFE PREVIEW ")
    };
    write_hero_banner(out, "WORKSTATION REFRESH", &badge, palette)?;
    write_section_divider(out, palette)?;

    write_memory_summary(out, &plan.memory_before, palette)?;

    if !plan.top_memory_processes.is_empty() {
        write_section(out, "HEAVIEST PROCESSES · RAM", palette)?;
        write_process_table(
            out,
            &plan.top_memory_processes,
            plan.memory_before.total_bytes,
            palette,
        )?;
    }

    write_section(out, "USER SYSTEMD HEALTH", palette)?;
    if plan.failed_user_units.is_empty() {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.mint("✓"),
                palette.sage("No failed systemd user units")
            ),
            palette,
        )?;
    } else {
        let summary = format!(
            "{} {}",
            palette.amber("▲"),
            palette.amber(&truncate(
                &format!(
                    "{} failed user unit(s): {}",
                    plan.failed_user_units.len(),
                    plan.failed_user_units.join(", ")
                ),
                INNER_WIDTH - 3,
            )),
        );
        write_row(out, &summary, palette)?;
    }

    write_section(out, "PLANNED ACTIONS", palette)?;
    for (idx, action) in plan.actions.iter().enumerate() {
        let tag = if action.requires_elevation {
            format!(" {}", palette.amber("[sudo]"))
        } else {
            String::new()
        };
        let max_text = INNER_WIDTH.saturating_sub(if action.requires_elevation { 11 } else { 4 });
        let line = format!(
            "{} {}{}",
            palette.butter_bold(&format!("{}.", idx + 1)),
            palette.butter(&truncate(&action.summary, max_text)),
            tag,
        );
        write_row(out, &line, palette)?;
    }

    if plan.options.clean_thumbnails && plan.thumbnail_file_count > 0 {
        let detail = palette.sage(&format!(
            "   Thumbnail cache: {} across {} files",
            format_bytes(plan.thumbnail_cache_bytes),
            plan.thumbnail_file_count,
        ));
        write_row(out, &detail, palette)?;
    }

    write_footer_border(out, "review actions before confirming", palette)?;
    Ok(())
}

/// Render the Before → After summary card after `cremlyn refresh` executes.
pub fn render_refresh_report(
    out: &mut impl Write,
    report: &RefreshReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest("1;38;2;92;201;154", " ✓ COMPLETE ");
    write_hero_banner(out, "REFRESH REPORT", &badge, palette)?;
    write_section_divider(out, palette)?;

    let header = palette.sage(&format!(
        "{:<14} {:>12}    {:>12}    {:>12}",
        "METRIC", "BEFORE", "AFTER", "DELTA"
    ));
    write_row(out, &header, palette)?;

    write_delta_row(
        out,
        "RAM Active",
        report.memory_before.used_bytes,
        report.memory_after.used_bytes,
        false,
        palette,
    )?;
    write_delta_row(
        out,
        "RAM Cached",
        report.memory_before.cached_bytes,
        report.memory_after.cached_bytes,
        false,
        palette,
    )?;
    write_delta_row(
        out,
        "RAM Available",
        report.memory_before.available_bytes,
        report.memory_after.available_bytes,
        true,
        palette,
    )?;
    write_delta_row(
        out,
        "Swap Used",
        report.memory_before.swap_used_bytes,
        report.memory_after.swap_used_bytes,
        false,
        palette,
    )?;

    write_section(out, "ACTIONS SUMMARY", palette)?;
    write_row(
        out,
        &format!(
            "{} {} {} freed ({} files removed)",
            palette.mint("✓"),
            palette.sage("Thumbnails:  "),
            palette.butter(&format_bytes(report.thumbnails_freed_bytes)),
            report.thumbnails_removed_files,
        ),
        palette,
    )?;

    let systemd_line = if report.systemd_user_reloaded {
        format!(
            "{} {} {}",
            palette.mint("✓"),
            palette.sage("Systemd user:"),
            palette.butter("daemon reloaded"),
        )
    } else {
        format!(
            "{} {} {}",
            palette.sage("·"),
            palette.sage("Systemd user:"),
            palette.sage("skipped"),
        )
    };
    write_row(out, &systemd_line, palette)?;

    let ram_line = if report.ram_caches_dropped {
        format!(
            "{} {} {}",
            palette.mint("✓"),
            palette.sage("Kernel cache:"),
            palette.butter("synced & dropped (drop_caches=3)"),
        )
    } else {
        format!(
            "{} {} {}",
            palette.sage("·"),
            palette.sage("Kernel cache:"),
            palette.sage("untouched (pass --ram to flush)"),
        )
    };
    write_row(out, &ram_line, palette)?;

    for warning in &report.warnings {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.amber("▲"),
                palette.amber(&truncate(warning, INNER_WIDTH - 3)),
            ),
            palette,
        )?;
    }

    write_footer_border(out, "cremlyn · workstation observatory", palette)?;
    Ok(())
}

/// Render the ranked Butter & Forest Green `cremlyn bloat` scan card.
pub fn render_bloat_scan(
    out: &mut impl Write,
    scan: &BloatScan,
    clean_preview: bool,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge_text = if scan.entries.is_empty() {
        String::from(" ✓ CLEAN ")
    } else {
        format!(" {} RECLAIMABLE ", format_bytes(scan.total_bytes))
    };
    let badge_fg = if scan.entries.is_empty() {
        "1;38;2;92;201;154"
    } else {
        "1;38;2;242;193;102"
    };
    let subtitle = if clean_preview {
        "DEV DISK CLEANER (PREVIEW)"
    } else {
        "DEV DISK SCANNER"
    };
    write_hero_banner(
        out,
        subtitle,
        &palette.on_forest(badge_fg, &badge_text),
        palette,
    )?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("ROOT"),
            palette.butter(&truncate(&scan.root.display().to_string(), INNER_WIDTH - 6)),
        ),
        palette,
    )?;

    if scan.entries.is_empty() {
        write_section(out, "RESULTS", palette)?;
        write_row(
            out,
            &format!(
                "{} {}",
                palette.mint("✓"),
                palette.sage(&format!(
                    "No regenerable dev artifacts >= {} found",
                    format_bytes(scan.min_bytes)
                )),
            ),
            palette,
        )?;
        write_footer_border(out, "cremlyn bloat [PATH] --min-mb 0", palette)?;
        return Ok(());
    }

    write_section(
        out,
        &format!("ARTIFACTS ({} DIRS)", scan.entries.len()),
        palette,
    )?;
    let header = palette.sage(&format!(
        "{:>3}  {:<22}  {:<13}  {:<10}  {:>10}",
        "#", "PROJECT", "KIND", "SHARE", "SIZE"
    ));
    write_row(out, &header, palette)?;

    let max_size = scan.entries[0].size_bytes.max(1);
    for (idx, entry) in scan.entries.iter().enumerate() {
        let share_pct = ratio_percent(entry.size_bytes, max_size) * 0.4;
        let row = format!(
            "{}  {}  {}  {}  {}",
            palette.sage(&format!("{:>3}", idx + 1)),
            palette.butter(&format!("{:<22}", truncate(&entry.project, 22))),
            palette.mint(&format!("{:<13}", truncate(entry.kind.label(), 13))),
            mini_share_bar(share_pct, palette),
            palette.butter_bold(&format!("{:>10}", format_bytes(entry.size_bytes))),
        );
        write_row(out, &row, palette)?;
    }

    write_section(out, "TOTAL RECLAIMABLE", palette)?;
    write_row(
        out,
        &format!(
            "{}  {} across {} artifact directories",
            palette.butter_bold(&format_bytes(scan.total_bytes)),
            palette.sage("can be safely regenerated"),
            scan.entries.len(),
        ),
        palette,
    )?;

    let footer = if clean_preview {
        "review directories above before confirming deletion"
    } else {
        "run `cremlyn bloat --clean` to preview & remove"
    };
    write_footer_border(out, footer, palette)?;
    Ok(())
}

/// Render the completion card after `cremlyn bloat --clean` removes artifact directories.
pub fn render_bloat_clean_report(
    out: &mut impl Write,
    report: &BloatCleanReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;92;201;154",
        &format!(" ✓ {} FREED ", format_bytes(report.freed_bytes)),
    );
    write_hero_banner(out, "DEV BLOAT CLEANED", &badge, palette)?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{} Removed {} directories ({} reclaimed)",
            palette.mint("✓"),
            palette.butter_bold(&report.removed_dirs.to_string()),
            palette.butter_bold(&format_bytes(report.freed_bytes)),
        ),
        palette,
    )?;

    for err in &report.errors {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.amber("▲"),
                palette.amber(&truncate(err, INNER_WIDTH - 3)),
            ),
            palette,
        )?;
    }

    write_footer_border(out, "cremlyn · dev disk cleaner", palette)?;
    Ok(())
}

/// Render the personal development workspace summary card for `cremlyn env`.
pub fn render_workspace_scan(
    out: &mut impl Write,
    scan: &WorkspaceScan,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let dirty_count = scan
        .projects
        .iter()
        .filter(|p| p.git_dirty_count > 0)
        .count();
    let badge_text = if dirty_count > 0 {
        format!(" {} PROJECTS · {} DIRTY ", scan.projects.len(), dirty_count)
    } else {
        format!(" {} PROJECTS ", scan.projects.len())
    };
    let badge_fg = if dirty_count > 0 {
        "1;38;2;242;193;102"
    } else {
        "1;38;2;92;201;154"
    };
    write_hero_banner(
        out,
        "DEV WORKSPACE",
        &palette.on_forest(badge_fg, &badge_text),
        palette,
    )?;
    write_section_divider(out, palette)?;

    let root_summary = if scan.roots.len() > 1 {
        format!(
            "{} (+{} more folders)",
            scan.root.display(),
            scan.roots.len() - 1
        )
    } else {
        scan.root.display().to_string()
    };
    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("ROOT"),
            palette.butter(&truncate(&root_summary, INNER_WIDTH - 6)),
        ),
        palette,
    )?;

    if scan.projects.is_empty() {
        write_section(out, "PROJECTS", palette)?;
        write_row(
            out,
            &palette.sage("No project directories found in this workspace"),
            palette,
        )?;
        write_footer_border(out, "cremlyn env [PATH] · press `2` in TUI", palette)?;
        return Ok(());
    }

    write_section(out, &format!("PROJECTS ({})", scan.projects.len()), palette)?;
    let header = palette.sage(&format!(
        "{:<20}  {:<12}  {:<14}  {:<8}  {:<12}",
        "PROJECT", "STACK", "GIT", "PORTS", "ARTIFACTS"
    ));
    write_row(out, &header, palette)?;

    for project in &scan.projects {
        let stack = if project.stacks.is_empty() {
            String::from("—")
        } else {
            truncate(&project.stacks.join("/"), 12)
        };
        let git = match &project.git_branch {
            Some(branch) if project.git_dirty_count > 0 => palette.amber(&format!(
                "{:<14}",
                format!("{} *{}", truncate(branch, 10), project.git_dirty_count)
            )),
            Some(branch) => palette.mint(&format!("{:<14}", format!("{} ✓", truncate(branch, 12)))),
            None => palette.sage(&format!("{:<14}", "—")),
        };
        let ports = if project.active_ports.is_empty() {
            palette.sage(&format!("{:<8}", "—"))
        } else {
            let text = project
                .active_ports
                .iter()
                .take(2)
                .map(|p| format!(":{p}"))
                .collect::<Vec<_>>()
                .join(",");
            palette.butter_bold(&format!("{:<8}", truncate(&text, 8)))
        };
        let artifacts = if project.artifact_dirs.is_empty() {
            String::from("clean")
        } else {
            truncate(&project.artifact_dirs.join(","), 12)
        };
        let row = format!(
            "{}  {}  {}  {}  {}",
            palette.butter_bold(&format!("{:<20}", truncate(&project.name, 20))),
            palette.mint(&format!("{:<12}", stack)),
            git,
            ports,
            palette.sage(&format!("{:<12}", artifacts)),
        );
        write_row(out, &row, palette)?;
    }

    write_footer_border(
        out,
        "open `cremlyn` and press `2` or `e` for live Projects tab",
        palette,
    )?;
    Ok(())
}

/// Render all discovered VS Code SFTP, FileZilla, and Cremlyn remotes for `cremlyn sync sites`.
pub fn render_remote_sites(
    out: &mut impl Write,
    targets: &[RemoteTarget],
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest("1;38;2;92;201;154", &format!(" {} SITES ", targets.len()));
    write_hero_banner(out, "REMOTE SERVERS", &badge, palette)?;
    write_section_divider(out, palette)?;

    if targets.is_empty() {
        write_row(
            out,
            &palette.sage("No .vscode/sftp.json, FileZilla, or linked Cremlyn remotes found"),
            palette,
        )?;
        write_footer_border(
            out,
            "open `cremlyn`, press `2` -> `s` on a project to link a server",
            palette,
        )?;
        return Ok(());
    }

    let header = palette.sage(&format!(
        "{:<5}  {:<18}  {:<28}  {:<13}",
        "PROTO", "NAME", "TARGET", "SOURCE"
    ));
    write_row(out, &header, palette)?;

    for t in targets {
        let target_str = format!("{}@{}{}", t.username, t.host, t.remote_path);
        let row = format!(
            "{}  {}  {}  {}",
            palette.mint(&format!("{:<5}", t.protocol.label())),
            palette.butter_bold(&format!("{:<18}", truncate(&t.name, 18))),
            palette.butter(&format!("{:<28}", truncate(&target_str, 28))),
            palette.sage(&format!("{:<13}", truncate(t.source.label(), 13))),
        );
        write_row(out, &row, palette)?;
    }

    write_footer_border(
        out,
        "run `cremlyn sync [PATH]` to check unuploaded files",
        palette,
    )?;
    Ok(())
}

/// Render the SFTP/FTP server diff report for `cremlyn sync`.
pub fn render_sync_diff(
    out: &mut impl Write,
    report: &SyncDiffReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let pull_count = report.pending_pull_count();
    let push_count = report.pending_upload_count();
    let (badge_text, badge_fg) = if report.remote_newer_count > 0 {
        (
            format!(" ↓ {} POSSIBLE · REVIEW FIRST ", pull_count),
            "1;38;2;232;116;97",
        )
    } else if push_count > 0 {
        (
            format!(" ↑ {} UNUPLOADED ", push_count),
            "1;38;2;242;193;102",
        )
    } else if pull_count > 0 {
        (
            format!(" ↓ {} SERVER-ONLY ", pull_count),
            "1;38;2;92;201;154",
        )
    } else {
        (String::from(" ✓ IN SYNC "), "1;38;2;92;201;154")
    };
    write_hero_banner(
        out,
        "REMOTE SYNC DIFF",
        &palette.on_forest(badge_fg, &badge_text),
        palette,
    )?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{}  {}://{}{} ({} srv files)",
            palette.sage("REMOTE"),
            report.protocol.label(),
            report.host,
            truncate(&report.remote_path, INNER_WIDTH - 36),
            report.remote_file_count,
        ),
        palette,
    )?;
    write_row(
        out,
        &format!(
            "{}  {}  {}  {}  {}  {}",
            palette.sage("COUNTS"),
            palette.coral(&format!("↓{} srv-mod", report.remote_newer_count)),
            palette.mint(&format!("↓{} srv-new", report.remote_new_count)),
            palette.butter(&format!("↑{} loc-new", report.local_new_count)),
            palette.amber(&format!("↑{} loc-mod", report.local_newer_count)),
            palette.sage(&format!("({} same)", report.unchanged_count)),
        ),
        palette,
    )?;

    if report.remote_newer_count > 0 || report.local_newer_count > 0 {
        write_row(
            out,
            "MOD may be timestamp-only; compare before syncing.",
            palette,
        )?;
    }

    if report.items.is_empty() {
        write_section(out, "STATUS", palette)?;
        write_row(
            out,
            &format!(
                "{} {}",
                palette.mint("✓"),
                palette.mint("Local project and remote server are in sync"),
            ),
            palette,
        )?;
        write_footer_border(out, "cremlyn sync · SFTP/FTP observatory", palette)?;
        return Ok(());
    }

    write_section(out, &format!("CHANGES ({})", report.items.len()), palette)?;
    for item in report.items.iter().take(25) {
        let (tag, path_styled) = match item.kind {
            SyncItemKind::RemoteNewer => (
                palette.coral("↓ SRV MOD"),
                palette.coral(&truncate(&item.relative_path, 45)),
            ),
            SyncItemKind::RemoteNew => (
                palette.mint("↓ SRV NEW"),
                palette.butter(&truncate(&item.relative_path, 45)),
            ),
            SyncItemKind::LocalNew => (
                palette.butter("↑ LOC NEW"),
                palette.butter(&truncate(&item.relative_path, 45)),
            ),
            SyncItemKind::LocalNewer => (
                palette.amber("↑ LOC MOD"),
                palette.butter(&truncate(&item.relative_path, 45)),
            ),
        };
        let size = item
            .local_size
            .or(item.remote_size)
            .map(format_bytes)
            .unwrap_or_else(|| String::from("—"));
        write_row(
            out,
            &format!("{tag}  {path_styled:<45}  {size:>10}"),
            palette,
        )?;
    }
    if report.items.len() > 25 {
        write_row(
            out,
            &palette.sage(&format!("... and {} more files", report.items.len() - 25)),
            palette,
        )?;
    }

    let footer = if pull_count > 0 {
        format!(
            "run `cremlyn sync --pull` first ({} files, {}) so colleague edits stay safe",
            pull_count,
            format_bytes(report.pull_bytes)
        )
    } else if push_count > 0 {
        format!(
            "run `cremlyn sync --upload` to upload {} ({} files)",
            format_bytes(report.upload_bytes),
            push_count
        )
    } else {
        String::from("cremlyn sync · SFTP/FTP observatory")
    };
    write_footer_border(out, &footer, palette)?;
    Ok(())
}

/// Render the Git repository sync diff report for `cremlyn sync git`.
pub fn render_git_sync_diff(
    out: &mut impl Write,
    report: &GitSyncReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let (badge_text, badge_fg) = if report.conflict_count > 0 {
        (
            format!(" ! {} CONFLICT · PULL FIRST ", report.conflict_count),
            "1;38;2;232;116;97",
        )
    } else if report.behind_commits > 0 {
        (
            format!(" ↓ {} BEHIND · PULL FIRST ", report.behind_commits),
            "1;38;2;232;116;97",
        )
    } else if report.local_dirty_count() > 0 || report.ahead_commits > 0 {
        (
            format!(
                " ↑ {} LOCAL · {} AHEAD ",
                report.local_dirty_count(),
                report.ahead_commits
            ),
            "1;38;2;242;193;102",
        )
    } else {
        (String::from(" ✓ IN SYNC "), "1;38;2;92;201;154")
    };
    write_hero_banner(
        out,
        "GIT SYNC DIFF",
        &palette.on_forest(badge_fg, &badge_text),
        palette,
    )?;
    write_section_divider(out, palette)?;

    let track = report.upstream.as_deref().unwrap_or("no upstream");
    write_row(
        out,
        &format!(
            "{}  {} -> {}  (↑{} ↓{})",
            palette.sage("BRANCH"),
            palette.butter(&report.branch),
            palette.mint(track),
            report.ahead_commits,
            report.behind_commits,
        ),
        palette,
    )?;
    if let Some(ref warn) = report.fetch_warning {
        write_row(
            out,
            &format!(
                "{}  {}",
                palette.amber("WARN  "),
                palette.amber(&truncate(warn, INNER_WIDTH - 10)),
            ),
            palette,
        )?;
    }
    write_row(
        out,
        &format!(
            "{}  {}  {}  {}  {}  {}",
            palette.sage("COUNTS"),
            palette.coral(&format!("!{} conf", report.conflict_count)),
            palette.coral(&format!("↓{} rem-mod", report.remote_modified_count)),
            palette.mint(&format!("↓{} rem-new", report.remote_new_count)),
            palette.butter(&format!("↑{} loc-new", report.local_new_count)),
            palette.amber(&format!("↑{} loc-mod", report.local_modified_count)),
        ),
        palette,
    )?;

    if report.items.is_empty() {
        write_section(out, "STATUS", palette)?;
        write_row(
            out,
            &format!(
                "{} {}",
                palette.mint("✓"),
                palette.mint("Working tree is clean and in sync with upstream"),
            ),
            palette,
        )?;
        write_footer_border(out, "cremlyn sync git · Git sync observatory", palette)?;
        return Ok(());
    }

    write_section(out, &format!("CHANGES ({})", report.items.len()), palette)?;
    for item in report.items.iter().take(25) {
        let (tag, path_styled) = match item.kind {
            GitSyncItemKind::Conflict => (
                palette.coral("! CONFLICT"),
                palette.coral(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::RemoteModified => (
                palette.coral("↓ REM MOD "),
                palette.coral(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::RemoteNew => (
                palette.mint("↓ REM NEW "),
                palette.butter(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::RemoteDeleted => (
                palette.coral("↓ REM DEL "),
                palette.coral(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::LocalNew => (
                palette.butter("↑ LOC NEW "),
                palette.butter(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::LocalModified => (
                palette.amber("↑ LOC MOD "),
                palette.butter(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::LocalDeleted => (
                palette.amber("↑ LOC DEL "),
                palette.butter(&truncate(&item.relative_path, 40)),
            ),
            GitSyncItemKind::LocalCommitted => (
                palette.butter("↑ PUSH RDY"),
                palette.butter(&truncate(&item.relative_path, 40)),
            ),
        };
        let detail = palette.sage(&truncate(&item.detail, 18));
        write_row(out, &format!("{tag}  {path_styled:<40}  {detail}"), palette)?;
    }
    if report.items.len() > 25 {
        write_row(
            out,
            &palette.sage(&format!("... and {} more files", report.items.len() - 25)),
            palette,
        )?;
    }

    let footer = if report.needs_pull_first() {
        String::from("run `cremlyn sync git --pull` first to bring in upstream changes safely")
    } else if report.ahead_commits > 0 {
        format!(
            "run `cremlyn sync git --push` to push {} local commit(s)",
            report.ahead_commits
        )
    } else {
        String::from("cremlyn sync git · Git sync observatory")
    };
    write_footer_border(out, &footer, palette)?;
    Ok(())
}

/// Render completion card after `cremlyn sync --pull`.
pub fn render_pull_report(
    out: &mut impl Write,
    report: &PullReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;92;201;154",
        &format!(" ✓ {} PULLED ", report.pulled_files),
    );
    write_hero_banner(out, "REMOTE PULL COMPLETE", &badge, palette)?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{} Pulled {} file(s) ({}, {} local dirs created)",
            palette.mint("✓"),
            palette.butter_bold(&report.pulled_files.to_string()),
            palette.butter_bold(&format_bytes(report.pulled_bytes)),
            report.created_dirs,
        ),
        palette,
    )?;

    for err in &report.errors {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.amber("▲"),
                palette.amber(&truncate(err, INNER_WIDTH - 3)),
            ),
            palette,
        )?;
    }

    write_footer_border(out, "cremlyn sync --pull · remote -> local", palette)?;
    Ok(())
}

/// Render completion card after `cremlyn sync --upload`.
pub fn render_upload_report(
    out: &mut impl Write,
    report: &UploadReport,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;92;201;154",
        &format!(" ✓ {} UPLOADED ", report.uploaded_files),
    );
    write_hero_banner(out, "REMOTE UPLOAD COMPLETE", &badge, palette)?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{} Uploaded {} file(s) ({}, {} dirs created)",
            palette.mint("✓"),
            palette.butter_bold(&report.uploaded_files.to_string()),
            palette.butter_bold(&format_bytes(report.uploaded_bytes)),
            report.created_dirs,
        ),
        palette,
    )?;

    for err in &report.errors {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.amber("▲"),
                palette.amber(&truncate(err, INNER_WIDTH - 3)),
            ),
            palette,
        )?;
    }

    write_footer_border(out, "cremlyn sync · SFTP/FTP uploader", palette)?;
    Ok(())
}

/// Render confirmation card after `cremlyn snapshot` persists a row to SQLite.
pub fn render_snapshot_saved(
    out: &mut impl Write,
    record: &SnapshotRecord,
    pruned: usize,
    db_path: &Path,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest("1;38;2;92;201;154", &format!(" ✓ #{} SAVED ", record.id));
    write_hero_banner(out, "SNAPSHOT CAPTURED", &badge, palette)?;
    write_section_divider(out, palette)?;

    let temp_str = record
        .cpu_temp_celsius
        .map(|t| format!(" · {t:.0}°C"))
        .unwrap_or_default();
    let disk_str = match (record.root_disk_total_bytes, record.root_disk_avail_bytes) {
        (Some(_), Some(avail)) => format!(" · Disk {} free", format_bytes_compact(avail)),
        _ => String::new(),
    };
    write_row(
        out,
        &format!(
            "{}  CPU {:.1}%{} · RAM {}/{}{}",
            palette.sage("VITALS"),
            record.cpu_usage_percent,
            temp_str,
            format_bytes_compact(record.mem_used_bytes),
            format_bytes(record.mem_total_bytes),
            disk_str,
        ),
        palette,
    )?;

    if let Some(ref note) = record.note {
        write_row(
            out,
            &format!(
                "{}  {}",
                palette.sage("NOTE  "),
                palette.butter(&truncate(note, INNER_WIDTH - 8)),
            ),
            palette,
        )?;
    }

    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("DB    "),
            palette.sage(&truncate(&db_path.display().to_string(), INNER_WIDTH - 8)),
        ),
        palette,
    )?;

    if pruned > 0 {
        write_row(
            out,
            &format!(
                "{}  Pruned {pruned} expired snapshot(s) outside retention window",
                palette.mint("✓"),
            ),
            palette,
        )?;
    }

    write_footer_border(out, "run `cremlyn history` to view trends", palette)?;
    Ok(())
}

/// Render historical trend summary and recent snapshot rows for `cremlyn history`.
pub fn render_history_report(
    out: &mut impl Write,
    report: &HistoryReport,
    window_label: &str,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;255;239;179",
        &format!(
            " {} SAMPLES · {} ",
            report.summary.sample_count, window_label
        ),
    );
    write_hero_banner(out, "OBSERVATORY HISTORY", &badge, palette)?;
    write_section_divider(out, palette)?;

    if report.summary.sample_count == 0 {
        write_row(
            out,
            &format!(
                "{} {}",
                palette.sage("·"),
                palette.sage(&format!("No snapshots recorded in the last {window_label}")),
            ),
            palette,
        )?;
        write_row(
            out,
            &format!(
                "  Run {} or {} to start collecting history.",
                palette.butter("cremlyn snapshot"),
                palette.butter("cremlyn timer install"),
            ),
            palette,
        )?;
        write_footer_border(out, "cremlyn snapshot · cremlyn timer install", palette)?;
        return Ok(());
    }

    let s = &report.summary;
    write_row(
        out,
        &format!(
            "{}  avg {:>4.1}% · peak {:>4.1}%     {}  avg {} · peak {}",
            palette.sage("CPU "),
            s.avg_cpu_percent,
            s.peak_cpu_percent,
            palette.sage("RAM"),
            palette.butter(&format_bytes_compact(s.avg_mem_used_bytes)),
            palette.butter_bold(&format_bytes_compact(s.peak_mem_used_bytes)),
        ),
        palette,
    )?;

    let ram_delta = s
        .mem_delta_bytes
        .map(|d| style_signed_delta(i128::from(d), false, palette))
        .unwrap_or_else(|| palette.sage("n/a (need 2+)"));
    let disk_delta = s
        .root_disk_used_delta_bytes
        .map(|d| style_signed_delta(i128::from(d), false, palette))
        .unwrap_or_else(|| palette.sage("n/a"));
    write_row(
        out,
        &format!(
            "{}  RAM {}     {}  Disk / {}",
            palette.sage("TREND"),
            ram_delta,
            palette.sage("·"),
            disk_delta,
        ),
        palette,
    )?;

    write_section(
        out,
        &format!("RECENT SNAPSHOTS ({})", report.snapshots.len()),
        palette,
    )?;
    let header = palette.sage(&format!(
        "{:<8}  {:>5}  {:>7}  {:>7}  {:>9}  {:<22}",
        "AGE", "CPU", "RAM", "SWAP", "DISK FREE", "TOP PROC / NOTE"
    ));
    write_row(out, &header, palette)?;

    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);

    for snap in &report.snapshots {
        let age = format_relative_age(now, snap.captured_at);
        let disk_free = snap
            .root_disk_avail_bytes
            .map(format_bytes_compact)
            .unwrap_or_else(|| String::from("—"));
        let detail = snap
            .note
            .as_deref()
            .map(|n| format!("\"{n}\""))
            .or_else(|| snap.top_process_name.clone())
            .unwrap_or_else(|| String::from("—"));
        let row = format!(
            "{}  {}  {}  {}  {}  {}",
            palette.sage(&format!("{age:<8}")),
            palette.level_color(
                f64::from(snap.cpu_usage_percent),
                &format!("{:>4.1}%", snap.cpu_usage_percent),
            ),
            palette.butter(&format!("{:>7}", format_bytes_compact(snap.mem_used_bytes))),
            palette.sage(&format!(
                "{:>7}",
                format_bytes_compact(snap.swap_used_bytes)
            )),
            palette.mint(&format!("{disk_free:>9}")),
            palette.butter(&truncate(&detail, 22)),
        );
        write_row(out, &row, palette)?;
    }

    write_footer_border(
        out,
        "cremlyn history --since 7d · cremlyn snapshot --note …",
        palette,
    )?;
    Ok(())
}

/// Render preview card for `cremlyn timer install`.
pub fn render_timer_plan(
    out: &mut impl Write,
    plan: &TimerInstallPlan,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;255;239;179",
        &format!(
            " EVERY {}m · {}d KEEP ",
            plan.interval_mins, plan.retention_days
        ),
    );
    write_hero_banner(out, "SYSTEMD USER TIMER (PREVIEW)", &badge, palette)?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("BINARY "),
            palette.butter(&truncate(
                &plan.binary_path.display().to_string(),
                INNER_WIDTH - 9
            )),
        ),
        palette,
    )?;
    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("SERVICE"),
            palette.sage(&truncate(
                &plan.service_path.display().to_string(),
                INNER_WIDTH - 9
            )),
        ),
        palette,
    )?;
    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("TIMER  "),
            palette.sage(&truncate(
                &plan.timer_path.display().to_string(),
                INNER_WIDTH - 9
            )),
        ),
        palette,
    )?;

    write_section(out, "PLANNED ACTIONS", palette)?;
    write_row(
        out,
        &format!(
            "{} Write non-root systemd user service & timer units",
            palette.butter_bold("1."),
        ),
        palette,
    )?;
    write_row(
        out,
        &format!(
            "{} Validate units & run `systemctl --user enable --now`",
            palette.butter_bold("2."),
        ),
        palette,
    )?;

    write_footer_border(
        out,
        "no sudo required · remove anytime with `cremlyn timer remove`",
        palette,
    )?;
    Ok(())
}

/// Render status card for `cremlyn timer status|install|remove`.
pub fn render_timer_status(
    out: &mut impl Write,
    status: &TimerStatus,
    subtitle: &str,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let (badge_fg, badge_text) = if status.installed && status.active_state == "active" {
        ("1;38;2;92;201;154", " ● ACTIVE ")
    } else if status.installed {
        ("1;38;2;242;193;102", " ▲ INSTALLED ")
    } else {
        ("1;38;2;134;176;166", " · NOT INSTALLED ")
    };
    write_hero_banner(
        out,
        subtitle,
        &palette.on_forest(badge_fg, badge_text),
        palette,
    )?;
    write_section_divider(out, palette)?;

    write_row(
        out,
        &format!(
            "{}  {}     {}  {}     {}  {}",
            palette.sage("INSTALLED"),
            if status.installed {
                palette.mint("yes")
            } else {
                palette.sage("no")
            },
            palette.sage("ENABLED"),
            palette.butter(&status.enabled_state),
            palette.sage("ACTIVE"),
            if status.active_state == "active" {
                palette.mint(&status.active_state)
            } else {
                palette.sage(&status.active_state)
            },
        ),
        palette,
    )?;
    write_row(
        out,
        &format!(
            "{}  {}",
            palette.sage("TIMER    "),
            palette.sage(&truncate(
                &status.timer_path.display().to_string(),
                INNER_WIDTH - 11
            )),
        ),
        palette,
    )?;

    write_footer_border(out, "cremlyn timer install · status · remove", palette)?;
    Ok(())
}

/// Render the redacted diagnostic payload preview for `cremlyn ask --preview`.
pub fn render_ai_preview(
    out: &mut impl Write,
    bundle: &RedactionResult,
    palette: Palette,
) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;92;201;154",
        &format!(" {} REDACTIONS · OFFLINE ", bundle.redactions),
    );
    write_hero_banner(out, "AI DIAGNOSTIC PREVIEW", &badge, palette)?;
    write_section_divider(out, palette)?;

    for line in bundle.text.lines() {
        for wrapped in wrap_plain(line, INNER_WIDTH) {
            write_row(out, &palette.butter(&wrapped), palette)?;
        }
    }

    write_footer_border(
        out,
        "not sent · run `cremlyn ask \"...\"` or press `a` in TUI",
        palette,
    )?;
    Ok(())
}

/// Render a one-shot Gemini AI reply card for `cremlyn ask`.
pub fn render_ai_reply(out: &mut impl Write, reply: &AiReply, palette: Palette) -> io::Result<()> {
    write_frame_top(out, palette)?;
    let badge = palette.on_forest(
        "1;38;2;92;201;154",
        &format!(" {} · {} REDACTED ", reply.model, reply.redactions_applied),
    );
    write_hero_banner(out, "CREMLYN AI", &badge, palette)?;
    write_section_divider(out, palette)?;

    if !reply.tools_used.is_empty() {
        for tool in &reply.tools_used {
            let line = format!(
                "{} {}",
                palette.mint("◈"),
                palette.sage(&truncate(
                    &format!("{} · {}", tool.tool, tool.summary),
                    INNER_WIDTH - 3
                )),
            );
            write_row(out, &line, palette)?;
        }
        write_section_divider(out, palette)?;
    }

    for line in reply.text.lines() {
        if line.trim().is_empty() {
            write_row(out, "", palette)?;
        } else {
            for wrapped in wrap_plain(line, INNER_WIDTH) {
                write_row(out, &palette.butter(&wrapped), palette)?;
            }
        }
    }

    write_footer_border(
        out,
        "suggestions only — never auto-executed · press `a` in TUI",
        palette,
    )?;
    Ok(())
}

fn wrap_plain(text: &str, max_width: usize) -> Vec<String> {
    if max_width == 0 || text.chars().count() <= max_width {
        return vec![text.to_string()];
    }
    let mut rows = Vec::new();
    let mut current = String::new();
    for word in text.split_whitespace() {
        let word_len = word.chars().count();
        if current.is_empty() {
            if word_len <= max_width {
                current.push_str(word);
            } else {
                rows.push(truncate(word, max_width));
            }
        } else if current.chars().count() + 1 + word_len <= max_width {
            current.push(' ');
            current.push_str(word);
        } else {
            rows.push(std::mem::take(&mut current));
            if word_len <= max_width {
                current.push_str(word);
            } else {
                rows.push(truncate(word, max_width));
            }
        }
    }
    if !current.is_empty() {
        rows.push(current);
    }
    rows
}

fn style_signed_delta(delta: i128, higher_is_better: bool, palette: Palette) -> String {
    let text = format_signed_bytes(delta);
    if delta == 0 {
        palette.sage(&text)
    } else if (delta > 0) == higher_is_better {
        palette.mint(&text)
    } else {
        palette.amber(&text)
    }
}

fn format_relative_age(now_secs: i64, captured_at: i64) -> String {
    let diff = now_secs.saturating_sub(captured_at).max(0) as u64;
    if diff < 60 {
        format!("{diff}s ago")
    } else if diff < 3_600 {
        format!("{}m ago", diff / 60)
    } else if diff < 86_400 {
        format!("{}h ago", diff / 3_600)
    } else {
        format!("{}d ago", diff / 86_400)
    }
}

fn format_ports_summary(ports: &[ListeningPort], max_width: usize, palette: Palette) -> String {
    if ports.is_empty() {
        return palette.sage("None detected");
    }

    let mut plain_parts = Vec::new();
    let mut styled_parts = Vec::new();
    let mut current_len = 0usize;
    let total = ports.len();

    for (idx, p) in ports.iter().enumerate() {
        let proc_label = p.process.as_deref().unwrap_or("tcp");
        let plain = format!(":{} {}", p.port, truncate(proc_label, 12));
        let sep_len = if plain_parts.is_empty() { 0 } else { 3 };
        let remaining = total.saturating_sub(idx + 1);
        let overflow_reserve = if remaining > 0 { 9 } else { 0 };

        if current_len + sep_len + plain.chars().count() + overflow_reserve > max_width
            && !plain_parts.is_empty()
        {
            let rest = total - idx;
            styled_parts.push(palette.sage(&format!("+{rest} more")));
            break;
        }

        current_len += sep_len + plain.chars().count();
        plain_parts.push(plain);
        styled_parts.push(format!(
            "{} {}",
            palette.butter_bold(&format!(":{}", p.port)),
            palette.sage(&truncate(proc_label, 12)),
        ));
    }

    styled_parts.join(&palette.border(" · "))
}

fn format_containers_summary(
    containers: &[ContainerInfo],
    max_width: usize,
    palette: Palette,
) -> String {
    if containers.is_empty() {
        return palette.sage("0 running (podman / docker)");
    }

    let names: Vec<String> = containers
        .iter()
        .map(|c| {
            if c.is_toolbox {
                format!("{} [tb]", c.name)
            } else {
                c.name.clone()
            }
        })
        .collect();
    let prefix = format!("{} running · ", containers.len());
    let joined = names.join(", ");
    let clipped = truncate(&joined, max_width.saturating_sub(prefix.chars().count()));
    format!("{}{}", palette.mint(&prefix), palette.butter(&clipped))
}

fn write_memory_summary(
    out: &mut impl Write,
    mem: &MemoryStats,
    palette: Palette,
) -> io::Result<()> {
    let ram_pct = ratio_percent(mem.used_bytes, mem.total_bytes);
    write_row(
        out,
        &format!(
            "{}  {}  {}  {} / {}",
            palette.butter_bold("RAM "),
            smooth_bar(ram_pct, palette),
            palette.level_color(ram_pct, &format!("{ram_pct:>5.1}%")),
            palette.butter(&format_bytes(mem.used_bytes)),
            palette.sage(&format_bytes(mem.total_bytes)),
        ),
        palette,
    )?;
    write_row(
        out,
        &palette.sage(&format!(
            "      Cached {} · Available {} · Swap {} / {}",
            format_bytes(mem.cached_bytes),
            format_bytes(mem.available_bytes),
            format_bytes(mem.swap_used_bytes),
            format_bytes(mem.swap_total_bytes),
        )),
        palette,
    )
}

fn write_process_table(
    out: &mut impl Write,
    processes: &[ProcessInfo],
    total_ram_bytes: u64,
    palette: Palette,
) -> io::Result<()> {
    let header = palette.sage(&format!(
        "{:>7}  {:<22}  {:<10}  {:>10}  {:>7}",
        "PID", "PROCESS", "MEM SHARE", "RAM", "CPU"
    ));
    write_row(out, &header, palette)?;

    for proc_ in processes {
        let share_pct = ratio_percent(proc_.memory_bytes, total_ram_bytes);
        let row = format!(
            "{}  {}  {}  {}  {}",
            palette.sage(&format!("{:>7}", proc_.pid)),
            palette.butter(&format!("{:<22}", truncate(&proc_.name, 22))),
            mini_share_bar(share_pct, palette),
            palette.butter_bold(&format!("{:>10}", format_bytes(proc_.memory_bytes))),
            palette.sage(&format!("{:>6.1}%", proc_.cpu_usage_percent)),
        );
        write_row(out, &row, palette)?;
    }
    Ok(())
}

fn write_delta_row(
    out: &mut impl Write,
    label: &str,
    before: u64,
    after: u64,
    higher_is_better: bool,
    palette: Palette,
) -> io::Result<()> {
    let diff = after as i128 - before as i128;
    let delta_text = format_signed_bytes(diff);
    let styled_delta = if diff == 0 {
        palette.sage(&format!("{delta_text:>12}"))
    } else if (diff > 0) == higher_is_better {
        palette.mint(&format!("{delta_text:>12}"))
    } else {
        palette.amber(&format!("{delta_text:>12}"))
    };

    let row = format!(
        "{} {} {} {}    {}",
        palette.butter(&format!("{label:<14}")),
        palette.sage(&format!("{:>12}", format_bytes(before))),
        palette.border("->"),
        palette.butter_bold(&format!("{:>12}", format_bytes(after))),
        styled_delta,
    );
    write_row(out, &row, palette)
}

/// Smooth 1/8th-block bar with Butter / Amber / Coral fill over a subtle Sage rail.
fn smooth_bar(percent: f64, palette: Palette) -> String {
    const PARTIALS: [char; 8] = [' ', '▏', '▎', '▍', '▌', '▋', '▊', '▉'];
    let clamped = percent.clamp(0.0, 100.0);
    let eighths = ((clamped / 100.0) * (BAR_WIDTH * 8) as f64).round() as usize;
    let full = (eighths / 8).min(BAR_WIDTH);
    let rem = if full == BAR_WIDTH { 0 } else { eighths % 8 };

    let mut filled = "█".repeat(full);
    if rem > 0 {
        filled.push(PARTIALS[rem]);
    }
    let empty_count = BAR_WIDTH.saturating_sub(full + usize::from(rem > 0));
    let empty = "─".repeat(empty_count);

    format!(
        "{}{}",
        palette.level_color(clamped, &filled),
        palette.sage(&empty)
    )
}

fn battery_bar(percent: u8, palette: Palette) -> String {
    let clamped = f64::from(percent.min(100));
    let filled_count = ((clamped / 100.0) * BAR_WIDTH as f64).round() as usize;
    let filled_count = filled_count.min(BAR_WIDTH);
    let empty_count = BAR_WIDTH - filled_count;
    format!(
        "{}{}",
        palette.battery_color(percent, &"█".repeat(filled_count)),
        palette.sage(&"─".repeat(empty_count)),
    )
}

fn mini_share_bar(percent: f64, palette: Palette) -> String {
    const SLOTS: usize = 10;
    // Amplify slightly so 20% of total RAM already fills half the mini bar cleanly.
    let scaled = ((percent / 40.0).clamp(0.0, 1.0) * SLOTS as f64).round() as usize;
    let lit = if percent > 0.2 { scaled.max(1) } else { 0 }.min(SLOTS);
    let off = SLOTS - lit;
    format!(
        "{}{}",
        palette.butter(&"▪".repeat(lit)),
        palette.sage(&"·".repeat(off)),
    )
}

fn write_frame_top(out: &mut impl Write, palette: Palette) -> io::Result<()> {
    writeln!(
        out,
        "{}",
        palette.border(&format!("╭{}╮", "─".repeat(PANEL_WIDTH - 2)))
    )
}

/// Full-bleed `#013E37` Forest Green banner row with inverted `#FFEFB3` Butter logo pill.
fn write_hero_banner(
    out: &mut impl Write,
    subtitle: &str,
    right_badge: &str,
    palette: Palette,
) -> io::Result<()> {
    let left_pill = palette.brand_pill(" ◆ CREMLYN ");
    let mid_sub = palette.on_forest("38;2;255;239;179", &format!("  {subtitle}"));
    let left_vis = visible_len(&left_pill) + visible_len(&mid_sub);
    let right_vis = visible_len(right_badge);
    let gap = (PANEL_WIDTH - 2).saturating_sub(left_vis + right_vis + 2);

    writeln!(
        out,
        "{}{}{}{}{}{}{}{}",
        palette.border("│"),
        palette.on_forest("38;2;255;239;179", " "),
        left_pill,
        mid_sub,
        palette.on_forest("38;2;255;239;179", &" ".repeat(gap)),
        right_badge,
        palette.on_forest("38;2;255;239;179", " "),
        palette.border("│"),
    )
}

fn write_section_divider(out: &mut impl Write, palette: Palette) -> io::Result<()> {
    writeln!(
        out,
        "{}",
        palette.border(&format!("├{}┤", "─".repeat(PANEL_WIDTH - 2)))
    )
}

fn write_split_top(out: &mut impl Write, palette: Palette) -> io::Result<()> {
    let left_dashes = LEFT_COL_INNER + 2;
    let right_dashes = RIGHT_COL_INNER + 2;
    writeln!(
        out,
        "{}",
        palette.border(&format!(
            "├{}┬{}┤",
            "─".repeat(left_dashes),
            "─".repeat(right_dashes)
        ))
    )
}

fn write_split_row(
    out: &mut impl Write,
    left: &str,
    right: &str,
    palette: Palette,
) -> io::Result<()> {
    let lpad = LEFT_COL_INNER.saturating_sub(visible_len(left));
    let rpad = RIGHT_COL_INNER.saturating_sub(visible_len(right));
    writeln!(
        out,
        "{} {}{} {} {}{} {}",
        palette.border("│"),
        left,
        " ".repeat(lpad),
        palette.border("│"),
        right,
        " ".repeat(rpad),
        palette.border("│"),
    )
}

fn write_split_merge_section(
    out: &mut impl Write,
    title: &str,
    palette: Palette,
) -> io::Result<()> {
    let prefix_vis = 5 + title.chars().count() + 1; // "├─ ▸ " + title + " "
    let left_total = LEFT_COL_INNER + 3; // includes leading '├'
    let pre_tee = left_total.saturating_sub(prefix_vis);
    let post_tee = RIGHT_COL_INNER + 2;

    writeln!(
        out,
        "{}{} {}{}{}",
        palette.border("├─ "),
        palette.butter_bold(&format!("▸ {title}")),
        palette.border(&"─".repeat(pre_tee)),
        palette.border(&format!("┴{}", "─".repeat(post_tee))),
        palette.border("┤"),
    )
}

fn write_section(out: &mut impl Write, title: &str, palette: Palette) -> io::Result<()> {
    let used = 5 + title.chars().count() + 2; // "├─ ▸ " + title + " ┤"
    let fill = PANEL_WIDTH.saturating_sub(used);
    writeln!(
        out,
        "{}{} {}{}",
        palette.border("├─ "),
        palette.butter_bold(&format!("▸ {title}")),
        palette.border(&"─".repeat(fill)),
        palette.border("┤"),
    )
}

fn write_footer_border(out: &mut impl Write, hint: &str, palette: Palette) -> io::Result<()> {
    let clipped = truncate(hint, PANEL_WIDTH.saturating_sub(8));
    let used = 3 + clipped.chars().count() + 2; // "╰─ " + hint + " ╯"
    let fill = PANEL_WIDTH.saturating_sub(used);
    writeln!(
        out,
        "{}{} {}{}",
        palette.border("╰─ "),
        palette.sage(&clipped),
        palette.border(&"─".repeat(fill)),
        palette.border("╯"),
    )
}

fn write_row(out: &mut impl Write, content: &str, palette: Palette) -> io::Result<()> {
    let vis = visible_len(content);
    let pad = INNER_WIDTH.saturating_sub(vis);
    writeln!(
        out,
        "{} {}{} {}",
        palette.border("│"),
        content,
        " ".repeat(pad),
        palette.border("│"),
    )
}

fn clean_os_name(raw: &str) -> String {
    raw.strip_prefix("Linux (")
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(raw)
        .to_string()
}

fn visible_len(text: &str) -> usize {
    let mut len = 0usize;
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            let _ = chars.next();
            for seq_ch in chars.by_ref() {
                if seq_ch.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            len += 1;
        }
    }
    len
}

fn truncate(text: &str, max_chars: usize) -> String {
    let count = text.chars().count();
    if count <= max_chars {
        return text.to_string();
    }
    if max_chars <= 1 {
        return "…".repeat(max_chars);
    }
    let mut out: String = text.chars().take(max_chars - 1).collect();
    out.push('…');
    out
}

fn ratio_percent(part: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        (part as f64 / total as f64) * 100.0
    }
}

/// Format bytes into human-readable GiB / MiB / KiB units.
pub fn format_bytes(bytes: u64) -> String {
    if bytes as f64 >= BYTES_PER_GIB {
        format!("{:.1} GiB", bytes as f64 / BYTES_PER_GIB)
    } else if bytes as f64 >= BYTES_PER_MIB {
        format!("{:.1} MiB", bytes as f64 / BYTES_PER_MIB)
    } else if bytes >= 1024 {
        format!("{:.1} KiB", bytes as f64 / 1024.0)
    } else {
        format!("{bytes} B")
    }
}

fn format_bytes_compact(bytes: u64) -> String {
    if bytes as f64 >= BYTES_PER_GIB {
        format!("{:.1}G", bytes as f64 / BYTES_PER_GIB)
    } else if bytes as f64 >= BYTES_PER_MIB {
        format!("{:.1}M", bytes as f64 / BYTES_PER_MIB)
    } else if bytes >= 1024 {
        format!("{:.1}K", bytes as f64 / 1024.0)
    } else {
        format!("{bytes}B")
    }
}

fn format_signed_bytes(delta: i128) -> String {
    if delta == 0 {
        return String::from("0 B");
    }
    let sign = if delta > 0 { '+' } else { '-' };
    let abs = delta.unsigned_abs().min(u128::from(u64::MAX)) as u64;
    format!("{sign}{}", format_bytes(abs))
}

/// Format an uptime duration in seconds into `Xd Yh Zm`.
pub fn format_uptime(total_secs: u64) -> String {
    let days = total_secs / 86_400;
    let hours = (total_secs % 86_400) / 3_600;
    let mins = (total_secs % 3_600) / 60;
    if days > 0 {
        format!("{days}d {hours}h {mins}m")
    } else if hours > 0 {
        format!("{hours}h {mins}m")
    } else {
        format!("{mins}m")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use cremlyn_core::{BatteryStats, DiskStats, LoadAverage, NetworkInfo};

    #[test]
    fn visible_len_ignores_truecolor_ansi_sequences() {
        let styled = "\x1b[1;38;2;255;239;179;48;2;1;62;55mCREMLYN\x1b[0m";
        assert_eq!(visible_len(styled), 7);
    }

    #[test]
    fn format_uptime_and_bytes_cover_ranges() {
        assert_eq!(format_uptime(300), "5m");
        assert_eq!(format_uptime(3_660), "1h 1m");
        assert_eq!(format_uptime(90_060), "1d 1h 1m");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(2 * 1024 * 1024), "2.0 MiB");
        assert_eq!(format_signed_bytes(-2 * 1024 * 1024), "-2.0 MiB");
    }

    #[test]
    fn render_status_plain_has_no_ansi_and_aligned_borders() -> io::Result<()> {
        let status = SystemStatus {
            hostname: String::from("fedora-box"),
            os_version: String::from("Linux (Fedora Linux 44)"),
            kernel_version: String::from("7.3.6-200.fc44.x86_64"),
            uptime_secs: 3_720,
            load_average: LoadAverage {
                one: 0.42,
                five: 0.38,
                fifteen: 0.31,
            },
            cpu_count: 8,
            cpu_usage_percent: 12.5,
            per_core_usage: vec![12.0, 8.0, 20.0, 15.0, 10.0, 11.0, 14.0, 10.0],
            cpu_temp_celsius: Some(62.0),
            cpu_power: Default::default(),
            thermal_sensors: Vec::new(),
            memory: MemoryStats {
                total_bytes: 8 * 1024 * 1024 * 1024,
                used_bytes: 4 * 1024 * 1024 * 1024,
                available_bytes: 4 * 1024 * 1024 * 1024,
                cached_bytes: 2 * 1024 * 1024 * 1024,
                swap_total_bytes: 8 * 1024 * 1024 * 1024,
                swap_used_bytes: 1024 * 1024 * 1024,
            },
            zram: None,
            memory_pressure: None,
            cpu_pressure: None,
            io_pressure: None,
            uninterruptible_count: 0,
            disk_io: None,
            battery: Some(BatteryStats {
                percent: 100,
                status: String::from("Full"),
                power_watts: Some(11.4),
                health_percent: Some(100),
                cycle_count: Some(55),
                time_remaining_mins: None,
            }),
            network: Some(NetworkInfo {
                interface: String::from("wlp0s20f3"),
                ipv4: String::from("192.168.1.58"),
            }),
            net_traffic: None,
            toolchains: Vec::new(),
            root_disk: Some(DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 300 * 1024 * 1024 * 1024,
            }),
            disks: vec![DiskStats {
                mount_point: String::from("/"),
                total_bytes: 500 * 1024 * 1024 * 1024,
                available_bytes: 300 * 1024 * 1024 * 1024,
            }],
            listening_ports: vec![
                ListeningPort {
                    port: 3000,
                    address: String::from("127.0.0.1"),
                    process: Some(String::from("node")),
                    pid: Some(1234),
                },
                ListeningPort {
                    port: 5432,
                    address: String::from("127.0.0.1"),
                    process: Some(String::from("postgres")),
                    pid: Some(5678),
                },
            ],
            containers: vec![ContainerInfo {
                name: String::from("fedora-toolbox-44"),
                status: String::from("Up 2 hours"),
                image: String::from("fedora-toolbox:44"),
                is_toolbox: true,
            }],
            failed_user_units: Vec::new(),
            total_process_count: 120,
            top_memory_processes: vec![ProcessInfo {
                pid: 42,
                name: String::from("brave"),
                memory_bytes: 512 * 1024 * 1024,
                cpu_usage_percent: 3.4,
                io_bytes_per_sec: 0,
                cwd: None,
                is_d_state: false,
            }],
        };

        let mut buf = Vec::new();
        render_status(&mut buf, &status, Palette::plain(), None)?;
        let out = String::from_utf8_lossy(&buf);

        assert!(!out.contains('\x1b'));
        assert!(out.contains("CREMLYN"));
        assert!(out.contains("SYSTEM VITALS"));
        assert!(out.contains("DEV ENVIRONMENT"));
        assert!(out.contains(":3000 node"));
        assert!(out.contains("fedora-toolbox-44 [tb]"));
        assert!(out.contains("62°C"));
        assert!(out.contains("brave"));
        for line in out.lines() {
            assert_eq!(line.chars().count(), PANEL_WIDTH, "misaligned row: {line}");
        }
        Ok(())
    }
}
