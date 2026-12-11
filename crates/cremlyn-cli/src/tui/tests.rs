use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use cremlyn_core::{
    AiEffort, BloatScan, ChatSessionSummary, DEFAULT_GEMINI_MODEL, GitSyncItemKind, GitSyncReport,
    GpuSnapshot, HistoryStore, PendingToolApproval, ProcessDetail, ProcessInfo, ProjectInfo,
    RemoteAuth, RemoteProtocol, RemoteSource, RemoteTarget, ResolvedRemote, SavedLocalhostProfile,
    SyncActivityKind, SyncDiffReport, SyncItem, SyncItemKind, SystemStatus,
    detect_project_db_config,
};
use cremlyn_core::{
    BatteryStats, ContainerInfo, CpuPowerInfo, DiskIoRate, DiskStats, ListeningPort, LoadAverage,
    MemoryPressure, MemoryStats, NetTrafficRate, NetworkInfo, ThermalReading, ToolchainInfo,
    ZramStats,
};
use crossterm::event::KeyCode;
use ratatui::Terminal;
use ratatui::backend::TestBackend;
use ratatui::style::Color;
use ratatui::widgets::TableState;

use super::animation::{
    apply_overlay_pixel_dissolve, apply_overlay_pixel_reveal, apply_pixel_reveal, draw_splash,
};
use super::chat::{
    ChatEntry, ChatRole, TypingAnimation, layout_chat_input, parse_inline_markdown,
    push_ai_message, push_user_bubble,
};
use super::history::{HistoryTab, HistoryWindow};
use super::settings::SettingsTab;
use super::sync::{
    LastProjectSync, ProjectGitBadge, ProjectSyncBadge, SyncDiffFilter, SyncVerification,
    default_sync_filter, filtered_sync_indices, fit_sync_footer, prune_synced_paths_from_cache,
    scoped_sync_report,
};
use super::telemetry::core_bar_spans;
use super::theme::{ThemeId, active_theme, palette, set_active_theme};
use super::tools::DevOpsAction;
use super::{App, Overlay, RightTab, SortMode, draw_dashboard, handle_key};

fn sample_status() -> SystemStatus {
    SystemStatus {
        hostname: String::from("fedora-box"),
        os_version: String::from("Linux (Fedora Linux 44)"),
        kernel_version: String::from("7.3.6-200.fc44.x86_64"),
        uptime_secs: 7_200,
        load_average: LoadAverage {
            one: 0.45,
            five: 0.39,
            fifteen: 0.31,
        },
        cpu_count: 8,
        cpu_usage_percent: 18.4,
        per_core_usage: vec![12.0, 24.0, 8.0, 31.0, 15.0, 19.0, 22.0, 16.0],
        cpu_temp_celsius: Some(58.0),
        cpu_power: CpuPowerInfo {
            cur_freq_mhz: Some(2_840),
            max_freq_mhz: Some(4_400),
            governor: Some(String::from("powersave")),
            running_tasks: 2,
            total_tasks: 1_840,
        },
        thermal_sensors: vec![
            ThermalReading {
                label: String::from("CPU"),
                temp_celsius: 58.0,
            },
            ThermalReading {
                label: String::from("Wi-Fi"),
                temp_celsius: 36.0,
            },
            ThermalReading {
                label: String::from("Board"),
                temp_celsius: 45.0,
            },
        ],
        memory: MemoryStats {
            total_bytes: 8 * 1024 * 1024 * 1024,
            used_bytes: 5 * 1024 * 1024 * 1024,
            available_bytes: 3 * 1024 * 1024 * 1024,
            cached_bytes: 2 * 1024 * 1024 * 1024,
            swap_total_bytes: 8 * 1024 * 1024 * 1024,
            swap_used_bytes: 2 * 1024 * 1024 * 1024,
        },
        zram: Some(ZramStats {
            orig_bytes: 3 * 1024 * 1024 * 1024,
            compr_bytes: 1024 * 1024 * 1024,
            ratio: 3.0,
        }),
        memory_pressure: Some(MemoryPressure {
            some_avg10: 0.4,
            some_avg60: 0.2,
            full_avg10: 0.0,
        }),
        cpu_pressure: Some(MemoryPressure {
            some_avg10: 1.2,
            some_avg60: 0.8,
            full_avg10: 0.0,
        }),
        io_pressure: Some(MemoryPressure {
            some_avg10: 0.6,
            some_avg60: 0.3,
            full_avg10: 0.0,
        }),
        uninterruptible_count: 0,
        disk_io: Some(DiskIoRate {
            device: String::from("nvme0n1"),
            read_bytes_per_sec: 12 * 1024 * 1024,
            write_bytes_per_sec: 3 * 1024 * 1024,
            total_read_bytes: 12 * 1024 * 1024 * 1024,
            total_write_bytes: 7 * 1024 * 1024 * 1024,
        }),
        battery: Some(BatteryStats {
            percent: 96,
            status: String::from("Full"),
            power_watts: Some(9.5),
            health_percent: Some(100),
            cycle_count: Some(55),
            time_remaining_mins: Some(165),
        }),
        network: Some(NetworkInfo {
            interface: String::from("wlp0s20f3"),
            ipv4: String::from("192.168.1.58"),
        }),
        net_traffic: Some(NetTrafficRate {
            interface: String::from("wlp0s20f3"),
            rx_bytes_per_sec: 512 * 1024,
            tx_bytes_per_sec: 64 * 1024,
            total_rx_bytes: 400 * 1024 * 1024,
            total_tx_bytes: 45 * 1024 * 1024,
        }),
        toolchains: vec![
            ToolchainInfo {
                name: String::from("Rust"),
                version: String::from("1.100"),
            },
            ToolchainInfo {
                name: String::from("Git"),
                version: String::from("2.49"),
            },
        ],
        root_disk: Some(DiskStats {
            mount_point: String::from("/"),
            total_bytes: 500 * 1024 * 1024 * 1024,
            available_bytes: 320 * 1024 * 1024 * 1024,
        }),
        disks: vec![DiskStats {
            mount_point: String::from("/"),
            total_bytes: 500 * 1024 * 1024 * 1024,
            available_bytes: 320 * 1024 * 1024 * 1024,
        }],
        listening_ports: vec![ListeningPort {
            port: 5432,
            address: String::from("127.0.0.1"),
            process: Some(String::from("postgres")),
            pid: Some(1234),
        }],
        containers: vec![ContainerInfo {
            name: String::from("fedora-toolbox-44"),
            status: String::from("Up 1 hour"),
            image: String::from("fedora-toolbox:44"),
            is_toolbox: true,
        }],
        failed_user_units: Vec::new(),
        total_process_count: 185,
        top_memory_processes: vec![
            ProcessInfo {
                pid: 100,
                name: String::from("brave"),
                memory_bytes: 1_200 * 1024 * 1024,
                cpu_usage_percent: 4.5,
                io_bytes_per_sec: 128 * 1024,
                cwd: None,
                is_d_state: false,
            },
            ProcessInfo {
                pid: 200,
                name: String::from("cargo"),
                memory_bytes: 400 * 1024 * 1024,
                cpu_usage_percent: 62.0,
                io_bytes_per_sec: 18 * 1024 * 1024,
                cwd: None,
                is_d_state: false,
            },
        ],
    }
}

#[test]
fn tui_renders_full_dashboard_across_standard_and_compact_sizes()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    for (w, h) in [(180, 50), (130, 36), (80, 24)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;

        let buf = terminal.backend().buffer();
        let rendered: String = buf.content().iter().map(|c| c.symbol()).collect();
        assert!(rendered.contains("CREMLYN"));
        assert!(rendered.contains("CPU WAVEFORM"));
        assert!(rendered.contains("MEMORY & STORAGE"));
        assert!(rendered.contains("DEV ENVIRONMENT"));
        assert!(rendered.contains("PROCESSES"));
        if w >= 180 {
            assert!(rendered.contains("2.84 GHz"));
            assert!(rendered.contains("55 cycles"));
            assert!(rendered.contains("ZRAM"));
            assert!(rendered.contains("DISK IO"));
            assert!(rendered.contains("RAM TREND"));
            assert!(rendered.contains("TRAFFIC"));
            assert!(rendered.contains("Rust 1.100"));
            assert!(rendered.contains("HISTORY"));
        }
    }
    Ok(())
}

#[test]
fn app_navigation_sort_filter_and_speed_controls_behave_cleanly()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    assert_eq!(app.visible_processes()[0].name, "brave");

    app.sort_mode = SortMode::Cpu;
    assert_eq!(app.visible_processes()[0].name, "cargo");

    // Filter by name and by PID
    app.filter_query = String::from("bra");
    app.clamp_selection();
    assert_eq!(app.visible_processes().len(), 1);
    assert_eq!(app.visible_processes()[0].name, "brave");

    app.filter_query = String::from("200");
    app.clamp_selection();
    assert_eq!(app.visible_processes().len(), 1);
    assert_eq!(app.visible_processes()[0].pid, 200);

    app.filter_query.clear();
    app.clamp_selection();

    app.move_selection(1);
    assert_eq!(app.table_state.selected(), Some(1));
    app.move_selection(50);
    assert_eq!(app.table_state.selected(), Some(1));
    app.select_first();
    assert_eq!(app.table_state.selected(), Some(0));

    app.faster();
    assert_eq!(app.interval(), Duration::from_millis(500));
    app.slower();
    assert_eq!(app.interval(), Duration::from_millis(1_000));

    // Verify overlays render cleanly without panicking
    app.overlay = Overlay::Inspect(ProcessDetail {
        pid: 100,
        parent_pid: Some(1),
        name: String::from("brave"),
        cmdline: String::from("/usr/bin/brave-browser --enable-features=UseOzonePlatform"),
        cwd: Some(String::from("/home/cee")),
        exe: Some(String::from("/usr/bin/brave-browser")),
        memory_bytes: 1_200 * 1024 * 1024,
        run_time_secs: 600,
    });
    let backend = TestBackend::new(100, 30);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("INSPECT"));

    app.overlay = Overlay::ConfirmKill {
        pid: 100,
        name: String::from("brave"),
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let confirm_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(confirm_rendered.contains("CONFIRM SIGTERM"));

    // Verify AI chat pane renders cleanly (both welcome screen and /preview output)
    app.overlay = Overlay::None;
    app.right_tab = RightTab::AiChat;
    assert!(app.chat_messages.is_empty());
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let chat_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(chat_rendered.contains("CREMLYN AI"));
    assert!(chat_rendered.contains("/history"));

    app.chat_input = String::from("/preview");
    app.submit_chat_input(None);
    assert_eq!(app.chat_messages.len(), 1);
    assert!(
        app.chat_messages[0]
            .text
            .contains("Redacted payload preview")
    );

    let md_spans = parse_inline_markdown("High **Swap** from `agy` process", palette().butter);
    let joined: String = md_spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(!joined.contains("**"));
    assert!(!joined.contains('`'));
    assert!(joined.contains("Swap"));
    assert!(joined.contains("agy"));

    app.overlay = Overlay::ApproveTool(PendingToolApproval {
        interaction_id: String::from("v1_test"),
        model: String::from(DEFAULT_GEMINI_MODEL),
        call_id: String::from("fc_1"),
        tool_name: String::from("clean_dev_bloat"),
        arguments: serde_json::json!({}),
        action_title: String::from("Clean Dev Build Bloat"),
        impact_preview: String::from("Delete 1 build artifact dir (899 MiB)"),
        tools_so_far: Vec::new(),
        redactions_applied: 0,
        continuation_messages: None,
    });
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let approve_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(approve_rendered.contains("AI PERMISSION REQUIRED"));
    assert!(approve_rendered.contains("Allow & Run"));
    Ok(())
}

#[test]
fn confirm_kill_shows_buttons_even_on_compact_80x24_terminal()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    app.overlay = Overlay::ConfirmKill {
        pid: 12508,
        name: String::from("kilo"),
    };
    let backend = TestBackend::new(80, 24);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("CONFIRM SIGTERM"));
    assert!(rendered.contains("kilo (PID 12508)"));
    assert!(rendered.contains("Confirm"));
    assert!(rendered.contains("Cancel"));
    Ok(())
}

