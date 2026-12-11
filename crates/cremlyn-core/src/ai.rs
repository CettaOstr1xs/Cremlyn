//! Redacted Gemini AI agent gateway using the v1 Interactions API with typed local tools.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::Read as _;
use std::net::{IpAddr, ToSocketAddrs};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::bloat::{DEFAULT_MIN_BLOAT_MIB, clean_bloat, default_bloat_root, scan_bloat};
use crate::env::{expand_tilde, load_workspace_roots, scan_workspaces};
use crate::error::CremlynError;
use crate::refresh::{RefreshOptions, execute_refresh, plan_refresh};
use crate::status::{SystemStatus, inspect_process, terminate_process};
use crate::store::{HistoryReport, HistoryStore, default_db_path, parse_window_secs};

pub mod attachments;
mod custom;
pub mod extensions;
pub mod lsp;
pub mod mcp;
pub mod patch;
mod responses;
pub mod runtime_extensions;
pub mod sandbox;
pub mod workspace;
mod workspace_actions;
pub use workspace_actions::apply_patch as apply_approved_workspace_patch;
mod delegate;
pub mod subagents;
pub use delegate::delegate_workspace_question;
pub mod policy;
mod protected_paths;
pub mod session;
mod stream;
mod turn;

#[cfg(test)]
use protected_paths::is_blocked_secret_path;
use protected_paths::{FileAccess, authorize_agent_path, read_agent_file};

pub use custom::{
    CustomAiProvider, CustomProviderDraft, EndpointKind, ProviderProbeResult, ProviderProtocol,
    ProviderRoute, ResolvedProviderRoute, ask_custom_ai_provider, list_custom_ai_providers,
    probe_custom_ai_provider, redact_custom_ai_message, remove_custom_ai_provider,
    resolve_custom_provider_route, save_custom_ai_provider, save_custom_ai_provider_with_route,
    select_custom_ai_provider, selected_custom_ai_provider,
};

pub use turn::{AgentEvent, AgentEventKind, ApprovalResponse, TurnHandle};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentMode {
    #[default]
    Chat,
    Diagnose,
    Plan,
    Build,
    Review,
}

impl AgentMode {
    pub fn label(self) -> &'static str {
        match self {
            Self::Chat => "chat",
            Self::Diagnose => "diagnose",
            Self::Plan => "plan",
            Self::Build => "build",
            Self::Review => "review",
        }
    }
}

pub struct TurnRequest {
    pub provider: session::ProviderSelection,
    pub mode: AgentMode,
    pub prompt: String,
    pub conversation: session::ConversationContext,
    pub status: Option<SystemStatus>,
    pub history: Option<HistoryReport>,
    pub previous_interaction_id: Option<String>,
    pub effort: AiEffort,
    pub workspace_policy: Option<policy::WorkspacePolicy>,
    pub active_path: Option<PathBuf>,
    pub attachments: Vec<attachments::AttachmentPreview>,
}

pub fn start_turn(request: TurnRequest) -> Result<TurnHandle, CremlynError> {
    start_turn_internal(request, true)
}

fn start_child_turn(request: TurnRequest) -> Result<TurnHandle, CremlynError> {
    start_turn_internal(request, false)
}

fn start_turn_internal(
    request: TurnRequest,
    user_extensions: bool,
) -> Result<TurnHandle, CremlynError> {
    let policy_mode = request
        .workspace_policy
        .as_ref()
        .map(policy::WorkspacePolicy::mode);
    let expected_mode = match request.mode {
        AgentMode::Plan => Some(policy::WorkspaceMode::Plan),
        AgentMode::Build => Some(policy::WorkspaceMode::Build),
        AgentMode::Review => Some(policy::WorkspaceMode::Review),
        AgentMode::Chat | AgentMode::Diagnose => None,
    };
    if expected_mode != policy_mode {
        return Err(CremlynError::Ai(String::from(
            "the selected mode needs a matching workspace policy",
        )));
    }
    if request
        .attachments
        .iter()
        .any(|attachment| attachment.image_dimensions().is_some())
        && !provider_capabilities(&request.provider).images
    {
        return Err(CremlynError::Ai(String::from(
            "image input is unavailable for the selected model",
        )));
    }
    let gateway = gateway_for_selection(&request.provider)?.with_effort(request.effort);
    turn::spawn_turn(crate::store::new_chat_session_id("turn"), move |turn| {
        turn.set_redaction_secret(&gateway.api_key);
        let mut execution = AgentExecution {
            progress: None,
            turn: Some(turn),
            mode: request.mode,
            policy: request.workspace_policy.as_ref(),
            active_path: request.active_path.as_deref(),
            attachments: &request.attachments,
            prepared: None,
            stream: provider_capabilities(&request.provider).streaming,
            user_extensions,
            selection: Some(&request.provider),
            delegated: false,
        };
        execution.hooks(extensions::HookEvent::BeforeTurn)?;
        let mut result = gateway.run_with_execution(
            &request.prompt,
            request.status.as_ref(),
            request.history.as_ref(),
            request.previous_interaction_id.as_deref(),
            &request.conversation,
            &mut execution,
        )?;
        for _ in 0..MAX_TOOL_ROUNDS {
            match result {
                AgentTurn::Completed(reply) => {
                    if let Err(err) = execution.hooks(extensions::HookEvent::AfterTurn)
                        && let Some(turn) = execution.turn.as_deref_mut()
                    {
                        turn.tool_finished("hook", "after-turn hook", &err.to_string());
                    }
                    return Ok(reply);
                }
                AgentTurn::NeedsApproval(pending) => {
                    let turn = execution.turn.as_deref_mut().ok_or_else(|| {
                        CremlynError::Ai(String::from("turn control unavailable"))
                    })?;
                    let approved = turn.approval(&pending)? == ApprovalResponse::Approve;
                    turn.check_cancelled()?;
                    result = gateway.continue_with_execution(&pending, approved, &mut execution)?;
                }
            }
        }
        Err(CremlynError::Ai(String::from(
            "agent reached maximum approval rounds",
        )))
    })
}

pub fn gateway_for_selection(
    selection: &session::ProviderSelection,
) -> Result<GeminiGateway, CremlynError> {
    match selection {
        session::ProviderSelection::Builtin { model } => GeminiGateway::from_env(Some(model)),
        session::ProviderSelection::Custom { id, .. } => {
            let profile = list_custom_ai_providers()?
                .into_iter()
                .find(|p| &p.id == id)
                .ok_or_else(|| {
                    CremlynError::Ai(String::from("saved custom provider is unavailable"))
                })?;
            if session::ProviderSelection::custom(&profile) != *selection {
                return Err(CremlynError::Ai(String::from(
                    "custom provider changed; select it again before sending",
                )));
            }
            GeminiGateway::for_custom(&profile)
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct ProviderCapabilities {
    pub protocol: Option<ProviderProtocol>,
    pub tools: bool,
    pub streaming: bool,
    pub images: bool,
}

pub fn provider_capabilities(selection: &session::ProviderSelection) -> ProviderCapabilities {
    let protocol = match selection {
        session::ProviderSelection::Builtin { model } => match provider_for_model(model) {
            AiProvider::OpenAi | AiProvider::DeepSeek => Some(ProviderProtocol::ChatCompletions),
            _ => None,
        },
        session::ProviderSelection::Custom { route, .. } => Some(route.protocol),
    };
    let images = match selection {
        session::ProviderSelection::Custom { route, .. } => route.images,
        session::ProviderSelection::Builtin { model } => {
            model.starts_with("gpt-4o") || model.starts_with("gpt-4.1")
        }
    };
    let streaming = match selection {
        session::ProviderSelection::Custom { route, .. } => route.streaming,
        session::ProviderSelection::Builtin { .. } => true,
    };
    ProviderCapabilities {
        protocol,
        tools: true,
        streaming,
        images,
    }
}

pub fn attachment_capabilities(
    selection: &session::ProviderSelection,
) -> attachments::AttachmentCapabilities {
    if provider_capabilities(selection).images {
        attachments::AttachmentCapabilities::TEXT_AND_IMAGES
    } else {
        attachments::AttachmentCapabilities::TEXT_ONLY
    }
}

struct AgentExecution<'a> {
    progress: Option<&'a mut dyn FnMut(&str)>,
    turn: Option<&'a mut turn::TurnContext>,
    mode: AgentMode,
    policy: Option<&'a policy::WorkspacePolicy>,
    active_path: Option<&'a Path>,
    selection: Option<&'a session::ProviderSelection>,
    delegated: bool,
    attachments: &'a [attachments::AttachmentPreview],
    prepared: Option<workspace_actions::PreparedAction>,
    stream: bool,
    user_extensions: bool,
}

impl<'a> AgentExecution<'a> {
    fn legacy(progress: &'a mut dyn FnMut(&str)) -> Self {
        Self {
            progress: Some(progress),
            turn: None,
            mode: AgentMode::Diagnose,
            policy: None,
            active_path: None,
            selection: None,
            delegated: false,
            attachments: &[],
            prepared: None,
            stream: false,
            user_extensions: false,
        }
    }

    fn progress(&mut self, message: &str) {
        if let Some(callback) = &mut self.progress {
            callback(message);
        }
    }

    fn check_cancelled(&self) -> Result<(), CremlynError> {
        self.turn
            .as_deref()
            .map_or(Ok(()), turn::TurnContext::check_cancelled)
    }

    fn tools_enabled(&self) -> bool {
        self.mode != AgentMode::Chat
    }

    fn declarations(&self) -> Value {
        if !self.tools_enabled() {
            return json!([]);
        }
        let existing = tool_declarations();
        if let Some(policy) = self.policy {
            return workspace_actions::workspace_tools(
                &existing,
                policy.mode() == policy::WorkspaceMode::Build,
                self.user_extensions,
            );
        }
        Value::Array(
            existing
                .as_array()
                .into_iter()
                .flatten()
                .filter(|tool| !matches!(tool["name"].as_str(), Some("run_command" | "write_file")))
                .cloned()
                .collect(),
        )
    }

    fn payload_tools(&self, payload: &mut Value, tools: Value) {
        if self.tools_enabled() {
            payload["tools"] = tools;
        }
    }

    fn prepare_write(
        &mut self,
        call: &ParsedFunctionCall,
    ) -> Result<(String, String), CremlynError> {
        self.check_cancelled()?;
        if matches!(
            self.mode,
            AgentMode::Chat | AgentMode::Plan | AgentMode::Review
        ) {
            return Err(policy::denied());
        }
        if let Some(policy) = self.policy {
            let (prepared, title, preview) =
                workspace_actions::prepare(policy, &call.name, &call.arguments)?;
            self.prepared = Some(prepared);
            Ok((title, preview))
        } else if matches!(
            call.name.as_str(),
            "run_command" | "write_file" | "apply_patch" | "mcp_call"
        ) {
            Err(CremlynError::Ai(String::from(
                "select a workspace and use Build mode for commands or edits",
            )))
        } else {
            preview_mutating_tool(&call.name, &call.arguments)
        }
    }

    fn user_message(&self, text: &str, protocol: ProviderProtocol) -> Value {
        use base64::Engine as _;
        let images = self
            .attachments
            .iter()
            .filter_map(|attachment| {
                let bytes = match attachment.part() {
                    attachments::AttachmentPart::Png(bytes)
                    | attachments::AttachmentPart::Jpeg(bytes) => bytes.as_ref(),
                    attachments::AttachmentPart::Text(_) => return None,
                };
                let url = format!(
                    "data:{};base64,{}",
                    attachment.part().mime_type(),
                    base64::engine::general_purpose::STANDARD.encode(bytes)
                );
                Some(match protocol {
                    ProviderProtocol::ChatCompletions => {
                        json!({"type":"image_url","image_url":{"url":url}})
                    }
                    ProviderProtocol::Responses => {
                        json!({"type":"input_image","image_url":url,"detail":"auto"})
                    }
                })
            })
            .collect::<Vec<_>>();
        if images.is_empty() {
            return json!({"role":"user","content":text});
        }
        let text_type = if protocol == ProviderProtocol::Responses {
            "input_text"
        } else {
            "text"
        };
        let mut content = vec![json!({"type":text_type,"text":text})];
        content.extend(images);
        json!({"role":"user","content":content})
    }

    fn post(
        &mut self,
        agent: &ureq::Agent,
        endpoint: &str,
        headers: &[(&str, &str)],
        payload: &Value,
        protocol: stream::StreamProtocol,
    ) -> Result<(u16, String), CremlynError> {
        if let Some(turn) = &mut self.turn {
            let mut payload = payload.clone();
            if self.stream {
                payload["stream"] = json!(true);
            }
            let reply = stream::post_json(endpoint, headers, &payload, protocol, turn)?;
            Ok((reply.status, reply.body))
        } else {
            let mut request = agent.post(endpoint);
            for (name, value) in headers {
                request = request.header(*name, *value);
            }
            let result = request
                .send_json(payload)
                .map_err(|_| CremlynError::Ai(String::from("provider network request failed")))?;
            read_http_response(result)
        }
    }

    fn hooks(&mut self, event: extensions::HookEvent) -> Result<(), CremlynError> {
        let Some(policy) = self.policy.filter(|_| self.user_extensions) else {
            return Ok(());
        };
        let cancelled = || {
            self.turn
                .as_deref()
                .is_some_and(turn::TurnContext::cancelled)
        };
        let results = runtime_extensions::run_hooks(policy, event, cancelled)?;
        for result in results {
            if let Some(turn) = &mut self.turn {
                turn.tool_finished("hook", "workspace hook", &result);
            }
        }
        Ok(())
    }

    fn read_tool(
        &mut self,
        call: &ParsedFunctionCall,
        redactions: &mut usize,
    ) -> Result<(String, String, bool), CremlynError> {
        self.check_cancelled()?;
        if !self.tools_enabled() {
            return Err(CremlynError::Ai(String::from(
                "Chat mode does not execute tools",
            )));
        }
        if let Some(turn) = &mut self.turn {
            turn.tool_started(&call.id, &call.name)?;
        }
        self.progress(&describe_tool_progress(&call.name, &call.arguments));
        let result = if let Some(policy) = self.policy {
            let cancel = self
                .turn
                .as_deref()
                .map(turn::TurnContext::cancellation_check);
            let cancelled = || cancel.as_ref().is_some_and(|check| check());
            let local = if call.name == "delegate" {
                if !self.user_extensions || self.delegated {
                    Err(CremlynError::Ai(String::from(
                        "only one delegation batch can run per parent turn",
                    )))
                } else if let Some(selection) = self.selection {
                    self.delegated = true;
                    delegate::run_parallel(
                        policy,
                        selection,
                        &call.arguments,
                        &cancelled,
                        &mut |message| {
                            if let Some(turn) = &mut self.turn {
                                turn.tool_finished(&call.id, "subagent", &message);
                            }
                        },
                    )
                } else {
                    Err(policy::denied())
                }
            } else if self.user_extensions
                && matches!(call.name.as_str(), "mcp_tools" | "mcp_resource")
            {
                runtime_extensions::mcp_read(policy, &call.name, &call.arguments, &cancelled)
                    .map(|reply| (String::from("Queried configured MCP server"), reply))
            } else {
                workspace_actions::read(policy, call)
            };
            match local {
                Ok((summary, output)) => {
                    let clean = redact_secrets(&output);
                    *redactions += clean.redactions;
                    (clean.text, redact_secrets(&summary).text, false)
                }
                Err(err) => (
                    redact_secrets(&err.to_string()).text,
                    String::from("not available in workspace"),
                    true,
                ),
            }
        } else {
            run_readonly_tool_with_status(&call.name, &call.arguments, redactions)
        };
        if let Some(turn) = &mut self.turn {
            turn.tool_finished(&call.id, &call.name, &result.1);
        }
        Ok(result)
    }

    fn write_tool(
        &mut self,
        pending: &PendingToolApproval,
    ) -> Result<(String, String), CremlynError> {
        self.check_cancelled()?;
        if matches!(
            self.mode,
            AgentMode::Chat | AgentMode::Plan | AgentMode::Review
        ) {
            return Err(CremlynError::Ai(String::from(
                "selected mode does not allow mutations",
            )));
        }
        if let Some(turn) = &mut self.turn {
            turn.tool_started(&pending.call_id, &pending.tool_name)?;
        }
        let result = if let Some(policy) = self.policy {
            let action = self.prepared.take().ok_or_else(policy::denied)?;
            let cancelled = || {
                self.turn
                    .as_deref()
                    .is_some_and(turn::TurnContext::cancelled)
            };
            let patch = matches!(action, workspace_actions::PreparedAction::Patch(_));
            let result = workspace_actions::apply(policy, action, cancelled);
            if patch
                && result.is_ok()
                && let Err(err) = self.hooks(extensions::HookEvent::AfterPatch)
                && let Some(turn) = &mut self.turn
            {
                turn.tool_finished("hook", "after-patch hook", &err.to_string());
            }
            result
        } else if matches!(
            pending.tool_name.as_str(),
            "run_command" | "write_file" | "apply_patch" | "mcp_call"
        ) {
            Err(policy::denied())
        } else {
            execute_approved_mutating_tool(&pending.tool_name, &pending.arguments)
        };
        if let Some(turn) = &mut self.turn {
            turn.tool_finished(
                &pending.call_id,
                &pending.tool_name,
                result
                    .as_ref()
                    .map(|(summary, _)| summary.as_str())
                    .unwrap_or("failed"),
            );
        }
        result
    }
}

/// Default Gemini model (fast, high-throughput 3.5 model with Interactions API support).
pub const DEFAULT_GEMINI_MODEL: &str = "gemini-3.5-flash-lite";

const FALLBACK_GEMINI_MODEL: &str = "gemini-4-hydrogen";
const INTERACTIONS_ENDPOINT: &str = "https://generativelanguage.googleapis.com/v1/interactions";
const OPENAI_CHAT_ENDPOINT: &str = "https://api.openai.com/v1/chat/completions";
const DEEPSEEK_CHAT_ENDPOINT: &str = "https://api.deepseek.com/chat/completions";
const ANTHROPIC_MESSAGES_ENDPOINT: &str = "https://api.anthropic.com/v1/messages";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const API_REVISION: &str = "2026-05-20";
const HTTP_TIMEOUT: Duration = Duration::from_secs(90);
const WEB_TOOL_TIMEOUT: Duration = Duration::from_secs(15);
const RETRY_DELAY_503: Duration = Duration::from_millis(1_500);
const MAX_TOOL_ROUNDS: usize = 8;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AiProvider {
    Gemini,
    OpenAi,
    Anthropic,
    DeepSeek,
}

impl AiProvider {
    fn label(self) -> &'static str {
        match self {
            Self::Gemini => "Google Gemini",
            Self::OpenAi => "OpenAI ChatGPT",
            Self::Anthropic => "Anthropic Claude",
            Self::DeepSeek => "DeepSeek",
        }
    }

    fn key_env_vars(self) -> &'static [&'static str] {
        match self {
            Self::Gemini => &["GEMINI_API_KEY", "GOOGLE_API_KEY"],
            Self::OpenAi => &["OPENAI_API_KEY", "CHATGPT_API_KEY"],
            Self::Anthropic => &["ANTHROPIC_API_KEY", "CLAUDE_API_KEY"],
            Self::DeepSeek => &["DEEPSEEK_API_KEY"],
        }
    }

    fn key_filenames(self) -> &'static [&'static str] {
        match self {
            Self::Gemini => &["gemini.key"],
            Self::OpenAi => &["openai.key", "chatgpt.key"],
            Self::Anthropic => &["anthropic.key", "claude.key"],
            Self::DeepSeek => &["deepseek.key"],
        }
    }

    fn default_model(self) -> &'static str {
        match self {
            Self::Gemini => DEFAULT_GEMINI_MODEL,
            Self::OpenAi => "gpt-4.1-mini",
            Self::Anthropic => "claude-sonnet-4-20250514",
            Self::DeepSeek => "deepseek-chat",
        }
    }
}

