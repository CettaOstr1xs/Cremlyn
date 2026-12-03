//! Redacted Gemini AI agent gateway using the v1 Interactions API with typed local tools.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bloat::{DEFAULT_MIN_BLOAT_MIB, clean_bloat, default_bloat_root, scan_bloat};
use crate::env::{load_workspace_roots, scan_workspaces};
use crate::error::CremlynError;
use crate::refresh::{RefreshOptions, execute_refresh, plan_refresh};
use crate::status::{SystemStatus, inspect_process, terminate_process};
use crate::store::{HistoryReport, HistoryStore, default_db_path, parse_window_secs};

/// Default Gemini model (fast, high-throughput 3.5 model with Interactions API support).
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

const FALLBACK_GEMINI_MODEL: &str = "gemini-4-hydrogen";
const INTERACTIONS_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1/interactions";
const API_REVISION: &str = "2026-05-20";
const HTTP_TIMEOUT: Duration = Duration::from_secs(60);
const RETRY_DELAY_503: Duration = Duration::from_millis(1_500);
const MAX_TOOL_ROUNDS: usize = 5;

const SYSTEM_INSTRUCTION: &str = "\
You are Cremlyn AI, an autonomous Fedora Linux workstation diagnostics and dev-environment agent \
running inside a terminal dashboard. \
You have read-only diagnostic tools (scan_dev_bloat, check_cache_bloat, list_projects, \
query_history, inspect_process, check_systemd_errors, check_dnf_updates) that execute automatically — \
USE THEM proactively whenever the user asks to analyze bloat, caches, projects, logs, processes, \
updates, or trends instead of guessing or telling them to run basic read commands manually. \
You also have permission-gated action tools (clean_dev_bloat, terminate_process, \
refresh_workstation) that always pause for explicit user confirmation before mutating anything; \
only invoke them when the user asks you to fix/clean/kill something. \
Never assume raw shell commands will auto-execute. Keep replies concise, concrete, and structured \
with short bullets for a terminal chat pane.";

/// Result of scrubbing secrets and personal paths from outbound text.
#[derive(Debug, Clone, Serialize)]
pub struct RedactionResult {
    /// Sanitized text safe to send to the cloud API.
    pub text: String,
    /// Number of secret or PII tokens replaced.
    pub redactions: usize,
}

/// Compact log entry describing a local tool executed during an agent turn.
#[derive(Debug, Clone, Serialize)]
pub struct ToolExecutionLog {
    /// Name of the invoked tool.
    pub tool: String,
    /// Short one-line result summary shown in the chat pane.
    pub summary: String,
}

/// Final text reply returned by a completed Gemini agent turn.
#[derive(Debug, Clone, Serialize)]
pub struct AiReply {
    /// Plain/light-markdown answer extracted from `model_output` steps.
    pub text: String,
    /// Gemini interaction ID for stateful multi-turn follow-ups.
    pub interaction_id: Option<String>,
    /// Model ID actually used for the request.
    pub model: String,
    /// Total secret/PII redactions performed on outbound payloads in this turn.
    pub redactions_applied: usize,
    /// Read-only or approved tools executed during this turn.
    pub tools_used: Vec<ToolExecutionLog>,
}

/// High-risk / mutating tool call paused until the user explicitly approves or denies it.
#[derive(Debug, Clone, Serialize)]
pub struct PendingToolApproval {
    /// Gemini interaction ID needed to send back the `function_result`.
    pub interaction_id: String,
    /// Model ID active on this interaction thread.
    pub model: String,
    /// Function call ID from the model step.
    pub call_id: String,
    /// Name of the mutating tool requested.
    pub tool_name: String,
    /// Raw JSON arguments proposed by the model.
    pub arguments: Value,
    /// Concise human-readable title of the requested action.
    pub action_title: String,
    /// Concrete preview of what will be modified/removed.
    pub impact_preview: String,
    /// Any read-only tools already run earlier in the same turn.
    pub tools_so_far: Vec<ToolExecutionLog>,
    /// Total redactions applied so far in this turn.
    pub redactions_applied: usize,
}

/// Outcome of an agent turn: either a finished reply or a paused permission request.
#[derive(Debug, Clone, Serialize)]
pub enum AgentTurn {
    /// Turn completed with a final assistant response.
    Completed(AiReply),
    /// Turn paused because the model requested a mutating action requiring user confirmation.
    NeedsApproval(PendingToolApproval),
}

/// Concrete synchronous HTTP client & tool-calling agent for the Gemini v1 Interactions API.
#[derive(Debug, Clone)]
pub struct GeminiGateway {
    api_key: String,
    model: String,
}

impl GeminiGateway {
    /// Create a gateway using `GEMINI_API_KEY` / `GOOGLE_API_KEY` or `~/.config/cremlyn/gemini.key`.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] if no API key is configured.
    pub fn from_env(model_override: Option<&str>) -> Result<Self, CremlynError> {
        let api_key = resolve_api_key().ok_or_else(|| {
            CremlynError::Ai(format!(
                "missing Gemini API key — export GEMINI_API_KEY or save it to {}",
                default_api_key_path().display()
            ))
        })?;
        let requested = model_override
            .map(ToString::to_string)
            .or_else(|| env::var("CREMLYN_GEMINI_MODEL").ok())
            .unwrap_or_else(|| String::from(DEFAULT_GEMINI_MODEL));
        let model = normalize_model(&requested);
        Ok(Self { api_key, model })
    }

    /// Model ID configured on this gateway.
    pub fn model(&self) -> &str {
        &self.model
    }