#[test]
fn typing_animation_reveals_incrementally_and_skips_cleanly() {
    let mut app = App::new(sample_status(), 1);
    app.chat_messages.push(ChatEntry {
        role: ChatRole::Assistant,
        text: String::new(),
    });
    app.chat_typing = Some(TypingAnimation::new(String::from(
        "Fedora workstation healthy with 5.0 GiB used.",
    )));

    app.tick_typing();
    assert!(app.chat_typing.is_some());
    assert!(!app.chat_messages[0].text.is_empty());
    assert!(app.chat_messages[0].text.len() < 45);

    app.finish_typing();
    assert!(app.chat_typing.is_none());
    assert_eq!(
        app.chat_messages[0].text,
        "Fedora workstation healthy with 5.0 GiB used."
    );
}

#[test]
fn projects_tab_and_chat_history_modal_render_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    app.projects_loaded = true;
    app.projects = vec![ProjectInfo {
        name: String::from("Cremlyn"),
        path: PathBuf::from("/home/cee/Personal.Projects/Cremlyn"),
        stacks: vec![String::from("Rust")],
        git_branch: Some(String::from("main")),
        git_dirty_count: 2,
        active_ports: vec![3000],
        artifact_dirs: vec![String::from("target")],
    }];
    app.clamp_project_selection();
    app.right_tab = RightTab::Projects;

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let proj_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(proj_rendered.contains("DEV PROJECTS"));
    assert!(proj_rendered.contains("Cremlyn"));
    assert!(proj_rendered.contains("Rust"));

    app.overlay = Overlay::InspectProject(app.projects[0].clone());
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let detail_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(detail_rendered.contains("PROJECT · Cremlyn"));

    let mut state = TableState::default();
    state.select(Some(0));
    app.overlay = Overlay::ChatHistory {
        sessions: vec![ChatSessionSummary {
            session_id: String::from("tui-1"),
            started_at: 1_700_000_000,
            last_message_at: 1_700_000_120,
            message_count: 4,
            title: String::from("analyze fedora bloat"),
        }],
        state,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let hist_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(hist_rendered.contains("CHAT HISTORY"));
    assert!(hist_rendered.contains("analyze fedora bloat"));

    app.open_workspace_picker();
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let picker_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(picker_rendered.contains("PROJECT FOLDERS"));

    // Verify SyncDiff, ConfirmUpload, and RemotePassword modals render cleanly
    let demo_remote = ResolvedRemote {
        target: RemoteTarget {
            id: String::from("vscode:demo"),
            name: String::from("Prod PHP"),
            source: RemoteSource::VsCodeSftp,
            protocol: RemoteProtocol::Sftp,
            host: String::from("example.com"),
            port: 22,
            username: String::from("deploy"),
            remote_path: String::from("/var/www/html"),
            local_path: Some(PathBuf::from("/tmp/demo")),
            private_key_path: None,
            ignore_patterns: Vec::new(),
            has_saved_password: false,
            requires_password_prompt: false,
        },
        auth: RemoteAuth::default(),
    };
    let demo_report = SyncDiffReport {
        target_name: String::from("Prod PHP"),
        protocol: RemoteProtocol::Sftp,
        host: String::from("example.com"),
        remote_path: String::from("/var/www/html"),
        local_root: PathBuf::from("/tmp/demo"),
        items: vec![
            cremlyn_core::SyncItem {
                relative_path: String::from("colleague.php"),
                kind: SyncItemKind::RemoteNewer,
                local_size: Some(900),
                remote_size: Some(1_100),
                local_mtime: None,
                remote_mtime: None,
            },
            cremlyn_core::SyncItem {
                relative_path: String::from("index.php"),
                kind: SyncItemKind::LocalNew,
                local_size: Some(1_024),
                remote_size: None,
                local_mtime: None,
                remote_mtime: None,
            },
        ],
        remote_newer_count: 1,
        remote_new_count: 0,
        local_new_count: 1,
        local_newer_count: 0,
        unchanged_count: 4,
        remote_file_count: 5,
        upload_bytes: 1_024,
        pull_bytes: 1_100,
    };
    let mut sync_state = TableState::default();
    sync_state.select(Some(0));
    app.overlay = Overlay::SyncDiff {
        project_path: PathBuf::from("/tmp/demo"),
        remote: demo_remote.clone(),
        report: demo_report.clone(),
        selected: HashSet::new(),
        state: sync_state,
        filter: SyncDiffFilter::All,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let sync_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(sync_rendered.contains("SERVER SYNC"));
    assert!(sync_rendered.contains("timestamp-only"));
    assert!(sync_rendered.contains("REVIEW FIRST"));
    assert!(sync_rendered.contains("colleague.php"));
    assert!(sync_rendered.contains("index.php"));

    app.overlay = Overlay::ConfirmPull {
        project_path: PathBuf::from("/tmp/demo"),
        remote: demo_remote.clone(),
        report: demo_report.clone(),
        return_report: demo_report.clone(),
        selected: HashSet::new(),
        filter: SyncDiffFilter::All,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let pull_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(pull_rendered.contains("CONFIRM PULL FROM SERVER"));
    assert!(pull_rendered.contains("Pull to Local"));

    app.overlay = Overlay::ConfirmUpload {
        project_path: PathBuf::from("/tmp/demo"),
        remote: demo_remote.clone(),
        report: demo_report.clone(),
        return_report: demo_report,
        selected: HashSet::new(),
        filter: SyncDiffFilter::All,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let up_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(up_rendered.contains("CONFIRM SERVER UPLOAD"));
    assert!(up_rendered.contains("Upload Now"));

    app.overlay = Overlay::RemotePassword {
        project_path: PathBuf::from("/tmp/demo"),
        remote: demo_remote,
        input: String::from("secret"),
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let pw_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(pw_rendered.contains("REMOTE PASSWORD"));
    assert!(!pw_rendered.contains("secret"));

    // Server-only files (`remote_newer_count == 0`) show SERVER-ONLY instead of PULL FIRST,
    // and partial sync results prune only succeeded paths from cache.
    let srv_only_path = PathBuf::from("/tmp/srv-only-demo");
    let srv_only_report = SyncDiffReport {
        target_name: String::from("mpsi"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/html"),
        local_root: srv_only_path.clone(),
        items: vec![
            cremlyn_core::SyncItem {
                relative_path: String::from("images/old1.jpg"),
                kind: SyncItemKind::RemoteNew,
                local_size: None,
                remote_size: Some(300_000),
                local_mtime: None,
                remote_mtime: None,
            },
            cremlyn_core::SyncItem {
                relative_path: String::from("images/old2.jpg"),
                kind: SyncItemKind::RemoteNew,
                local_size: None,
                remote_size: Some(150_000),
                local_mtime: None,
                remote_mtime: None,
            },
        ],
        remote_newer_count: 0,
        remote_new_count: 2,
        local_new_count: 0,
        local_newer_count: 0,
        unchanged_count: 10,
        remote_file_count: 12,
        upload_bytes: 0,
        pull_bytes: 450_000,
    };
    let mut srv_state = TableState::default();
    srv_state.select(Some(0));
    app.overlay = Overlay::SyncDiff {
        project_path: srv_only_path.clone(),
        remote: ResolvedRemote {
            target: RemoteTarget {
                id: String::from("vscode:mpsi"),
                name: String::from("mpsi"),
                source: RemoteSource::VsCodeSftp,
                protocol: RemoteProtocol::Ftp,
                host: String::from("example.com"),
                port: 21,
                username: String::from("u1"),
                remote_path: String::from("/html"),
                local_path: Some(srv_only_path.clone()),
                private_key_path: None,
                ignore_patterns: Vec::new(),
                has_saved_password: true,
                requires_password_prompt: false,
            },
            auth: RemoteAuth::default(),
        },
        report: srv_only_report.clone(),
        selected: HashSet::new(),
        state: srv_state,
        filter: SyncDiffFilter::All,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let srv_only_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(srv_only_buf.contains("SERVER-ONLY"));
    assert!(!srv_only_buf.contains("PULL FIRST"));

    app.project_sync_cache.insert(
        srv_only_path.clone(),
        (
            ResolvedRemote {
                target: RemoteTarget {
                    id: String::from("vscode:mpsi"),
                    name: String::from("mpsi"),
                    source: RemoteSource::VsCodeSftp,
                    protocol: RemoteProtocol::Ftp,
                    host: String::from("example.com"),
                    port: 21,
                    username: String::from("u1"),
                    remote_path: String::from("/html"),
                    local_path: Some(srv_only_path.clone()),
                    private_key_path: None,
                    ignore_patterns: Vec::new(),
                    has_saved_password: true,
                    requires_password_prompt: false,
                },
                auth: RemoteAuth::default(),
            },
            srv_only_report,
        ),
    );
    let next_badge = prune_synced_paths_from_cache(
        &mut app.project_sync_cache,
        &srv_only_path,
        &[String::from("images/old1.jpg")],
    );
    assert_eq!(next_badge, ProjectSyncBadge::Status { pull: 1, push: 0 });
    let (_, cached_after) = &app.project_sync_cache[&srv_only_path];
    assert_eq!(cached_after.items.len(), 1);
    assert_eq!(cached_after.items[0].relative_path, "images/old2.jpg");
    assert_eq!(cached_after.unchanged_count, 11);
    Ok(())
}

#[test]
fn port_8080_is_prioritized_rendered_and_triggers_open_toast()
-> Result<(), Box<dyn std::error::Error>> {
    let mut status = sample_status();
    status.listening_ports = vec![
        ListeningPort {
            port: 53,
            address: String::from("127.0.0.53"),
            process: None,
            pid: None,
        },
        ListeningPort {
            port: 631,
            address: String::from("127.0.0.1"),
            process: None,
            pid: None,
        },
        ListeningPort {
            port: 3306,
            address: String::from("127.0.0.1"),
            process: None,
            pid: None,
        },
        ListeningPort {
            port: 4096,
            address: String::from("127.0.0.1"),
            process: Some(String::from("kilo")),
            pid: Some(200),
        },
        ListeningPort {
            port: 5355,
            address: String::from("0.0.0.0"),
            process: None,
            pid: None,
        },
        ListeningPort {
            port: 5432,
            address: String::from("127.0.0.1"),
            process: None,
            pid: None,
        },
    ];
    let mut app = App::new(status.clone(), 1);

    // Simulate launching a localhost:8080 server while Cremlyn is running
    status.listening_ports.push(ListeningPort {
        port: 8080,
        address: String::from("127.0.0.1"),
        process: Some(String::from("node")),
        pid: Some(9090),
    });
    app.update(status);

    // Must notify the user via toast
    let toast_msg = app.toast.as_ref().map(|t| t.message.as_str()).unwrap_or("");
    assert!(toast_msg.contains(":8080"));
    assert!(toast_msg.contains("opened"));

    // Must appear in DEV ENVIRONMENT even on compact 100x28 terminal with 7 total ports
    let backend = TestBackend::new(100, 28);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains(":8080"));
    assert!(rendered.contains("node"));
    Ok(())
}

#[test]
fn gpu_tab_renders_waveform_hardware_and_clients_cleanly() -> Result<(), Box<dyn std::error::Error>>
{
    use cremlyn_core::{GpuDisplayInfo, GpuProcessInfo};

    let mut app = App::new(sample_status(), 1);
    app.update_gpus(vec![GpuSnapshot {
        card_id: String::from("card1"),
        name: String::from("Intel TigerLake-LP GT2 [Iris Xe Graphics]"),
        vendor: String::from("Intel"),
        driver: String::from("i915"),
        pci_slot: Some(String::from("0000:00:02.0")),
        busy_percent: Some(24.5),
        cur_freq_mhz: Some(650),
        req_freq_mhz: Some(700),
        min_freq_mhz: Some(100),
        max_freq_mhz: Some(1300),
        vram_used_bytes: None,
        vram_total_bytes: None,
        temp_celsius: None,
        power_watts: None,
        runtime_status: Some(String::from("active")),
        throttle_reasons: Vec::new(),
        engines: vec![String::from("Render (rcs0)"), String::from("Video (vcs0)")],
        displays: vec![GpuDisplayInfo {
            connector: String::from("eDP-1"),
            connected: true,
            mode: Some(String::from("1920x1080")),
        }],
        processes: vec![GpuProcessInfo {
            pid: 4242,
            name: String::from("brave"),
            memory_bytes: 128 * 1024 * 1024,
            render_ns: 4_500_000_000,
        }],
    }]);
    app.right_tab = RightTab::Gpu;

    for (w, h) in [(180, 50), (120, 36), (80, 24)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend)?;
        terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
        let rendered: String = terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .map(|c| c.symbol())
            .collect();
        assert!(rendered.contains("GPU WAVEFORM"));
        assert!(rendered.contains("Iris Xe"));
        assert!(rendered.contains("GPU CLIENTS"));
        if w >= 120 {
            assert!(rendered.contains("brave"));
            assert!(rendered.contains("eDP-1"));
        }
    }
    Ok(())
}

#[test]
fn project_folder_grouping_skips_headers_and_enter_reopens_cached_sync()
-> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    app.workspace_roots = vec![PathBuf::from("/tmp/personal"), PathBuf::from("/tmp/work")];
    app.projects_loaded = true;
    app.projects = vec![
        ProjectInfo {
            name: String::from("Cremlyn"),
            path: PathBuf::from("/tmp/personal/Cremlyn"),
            stacks: vec![String::from("Rust")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 1,
            active_ports: Vec::new(),
            artifact_dirs: vec![String::from("target")],
        },
        ProjectInfo {
            name: String::from("hwp"),
            path: PathBuf::from("/tmp/work/hwp"),
            stacks: vec![String::from("PHP"), String::from("Container")],
            git_branch: Some(String::from("master")),
            git_dirty_count: 3,
            active_ports: Vec::new(),
            artifact_dirs: Vec::new(),
        },
    ];
    app.right_tab = RightTab::Projects;
    app.clamp_project_selection();

    // First selectable row skips header 0 and selects row 1 (`Cremlyn`)
    assert_eq!(
        app.selected_project().map(|p| p.name),
        Some(String::from("Cremlyn"))
    );
    // Moving down skips the `/tmp/work` header and lands on `hwp`
    app.move_project_selection(1);
    assert_eq!(
        app.selected_project().map(|p| p.name),
        Some(String::from("hwp"))
    );

    // Cache a sync report for `hwp`, then press Enter -> opens SyncDiff immediately!
    let hwp_path = PathBuf::from("/tmp/work/hwp");
    let cached_remote = ResolvedRemote {
        target: RemoteTarget {
            id: String::from("vscode:hwp"),
            name: String::from("HWP cPanel"),
            source: RemoteSource::VsCodeSftp,
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            port: 21,
            username: String::from("u"),
            remote_path: String::from("/"),
            local_path: Some(hwp_path.clone()),
            private_key_path: None,
            ignore_patterns: Vec::new(),
            has_saved_password: true,
            requires_password_prompt: false,
        },
        auth: RemoteAuth::default(),
    };
    let cached_report = SyncDiffReport {
        target_name: String::from("HWP cPanel"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/"),
        local_root: hwp_path.clone(),
        items: Vec::new(),
        remote_newer_count: 0,
        remote_new_count: 0,
        local_new_count: 0,
        local_newer_count: 0,
        unchanged_count: 42,
        remote_file_count: 42,
        upload_bytes: 0,
        pull_bytes: 0,
    };
    app.project_sync_cache
        .insert(hwp_path, (cached_remote, cached_report));

    let mut req_refresh = false;
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::SyncDiff { .. }));

    // Closing modal and moving back up to unsynced `Cremlyn` opens InspectProject on Enter
    app.overlay = Overlay::None;
    app.move_project_selection(-1);
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::InspectProject(_)));

    // Verify folder headers render cleanly
    app.overlay = Overlay::None;
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("◇ /tmp/personal"));
    assert!(rendered.contains("◇ /tmp/work"));
    Ok(())
}

