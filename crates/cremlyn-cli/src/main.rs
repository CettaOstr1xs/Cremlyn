//! CLI entry point for `cremlyn`.

mod tui;
mod ui;

use std::env;
use std::io::{self, IsTerminal, Write};
use std::path::PathBuf;
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};
use clap::{Args, Parser, Subcommand};
use cremlyn_core::{
    DEFAULT_HISTORY_LIMIT, DEFAULT_HISTORY_WINDOW, DEFAULT_MIN_BLOAT_MIB, DEFAULT_RETENTION_DAYS,
    DEFAULT_TIMER_INTERVAL_MINS, DEFAULT_TOP_PROCESSES, GeminiGateway, HistoryStore,
    RefreshOptions, RemoteTarget, SyncActivityKind, SyncItemKind, build_diagnostic_context,
    clean_bloat, collect_status_with_top, default_bloat_root, default_db_path,
    default_systemd_user_dir, diff_git_repo, diff_remote, discover_all_remotes,
    discover_project_remote, execute_refresh, git_pull_repo, git_push_repo, install_timer,
    load_workspace_roots, new_chat_session_id, parse_window_secs, plan_refresh, plan_timer_install,
    pull_remote_changes, remove_timer, scan_bloat, scan_projects, scan_workspaces, timer_status,
    upload_pending,
};
use serde::Serialize;

use ui::{
    Palette, format_bytes, render_ai_preview, render_ai_reply, render_bloat_clean_report,
    render_bloat_scan, render_git_sync_diff, render_history_report, render_pull_report,
    render_refresh_plan, render_refresh_report, render_remote_sites, render_snapshot_saved,
    render_status, render_sync_diff, render_timer_plan, render_timer_status, render_upload_report,
    render_workspace_scan,
};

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

    #[command(flatten)]
    status: StatusArgs,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Show a one-shot structured snapshot of host vitals, dev environment, and top processes.
    Status(StatusArgs),
    /// Preview and run a safe workstation refresh (and optional kernel RAM cache flush).
    Refresh(RefreshArgs),
    /// Scan and optionally clean regenerable dev build artifacts (target, node_modules, .venv).
    Bloat(BloatArgs),
    /// Inspect personal dev projects (stack, git status, active ports, build artifacts).
    Env(EnvArgs),
    /// Check unuploaded local files against SFTP/FTP/FTPS servers (VS Code SFTP & FileZilla).
    Sync(SyncArgs),
    /// Capture a live workstation snapshot into local SQLite history.
    Snapshot(SnapshotArgs),
    /// Show historical trends and recent snapshots from local SQLite history.
    History(HistoryArgs),
    /// Manage the non-root systemd --user timer for automatic periodic snapshots.
    Timer(TimerArgs),
    /// Ask Cremlyn AI (Gemini) about your workstation using redacted live vitals & 24h history.
    Ask(AskArgs),
}

#[derive(Debug, Args)]
struct StatusArgs {
    /// Auto-refresh interval in seconds (defaults to 1s in full-screen TUI, 2s in --watch).
    #[arg(
        long,
        num_args = 0..=1,
        default_missing_value = "2",
        value_name = "SECONDS"
    )]
    watch: Option<u64>,

    /// Print a one-shot static snapshot instead of launching the full-screen TUI.
    #[arg(long)]
    once: bool,

    /// Number of top RAM processes to display in static/JSON mode (0 hides the process table).
    #[arg(long, default_value_t = DEFAULT_TOP_PROCESSES, value_name = "N")]
    top: usize,
}

#[derive(Debug, Args)]
struct RefreshArgs {
    /// Also flush kernel page/dentry/inode caches via sudo (`sync && drop_caches=3`).
    #[arg(long)]
    ram: bool,

    /// Skip cleaning the user thumbnail cache (`~/.cache/thumbnails`).
    #[arg(long)]
    no_thumbnails: bool,

    /// Preview planned actions and current memory/process state without modifying anything.
    #[arg(long)]
    dry_run: bool,