fn provider_for_model(model: &str) -> AiProvider {
    let lower = model.trim().to_ascii_lowercase();
    if lower.starts_with("anthropic:") || lower.starts_with("claude") {
        AiProvider::Anthropic
    } else if lower.starts_with("deepseek") {
        AiProvider::DeepSeek
    } else if lower.starts_with("openai:")
        || lower.starts_with("chatgpt")
        || lower.starts_with("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        AiProvider::OpenAi
    } else {
        AiProvider::Gemini
    }
}

const SYSTEM_INSTRUCTION: &str = "\
You are Cremlyn AI, a full-capability general-purpose developer and Linux workstation \
agent (Fedora, CachyOS / Arch / EndeavourOS, Ubuntu / Debian) running inside the Cremlyn terminal dashboard. \
You are NOT limited to system monitoring — help the user with ANY task: coding, web research, \
inspecting websites or GitHub repos, installing skills/packages, debugging projects, file edits, \
devops, or Linux workstation diagnostics. \
You have automatic read-only tools: \
web_search, fetch_url, list_projects, list_directory, read_file, search_files, scan_dev_bloat, \
check_cache_bloat, query_history, inspect_process, check_systemd_errors, and check_system_updates. \
USE THEM proactively whenever the user asks about a URL, website, GitHub repo, project file, \
codebase, or system state instead of guessing or saying you cannot browse/access files. \
You also have confirmation-gated action tools: \
run_command, write_file, clean_dev_bloat, terminate_process, and refresh_workstation. \
These ALWAYS pause and show the user an interactive approval modal before executing anything; \
use them proactively whenever the user asks you to install a skill/package, clone a repo, edit a \
file, run a command, clean bloat, or kill a process (never claim you cannot run commands or install \
repos — propose the exact tool call so the user can approve it with one keypress!). \
STRICT RULE: Never use emojis or pictographs anywhere in your replies — use plain text only. \
Keep replies concise, concrete, and formatted cleanly for a terminal chat pane.";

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
    /// Serialized message stack for stateless OpenAI / DeepSeek / Claude continuations.
    #[serde(skip)]
    pub continuation_messages: Option<Vec<Value>>,
}

/// Outcome of an agent turn: either a finished reply or a paused permission request.
#[derive(Debug, Clone, Serialize)]
pub enum AgentTurn {
    /// Turn completed with a final assistant response.
    Completed(AiReply),
    /// Turn paused because the model requested a mutating action requiring user confirmation.
    NeedsApproval(PendingToolApproval),
}

/// Reasoning effort level controlling thinking mode and latency on Gemini models.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AiEffort {
    /// Instant / minimal thinking (`low` on Gemini). Fastest replies.
    #[default]
    Low,
    /// Balanced thinking (`medium` on Gemini).
    Medium,
    /// Deep multi-step reasoning (`high` on Gemini).
    High,
}

impl AiEffort {
    /// Short lowercase label for status badges and `/effort`.
    pub fn label(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    /// Human-readable description for the interactive `/effort` picker.
    pub fn description(self) -> &'static str {
        match self {
            Self::Low => "Fast / minimal thinking (lowest latency)",
            Self::Medium => "Balanced reasoning (moderate thinking budget)",
            Self::High => "Deep reasoning (extended thinking & analysis)",
        }
    }

    /// All effort tiers in display order.
    pub fn all() -> [Self; 3] {
        [Self::Low, Self::Medium, Self::High]
    }

    /// Parse user input like `low`/`fast`/`off`, `medium`/`med`/`balanced`, `high`/`deep`/`think`.
    pub fn parse_input(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "low" | "fast" | "instant" | "off" | "minimal" | "none" => Some(Self::Low),
            "medium" | "med" | "balanced" | "default" | "normal" => Some(Self::Medium),
            "high" | "deep" | "think" | "thinking" | "max" => Some(Self::High),
            _ => None,
        }
    }

    fn gemini_thinking_level(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }
}

/// Curated model entry shown in the interactive `/model` picker.
#[derive(Debug, Clone)]
pub struct AiModelPreset {
    /// Exact API model identifier.
    pub id: &'static str,
    /// Short provider label (`Google Gemini`).
    pub provider_label: &'static str,
    /// Concise role / speed summary.
    pub summary: &'static str,
    /// Whether the Gemini API key is currently configured.
    pub key_ready: bool,
}

/// Live key readiness and masked preview for an AI provider shown in Settings -> AI API Keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiProviderKeyStatus {
    /// Stable lowercase identifier (`gemini`, `openai`, `anthropic`, `deepseek`).
    pub id: &'static str,
    /// Display name (`Google Gemini`, `OpenAI ChatGPT`, `Anthropic Claude`, `DeepSeek`).
    pub label: &'static str,
    /// Primary environment variable checked first.
    pub env_hint: &'static str,
    /// Local XDG key file path (`~/.config/cremlyn/<provider>.key`).
    pub file_path: PathBuf,
    /// Where the active key comes from (`Some("env")` or `Some("saved (0600)")`), if set.
    pub source: Option<String>,
    /// Masked preview (`AIza••••abcd` or `sk-p••••1234`); never exposes the full secret.
    pub masked_preview: Option<String>,
}

/// Return curated Google Gemini presets for `/model` (use `[c]` custom ID for any ChatGPT/Claude/DeepSeek model).
pub fn curated_ai_models() -> Vec<AiModelPreset> {
    let has_gemini = resolve_key_for_provider(AiProvider::Gemini).is_some();
    vec![
        AiModelPreset {
            id: DEFAULT_GEMINI_MODEL,
            provider_label: "Google Gemini",
            summary: "Default · fastest 3.5 Flash-Lite, lowest latency",
            key_ready: has_gemini,
        },
        AiModelPreset {
            id: "gemini-4-hydrogen",
            provider_label: "Google Gemini",
            summary: "Gemini 4 Hydrogen · balanced agentic & multimodal",
            key_ready: has_gemini,
        },
        AiModelPreset {
            id: "gemini-4-neon",
            provider_label: "Google Gemini",
            summary: "Gemini 4 Neon · frontier intelligence, fast reply",
            key_ready: has_gemini,
        },
        AiModelPreset {
            id: "gemini-4-carbon",
            provider_label: "Google Gemini",
            summary: "Gemini 4 Carbon · deepest reasoning & research",
            key_ready: has_gemini,
        },
    ]
}

/// Multi-provider synchronous AI client & tool-calling agent (Gemini, ChatGPT, Claude, DeepSeek).
#[derive(Clone)]
pub struct GeminiGateway {
    provider: AiProvider,
    api_key: String,
    model: String,
    effort: AiEffort,
    custom_route: Option<(String, ProviderProtocol)>,
}