#[test]
fn ai_chat_cursor_multiline_wrapping_and_no_badges() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    app.right_tab = RightTab::AiChat;
    let mut req_refresh = false;

    for ch in "helo world".chars() {
        handle_key(&mut app, None, KeyCode::Char(ch), &mut req_refresh);
    }
    // Move cursor left 7 positions to sit on 'o' in "helo", insert 'l' -> "hello world"
    for _ in 0..7 {
        handle_key(&mut app, None, KeyCode::Left, &mut req_refresh);
    }
    handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
    assert_eq!(app.chat_input, "hello world");

    // Move right 1 and Delete -> removes 'o' -> "hell world", then re-insert 'o'
    handle_key(&mut app, None, KeyCode::Right, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Backspace, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Char('o'), &mut req_refresh);
    assert_eq!(app.chat_input, "hello world");

    // Multi-line wrapping for a long prompt expands cleanly beyond 1 line
    let long_msg = "this is a much longer chat message that should automatically wrap across multiple lines in the prompt box";
    let (wrapped, cur_row) = layout_chat_input(long_msg, long_msg.len(), 24);
    assert!(wrapped.len() >= 4);
    assert_eq!(cur_row, wrapped.len() - 1);

    // Verify chat bubbles render cleanly without `YOU` or `AI` badges
    app.chat_input = long_msg.to_string();
    app.chat_cursor = 10;
    app.chat_messages = vec![
        ChatEntry {
            role: ChatRole::User,
            text: String::from("check my system"),
        },
        ChatEntry {
            role: ChatRole::Assistant,
            text: String::from("Everything looks healthy."),
        },
    ];

    let mut bubble_lines = Vec::new();
    push_user_bubble(&mut bubble_lines, "check my system", 60);
    push_ai_message(&mut bubble_lines, "Everything looks healthy.", 60, false);
    let bubble_text: String = bubble_lines
        .iter()
        .flat_map(|l| l.spans.iter().map(|s| s.content.as_ref()))
        .collect();
    assert!(!bubble_text.contains("YOU"));
    assert!(!bubble_text.contains(" AI "));

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("check my system"));
    assert!(rendered.contains("Everything looks healthy."));
    assert!(!rendered.contains(" YOU "));

    // Verify `/model` opens the interactive ModelPicker modal and selects cleanly on Enter
    app.chat_input = String::from("/model");
    app.chat_cursor = app.chat_input.len();
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::ModelPicker { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let model_modal: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(model_modal.contains("SELECT AI MODEL"));
    assert!(model_modal.contains("gemini-3.5-flash-lite"));
    assert!(!model_modal.contains("NVIDIA NIM"));
    assert!(!model_modal.contains("OpenRouter"));
    assert!(!model_modal.contains("AIHubMix"));
    handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::None));

    // Verify `/effort` opens EffortPicker and switches effort level on Enter
    app.chat_input = String::from("/effort");
    app.chat_cursor = app.chat_input.len();
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::EffortPicker { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let effort_modal: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(effort_modal.contains("REASONING EFFORT"));
    handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert_eq!(app.chat_effort, AiEffort::Medium);

    // Verify live dynamic progress text renders instead of hardcoded copy
    app.chat_thinking = true;
    app.chat_progress_text = String::from("Scanning your workspace projects & git status...");
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let live_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(live_rendered.contains("Scanning your workspace projects"));
    assert!(!live_rendered.contains("Running diagnostics & analyzing"));

    // Verify `/new` starts a brand-new conversation session cleanly
    let old_session = app.chat_session_id.clone();
    app.chat_thinking = false;
    app.chat_input = String::from("/new");
    app.chat_cursor = app.chat_input.len();
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert_ne!(app.chat_session_id, old_session);
    assert_eq!(app.chat_messages.len(), 1);
    assert!(app.chat_messages[0].text.contains("new conversation"));
    Ok(())
}

