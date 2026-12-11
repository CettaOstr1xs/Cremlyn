//! Turn-scoped coordination for isolated, read-only child work.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde::Serialize;

use super::protected_paths::{FileAccess, authorize_agent_path, read_agent_file};
use super::redact_secrets;
use crate::error::CremlynError;

const MAX_CONCURRENT_CHILDREN: usize = 3;
const MAX_CHILDREN_PER_TURN: u64 = 24;
const MAX_CHILD_TURNS: u8 = 8;
const MAX_CHILD_TIME: Duration = Duration::from_secs(120);
const MAX_PROMPT_BYTES: usize = 16 * 1024;
const MAX_READ_BYTES: u64 = 64 * 1024;
const MAX_RESULT_BYTES: usize = 32 * 1024;
const MAX_FINDINGS: usize = 32;

fn invalid(message: &str) -> CremlynError {
    CremlynError::Ai(message.into())
}

#[derive(Debug, Copy, Clone, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(transparent)]
pub struct ChildTaskId(pub u64);

#[derive(Debug, Copy, Clone, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ChildRole {
    Explorer,
    Reviewer,
}

pub struct ChildSpec {
    pub role: ChildRole,
    pub prompt: String,
    pub roots: Vec<PathBuf>,
    pub time_budget: Duration,
    pub turn_budget: u8,
}

pub struct DraftFinding {
    pub path: PathBuf,
    pub line: Option<u32>,
    pub summary: String,
}

#[derive(Default)]
pub struct DraftChildResult {
    pub findings: Vec<DraftFinding>,
    pub discussion: String,
}

#[derive(Debug, Serialize)]
pub struct ChildFinding {
    pub path: PathBuf,
    pub line: Option<u32>,
    pub summary: String,
}

#[derive(Debug, Serialize)]
pub struct ChildResult {
    pub findings: Vec<ChildFinding>,
    pub discussion: String,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ChildEvent {
    Started { id: ChildTaskId, role: ChildRole },
    Progress { id: ChildTaskId, message: String },
    Completed { id: ChildTaskId },
    Failed { id: ChildTaskId, message: String },
    Cancelled { id: ChildTaskId, timed_out: bool },
}

/// The worker context exposes only bounded reads in the child's approved
/// roots. Call `begin_turn` before every provider request in the worker.
pub struct ChildContext {
    role: ChildRole,
    prompt: String,
    roots: Vec<PathBuf>,
    deadline: Instant,
    cancelled: Arc<AtomicBool>,
    progress: SyncSender<String>,
    turns_left: u8,
    progress_left: u8,
}

impl ChildContext {
    pub fn role(&self) -> ChildRole {
        self.role
    }

    pub fn prompt(&self) -> &str {
        &self.prompt
    }

    pub fn roots(&self) -> &[PathBuf] {
        &self.roots
    }

    pub fn time_remaining(&self) -> Duration {
        self.deadline.saturating_duration_since(Instant::now())
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Relaxed) || self.time_remaining().is_zero()
    }

    fn check_running(&self) -> Result<(), CremlynError> {
        if self.is_cancelled() {
            return Err(invalid("subagent cancelled or timed out"));
        }
        Ok(())
    }

    pub fn begin_turn(&mut self) -> Result<(), CremlynError> {
        self.check_running()?;
        if self.turns_left == 0 {
            return Err(invalid("subagent turn budget exhausted"));
        }
        self.turns_left -= 1;
        Ok(())
    }

    pub fn report(&mut self, message: &str) -> Result<(), CremlynError> {
        self.check_running()?;
        if self.progress_left == 0 {
            return Ok(());
        }
        self.progress_left -= 1;
        let message = bounded_redact(message, 1024)?;
        // Progress is best effort. It must never block a child or crowd out
        // the terminal status, which the coordinator obtains by joining.
        let _ = self.progress.try_send(message);
        Ok(())
    }

    pub fn read_text(&self, path: &Path) -> Result<String, CremlynError> {
        self.check_running()?;
        let path = scoped_path(path, &self.roots)?;
        let text = read_agent_file(&path, MAX_READ_BYTES)?;
        self.check_running()?;
        bounded_redact(&text, MAX_READ_BYTES as usize)
    }
}