    /// One-shot convenience wrapper for CLI `cremlyn ask` (runs read-only tools automatically,
    /// never executes mutating tools without interactive approval).
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] on HTTP failure, API error, or malformed response.
    pub fn ask(
        &self,
        user_prompt: &str,
        status: &SystemStatus,
        history: Option<&HistoryReport>,
        previous_interaction_id: Option<&str>,
    ) -> Result<AiReply, CremlynError> {
        match self.run_agent_turn(user_prompt, status, history, previous_interaction_id)? {
            AgentTurn::Completed(reply) => Ok(reply),
            AgentTurn::NeedsApproval(pending) => Ok(AiReply {
                text: format!(
                    "Action requires interactive confirmation ({}):\n{}\n\n\
                     Open `cremlyn` and press `a` to approve in chat, or run the corresponding \
                     Cremlyn CLI command directly.",
                    pending.action_title, pending.impact_preview
                ),
                interaction_id: Some(pending.interaction_id),
                model: pending.model,
                redactions_applied: pending.redactions_applied,
                tools_used: pending.tools_so_far,
            }),
        }
    }

    /// Run an autonomous agent turn: executes safe read-only diagnostic tools automatically and
    /// pauses with [`AgentTurn::NeedsApproval`] if the model requests any mutating action.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] on HTTP failure, non-2xx API error, or malformed output.
    pub fn run_agent_turn(
        &self,
        user_prompt: &str,
        status: &SystemStatus,
        history: Option<&HistoryReport>,
        previous_interaction_id: Option<&str>,
    ) -> Result<AgentTurn, CremlynError> {
        let context = build_diagnostic_context(status, history);
        let prompt_clean = redact_secrets(user_prompt);
        let redactions = context.redactions + prompt_clean.redactions;

        let combined_input = format!(
            "=== Workstation Telemetry (Redacted) ===\n{}\n=== User Question ===\n{}",
            context.text, prompt_clean.text
        );

        self.drive_tool_loop(
            json!(combined_input),
            previous_interaction_id.map(ToString::to_string),
            self.model.clone(),
            Vec::new(),
            redactions,
        )
    }

    /// Resume a paused [`PendingToolApproval`] after the user presses Allow (`true`) or Deny (`false`).
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] on HTTP failure or malformed follow-up output.
    pub fn resolve_approval(
        &self,
        pending: &PendingToolApproval,
        approved: bool,
    ) -> Result<AgentTurn, CremlynError> {
        let mut tools_used = pending.tools_so_far.clone();
        let mut redactions = pending.redactions_applied;

        let (result_json, is_error) = if approved {
            match execute_approved_mutating_tool(&pending.tool_name, &pending.arguments) {
                Ok((summary, output)) => {
                    let clean = redact_secrets(&output);
                    redactions += clean.redactions;
                    tools_used.push(ToolExecutionLog {
                        tool: pending.tool_name.clone(),
                        summary,
                    });
                    (clean.text, false)
                }
                Err(err) => {
                    tools_used.push(ToolExecutionLog {
                        tool: pending.tool_name.clone(),
                        summary: format!("failed: {err}"),
                    });
                    (format!("Error executing tool: {err}"), true)
                }
            }
        } else {
            tools_used.push(ToolExecutionLog {
                tool: pending.tool_name.clone(),
                summary: String::from("denied by user"),
            });
            (
                String::from(
                    "User explicitly DENIED permission for this action. Acknowledge politely and \
                     do not retry the same mutating action.",
                ),
                false,
            )
        };

        let continuation_input = json!([{
            "type": "function_result",
            "name": pending.tool_name,
            "call_id": pending.call_id,
            "is_error": is_error,
            "result": [{ "type": "text", "text": result_json }]
        }]);

        self.drive_tool_loop(
            continuation_input,
            Some(pending.interaction_id.clone()),
            pending.model.clone(),
            tools_used,
            redactions,
        )
    }

    fn drive_tool_loop(
        &self,
        initial_input: Value,
        mut prev_id: Option<String>,
        mut active_model: String,
        mut tools_used: Vec<ToolExecutionLog>,
        mut redactions: usize,
    ) -> Result<AgentTurn, CremlynError> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .http_status_as_error(false)
            .build();
        let agent: ureq::Agent = config.into();
        let tools_schema = tool_declarations();

        let mut next_input = initial_input;

        for _round in 0..MAX_TOOL_ROUNDS {
            let (body, used_model) = send_with_503_fallback(
                &agent,
                &self.api_key,
                &active_model,
                &next_input,
                &tools_schema,
                prev_id.as_deref(),
            )?;
            active_model = used_model;

            let parsed: InteractionResponse = serde_json::from_str(&body)
                .map_err(|err| CremlynError::Ai(format!("invalid Gemini JSON response: {err}")))?;

            let interaction_id = parsed.id.clone();
            let calls = extract_function_calls(&parsed);

            if calls.is_empty() {
                let text = extract_model_text(&parsed)?;
                return Ok(AgentTurn::Completed(AiReply {
                    text,
                    interaction_id,
                    model: active_model,
                    redactions_applied: redactions,
                    tools_used,
                }));
            }

            let Some(current_id) = interaction_id else {
                return Err(CremlynError::Ai(String::from(
                    "Gemini returned function_call without interaction id",
                )));
            };

            let mut results_payload = Vec::new();

            for call in calls {
                if is_mutating_tool(&call.name) {
                    let (action_title, impact_preview) =
                        preview_mutating_tool(&call.name, &call.arguments)?;
                    return Ok(AgentTurn::NeedsApproval(PendingToolApproval {
                        interaction_id: current_id,
                        model: active_model,
                        call_id: call.id,
                        tool_name: call.name,
                        arguments: call.arguments,
                        action_title,
                        impact_preview,
                        tools_so_far: tools_used,
                        redactions_applied: redactions,
                    }));
                }

                let (text_out, is_error, summary) =
                    match execute_readonly_tool(&call.name, &call.arguments) {
                        Ok((summary, raw_output)) => {
                            let clean = redact_secrets(&raw_output);
                            redactions += clean.redactions;
                            (clean.text, false, summary)
                        }
                        Err(err) => (format!("Tool error: {err}"), true, format!("error: {err}")),
                    };

                tools_used.push(ToolExecutionLog {
                    tool: call.name.clone(),
                    summary,
                });

                results_payload.push(json!({
                    "type": "function_result",
                    "name": call.name,
                    "call_id": call.id,
                    "is_error": is_error,
                    "result": [{ "type": "text", "text": text_out }]
                }));
            }

            prev_id = Some(current_id);
            next_input = Value::Array(results_payload);
        }

        Err(CremlynError::Ai(String::from(
            "agent reached maximum tool rounds without a final reply",
        )))
    }
}