#[test]
fn git_sync_overlays_and_cached_reopen_render_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    use cremlyn_core::GitSyncItem;

    let mut app = App::new(sample_status(), 1);
    app.workspace_roots = vec![PathBuf::from("/tmp/personal")];
    app.projects_loaded = true;
    let repo_path = PathBuf::from("/tmp/personal/Cremlyn");
    app.projects = vec![ProjectInfo {
        name: String::from("Cremlyn"),
        path: repo_path.clone(),
        stacks: vec![String::from("Rust")],
        git_branch: Some(String::from("main")),
        git_dirty_count: 2,
        active_ports: Vec::new(),
        artifact_dirs: vec![String::from("target")],
    }];
    app.right_tab = RightTab::Projects;
    app.clamp_project_selection();

    let report = GitSyncReport {
        repo_name: String::from("Cremlyn"),
        local_root: repo_path.clone(),
        branch: String::from("main"),
        upstream: Some(String::from("origin/main")),
        remote_url: Some(String::from("https://github.com/example/cremlyn.git")),
        fetch_warning: None,
        ahead_commits: 1,
        behind_commits: 2,
        conflict_count: 1,
        remote_new_count: 1,
        remote_modified_count: 0,
        remote_deleted_count: 0,
        local_new_count: 1,
        local_modified_count: 1,
        local_deleted_count: 0,
        local_committed_count: 0,
        items: vec![
            GitSyncItem {
                relative_path: String::from("src/shared.rs"),
                kind: GitSyncItemKind::Conflict,
                detail: String::from("unstaged mod + remote · pull first"),
                local_changed_at: Some(1_700_000_002),
                upstream_changed_at: Some(1_700_000_012),
            },
            GitSyncItem {
                relative_path: String::from("docs/guide.md"),
                kind: GitSyncItemKind::RemoteNew,
                detail: String::from("incoming · pull"),
                local_changed_at: None,
                upstream_changed_at: None,
            },
            GitSyncItem {
                relative_path: String::from("src/new_file.rs"),
                kind: GitSyncItemKind::LocalNew,
                detail: String::from("untracked"),
                local_changed_at: Some(1_700_000_020),
                upstream_changed_at: None,
            },
            GitSyncItem {
                relative_path: String::from("src/main.rs"),
                kind: GitSyncItemKind::LocalModified,
                detail: String::from("unstaged mod"),
                local_changed_at: None,
                upstream_changed_at: None,
            },
        ],
    };
    app.project_git_badges
        .insert(repo_path.clone(), ProjectGitBadge::from_report(&report));
    app.project_git_cache
        .insert(repo_path.clone(), report.clone());
    app.project_last_sync
        .insert(repo_path.clone(), LastProjectSync::Git);

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;

    // Badge in GIT column shows conflict count
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let table_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(table_rendered.contains("!1 conf"));

    // Pressing Enter reopens cached GitSyncDiff modal
    let mut req_refresh = false;
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let diff_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(diff_rendered.contains("GIT SYNC"));
    assert!(diff_rendered.contains("CONFLICT"));
    assert!(diff_rendered.contains("PULL FIRST"));
    assert!(diff_rendered.contains("src/shared.rs"));
    assert!(diff_rendered.contains("LOC NEW"));
    assert!(diff_rendered.contains("LOC MOD"));

    assert!(diff_rendered.contains("2023-11-14 22:13:22 / 2023-11-14 22:13:32"));
    assert!(diff_rendered.contains("2023-11-14 22:13:40 / —"));

    let mut compact = ratatui::Terminal::new(TestBackend::new(80, 24))?;
    if let Overlay::GitSyncDiff { report, .. } = &mut app.overlay {
        for index in 0..25 {
            report.items.push(GitSyncItem {
                relative_path: format!("equal-{index:02}.rs"),
                kind: GitSyncItemKind::LocalCommitted,
                detail: String::from("committed"),
                local_changed_at: Some(1_700_000_000),
                upstream_changed_at: Some(1_700_000_000),
            });
        }
    }
    compact.draw(|frame| draw_dashboard(frame, &mut app))?;
    let render_compact = |term: &ratatui::Terminal<TestBackend>| -> String {
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    };
    assert!(render_compact(&compact).contains("UP  2023-11-14 22:13:32"));
    assert!(render_compact(&compact).contains("=   2023-11-14 22:13:20"));
    let thumb =
        |buffer: &ratatui::buffer::Buffer| (0..24).find(|&y| buffer[(77, y)].symbol() == "▐");
    let top = thumb(compact.backend().buffer()).ok_or("missing Git scrollbar")?;
    handle_key(&mut app, None, KeyCode::End, &mut req_refresh);
    compact.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert!(render_compact(&compact).contains("equal-24.rs"));
    assert!(thumb(compact.backend().buffer()).is_some_and(|y| y > top));
    if let Overlay::GitSyncDiff { report, state, .. } = &mut app.overlay {
        report.items.truncate(4);
        state.select(Some(0));
    }

    // Pressing `p` opens ConfirmGitPull, `Esc` returns to GitSyncDiff
    handle_key(&mut app, None, KeyCode::Char('p'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::ConfirmGitPull { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let pull_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(pull_rendered.contains("CONFIRM GIT PULL"));
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));

    // Verify Space toggles selection and `[c]` passes only selected dirty file to GitCommitInput
    // Row 2 is `src/new_file.rs` (`LocalNew`)
    handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Char(' '), &mut req_refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let sel_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(sel_rendered.contains("1 SELECTED"));
    assert!(sel_rendered.contains("[✓]"));

    handle_key(&mut app, None, KeyCode::Char('c'), &mut req_refresh);
    match &app.overlay {
        Overlay::GitCommitInput { selected_paths, .. } => {
            assert_eq!(selected_paths, &vec![String::from("src/new_file.rs")]);
        }
        other => return Err(format!("expected GitCommitInput, got {other:?}").into()),
    }
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);

    // Verify FileDiff overlay renders color-coded diff and Esc returns to GitSyncDiff
    let prev = app.overlay.clone();
    app.overlay = Overlay::FileDiff {
        title: String::from("src/shared.rs"),
        subtitle: String::from("git · origin/main"),
        lines: vec![
            String::from("--- a/src/shared.rs"),
            String::from("+++ b/src/shared.rs"),
            String::from("@@ -1 +1 @@"),
            String::from("-old line"),
            String::from("+new line"),
        ],
        scroll: 0,
        return_to: Box::new(prev),
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let fdiff_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(fdiff_rendered.contains("FILE DIFF"));
    assert!(fdiff_rendered.contains("+new line"));
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::GitSyncDiff { .. }));

    handle_key(&mut app, None, KeyCode::Char('u'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::ConfirmGitPush { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let push_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(push_rendered.contains("CONFIRM GIT PUSH"));
    assert!(push_rendered.contains("pull with [p] first"));
    Ok(())
}

#[test]
fn history_overlay_renders_vitals_sparklines_and_sync_activity_files()
-> Result<(), Box<dyn std::error::Error>> {
    let store = HistoryStore::open_in_memory()?;
    let st = sample_status();
    store.record_snapshot(&st, Some("event: high cpu (88%)"), 30)?;
    store.record_sync_activity(
        SyncActivityKind::RemotePull,
        "clloo_files",
        Path::new("/tmp/clloo_files"),
        "sftp://103.127.99.237/html/pro",
        "Pulled 2 file(s) (46.2 KiB)",
        &[
            String::from("backend/views/template/emailindex.php"),
            String::from("backend/config/main.php"),
        ],
        47_308,
    )?;

    let mut app = App::new(st, 1);
    app.right_tab = RightTab::Projects;
    let mut req_refresh = false;

    // Verify swapped GPU (2) and Projects (3) tab order + History (5) right beside AI Chat (4)
    handle_key(&mut app, Some(&store), KeyCode::Char('2'), &mut req_refresh);
    assert_eq!(app.right_tab, RightTab::Gpu);
    handle_key(&mut app, Some(&store), KeyCode::Char('3'), &mut req_refresh);
    assert_eq!(app.right_tab, RightTab::Projects);

    // Pressing `h` on Projects switches to `5 HISTORY` tab defaulting to Sync Log
    handle_key(&mut app, Some(&store), KeyCode::Char('h'), &mut req_refresh);
    assert_eq!(app.right_tab, RightTab::History);
    assert_eq!(app.history_tab, HistoryTab::SyncLog);
    assert!(app.tab_reveal_start.is_some());
    // Fast-forward past tab transition to inspect settled content
    app.tab_reveal_start = None;

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let sync_log_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(sync_log_rendered.contains("2 GPU"));
    assert!(sync_log_rendered.contains("3 PROJECTS"));
    assert!(sync_log_rendered.contains("5 HISTORY"));
    assert!(sync_log_rendered.contains("REM PULL"));
    assert!(sync_log_rendered.contains("clloo_files"));
    assert!(sync_log_rendered.contains("backend/views/template/emailindex.php"));
    assert!(sync_log_rendered.contains("feature hints & commands"));
    assert!(!sync_log_rendered.contains("inspect"));

    // Pressing `Right` switches to Vitals inside History tab, `w` cycles to 7d
    handle_key(&mut app, Some(&store), KeyCode::Right, &mut req_refresh);
    handle_key(&mut app, Some(&store), KeyCode::Char('w'), &mut req_refresh);
    assert_eq!(app.history_tab, HistoryTab::Vitals);
    assert_eq!(app.history_window, HistoryWindow::Days7);

    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let vitals_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(vitals_rendered.contains("7d"));
    assert!(vitals_rendered.contains("event: high cpu"));

    // Pressing `?` opens the commands & shortcuts overlay, `Esc` closes it
    handle_key(&mut app, Some(&store), KeyCode::Char('?'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::Help { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let help_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(help_rendered.contains("COMMANDS & SHORTCUTS"));
    assert!(help_rendered.contains("DEV PROJECTS (3)"));
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::None));
    Ok(())
}

#[test]
fn splash_screen_animates_fades_and_adapts_to_compact_sizes() -> Result<()> {
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;

    terminal.draw(|frame| draw_splash(frame, 0.15, 0.0, 2, false, None))?;
    let early: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(early.contains("CREMLYN OBSERVATORY"));
    assert!(early.contains("Linux System & Dev Workspace Observatory"));
    assert!(early.contains("Sampling live CPU & process deltas"));
    assert!(early.contains('░') || early.contains('▒') || early.contains('▓'));

    terminal.draw(|frame| draw_splash(frame, 1.0, 0.0, 48, true, Some("fedora-dev")))?;
    let settled: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(settled.contains("100%"));
    assert!(settled.contains("fedora-dev"));
    assert!(settled.contains("Entering Cremlyn dashboard"));
    assert!(!settled.contains("[any key] skip"));
    assert!(!settled.contains("[q] quit"));

    // At fade = 1.0 every cell dims cleanly to the CANVAS background color.
    terminal.draw(|frame| draw_splash(frame, 1.0, 1.0, 60, true, Some("fedora-dev")))?;
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .all(|c| c.fg == palette().canvas || c.symbol() == " ")
    );

    let compact_backend = TestBackend::new(50, 16);
    let mut compact_term = Terminal::new(compact_backend)?;
    compact_term.draw(|frame| draw_splash(frame, 0.7, 0.0, 10, true, Some("fedora-dev")))?;
    let compact: String = compact_term
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(compact.contains("C R E M L Y N"));
    Ok(())
}

#[test]
fn dashboard_pixel_entrance_reveals_cells_and_completes_cleanly() -> Result<()> {
    let mut app = App::new(sample_status(), 1);
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;

    // Mid-reveal frame draws pixelated transition glyphs across the dither frontier.
    terminal.draw(|frame| {
        draw_dashboard(frame, &mut app);
        let area = frame.area();
        apply_pixel_reveal(frame.buffer_mut(), area, 0.35);
    })?;
    let mid_symbols: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(mid_symbols.contains('░') || mid_symbols.contains('▒') || mid_symbols.contains('▓'));

    // Switching tabs schedules the tab-pane pixel transition while leaving left panes intact.
    app.switch_right_tab(RightTab::Gpu, None);
    assert!(app.tab_reveal_start.is_some());
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let tab_mid: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(tab_mid.contains("CREMLYN"));
    assert!(tab_mid.contains('░') || tab_mid.contains('▒') || tab_mid.contains('▓'));

    // Settled frame (progress >= 1.0) shows the full dashboard cleanly.
    app.tab_reveal_start = None;
    terminal.draw(|frame| {
        draw_dashboard(frame, &mut app);
        let area = frame.area();
        apply_pixel_reveal(frame.buffer_mut(), area, 1.0);
    })?;
    let settled: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(settled.contains("CREMLYN"));
    assert!(settled.contains("1 PROCESSES"));
    Ok(())
}

#[test]
fn command_palette_dev_ops_alerts_maintenance_and_history_bridge_work() -> Result<()> {
    let mut st = sample_status();
    st.cpu_usage_percent = 93.0;
    st.failed_user_units = vec![String::from("waybar.service")];
    st.containers = vec![cremlyn_core::ContainerInfo {
        name: String::from("fedora-dev"),
        status: String::from("Up 2 hours"),
        image: String::from("fedora-toolbox:44"),
        is_toolbox: true,
    }];

    let store = HistoryStore::open_in_memory()?;
    store.record_sync_activity_at(
        SyncActivityKind::RemotePull,
        "clloo_files",
        Path::new("/home/cee/Documents/clloo_files"),
        "sftp://103.127.99.237/html/pro",
        "Pulled 1 file (4.2 KiB)",
        &[String::from("backend/views/emailindex.php")],
        4_300,
        1_796_300_100,
    )?;
    store.record_sync_activity_at(
        SyncActivityKind::GitCommit,
        "Cremlyn",
        Path::new("/home/cee/Personal.Projects/Cremlyn"),
        "main",
        "update dashboard",
        &[String::from("crates/cremlyn-cli/src/tui.rs")],
        0,
        1_796_300_200,
    )?;

    let mut app = App::new(st, 1);
    let mut req_refresh = false;
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;

    // 1. Alert pill shows breached CPU% in top bar, and `[!]` opens Threshold Alerts with top offender.
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let top_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(top_rendered.contains("CPU 93%"));

    // 2. `:` opens Command Palette; typing `alerts` + Enter opens AlertsConfig.
    handle_key(&mut app, Some(&store), KeyCode::Char(':'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::CommandPalette { .. }));
    for ch in "alerts".chars() {
        handle_key(&mut app, Some(&store), KeyCode::Char(ch), &mut req_refresh);
    }
    handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::AlertsConfig { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let alerts_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(alerts_buf.contains("THRESHOLD ALERTS"));
    assert!(alerts_buf.contains("Desktop Notifications"));
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

    // 3. `o` opens Dev Services (failed unit, podman/toolbox container, listening port) + confirms kill.
    handle_key(&mut app, Some(&store), KeyCode::Char('o'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::DevOps { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let ops_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(ops_buf.contains("DEV SERVICES"));
    assert!(ops_buf.contains("waybar.service"));
    assert!(ops_buf.contains("fedora-dev"));
    handle_key(&mut app, Some(&store), KeyCode::Char('x'), &mut req_refresh);
    assert!(matches!(
        app.overlay,
        Overlay::DevOps {
            pending_confirm: Some(DevOpsAction::ResetFailedUnit(_)),
            ..
        }
    ));
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

    // 4. `M` opens Workstation Maintenance preview & `BloatCleaner` renders selective entries.
    handle_key(&mut app, Some(&store), KeyCode::Char('M'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::Maintenance { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let maint_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(maint_buf.contains("WORKSTATION MAINTENANCE"));
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

    let bloat_path = PathBuf::from("/tmp/demo/target");
    app.overlay = Overlay::BloatCleaner {
        scope_label: String::from("demo"),
        root: PathBuf::from("/tmp/demo"),
        scan: Some(BloatScan {
            root: PathBuf::from("/tmp/demo"),
            min_bytes: 0,
            entries: vec![cremlyn_core::BloatEntry {
                path: bloat_path.clone(),
                project: String::from("demo"),
                kind: cremlyn_core::BloatKind::RustTarget,
                size_bytes: 64 * 1024 * 1024,
                file_count: 120,
            }],
            total_bytes: 64 * 1024 * 1024,
        }),
        selected: [bloat_path].into_iter().collect(),
        state: TableState::default(),
        pending_confirm: false,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let bloat_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(bloat_buf.contains("BLOAT CLEANER"));
    assert!(bloat_buf.contains("Rust target"));
    handle_key(&mut app, Some(&store), KeyCode::Esc, &mut req_refresh);

    // 5. History `/` filtering narrows Sync Log by file path, and `Enter` hands event off to AI Chat.
    handle_key(&mut app, Some(&store), KeyCode::Char('5'), &mut req_refresh);
    app.tab_reveal_start = None;
    app.history_tab = HistoryTab::SyncLog;
    handle_key(&mut app, Some(&store), KeyCode::Char('/'), &mut req_refresh);
    for ch in "emailindex".chars() {
        handle_key(&mut app, Some(&store), KeyCode::Char(ch), &mut req_refresh);
    }
    handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
    assert_eq!(app.filtered_history_activities().len(), 1);
    assert_eq!(
        app.filtered_history_activities()[0].project_name,
        "clloo_files"
    );

    handle_key(&mut app, Some(&store), KeyCode::Enter, &mut req_refresh);
    assert_eq!(app.right_tab, RightTab::AiChat);
    assert!(
        app.chat_messages
            .iter()
            .any(|m| m.text.contains("clloo_files") || m.text.contains("API key"))
    );
    Ok(())
}

#[test]
fn bottleneck_radar_project_process_grouping_and_flight_recorder_work() -> Result<()> {
    let mut st = sample_status();
    st.top_memory_processes = vec![
        ProcessInfo {
            pid: 301,
            name: String::from("cargo"),
            memory_bytes: 256 * 1024 * 1024,
            cpu_usage_percent: 90.0,
            io_bytes_per_sec: 140 * 1024 * 1024,
            cwd: Some(String::from("/home/cee/Personal.Projects/Cremlyn")),
            is_d_state: false,
        },
        ProcessInfo {
            pid: 302,
            name: String::from("rustc"),
            memory_bytes: 512 * 1024 * 1024,
            cpu_usage_percent: 160.0,
            io_bytes_per_sec: 12 * 1024 * 1024,
            cwd: Some(String::from(
                "/home/cee/Personal.Projects/Cremlyn/crates/cremlyn-cli",
            )),
            is_d_state: false,
        },
        ProcessInfo {
            pid: 401,
            name: String::from("firefox"),
            memory_bytes: 900 * 1024 * 1024,
            cpu_usage_percent: 5.0,
            io_bytes_per_sec: 0,
            cwd: Some(String::from("/home/cee")),
            is_d_state: false,
        },
    ];

    let mut app = App::new(st.clone(), 1);
    app.projects = vec![ProjectInfo {
        name: String::from("Cremlyn"),
        path: PathBuf::from("/home/cee/Personal.Projects/Cremlyn"),
        stacks: vec![String::from("Rust")],
        git_branch: Some(String::from("main")),
        git_dirty_count: 1,
        active_ports: vec![],
        artifact_dirs: vec![String::from("target")],
    }];

    // Toggle project grouping `[t]` & Disk I/O sorting `[i]`
    let mut req_refresh = false;
    handle_key(&mut app, None, KeyCode::Char('t'), &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Char('i'), &mut req_refresh);
    assert!(app.group_processes);
    assert_eq!(app.sort_mode, SortMode::Io);

    let groups = app.grouped_processes();
    assert_eq!(groups[0].label, "Cremlyn");
    assert_eq!(groups[0].count, 2);
    assert!(groups[0].is_project);
    assert_eq!(groups[0].io_bytes_per_sec, 152 * 1024 * 1024);

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let grouped_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(grouped_buf.contains("sort: IO"));
    assert!(grouped_buf.contains("grouped [t]"));
    assert!(grouped_buf.contains("RADAR:"));
    assert!(grouped_buf.contains("Cremlyn"));

    // Inject an I/O stall tick -> captures Peak Flight Hitch, even after host calms down later!
    let mut spike = st.clone();
    spike.io_pressure = Some(MemoryPressure {
        some_avg10: 38.0,
        some_avg60: 15.0,
        full_avg10: 6.0,
    });
    spike.top_memory_processes = app.status.top_memory_processes.clone();
    app.update(spike);
    assert!(app.peak_flight.is_some());

    // Host recovers afterwards, yet Flight Recorder `[F]` preserves the captured peak hitch!
    app.update(st);
    handle_key(&mut app, None, KeyCode::Char('F'), &mut req_refresh);
    assert!(matches!(
        app.overlay,
        Overlay::FlightRecorder {
            show_peak: true,
            ..
        }
    ));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let flight_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(flight_buf.contains("FLIGHT RECORDER"));
    assert!(flight_buf.contains("PEAK HITCH"));
    assert!(flight_buf.contains("DISK I/O STALL"));
    assert!(flight_buf.contains("Cremlyn"));

    // `Enter` in Flight Recorder hands the captured hitch frame straight to AI Chat!
    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert_eq!(app.right_tab, RightTab::AiChat);
    assert!(!app.chat_messages.is_empty());
    Ok(())
}

#[test]
fn visual_smoothing_heatmap_dual_spark_overlay_unfold_and_reactive_glow() -> Result<()> {
    let mut st = sample_status();
    st.cpu_usage_percent = 18.0;
    st.per_core_usage = vec![15.0, 20.0, 12.0, 18.0];
    st.net_traffic = Some(NetTrafficRate {
        interface: String::from("enp0s3"),
        rx_bytes_per_sec: 120_000,
        tx_bytes_per_sec: 48_000,
        total_rx_bytes: 5_000_000,
        total_tx_bytes: 2_000_000,
    });

    let mut app = App::new(st.clone(), 1);
    app.workspace_roots.clear();
    app.projects_loaded = true;

    // 1. Metric jump triggers eased interpolation + peak-hold trail when core drops back down.
    let mut jump = st.clone();
    jump.cpu_usage_percent = 94.0;
    jump.per_core_usage = vec![92.0, 25.0, 15.0, 20.0];
    jump.failed_user_units = vec![String::from("broken.service")];
    app.update(jump);
    app.step_visuals();
    assert!(app.disp_cpu > 25.0 && app.disp_cpu < 94.0);
    assert!(app.disp_cores[0] > 20.0 && app.disp_cores[0] < 92.0);
    assert_eq!(app.net_history.back().copied(), Some(120_000));
    assert_eq!(app.net_tx_history.back().copied(), Some(48_000));

    // Let disp_cores[0] climb near peak, then drop target -> core_peaks[0] leaves peak-hold marker.
    for _ in 0..8 {
        app.step_visuals();
    }
    let peak_before_drop = app.core_peaks[0];
    let mut cooldown = st.clone();
    cooldown.cpu_usage_percent = 24.0;
    cooldown.per_core_usage = vec![18.0, 20.0, 12.0, 18.0];
    app.update(cooldown);
    for _ in 0..6 {
        app.step_visuals();
    }
    assert!(app.core_peaks[0] > app.disp_cores[0] + 4.0);
    assert!(peak_before_drop >= app.core_peaks[0]);
    let peak_spans = core_bar_spans(app.disp_cores[0], app.core_peaks[0], 12);
    assert!(peak_spans.iter().any(|s| s.content == "│"));

    // 2. Reactive border accent pulses away from default calm BORDER under failure/load.
    let reactive_line: String = peak_spans.iter().map(|s| s.content.as_ref()).collect();
    assert!(reactive_line.contains('│'));
    let mut anomaly = st.clone();
    anomaly.cpu_usage_percent = 95.0;
    anomaly.failed_user_units = vec![String::from("broken.service")];
    anomaly.per_core_usage = (0..16).map(|i| ((i * 6 + 10) % 98) as f32).collect();
    let mut hi_app = App::new(anomaly, 1);
    hi_app.workspace_roots.clear();
    hi_app.projects_loaded = true;
    hi_app.ui_phase = 2;

    // 3. 16-core workstation renders full 16 cores in compact heatmap + dual RX/TX sparklines.
    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    let buf_str: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(buf_str.contains("C15"));
    assert!(buf_str.contains("TRAFFIC"));
    // Calm outer top-right clock text still present alongside reactive CORAL/AMBER borders.
    let has_reactive_border = terminal.backend().buffer().content().iter().any(|c| {
        matches!(c.fg, Color::Rgb(r, _, _) if r > 80) && (c.symbol() == "╭" || c.symbol() == "─")
    });
    assert!(has_reactive_border);

    // 4. Overlay pixel-unfold animates modal region cleanly while keeping outer canvas/dashboard intact.
    let bg = terminal.backend().buffer().clone();
    hi_app.overlay = Overlay::Help { scroll: 0 };
    terminal.draw(|frame| {
        let area = frame.area();
        draw_dashboard(frame, &mut hi_app);
        apply_overlay_pixel_reveal(frame.buffer_mut(), &bg, area, 0.35);
    })?;
    let mid_overlay: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        mid_overlay.contains('◈')
            || mid_overlay.contains('▓')
            || mid_overlay.contains('▒')
            || mid_overlay.contains('░')
    );
    assert!(mid_overlay.contains("CREMLYN"));

    terminal.draw(|frame| {
        let area = frame.area();
        draw_dashboard(frame, &mut hi_app);
        apply_overlay_pixel_reveal(frame.buffer_mut(), &bg, area, 1.0);
    })?;
    let final_overlay: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(final_overlay.contains("COMMANDS & SHORTCUTS"));

    // 5. Closing an overlay captures modal cells and dissolves inward cleanly.
    hi_app.animations_enabled = true;
    hi_app.refresh_animations();
    hi_app.overlay_reveal_start = None;
    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    assert!(!hi_app.last_overlay_cells.is_empty());

    hi_app.overlay = Overlay::None;
    hi_app.refresh_animations();
    assert!(hi_app.overlay_close_progress().is_some());
    let captured = hi_app.last_overlay_cells.clone();
    hi_app.overlay_close_start = None;

    terminal.draw(|frame| {
        let area = frame.area();
        draw_dashboard(frame, &mut hi_app);
        apply_overlay_pixel_dissolve(frame.buffer_mut(), &captured, area, 0.45);
    })?;
    let mid_close: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(
        mid_close.contains('◈')
            || mid_close.contains('▓')
            || mid_close.contains('▒')
            || mid_close.contains('░')
    );
    assert!(mid_close.contains("CREMLYN"));

    terminal.draw(|frame| {
        let area = frame.area();
        draw_dashboard(frame, &mut hi_app);
        apply_overlay_pixel_dissolve(frame.buffer_mut(), &captured, area, 1.0);
    })?;
    let done_close: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(!done_close.contains("COMMANDS & SHORTCUTS"));
    assert!(done_close.contains("C15"));

    // 6. Pressing Esc on main dashboard opens the Horizontal Row Pause Menu -> Settings / Help / Quit.
    let mut req_refresh = false;
    assert!(matches!(hi_app.overlay, Overlay::None));
    assert!(!handle_key(
        &mut hi_app,
        None,
        KeyCode::Esc,
        &mut req_refresh
    ));
    assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));

    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    let menu_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(menu_buf.contains("▄▀▀"));
    assert!(menu_buf.contains("█▄█"));
    assert!(menu_buf.contains("▄▀▄"));
    assert!(!menu_buf.contains("preferences · refresh"));
    assert!(menu_buf.contains("Esc resume"));

    // Vertical Down moves to HELP & SHORTCUTS, Up back to Settings.
    handle_key(&mut hi_app, None, KeyCode::Down, &mut req_refresh);
    assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 1 }));
    handle_key(&mut hi_app, None, KeyCode::Up, &mut req_refresh);
    assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));
    handle_key(&mut hi_app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(
        hi_app.overlay,
        Overlay::Settings {
            tab: SettingsTab::General,
            selected_row: 0,
            ..
        }
    ));
    let prev_speed = hi_app.speed_idx;
    handle_key(&mut hi_app, None, KeyCode::Right, &mut req_refresh);
    assert_ne!(hi_app.speed_idx, prev_speed);
    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    let settings_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(settings_buf.contains("SECTIONS"));
    assert!(settings_buf.contains("GENERAL PREFERENCES"));
    assert!(settings_buf.contains("1 GENERAL"));
    assert!(settings_buf.contains("2 APPEARANCE"));

    // Switch to Appearance tab, preview Wine & Sand live, and verify Esc reverts cleanly.
    handle_key(&mut hi_app, None, KeyCode::Tab, &mut req_refresh);
    assert!(matches!(
        hi_app.overlay,
        Overlay::Settings {
            tab: SettingsTab::Appearance,
            ..
        }
    ));
    handle_key(&mut hi_app, None, KeyCode::Down, &mut req_refresh);
    assert_eq!(active_theme(), ThemeId::WineSand);
    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    let appearance_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(appearance_buf.contains("COLOR THEMES (14)"));
    assert!(appearance_buf.contains("WINE & SAND"));
    assert!(appearance_buf.contains("#7F011F"));
    assert!(appearance_buf.contains("#F5EBD0"));
    assert!(appearance_buf.contains("PREVIEW"));
    assert!(
        terminal
            .backend()
            .buffer()
            .content()
            .iter()
            .any(|c| c.bg == ThemeId::WineSand.palette().canvas)
    );
    assert!(ThemeId::from_slug("espresso-mango") == ThemeId::EspressoMango);
    assert!(ThemeId::from_slug("rainbow") == ThemeId::PrismRainbow);

    // Animated Prism Rainbow spans full R/G/B spectrum hues across borders & gauges (not monochrome purple).
    set_active_theme(ThemeId::PrismRainbow);
    hi_app.overlay = Overlay::None;
    hi_app.ui_phase = 5;
    terminal.draw(|frame| draw_dashboard(frame, &mut hi_app))?;
    let mut has_red = false;
    let mut has_green = false;
    let mut has_blue = false;
    for c in terminal.backend().buffer().content() {
        if c.symbol() == "─"
            && let Color::Rgb(r, g, b) = c.fg
        {
            if r > 200 && g < 150 {
                has_red = true;
            }
            if g > 200 && b < 160 {
                has_green = true;
            }
            if b > 200 && r < 150 {
                has_blue = true;
            }
        }
    }
    assert!(has_red && has_green && has_blue);
    set_active_theme(ThemeId::CremlynForest);

    handle_key(&mut hi_app, None, KeyCode::Esc, &mut req_refresh);
    assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 0 }));
    assert_eq!(active_theme(), ThemeId::CremlynForest);

    // Pressing Up wraps cleanly to QUIT and Enter signals exit.
    handle_key(&mut hi_app, None, KeyCode::Up, &mut req_refresh);
    assert!(matches!(hi_app.overlay, Overlay::PauseMenu { selected: 2 }));
    assert!(handle_key(
        &mut hi_app,
        None,
        KeyCode::Enter,
        &mut req_refresh
    ));

    Ok(())
}