    /// Skip interactive confirmation prompt and execute immediately.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Args)]
struct BloatArgs {
    /// Workspace directory to scan (defaults to ~/Personal.Projects or current directory).
    path: Option<PathBuf>,

    /// Minimum artifact size in MiB to include in results.
    #[arg(long, default_value_t = DEFAULT_MIN_BLOAT_MIB, value_name = "MIB")]
    min_mb: u64,

    /// Preview and delete all matched regenerable artifact directories (requires confirmation).
    #[arg(long)]
    clean: bool,

    /// Skip interactive confirmation prompt when used with --clean.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Args)]
struct EnvArgs {
    /// Workspace directory to scan (defaults to ~/Personal.Projects or current directory).
    path: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct SyncArgs {
    #[command(subcommand)]
    action: Option<SyncAction>,

    /// Local project directory to check (defaults to current working directory).
    path: Option<PathBuf>,

    /// Select a specific discovered remote by name (e.g. a FileZilla site name).
    #[arg(long, value_name = "NAME")]
    remote: Option<String>,

    /// Preview and pull newer/missing files from server -> local (requires confirmation).
    #[arg(long)]
    pull: bool,

    /// Preview and upload new/modified local files to the server (requires confirmation).
    #[arg(long)]
    upload: bool,

    /// Skip interactive confirmation prompt when used with --pull or --upload.
    #[arg(short = 'y', long)]
    yes: bool,
}

#[derive(Debug, Subcommand)]
enum SyncAction {
    /// List all discovered VS Code SFTP, FileZilla, and linked Cremlyn remotes.
    Sites,
    /// Fetch and compare local Git modified/new files against upstream (flags conflicts & pull-first).
    Git {
        /// Local Git repository path (defaults to current working directory).
        path: Option<PathBuf>,
        /// Preview and pull incoming upstream commits (`git pull --no-edit`).
        #[arg(long)]
        pull: bool,
        /// Preview and push local ahead commits (`git push`, never `--force`).
        #[arg(long)]
        push: bool,
        /// Skip interactive confirmation prompt when used with --pull or --push.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
struct SnapshotArgs {
    /// Optional note attached to this snapshot (e.g. "before dnf upgrade").
    #[arg(long)]
    note: Option<String>,

    /// Automatically prune snapshots older than N days (0 disables pruning).
    #[arg(long, default_value_t = DEFAULT_RETENTION_DAYS, value_name = "DAYS")]
    retention_days: u64,

    /// Override the SQLite database path (defaults to ~/.local/share/cremlyn/cremlyn.db).
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct HistoryArgs {
    /// Lookback window such as 30m, 24h, 7d, or 30d.
    #[arg(long, default_value = DEFAULT_HISTORY_WINDOW, value_name = "WINDOW")]
    since: String,

    /// Maximum number of recent snapshots to display.
    #[arg(long, default_value_t = DEFAULT_HISTORY_LIMIT, value_name = "N")]
    limit: usize,

    /// Override the SQLite database path (defaults to ~/.local/share/cremlyn/cremlyn.db).
    #[arg(long, value_name = "PATH")]
    db: Option<PathBuf>,
}

#[derive(Debug, Args)]
struct TimerArgs {
    #[command(subcommand)]
    action: TimerAction,
}

#[derive(Debug, Subcommand)]
enum TimerAction {
    /// Preview and install the systemd --user periodic snapshot timer (no sudo required).
    Install {
        /// Snapshot interval in minutes.
        #[arg(long, default_value_t = DEFAULT_TIMER_INTERVAL_MINS, value_name = "MINUTES")]
        interval: u64,

        /// Retention pruning window (in days) configured on the timer service.
        #[arg(long, default_value_t = DEFAULT_RETENTION_DAYS, value_name = "DAYS")]
        retention_days: u64,

        /// Skip interactive confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
    /// Show whether the systemd --user snapshot timer is installed and active.
    Status,
    /// Disable and remove the systemd --user snapshot timer and service files.
    Remove {
        /// Skip interactive confirmation prompt.
        #[arg(short = 'y', long)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
struct AskArgs {
    /// Question for Cremlyn AI (defaults to a full workstation health diagnosis).
    prompt: Vec<String>,

    /// Preview the exact redacted diagnostic payload locally without calling the Gemini API.
    #[arg(long)]
    preview: bool,

    /// Override the Gemini model ID (defaults to gemini-3.5-flash-lite).
    #[arg(long, value_name = "MODEL")]
    model: Option<String>,
}

#[derive(Serialize)]
struct SnapshotOutput {
    db_path: PathBuf,
    pruned_count: usize,
    snapshot: cremlyn_core::SnapshotRecord,
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    let palette = Palette::detect();

    let result = match cli.command {
        None => run_default(&cli.status, cli.json, palette),
        Some(Command::Status(args)) => run_status(&args, cli.json, palette),
        Some(Command::Refresh(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_refresh(&args, cli.json, palette)
        }
        Some(Command::Bloat(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_bloat(&args, cli.json, palette)
        }
        Some(Command::Env(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_env(&args, cli.json, palette)
        }
        Some(Command::Sync(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_sync(&args, cli.json, palette)
        }
        Some(Command::Snapshot(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_snapshot(&args, cli.json, palette)
        }
        Some(Command::History(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_history(&args, cli.json, palette)
        }
        Some(Command::Timer(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_timer(&args, cli.json, palette)
        }
        Some(Command::Ask(args)) => {
            reject_dashboard_flags(&cli.status)?;
            run_ask(&args, cli.json, palette)
        }
    };

    match result {
        Ok(()) => Ok(()),
        Err(err) if is_broken_pipe(&err) => Ok(()),
        Err(err) => Err(err),
    }
}

fn run_default(args: &StatusArgs, json: bool, palette: Palette) -> Result<()> {
    if args.watch == Some(0) {
        bail!("--watch interval must be at least 1 second");
    }

    let interactive = io::stdout().is_terminal() && io::stdin().is_terminal();
    if !json && !args.once && interactive {
        let interval = args.watch.unwrap_or(1);
        return tui::run_tui(interval);
    }

    run_status(args, json, palette)
}

fn run_status(args: &StatusArgs, json: bool, palette: Palette) -> Result<()> {
    if args.watch == Some(0) {
        bail!("--watch interval must be at least 1 second");
    }

    let is_tty = io::stdout().is_terminal();

    loop {
        let status = collect_status_with_top(args.top);
        let mut stdout = io::stdout().lock();

        if args.watch.is_some() && !json && is_tty {
            // Clear viewport and move cursor home for clean live updates.
            write!(stdout, "\x1b[2J\x1b[H")?;
        }

        if json {
            if args.watch.is_some() {
                serde_json::to_writer(&mut stdout, &status)?;
            } else {
                serde_json::to_writer_pretty(&mut stdout, &status)?;
            }
            writeln!(stdout)?;
        } else {
            render_status(&mut stdout, &status, palette, args.watch)?;
        }
        stdout.flush()?;
        drop(stdout);

        let Some(secs) = args.watch else {
            break;
        };
        thread::sleep(Duration::from_secs(secs));
    }

    Ok(())
}

fn run_refresh(args: &RefreshArgs, json: bool, palette: Palette) -> Result<()> {
    let options = RefreshOptions {
        clean_thumbnails: !args.no_thumbnails,
        reload_systemd_user: true,
        drop_ram_caches: args.ram,
    };

    let plan = plan_refresh(options);

    if args.dry_run {
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &plan)?;
            writeln!(stdout)?;
        } else {
            render_refresh_plan(&mut stdout, &plan, palette)?;
            writeln!(
                io::stderr(),
                "Dry run only — no changes were made. Re-run without --dry-run to apply."
            )?;
        }
        return Ok(());
    }

    if json && !args.yes {
        bail!("non-interactive --json refresh requires --yes or --dry-run");
    }

    if !json {
        let mut stdout = io::stdout().lock();
        render_refresh_plan(&mut stdout, &plan, palette)?;
        stdout.flush()?;
    }

    if !args.yes && !confirm_refresh(plan.requires_elevation)? {
        writeln!(io::stderr(), "Refresh cancelled.")?;
        return Ok(());
    }

    let report = execute_refresh(&plan)?;
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        render_refresh_report(&mut stdout, &report, palette)?;
    }

    Ok(())
}

fn confirm_refresh(requires_elevation: bool) -> Result<bool> {
    let mut stderr = io::stderr().lock();
    if requires_elevation {
        write!(
            stderr,
            "Proceed with refresh (will prompt for sudo password)? [y/N]: "
        )?;
    } else {
        write!(stderr, "Proceed with refresh? [y/N]: ")?;
    }
    stderr.flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let answer = input.trim().to_ascii_lowercase();
    Ok(matches!(answer.as_str(), "y" | "yes"))
}

fn run_bloat(args: &BloatArgs, json: bool, palette: Palette) -> Result<()> {
    let root = args.path.clone().unwrap_or_else(default_bloat_root);
    let min_bytes = args.min_mb.saturating_mul(1024 * 1024);
    let scan = scan_bloat(&root, min_bytes)?;

    if !args.clean {
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &scan)?;
            writeln!(stdout)?;
        } else {
            render_bloat_scan(&mut stdout, &scan, false, palette)?;
        }
        return Ok(());
    }

    if scan.entries.is_empty() {
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &scan)?;
            writeln!(stdout)?;
        } else {
            render_bloat_scan(&mut stdout, &scan, true, palette)?;
        }
        return Ok(());
    }

    if json && !args.yes {
        bail!("non-interactive --json bloat --clean requires --yes");
    }

    if !json {
        let mut stdout = io::stdout().lock();
        render_bloat_scan(&mut stdout, &scan, true, palette)?;
        stdout.flush()?;
    }

    if !args.yes {
        let mut stderr = io::stderr().lock();
        write!(
            stderr,
            "Delete {} artifact directories ({})? [y/N]: ",
            scan.entries.len(),
            format_bytes(scan.total_bytes),
        )?;
        stderr.flush()?;

        let mut input = String::new();
        io::stdin().read_line(&mut input)?;
        if !matches!(input.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            writeln!(io::stderr(), "Cleanup cancelled.")?;
            return Ok(());
        }
    }

    let report = clean_bloat(&scan)?;
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        render_bloat_clean_report(&mut stdout, &report, palette)?;
    }
    Ok(())
}

fn run_env(args: &EnvArgs, json: bool, palette: Palette) -> Result<()> {
    let status = collect_status_with_top(0);
    let scan = match &args.path {
        Some(path) => scan_projects(path, &status.listening_ports)?,
        None => scan_workspaces(&load_workspace_roots(), &status.listening_ports),
    };

    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &scan)?;
        writeln!(stdout)?;
    } else {
        render_workspace_scan(&mut stdout, &scan, palette)?;
    }
    Ok(())
}

fn run_sync(args: &SyncArgs, json: bool, palette: Palette) -> Result<()> {
    match &args.action {
        Some(SyncAction::Sites) => {
            let remotes = discover_all_remotes();
            let targets: Vec<RemoteTarget> = remotes.into_iter().map(|r| r.target).collect();
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &targets)?;
                writeln!(stdout)?;
            } else {
                render_remote_sites(&mut stdout, &targets, palette)?;
            }
            return Ok(());
        }
        Some(SyncAction::Git {
            path,
            pull,
            push,
            yes,
        }) => {
            let repo_dir = path
                .clone()
                .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
            let report = diff_git_repo(&repo_dir)?;
            if *pull {
                if report.behind_commits == 0 && report.conflict_count == 0 {
                    let mut stdout = io::stdout().lock();
                    if json {
                        serde_json::to_writer_pretty(&mut stdout, &report)?;
                        writeln!(stdout)?;
                    } else {
                        render_git_sync_diff(&mut stdout, &report, palette)?;
                    }
                    return Ok(());
                }
                if json && !*yes {
                    bail!("non-interactive --json sync git --pull requires --yes");
                }
                if !json {
                    let mut stdout = io::stdout().lock();
                    render_git_sync_diff(&mut stdout, &report, palette)?;
                    stdout.flush()?;
                }
                if !*yes
                    && !confirm_prompt(&format!(
                        "Pull {} commit(s) into {} ({})? [y/N]: ",
                        report.behind_commits, report.repo_name, report.branch
                    ))?
                {
                    writeln!(io::stderr(), "Git pull cancelled.")?;
                    return Ok(());
                }
                let action = git_pull_repo(&repo_dir)?;
                if let Ok(store) = HistoryStore::open(&default_db_path()) {
                    let target_lbl = format!(
                        "{} <- {}",
                        report.branch,
                        report.upstream.as_deref().unwrap_or("upstream")
                    );
                    let _ = store.record_sync_activity(
                        SyncActivityKind::GitPull,
                        &report.repo_name,
                        &report.local_root,
                        &target_lbl,
                        &action.summary,
                        &action.files,
                        0,
                    );
                }
                let mut stdout = io::stdout().lock();
                if json {
                    serde_json::to_writer_pretty(&mut stdout, &action)?;
                    writeln!(stdout)?;
                } else {
                    writeln!(stdout, "✓ {}", action.summary)?;
                }
                return Ok(());
            }
            if *push {
                if report.ahead_commits == 0 {
                    let mut stdout = io::stdout().lock();
                    if json {
                        serde_json::to_writer_pretty(&mut stdout, &report)?;
                        writeln!(stdout)?;
                    } else {
                        render_git_sync_diff(&mut stdout, &report, palette)?;
                    }
                    return Ok(());
                }
                if json && !*yes {
                    bail!("non-interactive --json sync git --push requires --yes");
                }
                if !json {
                    let mut stdout = io::stdout().lock();
                    render_git_sync_diff(&mut stdout, &report, palette)?;
                    stdout.flush()?;
                }
                if !*yes
                    && !confirm_prompt(&format!(
                        "Push {} commit(s) from {} ({})? [y/N]: ",
                        report.ahead_commits, report.repo_name, report.branch
                    ))?
                {
                    writeln!(io::stderr(), "Git push cancelled.")?;
                    return Ok(());
                }
                let action = git_push_repo(&repo_dir)?;
                if let Ok(store) = HistoryStore::open(&default_db_path()) {
                    let target_lbl = format!(
                        "{} -> {}",
                        report.branch,
                        report.upstream.as_deref().unwrap_or("upstream")
                    );
                    let _ = store.record_sync_activity(
                        SyncActivityKind::GitPush,
                        &report.repo_name,
                        &report.local_root,
                        &target_lbl,
                        &action.summary,
                        &action.files,
                        0,
                    );
                }
                let mut stdout = io::stdout().lock();
                if json {
                    serde_json::to_writer_pretty(&mut stdout, &action)?;
                    writeln!(stdout)?;
                } else {
                    writeln!(stdout, "✓ {}", action.summary)?;
                }
                return Ok(());
            }
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &report)?;
                writeln!(stdout)?;
            } else {
                render_git_sync_diff(&mut stdout, &report, palette)?;
            }
            return Ok(());
        }
        None => {}
    }

