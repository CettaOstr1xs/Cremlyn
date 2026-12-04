//! End-to-end smoke tests for the `cremlyn` CLI binary.

use std::process::Command;

#[test]
fn help_flag_lists_status_and_refresh() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .arg("--help")
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("cremlyn"));
    assert!(stdout.contains("status"));
    assert!(stdout.contains("refresh"));
    assert!(stdout.contains("bloat"));
    assert!(stdout.contains("env"));
    assert!(stdout.contains("sync"));
    assert!(stdout.contains("snapshot"));
    assert!(stdout.contains("history"));
    assert!(stdout.contains("timer"));
    assert!(stdout.contains("ask"));
    Ok(())
}

#[test]
fn status_json_emits_extended_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["status", "--json"])
        .output()?;

    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(value.get("hostname").and_then(|v| v.as_str()).is_some());
    assert!(value.get("cpu_count").and_then(|v| v.as_u64()).is_some());
    assert!(value.get("load_average").is_some());
    assert!(value.pointer("/memory/cached_bytes").is_some());
    assert!(value.pointer("/memory/available_bytes").is_some());
    assert!(
        value
            .get("listening_ports")
            .and_then(|v| v.as_array())
            .is_some()
    );
    assert!(value.get("containers").and_then(|v| v.as_array()).is_some());
    assert!(
        value
            .get("failed_user_units")
            .and_then(|v| v.as_array())
            .is_some()
    );
    assert!(
        value
            .get("top_memory_processes")
            .and_then(|v| v.as_array())
            .is_some()
    );
    Ok(())
}

#[test]
fn bare_cremlyn_defaults_to_status_dashboard() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn")).output()?;
    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("CREMLYN"));
    assert!(stdout.contains("SYSTEM VITALS"));
    assert!(stdout.contains("DEV ENVIRONMENT"));
    assert!(!stdout.contains('\x1b'));

    let json_out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .arg("--json")
        .output()?;
    assert!(json_out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&json_out.stdout)?;
    assert!(value.get("hostname").is_some());
    Ok(())
}

#[test]
fn status_non_tty_renders_structured_panel_without_ansi() -> Result<(), Box<dyn std::error::Error>>
{
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .arg("status")
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("SYSTEM OBSERVATORY"));
    assert!(stdout.contains("SYSTEM VITALS"));
    assert!(stdout.contains("RAM"));
    assert!(!stdout.contains('\x1b'));
    Ok(())
}

#[test]
fn refresh_dry_run_json_respects_ram_elevation_flag() -> Result<(), Box<dyn std::error::Error>> {
    let safe = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["refresh", "--dry-run", "--json"])
        .output()?;
    assert!(safe.status.success());
    let safe_val: serde_json::Value = serde_json::from_slice(&safe.stdout)?;
    assert_eq!(
        safe_val.get("requires_elevation").and_then(|v| v.as_bool()),
        Some(false)
    );

    let ram = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["refresh", "--ram", "--dry-run", "--json"])
        .output()?;
    assert!(ram.status.success());
    let ram_val: serde_json::Value = serde_json::from_slice(&ram.stdout)?;
    assert_eq!(
        ram_val.get("requires_elevation").and_then(|v| v.as_bool()),
        Some(true)
    );
    Ok(())
}

#[test]
fn bloat_scans_and_cleans_temp_workspace_with_yes() -> Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("cremlyn-cli-bloat-{}", std::process::id()));
    let proj = temp.join("sample-node");
    std::fs::create_dir_all(proj.join("node_modules/pkg"))?;
    std::fs::write(proj.join("package.json"), "{}")?;
    std::fs::write(proj.join("node_modules/pkg/data.bin"), [42u8; 4096])?;

    let scan = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["bloat", "--min-mb", "0", "--json"])
        .arg(&temp)
        .output()?;
    assert!(scan.status.success());
    let scan_val: serde_json::Value = serde_json::from_slice(&scan.stdout)?;
    assert_eq!(
        scan_val
            .get("entries")
            .and_then(|e| e.as_array())
            .map(Vec::len),
        Some(1)
    );

    let clean = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["bloat", "--min-mb", "0", "--clean", "--yes", "--json"])
        .arg(&temp)
        .output()?;
    assert!(clean.status.success());
    let clean_val: serde_json::Value = serde_json::from_slice(&clean.stdout)?;
    assert_eq!(
        clean_val.get("removed_dirs").and_then(|v| v.as_u64()),
        Some(1)
    );
    assert!(!proj.join("node_modules").exists());
    assert!(proj.join("package.json").is_file());

    std::fs::remove_dir_all(&temp)?;
    Ok(())
}