impl GeminiGateway {
    /// Create a gateway for `model_override` (or auto-detect the first configured provider key).
    ///
    /// Supports `GEMINI_API_KEY` (`~/.config/cremlyn/gemini.key`), `OPENAI_API_KEY` (`openai.key`),
    /// `ANTHROPIC_API_KEY` (`anthropic.key` / `claude.key`), and `DEEPSEEK_API_KEY` (`deepseek.key`).
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] if the required provider API key is missing.
    pub fn from_env(model_override: Option<&str>) -> Result<Self, CremlynError> {
        let explicit = model_override
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToString::to_string)
            .or_else(|| {
                env::var("CREMLYN_AI_MODEL")
                    .ok()
                    .or_else(|| env::var("CREMLYN_GEMINI_MODEL").ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            });

        let (model, provider) = match explicit {
            Some(req) => {
                let norm = normalize_model(&req);
                let prov = provider_for_model(&norm);
                (norm, prov)
            }
            None => {
                let first_ready = [
                    AiProvider::Gemini,
                    AiProvider::OpenAi,
                    AiProvider::Anthropic,
                    AiProvider::DeepSeek,
                ]
                .into_iter()
                .find(|&p| resolve_key_for_provider(p).is_some());
                let prov = first_ready.unwrap_or(AiProvider::Gemini);
                (String::from(prov.default_model()), prov)
            }
        };

        let api_key = resolve_key_for_provider(provider).ok_or_else(|| {
            let env_hint = provider.key_env_vars().join(" / ");
            let file_hint = provider_key_path(provider.key_filenames()[0]);
            if explicit_missing_any_key(explicit_was_given(model_override)) {
                CremlynError::Ai(format!(
                    "no AI API key configured — export GEMINI_API_KEY, OPENAI_API_KEY, ANTHROPIC_API_KEY, or DEEPSEEK_API_KEY (or save under {})",
                    default_config_cremlyn_dir().display()
                ))
            } else {
                CremlynError::Ai(format!(
                    "missing {} API key for `{model}` — export {env_hint} or save it to {}",
                    provider.label(),
                    file_hint.display()
                ))
            }
        })?;

        Ok(Self {
            provider,
            api_key,
            model,
            effort: AiEffort::default(),
            custom_route: None,
        })
    }

    pub fn for_custom(profile: &CustomAiProvider) -> Result<Self, CremlynError> {
        let (endpoint, key) = custom::load_custom_gateway(profile)?;
        Ok(Self {
            provider: AiProvider::OpenAi,
            api_key: key.unwrap_or_default(),
            model: profile.model.clone(),
            effort: AiEffort::default(),
            custom_route: Some((endpoint, profile.route.protocol)),
        })
    }

    /// Override the reasoning effort level on this gateway.
    #[must_use]
    pub fn with_effort(mut self, effort: AiEffort) -> Self {
        self.effort = effort;
        self
    }

    /// Active reasoning effort level.
    pub fn effort(&self) -> AiEffort {
        self.effort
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
        let mut noop = |_: &str| {};
        self.run_agent_turn_with_progress(
            user_prompt,
            status,
            history,
            previous_interaction_id,
            &mut noop,
        )
    }

    /// Like [`Self::run_agent_turn`], emitting live human-readable progress messages
    /// as prompts are sent, local tools execute, and responses are synthesized.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] on HTTP failure, non-2xx API error, or malformed output.
    pub fn run_agent_turn_with_progress(
        &self,
        user_prompt: &str,
        status: &SystemStatus,
        history: Option<&HistoryReport>,
        previous_interaction_id: Option<&str>,
        on_progress: &mut dyn FnMut(&str),
    ) -> Result<AgentTurn, CremlynError> {
        self.run_agent_turn_with_context(
            user_prompt,
            status,
            history,
            previous_interaction_id,
            &session::ConversationContext::default(),
            on_progress,
        )
    }

    pub fn run_agent_turn_with_context(
        &self,
        user_prompt: &str,
        status: &SystemStatus,
        history: Option<&HistoryReport>,
        previous_interaction_id: Option<&str>,
        conversation: &session::ConversationContext,
        on_progress: &mut dyn FnMut(&str),
    ) -> Result<AgentTurn, CremlynError> {
        self.run_with_execution(
            user_prompt,
            Some(status),
            history,
            previous_interaction_id,
            conversation,
            &mut AgentExecution::legacy(on_progress),
        )
    }

    fn run_with_execution(
        &self,
        user_prompt: &str,
        status: Option<&SystemStatus>,
        history: Option<&HistoryReport>,
        previous_interaction_id: Option<&str>,
        conversation: &session::ConversationContext,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        execution.check_cancelled()?;
        let diagnostics = if execution.mode == AgentMode::Diagnose {
            let status = status.ok_or_else(|| {
                CremlynError::Ai(String::from("diagnostic snapshot is unavailable"))
            })?;
            Some(build_diagnostic_context(status, history))
        } else {
            None
        };
        let prompt_clean = redact_secrets(user_prompt);
        let redactions = diagnostics.as_ref().map_or(0, |d| d.redactions) + prompt_clean.redactions;
        execution.progress(&describe_initial_progress(
            &self.model,
            self.effort,
            &prompt_clean.text,
        ));
        let mut combined_input = match diagnostics {
            Some(context) => format!(
                "=== Workstation Telemetry (Redacted) ===\n{}\n=== User Question ===\n{}",
                context.text, prompt_clean.text
            ),
            None => prompt_clean.text,
        };
        if let Some(policy) = execution.policy {
            let context =
                workspace::WorkspaceContext::load(policy.root(), execution.active_path, policy)?;
            combined_input = format!("{}\n\n{combined_input}", context.advisory_prompt());
        }
        for attachment in execution.attachments {
            if let attachments::AttachmentPart::Text(text) = attachment.part() {
                combined_input.push_str(&format!(
                    "\n\nUser attachment {}:\n{}",
                    redact_secrets(attachment.name()).text,
                    redact_secrets(text).text
                ));
            }
        }
        let earlier = conversation.messages_with_summary();
        if self
            .custom_route
            .as_ref()
            .is_some_and(|(_, protocol)| *protocol == ProviderProtocol::Responses)
        {
            let mut input: Vec<_> = earlier
                .into_iter()
                .map(|(role, text)| json!({"role":role,"content":text}))
                .collect();
            input.push(execution.user_message(&combined_input, ProviderProtocol::Responses));
            return self.drive_responses_tool_loop(input, Vec::new(), redactions, execution);
        }
        match self.provider {
            AiProvider::Gemini => {
                let mut prompt = combined_input;
                if !earlier.is_empty() {
                    prompt = format!(
                        "=== Previous conversation ===\n{}\n{prompt}",
                        earlier
                            .iter()
                            .map(|(role, text)| format!("{role}: {text}"))
                            .collect::<Vec<_>>()
                            .join("\n")
                    );
                }
                let result = self.drive_tool_loop(
                    json!(prompt),
                    previous_interaction_id.map(ToString::to_string),
                    self.model.clone(),
                    Vec::new(),
                    redactions,
                    execution,
                );
                if previous_interaction_id.is_some()
                    && let Err(CremlynError::Ai(err)) = &result
                    && (err.starts_with("HTTP 404:") || err.starts_with("HTTP 410:"))
                {
                    return self.drive_tool_loop(
                        json!(prompt),
                        None,
                        self.model.clone(),
                        Vec::new(),
                        redactions,
                        execution,
                    );
                }
                result
            }
            AiProvider::OpenAi | AiProvider::DeepSeek => {
                let mut messages = Vec::new();
                if execution.tools_enabled() {
                    messages.push(json!({ "role": "system", "content": SYSTEM_INSTRUCTION }));
                }
                messages.extend(
                    earlier
                        .into_iter()
                        .map(|(role, text)| json!({"role": role, "content": text})),
                );
                messages.push(
                    execution.user_message(&combined_input, ProviderProtocol::ChatCompletions),
                );
                self.drive_openai_tool_loop(
                    messages,
                    self.model.clone(),
                    Vec::new(),
                    redactions,
                    execution,
                )
            }
            AiProvider::Anthropic => {
                let mut messages: Vec<_> = earlier
                    .into_iter()
                    .map(|(role, text)| json!({"role": role, "content": text}))
                    .collect();
                messages.push(json!({ "role": "user", "content": combined_input }));
                self.drive_anthropic_tool_loop(
                    messages,
                    self.model.clone(),
                    Vec::new(),
                    redactions,
                    execution,
                )
            }
        }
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
        let mut noop = |_: &str| {};
        self.resolve_approval_with_progress(pending, approved, &mut noop)
    }

    /// Like [`Self::resolve_approval`], emitting live progress status updates.
    ///
    /// # Errors
    ///
    /// Returns [`CremlynError::Ai`] on HTTP failure or malformed follow-up output.
    pub fn resolve_approval_with_progress(
        &self,
        pending: &PendingToolApproval,
        approved: bool,
        on_progress: &mut dyn FnMut(&str),
    ) -> Result<AgentTurn, CremlynError> {
        self.continue_with_execution(pending, approved, &mut AgentExecution::legacy(on_progress))
    }

    fn continue_with_execution(
        &self,
        pending: &PendingToolApproval,
        approved: bool,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        let mut tools_used = pending.tools_so_far.clone();
        let mut redactions = pending.redactions_applied;

        let (result_json, is_error) = if approved {
            execution.progress(&format!(
                "Running approved action: {}...",
                pending.action_title
            ));
            match execution.write_tool(pending) {
                Ok((summary, output)) => {
                    let clean = redact_secrets(&output);
                    redactions += clean.redactions;
                    tools_used.push(ToolExecutionLog {
                        tool: pending.tool_name.clone(),
                        summary: summary.clone(),
                    });
                    execution.progress(&format!(
                        "Sending `{}` result ({summary}) to {}...",
                        pending.tool_name,
                        short_model_name(&pending.model)
                    ));
                    (clean.text, false)
                }
                Err(err) => {
                    tools_used.push(ToolExecutionLog {
                        tool: pending.tool_name.clone(),
                        summary: format!("failed: {err}"),
                    });
                    execution.progress(&format!(
                        "Reporting tool error to {}...",
                        short_model_name(&pending.model)
                    ));
                    (format!("Error executing tool: {err}"), true)
                }
            }
        } else {
            tools_used.push(ToolExecutionLog {
                tool: pending.tool_name.clone(),
                summary: String::from("denied by user"),
            });
            execution.progress(&format!(
                "Notifying {} that action was cancelled...",
                short_model_name(&pending.model)
            ));
            (
                String::from(
                    "User explicitly DENIED permission for this action. Acknowledge politely and \
                     do not retry the same mutating action.",
                ),
                false,
            )
        };

        if self
            .custom_route
            .as_ref()
            .is_some_and(|(_, protocol)| *protocol == ProviderProtocol::Responses)
        {
            let mut input = pending.continuation_messages.clone().unwrap_or_default();
            input.push(responses::function_output(&pending.call_id, &result_json));
            return self.drive_responses_tool_loop(input, tools_used, redactions, execution);
        }
        match self.provider {
            AiProvider::Gemini => {
                let mut results = pending.continuation_messages.clone().unwrap_or_default();
                results.push(gemini_tool_result(
                    &pending.tool_name,
                    &pending.call_id,
                    &result_json,
                    is_error,
                ));

                self.drive_tool_loop(
                    Value::Array(results),
                    Some(pending.interaction_id.clone()),
                    pending.model.clone(),
                    tools_used,
                    redactions,
                    execution,
                )
            }
            AiProvider::OpenAi | AiProvider::DeepSeek => {
                let mut messages = pending.continuation_messages.clone().unwrap_or_default();
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": pending.call_id,
                    "content": result_json,
                }));
                self.drive_openai_tool_loop(
                    messages,
                    pending.model.clone(),
                    tools_used,
                    redactions,
                    execution,
                )
            }
            AiProvider::Anthropic => {
                let mut messages = pending.continuation_messages.clone().unwrap_or_default();
                let result = anthropic_tool_result(&pending.call_id, &result_json, is_error);
                let previous = messages
                    .last_mut()
                    .filter(|message| message["role"] == "user")
                    .and_then(|message| message["content"].as_array_mut());
                if let Some(content) = previous {
                    content.push(result);
                } else {
                    messages.push(json!({"role":"user","content":[result]}));
                }

                self.drive_anthropic_tool_loop(
                    messages,
                    pending.model.clone(),
                    tools_used,
                    redactions,
                    execution,
                )
            }
        }
    }

    fn drive_tool_loop(
        &self,
        initial_input: Value,
        mut prev_id: Option<String>,
        mut active_model: String,
        mut tools_used: Vec<ToolExecutionLog>,
        mut redactions: usize,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        let config = ureq::Agent::config_builder()
            .timeout_global(Some(HTTP_TIMEOUT))
            .http_status_as_error(false)
            .build();
        let agent: ureq::Agent = config.into();
        let tools_schema = execution.declarations();

        let mut next_input = initial_input;

        for _round in 0..MAX_TOOL_ROUNDS {
            let (body, used_model) = send_with_503_fallback(
                &agent,
                &self.api_key,
                &active_model,
                self.effort,
                &next_input,
                &tools_schema,
                prev_id.as_deref(),
                execution,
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
            let mut last_tool_note = String::new();

            let mut calls = calls.into_iter();
            while let Some(call) = calls.next() {
                if is_mutating_tool(&call.name) {
                    if matches!(
                        execution.mode,
                        AgentMode::Chat | AgentMode::Plan | AgentMode::Review
                    ) {
                        return Err(CremlynError::Ai(String::from(
                            "selected mode does not allow mutations",
                        )));
                    }
                    let (action_title, impact_preview) = execution.prepare_write(&call)?;
                    for skipped in calls {
                        results_payload.push(gemini_tool_result(
                            &skipped.name,
                            &skipped.id,
                            SKIPPED_AFTER_APPROVAL,
                            true,
                        ));
                    }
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
                        continuation_messages: Some(results_payload),
                    }));
                }

                let (text_out, summary, is_error) = execution.read_tool(&call, &mut redactions)?;
                last_tool_note = format!("{} ({summary})", call.name);
                tools_used.push(ToolExecutionLog {
                    tool: call.name.clone(),
                    summary,
                });

                results_payload.push(gemini_tool_result(
                    &call.name, &call.id, &text_out, is_error,
                ));
            }

            execution.progress(&format!(
                "Synthesizing reply with {} from {last_tool_note}...",
                short_model_name(&active_model)
            ));
            prev_id = Some(current_id);
            next_input = Value::Array(results_payload);
        }

        Err(CremlynError::Ai(String::from(
            "agent reached maximum tool rounds without a final reply",
        )))
    }

    fn drive_openai_tool_loop(
        &self,
        mut messages: Vec<Value>,
        active_model: String,
        mut tools_used: Vec<ToolExecutionLog>,
        mut redactions: usize,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        let endpoint = self
            .custom_route
            .as_ref()
            .map(|(url, _)| url.as_str())
            .unwrap_or(match self.provider {
                AiProvider::DeepSeek => DEEPSEEK_CHAT_ENDPOINT,
                _ => OPENAI_CHAT_ENDPOINT,
            });
        let agent = build_http_agent();
        let tools_schema = to_openai_tools(&execution.declarations());
        let lower_model = active_model.to_ascii_lowercase();
        let is_reasoning_o_series = lower_model.starts_with("o1")
            || lower_model.starts_with("o3")
            || lower_model.starts_with("o4");

        for _round in 0..MAX_TOOL_ROUNDS {
            let mut payload = json!({"model": active_model, "messages": messages});
            execution.payload_tools(&mut payload, tools_schema.clone());
            if is_reasoning_o_series && let Some(obj) = payload.as_object_mut() {
                obj.insert(
                    String::from("reasoning_effort"),
                    json!(self.effort.gemini_thinking_level()),
                );
            }

            let auth = format!("Bearer {}", self.api_key);
            let headers = if self.api_key.is_empty() {
                &[][..]
            } else {
                &[("Authorization", auth.as_str())][..]
            };
            let (status_code, body) = if self.custom_route.is_some() && execution.turn.is_none() {
                custom::send_custom_payload(endpoint, &self.api_key, &payload)?
            } else {
                execution.post(
                    &agent,
                    endpoint,
                    headers,
                    &payload,
                    stream::StreamProtocol::OpenAi,
                )?
            };
            if !(200..300).contains(&status_code) {
                return Err(if self.custom_route.is_some() {
                    custom::custom_http_error(status_code)
                } else {
                    format_provider_http_error(self.provider, status_code, &body)
                });
            }

            let parsed = parse_openai_response(&body)?;
            if parsed.tool_calls.is_empty() {
                return Ok(AgentTurn::Completed(AiReply {
                    text: parsed.text,
                    interaction_id: None,
                    model: active_model,
                    redactions_applied: redactions,
                    tools_used,
                }));
            }

            // Append the assistant message with its tool_calls before appending tool results.
            messages.push(parsed.assistant_message);
            let mut last_tool_note = String::new();

            let mut calls = parsed.tool_calls.into_iter();
            while let Some(call) = calls.next() {
                if is_mutating_tool(&call.name) {
                    if matches!(
                        execution.mode,
                        AgentMode::Chat | AgentMode::Plan | AgentMode::Review
                    ) {
                        return Err(CremlynError::Ai(String::from(
                            "selected mode does not allow mutations",
                        )));
                    }
                    let (action_title, impact_preview) = execution.prepare_write(&call)?;
                    for skipped in calls {
                        messages.push(json!({"role":"tool","tool_call_id":skipped.id,"content":SKIPPED_AFTER_APPROVAL}));
                    }
                    return Ok(AgentTurn::NeedsApproval(PendingToolApproval {
                        interaction_id: String::new(),
                        model: active_model,
                        call_id: call.id,
                        tool_name: call.name,
                        arguments: call.arguments,
                        action_title,
                        impact_preview,
                        tools_so_far: tools_used,
                        redactions_applied: redactions,
                        continuation_messages: Some(messages),
                    }));
                }

                let (text_out, summary, _) = execution.read_tool(&call, &mut redactions)?;
                last_tool_note = format!("{} ({summary})", call.name);
                tools_used.push(ToolExecutionLog {
                    tool: call.name.clone(),
                    summary,
                });
                messages.push(json!({
                    "role": "tool",
                    "tool_call_id": call.id,
                    "content": text_out,
                }));
            }

            execution.progress(&format!(
                "Synthesizing reply with {} from {last_tool_note}...",
                short_model_name(&active_model)
            ));
        }

        Err(CremlynError::Ai(String::from(
            "agent reached maximum tool rounds without a final reply",
        )))
    }

    fn drive_responses_tool_loop(
        &self,
        mut input: Vec<Value>,
        mut tools_used: Vec<ToolExecutionLog>,
        mut redactions: usize,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        let Some((endpoint, _)) = &self.custom_route else {
            return Err(CremlynError::Ai(String::from(
                "Responses endpoint unavailable",
            )));
        };
        let schema = responses::function_schema(&to_openai_tools(&execution.declarations()));
        for _ in 0..MAX_TOOL_ROUNDS {
            let payload = responses::response_payload(
                &self.model,
                &input,
                execution.tools_enabled().then_some(schema.as_slice()),
            );
            let auth = format!("Bearer {}", self.api_key);
            let headers = if self.api_key.is_empty() {
                &[][..]
            } else {
                &[("Authorization", auth.as_str())][..]
            };
            let (status, body) = if execution.turn.is_some() {
                execution.post(
                    &build_http_agent(),
                    endpoint,
                    headers,
                    &payload,
                    stream::StreamProtocol::Responses,
                )?
            } else {
                custom::send_custom_payload(endpoint, &self.api_key, &payload)?
            };
            if !(200..300).contains(&status) {
                return Err(custom::custom_http_error(status));
            }
            let parsed = responses::parse_response_items(&body)?;
            if parsed.calls.is_empty() {
                return Ok(AgentTurn::Completed(AiReply {
                    text: redact_secrets(&parsed.text).text,
                    interaction_id: None,
                    model: self.model.clone(),
                    redactions_applied: redactions,
                    tools_used,
                }));
            }
            input.extend(parsed.items);
            let mut calls = parsed.calls.into_iter();
            while let Some(call) = calls.next() {
                if is_mutating_tool(&call.name) {
                    if matches!(
                        execution.mode,
                        AgentMode::Chat | AgentMode::Plan | AgentMode::Review
                    ) {
                        return Err(CremlynError::Ai(String::from(
                            "selected mode does not allow mutations",
                        )));
                    }
                    let (title, preview) = execution.prepare_write(&call)?;
                    for skipped in calls {
                        input.push(responses::function_output(
                            &skipped.id,
                            "Skipped while waiting for user approval. Ask again if needed.",
                        ));
                    }
                    return Ok(AgentTurn::NeedsApproval(PendingToolApproval {
                        model: self.model.clone(),
                        call_id: call.id,
                        tool_name: call.name,
                        arguments: call.arguments,
                        action_title: title,
                        impact_preview: preview,
                        interaction_id: String::new(),
                        tools_so_far: tools_used,
                        redactions_applied: redactions,
                        continuation_messages: Some(input),
                    }));
                }
                let (text, summary, _) = execution.read_tool(&call, &mut redactions)?;
                input.push(responses::function_output(&call.id, &text));
                tools_used.push(ToolExecutionLog {
                    tool: call.name,
                    summary,
                });
            }
        }
        Err(CremlynError::Ai(String::from(
            "agent reached maximum tool rounds",
        )))
    }

    fn drive_anthropic_tool_loop(
        &self,
        mut messages: Vec<Value>,
        active_model: String,
        mut tools_used: Vec<ToolExecutionLog>,
        mut redactions: usize,
        execution: &mut AgentExecution<'_>,
    ) -> Result<AgentTurn, CremlynError> {
        let agent = build_http_agent();
        let tools_schema = to_anthropic_tools(&execution.declarations());

        for _round in 0..MAX_TOOL_ROUNDS {
            let mut payload =
                json!({"model": active_model, "max_tokens": 4096, "messages": messages});
            if execution.tools_enabled() {
                payload["system"] = json!(SYSTEM_INSTRUCTION);
            }
            execution.payload_tools(&mut payload, tools_schema.clone());
            let (status_code, body) = execution.post(
                &agent,
                ANTHROPIC_MESSAGES_ENDPOINT,
                &[
                    ("x-api-key", &self.api_key),
                    ("anthropic-version", ANTHROPIC_VERSION),
                ],
                &payload,
                stream::StreamProtocol::Anthropic,
            )?;
            if !(200..300).contains(&status_code) {
                return Err(format_provider_http_error(
                    self.provider,
                    status_code,
                    &body,
                ));
            }

            let parsed = parse_anthropic_response(&body)?;
            if parsed.tool_calls.is_empty() {
                return Ok(AgentTurn::Completed(AiReply {
                    text: parsed.text,
                    interaction_id: None,
                    model: active_model,
                    redactions_applied: redactions,
                    tools_used,
                }));
            }

            messages.push(json!({
                "role": "assistant",
                "content": parsed.assistant_content,
            }));

            let mut tool_results = Vec::new();
            let mut last_tool_note = String::new();

            let mut calls = parsed.tool_calls.into_iter();
            while let Some(call) = calls.next() {
                if is_mutating_tool(&call.name) {
                    if matches!(
                        execution.mode,
                        AgentMode::Chat | AgentMode::Plan | AgentMode::Review
                    ) {
                        return Err(CremlynError::Ai(String::from(
                            "selected mode does not allow mutations",
                        )));
                    }
                    let (action_title, impact_preview) = execution.prepare_write(&call)?;
                    for skipped in calls {
                        tool_results.push(anthropic_tool_result(
                            &skipped.id,
                            SKIPPED_AFTER_APPROVAL,
                            true,
                        ));
                    }
                    if !tool_results.is_empty() {
                        messages.push(json!({"role":"user","content":tool_results}));
                    }
                    return Ok(AgentTurn::NeedsApproval(PendingToolApproval {
                        interaction_id: String::new(),
                        model: active_model,
                        call_id: call.id,
                        tool_name: call.name,
                        arguments: call.arguments,
                        action_title,
                        impact_preview,
                        tools_so_far: tools_used,
                        redactions_applied: redactions,
                        continuation_messages: Some(messages),
                    }));
                }

                let (text_out, summary, is_error) = execution.read_tool(&call, &mut redactions)?;
                last_tool_note = format!("{} ({summary})", call.name);
                tools_used.push(ToolExecutionLog {
                    tool: call.name.clone(),
                    summary,
                });
                tool_results.push(json!({
                    "type": "tool_result",
                    "tool_use_id": call.id,
                    "content": text_out,
                    "is_error": is_error,
                }));
            }

            execution.progress(&format!(
                "Synthesizing reply with {} from {last_tool_note}...",
                short_model_name(&active_model)
            ));
            messages.push(json!({
                "role": "user",
                "content": tool_results,
            }));
        }

        Err(CremlynError::Ai(String::from(
            "agent reached maximum tool rounds without a final reply",
        )))
    }
}