fn bounded_redact(text: &str, limit: usize) -> Result<String, CremlynError> {
    if text.len() > limit {
        return Err(invalid("subagent text limit exceeded"));
    }
    let text = redact_secrets(text).text;
    if text.len() > limit {
        return Err(invalid("redacted subagent text limit exceeded"));
    }
    Ok(text)
}

fn scoped_path(path: &Path, roots: &[PathBuf]) -> Result<PathBuf, CremlynError> {
    let path = if path.is_absolute() {
        path.to_path_buf()
    } else if let [root] = roots {
        root.join(path)
    } else {
        return Err(invalid(
            "subagent requires an absolute path when using multiple roots",
        ));
    };
    let path = authorize_agent_path(&path, FileAccess::Read)?;
    if !roots.iter().any(|root| path.starts_with(root)) {
        return Err(invalid("subagent path is outside its approved roots"));
    }
    Ok(path)
}

fn canonical_roots(roots: &[PathBuf]) -> Result<Vec<PathBuf>, CremlynError> {
    let roots = roots
        .iter()
        .map(|root| authorize_agent_path(root, FileAccess::Read))
        .collect::<Result<Vec<_>, _>>()?;
    if roots.iter().any(|root| !root.is_dir()) {
        return Err(invalid("subagent roots must be directories"));
    }
    Ok(roots)
}

fn finalize(context: &ChildContext, draft: DraftChildResult) -> Result<ChildResult, CremlynError> {
    context.check_running()?;
    if draft.findings.len() > MAX_FINDINGS {
        return Err(invalid("subagent finding limit exceeded"));
    }
    let discussion = bounded_redact(&draft.discussion, MAX_RESULT_BYTES)?;
    let mut remaining = MAX_RESULT_BYTES - discussion.len();
    let mut findings = Vec::with_capacity(draft.findings.len());
    for finding in draft.findings {
        let path = scoped_path(&finding.path, context.roots())?;
        if !path.is_file() || finding.line == Some(0) {
            return Err(invalid(
                "subagent finding must reference a file and a positive line",
            ));
        }
        let summary = bounded_redact(&finding.summary, remaining)?;
        remaining -= summary.len();
        findings.push(ChildFinding {
            path,
            line: finding.line,
            summary,
        });
    }
    Ok(ChildResult {
        findings,
        discussion,
    })
}

struct RunningChild {
    task: JoinHandle<Result<ChildResult, CremlynError>>,
    progress: Receiver<String>,
    cancelled: Arc<AtomicBool>,
    deadline: Instant,
    cancel_reported: bool,
}

/// Coordinator owned by the parent turn. A closed parent preserves completed
/// results and prevents any later child from being started.
pub struct SubagentCoordinator {
    roots: Vec<PathBuf>,
    next_id: u64,
    closed: bool,
    running: BTreeMap<ChildTaskId, RunningChild>,
    completed: BTreeMap<ChildTaskId, ChildResult>,
    events: Vec<ChildEvent>,
}

impl SubagentCoordinator {
    pub fn new(parent_roots: &[PathBuf]) -> Result<Self, CremlynError> {
        Ok(Self {
            roots: canonical_roots(parent_roots)?,
            next_id: 1,
            closed: false,
            running: BTreeMap::new(),
            completed: BTreeMap::new(),
            events: Vec::new(),
        })
    }