#[test]
fn snapshot_and_history_persist_to_isolated_sqlite_db() -> Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("cremlyn-cli-db-{}", std::process::id()));
    let db_path = temp.join("test.db");

    let snap = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["snapshot", "--note", "smoke baseline", "--json", "--db"])
        .arg(&db_path)
        .output()?;
    assert!(snap.status.success());
    let snap_val: serde_json::Value = serde_json::from_slice(&snap.stdout)?;
    assert_eq!(
        snap_val.pointer("/snapshot/note").and_then(|v| v.as_str()),
        Some("smoke baseline")
    );

    let hist = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["history", "--since", "24h", "--json", "--db"])
        .arg(&db_path)
        .output()?;
    assert!(hist.status.success());
    let hist_val: serde_json::Value = serde_json::from_slice(&hist.stdout)?;
    assert_eq!(
        hist_val
            .pointer("/summary/sample_count")
            .and_then(|v| v.as_u64()),
        Some(1)
    );

    let hist_human = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["history", "--since", "24h", "--db"])
        .arg(&db_path)
        .output()?;
    assert!(hist_human.status.success());
    let text = String::from_utf8(hist_human.stdout)?;
    assert!(text.contains("OBSERVATORY HISTORY"));
    assert!(text.contains("smoke baseline"));
    assert!(!text.contains('\x1b'));

    let timer = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["timer", "status", "--json"])
        .output()?;
    assert!(timer.status.success());
    let timer_val: serde_json::Value = serde_json::from_slice(&timer.stdout)?;
    assert!(
        timer_val
            .get("installed")
            .and_then(|v| v.as_bool())
            .is_some()
    );

    std::fs::remove_dir_all(&temp)?;
    Ok(())
}

#[test]
fn ask_preview_outputs_redacted_telemetry_offline() -> Result<(), Box<dyn std::error::Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["ask", "--preview", "--json"])
        .output()?;
    assert!(out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    let text = val.get("text").and_then(|v| v.as_str()).unwrap_or("");
    assert!(text.contains("CPU:"));
    assert!(text.contains("RAM:"));
    assert!(val.get("redactions").and_then(|v| v.as_u64()).is_some());
    Ok(())
}

#[test]
fn env_scans_temp_workspace_json_and_human() -> Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("cremlyn-cli-env-{}", std::process::id()));
    let rust_proj = temp.join("cremlyn-demo");
    std::fs::create_dir_all(rust_proj.join("target"))?;
    std::fs::write(rust_proj.join("Cargo.toml"), "[package]\nname = \"demo\"\n")?;

    let json_out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["env", "--json"])
        .arg(&temp)
        .output()?;
    assert!(json_out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&json_out.stdout)?;
    assert_eq!(
        val.pointer("/projects/0/name").and_then(|v| v.as_str()),
        Some("cremlyn-demo")
    );
    assert_eq!(
        val.pointer("/projects/0/stacks/0").and_then(|v| v.as_str()),
        Some("Rust")
    );

    let human_out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .arg("env")
        .arg(&temp)
        .output()?;
    assert!(human_out.status.success());
    let text = String::from_utf8(human_out.stdout)?;
    assert!(text.contains("DEV WORKSPACE"));
    assert!(text.contains("cremlyn-demo"));
    assert!(text.contains("Rust"));
    assert!(!text.contains('\x1b'));

    std::fs::remove_dir_all(&temp)?;
    Ok(())
}

#[test]
fn sync_sites_outputs_valid_json_without_passwords() -> Result<(), Box<dyn std::error::Error>> {
    let out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["sync", "sites", "--json"])
        .output()?;
    assert!(out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert!(val.is_array());
    let raw = String::from_utf8(out.stdout)?;
    assert!(!raw.contains("\"password\""));
    Ok(())
}

#[test]
fn sync_git_outputs_valid_json_and_human_for_temp_repo() -> Result<(), Box<dyn std::error::Error>> {
    let temp = std::env::temp_dir().join(format!("cremlyn-cli-git-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&temp);
    std::fs::create_dir_all(&temp)?;

    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&temp)
            .args(["init"])
            .status()?
            .success()
    );
    std::fs::write(temp.join("untracked.txt"), "hello\n")?;

    let json_out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["sync", "git", "--json"])
        .arg(&temp)
        .output()?;
    assert!(json_out.status.success());
    let val: serde_json::Value = serde_json::from_slice(&json_out.stdout)?;
    assert_eq!(val.get("local_new_count").and_then(|v| v.as_u64()), Some(1));
    assert_eq!(
        val.pointer("/items/0/relative_path")
            .and_then(|v| v.as_str()),
        Some("untracked.txt")
    );

    let human_out = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["sync", "git"])
        .arg(&temp)
        .output()?;
    assert!(human_out.status.success());
    let text = String::from_utf8(human_out.stdout)?;
    assert!(text.contains("GIT SYNC DIFF"));
    assert!(text.contains("untracked.txt"));
    assert!(!text.contains('\x1b'));

    std::fs::remove_dir_all(&temp)?;
    Ok(())
}