fn tool_declarations() -> Value {
    json!([
        {
            "type": "function",
            "name": "scan_dev_bloat",
            "description": "Read-only scan of the user's projects directory for regenerable build artifacts (Rust target/, node_modules/, Python .venv/, Flutter/Gradle builds, Python caches).",
            "parameters": {
                "type": "object",
                "properties": {
                    "min_mb": {
                        "type": "integer",
                        "description": "Minimum size in MiB to include (defaults to 1)."
                    }
                }
            }
        },
        {
            "type": "function",
            "name": "check_cache_bloat",
            "description": "Read-only inspection of the largest subdirectories inside the user's ~/.cache directory (browsers, cargo, pip, thumbnails, IDE caches).",
            "parameters": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "type": "function",
            "name": "query_history",
            "description": "Query Cremlyn's local SQLite snapshot history for CPU/RAM/disk trends and recorded anomaly spikes.",
            "parameters": {
                "type": "object",
                "properties": {
                    "since": {
                        "type": "string",
                        "description": "Lookback window such as 6h, 24h, 7d, or 30d (defaults to 24h)."
                    },
                    "limit": {
                        "type": "integer",
                        "description": "Max recent snapshots to include (1..=30, defaults to 10)."
                    }
                }
            }
        },
        {
            "type": "function",
            "name": "inspect_process",
            "description": "Inspect a running process by PID (redacted command line, working directory, memory, runtime).",
            "parameters": {
                "type": "object",
                "properties": {
                    "pid": {
                        "type": "integer",
                        "description": "Linux process ID to inspect."
                    }
                },
                "required": ["pid"]
            }
        },
        {
            "type": "function",
            "name": "check_systemd_errors",
            "description": "Read recent error-priority logs from `journalctl --user -p err` (read-only, redacted).",
            "parameters": {
                "type": "object",
                "properties": {
                    "lines": {
                        "type": "integer",
                        "description": "Number of recent error lines to read (1..=30, defaults to 15)."
                    }
                }
            }
        },
        {
            "type": "function",
            "name": "list_projects",
            "description": "Read-only scan of the user's personal dev workspace (e.g. ~/Personal.Projects): detects project stacks (Rust, Node, Python, Flutter, Go), git branch & uncommitted change counts, and local build artifact folders.",
            "parameters": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "type": "function",
            "name": "check_dnf_updates",
            "description": "Check for pending Fedora package updates using read-only `dnf5 check-upgrade -q` (non-root).",
            "parameters": {
                "type": "object",
                "properties": {}
            }
        },
        {
            "type": "function",
            "name": "clean_dev_bloat",
            "description": "HIGH RISK (asks user permission first): Permanently remove regenerable build artifact directories found by scan_dev_bloat.",
            "parameters": {
                "type": "object",
                "properties": {
                    "min_mb": {
                        "type": "integer",
                        "description": "Minimum size in MiB to include when cleaning (defaults to 1)."
                    }
                }
            }
        },
        {
            "type": "function",
            "name": "terminate_process",
            "description": "HIGH RISK (asks user permission first): Send polite SIGTERM to a specific user process by PID.",
            "parameters": {
                "type": "object",
                "properties": {
                    "pid": {
                        "type": "integer",
                        "description": "Linux PID to terminate with SIGTERM."
                    }
                },
                "required": ["pid"]
            }
        },
        {
            "type": "function",
            "name": "refresh_workstation",
            "description": "HIGH RISK (asks user permission first): Clean user thumbnail cache and reload systemd --user daemon (non-root).",
            "parameters": {
                "type": "object",
                "properties": {}
            }
        }
    ])
}

fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "clean_dev_bloat" | "terminate_process" | "refresh_workstation"
    )
}

