//! Headless entry points for the shared AI turn coordinator and chat history.

use std::env;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use clap::{Args, ValueEnum};
use cremlyn_core::ai::attachments::{AttachmentPolicy, AttachmentQueue, prepare_attachment};
use cremlyn_core::ai::policy::{WorkspaceAccess, WorkspaceMode, WorkspacePolicy};
use cremlyn_core::ai::session::{ConversationContext, DEFAULT_CONTEXT_BUDGET, ProviderSelection};
use cremlyn_core::ai::{
    AgentEvent, AgentEventKind, AgentMode, TurnHandle, TurnRequest, attachment_capabilities,
    gateway_for_selection, start_turn,
};
use cremlyn_core::store::ChatSession;
use cremlyn_core::{
    AiReply, GeminiGateway, HistoryStore, build_diagnostic_context, collect_status_with_top,
    default_ai_model_for_provider, default_db_path, list_custom_ai_providers, new_chat_session_id,
    normalize_model, redact_secrets, selected_custom_ai_provider,
};
use serde::Serialize;

use crate::ui::{Palette, render_ai_preview, render_ai_reply};

const MAX_PROMPT_BYTES: u64 = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(50);
const EVENT_SCHEMA_VERSION: u8 = 1;

#[derive(Debug, Args)]
pub(super) struct AskArgs {
    /// Question for Cremlyn AI. With no question, diagnose the workstation.
    #[arg(conflicts_with = "stdin")]
    prompt: Vec<String>,

    /// Preview the redacted diagnostic payload without contacting a provider.
    #[arg(long, conflicts_with_all = ["stdin", "provider", "resume", "mode", "events", "attach", "workspace", "confirm_history_transfer"])]
    preview: bool,

    /// Select a built-in model ID.
    #[arg(long, value_name = "MODEL", conflicts_with = "provider")]
    model: Option<String>,

    /// Read the prompt from stdin through EOF.
    #[arg(long)]
    stdin: bool,

    /// Select a built-in provider or saved custom provider ID.
    #[arg(long, value_name = "ID")]
    provider: Option<String>,

    /// Continue a saved conversation.
    #[arg(long, value_name = "SESSION_ID")]
    resume: Option<String>,

    /// Confirm replaying a legacy conversation with no recorded provider.
    #[arg(long, requires = "resume")]
    confirm_history_transfer: bool,

    /// Choose the context and actions available to the turn.
    #[arg(long, value_enum)]
    mode: Option<Mode>,

    /// Set the authorized workspace for plan, build, or review.
    #[arg(long, value_name = "PATH")]
    workspace: Option<PathBuf>,

    /// Stream versioned events to stdout as newline-delimited JSON.
    #[arg(long, value_enum, conflicts_with = "json")]
    events: Option<EventFormat>,

    /// After reviewing the local preview, consent to sending image pixels.
    #[arg(long, requires = "attach")]
    confirm_image_upload: bool,

    /// Attach a local text or image file to this turn. Repeat to add more.
    #[arg(long, value_name = "PATH")]
    attach: Vec<PathBuf>,
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Mode {
    Chat,
    Diagnose,
    Plan,
    Build,
    Review,
}

impl Mode {
    fn agent(self) -> AgentMode {
        match self {
            Self::Chat => AgentMode::Chat,
            Self::Diagnose => AgentMode::Diagnose,
            Self::Plan => AgentMode::Plan,
            Self::Build => AgentMode::Build,
            Self::Review => AgentMode::Review,
        }
    }