    /// Start a first-generation child using a trusted core worker. Cancellation
    /// is cooperative. The worker must apply the supplied time budget when
    /// making blocking provider requests.
    pub fn spawn_subagent(
        &mut self,
        spec: ChildSpec,
        worker: impl FnOnce(&mut ChildContext) -> Result<DraftChildResult, CremlynError>
        + Send
        + 'static,
    ) -> Result<ChildTaskId, CremlynError> {
        self.refresh();
        if self.closed || self.next_id > MAX_CHILDREN_PER_TURN {
            return Err(invalid("parent turn cannot start another subagent"));
        }
        if self.running.len() == MAX_CONCURRENT_CHILDREN {
            return Err(invalid("three subagents are already running"));
        }
        if spec.time_budget.is_zero()
            || spec.time_budget > MAX_CHILD_TIME
            || !(1..=MAX_CHILD_TURNS).contains(&spec.turn_budget)
            || spec.prompt.trim().is_empty()
        {
            return Err(invalid(
                "subagent requires a non-empty prompt and bounded time and turns",
            ));
        }
        let roots = canonical_roots(&spec.roots)?;
        if roots.is_empty()
            || roots
                .iter()
                .any(|root| !self.roots.iter().any(|allowed| root.starts_with(allowed)))
        {
            return Err(invalid("subagent roots exceed the parent workspace policy"));
        }
        let id = ChildTaskId(self.next_id);
        let role = spec.role;
        let deadline = Instant::now() + spec.time_budget;
        let cancelled = Arc::new(AtomicBool::new(false));
        let (sender, progress) = sync_channel(16);
        let mut context = ChildContext {
            role,
            prompt: bounded_redact(&spec.prompt, MAX_PROMPT_BYTES)?,
            roots,
            deadline,
            cancelled: Arc::clone(&cancelled),
            progress: sender,
            turns_left: spec.turn_budget,
            progress_left: 32,
        };
        let task = thread::Builder::new()
            .name(format!("cremlyn-child-{}", id.0))
            .spawn(move || {
                context.check_running()?;
                let draft = worker(&mut context)?;
                finalize(&context, draft)
            })?;
        self.next_id += 1;
        self.running.insert(
            id,
            RunningChild {
                task,
                progress,
                cancelled,
                deadline,
                cancel_reported: false,
            },
        );
        self.events.push(ChildEvent::Started { id, role });
        Ok(id)
    }

    fn refresh(&mut self) {
        let mut finished = Vec::new();
        let now = Instant::now();
        for (&id, child) in &mut self.running {
            for message in child.progress.try_iter().take(16) {
                if !child.cancel_reported {
                    self.events.push(ChildEvent::Progress { id, message });
                }
            }
            if child.task.is_finished() {
                finished.push(id);
            } else if now >= child.deadline && !child.cancel_reported {
                child.cancelled.store(true, Ordering::Relaxed);
                child.cancel_reported = true;
                self.events.push(ChildEvent::Cancelled {
                    id,
                    timed_out: true,
                });
            }
        }
        for id in finished {
            let Some(child) = self.running.remove(&id) else {
                continue;
            };
            let result = child.task.join();
            if child.cancel_reported {
                continue;
            }
            match result {
                Ok(Ok(result)) => {
                    self.completed.insert(id, result);
                    self.events.push(ChildEvent::Completed { id });
                }
                Ok(Err(_)) if now >= child.deadline => {
                    self.events.push(ChildEvent::Cancelled {
                        id,
                        timed_out: true,
                    });
                }
                Ok(Err(error)) => {
                    let message = bounded_redact(&error.to_string(), 1024)
                        .unwrap_or_else(|_| "subagent worker returned an oversized error".into());
                    self.events.push(ChildEvent::Failed { id, message });
                }
                Err(_) => self.events.push(ChildEvent::Failed {
                    id,
                    message: "subagent worker panicked".into(),
                }),
            }
        }
    }

    pub fn poll_events(&mut self) -> Vec<ChildEvent> {
        self.refresh();
        std::mem::take(&mut self.events)
    }

    pub fn completed(&self) -> &BTreeMap<ChildTaskId, ChildResult> {
        &self.completed
    }

    pub fn cancel(&mut self, id: ChildTaskId) -> bool {
        self.refresh();
        let Some(child) = self.running.get_mut(&id) else {
            return false;
        };
        if child.cancel_reported {
            return false;
        }
        child.cancelled.store(true, Ordering::Relaxed);
        child.cancel_reported = true;
        self.events.push(ChildEvent::Cancelled {
            id,
            timed_out: false,
        });
        true
    }

    pub fn cancel_all(&mut self) {
        self.closed = true;
        self.refresh();
        for (&id, child) in &mut self.running {
            if !child.cancel_reported {
                child.cancelled.store(true, Ordering::Relaxed);
                child.cancel_reported = true;
                self.events.push(ChildEvent::Cancelled {
                    id,
                    timed_out: false,
                });
            }
        }
    }
}