    let project_dir = args
        .path
        .clone()
        .unwrap_or_else(|| env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));

    let mut resolved = if let Some(ref wanted) = args.remote {
        let needle = wanted.to_ascii_lowercase();
        discover_all_remotes()
            .into_iter()
            .find(|r| {
                r.target.name.to_ascii_lowercase().contains(&needle)
                    || r.target.host.to_ascii_lowercase().contains(&needle)
            })
            .ok_or_else(|| anyhow::anyhow!("no discovered remote matching `{wanted}`"))?
    } else {
        discover_project_remote(&project_dir).ok_or_else(|| {
            anyhow::anyhow!(
                "no SFTP/FTP remote configured for {} — add .vscode/sftp.json, set LocalDir in FileZilla, pass --remote NAME, or press `s` on the Projects tab in `cremlyn`",
                project_dir.display()
            )
        })?
    };

    if resolved.target.requires_password_prompt && resolved.auth.password.is_none() {
        if !io::stdin().is_terminal() {
            bail!(
                "remote `{}` requires a password (run interactively or configure SSH key auth)",
                resolved.target.name
            );
        }
        let mut stderr = io::stderr().lock();
        write!(
            stderr,
            "Password for {}@{} (not saved): ",
            resolved.target.username, resolved.target.host
        )?;
        stderr.flush()?;
        let mut pass = String::new();
        io::stdin().read_line(&mut pass)?;
        resolved.auth.password = Some(pass.trim_end_matches(['\r', '\n']).to_string());
    }

