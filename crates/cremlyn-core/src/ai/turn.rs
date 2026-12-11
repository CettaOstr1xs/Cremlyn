//! Ordered events, cancellation, and approval responses for a single turn.

use std::sync::{
    Arc, Condvar, Mutex, MutexGuard,
    mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
};
use std::{thread, time::Duration};

use serde::Serialize;

use crate::error::CremlynError;

use super::{AiReply, PendingToolApproval, custom, redact_line};

/// An ordered event scoped to one turn.
#[derive(Debug, Clone, Serialize)]
pub struct AgentEvent {
    /// Stable turn identifier.
    pub turn_id: String,
    /// Position in the event stream, starting at one.
    pub sequence: u64,
    /// Turn lifecycle event.
    #[serde(flatten)]
    pub kind: AgentEventKind,
}

/// Turn lifecycle events in emission order.
#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", content = "data", rename_all = "snake_case")]
pub enum AgentEventKind {
    /// The worker accepted the request.
    Started,
    /// Redacted assistant text received during the turn.
    TextDelta(String),
    /// The worker started a local tool.
    ToolStarted { action_id: String, name: String },
    /// The local tool finished, possibly after the user requested cancellation.
    ToolFinished {
        action_id: String,
        name: String,
        summary: String,
    },
    /// The worker is waiting for a decision about a specific action.
    ApprovalRequired {
        action_id: String,
        tool_name: String,
        action_title: String,
        impact_preview: String,
    },
    /// The worker completed the turn.
    Completed(AiReply),
    /// The worker encountered an error.
    Failed(String),
    /// The worker stopped at the user's request.
    Cancelled,
}

/// Decision for a particular pending action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApprovalResponse {
    /// Authorize the displayed action.
    Approve,
    /// Continue without executing the action.
    Deny,
}

/// Controls a running turn and receives its ordered events.
pub struct TurnHandle {
    turn_id: String,
    control: Arc<TurnControl>,
    events: Receiver<AgentEvent>,
}

impl TurnHandle {
    /// Identifier shared by all events for this turn.
    pub fn turn_id(&self) -> &str {
        &self.turn_id
    }

    /// Return the next available event without blocking.
    ///
    /// # Errors
    ///
    /// Returns Empty if there is no event or Disconnected if the worker exited.
    pub fn try_recv(&self) -> Result<AgentEvent, TryRecvError> {
        self.events.try_recv()
    }

    /// Wait up to the given duration for an event.
    ///
    /// # Errors
    ///
    /// Returns Timeout when the wait expires or Disconnected if the worker exited.
    pub fn recv_timeout(&self, timeout: Duration) -> Result<AgentEvent, RecvTimeoutError> {
        self.events.recv_timeout(timeout)
    }

    /// Request cancellation of the active turn.
    pub fn cancel(&self) {
        let mut state = self.control.lock();
        if !state.terminal {
            state.cancelled = true;
            state.pending = None;
            self.control.changed.notify_all();
        }
    }

    /// Submit a decision, returning whether the active worker accepted it.
    pub fn respond_to_approval(
        &self,
        turn_id: &str,
        action_id: &str,
        approval: ApprovalResponse,
    ) -> bool {
        let mut state = self.control.lock();
        if turn_id != self.turn_id || state.cancelled || state.terminal {
            return false;
        }
        let Some(pending) = state.pending.as_mut() else {
            return false;
        };
        if pending.action_id != action_id || pending.response.is_some() {
            return false;
        }
        pending.response = Some(approval);
        self.control.changed.notify_all();
        true
    }
}

impl Drop for TurnHandle {
    fn drop(&mut self) {
        self.cancel();
    }
}

#[derive(Default)]
struct TurnControl {
    state: Mutex<TurnState>,
    changed: Condvar,
}

impl TurnControl {
    fn lock(&self) -> MutexGuard<'_, TurnState> {
        self.state.lock().unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Default)]
struct TurnState {
    cancelled: bool,
    terminal: bool,
    pending: Option<PendingResponse>,
}

struct PendingResponse {
    action_id: String,
    response: Option<ApprovalResponse>,
}

pub(super) struct TurnContext {
    turn_id: String,
    sequence: u64,
    control: Arc<TurnControl>,
    events: Sender<AgentEvent>,
    redactor: StreamRedactor,
    emitted_text: bool,
}