impl Drop for SubagentCoordinator {
    fn drop(&mut self) {
        for child in self.running.values() {
            child.cancelled.store(true, Ordering::Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(root: &Path, role: ChildRole) -> ChildSpec {
        ChildSpec {
            role,
            prompt: "Inspect the workspace".into(),
            roots: vec![root.to_owned()],
            time_budget: Duration::from_secs(2),
            turn_budget: 1,
        }
    }

    fn wait_for_event(
        coordinator: &mut SubagentCoordinator,
        matches: impl Fn(&ChildEvent) -> bool,
    ) -> bool {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            if coordinator.poll_events().iter().any(&matches) {
                return true;
            }
            thread::sleep(Duration::from_millis(2));
        }
        false
    }

    fn slow_worker(context: &mut ChildContext) -> Result<DraftChildResult, CremlynError> {
        while !context.is_cancelled() {
            thread::sleep(Duration::from_millis(2));
        }
        context.check_running()?;
        Ok(DraftChildResult::default())
    }

    #[test]
    fn scopes_children_and_retains_completed_findings_after_parent_cancellation()
    -> Result<(), CremlynError> {
        let root = std::env::current_dir()?;
        let mut coordinator = SubagentCoordinator::new(std::slice::from_ref(&root))?;
        let explorer = coordinator.spawn_subagent(spec(&root, ChildRole::Explorer), |context| {
            context.begin_turn()?;
            assert!(context.begin_turn().is_err());
            assert!(context.read_text(Path::new("/etc/passwd")).is_err());
            assert!(
                context
                    .read_text(Path::new("./Cargo.toml"))?
                    .contains("[package]")
            );
            context.report("Read manifest")?;
            Ok(DraftChildResult {
                findings: vec![DraftFinding {
                    path: "Cargo.toml".into(),
                    line: Some(1),
                    summary: "Manifest found".into(),
                }],
                discussion: "Reviewed the package manifest".into(),
            })
        })?;
        let reviewer = coordinator.spawn_subagent(spec(&root, ChildRole::Reviewer), slow_worker)?;
        assert!(wait_for_event(&mut coordinator, |event| {
            matches!(event, ChildEvent::Completed { id } if *id == explorer)
        }));
        coordinator.cancel_all();
        assert!(coordinator.poll_events().iter().any(|event| {
            matches!(event, ChildEvent::Cancelled { id, timed_out: false } if *id == reviewer)
        }));
        assert_eq!(coordinator.completed()[&explorer].findings[0].line, Some(1));
        assert!(
            coordinator
                .spawn_subagent(spec(&root, ChildRole::Explorer), slow_worker)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn bounds_concurrency_and_rejects_expanded_scope() -> Result<(), CremlynError> {
        let root = std::env::current_dir()?;
        let mut coordinator = SubagentCoordinator::new(std::slice::from_ref(&root))?;
        let outside = spec(Path::new("/"), ChildRole::Explorer);
        assert!(coordinator.spawn_subagent(outside, slow_worker).is_err());
        let first = coordinator.spawn_subagent(spec(&root, ChildRole::Explorer), slow_worker)?;
        coordinator.spawn_subagent(spec(&root, ChildRole::Reviewer), slow_worker)?;
        coordinator.spawn_subagent(spec(&root, ChildRole::Explorer), slow_worker)?;
        assert!(
            coordinator
                .spawn_subagent(spec(&root, ChildRole::Reviewer), slow_worker)
                .is_err()
        );
        assert!(coordinator.cancel(first));
        assert!(!coordinator.cancel(first));
        Ok(())
    }

    #[test]
    fn reports_worker_failure_and_deadline() -> Result<(), CremlynError> {
        let root = std::env::current_dir()?;
        let mut coordinator = SubagentCoordinator::new(std::slice::from_ref(&root))?;
        let failing = coordinator.spawn_subagent(spec(&root, ChildRole::Reviewer), |_| {
            Err(invalid("fixture failed"))
        })?;
        assert!(wait_for_event(&mut coordinator, |event| {
            matches!(event, ChildEvent::Failed { id, .. } if *id == failing)
        }));
        let mut timeout = spec(&root, ChildRole::Explorer);
        timeout.time_budget = Duration::from_millis(10);
        let timed_out = coordinator.spawn_subagent(timeout, slow_worker)?;
        assert!(wait_for_event(&mut coordinator, |event| {
            matches!(event, ChildEvent::Cancelled { id, timed_out: true } if *id == timed_out)
        }));
        Ok(())
    }
}