    if !json {
        writeln!(
            io::stderr(),
            "Comparing {} with {}://{}{}...",
            project_dir.display(),
            resolved.target.protocol.label(),
            resolved.target.host,
            resolved.target.remote_path
        )?;
    }

    let report = diff_remote(&resolved.target, &resolved.auth, &project_dir)?;

    if args.pull {
        if report.pending_pull_count() == 0 {
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &report)?;
                writeln!(stdout)?;
            } else {
                render_sync_diff(&mut stdout, &report, palette)?;
            }
            return Ok(());
        }
        if json && !args.yes {
            bail!("non-interactive --json sync --pull requires --yes");
        }
        if !json {
            let mut stdout = io::stdout().lock();
            render_sync_diff(&mut stdout, &report, palette)?;
            stdout.flush()?;
        }
        if !args.yes
            && !confirm_prompt(&format!(
                "Pull {} file(s) ({}) from {}://{}{} -> local? [y/N]: ",
                report.pending_pull_count(),
                format_bytes(report.pull_bytes),
                resolved.target.protocol.label(),
                resolved.target.host,
                resolved.target.remote_path,
            ))?
        {
            writeln!(io::stderr(), "Pull cancelled.")?;
            return Ok(());
        }
        let pulled_files: Vec<String> = report
            .items
            .iter()
            .filter(|i| matches!(i.kind, SyncItemKind::RemoteNew | SyncItemKind::RemoteNewer))
            .map(|i| i.relative_path.clone())
            .collect();
        let pull_report = pull_remote_changes(&resolved.target, &resolved.auth, &report)?;
        if pull_report.pulled_files > 0
            && let Ok(store) = HistoryStore::open(&default_db_path())
        {
            let target_uri = format!(
                "{}://{}{}",
                resolved.target.protocol.label(),
                resolved.target.host,
                resolved.target.remote_path
            );
            let proj_name = report
                .local_root
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| resolved.target.name.clone());
            let summary = format!(
                "Pulled {} file(s) ({})",
                pull_report.pulled_files,
                format_bytes(pull_report.pulled_bytes)
            );
            let _ = store.record_sync_activity(
                SyncActivityKind::RemotePull,
                &proj_name,
                &report.local_root,
                &target_uri,
                &summary,
                &pulled_files,
                pull_report.pulled_bytes,
            );
        }
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &pull_report)?;
            writeln!(stdout)?;
        } else {
            render_pull_report(&mut stdout, &pull_report, palette)?;
        }
        return Ok(());
    }

    if !args.upload || report.pending_upload_count() == 0 {
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &report)?;
            writeln!(stdout)?;
        } else {
            render_sync_diff(&mut stdout, &report, palette)?;
        }
        return Ok(());
    }

    if json && !args.yes {
        bail!("non-interactive --json sync --upload requires --yes");
    }

    if !json {
        let mut stdout = io::stdout().lock();
        render_sync_diff(&mut stdout, &report, palette)?;
        stdout.flush()?;
    }

    if !args.yes
        && !confirm_prompt(&format!(
            "Upload {} file(s) ({}) to {}://{}{}? [y/N]: ",
            report.pending_upload_count(),
            format_bytes(report.upload_bytes),
            resolved.target.protocol.label(),
            resolved.target.host,
            resolved.target.remote_path,
        ))?
    {
        writeln!(io::stderr(), "Upload cancelled.")?;
        return Ok(());
    }

    let uploaded_files: Vec<String> = report
        .items
        .iter()
        .filter(|i| matches!(i.kind, SyncItemKind::LocalNew | SyncItemKind::LocalNewer))
        .map(|i| i.relative_path.clone())
        .collect();
    let upload_report = upload_pending(&resolved.target, &resolved.auth, &report)?;
    if upload_report.uploaded_files > 0
        && let Ok(store) = HistoryStore::open(&default_db_path())
    {
        let target_uri = format!(
            "{}://{}{}",
            resolved.target.protocol.label(),
            resolved.target.host,
            resolved.target.remote_path
        );
        let proj_name = report
            .local_root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| resolved.target.name.clone());
        let summary = format!(
            "Uploaded {} file(s) ({})",
            upload_report.uploaded_files,
            format_bytes(upload_report.uploaded_bytes)
        );
        let _ = store.record_sync_activity(
            SyncActivityKind::RemoteUpload,
            &proj_name,
            &report.local_root,
            &target_uri,
            &summary,
            &uploaded_files,
            upload_report.uploaded_bytes,
        );
    }
    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &upload_report)?;
        writeln!(stdout)?;
    } else {
        render_upload_report(&mut stdout, &upload_report, palette)?;
    }
    Ok(())
}