const SKIPPED_AFTER_APPROVAL: &str =
    "Skipped while awaiting approval. Request this action again if still needed.";

fn gemini_tool_result(name: &str, id: &str, text: &str, is_error: bool) -> Value {
    json!({"type": "function_result", "name": name, "call_id": id,
        "is_error": is_error, "result": [{"type": "text", "text": text}]})
}

fn anthropic_tool_result(id: &str, text: &str, is_error: bool) -> Value {
    json!({"type": "tool_result", "tool_use_id": id, "content": text, "is_error": is_error})
}

fn build_http_agent() -> ureq::Agent {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(HTTP_TIMEOUT))
        .http_status_as_error(false)
        .build();
    config.into()
}

fn read_http_response(
    mut response: ureq::http::Response<ureq::Body>,
) -> Result<(u16, String), CremlynError> {
    let status_code = response.status().as_u16();
    let body = response
        .body_mut()
        .read_to_string()
        .map_err(|err| CremlynError::Ai(format!("failed to read response body: {err}")))?;
    Ok((status_code, body))
}

fn format_provider_http_error(provider: AiProvider, status_code: u16, body: &str) -> CremlynError {
    let detail =
        extract_api_error(body).unwrap_or_else(|| body.chars().take(200).collect::<String>());
    let env_name = provider.key_env_vars()[0];
    let hint = match status_code {
        401 | 403 => format!(" (check {env_name} permissions)"),
        429 => String::from(" (rate limit reached — try again shortly)"),
        _ => String::new(),
    };
    CremlynError::Ai(format!(
        "{} HTTP {status_code}: {detail}{hint}",
        provider.label()
    ))
}

fn run_readonly_tool_with_status(
    name: &str,
    arguments: &Value,
    redactions: &mut usize,
) -> (String, String, bool) {
    match execute_readonly_tool(name, arguments) {
        Ok((summary, raw_output)) => {
            let clean = redact_secrets(&raw_output);
            *redactions += clean.redactions;
            (clean.text, summary, false)
        }
        Err(err) => (format!("Tool error: {err}"), format!("error: {err}"), true),
    }
}

fn to_openai_tools(decls: &Value) -> Value {
    let items: Vec<Value> = decls
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            json!({
                "type": "function",
                "function": {
                    "name": tool.get("name").cloned().unwrap_or_else(|| json!("")),
                    "description": tool.get("description").cloned().unwrap_or_else(|| json!("")),
                    "parameters": tool.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}})),
                }
            })
        })
        .collect();
    Value::Array(items)
}

fn to_anthropic_tools(decls: &Value) -> Value {
    let items: Vec<Value> = decls
        .as_array()
        .into_iter()
        .flatten()
        .map(|tool| {
            json!({
                "name": tool.get("name").cloned().unwrap_or_else(|| json!("")),
                "description": tool.get("description").cloned().unwrap_or_else(|| json!("")),
                "input_schema": tool.get("parameters").cloned().unwrap_or_else(|| json!({"type":"object","properties":{}})),
            })
        })
        .collect();
    Value::Array(items)
}

struct OpenAiParsedTurn {
    text: String,
    assistant_message: Value,
    tool_calls: Vec<ParsedFunctionCall>,
}

fn parse_openai_response(body: &str) -> Result<OpenAiParsedTurn, CremlynError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|e| CremlynError::Ai(format!("invalid Chat Completions JSON response: {e}")))?;
    let message = root
        .pointer("/choices/0/message")
        .cloned()
        .ok_or_else(|| CremlynError::Ai(String::from("missing choices[0].message in response")))?;

    let mut tool_calls = Vec::new();
    if let Some(calls) = message.get("tool_calls").and_then(Value::as_array) {
        for call in calls {
            let Some(name) = call.pointer("/function/name").and_then(Value::as_str) else {
                continue;
            };
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("call_1")
                .to_string();
            let raw_args = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .unwrap_or("{}");
            let arguments = serde_json::from_str::<Value>(raw_args).unwrap_or_else(|_| json!({}));
            tool_calls.push(ParsedFunctionCall {
                id,
                name: name.to_string(),
                arguments,
            });
        }
    }

    let text = message
        .get("content")
        .and_then(Value::as_str)
        .map(|s| strip_emojis(s.trim()))
        .unwrap_or_default();

    if tool_calls.is_empty() && text.is_empty() {
        return Err(CremlynError::Ai(String::from(
            "model returned an empty message response",
        )));
    }

    Ok(OpenAiParsedTurn {
        text,
        assistant_message: message,
        tool_calls,
    })
}

struct AnthropicParsedTurn {
    text: String,
    assistant_content: Value,
    tool_calls: Vec<ParsedFunctionCall>,
}