    fn workspace(self) -> Option<WorkspaceMode> {
        match self {
            Self::Chat | Self::Diagnose => None,
            Self::Plan => Some(WorkspaceMode::Plan),
            Self::Build => Some(WorkspaceMode::Build),
            Self::Review => Some(WorkspaceMode::Review),
        }
    }
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum EventFormat {
    Jsonl,
}

#[derive(Debug, Args)]
pub(super) struct SessionsArgs {
    /// Maximum number of sessions to show.
    #[arg(long, default_value_t = 50, value_parser = clap::value_parser!(u32).range(1..=1000))]
    limit: u32,
}

pub(super) enum AskExit {
    Complete,
    ApprovalRequired,
    Cancelled,
}

impl AskExit {
    pub(super) fn exit_code(self) -> Option<i32> {
        match self {
            Self::Complete => None,
            Self::ApprovalRequired => Some(3),
            Self::Cancelled => Some(130),
        }
    }
}

#[derive(Serialize)]
struct CliEvent<'a> {
    schema_version: u8,
    session_id: &'a str,
    #[serde(flatten)]
    event: &'a AgentEvent,
}

struct Interrupt {
    requested: Arc<AtomicBool>,
    signal_id: signal_hook::SigId,
}

impl Interrupt {
    fn register() -> io::Result<Self> {
        let requested = Arc::new(AtomicBool::new(false));
        let signal_id =
            signal_hook::flag::register(signal_hook::consts::SIGINT, requested.clone())?;
        Ok(Self {
            requested,
            signal_id,
        })
    }