fn reject_dashboard_flags(status: &StatusArgs) -> Result<()> {
    if status.watch.is_some() || status.once {
        bail!("--watch and --once only apply to the observatory dashboard");
    }
    Ok(())
}

fn run_snapshot(args: &SnapshotArgs, json: bool, palette: Palette) -> Result<()> {
    let db_path = args.db.clone().unwrap_or_else(default_db_path);
    let store = HistoryStore::open(&db_path)?;
    let status = collect_status_with_top(1);
    let (record, pruned) =
        store.record_snapshot(&status, args.note.as_deref(), args.retention_days)?;

    let mut stdout = io::stdout().lock();
    if json {
        let payload = SnapshotOutput {
            db_path,
            pruned_count: pruned,
            snapshot: record,
        };
        serde_json::to_writer_pretty(&mut stdout, &payload)?;
        writeln!(stdout)?;
    } else {
        render_snapshot_saved(&mut stdout, &record, pruned, &db_path, palette)?;
    }
    Ok(())
}

fn run_history(args: &HistoryArgs, json: bool, palette: Palette) -> Result<()> {
    let window_secs = parse_window_secs(&args.since)?;
    let db_path = args.db.clone().unwrap_or_else(default_db_path);
    let store = HistoryStore::open(&db_path)?;
    let report = store.query_history(window_secs, args.limit)?;

    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        render_history_report(&mut stdout, &report, &args.since, palette)?;
    }
    Ok(())
}