fn execute_readonly_tool(name: &str, args: &Value) -> Result<(String, String), CremlynError> {
    match name {
        "scan_dev_bloat" => {
            let min_mb = args
                .get("min_mb")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MIN_BLOAT_MIB);
            let root = default_bloat_root();
            let scan = scan_bloat(&root, min_mb.saturating_mul(1024 * 1024))?;
            let total_mib = scan.total_bytes as f64 / (1024.0 * 1024.0);
            let summary = format!(
                "{} dir(s), {:.1} MiB reclaimable",
                scan.entries.len(),
                total_mib
            );
            let mut out = format!(
                "Scanned {}: {} artifact dirs, {:.1} MiB total\n",
                scan.root.display(),
                scan.entries.len(),
                total_mib
            );
            for e in scan.entries.iter().take(15) {
                let _ = writeln!(
                    out,
                    "- {} [{}]: {:.1} MiB ({} files) at {}",
                    e.project,
                    e.kind.label(),
                    e.size_bytes as f64 / (1024.0 * 1024.0),
                    e.file_count,
                    e.path.display(),
                );
            }
            Ok((summary, out))
        }
        "check_cache_bloat" => {
            let cache_dir = resolve_user_cache_dir()
                .ok_or_else(|| CremlynError::System(String::from("unable to locate ~/.cache")))?;
            let (total_bytes, entries) = scan_top_cache_dirs(&cache_dir, 12)?;
            let total_mib = total_bytes as f64 / (1024.0 * 1024.0);
            let summary = format!("~/.cache {:.1} MiB across top dirs", total_mib);
            let mut out = format!(
                "User cache ({}) top directories (~{:.1} MiB total):\n",
                cache_dir.display(),
                total_mib
            );
            for (name, bytes) in entries {
                let _ = writeln!(out, "- {name}: {:.1} MiB", bytes as f64 / (1024.0 * 1024.0));
            }
            Ok((summary, out))
        }
        "query_history" => {
            let since = args.get("since").and_then(Value::as_str).unwrap_or("24h");
            let limit = args
                .get("limit")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).clamp(1, 30))
                .unwrap_or(10);
            let secs = parse_window_secs(since)?;
            let store = HistoryStore::open(&default_db_path())?;
            let report = store.query_history(secs, limit)?;
            let summary = format!("{} samples in {since}", report.summary.sample_count);
            let serialized = serde_json::to_string_pretty(&report)
                .map_err(|e| CremlynError::System(e.to_string()))?;
            Ok((summary, serialized))
        }
        "inspect_process" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| CremlynError::System(String::from("missing valid integer `pid`")))?;
            let detail = inspect_process(pid)
                .ok_or_else(|| CremlynError::System(format!("process {pid} not found")))?;
            let summary = format!(
                "PID {} ({}, {:.1} MiB)",
                detail.pid,
                detail.name,
                detail.memory_bytes as f64 / (1024.0 * 1024.0)
            );
            let serialized = serde_json::to_string_pretty(&detail)
                .map_err(|e| CremlynError::System(e.to_string()))?;
            Ok((summary, serialized))
        }
        "check_systemd_errors" => {
            let lines = args
                .get("lines")
                .and_then(Value::as_u64)
                .map(|v| v.clamp(1, 30))
                .unwrap_or(15);
            let output = Command::new("journalctl")
                .args([
                    "--user",
                    "-p",
                    "err",
                    "-n",
                    &lines.to_string(),
                    "--no-pager",
                    "--output=short-iso",
                ])
                .output()?;
            let stdout = String::from_utf8_lossy(&output.stdout).trim().to_string();
            let count = stdout.lines().filter(|l| !l.starts_with("--")).count();
            let summary = format!("{count} recent user error line(s)");
            let body = if stdout.is_empty() {
                String::from("No recent error-level entries in user journal.")
            } else {
                stdout
            };
            Ok((summary, body))
        }
        "list_projects" => {
            let roots = load_workspace_roots();
            let scan = scan_workspaces(&roots, &[]);
            let dirty = scan
                .projects
                .iter()
                .filter(|p| p.git_dirty_count > 0)
                .count();
            let summary = format!(
                "{} project(s) across {} folder(s), {} dirty",
                scan.projects.len(),
                scan.roots.len(),
                dirty
            );
            let mut body = format!(
                "Watched workspaces ({}) — {} projects:\n",
                scan.roots.len(),
                scan.projects.len()
            );
            for p in scan.projects.iter().take(25) {
                let stacks = if p.stacks.is_empty() {
                    String::from("unknown")
                } else {
                    p.stacks.join("/")
                };
                let git = match &p.git_branch {
                    Some(branch) if p.git_dirty_count > 0 => {
                        format!("{branch} (*{} dirty)", p.git_dirty_count)
                    }
                    Some(branch) => format!("{branch} (clean)"),
                    None => String::from("no-git"),
                };
                let artifacts = if p.artifact_dirs.is_empty() {
                    String::from("none")
                } else {
                    p.artifact_dirs.join(", ")
                };
                let _ = writeln!(
                    body,
                    "- {} [{}] git={} artifacts=[{}]",
                    p.name, stacks, git, artifacts
                );
            }
            Ok((summary, body))
        }
        "check_dnf_updates" => {
            let output = Command::new("dnf5")
                .args(["check-upgrade", "-q"])
                .output()?;
            // dnf5 returns 0 = up to date, 100 = updates available
            let stdout = String::from_utf8_lossy(&output.stdout);
            let pkgs: Vec<&str> = stdout
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty() && !l.starts_with("Obsoleting"))
                .collect();
            let summary = format!("{} pending update(s)", pkgs.len());
            let mut body = format!("Pending Fedora updates ({}):\n", pkgs.len());
            for line in pkgs.iter().take(25) {
                let _ = writeln!(body, "- {line}");
            }
            if pkgs.len() > 25 {
                let _ = writeln!(body, "... and {} more", pkgs.len() - 25);
            }
            Ok((summary, body))
        }
        other => Err(CremlynError::Ai(format!(
            "unknown read-only tool `{other}`"
        ))),
    }
}