    fn requested(&self) -> bool {
        self.requested.load(Ordering::Relaxed)
    }
}

impl Drop for Interrupt {
    fn drop(&mut self) {
        signal_hook::low_level::unregister(self.signal_id);
    }
}

pub(super) fn run_ask(args: &AskArgs, json: bool, palette: Palette) -> Result<AskExit> {
    if args.preview {
        let status = collect_status_with_top(8);
        let history = HistoryStore::open(&default_db_path())
            .ok()
            .and_then(|store| store.query_history(86_400, 10).ok());
        let bundle = build_diagnostic_context(&status, history.as_ref());
        let mut stdout = io::stdout().lock();
        if json {
            write_json(&mut stdout, &bundle, true)?;
        } else {
            render_ai_preview(&mut stdout, &bundle, palette)?;
        }
        return Ok(AskExit::Complete);
    }

    let interrupt = Interrupt::register()?;
    let mode = args.mode.unwrap_or(
        if args.prompt.is_empty() && !args.stdin && args.resume.is_none() && args.attach.is_empty()
        {
            Mode::Diagnose
        } else {
            Mode::Chat
        },
    );
    let store = match HistoryStore::open(&default_db_path()) {
        Ok(store) => Some(store),
        Err(error) if args.resume.is_some() => {
            return Err(error).context("could not open AI chat history");
        }
        Err(_) => None,
    };
    let existing = read_existing_session(store.as_ref(), args.resume.as_deref())?;
    let Some(prompt) = read_prompt(args, mode, &interrupt)? else {
        return Ok(AskExit::Cancelled);
    };
    let provider = select_provider(args, existing.as_ref())?;
    let workspace_policy = workspace_policy(args.workspace.as_deref(), mode, existing.as_ref())?;
    let workspace = workspace_policy
        .as_ref()
        .map(WorkspacePolicy::root)
        .or_else(|| {
            existing
                .as_ref()
                .and_then(|session| session.workspace.as_deref())
        });
    if let Some(existing) = existing.as_ref()
        && existing.workspace.as_deref() != workspace
    {
        bail!("saved session uses a different workspace");
    }
    let attachments = prepare_attachments(&args.attach, &provider, workspace_policy.as_ref())?;
    let (session_id, conversation) =
        open_conversation(store.as_ref(), existing.as_ref(), &provider, workspace)?;
    let status = (mode.agent() == AgentMode::Diagnose).then(|| collect_status_with_top(8));
    let history = status.as_ref().and_then(|_| {
        store
            .as_ref()
            .and_then(|store| store.query_history(86_400, 10).ok())
    });

    if args.events.is_none() && !json {
        writeln!(
            io::stderr(),
            "Asking {} in {} mode...",
            provider.model(),
            mode.agent().label()
        )?;
    }
    let destination = match &provider {
        ProviderSelection::Builtin { model } => model.clone(),
        ProviderSelection::Custom { id, model, .. } => format!("{id} ({model})"),
    };
    for attachment in &attachments {
        let dimensions = attachment
            .image_dimensions()
            .map_or_else(String::new, |(width, height)| format!(", {width}×{height}"));
        writeln!(
            io::stderr(),
            "Attachment {} ({} B, {}{}) → {}",
            attachment.name(),
            attachment.original_size(),
            attachment.part().mime_type(),
            dimensions,
            destination,
        )?;
    }
    if !args.confirm_image_upload
        && attachments
            .iter()
            .any(|item| item.image_dimensions().is_some())
    {
        for attachment in attachments
            .iter()
            .filter(|item| item.image_dimensions().is_some())
        {
            use cremlyn_core::ai::attachments::{attachment_thumbnail, thumbnail_text};
            let pixels = attachment_thumbnail(attachment)?;
            writeln!(
                io::stderr(),
                "Preview for {}\n{}",
                attachment.name(),
                thumbnail_text(&pixels)
            )?;
        }
        bail!("review the image preview and rerun with --confirm-image-upload to send it");
    }
    if interrupt.requested() {
        return Ok(AskExit::Cancelled);
    }

    let turn = start_turn(TurnRequest {
        provider,
        mode: mode.agent(),
        prompt: prompt.clone(),
        conversation,
        status,
        history,
        previous_interaction_id: None,
        effort: Default::default(),
        workspace_policy,
        attachments,
        active_path: None,
    })?;

    match collect_turn(&turn, &session_id, args.events, json, &interrupt)? {
        TurnOutcome::Completed(reply) => {
            if let Some(store) = &store
                && let Err(error) = store.record_chat_exchange(&session_id, &prompt, &reply)
            {
                writeln!(io::stderr(), "Could not save conversation history: {error}")?;
            }
            if args.events.is_none() {
                let mut stdout = io::stdout().lock();
                if json {
                    write_json(&mut stdout, &reply, true)?;
                } else {
                    render_ai_reply(&mut stdout, &reply, palette)?;
                }
            }
            Ok(AskExit::Complete)
        }
        TurnOutcome::Stopped(exit) => Ok(exit),
    }
}

fn read_prompt(args: &AskArgs, mode: Mode, interrupt: &Interrupt) -> Result<Option<String>> {
    if args.stdin {
        let (sender, receiver) = mpsc::channel();
        thread::Builder::new()
            .name("cremlyn-prompt-stdin".into())
            .spawn(move || {
                let mut prompt = Vec::new();
                let result = io::stdin()
                    .lock()
                    .take(MAX_PROMPT_BYTES + 1)
                    .read_to_end(&mut prompt)
                    .map(|_| prompt);
                let _ = sender.send(result);
            })?;
        while !interrupt.requested() {
            match receiver.recv_timeout(POLL_INTERVAL) {
                Ok(prompt) => {
                    let prompt = prompt.context("could not read prompt from stdin")?;
                    if prompt.len() as u64 > MAX_PROMPT_BYTES {
                        bail!("AI prompt exceeds 64 KiB");
                    }
                    let prompt =
                        String::from_utf8(prompt).context("prompt from stdin must be UTF-8")?;
                    return checked_prompt(prompt).map(Some);
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => bail!("stdin reader stopped"),
            }
        }
        return Ok(None);
    }
    if !args.prompt.is_empty() {
        return checked_prompt(args.prompt.join(" ")).map(Some);
    }
    let fallback = match mode {
        Mode::Diagnose => {
            "Diagnose my Linux workstation health right now. Highlight any memory, swap, CPU/thermal, disk, port, or systemd concerns and suggest concrete next steps."
        }
        Mode::Review => {
            "Review the current workspace changes and report findings with file and line evidence."
        }
        Mode::Chat if !args.attach.is_empty() => "Describe the attached material.",
        _ => bail!("provide a prompt as arguments or with --stdin"),
    };
    Ok(Some(fallback.to_owned()))
}

fn checked_prompt(prompt: String) -> Result<String> {
    if prompt.len() as u64 > MAX_PROMPT_BYTES {
        bail!("AI prompt exceeds 64 KiB");
    }
    if prompt.trim().is_empty() {
        bail!("AI prompt is empty");
    }
    Ok(prompt)
}

fn read_existing_session(
    store: Option<&HistoryStore>,
    id: Option<&str>,
) -> Result<Option<ChatSession>> {
    let Some(id) = id else { return Ok(None) };
    let Some(store) = store else {
        bail!("AI chat history is unavailable")
    };
    let session = store
        .get_chat_session(id)?
        .ok_or_else(|| anyhow!("unknown AI session `{id}`"))?;
    Ok(Some(session))
}

fn select_provider(args: &AskArgs, session: Option<&ChatSession>) -> Result<ProviderSelection> {
    let explicit = if let Some(id) = args.provider.as_deref() {
        if let Ok(model) = default_ai_model_for_provider(id) {
            Some(ProviderSelection::Builtin {
                model: model.to_owned(),
            })
        } else {
            Some(custom_provider(id)?)
        }
    } else {
        args.model
            .as_deref()
            .map(|model| ProviderSelection::Builtin {
                model: normalize_model(model),
            })
    };
    if let Some(session) = session {
        if let Some(provider) = session.provider.as_ref() {
            if let Some(explicit) = explicit
                && &explicit != provider
                && !matches!((args.provider.as_deref(), &explicit, provider),
                    (Some(_), ProviderSelection::Custom { id: left, .. }, ProviderSelection::Custom { id: right, .. }) if left == right)
            {
                bail!("saved session uses a different provider or model");
            }
            // The saved endpoint and protocol stay pinned. The gateway checks
            // whether a selected custom profile still matches them.
            gateway_for_selection(provider)?;
            return Ok(provider.clone());
        }
        let provider = explicit.ok_or_else(|| anyhow!("legacy session has no saved provider; select one with --provider or --model to resume in a new session"))?;
        if !args.confirm_history_transfer {
            bail!("use --confirm-history-transfer to send legacy history to the selected provider");
        }
        gateway_for_selection(&provider)?;
        return Ok(provider);
    }
    if let Some(provider) = explicit {
        return Ok(provider);
    }
    if env::var_os("CREMLYN_AI_MODEL").is_none()
        && env::var_os("CREMLYN_GEMINI_MODEL").is_none()
        && let Some(id) = selected_custom_ai_provider()?
    {
        return custom_provider(&id);
    }
    let gateway = GeminiGateway::from_env(None)?;
    Ok(ProviderSelection::Builtin {
        model: gateway.model().to_owned(),
    })
}

fn custom_provider(id: &str) -> Result<ProviderSelection> {
    list_custom_ai_providers()?
        .into_iter()
        .find(|profile| profile.id == id)
        .map(|profile| ProviderSelection::custom(&profile))
        .ok_or_else(|| anyhow!("unknown AI provider `{id}`"))
}

fn workspace_policy(
    path: Option<&Path>,
    mode: Mode,
    existing: Option<&ChatSession>,
) -> Result<Option<WorkspacePolicy>> {
    let Some(mode) = mode.workspace() else {
        if path.is_some() {
            bail!("--workspace requires --mode plan, build, or review");
        }
        return Ok(None);
    };
    let workspace = path
        .or_else(|| existing.and_then(|session| session.workspace.as_deref()))
        .map_or_else(env::current_dir, |path| Ok(path.to_owned()))?;
    WorkspacePolicy::load(&workspace, mode)
        .map(Some)
        .context("could not load workspace policy")
}

fn prepare_attachments(
    paths: &[PathBuf],
    provider: &ProviderSelection,
    workspace: Option<&WorkspacePolicy>,
) -> Result<Vec<cremlyn_core::ai::attachments::AttachmentPreview>> {
    let capabilities = attachment_capabilities(provider);
    let policy = workspace
        .map(|policy| AttachmentPolicy::restricted_to(&[policy.root().to_owned()]))
        .transpose()?
        .unwrap_or_default();
    let mut queue = AttachmentQueue::default();
    for path in paths {
        let resolved = workspace
            .map(|workspace| workspace.resolve(path, WorkspaceAccess::Read))
            .transpose()?;
        queue.push(prepare_attachment(
            resolved.as_deref().unwrap_or(path),
            &policy,
            capabilities,
        )?)?;
    }
    Ok(queue.items().to_vec())
}

fn open_conversation(
    store: Option<&HistoryStore>,
    existing: Option<&ChatSession>,
    provider: &ProviderSelection,
    workspace: Option<&Path>,
) -> Result<(String, ConversationContext)> {
    let session_id = match existing {
        Some(session) if session.provider.is_none() => {
            let store = store.ok_or_else(|| anyhow!("AI chat history is unavailable"))?;
            let id = store.fork_chat_session(&session.id, None, Some(provider))?;
            writeln!(io::stderr(), "Continuing legacy history in session {id}")?;
            id
        }
        Some(session) => session.id.clone(),
        None => new_chat_session_id("cli"),
    };
    let mut conversation = ConversationContext::default();
    if let Some(store) = store {
        store.bind_chat_session(&session_id, workspace, provider)?;
        if existing.is_some() {
            conversation = store.chat_context(&session_id, DEFAULT_CONTEXT_BUDGET)?;
        }
    }
    Ok((session_id, conversation))
}

enum TurnOutcome {
    Completed(AiReply),
    Stopped(AskExit),
}

fn collect_turn(
    turn: &TurnHandle,
    session_id: &str,
    format: Option<EventFormat>,
    json: bool,
    interrupt: &Interrupt,
) -> Result<TurnOutcome> {
    let mut cancellation_requested = false;
    loop {
        if interrupt.requested() && !cancellation_requested {
            cancellation_requested = true;
            turn.cancel();
        }
        let event = match turn.recv_timeout(POLL_INTERVAL) {
            Ok(event) => event,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) if cancellation_requested => {
                return Ok(TurnOutcome::Stopped(AskExit::Cancelled));
            }
            Err(RecvTimeoutError::Disconnected) => bail!("AI turn ended without a final event"),
        };
        let wrapped = CliEvent {
            schema_version: EVENT_SCHEMA_VERSION,
            session_id,
            event: &event,
        };
        if format.is_some() {
            write_json(&mut io::stdout().lock(), &wrapped, false)?;
        }
        match event.kind {
            AgentEventKind::ApprovalRequired { .. } => {
                turn.cancel();
                if format.is_none() {
                    if json {
                        write_json(&mut io::stdout().lock(), &wrapped, true)?;
                    } else {
                        write_json(&mut io::stderr().lock(), &wrapped, false)?;
                    }
                }
                let exit = if cancellation_requested {
                    AskExit::Cancelled
                } else {
                    AskExit::ApprovalRequired
                };
                return Ok(TurnOutcome::Stopped(exit));
            }
            AgentEventKind::Completed(reply) => return Ok(TurnOutcome::Completed(reply)),
            AgentEventKind::Failed(error) => bail!("{error}"),
            AgentEventKind::Cancelled => return Ok(TurnOutcome::Stopped(AskExit::Cancelled)),
            _ => {}
        }
    }
}

pub(super) fn run_sessions(args: SessionsArgs, json: bool) -> Result<()> {
    let store = HistoryStore::open(&default_db_path())?;
    let mut sessions = store.list_chat_sessions(args.limit as usize)?;
    for session in &mut sessions {
        session.title = redact_secrets(&session.title)
            .text
            .replace(char::is_control, " ");
    }
    let mut stdout = io::stdout().lock();
    if json {
        return write_json(&mut stdout, &sessions, true);
    }
    if sessions.is_empty() {
        writeln!(stdout, "No saved AI conversations.")?;
    }
    for session in sessions {
        writeln!(
            stdout,
            "{}  {} messages  {}",
            session.session_id, session.message_count, session.title
        )?;
    }
    Ok(())
}

fn write_json(output: &mut impl Write, value: &impl Serialize, pretty: bool) -> Result<()> {
    if pretty {
        serde_json::to_writer_pretty(&mut *output, value)?;
    } else {
        serde_json::to_writer(&mut *output, value)?;
    }
    writeln!(output)?;
    output.flush()?;
    Ok(())
}