#[test]
fn projects_localhost_runner_handles_laravel_yii2_and_one_tap_lifecycle() -> Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("cremlyn-localhost-tui-{nanos}"));
    let laravel_dir = root.join("app-laravel");
    let yii2_dir = root.join("yii2-portal");
    std::fs::create_dir_all(yii2_dir.join("frontend/web"))?;
    std::fs::create_dir_all(yii2_dir.join("backend/web"))?;
    std::fs::create_dir_all(&laravel_dir)?;
    std::fs::write(laravel_dir.join("artisan"), "#!/usr/bin/env php\n")?;
    std::fs::write(
        laravel_dir.join("composer.json"),
        r#"{"require":{"laravel/framework":"^11.0"}}"#,
    )?;
    std::fs::write(yii2_dir.join("yii"), "#!/usr/bin/env php\n")?;
    std::fs::write(
        yii2_dir.join("composer.json"),
        r#"{"require":{"yiisoft/yii2":"^2.0"}}"#,
    )?;

    let mut app = App::new(sample_status(), 2);
    app.right_tab = RightTab::Projects;
    app.workspace_roots = vec![root.clone()];
    app.projects_loaded = true;
    app.projects = vec![
        ProjectInfo {
            name: String::from("app-laravel"),
            path: laravel_dir.clone(),
            stacks: vec![String::from("Laravel"), String::from("PHP")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 0,
            active_ports: Vec::new(),
            artifact_dirs: Vec::new(),
        },
        ProjectInfo {
            name: String::from("yii2-portal"),
            path: yii2_dir.clone(),
            stacks: vec![String::from("Yii"), String::from("PHP")],
            git_branch: Some(String::from("main")),
            git_dirty_count: 0,
            active_ports: Vec::new(),
            artifact_dirs: Vec::new(),
        },
    ];
    app.clamp_project_selection();

    let backend = ratatui::backend::TestBackend::new(130, 36);
    let mut terminal = ratatui::Terminal::new(backend)?;
    let mut req_refresh = false;

    // Open Localhost overlay for Laravel project via `l`
    handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::Localhost { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered_laravel: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered_laravel.contains("LOCALHOST · app-laravel"));
    assert!(rendered_laravel.contains("Laravel Artisan Serve"));
    assert!(rendered_laravel.contains("php artisan serve"));

    // Enter custom command editor via `e`, verify box renders, then cancel with Esc.
    handle_key(&mut app, None, KeyCode::Char('e'), &mut req_refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered_edit: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered_edit.contains("CUSTOM COMMAND"));
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::None));

    // Move to Yii2 project and verify frontend/backend presets render cleanly.
    handle_key(&mut app, None, KeyCode::Down, &mut req_refresh);
    handle_key(&mut app, None, KeyCode::Char('l'), &mut req_refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered_yii: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered_yii.contains("Yii2 Advanced Frontend"));
    assert!(rendered_yii.contains("Yii2 Advanced Backend"));
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);

    // Bind a safe long-running test command in-memory to exercise one-tap `L` start & stop.
    app.localhost_profiles.insert(
        yii2_dir.clone(),
        SavedLocalhostProfile {
            label: String::from("Test Sleeper"),
            program: String::from("sleep"),
            args: vec![String::from("30")],
            port: Some(8088),
            working_dir: None,
        },
    );
    handle_key(&mut app, None, KeyCode::Char('L'), &mut req_refresh);
    assert!(app.dev_servers.contains_key(&yii2_dir));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered_live: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered_live.contains(":8088"));

    // Pressing `L` again stops the server and cleans up.
    handle_key(&mut app, None, KeyCode::Char('L'), &mut req_refresh);
    assert!(!app.dev_servers.contains_key(&yii2_dir));
    app.stop_all_dev_servers();
    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn projects_tab_separates_database_config_panel_and_editor_modal() -> Result<()> {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let root = std::env::temp_dir().join(format!("cremlyn-db-tui-{nanos}"));
    let proj_dir = root.join("api-app");
    std::fs::create_dir_all(&proj_dir)?;
    std::fs::write(
        proj_dir.join(".env"),
        "DB_CONNECTION=pgsql\nDB_HOST=127.0.0.1\nDB_PORT=5432\nDB_DATABASE=clloo_db\nDB_USERNAME=postgres\nDB_PASSWORD=hiddenpw\n",
    )?;

    let mut app = App::new(sample_status(), 2);
    app.right_tab = RightTab::Projects;
    app.workspace_roots = vec![root.clone()];
    app.projects_loaded = true;
    app.projects = vec![ProjectInfo {
        name: String::from("api-app"),
        path: proj_dir.clone(),
        stacks: vec![String::from("Laravel"), String::from("PHP")],
        git_branch: Some(String::from("main")),
        git_dirty_count: 0,
        active_ports: Vec::new(),
        artifact_dirs: Vec::new(),
    }];
    if let Some(detected) = detect_project_db_config(&proj_dir) {
        app.project_dbs.insert(proj_dir.clone(), detected);
    }
    app.clamp_project_selection();

    let backend = ratatui::backend::TestBackend::new(130, 36);
    let mut terminal = ratatui::Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("DEV PROJECTS"));
    assert!(rendered.contains("DATABASE CONFIGURATION"));
    assert!(rendered.contains("PostgreSQL"));
    assert!(rendered.contains("clloo_db"));
    assert!(rendered.contains("set (masked)"));
    assert!(!rendered.contains("hiddenpw"));

    let mut req_refresh = false;
    handle_key(&mut app, None, KeyCode::Char('d'), &mut req_refresh);
    assert!(matches!(app.overlay, Overlay::DatabaseConfig { .. }));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let modal_rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(modal_rendered.contains("DATABASE CONFIG · api-app"));
    assert!(modal_rendered.contains("ENGINE"));
    assert!(modal_rendered.contains("HOST"));

    // Cycling engine on row 0 switches PostgreSQL -> MySQL and updates port 5432 -> 3306.
    handle_key(&mut app, None, KeyCode::Right, &mut req_refresh);
    if let Overlay::DatabaseConfig { ref config, .. } = app.overlay {
        assert_eq!(config.engine, "MySQL");
        assert_eq!(config.port, Some(3306));
    } else {
        return Err(anyhow::anyhow!("expected DatabaseConfig overlay"));
    }

    // Pressing `w` opens confirmation prompt rather than writing `.env` immediately.
    handle_key(&mut app, None, KeyCode::Char('w'), &mut req_refresh);
    assert!(matches!(
        app.overlay,
        Overlay::DatabaseConfig {
            pending_env_confirm: true,
            ..
        }
    ));

    let _ = std::fs::remove_dir_all(&root);
    Ok(())
}