fn run_timer(args: &TimerArgs, json: bool, palette: Palette) -> Result<()> {
    let unit_dir = default_systemd_user_dir();

    match args.action {
        TimerAction::Status => {
            let status = timer_status(&unit_dir);
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &status)?;
                writeln!(stdout)?;
            } else {
                render_timer_status(&mut stdout, &status, "SYSTEMD USER TIMER", palette)?;
            }
            Ok(())
        }
        TimerAction::Install {
            interval,
            retention_days,
            yes,
        } => {
            if json && !yes {
                bail!("non-interactive --json timer install requires --yes");
            }
            let bin_path = env::current_exe().unwrap_or_else(|_| PathBuf::from("cremlyn"));
            let plan = plan_timer_install(&unit_dir, &bin_path, interval, retention_days)?;

            if !json {
                let mut stdout = io::stdout().lock();
                render_timer_plan(&mut stdout, &plan, palette)?;
                stdout.flush()?;
            }

            if !yes && !confirm_prompt("Install and enable Cremlyn snapshot timer? [y/N]: ")? {
                writeln!(io::stderr(), "Timer installation cancelled.")?;
                return Ok(());
            }

            let status = install_timer(&plan)?;
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &status)?;
                writeln!(stdout)?;
            } else {
                render_timer_status(&mut stdout, &status, "TIMER INSTALLED", palette)?;
            }
            Ok(())
        }
        TimerAction::Remove { yes } => {
            if json && !yes {
                bail!("non-interactive --json timer remove requires --yes");
            }
            let before = timer_status(&unit_dir);
            if !before.installed {
                let mut stdout = io::stdout().lock();
                if json {
                    serde_json::to_writer_pretty(&mut stdout, &before)?;
                    writeln!(stdout)?;
                } else {
                    render_timer_status(&mut stdout, &before, "SYSTEMD USER TIMER", palette)?;
                }
                return Ok(());
            }

            if !yes && !confirm_prompt("Disable and remove Cremlyn snapshot timer? [y/N]: ")? {
                writeln!(io::stderr(), "Timer removal cancelled.")?;
                return Ok(());
            }

            let after = remove_timer(&unit_dir)?;
            let mut stdout = io::stdout().lock();
            if json {
                serde_json::to_writer_pretty(&mut stdout, &after)?;
                writeln!(stdout)?;
            } else {
                render_timer_status(&mut stdout, &after, "TIMER REMOVED", palette)?;
            }
            Ok(())
        }
    }
}