fn preview_mutating_tool(name: &str, args: &Value) -> Result<(String, String), CremlynError> {
    match name {
        "clean_dev_bloat" => {
            let min_mb = args
                .get("min_mb")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MIN_BLOAT_MIB);
            let root = default_bloat_root();
            let scan = scan_bloat(&root, min_mb.saturating_mul(1024 * 1024))?;
            let mib = scan.total_bytes as f64 / (1024.0 * 1024.0);
            let names: Vec<String> = scan
                .entries
                .iter()
                .take(5)
                .map(|e| format!("{} ({})", e.project, e.kind.label()))
                .collect();
            let preview = if scan.entries.is_empty() {
                format!("No artifact directories >= {min_mb} MiB found to delete.")
            } else {
                format!(
                    "Delete {} build artifact dir(s) ({:.1} MiB) under {}:\n{}",
                    scan.entries.len(),
                    mib,
                    scan.root.display(),
                    names.join(", "),
                )
            };
            Ok((String::from("Clean Dev Build Bloat"), preview))
        }
        "terminate_process" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| CremlynError::System(String::from("missing valid integer `pid`")))?;
            let detail = inspect_process(pid);
            let preview = match detail {
                Some(d) => format!(
                    "Send SIGTERM to `{}` (PID {}, {:.1} MiB RAM)",
                    d.name,
                    d.pid,
                    d.memory_bytes as f64 / (1024.0 * 1024.0)
                ),
                None => format!("Send SIGTERM to PID {pid} (process details unavailable)"),
            };
            Ok((String::from("Terminate Process (SIGTERM)"), preview))
        }
        "refresh_workstation" => {
            let plan = plan_refresh(RefreshOptions::default());
            let mib = plan.thumbnail_cache_bytes as f64 / (1024.0 * 1024.0);
            let preview = format!(
                "Clean {} thumbnail files ({:.1} MiB) and reload systemd --user daemon (no sudo).",
                plan.thumbnail_file_count, mib
            );
            Ok((String::from("Workstation Refresh"), preview))
        }
        other => Err(CremlynError::Ai(format!("unknown mutating tool `{other}`"))),
    }
}

fn execute_approved_mutating_tool(
    name: &str,
    args: &Value,
) -> Result<(String, String), CremlynError> {
    match name {
        "clean_dev_bloat" => {
            let min_mb = args
                .get("min_mb")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_MIN_BLOAT_MIB);
            let root = default_bloat_root();
            let scan = scan_bloat(&root, min_mb.saturating_mul(1024 * 1024))?;
            let report = clean_bloat(&scan)?;
            let mib = report.freed_bytes as f64 / (1024.0 * 1024.0);
            let summary = format!(
                "removed {} dirs ({:.1} MiB freed)",
                report.removed_dirs, mib
            );
            let body = serde_json::to_string_pretty(&report)
                .map_err(|e| CremlynError::System(e.to_string()))?;
            Ok((summary, body))
        }
        "terminate_process" => {
            let pid = args
                .get("pid")
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or_else(|| CremlynError::System(String::from("missing valid integer `pid`")))?;
            terminate_process(pid)?;
            let summary = format!("sent SIGTERM to PID {pid}");
            Ok((summary, format!("Successfully sent SIGTERM to PID {pid}.")))
        }
        "refresh_workstation" => {
            let plan = plan_refresh(RefreshOptions::default());
            let report = execute_refresh(&plan)?;
            let mib = report.thumbnails_freed_bytes as f64 / (1024.0 * 1024.0);
            let summary = format!(
                "freed {:.1} MiB thumbnails, systemd reload={}",
                mib, report.systemd_user_reloaded
            );
            let body = serde_json::to_string_pretty(&report)
                .map_err(|e| CremlynError::System(e.to_string()))?;
            Ok((summary, body))
        }
        other => Err(CremlynError::Ai(format!("unknown mutating tool `{other}`"))),
    }
}

fn resolve_user_cache_dir() -> Option<PathBuf> {
    if let Ok(xdg) = env::var("XDG_CACHE_HOME")
        && !xdg.is_empty()
    {
        return Some(PathBuf::from(xdg));
    }
    env::var_os("HOME").map(|h| PathBuf::from(h).join(".cache"))
}