#[test]
fn settings_ai_keys_overlay_and_clean_model_picker_work() -> Result<()> {
    let mut app = App::new(sample_status(), 2);
    app.right_tab = RightTab::AiChat;
    let backend = ratatui::backend::TestBackend::new(120, 34);
    let mut terminal = ratatui::Terminal::new(backend)?;
    let mut req_refresh = false;

    // 1. `/model` picker stays clean (only 4 Gemini presets; no unconfigured OpenAI/Claude/DeepSeek dummy list)
    app.open_model_picker();
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let picker_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(picker_buf.contains("gemini-3.5-flash-lite"));
    assert!(!picker_buf.contains("claude-sonnet-4-20250514"));
    assert!(!picker_buf.contains("deepseek-reasoner"));

    // 2. Settings General has `AI Providers & API Keys` row (`row 5`) opening `Overlay::AiKeys`
    app.overlay = Overlay::Settings {
        tab: SettingsTab::General,
        selected_row: 5,
        theme_idx: 0,
    };
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let settings_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(settings_buf.contains("AI Providers & API Keys"));

    handle_key(&mut app, None, KeyCode::Enter, &mut req_refresh);
    assert!(matches!(
        app.overlay,
        Overlay::AiKeys {
            return_to_settings: true,
            ..
        }
    ));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let keys_buf: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(keys_buf.contains("AI Providers & API Keys"));
    assert!(keys_buf.contains("Google Gemini"));
    assert!(keys_buf.contains("OpenAI ChatGPT"));
    assert!(keys_buf.contains("Anthropic Claude"));
    assert!(keys_buf.contains("DeepSeek"));

    // Pressing Esc closes AiKeys back to Settings General
    handle_key(&mut app, None, KeyCode::Esc, &mut req_refresh);
    assert!(matches!(
        app.overlay,
        Overlay::Settings {
            tab: SettingsTab::General,
            selected_row: 5,
            ..
        }
    ));
    Ok(())
}

#[test]
fn sync_diff_filter_cycles_and_matches_item_kinds() {
    assert_eq!(SyncDiffFilter::All.next(), SyncDiffFilter::PullFirst);
    assert_eq!(SyncDiffFilter::PullFirst.next(), SyncDiffFilter::ServerOnly);
    assert_eq!(SyncDiffFilter::ServerOnly.next(), SyncDiffFilter::ToUpload);
    assert_eq!(SyncDiffFilter::ToUpload.next(), SyncDiffFilter::All);

    assert_eq!(SyncDiffFilter::All.label(), "ALL");
    assert_eq!(SyncDiffFilter::PullFirst.label(), "PULL FIRST");
    assert_eq!(SyncDiffFilter::ServerOnly.label(), "SRV ONLY");
    assert_eq!(SyncDiffFilter::ToUpload.label(), "TO UPLOAD");

    assert!(SyncDiffFilter::All.matches(SyncItemKind::RemoteNewer));
    assert!(SyncDiffFilter::All.matches(SyncItemKind::RemoteNew));
    assert!(SyncDiffFilter::All.matches(SyncItemKind::LocalNew));
    assert!(SyncDiffFilter::All.matches(SyncItemKind::LocalNewer));

    // Conflicts only: a newer remote copy is the only thing that must be pulled first.
    assert!(SyncDiffFilter::PullFirst.matches(SyncItemKind::RemoteNewer));
    assert!(!SyncDiffFilter::PullFirst.matches(SyncItemKind::RemoteNew));
    assert!(!SyncDiffFilter::PullFirst.matches(SyncItemKind::LocalNew));

    // Legacy server-only files, so they no longer block an upload.
    assert!(SyncDiffFilter::ServerOnly.matches(SyncItemKind::RemoteNew));
    assert!(!SyncDiffFilter::ServerOnly.matches(SyncItemKind::RemoteNewer));

    assert!(SyncDiffFilter::ToUpload.matches(SyncItemKind::LocalNew));
    assert!(SyncDiffFilter::ToUpload.matches(SyncItemKind::LocalNewer));
    assert!(!SyncDiffFilter::ToUpload.matches(SyncItemKind::RemoteNew));
}