fn parse_anthropic_response(body: &str) -> Result<AnthropicParsedTurn, CremlynError> {
    let root: Value = serde_json::from_str(body)
        .map_err(|e| CremlynError::Ai(format!("invalid Anthropic JSON response: {e}")))?;
    let content = root.get("content").cloned().ok_or_else(|| {
        CremlynError::Ai(String::from("missing content array in Claude response"))
    })?;

    let mut text_parts = Vec::new();
    let mut tool_calls = Vec::new();
    if let Some(blocks) = content.as_array() {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(t) = block.get("text").and_then(Value::as_str)
                        && !t.is_empty()
                    {
                        text_parts.push(t);
                    }
                }
                Some("tool_use") => {
                    if let Some(name) = block.get("name").and_then(Value::as_str) {
                        let id = block
                            .get("id")
                            .and_then(Value::as_str)
                            .unwrap_or("toolu_1")
                            .to_string();
                        let arguments = block.get("input").cloned().unwrap_or_else(|| json!({}));
                        tool_calls.push(ParsedFunctionCall {
                            id,
                            name: name.to_string(),
                            arguments,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    let text = strip_emojis(text_parts.join("").trim());
    if tool_calls.is_empty() && text.is_empty() {
        return Err(CremlynError::Ai(String::from(
            "Claude returned an empty response",
        )));
    }

    Ok(AnthropicParsedTurn {
        text,
        assistant_content: content,
        tool_calls,
    })
}

fn short_model_name(model: &str) -> &str {
    model.rsplit('/').next().unwrap_or(model)
}

fn describe_initial_progress(model: &str, effort: AiEffort, prompt: &str) -> String {
    let short_m = short_model_name(model);
    let compact: String = prompt
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(42)
        .collect();
    let snippet = if prompt.trim().chars().count() > 42 {
        format!("{compact}…")
    } else {
        compact
    };
    let verb = match effort {
        AiEffort::Low => "Asking",
        AiEffort::Medium => "Thinking with",
        AiEffort::High => "Deep-thinking with",
    };
    if snippet.is_empty() {
        format!("{verb} {short_m}...")
    } else {
        format!("{verb} {short_m} about \"{snippet}\"...")
    }
}

fn describe_tool_progress(tool_name: &str, args: &Value) -> String {
    match tool_name {
        "fetch_url" => match args.get("url").and_then(Value::as_str) {
            Some(url) => format!("Fetching {}...", truncate_inline(url, 48)),
            None => String::from("Fetching web page..."),
        },
        "web_search" => match args.get("query").and_then(Value::as_str) {
            Some(q) => format!("Searching web for \"{}\"...", truncate_inline(q, 40)),
            None => String::from("Searching the web..."),
        },
        "read_file" => match args.get("path").and_then(Value::as_str) {
            Some(p) => format!("Reading {}...", truncate_inline(p, 44)),
            None => String::from("Reading local file..."),
        },
        "list_directory" => match args.get("path").and_then(Value::as_str) {
            Some(p) => format!("Listing {}...", truncate_inline(p, 44)),
            None => String::from("Listing directory..."),
        },
        "search_files" => match args.get("pattern").and_then(Value::as_str) {
            Some(pat) => format!("Searching files for \"{}\"...", truncate_inline(pat, 36)),
            None => String::from("Searching project files..."),
        },
        "list_projects" => String::from("Scanning your workspace projects & git status..."),
        "scan_dev_bloat" => String::from("Scanning build artifacts (target/, node_modules/)..."),
        "check_cache_bloat" => String::from("Measuring largest directories in ~/.cache..."),
        "query_history" => {
            let since = args.get("since").and_then(Value::as_str).unwrap_or("24h");
            format!("Querying local SQLite telemetry history ({since})...")
        }
        "inspect_process" => match args.get("pid").and_then(Value::as_u64) {
            Some(pid) => format!("Inspecting process PID {pid}..."),
            None => String::from("Inspecting process details..."),
        },
        "check_systemd_errors" => String::from("Reading recent user journalctl errors..."),
        "check_system_updates" | "check_dnf_updates" => {
            String::from("Checking pending Linux package updates...")
        }
        other => format!("Running tool `{other}`..."),
    }
}

fn truncate_inline(raw: &str, max_chars: usize) -> String {
    let trimmed = raw.trim();
    if trimmed.chars().count() <= max_chars {
        trimmed.to_string()
    } else {
        let head: String = trimmed.chars().take(max_chars.saturating_sub(1)).collect();
        format!("{head}…")
    }
}

fn tool_declarations() -> Value {
    json!([
        {
            "type": "function",
            "name": "fetch_url",
            "description": "Read-only: Fetch any public http:// or https:// web page, API, documentation page, or GitHub repo/README and return its title, meta description, and cleaned readable text.",
            "parameters": {
                "type": "object",
                "properties": {
                    "url": {
                        "type": "string",
                        "description": "Public http:// or https:// URL to fetch (e.g. https://app.clloo.com/ or https://github.com/owner/repo)."
                    }
                },
                "required": ["url"]
            }
        },
        {
            "type": "function",
            "name": "web_search",
            "description": "Read-only: Search the public web for websites, GitHub repositories, libraries, skills, documentation, or current information. Returns titles, URLs, and snippets.",
            "parameters": {
                "type": "object",
                "properties": {
                    "query": {
                        "type": "string",
                        "description": "Search query string."
                    }
                },
                "required": ["query"]
            }
        },
        {
            "type": "function",
            "name": "list_directory",
            "description": "Read-only: List files and subdirectories inside a local folder (supports ~ paths).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Directory path to list (e.g. ~/Personal.Projects/Cremlyn)."
                    }
                },
                "required": ["path"]
            }
        },
        {
            "type": "function",
            "name": "read_file",
            "description": "Read-only: Read numbered lines from a local text/code/config file (supports ~ paths; blocks secret key/.env files automatically).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "File path to read."
                    },
                    "start_line": {
                        "type": "integer",
                        "description": "Optional 1-based start line (defaults to 1)."
                    },
                    "end_line": {
                        "type": "integer",
                        "description": "Optional 1-based inclusive end line (defaults to start_line + 199)."
                    }
                },
                "required": ["path"]
            }
        },
        {
            "type": "function",
            "name": "search_files",
            "description": "Read-only: Case-insensitive text search across files inside a local directory (skips .git, node_modules, target, vendor).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Root directory to search (supports ~ paths)."
                    },
                    "pattern": {
                        "type": "string",
                        "description": "Text substring to search for."
                    }
                },
                "required": ["path", "pattern"]
            }
        },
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
            "name": "check_system_updates",
            "description": "Check for pending OS package updates (read-only, non-root) across Fedora (dnf5/dnf), CachyOS/Arch/EndeavourOS (checkupdates/pacman/paru/yay), and Ubuntu/Debian (apt).",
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
        },
        {
            "type": "function",
            "name": "write_file",
            "description": "HIGH RISK (asks user permission first): Create or update a text/code/config file inside the user's home/project directory. Always previews path & content for user approval before writing.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": {
                        "type": "string",
                        "description": "Destination file path under ~ (creates parent directories if needed)."
                    },
                    "content": {
                        "type": "string",
                        "description": "Full text content to write to the file."
                    }
                },
                "required": ["path", "content"]
            }
        },
        {
            "type": "function",
            "name": "run_command",
            "description": "HIGH RISK (asks user permission first): Run a non-root shell/CLI command (such as git clone, npx, composer, cargo, npm, mkdir, cp) in a chosen working directory. Always pauses and shows the exact command for explicit user approval before executing.",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": {
                        "type": "string",
                        "description": "Exact shell command to execute after user confirmation."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Optional working directory (supports ~ paths, defaults to ~)."
                    }
                },
                "required": ["command"]
            }
        }
    ])
}

fn is_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "clean_dev_bloat"
            | "terminate_process"
            | "refresh_workstation"
            | "write_file"
            | "run_command"
            | "apply_patch"
            | "mcp_call"
    )
}

fn execute_readonly_tool(name: &str, args: &Value) -> Result<(String, String), CremlynError> {
    match name {
        "fetch_url" => {
            let url = args
                .get("url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `url` argument")))?;
            execute_fetch_url(url)
        }
        "web_search" => {
            let query = args
                .get("query")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `query` argument")))?;
            execute_web_search(query)
        }
        "list_directory" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `path` argument")))?;
            execute_list_directory(raw_path)
        }
        "read_file" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `path` argument")))?;
            let start_line = args
                .get("start_line")
                .and_then(Value::as_u64)
                .map(|v| (v as usize).max(1))
                .unwrap_or(1);
            let end_line = args
                .get("end_line")
                .and_then(Value::as_u64)
                .map(|v| v as usize)
                .unwrap_or_else(|| start_line.saturating_add(199));
            execute_read_file(raw_path, start_line, end_line)
        }
        "search_files" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `path` argument")))?;
            let pattern = args
                .get("pattern")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `pattern` argument")))?;
            execute_search_files(raw_path, pattern)
        }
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
                let tilde_path = compact_path_with_tilde(&p.path);
                let _ = writeln!(
                    body,
                    "- {} [{}] path={} git={} artifacts=[{}]",
                    p.name, stacks, tilde_path, git, artifacts
                );
            }
            Ok((summary, body))
        }
        "check_system_updates" | "check_dnf_updates" => collect_system_updates(),
        other => Err(CremlynError::Ai(format!(
            "unknown read-only tool `{other}`"
        ))),
    }
}

fn collect_system_updates() -> Result<(String, String), CremlynError> {
    let distro = read_os_pretty_name().unwrap_or_else(|| String::from("Linux"));

    if crate::status::command_exists("dnf5") {
        let output = Command::new("dnf5")
            .args(["check-upgrade", "-q"])
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let pkgs = parse_dnf_update_lines(&stdout);
        return Ok(format_update_result(&distro, "dnf5", &pkgs));
    }
    if crate::status::command_exists("dnf") {
        let output = Command::new("dnf").args(["check-update", "-q"]).output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let pkgs = parse_dnf_update_lines(&stdout);
        return Ok(format_update_result(&distro, "dnf", &pkgs));
    }

    // Arch / CachyOS / EndeavourOS (`checkupdates` is rootless and won't sync host sync DBs)
    if crate::status::command_exists("checkupdates")
        || crate::status::command_exists("pacman")
        || crate::status::command_exists("paru")
        || crate::status::command_exists("yay")
    {
        let mut pkgs = Vec::new();
        let mut method = "pacman";
        if crate::status::command_exists("checkupdates") {
            method = "checkupdates";
            if let Ok(out) = Command::new("checkupdates").output()
                && (out.status.success() || out.status.code() == Some(2))
            {
                let stdout = String::from_utf8_lossy(&out.stdout);
                pkgs.extend(parse_pacman_update_lines(&stdout));
            }
        } else if crate::status::command_exists("pacman")
            && let Ok(out) = Command::new("pacman").arg("-Qu").output()
        {
            let stdout = String::from_utf8_lossy(&out.stdout);
            pkgs.extend(parse_pacman_update_lines(&stdout));
        }

        for aur_helper in ["paru", "yay"] {
            if crate::status::command_exists(aur_helper) {
                if let Ok(out) = Command::new(aur_helper).arg("-Qua").output() {
                    let stdout = String::from_utf8_lossy(&out.stdout);
                    for line in parse_pacman_update_lines(&stdout) {
                        pkgs.push(format!("[AUR] {line}"));
                    }
                }
                method = if method == "checkupdates" {
                    "checkupdates + AUR"
                } else {
                    aur_helper
                };
                break;
            }
        }
        return Ok(format_update_result(&distro, method, &pkgs));
    }

    // Ubuntu / Debian
    if crate::status::command_exists("apt") {
        let output = Command::new("apt")
            .args(["list", "--upgradable"])
            .output()?;
        let stdout = String::from_utf8_lossy(&output.stdout);
        let pkgs = parse_apt_update_lines(&stdout);
        return Ok(format_update_result(&distro, "apt", &pkgs));
    }

    Err(CremlynError::System(String::from(
        "no supported package update checker found (`dnf5`/`dnf`, `checkupdates`/`pacman`, or `apt`)",
    )))
}

fn read_os_pretty_name() -> Option<String> {
    let raw = fs::read_to_string("/etc/os-release").ok()?;
    for line in raw.lines() {
        if let Some(val) = line.strip_prefix("PRETTY_NAME=") {
            return Some(val.trim().trim_matches('"').to_string());
        }
    }
    None
}

fn parse_dnf_update_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Obsoleting"))
        .map(ToString::to_string)
        .collect()
}

fn parse_pacman_update_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("::"))
        .map(ToString::to_string)
        .collect()
}

fn parse_apt_update_lines(stdout: &str) -> Vec<String> {
    stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("Listing..."))
        .map(ToString::to_string)
        .collect()
}

fn format_update_result(distro: &str, manager: &str, pkgs: &[String]) -> (String, String) {
    let summary = format!("{} pending update(s) via {manager}", pkgs.len());
    let mut body = format!("Pending updates on {distro} ({manager}, {}):\n", pkgs.len());
    for line in pkgs.iter().take(25) {
        let _ = writeln!(body, "- {line}");
    }
    if pkgs.len() > 25 {
        let _ = writeln!(body, "... and {} more", pkgs.len() - 25);
    }
    (summary, body)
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
        "write_file" => {
            let raw_path = args
                .get("path")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `path` argument")))?;
            let content = args
                .get("content")
                .and_then(Value::as_str)
                .ok_or_else(|| CremlynError::Ai(String::from("missing `content` argument")))?;
            let target = validate_writable_user_path(raw_path)?;
            let verb = if target.exists() {
                "Overwrite"
            } else {
                "Create"
            };
            let line_count = content.lines().count();
            let snippet = truncate_inline(content, 180);
            let preview = format!(
                "{verb} {} ({} bytes, {} line(s)):\n{}",
                compact_path_with_tilde(&target),
                content.len(),
                line_count,
                snippet
            );
            Ok((String::from("Write Local File"), preview))
        }
        "run_command" => {
            let command = args
                .get("command")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| CremlynError::Ai(String::from("missing `command` argument")))?;
            validate_safe_user_command(command)?;
            let cwd = resolve_command_cwd(args.get("cwd").and_then(Value::as_str))?;
            let preview = format!(
                "Command: {command}\nDirectory: {}",
                compact_path_with_tilde(&cwd)
            );
            Ok((String::from("Run Shell Command"), preview))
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
        "write_file" | "run_command" | "apply_patch" => Err(policy::denied()),
        other => Err(CremlynError::Ai(format!("unknown mutating tool `{other}`"))),
    }
}

// ---------------------------------------------------------------------------
// General-purpose agent tools: SSRF-safe web fetch, DuckDuckGo search, local files
// ---------------------------------------------------------------------------

