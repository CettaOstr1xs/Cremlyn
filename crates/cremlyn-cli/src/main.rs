//! CLI entry point for `cremlyn`.

use std::io::{self, Write};

use anyhow::Result;
use clap::{Parser, Subcommand};
use cremlyn_core::{SystemStatus, collect_status};

const BYTES_PER_GIB: f64 = 1024.0 * 1024.0 * 1024.0;

#[derive(Debug, Parser)]
#[command(
    name = "cremlyn",
    version,
    about = "Intelligent Linux system observatory and personal dev environment manager"
)]
struct Cli {
    /// Emit machine-readable JSON to stdout.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show a live snapshot of host CPU, memory, and root disk usage.
    Status,
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Command::Status => {
            let status = collect_status();
            let mut stdout = io::stdout().lock();
            if cli.json {
                serde_json::to_writer_pretty(&mut stdout, &status)?;
                writeln!(stdout)?;
            } else {
                write_status_human(&mut stdout, &status)?;
            }
        }
    }

    Ok(())
}

fn write_status_human(out: &mut impl Write, status: &SystemStatus) -> io::Result<()> {
    writeln!(out, "Host:    {} ({})", status.hostname, status.os_version)?;
    writeln!(out, "Kernel:  {}", status.kernel_version)?;
    writeln!(out, "Uptime:  {}", format_uptime(status.uptime_secs))?;
    writeln!(
        out,
        "CPU:     {:.1}% ({} cores)",
        status.cpu_usage_percent, status.cpu_count
    )?;
    writeln!(
        out,
        "Memory:  {:.1} / {:.1} GiB (swap {:.1} / {:.1} GiB)",
        bytes_to_gib(status.memory.used_bytes),
        bytes_to_gib(status.memory.total_bytes),
        bytes_to_gib(status.memory.swap_used_bytes),
        bytes_to_gib(status.memory.swap_total_bytes),
    )?;
    if let Some(ref disk) = status.root_disk {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        writeln!(
            out,
            "Disk /:  {:.1} / {:.1} GiB ({:.1} GiB free)",
            bytes_to_gib(used),
            bytes_to_gib(disk.total_bytes),
            bytes_to_gib(disk.available_bytes),
        )?;
    }
    Ok(())
}

fn bytes_to_gib(bytes: u64) -> f64 {
    bytes as f64 / BYTES_PER_GIB
}

fn format_uptime(total_secs: u64) -> String {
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

    #[test]
    fn format_uptime_handles_minutes_hours_and_days() {
        assert_eq!(format_uptime(300), "5m");
        assert_eq!(format_uptime(3_660), "1h 1m");
        assert_eq!(format_uptime(90_060), "1d 1h 1m");
    }
}