#[test]
fn sync_diff_filter_indices_follow_the_active_filter() {
    let report = SyncDiffReport {
        target_name: String::from("mpsi"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/html"),
        local_root: PathBuf::from("/tmp/demo"),
        items: vec![
            test_sync_item("srv-mod.php", SyncItemKind::RemoteNewer),
            test_sync_item("srv-new.php", SyncItemKind::RemoteNew),
            test_sync_item("loc-new.php", SyncItemKind::LocalNew),
            test_sync_item("loc-mod.php", SyncItemKind::LocalNewer),
        ],
        remote_newer_count: 1,
        remote_new_count: 1,
        local_new_count: 1,
        local_newer_count: 1,
        unchanged_count: 4,
        remote_file_count: 958,
        upload_bytes: 2_048,
        pull_bytes: 4_096,
    };

    assert_eq!(
        filtered_sync_indices(&report, SyncDiffFilter::All),
        vec![0, 1, 2, 3]
    );
    assert_eq!(
        filtered_sync_indices(&report, SyncDiffFilter::PullFirst),
        vec![0]
    );
    assert_eq!(
        filtered_sync_indices(&report, SyncDiffFilter::ServerOnly),
        vec![1]
    );
    assert_eq!(
        filtered_sync_indices(&report, SyncDiffFilter::ToUpload),
        vec![2, 3]
    );
}

fn test_sync_item(path: &str, kind: SyncItemKind) -> SyncItem {
    SyncItem {
        relative_path: String::from(path),
        kind,
        local_size: Some(1_024),
        remote_size: Some(2_048),
        local_mtime: None,
        remote_mtime: None,
    }
}

#[test]
fn background_verification_only_removes_unchanged_unselected_files()
-> Result<(), Box<dyn std::error::Error>> {
    let root = std::env::temp_dir().join(format!("cremlyn-verify-ui-{}", std::process::id()));
    std::fs::create_dir_all(&root)?;
    for name in ["same", "different", "selected"] {
        std::fs::write(root.join(name), b"same")?;
    }
    let mut items = Vec::new();
    for name in ["same", "different", "selected"] {
        let mut item = test_sync_item(name, SyncItemKind::RemoteNewer);
        item.local_size = Some(4);
        item.remote_size = Some(4);
        item.local_mtime = Some(
            std::fs::metadata(root.join(name))?
                .modified()?
                .duration_since(std::time::UNIX_EPOCH)?
                .as_secs() as i64,
        );
        items.push(item);
    }
    let report = SyncDiffReport {
        target_name: "test".into(),
        protocol: RemoteProtocol::Sftp,
        host: "test".into(),
        remote_path: "/".into(),
        local_root: root.clone(),
        items: items.clone(),
        remote_newer_count: 3,
        remote_new_count: 0,
        local_new_count: 0,
        local_newer_count: 0,
        unchanged_count: 0,
        remote_file_count: 3,
        upload_bytes: 0,
        pull_bytes: 12,
    };
    let remote = ResolvedRemote {
        target: RemoteTarget {
            id: "test".into(),
            name: "test".into(),
            source: RemoteSource::VsCodeSftp,
            protocol: RemoteProtocol::Sftp,
            host: "test".into(),
            port: 22,
            username: "test".into(),
            remote_path: "/".into(),
            local_path: None,
            private_key_path: None,
            ignore_patterns: vec![],
            has_saved_password: false,
            requires_password_prompt: false,
        },
        auth: RemoteAuth::default(),
    };
    let mut app = App::new(sample_status(), 1);
    let (tx, rx) = mpsc::channel();
    app.sync_verify_rx = Some(rx);
    app.overlay = Overlay::SyncDiff {
        project_path: root.clone(),
        remote,
        report,
        selected: ["selected".to_string()].into_iter().collect(),
        filter: SyncDiffFilter::All,
        state: TableState::default(),
    };
    tx.send(SyncVerification {
        project_path: root.clone(),
        items,
        identical: ["same".to_string(), "selected".to_string()]
            .into_iter()
            .collect(),
        done: 3,
        total: 3,
        cache_error: None,
    })?;
    assert!(app.poll_sync_verification());
    if let Overlay::SyncDiff {
        report, selected, ..
    } = &app.overlay
    {
        assert_eq!(report.items.len(), 2);
        assert!(
            report
                .items
                .iter()
                .any(|item| item.relative_path == "different")
        );
        assert!(
            report
                .items
                .iter()
                .any(|item| item.relative_path == "selected")
        );
        assert!(selected.contains("selected"));
        assert_eq!(report.unchanged_count, 1);
    } else {
        panic!("sync overlay unexpectedly closed");
    }
    std::fs::remove_dir_all(root)?;
    Ok(())
}

#[test]
fn scoped_sync_report_honours_filter_and_selection() {
    let report = SyncDiffReport {
        target_name: String::from("mpsi"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/html"),
        local_root: PathBuf::from("/tmp/demo"),
        items: vec![
            test_sync_item("srv-mod.php", SyncItemKind::RemoteNewer),
            test_sync_item("legacy1.jpg", SyncItemKind::RemoteNew),
            test_sync_item("legacy2.jpg", SyncItemKind::RemoteNew),
            test_sync_item("loc-mod.php", SyncItemKind::LocalNewer),
        ],
        remote_newer_count: 1,
        remote_new_count: 2,
        local_new_count: 0,
        local_newer_count: 1,
        unchanged_count: 950,
        remote_file_count: 958,
        upload_bytes: 1_024,
        pull_bytes: 3_072,
    };

    // Unfiltered + no selection: everything pending stays in scope (legacy behaviour).
    let all = filtered_sync_indices(&report, SyncDiffFilter::All);
    let scoped = scoped_sync_report(&report, &all, &HashSet::new());
    assert_eq!(scoped.pending_pull_count(), 3);
    assert_eq!(scoped.pending_upload_count(), 1);

    // `PULL FIRST` alone must scope a pull to the one genuine conflict, not the 2 legacy files.
    let pull_first = filtered_sync_indices(&report, SyncDiffFilter::PullFirst);
    let scoped = scoped_sync_report(&report, &pull_first, &HashSet::new());
    assert_eq!(scoped.pending_pull_count(), 1);
    assert_eq!(scoped.items.len(), 1);
    assert_eq!(scoped.items[0].relative_path, "srv-mod.php");
    assert_eq!(scoped.pending_upload_count(), 0);

    // `SRV ONLY` scopes a pull to legacy server files only, leaving uploads untouched.
    let srv_only = filtered_sync_indices(&report, SyncDiffFilter::ServerOnly);
    let scoped = scoped_sync_report(&report, &srv_only, &HashSet::new());
    assert_eq!(scoped.pending_pull_count(), 2);
    assert_eq!(scoped.pending_upload_count(), 0);

    // An explicit selection can never escape the active filter.
    let mut selected = HashSet::new();
    selected.insert(String::from("loc-mod.php"));
    let pull_first = filtered_sync_indices(&report, SyncDiffFilter::PullFirst);
    let scoped = scoped_sync_report(&report, &pull_first, &selected);
    assert!(scoped.items.is_empty());

    // Under `TO UPLOAD`, the selected local file is the one in scope.
    let to_upload = filtered_sync_indices(&report, SyncDiffFilter::ToUpload);
    let scoped = scoped_sync_report(&report, &to_upload, &selected);
    assert_eq!(scoped.pending_upload_count(), 1);
    assert_eq!(scoped.items[0].relative_path, "loc-mod.php");
}

#[test]
fn sync_diff_overlay_renders_only_filtered_rows() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    let project_path = PathBuf::from("/tmp/demo");
    let report = SyncDiffReport {
        target_name: String::from("mpsi"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/html"),
        local_root: project_path.clone(),
        items: vec![
            test_sync_item("colleague.php", SyncItemKind::RemoteNewer),
            test_sync_item("legacy-power-tool.jpg", SyncItemKind::RemoteNew),
        ],
        remote_newer_count: 1,
        remote_new_count: 1,
        local_new_count: 0,
        local_newer_count: 0,
        unchanged_count: 956,
        remote_file_count: 958,
        upload_bytes: 0,
        pull_bytes: 2_048,
    };
    let remote = ResolvedRemote {
        target: RemoteTarget {
            id: String::from("vscode:mpsi"),
            name: String::from("mpsi"),
            source: RemoteSource::VsCodeSftp,
            protocol: RemoteProtocol::Ftp,
            host: String::from("example.com"),
            port: 21,
            username: String::from("u1"),
            remote_path: String::from("/html"),
            local_path: Some(project_path.clone()),
            private_key_path: None,
            ignore_patterns: Vec::new(),
            has_saved_password: true,
            requires_password_prompt: false,
        },
        auth: RemoteAuth::default(),
    };
    app.project_sync_cache
        .insert(project_path.clone(), (remote.clone(), report.clone()));

    let mut state = TableState::default();
    state.select(Some(0));
    app.overlay = Overlay::SyncDiff {
        project_path: project_path.clone(),
        remote,
        report: report.clone(),
        selected: HashSet::new(),
        filter: SyncDiffFilter::PullFirst,
        state,
    };

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    // The chip advertises the active filter and the conflict row is visible...
    assert!(rendered.contains("PULL FIRST"));
    assert!(rendered.contains("colleague.php"));
    // ...while the 958 legacy server-only files stay out of the way.
    assert!(!rendered.contains("legacy-power-tool.jpg"));
    // ...and the FILTER line explains what is being hidden instead of silently dropping rows.
    assert!(rendered.contains("FILTER"));
    assert!(rendered.contains("showing 1/2"), "{rendered}");
    assert!(rendered.contains("1 hidden"), "{rendered}");
    Ok(())
}

#[test]
fn default_sync_filter_keeps_legacy_server_only_rows_out_of_the_way() {
    // Reproduces the mpsi project: 344 legacy server-only files (JSON/cPanel assets, uploads)
    // alongside 70 real local changes and no server conflict. The overlay must open on
    // TO UPLOAD, not on a wall of SRV NEW rows the user cannot act on.
    let mut report = SyncDiffReport {
        target_name: String::from("mpsi"),
        protocol: RemoteProtocol::Ftp,
        host: String::from("example.com"),
        remote_path: String::from("/html"),
        local_root: PathBuf::from("/tmp/demo"),
        items: Vec::new(),
        remote_newer_count: 0,
        remote_new_count: 344,
        local_new_count: 1,
        local_newer_count: 69,
        unchanged_count: 545,
        remote_file_count: 958,
        upload_bytes: 1_024,
        pull_bytes: 0,
    };
    assert_eq!(default_sync_filter(&report), SyncDiffFilter::ToUpload);

    // A genuine conflict always wins: show everything, the user must see it.
    report.remote_newer_count = 2;
    assert_eq!(default_sync_filter(&report), SyncDiffFilter::All);

    // Nothing to push and no conflict: there is nothing to hide.
    report.remote_newer_count = 0;
    report.local_new_count = 0;
    report.local_newer_count = 0;
    assert_eq!(default_sync_filter(&report), SyncDiffFilter::All);
}

#[test]
fn sync_footer_fit_drops_low_priority_hints_first() {
    // Display order, with a drop priority (0 = never drop).
    let chips = vec![
        (String::from("[Space] pick"), 4u8),
        (String::from("[a] all"), 5u8),
        (String::from("[f] TO UPLOAD"), 0u8),
        (String::from("[d] diff"), 3u8),
        (String::from("[i] ignore"), 2u8),
        (String::from("[p] pull (344)"), 0u8),
        (String::from("[u] upload (70)"), 0u8),
        (String::from("[r] recheck"), 1u8),
        (String::from("[Esc]"), 0u8),
    ];
    // Roomy popup: every chip is shown in display order.
    assert_eq!(
        fit_sync_footer(&chips, 200),
        chips
            .iter()
            .map(|(t, _)| t.as_str())
            .collect::<Vec<_>>()
            .join(" · ")
    );

    // Real popup width (94 cols minus borders/spaces): filler hints go, keepers stay.
    let fitted = fit_sync_footer(&chips, 88);
    assert!(
        fitted.chars().count() <= 88,
        "got {} chars: {fitted}",
        fitted.chars().count()
    );
    assert!(fitted.contains("[f] TO UPLOAD"), "{fitted}");
    assert!(fitted.contains("[p] pull (344)"), "{fitted}");
    assert!(fitted.contains("[u] upload (70)"), "{fitted}");
    assert!(fitted.contains("[Esc]"), "{fitted}");
    // The first things to go are the least useful hints.
    assert!(!fitted.contains("[a] all"), "{fitted}");

    // Never panics or returns an empty line, even with an impossible budget.
    assert!(fit_sync_footer(&chips, 1).contains("[Esc]"));
    assert_eq!(fit_sync_footer(&[], 40), "");
}

#[test]
fn sync_errors_overlay_lists_every_failed_file() -> Result<(), Box<dyn std::error::Error>> {
    let mut app = App::new(sample_status(), 1);
    let mut state = TableState::default();
    state.select(Some(0));
    app.overlay = Overlay::SyncErrors {
        project_path: PathBuf::from("/tmp/demo"),
        target_name: String::from("mpsi"),
        errors: vec![
            String::from("images/old1.jpg: download failed (connection reset)"),
            String::from("assets/app.js: remote cwd failed"),
        ],
        state,
    };

    let backend = TestBackend::new(120, 36);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let rendered: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|c| c.symbol())
        .collect();
    assert!(rendered.contains("SYNC ERRORS"));
    assert!(rendered.contains("images/old1.jpg"));
    assert!(rendered.contains("assets/app.js"));
    Ok(())
}

#[test]
fn fresh_chat_opens_provider_setup_and_masks_custom_key() -> Result<()> {
    let mut app = App::new(sample_status(), 2);
    app.right_tab = RightTab::AiChat;
    app.chat_has_key = false;
    let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 24))?;
    let mut refresh = false;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let text = |term: &ratatui::Terminal<TestBackend>| -> String {
        term.backend()
            .buffer()
            .content()
            .iter()
            .map(|cell| cell.symbol())
            .collect()
    };
    assert!(text(&terminal).contains("Set up API key"));
    handle_key(&mut app, None, KeyCode::Enter, &mut refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert!(text(&terminal).contains("Add custom provider"));
    handle_key(&mut app, None, KeyCode::End, &mut refresh);
    handle_key(&mut app, None, KeyCode::Enter, &mut refresh);
    for _ in 0..3 {
        handle_key(&mut app, None, KeyCode::Tab, &mut refresh);
    }
    for ch in "private-test-token".chars() {
        handle_key(&mut app, None, KeyCode::Char(ch), &mut refresh);
    }
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert!(text(&terminal).contains("••••"));
    assert!(!text(&terminal).contains("private-test-token"));
    for _ in 0..2 {
        handle_key(&mut app, None, KeyCode::Esc, &mut refresh);
    }
    assert!(matches!(app.overlay, Overlay::None));
    assert_eq!(app.right_tab, RightTab::AiChat);

    app.chat_input = String::from("Keep this question");
    handle_key(&mut app, None, KeyCode::Enter, &mut refresh);
    assert!(matches!(app.overlay, Overlay::AiKeys { .. }));
    assert_eq!(app.chat_input, "Keep this question");
    handle_key(&mut app, None, KeyCode::Esc, &mut refresh);
    app.chat_has_key = true;
    app.chat_input = String::from("/providers");
    handle_key(&mut app, None, KeyCode::Enter, &mut refresh);
    assert!(matches!(app.overlay, Overlay::AiKeys { .. }));
    Ok(())
}