pub(super) fn spawn_turn(
    turn_id: String,
    work: impl FnOnce(&mut TurnContext) -> Result<AiReply, CremlynError> + Send + 'static,
) -> Result<TurnHandle, CremlynError> {
    let control = Arc::new(TurnControl::default());
    let (sender, events) = mpsc::channel();
    let mut context = TurnContext {
        turn_id: turn_id.clone(),
        sequence: 0,
        control: Arc::clone(&control),
        events: sender,
        redactor: StreamRedactor::new(custom::configured_keys()),
        emitted_text: false,
    };
    thread::Builder::new()
        .name(String::from("cremlyn-ai-turn"))
        .spawn(move || {
            context.emit(AgentEventKind::Started);
            let result = context.check_cancelled().and_then(|()| work(&mut context));
            context.finish(result);
        })?;
    Ok(TurnHandle {
        turn_id,
        control,
        events,
    })
}

impl TurnContext {
    pub(super) fn cancelled(&self) -> bool {
        self.control.lock().cancelled
    }

    pub(super) fn cancellation_check(&self) -> impl Fn() -> bool + 'static {
        let control = Arc::clone(&self.control);
        move || control.lock().cancelled
    }

    pub(super) fn check_cancelled(&self) -> Result<(), CremlynError> {
        if self.cancelled() {
            return Err(cancelled_error());
        }
        Ok(())
    }

    pub(super) fn set_redaction_secret(&mut self, secret: &str) {
        if !secret.is_empty() && !self.redactor.secrets.iter().any(|stored| stored == secret) {
            self.redactor.secrets.push(secret.to_owned());
            self.redactor
                .secrets
                .sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        }
    }

    pub(super) fn text_delta(&mut self, text: &str) {
        let control = Arc::clone(&self.control);
        let state = control.lock();
        if state.cancelled {
            return;
        }
        let text = self.redactor.push(text);
        self.send_text(text);
    }

    pub(super) fn finish_text(&mut self) {
        let control = Arc::clone(&self.control);
        let state = control.lock();
        if !state.cancelled {
            let text = self.redactor.finish();
            self.send_text(text);
        }
    }

    pub(super) fn redact(&self, text: &str) -> String {
        self.redactor.redact(text)
    }

    pub(super) fn tool_started(&mut self, action_id: &str, name: &str) -> Result<(), CremlynError> {
        self.emit(AgentEventKind::ToolStarted {
            action_id: self.redact(action_id),
            name: self.redact(name),
        })
        .then_some(())
        .ok_or_else(cancelled_error)
    }

    pub(super) fn tool_finished(&mut self, action_id: &str, name: &str, summary: &str) {
        self.emit(AgentEventKind::ToolFinished {
            action_id: self.redact(action_id),
            name: self.redact(name),
            summary: self.redact(summary),
        });
    }

    pub(super) fn approval(
        &mut self,
        pending: &PendingToolApproval,
    ) -> Result<ApprovalResponse, CremlynError> {
        let control = Arc::clone(&self.control);
        let mut state = control.lock();
        if state.cancelled || state.terminal {
            return Err(cancelled_error());
        }
        let action_id = format!("approval-{}", self.sequence + 1);
        state.pending = Some(PendingResponse {
            action_id: action_id.clone(),
            response: None,
        });
        self.send(AgentEventKind::ApprovalRequired {
            action_id,
            tool_name: self.redact(&pending.tool_name),
            action_title: self.redact(&pending.action_title),
            impact_preview: self.redact(&pending.impact_preview),
        });
        loop {
            if state.cancelled {
                return Err(cancelled_error());
            }
            if let Some(response) = state.pending.as_ref().and_then(|pending| pending.response) {
                state.pending = None;
                return Ok(response);
            }
            state = control
                .changed
                .wait(state)
                .unwrap_or_else(|error| error.into_inner());
        }
    }

    fn finish(&mut self, result: Result<AiReply, CremlynError>) {
        let result = result.map(|mut reply| {
            if !self.emitted_text && self.redactor.buffer.is_empty() {
                self.text_delta(&reply.text);
            }
            self.finish_text();
            reply.text = self.redact(&reply.text);
            reply.interaction_id = reply.interaction_id.map(|id| self.redact(&id));
            reply.model = self.redact(&reply.model);
            for log in &mut reply.tools_used {
                log.tool = self.redact(&log.tool);
                log.summary = self.redact(&log.summary);
            }
            reply
        });
        let control = Arc::clone(&self.control);
        let mut state = control.lock();
        if state.cancelled || result.is_err() {
            let text = self.redactor.finish_interrupted();
            self.send_text(text);
        }
        state.terminal = true;
        state.pending = None;
        let terminal = if state.cancelled {
            AgentEventKind::Cancelled
        } else {
            match result {
                Ok(reply) => AgentEventKind::Completed(reply),
                Err(error) => AgentEventKind::Failed(self.redact(&error.to_string())),
            }
        };
        self.send(terminal);
    }

    fn send_text(&mut self, text: String) {
        if !text.is_empty() {
            self.send(AgentEventKind::TextDelta(text));
            self.emitted_text = true;
        }
    }

    fn emit(&mut self, kind: AgentEventKind) -> bool {
        let control = Arc::clone(&self.control);
        let state = control.lock();
        if state.terminal
            || (state.cancelled
                && !matches!(
                    kind,
                    AgentEventKind::Started | AgentEventKind::ToolFinished { .. }
                ))
        {
            return false;
        }
        self.send(kind);
        true
    }

    fn send(&mut self, kind: AgentEventKind) {
        self.sequence += 1;
        let _ = self.events.send(AgentEvent {
            turn_id: self.turn_id.clone(),
            sequence: self.sequence,
            kind,
        });
    }
}