fn scan_top_cache_dirs(
    cache_dir: &Path,
    limit: usize,
) -> Result<(u64, Vec<(String, u64)>), CremlynError> {
    let mut entries = Vec::new();
    let mut total = 0u64;

    for item in fs::read_dir(cache_dir)?.flatten() {
        let Ok(ft) = item.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        let size = if ft.is_dir() {
            measure_dir_bytes(&item.path())
        } else if ft.is_file() {
            item.metadata().map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        total = total.saturating_add(size);
        if size >= 1024 * 1024 {
            entries.push((name, size));
        }
    }

    entries.sort_by_key(|a| std::cmp::Reverse(a.1));
    entries.truncate(limit);
    Ok((total, entries))
}

fn measure_dir_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for item in rd.flatten() {
            let Ok(ft) = item.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            if ft.is_dir() {
                stack.push(item.path());
            } else if ft.is_file()
                && let Ok(meta) = item.metadata()
            {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

fn send_with_503_fallback(
    agent: &ureq::Agent,
    api_key: &str,
    model: &str,
    input: &Value,
    tools: &Value,
    previous_interaction_id: Option<&str>,
) -> Result<(String, String), CremlynError> {
    let mut active_model = model;
    let mut active_prev_id = previous_interaction_id;

    let (mut status_code, mut body) =
        send_interaction(agent, api_key, active_model, input, tools, active_prev_id)?;

    if status_code == 503 {
        thread::sleep(RETRY_DELAY_503);
        (status_code, body) =
            send_interaction(agent, api_key, active_model, input, tools, active_prev_id)?;
    }

    if status_code == 503 && active_prev_id.is_none() {
        active_model = if active_model == DEFAULT_GEMINI_MODEL {
            FALLBACK_GEMINI_MODEL
        } else {
            DEFAULT_GEMINI_MODEL
        };
        active_prev_id = None;
        (status_code, body) =
            send_interaction(agent, api_key, active_model, input, tools, active_prev_id)?;
    }

    if !(200..300).contains(&status_code) {
        let detail =
            extract_api_error(&body).unwrap_or_else(|| body.chars().take(200).collect::<String>());
        let hint = match status_code {
            401 | 403 => " (check GEMINI_API_KEY permissions)",
            429 => " (rate limit reached — try again shortly)",
            _ => "",
        };
        return Err(CremlynError::Ai(format!(
            "HTTP {status_code}: {detail}{hint}"
        )));
    }

    Ok((body, active_model.to_string()))
}

fn send_interaction(
    agent: &ureq::Agent,
    api_key: &str,
    model: &str,
    input: &Value,
    tools: &Value,
    previous_interaction_id: Option<&str>,
) -> Result<(u16, String), CremlynError> {
    let payload = InteractionRequest {
        model,
        system_instruction: SYSTEM_INSTRUCTION,
        input,
        tools,
        previous_interaction_id,
    };

    let mut response = agent
        .post(INTERACTIONS_ENDPOINT)
        .header("x-goog-api-key", api_key)
        .header("Api-Revision", API_REVISION)
        .send_json(&payload)
        .map_err(|err| CremlynError::Ai(format!("network request failed: {err}")))?;

    let status_code = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| CremlynError::Ai(format!("failed to read response body: {err}")))?;
    Ok((status_code, body))
}

/// Default XDG config path for storing a local Gemini API key (`~/.config/cremlyn/gemini.key`).
pub fn default_api_key_path() -> PathBuf {
    if let Ok(xdg_cfg) = env::var("XDG_CONFIG_HOME")
        && !xdg_cfg.is_empty()
    {
        return PathBuf::from(xdg_cfg).join("cremlyn").join("gemini.key");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home)
            .join(".config")
            .join("cremlyn")
            .join("gemini.key");
    }
    PathBuf::from("gemini.key")
}

/// Resolve the Gemini API key from environment variables or `~/.config/cremlyn/gemini.key`.
pub fn resolve_api_key() -> Option<String> {
    for var in ["GEMINI_API_KEY", "GOOGLE_API_KEY"] {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    let key_path = default_api_key_path();
    fs::read_to_string(key_path)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Resolve the configured Gemini model name, upgrading deprecated models to the default.
pub fn normalize_model(requested: &str) -> String {
    let trimmed = requested.trim();
    if trimmed.is_empty()
        || trimmed.starts_with("gemini-1.5")
        || trimmed.starts_with("gemini-2.0")
        || trimmed.starts_with("gemini-2.5")
    {
        return String::from(DEFAULT_GEMINI_MODEL);
    }
    trimmed.to_string()
}

/// Build a concise, curated, secret-redacted diagnostic bundle from live vitals & SQLite history.
pub fn build_diagnostic_context(
    status: &SystemStatus,
    history: Option<&HistoryReport>,
) -> RedactionResult {
    let mut raw = String::with_capacity(1024);

    let _ = writeln!(
        raw,
        "OS: {} | Kernel: {} | Uptime: {}s | Load: {:.2} {:.2} {:.2}",
        status.os_version,
        status.kernel_version,
        status.uptime_secs,
        status.load_average.one,
        status.load_average.five,
        status.load_average.fifteen,
    );

    let temp_part = status
        .cpu_temp_celsius
        .map(|t| format!(" | Temp: {t:.1}C"))
        .unwrap_or_default();
    let _ = writeln!(
        raw,
        "CPU: {:.1}% ({} cores){temp_part}",
        status.cpu_usage_percent, status.cpu_count
    );

    let gib = 1024.0 * 1024.0 * 1024.0;
    let _ = writeln!(
        raw,
        "RAM: {:.2}/{:.2} GiB used (cached {:.2} GiB, avail {:.2} GiB) | Swap: {:.2}/{:.2} GiB",
        status.memory.used_bytes as f64 / gib,
        status.memory.total_bytes as f64 / gib,
        status.memory.cached_bytes as f64 / gib,
        status.memory.available_bytes as f64 / gib,
        status.memory.swap_used_bytes as f64 / gib,
        status.memory.swap_total_bytes as f64 / gib,
    );

    if let Some(ref bat) = status.battery {
        let watts = bat
            .power_watts
            .map(|w| format!(" ({w:.1}W)"))
            .unwrap_or_default();
        let _ = writeln!(raw, "Battery: {}% {}{watts}", bat.percent, bat.status);
    }

    if let Some(ref disk) = status.root_disk {
        let used = disk.total_bytes.saturating_sub(disk.available_bytes);
        let _ = writeln!(
            raw,
            "Disk /: {:.1}/{:.1} GiB used ({:.1} GiB free)",
            used as f64 / gib,
            disk.total_bytes as f64 / gib,
            disk.available_bytes as f64 / gib,
        );
    }

    if !status.top_memory_processes.is_empty() {
        let procs: Vec<String> = status
            .top_memory_processes
            .iter()
            .take(8)
            .map(|p| {
                format!(
                    "{} (PID {}, {:.0} MiB, {:.1}% CPU)",
                    p.name,
                    p.pid,
                    p.memory_bytes as f64 / (1024.0 * 1024.0),
                    p.cpu_usage_percent
                )
            })
            .collect();
        let _ = writeln!(raw, "Top RAM processes: {}", procs.join(", "));
    }

    if !status.listening_ports.is_empty() {
        let ports: Vec<String> = status
            .listening_ports
            .iter()
            .take(12)
            .map(|p| format!(":{}({})", p.port, p.process.as_deref().unwrap_or("tcp")))
            .collect();
        let _ = writeln!(raw, "Listening TCP ports: {}", ports.join(", "));
    }

    if !status.containers.is_empty() {
        let names: Vec<&str> = status.containers.iter().map(|c| c.name.as_str()).collect();
        let _ = writeln!(raw, "Running containers: {}", names.join(", "));
    }

    if status.failed_user_units.is_empty() {
        let _ = writeln!(raw, "Systemd user units: 0 failed");
    } else {
        let _ = writeln!(
            raw,
            "Failed systemd user units: {}",
            status.failed_user_units.join(", ")
        );
    }

    if let Some(hist) = history
        && hist.summary.sample_count > 0
    {
        let s = &hist.summary;
        let _ = writeln!(
            raw,
            "24h History ({} samples): CPU avg {:.1}% / peak {:.1}%, RAM avg {:.2} GiB / peak {:.2} GiB",
            s.sample_count,
            s.avg_cpu_percent,
            s.peak_cpu_percent,
            s.avg_mem_used_bytes as f64 / gib,
            s.peak_mem_used_bytes as f64 / gib,
        );
        let events: Vec<&str> = hist
            .snapshots
            .iter()
            .filter_map(|snap| snap.note.as_deref())
            .filter(|note| note.starts_with("event:"))
            .take(5)
            .collect();
        if !events.is_empty() {
            let _ = writeln!(raw, "Recent anomaly events: {}", events.join(" | "));
        }
    }

    redact_secrets(&raw)
}

/// Redact API keys, bearer tokens, secret env-var assignments, URL credentials, and `/home/<user>`.
pub fn redact_secrets(input: &str) -> RedactionResult {
    let mut redactions = 0usize;
    let mut out_lines = Vec::new();

    for line in input.lines() {
        let (clean, count) = redact_line(line);
        redactions += count;
        out_lines.push(clean);
    }

    let mut text = out_lines.join("\n");
    if input.ends_with('\n') {
        text.push('\n');
    }

    RedactionResult { text, redactions }
}

fn redact_line(line: &str) -> (String, usize) {
    let mut count = 0usize;
    let mut tokens: Vec<String> = Vec::new();
    let mut redact_next_auth = false;

    for raw_tok in line.split(' ') {
        if redact_next_auth && !raw_tok.is_empty() {
            tokens.push(String::from("[REDACTED_TOKEN]"));
            count += 1;
            redact_next_auth = false;
            continue;
        }

        if raw_tok.eq_ignore_ascii_case("bearer") || raw_tok.eq_ignore_ascii_case("basic") {
            tokens.push(raw_tok.to_string());
            redact_next_auth = true;
            continue;
        }

        let (scrubbed, c) = redact_token(raw_tok);
        count += c;
        tokens.push(scrubbed);
    }

    (tokens.join(" "), count)
}

fn redact_token(token: &str) -> (String, usize) {
    let mut count = 0usize;
    let mut current = token.to_string();

    if let Some((sep_idx, sep_ch)) = find_secret_kv_separator(&current) {
        let key = &current[..sep_idx];
        let val = &current[sep_idx + 1..];
        if !val.is_empty() && is_sensitive_key(key) {
            return (format!("{key}{sep_ch}[REDACTED]"), 1);
        }
    }

    if let Some(scheme_pos) = current.find("://") {
        let after_scheme = scheme_pos + 3;
        if let Some(at_rel) = current[after_scheme..].find('@') {
            let at_pos = after_scheme + at_rel;
            let host_end = current[after_scheme..]
                .find('/')
                .map(|i| after_scheme + i)
                .unwrap_or(current.len());
            if at_pos < host_end {
                current = format!(
                    "{}[REDACTED]{}",
                    &current[..after_scheme],
                    &current[at_pos..]
                );
                count += 1;
            }
        }
    }

    let trimmed = current.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
    if looks_like_api_key(trimmed) {
        return (String::from("[REDACTED_KEY]"), count + 1);
    }

    if let Some(home_pos) = current.find("/home/") {
        let user_start = home_pos + 6;
        let rest = &current[user_start..];
        let user_end = rest
            .find('/')
            .map(|i| user_start + i)
            .unwrap_or(current.len());
        let user = &current[user_start..user_end];
        if !user.is_empty() && user != "[USER]" {
            current = format!(
                "{}/home/[USER]{}",
                &current[..home_pos],
                &current[user_end..]
            );
            count += 1;
        }
    }

    (current, count)
}

fn find_secret_kv_separator(token: &str) -> Option<(usize, char)> {
    let eq = token.find('=');
    let colon = token.find(':').filter(|&i| !token[i..].starts_with("://"));
    match (eq, colon) {
        (Some(a), Some(b)) => {
            if a < b {
                Some((a, '='))
            } else {
                Some((b, ':'))
            }
        }
        (Some(a), None) => Some((a, '=')),
        (None, Some(b)) => Some((b, ':')),
        (None, None) => None,
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let upper = key.trim_start_matches('-').to_ascii_uppercase();
    [
        "API_KEY",
        "APIKEY",
        "SECRET",
        "TOKEN",
        "PASSWORD",
        "PASSWD",
        "PRIVATE_KEY",
        "AUTH",
        "COOKIE",
        "DATABASE_URL",
        "CONNECTION_STRING",
        "DSN",
    ]
    .iter()
    .any(|needle| upper.contains(needle))
}

fn looks_like_api_key(val: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "AIza",
        "sk-",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "glpat-",
        "hf_",
    ];
    val.len() >= 16 && PREFIXES.iter().any(|p| val.starts_with(p))
}

#[derive(Serialize)]
struct InteractionRequest<'a> {
    model: &'a str,
    system_instruction: &'a str,
    input: &'a Value,
    tools: &'a Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_interaction_id: Option<&'a str>,
}

#[derive(Deserialize)]
struct InteractionResponse {
    id: Option<String>,
    output: Option<String>,
    #[serde(default)]
    steps: Vec<InteractionStep>,
}

#[derive(Deserialize)]
struct InteractionStep {
    #[serde(rename = "type")]
    kind: Option<String>,
    id: Option<String>,
    call_id: Option<String>,
    name: Option<String>,
    arguments: Option<Value>,
    #[serde(default)]
    content: Vec<StepContent>,
}

#[derive(Deserialize)]
struct StepContent {
    #[serde(rename = "type")]
    kind: Option<String>,
    text: Option<String>,
}

struct ParsedFunctionCall {
    id: String,
    name: String,
    arguments: Value,
}

fn extract_function_calls(parsed: &InteractionResponse) -> Vec<ParsedFunctionCall> {
    parsed
        .steps
        .iter()
        .filter(|s| s.kind.as_deref() == Some("function_call"))
        .filter_map(|s| {
            let name = s.name.clone()?;
            let id = s.id.clone().or_else(|| s.call_id.clone())?;
            let arguments = s.arguments.clone().unwrap_or_else(|| json!({}));
            Some(ParsedFunctionCall {
                id,
                name,
                arguments,
            })
        })
        .collect()
}

fn extract_model_text(parsed: &InteractionResponse) -> Result<String, CremlynError> {
    let mut text_parts = Vec::new();
    for step in &parsed.steps {
        if step.kind.as_deref() == Some("model_output") {
            for item in &step.content {
                if item.kind.as_deref() == Some("text")
                    && let Some(ref t) = item.text
                    && !t.is_empty()
                {
                    text_parts.push(t.as_str());
                }
            }
        }
    }

    if !text_parts.is_empty() {
        Ok(text_parts.join("").trim().to_string())
    } else if let Some(out) = parsed.output.as_deref().filter(|s| !s.trim().is_empty()) {
        Ok(out.trim().to_string())
    } else {
        Err(CremlynError::Ai(String::from(
            "Gemini returned an empty model_output response",
        )))
    }
}

fn extract_api_error(body: &str) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    val.pointer("/error/message")
        .and_then(|v| v.as_str())
        .map(ToString::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_secrets_scrubs_keys_tokens_urls_and_home_paths() {
        let sample = "\
GEMINI_API_KEY=AIzaSyDummySecretValue1234567890
Authorization: Bearer eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9
db postgres://admin:supersecret@db.internal:5432/prod
token ghp_1234567890abcdef1234567890abcdef
path /home/cee/Personal.Projects/Cremlyn
safe CPU 12.4% port :5432
";
        let result = redact_secrets(sample);
        assert!(result.redactions >= 5);
        assert!(!result.text.contains("AIzaSyDummy"));
        assert!(!result.text.contains("eyJhbGci"));
        assert!(!result.text.contains("supersecret"));
        assert!(!result.text.contains("ghp_123456"));
        assert!(!result.text.contains("/home/cee/"));
        assert!(
            result
                .text
                .contains("/home/[USER]/Personal.Projects/Cremlyn")
        );
        assert!(result.text.contains("CPU 12.4% port :5432"));
    }

    #[test]
    fn parse_interaction_response_extracts_model_output_and_function_calls()
    -> Result<(), Box<dyn std::error::Error>> {
        let body = r#"{
            "id": "v1_abc123",
            "status": "completed",
            "steps": [
                { "type": "thought", "summary": "checking ram" },
                {
                    "type": "model_output",
                    "content": [
                        { "type": "text", "text": "Your swap is elevated because Brave uses 1.4 GiB." }
                    ]
                }
            ]
        }"#;
        let parsed: InteractionResponse = serde_json::from_str(body)?;
        assert_eq!(parsed.id.as_deref(), Some("v1_abc123"));
        assert!(extract_function_calls(&parsed).is_empty());
        assert!(extract_model_text(&parsed)?.contains("Brave uses 1.4 GiB"));

        let tool_body = r#"{
            "id": "v1_call_1",
            "status": "requires_action",
            "steps": [
                {
                    "type": "function_call",
                    "id": "fc_42",
                    "name": "scan_dev_bloat",
                    "arguments": { "min_mb": 10 }
                }
            ]
        }"#;
        let parsed_tool: InteractionResponse = serde_json::from_str(tool_body)?;
        let calls = extract_function_calls(&parsed_tool);
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].id, "fc_42");
        assert_eq!(calls[0].name, "scan_dev_bloat");
        assert_eq!(calls[0].arguments["min_mb"], 10);
        Ok(())
    }

    #[test]
    fn mutating_tools_are_strictly_classified() {
        assert!(is_mutating_tool("clean_dev_bloat"));
        assert!(is_mutating_tool("terminate_process"));
        assert!(is_mutating_tool("refresh_workstation"));
        assert!(!is_mutating_tool("scan_dev_bloat"));
        assert!(!is_mutating_tool("check_cache_bloat"));
        assert!(!is_mutating_tool("query_history"));
        assert!(!is_mutating_tool("check_dnf_updates"));
    }

    #[test]
    fn normalize_model_replaces_deprecated_models() {
        assert_eq!(normalize_model("gemini-2.5-flash"), DEFAULT_GEMINI_MODEL);
        assert_eq!(normalize_model("gemini-1.5-pro"), DEFAULT_GEMINI_MODEL);
        assert_eq!(normalize_model("gemini-4-neon"), "gemini-4-neon");
    }
}