#[test]
fn server_sync_shows_compact_dates_and_tracks_the_filtered_viewport() -> Result<()> {
    let mut app = App::new(sample_status(), 1);
    let project_path = PathBuf::from("/tmp/cremlyn-sync-indicator");
    let mut items: Vec<_> = (0..30)
        .map(|index| test_sync_item(&format!("file-{index:02}.txt"), SyncItemKind::LocalNewer))
        .collect();
    for item in &mut items {
        item.local_mtime = Some(1_700_000_000);
        item.remote_mtime = Some(1_699_999_999);
    }
    items[5].kind = SyncItemKind::RemoteNewer;
    items[5].remote_mtime = Some(1_700_000_010);
    let report = SyncDiffReport {
        target_name: String::from("test"),
        protocol: RemoteProtocol::Sftp,
        host: String::from("example.com"),
        remote_path: String::from("/test"),
        local_root: project_path.clone(),
        items,
        remote_new_count: 0,
        remote_newer_count: 1,
        local_new_count: 0,
        local_newer_count: 29,
        unchanged_count: 0,
        remote_file_count: 30,
        upload_bytes: 0,
        pull_bytes: 0,
    };
    let remote = ResolvedRemote {
        target: RemoteTarget {
            id: String::from("test"),
            name: String::from("test"),
            source: RemoteSource::VsCodeSftp,
            protocol: RemoteProtocol::Sftp,
            host: String::from("example.com"),
            port: 22,
            username: String::from("test"),
            remote_path: String::from("/test"),
            local_path: None,
            private_key_path: None,
            ignore_patterns: Vec::new(),
            has_saved_password: false,
            requires_password_prompt: false,
        },
        auth: RemoteAuth::default(),
    };
    app.overlay = Overlay::SyncDiff {
        project_path,
        remote,
        report,
        selected: HashSet::new(),
        filter: SyncDiffFilter::All,
        state: TableState::default().with_selected(0),
    };
    let mut terminal = ratatui::Terminal::new(TestBackend::new(80, 24))?;
    let mut refresh = false;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let buffer = terminal.backend().buffer();
    let text: String = buffer.content().iter().map(|cell| cell.symbol()).collect();
    assert!(text.contains("LOC 2023-11-14 22:13:20"));
    assert!(text.contains("SRV 2023-11-14 22:13:30"));
    let thumb =
        |buffer: &ratatui::buffer::Buffer| (0..24).find(|&y| buffer[(77, y)].symbol() == "▐");
    let top = thumb(buffer).ok_or_else(|| anyhow::anyhow!("scroll thumb missing"))?;
    handle_key(&mut app, None, KeyCode::End, &mut refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert!(thumb(terminal.backend().buffer()).is_some_and(|y| y > top));
    handle_key(&mut app, None, KeyCode::Char('f'), &mut refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert_eq!(thumb(terminal.backend().buffer()), None);
    handle_key(&mut app, None, KeyCode::Char(' '), &mut refresh);
    assert!(matches!(&app.overlay, Overlay::SyncDiff { selected, .. }
        if selected.len() == 1 && selected.contains("file-05.txt")));
    Ok(())
}

#[test]
fn pending_reply_stays_in_its_conversation() {
    let mut app = App::new(sample_status(), 2);
    app.chat_thinking = true;
    app.chat_session_id = String::from("original-pending-thread");
    let original = app.chat_session_id.clone();
    app.chat_input = String::from("/new");
    app.submit_chat_input(None);
    assert_eq!(app.chat_session_id, original);
    assert!(app.chat_thinking);
}

#[test]
fn provider_editor_resolves_a_gateway_base_for_responses() -> Result<()> {
    let mut app = App::new(sample_status(), 1);
    app.right_tab = RightTab::AiChat;
    app.open_ai_keys_overlay(false);
    let mut refresh = false;
    for code in [KeyCode::End, KeyCode::Enter, KeyCode::Tab] {
        handle_key(&mut app, None, code, &mut refresh);
    }
    for ch in "https://example.com/gateway/v1".chars() {
        handle_key(&mut app, None, KeyCode::Char(ch), &mut refresh);
    }
    handle_key(&mut app, None, KeyCode::F(5), &mut refresh);
    let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let text = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(text.contains("https://example.com/gateway/v1/responses"));
    Ok(())
}

#[test]
fn workspace_chat_remembers_the_focused_path_and_clears_attachments_on_resume() -> Result<()> {
    let root = std::env::temp_dir().join(format!("cremlyn-chat-focus-{}", std::process::id()));
    std::fs::create_dir_all(root.join("src"))?;
    let result = (|| {
        std::fs::write(root.join("src/AGENTS.md"), "Scoped test instruction")?;
        std::fs::write(root.join("src/main.rs"), "fn main() {}")?;
        let mut app = App::new(sample_status(), 1);
        super::chat_workspace::open_project(&mut app, root.clone());
        let store = HistoryStore::open_in_memory()?;
        store.record_chat_message("older", "user", "earlier prompt", None, None)?;
        assert_eq!(app.right_tab, RightTab::AiChat);
        app.chat_input = String::from("/context src/main.rs");
        app.submit_chat_input(Some(&store));
        assert_eq!(
            app.chat_active_path,
            Some(root.join("src/main.rs").canonicalize()?)
        );
        assert!(
            app.chat_messages
                .iter()
                .any(|row| row.text.contains("src/AGENTS.md"))
        );
        app.chat_input = String::from("/attach src/main.rs");
        app.submit_chat_input(Some(&store));
        assert_eq!(app.chat_attachments.items().len(), 1);
        app.chat_input = String::from("/history");
        app.submit_chat_input(Some(&store));
        handle_key(&mut app, Some(&store), KeyCode::Enter, &mut false);
        assert_eq!(app.chat_session_id, "older");
        assert!(app.chat_active_path.is_none());
        assert!(app.chat_attachments.items().is_empty());
        Ok(())
    })();
    std::fs::remove_dir_all(root)?;
    result
}

#[test]
fn chat_send_failure_is_visible_and_keeps_the_draft() -> Result<()> {
    let store = HistoryStore::open_in_memory()?;
    let mut app = App::new(sample_status(), 1);
    app.right_tab = RightTab::AiChat;
    app.chat_has_key = true;
    store.bind_chat_session(
        &app.chat_session_id,
        None,
        &cremlyn_core::ai::session::ProviderSelection::Builtin {
            model: String::from("a-different-provider-model"),
        },
    )?;
    app.chat_input = String::from("hello");
    let mut refresh = false;
    handle_key(&mut app, Some(&store), KeyCode::Enter, &mut refresh);
    assert_eq!(app.chat_input, "hello");
    assert!(app.chat_turn.is_none());

    let mut terminal = Terminal::new(TestBackend::new(120, 32))?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("Could not send"));
    assert!(screen.contains("hello"));
    Ok(())
}

#[test]
fn shortcuts_wrap_and_scroll_at_normal_terminal_sizes() -> Result<()> {
    let mut app = App::new(sample_status(), 1);
    let mut refresh = false;
    handle_key(&mut app, None, KeyCode::F(1), &mut refresh);

    let mut terminal = Terminal::new(TestBackend::new(80, 24))?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    assert!(matches!(app.overlay, Overlay::Help { scroll: 0 }));
    handle_key(&mut app, None, KeyCode::End, &mut refresh);
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(matches!(app.overlay, Overlay::Help { scroll } if scroll > 0));
    assert!(
        screen.contains("/delegate /children /stop-child  Run and inspect read-only child tasks")
    );
    assert!(screen.contains("Browse saved threads"));
    handle_key(&mut app, None, KeyCode::Home, &mut refresh);
    assert!(matches!(app.overlay, Overlay::Help { scroll: 0 }));

    let mut terminal = Terminal::new(TestBackend::new(120, 34))?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let screen = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect::<String>();
    assert!(screen.contains("TABS & GLOBAL"));
    assert!(screen.contains("DEV PROJECTS (3)"));
    assert!(screen.contains("Space pick · a all · f filter"));
    Ok(())
}

#[test]
fn sync_log_mouse_wheel_scrolls_the_hovered_pane() -> Result<()> {
    use crossterm::event::{KeyModifiers, MouseEvent, MouseEventKind};

    let store = HistoryStore::open_in_memory()?;
    for (project, files) in [
        ("older", vec![String::from("older-file")]),
        (
            "newer",
            (1..=24).map(|n| format!("newer-file-{n:02}")).collect(),
        ),
    ] {
        store.record_sync_activity(
            SyncActivityKind::RemotePull,
            project,
            Path::new("/tmp/project"),
            "fixture",
            "fixture files",
            &files,
            0,
        )?;
    }
    let mut app = App::new(sample_status(), 1);
    let mut refresh = false;
    handle_key(&mut app, Some(&store), KeyCode::Char('5'), &mut refresh);
    handle_key(&mut app, Some(&store), KeyCode::Right, &mut refresh);
    app.tab_reveal_start = None;
    let mut terminal = Terminal::new(TestBackend::new(120, 32))?;
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let [events, files] = app.history_sync_panes;
    let mouse = |area: ratatui::layout::Rect, kind| MouseEvent {
        kind,
        column: area.x + 1,
        row: area.y + 1,
        modifiers: KeyModifiers::NONE,
    };
    let wheel_down = mouse(files, MouseEventKind::ScrollDown);
    assert!(app.handle_history_mouse(wheel_down));
    assert_eq!(app.history_file_scroll, 1);
    assert_eq!(app.history_sync_state.selected(), Some(0));
    terminal.draw(|frame| draw_dashboard(frame, &mut app))?;
    let screen: String = terminal
        .backend()
        .buffer()
        .content()
        .iter()
        .map(|cell| cell.symbol())
        .collect();
    assert!(screen.contains("newer-file-02"));
    assert!(screen.contains(&format!("2–{}/24", files.height)));
    assert!(!screen.contains("newer-file-01"));
    for _ in 0..40 {
        assert!(app.handle_history_mouse(wheel_down));
    }
    assert_eq!(app.history_file_scroll, 24 - usize::from(files.height - 1));
    assert_eq!(app.history_sync_state.selected(), Some(0));
    let previous_offset = app.history_file_scroll;
    assert!(app.handle_history_mouse(mouse(files, MouseEventKind::ScrollUp)));
    assert_eq!(app.history_file_scroll, previous_offset - 1);

    assert!(app.handle_history_mouse(mouse(events, MouseEventKind::ScrollDown)));
    assert_eq!(app.history_sync_state.selected(), Some(1));
    assert_eq!(app.history_file_scroll, 0);
    assert!(app.handle_history_mouse(wheel_down));
    assert_eq!(app.history_sync_state.selected(), Some(1));
    assert_eq!(app.history_file_scroll, 0);

    app.overlay = Overlay::Help { scroll: 0 };
    assert!(!app.handle_history_mouse(mouse(events, MouseEventKind::ScrollUp)));
    assert_eq!(app.history_sync_state.selected(), Some(1));
    Ok(())
}
