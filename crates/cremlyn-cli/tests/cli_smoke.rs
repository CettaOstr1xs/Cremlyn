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

struct AiCliFixture(std::path::PathBuf);

impl AiCliFixture {
    fn new() -> std::io::Result<Self> {
        let root = std::env::temp_dir().join(cremlyn_core::new_chat_session_id("cremlyn-cli-test"));
        std::fs::create_dir(&root)?;
        Ok(Self(root))
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_cremlyn"));
        command
            .env("XDG_CONFIG_HOME", self.0.join("config"))
            .env("XDG_DATA_HOME", self.0.join("data"))
            .env("HOME", &self.0)
            .env_remove("CREMLYN_AI_MODEL")
            .env_remove("CREMLYN_GEMINI_MODEL");
        for key in [
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "OPENAI_API_KEY",
            "CHATGPT_API_KEY",
            "ANTHROPIC_API_KEY",
            "CLAUDE_API_KEY",
            "DEEPSEEK_API_KEY",
        ] {
            command.env_remove(key);
        }
        command
    }

    fn store(&self) -> Result<cremlyn_core::HistoryStore, cremlyn_core::CremlynError> {
        cremlyn_core::HistoryStore::open(&self.0.join("data/cremlyn/cremlyn.db"))
    }
}

impl Drop for AiCliFixture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn ask_rejects_empty_stdin_unknown_session_and_conflicting_output()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = AiCliFixture::new()?;
    let empty = fixture
        .command()
        .args(["ask", "--stdin", "--events", "jsonl"])
        .output()?;
    assert_eq!(empty.status.code(), Some(1));
    assert!(empty.stdout.is_empty());
    assert!(String::from_utf8(empty.stderr)?.contains("AI prompt is empty"));

    let unknown = fixture
        .command()
        .args(["ask", "--resume", "unknown"])
        .output()?;
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8(unknown.stderr)?.contains("unknown AI session"));

    let unknown = fixture
        .command()
        .args(["ask", "--provider", "unknown", "hello"])
        .output()?;
    assert_eq!(unknown.status.code(), Some(1));
    assert!(String::from_utf8(unknown.stderr)?.contains("unknown AI provider"));

    let conflict = fixture
        .command()
        .args(["ask", "--json", "--events", "jsonl"])
        .output()?;
    assert_eq!(conflict.status.code(), Some(2));

    let no_workspace = fixture
        .command()
        .args([
            "ask",
            "--mode",
            "chat",
            "--model",
            "gemini",
            "--workspace",
            ".",
            "hello",
        ])
        .output()?;
    assert_eq!(no_workspace.status.code(), Some(1));
    assert!(String::from_utf8(no_workspace.stderr)?.contains("--workspace requires"));
    Ok(())
}

#[test]
fn ask_blocks_protected_attachments_and_lists_legacy_sessions()
-> Result<(), Box<dyn std::error::Error>> {
    let fixture = AiCliFixture::new()?;
    let secret = fixture.0.join(".env");
    std::fs::write(&secret, "API_KEY=fixture-secret")?;
    let output = fixture
        .command()
        .args(["ask", "--model", "gemini", "--attach"])
        .arg(&secret)
        .arg("hello")
        .output()?;
    assert_eq!(output.status.code(), Some(1));
    assert!(!String::from_utf8(output.stderr)?.contains("fixture-secret"));

    fixture.store()?.record_chat_message(
        "older-session",
        "user",
        "Earlier question",
        None,
        None,
    )?;
    let sessions = fixture.command().args(["sessions", "--json"]).output()?;
    assert!(sessions.status.success());
    let data: serde_json::Value = serde_json::from_slice(&sessions.stdout)?;
    assert_eq!(
        data.pointer("/0/session_id")
            .and_then(serde_json::Value::as_str),
        Some("older-session")
    );
    assert_eq!(
        data.pointer("/0/title").and_then(serde_json::Value::as_str),
        Some("Earlier question")
    );

    let resume = fixture
        .command()
        .args(["ask", "--resume", "older-session", "hello"])
        .output()?;
    assert_eq!(resume.status.code(), Some(1));
    assert!(String::from_utf8(resume.stderr)?.contains("legacy session has no saved provider"));
    Ok(())
}