fn cancelled_error() -> CremlynError {
    CremlynError::Ai(String::from("turn cancelled"))
}

struct StreamRedactor {
    secrets: Vec<String>,
    buffer: String,
}

impl StreamRedactor {
    fn new(mut secrets: Vec<String>) -> Self {
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
        secrets.dedup();
        Self {
            secrets,
            buffer: String::new(),
        }
    }

    fn push(&mut self, text: &str) -> String {
        self.buffer.push_str(text);
        let mut end = token_end(&self.buffer);
        // Retain both halves when a known credential crosses the current token boundary.
        loop {
            let previous = end;
            for secret in &self.secrets {
                if let Some((start, _)) = self
                    .buffer
                    .match_indices(secret)
                    .find(|(start, _)| *start < end && start + secret.len() > end)
                {
                    end = token_end(&self.buffer[..start]);
                }
                for (start, _) in self.buffer.char_indices().rev() {
                    if self.buffer.len() - start >= secret.len() {
                        break;
                    }
                    if start < end && secret.starts_with(&self.buffer[start..]) {
                        end = token_end(&self.buffer[..start]);
                    }
                }
            }
            if previous == end {
                break;
            }
        }
        let safe = self.buffer.drain(..end).collect::<String>();
        self.redact(&safe)
    }

    fn finish(&mut self) -> String {
        let buffer = std::mem::take(&mut self.buffer);
        self.redact(&buffer)
    }

    fn finish_interrupted(&mut self) -> String {
        let mut buffer = self.finish();
        // A trailing fragment could be the beginning of a credential whose remaining bytes never arrived.
        let partial = self
            .secrets
            .iter()
            .filter_map(|secret| {
                buffer.char_indices().find_map(|(index, _)| {
                    let tail = &buffer[index..];
                    (tail.len() < secret.len() && secret.starts_with(tail)).then_some(index)
                })
            })
            .min();
        if let Some(start) = partial {
            buffer.truncate(start);
            buffer.push_str("[REDACTED]");
        }
        buffer
    }

    fn redact(&self, text: &str) -> String {
        let mut safe = text.to_owned();
        for secret in &self.secrets {
            safe = safe.replace(secret, "[REDACTED]");
        }
        safe.split_inclusive('\n')
            .map(|line| {
                let (line, suffix) = line
                    .strip_suffix('\n')
                    .map_or((line, ""), |line| (line, "\n"));
                let (mut clean, _) = redact_line(line);
                clean.push_str(suffix);
                clean
            })
            .collect()
    }
}