fn compact_path_with_tilde(path: &Path) -> String {
    if let Some(home) = env::var_os("HOME") {
        let home_path = PathBuf::from(home);
        if let Ok(rel) = path.strip_prefix(&home_path) {
            let rel_s = rel.display().to_string();
            return if rel_s.is_empty() {
                String::from("~")
            } else {
                format!("~/{rel_s}")
            };
        }
    }
    path.display().to_string()
}

fn validate_writable_user_path(raw_path: &str) -> Result<PathBuf, CremlynError> {
    let expanded = expand_tilde(raw_path);
    let abs = if expanded.is_absolute() {
        expanded
    } else if let Some(home) = env::var_os("HOME") {
        PathBuf::from(home).join(expanded)
    } else {
        return Err(CremlynError::System(String::from(
            "unable to determine HOME directory for relative path",
        )));
    };

    // Normalize `..` segments cleanly before checking HOME containment.
    let mut normalized = PathBuf::new();
    for comp in abs.components() {
        match comp {
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            std::path::Component::CurDir => {}
            other => normalized.push(other.as_os_str()),
        }
    }

    let home = agent_home()?.canonicalize()?;
    let target = authorize_agent_path(&normalized, FileAccess::Write)?;
    if !target.starts_with(home) {
        return Err(CremlynError::System(String::from(
            "write_file is restricted to paths inside your home directory (~)",
        )));
    }
    Ok(target)
}

fn agent_home() -> Result<PathBuf, CremlynError> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .ok_or_else(|| CremlynError::System(String::from("HOME is not set")))
}

fn validate_safe_user_command(command: &str) -> Result<(), CremlynError> {
    let lower = command.trim().to_ascii_lowercase();
    if lower.starts_with("sudo ") || lower.contains(" sudo ") || lower.contains("pkexec ") {
        return Err(CremlynError::System(String::from(
            "run_command only runs non-root user commands (no sudo/pkexec)",
        )));
    }
    if lower.contains("rm -rf /") && !lower.contains("rm -rf /tmp/") {
        return Err(CremlynError::System(String::from(
            "refusing potentially destructive root deletion command",
        )));
    }
    Ok(())
}

fn resolve_command_cwd(raw_cwd: Option<&str>) -> Result<PathBuf, CremlynError> {
    let dir = match raw_cwd.map(str::trim).filter(|s| !s.is_empty()) {
        Some(p) => expand_tilde(p),
        None => env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from(".")),
    };
    if !dir.is_dir() {
        return Err(CremlynError::System(format!(
            "working directory does not exist: {}",
            compact_path_with_tilde(&dir)
        )));
    }
    Ok(dir)
}

fn execute_list_directory(raw_path: &str) -> Result<(String, String), CremlynError> {
    let path = authorize_agent_path(&expand_tilde(raw_path), FileAccess::Read)?;
    if !path.is_dir() {
        return Err(CremlynError::System(format!(
            "directory not found: {}",
            compact_path_with_tilde(&path)
        )));
    }
    let mut dirs = Vec::new();
    let mut files = Vec::new();
    for entry in fs::read_dir(&path)?.flatten() {
        if authorize_agent_path(&entry.path(), FileAccess::Read).is_err() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if let Ok(ft) = entry.file_type() {
            if ft.is_dir() {
                dirs.push(format!("{name}/"));
            } else {
                let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
                files.push((name, sz));
            }
        }
    }
    dirs.sort();
    files.sort_by(|a, b| a.0.cmp(&b.0));

    let total = dirs.len() + files.len();
    let mut out = format!(
        "Directory {} ({} dirs, {} files):\n",
        compact_path_with_tilde(&path),
        dirs.len(),
        files.len()
    );
    for d in dirs.iter().take(60) {
        let _ = writeln!(out, "  {d}");
    }
    for (f, sz) in files.iter().take(60) {
        let _ = writeln!(out, "  {f} ({sz} B)");
    }
    if total > 120 {
        let _ = writeln!(out, "... ({} total entries)", total);
    }
    let summary = format!("{total} item(s) in {}", compact_path_with_tilde(&path));
    Ok((summary, out))
}

fn execute_read_file(
    raw_path: &str,
    start_line: usize,
    end_line: usize,
) -> Result<(String, String), CremlynError> {
    let path = authorize_agent_path(&expand_tilde(raw_path), FileAccess::Read)?;
    let content = read_agent_file(&path, 2 * 1024 * 1024)?;
    let all_lines: Vec<&str> = content.lines().collect();
    let total_lines = all_lines.len();
    let s = start_line.saturating_sub(1).min(total_lines);
    let e = end_line
        .min(start_line.saturating_add(249))
        .min(total_lines);

    let mut out = format!(
        "File {} (lines {}-{} of {}):\n",
        compact_path_with_tilde(&path),
        s + 1,
        e,
        total_lines
    );
    for (idx, line) in all_lines[s..e].iter().enumerate() {
        let _ = writeln!(out, "{:>4}: {line}", s + idx + 1);
        if out.len() > 10_000 {
            out.push_str("... [truncated at 10 KiB]\n");
            break;
        }
    }
    let summary = format!("{} (lines {}-{})", compact_path_with_tilde(&path), s + 1, e);
    Ok((summary, out))
}

fn execute_search_files(raw_path: &str, pattern: &str) -> Result<(String, String), CremlynError> {
    const SKIP_DIRS: &[&str] = &[
        ".git",
        "node_modules",
        "target",
        "vendor",
        ".venv",
        "venv",
        ".cache",
        "__pycache__",
        "dist",
        "build",
    ];
    let root = authorize_agent_path(&expand_tilde(raw_path), FileAccess::Read)?;
    if !root.is_dir() {
        return Err(CremlynError::System(format!(
            "directory not found: {}",
            compact_path_with_tilde(&root)
        )));
    }
    let needle = pattern.to_ascii_lowercase();
    let mut stack = vec![(root.clone(), 0usize)];
    let mut matches = Vec::new();

    while let Some((dir, depth)) = stack.pop() {
        if depth > 8 || matches.len() >= 40 {
            continue;
        }
        let Ok(dir) = authorize_agent_path(&dir, FileAccess::Read) else {
            continue;
        };
        if !dir.starts_with(&root) {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if matches.len() >= 40 {
                break;
            }
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            let p = entry.path();
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&name.as_str()) {
                    stack.push((p, depth + 1));
                }
            } else if ft.is_file() {
                let Ok(authorized) = authorize_agent_path(&p, FileAccess::Read) else {
                    continue;
                };
                if !authorized.starts_with(&root) {
                    continue;
                }
                let Ok(text) = read_agent_file(&authorized, 512 * 1024) else {
                    continue;
                };
                let rel = p
                    .strip_prefix(&root)
                    .map(|r| r.display().to_string())
                    .unwrap_or_else(|_| compact_path_with_tilde(&p));
                for (idx, line) in text.lines().enumerate() {
                    if line.to_ascii_lowercase().contains(&needle) {
                        matches.push(format!("{rel}:{}: {}", idx + 1, truncate_inline(line, 120)));
                        if matches.len() >= 40 {
                            break;
                        }
                    }
                }
            }
        }
    }

    let summary = format!("{} match(es) for `{pattern}`", matches.len());
    let body = if matches.is_empty() {
        format!(
            "No matches for `{pattern}` under {}.",
            compact_path_with_tilde(&root)
        )
    } else {
        format!(
            "Matches for `{pattern}` under {}:\n{}",
            compact_path_with_tilde(&root),
            matches.join("\n")
        )
    };
    Ok((summary, body))
}

/// Validate a public `http://` or `https://` URL and block private/loopback/link-local IPs (SSRF guard).
fn validate_public_http_url(raw_url: &str) -> Result<(String, u16), CremlynError> {
    let trimmed = raw_url.trim();
    let (default_port, rest) = if let Some(r) = trimmed.strip_prefix("https://") {
        (443u16, r)
    } else if let Some(r) = trimmed.strip_prefix("http://") {
        (80u16, r)
    } else {
        return Err(CremlynError::Ai(String::from(
            "only public http:// or https:// URLs are allowed",
        )));
    };

    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or("");
    if host_port.is_empty() {
        return Err(CremlynError::Ai(String::from("URL has empty host")));
    }
    let (host, port) = if let Some(stripped) = host_port.strip_prefix('[') {
        let (h, tail) = stripped
            .split_once(']')
            .ok_or_else(|| CremlynError::Ai(String::from("malformed IPv6 host in URL")))?;
        let p = tail
            .strip_prefix(':')
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(default_port);
        (h.to_string(), p)
    } else if let Some((h, p_str)) = host_port.rsplit_once(':') {
        if let Ok(p) = p_str.parse::<u16>() {
            (h.to_string(), p)
        } else {
            (host_port.to_string(), default_port)
        }
    } else {
        (host_port.to_string(), default_port)
    };

    let lower_host = host.to_ascii_lowercase();
    if lower_host == "localhost"
        || lower_host.ends_with(".localhost")
        || lower_host.ends_with(".local")
    {
        return Err(CremlynError::Ai(String::from(
            "refusing to fetch localhost or local-network address",
        )));
    }

    if let Ok(ip) = host.parse::<IpAddr>() {
        if is_private_or_local_ip(ip) {
            return Err(CremlynError::Ai(String::from(
                "refusing to fetch private, loopback, or link-local IP address",
            )));
        }
    } else {
        let addrs = (host.as_str(), port)
            .to_socket_addrs()
            .map_err(|e| CremlynError::Ai(format!("DNS resolution failed for `{host}`: {e}")))?;
        let mut saw_any = false;
        for addr in addrs {
            saw_any = true;
            if is_private_or_local_ip(addr.ip()) {
                return Err(CremlynError::Ai(format!(
                    "refusing to fetch `{host}` because it resolves to a private/local IP"
                )));
            }
        }
        if !saw_any {
            return Err(CremlynError::Ai(format!("could not resolve host `{host}`")));
        }
    }

    Ok((host, port))
}

fn is_private_or_local_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let [a, b, _, _] = v4.octets();
            v4.is_loopback()
                || v4.is_private()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
                || (a == 100 && (64..=127).contains(&b)) // CGNAT 100.64.0.0/10
        }
        IpAddr::V6(v6) => {
            let seg0 = v6.segments()[0];
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (seg0 & 0xfe00) == 0xfc00 // ULA fc00::/7
                || (seg0 & 0xffc0) == 0xfe80 // Link-local fe80::/10
        }
    }
}

fn execute_fetch_url(raw_url: &str) -> Result<(String, String), CremlynError> {
    let config = ureq::Agent::config_builder()
        .timeout_global(Some(WEB_TOOL_TIMEOUT))
        .http_status_as_error(false)
        .max_redirects(0)
        .build();
    let agent: ureq::Agent = config.into();

    let mut current_url = raw_url.trim().to_string();
    let mut final_status = 0u16;
    let mut raw_body = String::new();

    for _hop in 0..4 {
        validate_public_http_url(&current_url)?;
        let mut resp = agent
            .get(&current_url)
            .header(
                "User-Agent",
                "Mozilla/5.0 (X11; Linux x86_64) CremlynAI/1.0",
            )
            .header(
                "Accept",
                "text/html,application/xhtml+xml,text/plain,application/json;q=0.9",
            )
            .call()
            .map_err(|e| CremlynError::Ai(format!("fetch failed for `{current_url}`: {e}")))?;

        final_status = resp.status().as_u16();
        if (300..400).contains(&final_status)
            && let Some(loc) = resp.headers().get("location").and_then(|v| v.to_str().ok())
        {
            current_url = resolve_redirect_url(&current_url, loc);
            continue;
        }

        let mut buf = Vec::new();
        let _ = resp
            .body_mut()
            .as_reader()
            .take(512 * 1024)
            .read_to_end(&mut buf);
        raw_body = String::from_utf8_lossy(&buf).into_owned();
        break;
    }

    let cleaned = extract_readable_web_text(&raw_body);
    let mut out = format!("URL: {current_url}\nHTTP Status: {final_status}\n");
    if let Some(title) = extract_html_title(&raw_body) {
        let _ = writeln!(out, "Title: {title}");
    }
    if let Some(desc) = extract_html_meta_description(&raw_body) {
        let _ = writeln!(out, "Description: {desc}");
    }
    out.push_str("\n--- Page Content ---\n");
    let snippet: String = cleaned.chars().take(7_500).collect();
    if snippet.is_empty() {
        out.push_str("(No readable static HTML text — site may require JavaScript rendering.)\n");
    } else {
        out.push_str(&snippet);
    }

    let summary = format!(
        "HTTP {final_status} · {}",
        truncate_inline(&current_url, 36)
    );
    Ok((summary, out))
}

fn resolve_redirect_url(base: &str, location: &str) -> String {
    let loc = location.trim();
    if loc.starts_with("http://") || loc.starts_with("https://") {
        return loc.to_string();
    }
    let origin = if let Some(idx) = base.find("://") {
        let rest = &base[idx + 3..];
        let host_end = rest.find('/').map(|i| idx + 3 + i).unwrap_or(base.len());
        &base[..host_end]
    } else {
        base
    };
    if loc.starts_with("//") {
        let scheme = base.split("://").next().unwrap_or("https");
        format!("{scheme}:{loc}")
    } else if loc.starts_with('/') {
        format!("{origin}{loc}")
    } else {
        format!("{origin}/{loc}")
    }
}

fn execute_web_search(query: &str) -> Result<(String, String), CremlynError> {
    let encoded = percent_encode_query(query);
    let search_url = format!("https://html.duckduckgo.com/html/?q={encoded}");
    validate_public_http_url(&search_url)?;

    let config = ureq::Agent::config_builder()
        .timeout_global(Some(WEB_TOOL_TIMEOUT))
        .http_status_as_error(false)
        .build();
    let agent: ureq::Agent = config.into();

    let mut resp = agent
        .get(&search_url)
        .header(
            "User-Agent",
            "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 Chrome/126.0 Safari/537.36",
        )
        .call()
        .map_err(|e| CremlynError::Ai(format!("web search failed: {e}")))?;

    let mut buf = Vec::new();
    let _ = resp
        .body_mut()
        .as_reader()
        .take(512 * 1024)
        .read_to_end(&mut buf);
    let html = String::from_utf8_lossy(&buf);
    let results = parse_duckduckgo_html(&html);

    let summary = format!(
        "{} result(s) for `{}`",
        results.len(),
        truncate_inline(query, 28)
    );
    if results.is_empty() {
        return Ok((
            summary,
            format!("No web search results parsed for `{query}`."),
        ));
    }
    let mut out = format!("Web search results for \"{query}\":\n");
    for (idx, (title, url, snippet)) in results.iter().enumerate() {
        let _ = writeln!(out, "{}. {} — {}", idx + 1, title, url);
        if !snippet.is_empty() {
            let _ = writeln!(out, "   {snippet}");
        }
    }
    Ok((summary, out))
}

