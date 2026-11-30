//! End-to-end smoke tests for the `cremlyn` CLI binary.

use std::process::Command;

#[test]
fn help_flag_exits_cleanly() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .arg("--help")
        .output()?;

    assert!(output.status.success());
    let stdout = String::from_utf8(output.stdout)?;
    assert!(stdout.contains("cremlyn"));
    assert!(stdout.contains("status"));
    Ok(())
}

#[test]
fn status_json_emits_valid_snapshot() -> Result<(), Box<dyn std::error::Error>> {
    let output = Command::new(env!("CARGO_BIN_EXE_cremlyn"))
        .args(["status", "--json"])
        .output()?;

    assert!(output.status.success());
    let value: serde_json::Value = serde_json::from_slice(&output.stdout)?;
    assert!(value.get("hostname").and_then(|v| v.as_str()).is_some());
    assert!(value.get("cpu_count").and_then(|v| v.as_u64()).is_some());
    assert!(value.get("memory").is_some());
    Ok(())
}