fn token_end(text: &str) -> usize {
    let Some(index) = text.rfind([' ', '\n']) else {
        return 0;
    };
    let end = index + 1;
    let prefix = &text[..end];
    let trimmed = prefix.trim_end_matches(' ');
    if let Some(last) = trimmed.rsplit([' ', '\n']).next()
        && (last.eq_ignore_ascii_case("Bearer") || last.eq_ignore_ascii_case("Basic"))
    {
        return trimmed.len() - last.len();
    }
    end
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    const EVENT_TIMEOUT: Duration = Duration::from_secs(3);
    const TEST_KEY: &str = "opaque-test-credential";

    fn reply(text: &str) -> AiReply {
        AiReply {
            text: text.to_owned(),
            interaction_id: None,
            model: String::from("fixture-model"),
            redactions_applied: 0,
            tools_used: Vec::new(),
        }
    }

    fn approval_fixture() -> PendingToolApproval {
        PendingToolApproval {
            interaction_id: String::from("interaction"),
            model: String::from("fixture-model"),
            call_id: String::from("provider-action"),
            tool_name: String::from("tool_fixture"),
            arguments: serde_json::json!({"input": TEST_KEY}),
            action_title: String::from("Test action"),
            impact_preview: format!("Fixture impact {TEST_KEY}"),
            tools_so_far: Vec::new(),
            redactions_applied: 0,
            continuation_messages: Some(vec![serde_json::json!({"secret": TEST_KEY})]),
        }
    }

    #[test]
    fn credential_split_across_text_events_stays_redacted() {
        let handle = spawn_turn(String::from("turn-1"), |context| {
            context.set_redaction_secret(TEST_KEY);
            context.text_delta("prefix opaque-test-");
            context.text_delta("credential suffix");
            Ok(reply("prefix opaque-test-credential suffix"))
        })
        .unwrap();
        let mut draft = String::new();
        let mut sequence = 0;
        loop {
            let event = handle.recv_timeout(EVENT_TIMEOUT).unwrap();
            sequence += 1;
            assert_eq!(event.sequence, sequence);
            assert_eq!(event.turn_id, "turn-1");
            assert!(!serde_json::to_string(&event).unwrap().contains(TEST_KEY));
            match event.kind {
                AgentEventKind::Started => assert_eq!(sequence, 1),
                AgentEventKind::TextDelta(text) => draft.push_str(&text),
                AgentEventKind::Completed(completed) => {
                    assert_eq!(completed.text, "prefix [REDACTED] suffix");
                    assert_eq!(draft, completed.text);
                    break;
                }
                _ => panic!("unexpected event"),
            }
        }
    }

    #[test]
    fn cancellation_clears_waiting_approval_and_refuses_stale_response() {
        let executed = Arc::new(AtomicBool::new(false));
        let work_executed = Arc::clone(&executed);
        let handle = spawn_turn(String::from("turn-2"), move |context| {
            context.set_redaction_secret(TEST_KEY);
            if context.approval(&approval_fixture())? == ApprovalResponse::Approve {
                work_executed.store(true, Ordering::Relaxed);
            }
            Ok(reply("finished"))
        })
        .unwrap();
        let started = handle.recv_timeout(EVENT_TIMEOUT).unwrap();
        assert!(matches!(started.kind, AgentEventKind::Started));
        let approval = handle.recv_timeout(EVENT_TIMEOUT).unwrap();
        let encoded = serde_json::to_string(&approval).unwrap();
        assert!(!encoded.contains(TEST_KEY));
        assert!(!encoded.contains("arguments"));
        let AgentEventKind::ApprovalRequired { action_id, .. } = approval.kind else {
            panic!("approval event missing");
        };
        assert!(!handle.respond_to_approval("wrong turn", &action_id, ApprovalResponse::Approve));
        assert!(!handle.respond_to_approval("turn-2", "wrong action", ApprovalResponse::Approve));
        handle.cancel();
        assert!(!handle.respond_to_approval("turn-2", &action_id, ApprovalResponse::Approve));
        let terminal = handle.recv_timeout(EVENT_TIMEOUT).unwrap();
        assert!(matches!(terminal.kind, AgentEventKind::Cancelled));
        assert!(!executed.load(Ordering::Relaxed));
        assert!(matches!(
            handle.recv_timeout(EVENT_TIMEOUT),
            Err(RecvTimeoutError::Disconnected)
        ));
    }

    #[test]
    fn cancellation_reports_the_result_of_an_already_started_tool() {
        let (release, held) = mpsc::channel();
        let handle = spawn_turn(String::from("turn-3"), move |context| {
            context.tool_started("fixture", "read_status")?;
            held.recv_timeout(EVENT_TIMEOUT)
                .map_err(|_| cancelled_error())?;
            context.tool_finished("fixture", "read_status", "finished");
            context.tool_started("never-started", "other")?;
            Ok(reply("finished"))
        })
        .unwrap();
        assert!(matches!(
            handle.recv_timeout(EVENT_TIMEOUT).unwrap().kind,
            AgentEventKind::Started
        ));
        assert!(matches!(
            handle.recv_timeout(EVENT_TIMEOUT).unwrap().kind,
            AgentEventKind::ToolStarted { .. }
        ));
        handle.cancel();
        release.send(()).unwrap();
        assert!(matches!(
            handle.recv_timeout(EVENT_TIMEOUT).unwrap().kind,
            AgentEventKind::ToolFinished { .. }
        ));
        assert!(matches!(
            handle.recv_timeout(EVENT_TIMEOUT).unwrap().kind,
            AgentEventKind::Cancelled
        ));
    }
}