fn confirm_prompt(prompt: &str) -> Result<bool> {
    let mut stderr = io::stderr().lock();
    write!(stderr, "{prompt}")?;
    stderr.flush()?;

    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    Ok(matches!(
        input.trim().to_ascii_lowercase().as_str(),
        "y" | "yes"
    ))
}

fn run_ask(args: &AskArgs, json: bool, palette: Palette) -> Result<()> {
    let status = collect_status_with_top(8);
    let store = HistoryStore::open(&default_db_path()).ok();
    let history = store
        .as_ref()
        .and_then(|s| s.query_history(86_400, 10).ok());

    if args.preview {
        let bundle = build_diagnostic_context(&status, history.as_ref());
        let mut stdout = io::stdout().lock();
        if json {
            serde_json::to_writer_pretty(&mut stdout, &bundle)?;
            writeln!(stdout)?;
        } else {
            render_ai_preview(&mut stdout, &bundle, palette)?;
        }
        return Ok(());
    }

    let prompt = if args.prompt.is_empty() {
        String::from(
            "Diagnose my Fedora workstation health right now. Highlight any memory, swap, \
             CPU/thermal, disk, port, or systemd concerns and suggest concrete next steps.",
        )
    } else {
        args.prompt.join(" ")
    };

    let gateway = GeminiGateway::from_env(args.model.as_deref())?;
    if !json {
        writeln!(
            io::stderr(),
            "Asking {} with redacted workstation telemetry...",
            gateway.model()
        )?;
    }

    let reply = gateway.ask(&prompt, &status, history.as_ref(), None)?;
    if let Some(ref s) = store {
        let session_id = new_chat_session_id("cli");
        let _ = s.record_chat_message(&session_id, "user", &prompt, None, None);
        let _ = s.record_chat_message(
            &session_id,
            "assistant",
            &reply.text,
            Some(&reply.model),
            reply.interaction_id.as_deref(),
        );
    }

    let mut stdout = io::stdout().lock();
    if json {
        serde_json::to_writer_pretty(&mut stdout, &reply)?;
        writeln!(stdout)?;
    } else {
        render_ai_reply(&mut stdout, &reply, palette)?;
    }
    Ok(())
}

fn is_broken_pipe(err: &anyhow::Error) -> bool {
    err.chain().any(|cause| {
        cause
            .downcast_ref::<io::Error>()
            .is_some_and(|io_err| io_err.kind() == io::ErrorKind::BrokenPipe)
    })
}