#[test]
fn ctrl_c_cancels_ask_while_stdin_is_open() -> Result<(), Box<dyn std::error::Error>> {
    use std::process::Stdio;
    use std::thread;
    use std::time::{Duration, Instant};

    let fixture = AiCliFixture::new()?;
    let mut child = fixture
        .command()
        .args(["ask", "--stdin"])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let result = (|| -> Result<(), Box<dyn std::error::Error>> {
        let proc_status = format!("/proc/{}/status", child.id());
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            let status = std::fs::read_to_string(&proc_status)?;
            let handler = status
                .lines()
                .find_map(|line| line.strip_prefix("SigCgt:"))
                .and_then(|mask| u64::from_str_radix(mask.trim(), 16).ok());
            if handler.is_some_and(|mask| mask & (1 << 1) != 0) {
                break;
            }
            if Instant::now() >= deadline {
                return Err("SIGINT handler was not installed".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            Command::new("/usr/bin/kill")
                .args(["-INT", &child.id().to_string()])
                .status()?
                .success()
        );
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait()? {
                assert_eq!(status.code(), Some(130));
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("CLI did not exit after SIGINT".into())
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

mod ask_loopback {
    use super::AiCliFixture;
    use serde_json::{Value, json};
    use std::io::{self, BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::process::Stdio;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    type MockServer = JoinHandle<io::Result<Vec<(String, Value)>>>;
    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn configure_provider(root: &AiCliFixture, address: &str) -> io::Result<()> {
        let config = root.0.join("config/cremlyn");
        std::fs::create_dir_all(&config)?;
        std::fs::write(
            config.join("custom-ai-providers.json"),
            serde_json::to_vec(&json!({
                "version": 1, "next_id": 2, "selected": null, "profiles": [{
                    "id":"custom-fixture", "name":"Fixture provider", "endpoint":format!("http://{address}/gateway/v1"),
                    "model":"fixture-model", "key":null, "route":{"kind":"api_base", "protocol":"chat_completions"}
                }]
            }))?,
        )
    }

    fn mock_server(
        root: &AiCliFixture,
        replies: &[(&str, &'static str)],
    ) -> io::Result<MockServer> {
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        listener.set_nonblocking(true)?;
        configure_provider(root, &listener.local_addr()?.to_string())?;
        let replies: Vec<_> = replies
            .iter()
            .map(|(body, kind)| ((*body).to_owned(), *kind))
            .collect();
        Ok(thread::spawn(move || {
            let mut requests = Vec::new();
            for (body, kind) in replies {
                let deadline = Instant::now() + Duration::from_secs(5);
                let mut peer = loop {
                    match listener.accept() {
                        Ok((peer, _)) => break peer,
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            thread::sleep(Duration::from_millis(10));
                        }
                        Err(error) => return Err(error),
                    }
                };
                peer.set_nonblocking(false)?;
                peer.set_read_timeout(Some(Duration::from_secs(5)))?;
                peer.set_write_timeout(Some(Duration::from_secs(5)))?;
                requests.push(read_request(&mut peer)?);
                write!(
                    peer,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )?;
                peer.flush()?;
            }
            Ok(requests)
        }))
    }

    fn read_request(peer: &mut TcpStream) -> io::Result<(String, Value)> {
        let mut reader = BufReader::new(peer);
        let mut request_line = String::new();
        reader.read_line(&mut request_line)?;
        let mut length = None;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
            if let Some((header, value)) = line.split_once(':')
                && header.eq_ignore_ascii_case("content-length")
            {
                length = value
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|length| *length <= 1024 * 1024);
            }
        }
        let mut body =
            vec![0; length.ok_or_else(|| io::Error::other("missing fixture Content-Length"))?];
        reader.read_exact(&mut body)?;
        Ok((request_line, serde_json::from_slice(&body)?))
    }

    fn events(stdout: &[u8]) -> Result<Vec<Value>, serde_json::Error> {
        stdout
            .split(|&byte| byte == b'\n')
            .filter(|line| !line.is_empty())
            .map(serde_json::from_slice)
            .collect()
    }

    #[test]
    fn failed_request_keeps_stdout_as_ordered_jsonl_events() -> TestResult {
        let root = AiCliFixture::new()?;
        // Port zero is reserved and cannot have a listening server.
        configure_provider(&root, "127.0.0.1:0")?;
        let mut child = root
            .command()
            .args([
                "ask",
                "--stdin",
                "--provider",
                "custom-fixture",
                "--events",
                "jsonl",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("fixture stdin unavailable")?
            .write_all(b"Question from pipe")?;
        let failed = child.wait_with_output()?;
        assert_eq!(failed.status.code(), Some(1));
        let event_list = events(&failed.stdout)?;
        let [started, failed] = event_list.as_slice() else {
            return Err("expected a started and a failed event".into());
        };
        assert_eq!(started["schema_version"], 1);
        assert_eq!(started["sequence"], 1);
        assert_eq!(started["type"], "started");
        assert_eq!(failed["sequence"], 2);
        assert_eq!(failed["type"], "failed");
        assert_eq!(failed["session_id"], started["session_id"]);
        assert_eq!(failed["turn_id"], started["turn_id"]);
        Ok(())
    }

    const CHAT_REPLY: &str = r#"{"choices":[{"message":{"content":"Fixture answer"}}]}"#;

    #[test]
    #[ignore = "requires permission to bind loopback TCP"]
    fn piped_input_orders_events_and_resume_preserves_pretty_reply() -> TestResult {
        let root = AiCliFixture::new()?;
        let server = mock_server(&root, &[(CHAT_REPLY, "application/json"); 3])?;
        let mut child = root
            .command()
            .args([
                "ask",
                "--stdin",
                "--events",
                "jsonl",
                "--provider",
                "custom-fixture",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .ok_or("fixture stdin unavailable")?
            .write_all(b"Question from pipe")?;
        let first = child.wait_with_output()?;
        assert!(
            first.status.success(),
            "{}",
            String::from_utf8_lossy(&first.stderr)
        );
        let jsonl = events(&first.stdout)?;
        let start = jsonl.first().ok_or("missing started event")?;
        let session = start["session_id"].as_str().ok_or("missing session id")?;
        assert_eq!(start["type"], "started");
        assert_eq!(
            jsonl.last().ok_or("missing completed event")?["type"],
            "completed"
        );
        for (index, event) in jsonl.iter().enumerate() {
            assert_eq!(event["schema_version"], 1);
            assert_eq!(event["sequence"], index + 1);
            assert_eq!(event["turn_id"], start["turn_id"]);
            assert_eq!(event["session_id"], session);
        }

        let resumed = root
            .command()
            .args(["ask", "--resume", session, "--json", "Follow up"])
            .output()?;
        assert!(
            resumed.status.success(),
            "{}",
            String::from_utf8_lossy(&resumed.stderr)
        );
        let raw = String::from_utf8(resumed.stdout)?;
        assert!(raw.starts_with("{\n  \"text\":"));
        let reply: Value = serde_json::from_str(&raw)?;
        assert_eq!(reply["text"], "Fixture answer");
        assert!(reply.get("tools_used").is_some());
        assert!(reply.get("interaction_id").is_some());
        assert!(reply.get("schema_version").is_none());

        root.store()?.record_chat_message(
            "legacy",
            "user",
            "Legacy question from history",
            None,
            None,
        )?;
        let migrated = root
            .command()
            .args([
                "ask",
                "--resume",
                "legacy",
                "--confirm-history-transfer",
                "--provider",
                "custom-fixture",
                "--json",
                "Continue",
            ])
            .output()?;
        assert!(
            migrated.status.success(),
            "{}",
            String::from_utf8_lossy(&migrated.stderr)
        );

        let requests = server.join().map_err(|_| "fixture panicked")??;
        let [first, second, third] = requests.as_slice() else {
            return Err("expected three requests".into());
        };
        assert!(
            requests
                .iter()
                .all(|(path, _)| path.starts_with("POST /gateway/v1/chat/completions "))
        );
        for (request, content) in [
            (first, "Question from pipe"),
            (second, "Question from pipe"),
            (second, "Fixture answer"),
            (third, "Legacy question from history"),
        ] {
            let messages = request.1["messages"]
                .as_array()
                .ok_or("missing request messages")?;
            assert!(
                messages
                    .iter()
                    .any(|message| message["content"].as_str() == Some(content)),
                "missing {content}"
            );
        }
        configure_provider(&root, "127.0.0.1:0")?;
        let changed = root
            .command()
            .args(["ask", "--resume", session, "Return"])
            .output()?;
        assert_eq!(changed.status.code(), Some(1));
        assert!(String::from_utf8(changed.stderr)?.contains("custom provider changed"));
        Ok(())
    }

    #[test]
    #[ignore = "requires permission to bind loopback TCP"]
    fn stream_failure_and_patch_approval_leave_the_workspace_intact() -> TestResult {
        let root = AiCliFixture::new()?;
        let path = root.0.join("example.txt");
        std::fs::write(&path, "original")?;
        let change = json!({"changes":[{"path":"example.txt","content":"proposed"}]}).to_string();
        let tool_reply = json!({"choices":[{"message":{"tool_calls":[{
            "id":"fixture-patch","type":"function","function":{"name":"apply_patch","arguments":change}
        }]}}]}).to_string();
        let truncated =
            "data: {\"choices\":[{\"index\":0,\"delta\":{\"content\":\"Incomplete\"}}]}\n\n";
        let server = mock_server(
            &root,
            &[
                (truncated, "text/event-stream"),
                (&tool_reply, "application/json"),
            ],
        )?;

        let failed = root
            .command()
            .args([
                "ask",
                "--provider",
                "custom-fixture",
                "--events",
                "jsonl",
                "Hi",
            ])
            .output()?;
        assert_eq!(failed.status.code(), Some(1));
        let failed = events(&failed.stdout)?;
        assert_eq!(failed.first().ok_or("missing started")?["type"], "started");
        assert_eq!(failed.last().ok_or("missing failure")?["type"], "failed");

        let approval = root
            .command()
            .args([
                "ask",
                "--provider",
                "custom-fixture",
                "--events",
                "jsonl",
                "--mode",
                "build",
                "--workspace",
            ])
            .arg(&root.0)
            .arg("Propose a change")
            .output()?;
        server.join().map_err(|_| "fixture panicked")??;
        assert_eq!(
            approval.status.code(),
            Some(3),
            "{}",
            String::from_utf8_lossy(&approval.stderr)
        );
        let event_list = events(&approval.stdout)?;
        let pending = event_list.last().ok_or("missing approval event")?;
        assert_eq!(pending["type"], "approval_required");
        assert_eq!(pending["data"]["tool_name"], "apply_patch");
        assert!(pending["data"]["action_id"].is_string());
        assert_eq!(std::fs::read_to_string(path)?, "original");
        Ok(())
    }
}