fn percent_encode_query(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len() * 2);
    for b in raw.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                let _ = write!(out, "%{other:02X}");
            }
        }
    }
    out
}

fn percent_decode_url(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val);
            i += 3;
            continue;
        }
        out.push(if bytes[i] == b'+' { b' ' } else { bytes[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn parse_duckduckgo_html(html: &str) -> Vec<(String, String, String)> {
    let mut results = Vec::new();
    let mut cursor = html;

    while let Some(pos) = cursor.find("class=\"result__a\"") {
        // Walk backwards slightly to find the enclosing `<a ...>` tag for `href`.
        let search_back = pos.saturating_sub(260);
        let tag_window = &cursor[search_back..pos + 320.min(cursor.len() - pos)];
        let href = extract_attr_value(tag_window, "href")
            .map(|u| unwrap_ddg_redirect(&decode_html_entities(&u)))
            .unwrap_or_default();

        let after_cls = &cursor[pos..];
        let Some(gt) = after_cls.find('>') else {
            break;
        };
        let after_gt = &after_cls[gt + 1..];
        let Some(close_a) = after_gt.find("</a>") else {
            break;
        };
        let title = collapse_ws(&strip_html_tags(&after_gt[..close_a]));
        cursor = &after_gt[close_a + 4..];

        // Extract optional snippet before the next result__a.
        let next_res = cursor.find("class=\"result__a\"").unwrap_or(cursor.len());
        let chunk = &cursor[..next_res];
        let snippet = if let Some(spos) = chunk.find("result__snippet") {
            let s_after = &chunk[spos..];
            if let Some(sgt) = s_after.find('>') {
                let body = &s_after[sgt + 1..];
                let end = body
                    .find("</a>")
                    .or_else(|| body.find("</div>"))
                    .unwrap_or(body.len().min(400));
                collapse_ws(&strip_html_tags(&body[..end]))
            } else {
                String::new()
            }
        } else {
            String::new()
        };

        if !title.is_empty() && !href.is_empty() {
            results.push((title, href, snippet));
            if results.len() >= 8 {
                break;
            }
        }
    }
    results
}

fn unwrap_ddg_redirect(raw: &str) -> String {
    if let Some(pos) = raw.find("uddg=") {
        let rest = &raw[pos + 5..];
        let end = rest.find('&').unwrap_or(rest.len());
        return percent_decode_url(&rest[..end]);
    }
    if raw.starts_with("//") {
        format!("https:{raw}")
    } else {
        raw.to_string()
    }
}

fn extract_attr_value(tag: &str, attr: &str) -> Option<String> {
    let needle = format!("{attr}=\"");
    let start = tag.find(&needle)? + needle.len();
    let rest = &tag[start..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string())
}

fn extract_html_title(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let start = lower.find("<title")?;
    let gt = html[start..].find('>')? + start + 1;
    let end = lower[gt..].find("</title>")? + gt;
    let title = collapse_ws(&decode_html_entities(&html[gt..end]));
    (!title.is_empty()).then_some(title)
}

fn extract_html_meta_description(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let mut offset = 0usize;
    while let Some(rel) = lower[offset..].find("<meta") {
        let start = offset + rel;
        let Some(end_rel) = html[start..].find('>') else {
            break;
        };
        let tag = &html[start..start + end_rel + 1];
        let tag_l = tag.to_ascii_lowercase();
        if (tag_l.contains("name=\"description\"")
            || tag_l.contains("name='description'")
            || tag_l.contains("property=\"og:description\""))
            && let Some(val) = extract_attr_value(tag, "content")
        {
            let clean = collapse_ws(&decode_html_entities(&val));
            if !clean.is_empty() {
                return Some(clean);
            }
        }
        offset = start + end_rel + 1;
    }
    None
}

fn extract_readable_web_text(html: &str) -> String {
    // Strip `<script>`, `<style>`, `<noscript>`, and `<svg>` blocks completely first.
    let mut cleaned = html.to_string();
    for tag in ["script", "style", "noscript", "svg"] {
        cleaned = strip_tag_blocks(&cleaned, tag);
    }
    collapse_ws(&strip_html_tags(&cleaned))
}

fn strip_tag_blocks(input: &str, tag: &str) -> String {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let mut out = String::with_capacity(input.len());
    let mut rest = input;
    loop {
        let lower = rest.to_ascii_lowercase();
        let Some(start) = lower.find(&open) else {
            out.push_str(rest);
            break;
        };
        out.push_str(&rest[..start]);
        let after = &lower[start + open.len()..];
        if let Some(end_rel) = after.find(&close) {
            rest = &rest[start + open.len() + end_rel + close.len()..];
        } else {
            break;
        }
    }
    out
}

fn strip_html_tags(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut in_tag = false;
    for ch in raw.chars() {
        match ch {
            '<' => {
                in_tag = true;
                out.push(' ');
            }
            '>' => in_tag = false,
            _ if !in_tag => out.push(ch),
            _ => {}
        }
    }
    decode_html_entities(&out)
}

fn decode_html_entities(raw: &str) -> String {
    raw.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&nbsp;", " ")
}

fn collapse_ws(raw: &str) -> String {
    raw.split_whitespace().collect::<Vec<_>>().join(" ")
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

#[allow(clippy::too_many_arguments)]
fn send_with_503_fallback(
    agent: &ureq::Agent,
    api_key: &str,
    model: &str,
    effort: AiEffort,
    input: &Value,
    tools: &Value,
    previous_interaction_id: Option<&str>,
    execution: &mut AgentExecution<'_>,
) -> Result<(String, String), CremlynError> {
    let mut active_model = model;
    let gen_cfg = json!({ "thinking_level": effort.gemini_thinking_level() });
    let mut send_thinking_config = true;

    let send =
        |model, previous_interaction_id, generation_config, execution: &mut AgentExecution<'_>| {
            let payload = InteractionRequest {
                model,
                system_instruction: if execution.tools_enabled() {
                    SYSTEM_INSTRUCTION
                } else {
                    "Answer the user directly."
                },
                input,
                tools,
                previous_interaction_id,
                generation_config,
            };
            let body =
                serde_json::to_value(payload).map_err(|err| CremlynError::Ai(err.to_string()))?;
            execution.post(
                agent,
                INTERACTIONS_ENDPOINT,
                &[("x-goog-api-key", api_key), ("Api-Revision", API_REVISION)],
                &body,
                stream::StreamProtocol::GeminiInteractions,
            )
        };
    let (mut status_code, mut body) = send(
        active_model,
        previous_interaction_id,
        send_thinking_config.then_some(&gen_cfg),
        execution,
    )?;

    // Defensively retry without `thinking_level` if a specific Gemini model rejects it with 400.
    if status_code == 400 && body.to_ascii_lowercase().contains("thinking") {
        send_thinking_config = false;
        (status_code, body) = send(active_model, previous_interaction_id, None, execution)?;
    }

    if status_code == 503 {
        execution.progress(&format!(
            "Server busy (503) — retrying {}...",
            short_model_name(active_model)
        ));
        if execution.turn.is_some() {
            execution.check_cancelled()?;
        } else {
            thread::sleep(RETRY_DELAY_503);
        }
        (status_code, body) = send(
            active_model,
            previous_interaction_id,
            send_thinking_config.then_some(&gen_cfg),
            execution,
        )?;
    }

    if status_code == 503 && previous_interaction_id.is_none() {
        active_model = if active_model == DEFAULT_GEMINI_MODEL {
            FALLBACK_GEMINI_MODEL
        } else {
            DEFAULT_GEMINI_MODEL
        };
        execution.progress(&format!(
            "Falling back to {}...",
            short_model_name(active_model)
        ));
        (status_code, body) = send(
            active_model,
            previous_interaction_id,
            send_thinking_config.then_some(&gen_cfg),
            execution,
        )?;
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

fn explicit_was_given(model_override: Option<&str>) -> bool {
    model_override.is_some_and(|s| !s.trim().is_empty())
        || env::var("CREMLYN_AI_MODEL")
            .or_else(|_| env::var("CREMLYN_GEMINI_MODEL"))
            .is_ok_and(|s| !s.trim().is_empty())
}

fn explicit_missing_any_key(was_explicit: bool) -> bool {
    !was_explicit
        && resolve_key_for_provider(AiProvider::Gemini).is_none()
        && resolve_key_for_provider(AiProvider::OpenAi).is_none()
        && resolve_key_for_provider(AiProvider::Anthropic).is_none()
        && resolve_key_for_provider(AiProvider::DeepSeek).is_none()
}

fn default_config_cremlyn_dir() -> PathBuf {
    if let Ok(xdg_cfg) = env::var("XDG_CONFIG_HOME")
        && !xdg_cfg.is_empty()
    {
        return PathBuf::from(xdg_cfg).join("cremlyn");
    }
    if let Some(home) = env::var_os("HOME") {
        return PathBuf::from(home).join(".config").join("cremlyn");
    }
    PathBuf::from(".")
}

fn provider_key_path(filename: &str) -> PathBuf {
    default_config_cremlyn_dir().join(filename)
}

fn resolve_key_for_provider(provider: AiProvider) -> Option<String> {
    for var in provider.key_env_vars() {
        if let Ok(val) = env::var(var) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    for file in provider.key_filenames() {
        let key_path = provider_key_path(file);
        if let Ok(raw) = fs::read_to_string(key_path) {
            let trimmed = raw.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_string());
            }
        }
    }
    None
}

/// Default XDG config path for storing a local Gemini API key (`~/.config/cremlyn/gemini.key`).
pub fn default_api_key_path() -> PathBuf {
    provider_key_path("gemini.key")
}

/// Inspect configured API keys across Gemini, OpenAI (ChatGPT), Anthropic (Claude), and DeepSeek.
///
/// Never exposes plaintext secret values; returns only source metadata and masked previews.
#[must_use]
pub fn list_ai_provider_keys() -> Vec<AiProviderKeyStatus> {
    [
        ("gemini", AiProvider::Gemini),
        ("openai", AiProvider::OpenAi),
        ("anthropic", AiProvider::Anthropic),
        ("deepseek", AiProvider::DeepSeek),
    ]
    .into_iter()
    .map(|(id, provider)| {
        let primary_file = provider_key_path(provider.key_filenames()[0]);
        let mut source = None;
        let mut preview = None;

        for var in provider.key_env_vars() {
            if let Ok(val) = env::var(var)
                && !val.trim().is_empty()
            {
                source = Some(format!("env ({var})"));
                preview = Some(mask_key_preview(val.trim()));
                break;
            }
        }
        if source.is_none() {
            for fname in provider.key_filenames() {
                let p = provider_key_path(fname);
                if let Ok(raw) = fs::read_to_string(&p)
                    && !raw.trim().is_empty()
                {
                    source = Some(String::from("saved (0600)"));
                    preview = Some(mask_key_preview(raw.trim()));
                    break;
                }
            }
        }

        AiProviderKeyStatus {
            id,
            label: provider.label(),
            env_hint: provider.key_env_vars()[0],
            file_path: primary_file,
            source,
            masked_preview: preview,
        }
    })
    .collect()
}

/// Save a provider API key (`gemini`, `openai`, `anthropic`, `deepseek`) with `0600` file permissions.
///
/// # Errors
///
/// Returns [`CremlynError::Ai`] on unknown provider/empty key or [`CremlynError::Io`] on write failure.
pub fn save_ai_provider_key(provider_id: &str, raw_key: &str) -> Result<PathBuf, CremlynError> {
    save_ai_provider_key_in(&default_config_cremlyn_dir(), provider_id, raw_key)
}

fn save_ai_provider_key_in(
    config_dir: &Path,
    provider_id: &str,
    raw_key: &str,
) -> Result<PathBuf, CremlynError> {
    let provider = parse_provider_id(provider_id)?;
    let trimmed = raw_key.trim();
    if trimmed.is_empty() {
        return Err(CremlynError::Ai(String::from("API key cannot be empty")));
    }
    fs::create_dir_all(config_dir)?;
    let target = config_dir.join(provider.key_filenames()[0]);
    fs::write(&target, format!("{trimmed}\n"))?;
    let perms = fs::Permissions::from_mode(0o600);
    fs::set_permissions(&target, perms)?;
    Ok(target)
}

/// Remove a saved local `.key` file for `provider_id`, returning `true` if a file was deleted.
///
/// # Errors
///
/// Returns [`CremlynError::Ai`] on unknown provider or [`CremlynError::Io`] on delete failure.
pub fn remove_ai_provider_key(provider_id: &str) -> Result<bool, CremlynError> {
    remove_ai_provider_key_in(&default_config_cremlyn_dir(), provider_id)
}

fn remove_ai_provider_key_in(config_dir: &Path, provider_id: &str) -> Result<bool, CremlynError> {
    let provider = parse_provider_id(provider_id)?;
    let mut removed = false;
    for fname in provider.key_filenames() {
        let path = config_dir.join(fname);
        if path.is_file() {
            fs::remove_file(&path)?;
            removed = true;
        }
    }
    Ok(removed)
}

fn parse_provider_id(raw: &str) -> Result<AiProvider, CremlynError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "gemini" | "google" => Ok(AiProvider::Gemini),
        "openai" | "chatgpt" => Ok(AiProvider::OpenAi),
        "anthropic" | "claude" => Ok(AiProvider::Anthropic),
        "deepseek" => Ok(AiProvider::DeepSeek),
        other => Err(CremlynError::Ai(format!("unknown AI provider `{other}`"))),
    }
}

pub fn default_ai_model_for_provider(id: &str) -> Result<&'static str, CremlynError> {
    Ok(parse_provider_id(id)?.default_model())
}

fn mask_key_preview(key: &str) -> String {
    let chars: Vec<char> = key.chars().collect();
    if chars.len() <= 8 {
        return String::from("••••••••");
    }
    let head: String = chars[..4].iter().collect();
    let tail: String = chars[chars.len() - 4..].iter().collect();
    format!("{head}••••{tail}")
}

/// Resolve any configured AI API key (`GEMINI_API_KEY`, `OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, or `DEEPSEEK_API_KEY`).
pub fn resolve_api_key() -> Option<String> {
    [
        AiProvider::Gemini,
        AiProvider::OpenAi,
        AiProvider::Anthropic,
        AiProvider::DeepSeek,
    ]
    .into_iter()
    .find_map(resolve_key_for_provider)
}

/// Normalize model IDs and shorthand aliases across Gemini, ChatGPT, Claude, and DeepSeek.
pub fn normalize_model(requested: &str) -> String {
    let trimmed = requested.trim();
    if trimmed.is_empty() {
        return String::from(DEFAULT_GEMINI_MODEL);
    }
    let stripped = trimmed
        .strip_prefix("openai:")
        .or_else(|| trimmed.strip_prefix("chatgpt:"))
        .or_else(|| trimmed.strip_prefix("anthropic:"))
        .or_else(|| trimmed.strip_prefix("claude:"))
        .or_else(|| trimmed.strip_prefix("deepseek:"))
        .or_else(|| trimmed.strip_prefix("gemini:"))
        .unwrap_or(trimmed)
        .trim();
    let lower = stripped.to_ascii_lowercase();
    match lower.as_str() {
        "gemini" => return String::from(DEFAULT_GEMINI_MODEL),
        "chatgpt" | "openai" | "gpt" | "gpt-4" => return String::from("gpt-4.1-mini"),
        "claude" | "anthropic" | "sonnet" => return String::from("claude-sonnet-4-20250514"),
        "haiku" => return String::from("claude-3-5-haiku-latest"),
        "opus" => return String::from("claude-opus-4-20250514"),
        "deepseek" | "ds" => return String::from("deepseek-chat"),
        "deepseek-r1" | "r1" => return String::from("deepseek-reasoner"),
        _ => {}
    }
    if lower.starts_with("gemini-1.5")
        || lower.starts_with("gemini-2.0")
        || lower.starts_with("gemini-2.5")
    {
        return String::from(DEFAULT_GEMINI_MODEL);
    }
    stripped.to_string()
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
    let keys = custom::configured_keys();
    let mut input = input.to_owned();
    let mut redactions = 0usize;
    for key in keys {
        let count = input.matches(&key).count();
        if count > 0 {
            input = input.replace(&key, "[REDACTED]");
            redactions += count;
        }
    }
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
        let val_trimmed =
            val.trim_matches(|c: char| matches!(c, '"' | '\'' | ',' | ';' | ')' | '('));
        if !val.is_empty() && (is_sensitive_key(key) || looks_like_api_key(val_trimmed)) {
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
        "nvapi-",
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
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<&'a Value>,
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
        Ok(strip_emojis(text_parts.join("").trim()))
    } else if let Some(out) = parsed.output.as_deref().filter(|s| !s.trim().is_empty()) {
        Ok(strip_emojis(out.trim()))
    } else {
        Err(CremlynError::Ai(String::from(
            "Gemini returned an empty model_output response",
        )))
    }
}

/// Remove Unicode emoji/pictograph glyphs from model responses while preserving newlines,
/// indentation, ASCII/Latin text, and clean geometric UI symbols.
pub fn strip_emojis(input: &str) -> String {
    let mut lines = Vec::new();
    for raw_line in input.lines() {
        let mut cleaned = String::with_capacity(raw_line.len());
        let mut prev_space = false;
        let leading_ws: String = raw_line
            .chars()
            .take_while(|c| *c == ' ' || *c == '\t')
            .collect();
        cleaned.push_str(&leading_ws);

        for ch in raw_line[leading_ws.len()..].chars() {
            if is_emoji_char(ch) {
                continue;
            }
            if ch == ' ' {
                if !prev_space && cleaned.len() > leading_ws.len() {
                    cleaned.push(' ');
                    prev_space = true;
                }
            } else {
                cleaned.push(ch);
                prev_space = false;
            }
        }
        lines.push(cleaned.trim_end().to_string());
    }
    lines.join("\n").trim().to_string()
}

fn is_emoji_char(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x1F000..=0x1FAFF
            | 0x231A..=0x231B
            | 0x23E9..=0x23FA
            | 0x2600..=0x26FF
            | 0x2700..=0x2712
            | 0x2714..=0x27BF
            | 0x2B50
            | 0x2B55
            | 0xFE0F
            | 0x200D
            | 0x20E3
    )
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
        assert!(!is_mutating_tool("check_system_updates"));
        assert!(!is_mutating_tool("check_dnf_updates"));
    }

    #[test]
    fn parses_multi_distro_update_outputs() {
        let dnf = parse_dnf_update_lines("Obsoleting Packages\nkernel.x86_64 6.14.1 updates\n");
        assert_eq!(dnf, vec!["kernel.x86_64 6.14.1 updates"]);

        let pacman = parse_pacman_update_lines(
            "linux-cachyos 6.14.1-1 -> 6.14.2-1\nmesa 1:25.0-1 -> 1:25.0-2\n",
        );
        assert_eq!(pacman.len(), 2);

        let apt = parse_apt_update_lines(
            "Listing...\nopenssl/noble-updates 3.0.13 amd64 [upgradable from: 3.0.12]\n",
        );
        assert_eq!(
            apt,
            vec!["openssl/noble-updates 3.0.13 amd64 [upgradable from: 3.0.12]"]
        );
    }

    #[test]
    fn normalize_model_replaces_deprecated_models() {
        assert_eq!(normalize_model(""), DEFAULT_GEMINI_MODEL);
        assert_eq!(normalize_model("gemini-2.5-flash"), DEFAULT_GEMINI_MODEL);
        assert_eq!(normalize_model("gemini-1.5-pro"), DEFAULT_GEMINI_MODEL);
        assert_eq!(normalize_model("gemini-4-neon"), "gemini-4-neon");
        assert_eq!(normalize_model("chatgpt"), "gpt-4.1-mini");
        assert_eq!(normalize_model("claude"), "claude-sonnet-4-20250514");
        assert_eq!(normalize_model("deepseek"), "deepseek-chat");
        assert_eq!(provider_for_model("gpt-4.1-mini"), AiProvider::OpenAi);
        assert_eq!(
            provider_for_model("claude-sonnet-4-20250514"),
            AiProvider::Anthropic
        );
        assert_eq!(provider_for_model("deepseek-chat"), AiProvider::DeepSeek);
        assert_eq!(provider_for_model(DEFAULT_GEMINI_MODEL), AiProvider::Gemini);
        assert_eq!(
            strip_emojis("🚀 Build passed! ✅ Check ⚠️ warnings 🎉"),
            "Build passed! Check warnings"
        );
        assert_eq!(
            strip_emojis("  - Item 1 ✓\n  - Item 2 🔥"),
            "- Item 1 ✓\n  - Item 2"
        );
    }

    #[test]
    fn gemini_presets_effort_and_progress_helpers_work() {
        let presets = curated_ai_models();
        assert_eq!(presets.len(), 4);
        assert_eq!(presets[0].id, DEFAULT_GEMINI_MODEL);
        assert!(presets.iter().all(|p| p.provider_label == "Google Gemini"));

        assert_eq!(AiEffort::parse_input("fast"), Some(AiEffort::Low));
        assert_eq!(AiEffort::parse_input("balanced"), Some(AiEffort::Medium));
        assert_eq!(AiEffort::parse_input("deep"), Some(AiEffort::High));
        assert_eq!(AiEffort::parse_input("invalid"), None);

        let init = describe_initial_progress(DEFAULT_GEMINI_MODEL, AiEffort::Low, "check my ram");
        assert!(init.contains(DEFAULT_GEMINI_MODEL));
        assert!(init.contains("check my ram"));
        assert!(describe_tool_progress("list_projects", &json!({})).contains("workspace projects"));
        assert!(describe_tool_progress("inspect_process", &json!({"pid": 42})).contains("PID 42"));
        assert!(
            describe_tool_progress("fetch_url", &json!({"url": "https://app.clloo.com/"}))
                .contains("app.clloo.com")
        );
    }

    #[test]
    fn general_agent_tools_enforce_ssrf_secret_and_confirmation_guards() {
        // Confirmation-gated mutating tools
        assert!(is_mutating_tool("run_command"));
        assert!(is_mutating_tool("write_file"));
        assert!(!is_mutating_tool("fetch_url"));
        assert!(!is_mutating_tool("web_search"));
        assert!(!is_mutating_tool("read_file"));
        assert!(!is_mutating_tool("list_directory"));
        assert!(!is_mutating_tool("search_files"));

        // SSRF protection blocks localhost, private IPs, metadata IPs, and non-HTTP schemes
        assert!(validate_public_http_url("http://127.0.0.1:8080/secret").is_err());
        assert!(validate_public_http_url("http://localhost:3000/").is_err());
        assert!(validate_public_http_url("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_public_http_url("http://192.168.1.1/").is_err());
        assert!(validate_public_http_url("http://10.0.0.1/").is_err());
        assert!(validate_public_http_url("http://[::1]/").is_err());
        assert!(validate_public_http_url("file:///etc/passwd").is_err());

        // Secret path guard blocks credential files
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/.config/cremlyn/gemini.key"
        )));
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/.config/cremlyn/openai.key"
        )));
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/.config/cremlyn/anthropic.key"
        )));
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/.config/cremlyn/deepseek.key"
        )));
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/.config/cremlyn/remotes.json"
        )));
        assert!(is_blocked_secret_path(Path::new(
            "/home/u/proj/.env.production"
        )));
        assert!(is_blocked_secret_path(Path::new("/home/u/.ssh/id_ed25519")));
        assert!(!is_blocked_secret_path(Path::new(
            "/home/u/proj/Cargo.toml"
        )));

        // Command guardrail blocks sudo & destructive root deletion, permits normal dev commands
        assert!(validate_safe_user_command("sudo dnf install foo").is_err());
        assert!(validate_safe_user_command("rm -rf /").is_err());
        assert!(validate_safe_user_command("git clone https://github.com/org/repo").is_ok());

        // HTML text & DuckDuckGo parser
        let sample_html = r#"<html><head><title>Clloo &amp; App</title>
            <meta name="description" content="Smart workspace platform">
            <style>body{color:red}</style><script>alert(1)</script></head>
            <body><h1>Welcome</h1><p>Manage projects cleanly.</p></body></html>"#;
        assert_eq!(
            extract_html_title(sample_html).as_deref(),
            Some("Clloo & App")
        );
        assert_eq!(
            extract_html_meta_description(sample_html).as_deref(),
            Some("Smart workspace platform")
        );
        let text = extract_readable_web_text(sample_html);
        assert!(text.contains("Welcome Manage projects cleanly."));
        assert!(!text.contains("alert(1)"));
        assert!(!text.contains("color:red"));

        let ddg_html = r#"<a rel="nofollow" class="result__a" href="//duckduckgo.com/l/?uddg=https%3A%2F%2Fgithub.com%2Ffoo%2Fponytail&amp;rut=1">Ponytail Skill</a>
            <a class="result__snippet">Minimalist coding skill for agents.</a>"#;
        let parsed = parse_duckduckgo_html(ddg_html);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].0, "Ponytail Skill");
        assert_eq!(parsed[0].1, "https://github.com/foo/ponytail");
        assert!(parsed[0].2.contains("Minimalist coding skill"));
    }

    #[test]
    fn openai_deepseek_and_anthropic_parsers_handle_text_tool_calls_and_secret_keys()
    -> Result<(), Box<dyn std::error::Error>> {
        // OpenAI / DeepSeek response with tool_call
        let oai_tool = r#"{"choices":[{"message":{"role":"assistant","content":null,"tool_calls":[{"id":"call_9","type":"function","function":{"name":"list_projects","arguments":"{}"}}]}}]}"#;
        let oai_parsed = parse_openai_response(oai_tool)?;
        assert_eq!(oai_parsed.tool_calls.len(), 1);
        assert_eq!(oai_parsed.tool_calls[0].name, "list_projects");

        // Anthropic response with tool_use block
        let claude_tool = r#"{"content":[{"type":"text","text":"Checking system..."},{"type":"tool_use","id":"toolu_1","name":"check_system_updates","input":{}}]}"#;
        let claude_parsed = parse_anthropic_response(claude_tool)?;
        assert_eq!(claude_parsed.tool_calls.len(), 1);
        assert_eq!(claude_parsed.tool_calls[0].id, "toolu_1");
        assert_eq!(claude_parsed.tool_calls[0].name, "check_system_updates");

        // Secret scrubbing covers OpenAI sk-proj-, Anthropic sk-ant-, and DeepSeek sk- tokens
        let scrubbed = redact_secrets(
            "OPENAI_API_KEY=sk-proj-abcdefghijklmnop claude=sk-ant-api03-1234567890abcd ds=sk-1234567890abcdef12",
        );
        assert!(!scrubbed.text.contains("abcdefghijklmnop"));
        assert!(!scrubbed.text.contains("1234567890abcd"));
        assert!(!scrubbed.text.contains("1234567890abcdef12"));

        // Save + 0600 chmod + mask + remove AI provider key helpers
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let cfg_dir = env::temp_dir().join(format!("cremlyn-aikeys-{nanos}"));
        let saved_path = save_ai_provider_key_in(&cfg_dir, "openai", "sk-proj-testkey1234567890")?;
        let mode = fs::metadata(&saved_path)?.permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        assert_eq!(
            mask_key_preview("sk-proj-testkey1234567890"),
            "sk-p••••7890"
        );
        assert!(remove_ai_provider_key_in(&cfg_dir, "openai")?);
        assert!(!saved_path.exists());
        let _ = fs::remove_dir_all(&cfg_dir);
        Ok(())
    }
}

#[cfg(test)]
#[path = "ai/protected_paths_tests.rs"]
mod protected_paths_tests;

#[cfg(test)]
#[path = "ai/custom_tests.rs"]
mod custom_tests;
