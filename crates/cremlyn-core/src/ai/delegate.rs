use std::path::PathBuf;
use std::sync::mpsc::RecvTimeoutError;
use std::time::Duration;

use serde::Deserialize;

use super::policy::{WorkspaceMode, WorkspacePolicy};
use super::session::{ConversationContext, ProviderSelection};
use super::subagents::{
    ChildRole, ChildSpec, ChildTaskId, DraftChildResult, DraftFinding, SubagentCoordinator,
};
use super::{AgentEventKind, AgentMode, AiEffort, TurnRequest, start_child_turn};
use crate::error::CremlynError;

pub fn delegate_workspace_question(
    coordinator: &mut SubagentCoordinator,
    policy: &WorkspacePolicy,
    provider: ProviderSelection,
    role: ChildRole,
    prompt: String,
) -> Result<ChildTaskId, CremlynError> {
    let workspace = policy.readonly(WorkspaceMode::Plan);
    let root = workspace.root().to_owned();
    coordinator.spawn_subagent(ChildSpec {
        role, prompt, roots: vec![root], time_budget: Duration::from_secs(120), turn_budget: 1,
    }, move |ctx| {
        ctx.begin_turn()?;
        let prompt = format!(
            "You are the {role:?} read-only subagent. Investigate only the question below. Verify project evidence with read tools. Return a JSON object with discussion and findings. Each finding has path (workspace-relative), optional line (one-based), and summary. Do not invent evidence.\n\n{}",
            ctx.prompt());
        let handle = start_child_turn(TurnRequest {
            provider, prompt, mode: AgentMode::Plan, conversation: ConversationContext::default(),
            status: None, history: None, previous_interaction_id: None, effort: AiEffort::Low,
            workspace_policy: Some(workspace), active_path: None, attachments: Vec::new(),
        })?;
        while !ctx.is_cancelled() {
            match handle.recv_timeout(Duration::from_millis(80)) {
                Ok(event) => match event.kind {
                    AgentEventKind::ToolStarted { name, .. } => { let _ = ctx.report(&format!("Reading with {name}")); }
                    AgentEventKind::Completed(reply) => return Ok(parse_findings(reply.text)),
                    AgentEventKind::Failed(message) => return Err(CremlynError::Ai(message)),
                    AgentEventKind::ApprovalRequired { .. } => {
                        handle.cancel();
                        return Err(CremlynError::Ai(String::from("read-only child requested a prohibited action")));
                    }
                    AgentEventKind::Cancelled => break,
                    _ => {}
                },
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            }
        }
        handle.cancel();
        Err(CremlynError::Ai(String::from("workspace child stopped")))
    })
}

#[derive(Deserialize)]
struct ModelFinding {
    path: PathBuf,
    line: Option<u32>,
    summary: String,
}

#[derive(Deserialize)]
struct ModelReport {
    #[serde(default)]
    findings: Vec<ModelFinding>,
    discussion: String,
}

fn parse_findings(text: String) -> DraftChildResult {
    let raw = text.trim();
    let raw = raw
        .strip_prefix("```json")
        .and_then(|raw| raw.strip_suffix("```"))
        .unwrap_or(raw);
    match serde_json::from_str::<ModelReport>(raw) {
        Ok(report) => DraftChildResult {
            findings: report
                .findings
                .into_iter()
                .take(24)
                .map(|finding| DraftFinding {
                    path: finding.path,
                    line: finding.line,
                    summary: finding.summary,
                })
                .collect(),
            discussion: super::truncate_inline(&report.discussion, 8_000),
        },
        Err(_) => DraftChildResult {
            findings: Vec::new(),
            discussion: super::truncate_inline(&text, 8_000),
        },
    }
}

pub(super) fn run_parallel(
    policy: &WorkspacePolicy,
    provider: &ProviderSelection,
    arguments: &serde_json::Value,
    cancelled: &dyn Fn() -> bool,
    progress: &mut dyn FnMut(String),
) -> Result<(String, String), CremlynError> {
    let tasks = arguments["tasks"]
        .as_array()
        .filter(|tasks| (1..=3).contains(&tasks.len()))
        .ok_or_else(|| {
            CremlynError::Ai(String::from("delegate requires one to three questions"))
        })?;
    let mut requests = Vec::with_capacity(tasks.len());
    for task in tasks {
        let role = match task["role"].as_str() {
            Some("explorer") => ChildRole::Explorer,
            Some("reviewer") => ChildRole::Reviewer,
            _ => return Err(CremlynError::Ai(String::from("unknown subagent role"))),
        };
        let prompt = task["question"]
            .as_str()
            .filter(|question| !question.trim().is_empty())
            .ok_or_else(|| {
                CremlynError::Ai(String::from(
                    "a read-only investigation question is required",
                ))
            })?;
        requests.push((role, prompt.to_owned()));
    }
    let mut coordinator = SubagentCoordinator::new(&[policy.root().to_owned()])?;
    let mut waiting = requests.len();
    for (role, prompt) in requests {
        delegate_workspace_question(&mut coordinator, policy, provider.clone(), role, prompt)?;
    }
    let mut failures = Vec::new();
    while waiting > 0 {
        if cancelled() {
            coordinator.cancel_all();
            return Err(CremlynError::Ai(String::from("delegation cancelled")));
        }
        use super::subagents::ChildEvent;
        for event in coordinator.poll_events() {
            let message = match event {
                ChildEvent::Started { id, role } => format!("{role:?} {} started", id.0),
                ChildEvent::Progress { id, message } => format!("Child {} · {message}", id.0),
                ChildEvent::Completed { id } => {
                    waiting -= 1;
                    format!("Child {} completed", id.0)
                }
                ChildEvent::Failed { id, message } => {
                    waiting -= 1;
                    let item = format!("Child {} failed: {message}", id.0);
                    failures.push(item.clone());
                    item
                }
                ChildEvent::Cancelled { id, timed_out } => {
                    waiting -= 1;
                    let item = format!(
                        "Child {} {}",
                        id.0,
                        if timed_out { "timed out" } else { "cancelled" }
                    );
                    failures.push(item.clone());
                    item
                }
            };
            progress(message);
        }
        if waiting > 0 {
            std::thread::sleep(Duration::from_millis(40));
        }
    }
    let reports = coordinator.completed();
    let json = serde_json::json!({"completed": reports, "errors": failures});
    Ok((
        format!("{} read-only investigations completed", reports.len()),
        json.to_string(),
    ))
}
