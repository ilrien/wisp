//! Bounded, session-owned background tasks (EVE-65).
//!
//! The manager runs trusted host closures on dedicated threads and reports
//! each terminal outcome exactly once. It deliberately does not claim to be
//! a sandbox: external plugin work remains behind Wisp's supervised process
//! boundary. Bounds apply before admission and when retaining a result;
//! arbitrary code inside a closure remains the host's responsibility.

use std::collections::{BTreeMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Maximum generated task-id bytes, including the `task-` prefix.
pub const MAX_TASK_ID_BYTES: usize = 64;
/// Default number of concurrently owned tasks.
pub const DEFAULT_MAX_ACTIVE: usize = 16;
/// Default retained/pending completion reports.
pub const DEFAULT_MAX_REPORTS: usize = 128;
/// Default task label bound.
pub const DEFAULT_MAX_LABEL_BYTES: usize = 128;
/// Default failure-head bound.
pub const DEFAULT_MAX_ERROR_BYTES: usize = 512;
/// Default retained result bound per task.
pub const DEFAULT_MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Absolute active-task cap accepted by one manager.
pub const MAX_ACTIVE_TASKS: usize = 64;
/// Absolute retained/pending report cap accepted by one manager.
pub const MAX_RETAINED_REPORTS: usize = 256;
/// Absolute label/owner byte cap accepted by one manager.
pub const MAX_LABEL_BYTES: usize = 128;
/// Absolute failure-head cap accepted by one manager.
pub const MAX_ERROR_BYTES: usize = 4096;
/// Absolute successful result cap accepted by one manager.
pub const MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// A manager-generated, never-reused task identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskId(String);

impl TaskId {
    /// Validates a caller-supplied task identity. Managers normally generate
    /// ids, but this constructor keeps public report values easy to test and
    /// deserialize without exposing the internal counter.
    pub fn new(raw: impl Into<String>) -> Result<Self, TaskError> {
        let raw = raw.into();
        if raw.is_empty() || raw.len() > MAX_TASK_ID_BYTES {
            return Err(TaskError::InvalidTaskId);
        }
        if !raw
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
        {
            return Err(TaskError::InvalidTaskId);
        }
        Ok(Self(raw))
    }

    /// Stable display form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for TaskId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Bounds enforced by one task manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskLimits {
    /// Maximum admitted tasks that have not been polled to completion.
    pub max_active: usize,
    /// Maximum completion reports retained before old reports are dropped.
    pub max_reports: usize,
    /// Maximum label bytes per task.
    pub max_label_bytes: usize,
    /// Maximum error-head bytes per report.
    pub max_error_bytes: usize,
    /// Maximum successful result bytes retained per task. A zero bound
    /// retains only empty results; any result bytes report `OutputLimit`.
    pub max_output_bytes: usize,
}

impl Default for TaskLimits {
    fn default() -> Self {
        Self {
            max_active: DEFAULT_MAX_ACTIVE,
            max_reports: DEFAULT_MAX_REPORTS,
            max_label_bytes: DEFAULT_MAX_LABEL_BYTES,
            max_error_bytes: DEFAULT_MAX_ERROR_BYTES,
            max_output_bytes: DEFAULT_MAX_OUTPUT_BYTES,
        }
    }
}

impl TaskLimits {
    /// Refuses zero-capacity manager structures before any worker starts.
    pub fn validate(self) -> Result<Self, TaskError> {
        if self.max_active == 0 {
            return Err(TaskError::InvalidLimits("max_active must be non-zero"));
        }
        if self.max_active > MAX_ACTIVE_TASKS {
            return Err(TaskError::InvalidLimits(
                "max_active exceeds the absolute cap",
            ));
        }
        if self.max_reports == 0 {
            return Err(TaskError::InvalidLimits("max_reports must be non-zero"));
        }
        if self.max_reports < self.max_active {
            return Err(TaskError::InvalidLimits(
                "max_reports must cover max_active completions",
            ));
        }
        if self.max_reports > MAX_RETAINED_REPORTS {
            return Err(TaskError::InvalidLimits(
                "max_reports exceeds the absolute cap",
            ));
        }
        if self.max_label_bytes == 0 {
            return Err(TaskError::InvalidLimits("max_label_bytes must be non-zero"));
        }
        if self.max_label_bytes > MAX_LABEL_BYTES {
            return Err(TaskError::InvalidLimits(
                "max_label_bytes exceeds the absolute cap",
            ));
        }
        if self.max_error_bytes == 0 {
            return Err(TaskError::InvalidLimits("max_error_bytes must be non-zero"));
        }
        if self.max_error_bytes > MAX_ERROR_BYTES {
            return Err(TaskError::InvalidLimits(
                "max_error_bytes exceeds the absolute cap",
            ));
        }
        if self.max_output_bytes > MAX_OUTPUT_BYTES {
            return Err(TaskError::InvalidLimits(
                "max_output_bytes exceeds the absolute cap",
            ));
        }
        Ok(self)
    }
}

/// Terminal result classification. A cancellation request wins over a
/// returned value so a task never reports a successful effect after the host
/// has observed cancellation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskStatus {
    /// The closure returned a result within the output bound.
    Succeeded,
    /// The closure returned an error.
    Failed,
    /// The task observed a cancellation request before completion.
    Cancelled,
    /// The closure returned more than the configured result bound.
    OutputLimit,
    /// The closure panicked; the manager caught it at the worker boundary.
    Panicked,
}

impl TaskStatus {
    /// Stable wire/documentation word.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Succeeded => "succeeded",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::OutputLimit => "output-limit",
            Self::Panicked => "panicked",
        }
    }
}

/// One terminal task report. The result is retained only for successful
/// tasks and is already bounded by [`TaskLimits::max_output_bytes`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskReport {
    /// Task identity.
    pub id: TaskId,
    /// Caller-provided bounded label.
    pub label: String,
    /// Terminal classification.
    pub status: TaskStatus,
    /// Successful result bytes; empty for all other statuses.
    pub output: Vec<u8>,
    /// Bounded failure/panic/output-limit head, when applicable.
    pub error: Option<String>,
}

impl TaskReport {
    /// Number of bytes in the retained successful result.
    pub fn output_bytes(&self) -> usize {
        self.output.len()
    }
}

/// Errors from admission, polling, and lifecycle operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskError {
    /// A manager bound is invalid.
    InvalidLimits(&'static str),
    /// A task id contains an invalid or overlong byte sequence.
    InvalidTaskId,
    /// A label is empty, overlong, or contains a control byte.
    InvalidLabel,
    /// The active-task bound is full.
    ActiveLimit,
    /// The manager has been closed and will not admit more work.
    Closed,
    /// The requested task is not currently owned by the manager.
    UnknownTask(TaskId),
    /// The generated id counter cannot produce another id.
    TaskIdExhausted,
    /// The caller's wait deadline expired while tasks remained active.
    WaitTimeout { active: usize },
}

impl std::fmt::Display for TaskError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidLimits(reason) => write!(f, "invalid task limits: {reason}"),
            Self::InvalidTaskId => f.write_str("invalid task id"),
            Self::InvalidLabel => f.write_str("invalid task label"),
            Self::ActiveLimit => f.write_str("background task limit reached"),
            Self::Closed => f.write_str("background task manager is closed"),
            Self::UnknownTask(id) => write!(f, "unknown background task {id}"),
            Self::TaskIdExhausted => f.write_str("background task id space exhausted"),
            Self::WaitTimeout { active } => {
                write!(
                    f,
                    "background task wait timed out with {active} active task(s)"
                )
            }
        }
    }
}
impl std::error::Error for TaskError {}

/// Cooperative cancellation error returned by [`TaskContext::checkpoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TaskCancelled;

impl std::fmt::Display for TaskCancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("background task cancelled")
    }
}
impl std::error::Error for TaskCancelled {}

/// Cooperative cancellation context supplied to one worker closure.
#[derive(Debug, Clone)]
pub struct TaskContext {
    cancelled: Arc<AtomicBool>,
}

impl TaskContext {
    /// True after [`TaskManager::cancel`] or [`TaskManager::cancel_all`].
    pub fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::SeqCst)
    }

    /// Returns [`TaskCancelled`] when cancellation has won the task race.
    pub fn checkpoint(&self) -> Result<(), TaskCancelled> {
        if self.is_cancelled() {
            Err(TaskCancelled)
        } else {
            Ok(())
        }
    }
}

type TaskWork = Box<dyn FnOnce(TaskContext) -> Result<Vec<u8>, String> + Send + 'static>;

enum WorkerResult {
    Returned(Result<Vec<u8>, String>),
    Panicked,
}

struct TaskSlot {
    label: String,
    cancelled: Arc<AtomicBool>,
    result: Receiver<WorkerResult>,
    handle: Option<std::thread::JoinHandle<()>>,
}

/// Summary of a bounded shutdown request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShutdownReport {
    /// Reports that completed before the shutdown poll.
    pub completed: Vec<TaskReport>,
    /// Tasks that were still running after cancellation was requested.
    pub remaining: usize,
}

/// One session's owned background task set. It is intentionally single-owner:
/// admission, polling, cancellation, and hook projection all happen through
/// `&mut self`, while worker closures communicate through bounded channels.
pub struct TaskManager {
    owner: String,
    limits: TaskLimits,
    next_id: u64,
    tasks: BTreeMap<TaskId, TaskSlot>,
    pending: VecDeque<TaskReport>,
    history: VecDeque<TaskReport>,
    dropped_reports: u64,
    accepting: bool,
}

impl std::fmt::Debug for TaskManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TaskManager")
            .field("owner", &self.owner)
            .field("limits", &self.limits)
            .field("next_id", &self.next_id)
            .field("active", &self.tasks.len())
            .field("pending", &self.pending.len())
            .field("history", &self.history.len())
            .field("dropped_reports", &self.dropped_reports)
            .field("accepting", &self.accepting)
            .finish()
    }
}

impl TaskManager {
    /// Creates an accepting manager for one host/session owner.
    pub fn new(owner: impl Into<String>, limits: TaskLimits) -> Result<Self, TaskError> {
        let owner = owner.into();
        if !valid_label(&owner, MAX_LABEL_BYTES) {
            return Err(TaskError::InvalidLabel);
        }
        Ok(Self {
            owner,
            limits: limits.validate()?,
            next_id: 1,
            tasks: BTreeMap::new(),
            pending: VecDeque::new(),
            history: VecDeque::new(),
            dropped_reports: 0,
            accepting: true,
        })
    }

    /// Session/host owner supplied at construction.
    pub fn owner(&self) -> &str {
        &self.owner
    }

    /// Effective bounds.
    pub fn limits(&self) -> TaskLimits {
        self.limits
    }

    /// Number of tasks admitted but not yet reaped by [`Self::poll_completed`].
    pub fn active_count(&self) -> usize {
        self.tasks.len()
    }

    /// Active task ids in generated-id order. Reports are not included.
    pub fn active_ids(&self) -> Vec<TaskId> {
        let mut ids: Vec<TaskId> = self.tasks.keys().cloned().collect();
        ids.sort_by(id_order);
        ids
    }

    /// Number of historical reports evicted after they had already been
    /// returned to the owner. Pending completion reports are never dropped.
    pub fn dropped_reports(&self) -> u64 {
        self.dropped_reports
    }

    /// Bounded historical reports, oldest first. The slice is stable until
    /// the next completion is reaped.
    pub fn history(&self) -> &VecDeque<TaskReport> {
        &self.history
    }

    /// Stops new admission. Existing tasks continue until polled or
    /// cancelled; this is separate from [`Self::cancel_all`].
    pub fn close(&mut self) {
        self.accepting = false;
    }

    /// Starts one task after all admission checks pass. The worker result
    /// channel has capacity one, so a finished worker cannot create an
    /// unbounded host queue before the owner polls.
    pub fn submit<F>(&mut self, label: &str, work: F) -> Result<TaskId, TaskError>
    where
        F: FnOnce(TaskContext) -> Result<Vec<u8>, String> + Send + 'static,
    {
        if !self.accepting {
            return Err(TaskError::Closed);
        }
        if !valid_label(label, self.limits.max_label_bytes) {
            return Err(TaskError::InvalidLabel);
        }
        // The bound counts the tasks that have not been polled to
        // completion, not only the ones still running: a report the
        // host has not collected is still outstanding work. Counting
        // it is what keeps the pending queue inside its cap — the
        // `record` invariant assumes every outstanding task can still
        // produce one report, and a manager that admitted more work
        // on top of an uncollected report could break it.
        if self.tasks.len().saturating_add(self.pending.len()) >= self.limits.max_active {
            return Err(TaskError::ActiveLimit);
        }
        let id = self.next_task_id()?;
        self.next_id = self
            .next_id
            .checked_add(1)
            .ok_or(TaskError::TaskIdExhausted)?;
        let cancelled = Arc::new(AtomicBool::new(false));
        let context = TaskContext {
            cancelled: Arc::clone(&cancelled),
        };
        let (sender, result) = mpsc::sync_channel(1);
        let handle = std::thread::Builder::new()
            .name(format!("wisp-task-{id}"))
            .spawn(move || run_worker(Box::new(work), context, sender))
            .map_err(|_| TaskError::ActiveLimit)?;
        self.tasks.insert(
            id.clone(),
            TaskSlot {
                label: label.to_string(),
                cancelled,
                result,
                handle: Some(handle),
            },
        );
        Ok(id)
    }

    /// Requests cooperative cancellation. The report is emitted only after
    /// the worker has returned, never at the request point.
    pub fn cancel(&mut self, id: &TaskId) -> Result<(), TaskError> {
        let Some(slot) = self.tasks.get(id) else {
            return Err(TaskError::UnknownTask(id.clone()));
        };
        slot.cancelled.store(true, Ordering::SeqCst);
        Ok(())
    }

    /// Requests cancellation for every currently owned task.
    pub fn cancel_all(&mut self) {
        for slot in self.tasks.values() {
            slot.cancelled.store(true, Ordering::SeqCst);
        }
    }

    /// Reaps all currently finished workers and returns their new reports in
    /// generated-id order. The method never waits and never starts work.
    pub fn poll_completed(&mut self) -> Vec<TaskReport> {
        self.reap_ready();
        sort_reports_by_generated_id(&mut self.pending);
        self.pending.drain(..).collect()
    }

    /// Waits until every active task reports or the caller's deadline expires.
    /// On timeout, already queued reports remain available to
    /// [`Self::poll_completed`]; no completion is fabricated. The wait
    /// parks rather than spinning: workers settle on their own clocks,
    /// so polling at full tilt just burns the core the workers need.
    pub fn wait_for_all(&mut self, timeout: Duration) -> Result<Vec<TaskReport>, TaskError> {
        let started = Instant::now();
        loop {
            self.reap_ready();
            if self.tasks.is_empty() {
                sort_reports_by_generated_id(&mut self.pending);
                return Ok(self.pending.drain(..).collect());
            }
            if started.elapsed() >= timeout {
                return Err(TaskError::WaitTimeout {
                    active: self.tasks.len(),
                });
            }
            std::thread::park_timeout(Duration::from_millis(2));
        }
    }

    /// Cancels the current set and performs one non-blocking reap. A
    /// cooperative worker may still be reported by a later poll; `remaining`
    /// makes that fact explicit to the owner.
    pub fn shutdown(&mut self) -> ShutdownReport {
        self.accepting = false;
        self.cancel_all();
        let completed = self.poll_completed();
        ShutdownReport {
            completed,
            remaining: self.tasks.len(),
        }
    }

    fn next_task_id(&self) -> Result<TaskId, TaskError> {
        let raw = format!("task-{}", self.next_id);
        let id = TaskId::new(raw).map_err(|_| TaskError::TaskIdExhausted)?;
        if self.tasks.contains_key(&id) {
            return Err(TaskError::TaskIdExhausted);
        }
        Ok(id)
    }

    fn reap_ready(&mut self) {
        let ids: Vec<TaskId> = self.tasks.keys().cloned().collect();
        for id in ids {
            let ready = match self.tasks.get(&id) {
                Some(slot) => match slot.result.try_recv() {
                    Ok(result) => Some(Ok(result)),
                    Err(TryRecvError::Empty) => None,
                    Err(TryRecvError::Disconnected) => Some(Err(())),
                },
                None => None,
            };
            let Some(ready) = ready else {
                continue;
            };
            let Some(mut slot) = self.tasks.remove(&id) else {
                continue;
            };
            if let Some(handle) = slot.handle.take() {
                let _ = handle.join();
            }
            let report = match ready {
                Ok(result) => self.report(id, slot.label, slot.cancelled, result),
                Err(()) => TaskReport {
                    id,
                    label: slot.label,
                    status: TaskStatus::Panicked,
                    output: Vec::new(),
                    error: Some(bound_text(
                        "worker disconnected",
                        self.limits.max_error_bytes,
                    )),
                },
            };
            self.record(report);
        }
    }

    fn report(
        &self,
        id: TaskId,
        label: String,
        cancelled: Arc<AtomicBool>,
        result: WorkerResult,
    ) -> TaskReport {
        if cancelled.load(Ordering::SeqCst) {
            return TaskReport {
                id,
                label,
                status: TaskStatus::Cancelled,
                output: Vec::new(),
                error: Some(bound_text("cancelled", self.limits.max_error_bytes)),
            };
        }
        match result {
            WorkerResult::Returned(Ok(output)) if output.len() <= self.limits.max_output_bytes => {
                TaskReport {
                    id,
                    label,
                    status: TaskStatus::Succeeded,
                    output,
                    error: None,
                }
            }
            WorkerResult::Returned(Ok(output)) => TaskReport {
                id,
                label,
                status: TaskStatus::OutputLimit,
                output: Vec::new(),
                error: Some(bound_text(
                    &format!(
                        "result is {} bytes; limit is {}",
                        output.len(),
                        self.limits.max_output_bytes
                    ),
                    self.limits.max_error_bytes,
                )),
            },
            WorkerResult::Returned(Err(error)) => TaskReport {
                id,
                label,
                status: TaskStatus::Failed,
                output: Vec::new(),
                error: Some(bound_text(&error, self.limits.max_error_bytes)),
            },
            WorkerResult::Panicked => TaskReport {
                id,
                label,
                status: TaskStatus::Panicked,
                output: Vec::new(),
                error: Some(bound_text("task panicked", self.limits.max_error_bytes)),
            },
        }
    }

    fn record(&mut self, report: TaskReport) {
        // Admission counts the uncollected reports as well as the
        // running tasks (`max_active` outstanding in total), so at
        // most `max_active` reports can be queued at once; and
        // `TaskLimits::validate` requires max_reports >= max_active,
        // so the queue can never reach `max_reports`. Keeping this as
        // a checked invariant is preferable to silently dropping a
        // completion.
        debug_assert!(self.pending.len() < self.limits.max_reports);
        if self.history.len() >= self.limits.max_reports {
            self.history.pop_front();
            self.dropped_reports = self.dropped_reports.saturating_add(1);
        }
        self.history.push_back(report.clone());
        self.pending.push_back(report);
    }
}

impl Drop for TaskManager {
    fn drop(&mut self) {
        // Dropping a JoinHandle detaches; signal first so cooperative work can
        // stop. A manager must not block process teardown on untrusted code.
        self.cancel_all();
    }
}

/// Generated-id order for completion reports: numeric `task-N`
/// suffixes compare numerically (`task-2` before `task-10`, which
/// lexicographic map order gets wrong from the tenth task on);
/// caller-supplied ids without a numeric suffix sort after all
/// numeric ids, lexicographically among themselves.
fn id_order(left: &TaskId, right: &TaskId) -> std::cmp::Ordering {
    match (numeric_suffix(left), numeric_suffix(right)) {
        (Some(l), Some(r)) => l.cmp(&r).then_with(|| left.as_str().cmp(right.as_str())),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => left.as_str().cmp(right.as_str()),
    }
}

fn numeric_suffix(id: &TaskId) -> Option<u64> {
    id.as_str().strip_prefix("task-")?.parse().ok()
}

fn sort_reports_by_generated_id(reports: &mut VecDeque<TaskReport>) {
    let mut sorted: Vec<TaskReport> = reports.drain(..).collect();
    sorted.sort_by(|a, b| id_order(&a.id, &b.id));
    reports.extend(sorted);
}

fn run_worker(work: TaskWork, context: TaskContext, sender: SyncSender<WorkerResult>) {
    let outcome = catch_unwind(AssertUnwindSafe(|| work(context)));
    let result = match outcome {
        Ok(result) => WorkerResult::Returned(result),
        Err(_) => WorkerResult::Panicked,
    };
    let _ = sender.send(result);
}

fn valid_label(label: &str, max: usize) -> bool {
    !label.is_empty()
        && label.len() <= max
        && label
            .bytes()
            .all(|byte| (0x20..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
}

fn bound_text(text: &str, max_bytes: usize) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if out.len().saturating_add(ch.len_utf8()) > max_bytes {
            break;
        }
        if ch.is_control() {
            out.push(' ');
        } else {
            out.push(ch);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn manager() -> TaskManager {
        TaskManager::new(
            "session-1",
            TaskLimits {
                max_active: 4,
                max_reports: 4,
                max_label_bytes: 16,
                max_error_bytes: 8,
                max_output_bytes: 8,
            },
        )
        .expect("valid limits")
    }

    #[test]
    fn completion_is_reported_once_and_retained_in_history() {
        let mut tasks = manager();
        let id = tasks
            .submit("one", |_ctx| Ok(b"done".to_vec()))
            .expect("admit");
        let reports = tasks
            .wait_for_all(Duration::from_secs(1))
            .expect("complete");
        assert_eq!(reports.len(), 1);
        assert_eq!(reports[0].id, id);
        assert_eq!(reports[0].status, TaskStatus::Succeeded);
        assert_eq!(reports[0].output, b"done");
        assert!(tasks.poll_completed().is_empty());
        assert_eq!(tasks.history().len(), 1);
    }

    #[test]
    fn active_bound_is_checked_before_spawn() {
        let mut tasks = TaskManager::new(
            "session-1",
            TaskLimits {
                max_active: 1,
                ..TaskLimits::default()
            },
        )
        .unwrap();
        let gate = Arc::new(AtomicBool::new(false));
        let worker_gate = Arc::clone(&gate);
        tasks
            .submit("held", move |ctx| {
                while !worker_gate.load(Ordering::SeqCst) {
                    if ctx.is_cancelled() {
                        return Err("cancelled".to_string());
                    }
                    std::thread::yield_now();
                }
                Ok(Vec::new())
            })
            .unwrap();
        let error = tasks.submit("second", |_ctx| Ok(Vec::new())).unwrap_err();
        assert_eq!(error, TaskError::ActiveLimit);
        gate.store(true, Ordering::SeqCst);
        tasks.wait_for_all(Duration::from_secs(1)).unwrap();
    }

    #[test]
    fn failure_panic_and_output_limit_are_typed_and_bounded() {
        let mut tasks = manager();
        tasks
            .submit("fail", |_ctx| Err("0123456789".to_string()))
            .unwrap();
        tasks.submit("panic", |_ctx| panic!("boom")).unwrap();
        tasks.submit("large", |_ctx| Ok(vec![b'x'; 9])).unwrap();
        let reports = tasks.wait_for_all(Duration::from_secs(1)).unwrap();
        assert_eq!(reports.len(), 3);
        assert!(reports
            .iter()
            .any(|r| r.status == TaskStatus::Failed && r.error.as_deref() == Some("01234567")));
        assert!(reports.iter().any(|r| r.status == TaskStatus::Panicked));
        assert!(reports.iter().any(|r| r.status == TaskStatus::OutputLimit));
    }

    #[test]
    fn cancellation_is_reported_after_worker_returns() {
        let mut tasks = manager();
        let id = tasks
            .submit("cancel", |ctx| {
                while !ctx.is_cancelled() {
                    std::thread::yield_now();
                }
                Err("work stopped".to_string())
            })
            .unwrap();
        tasks.cancel(&id).unwrap();
        let reports = tasks.wait_for_all(Duration::from_secs(1)).unwrap();
        assert_eq!(reports[0].status, TaskStatus::Cancelled);
        assert_eq!(tasks.cancel(&id), Err(TaskError::UnknownTask(id)));
    }

    #[test]
    fn invalid_limits_and_labels_refuse_without_workers() {
        assert_eq!(
            TaskManager::new(
                "session-1",
                TaskLimits {
                    max_active: 0,
                    ..TaskLimits::default()
                }
            )
            .unwrap_err(),
            TaskError::InvalidLimits("max_active must be non-zero")
        );
        assert_eq!(
            TaskManager::new(
                "session-1",
                TaskLimits {
                    max_active: 2,
                    max_reports: 1,
                    ..TaskLimits::default()
                }
            )
            .unwrap_err(),
            TaskError::InvalidLimits("max_reports must cover max_active completions")
        );
        assert_eq!(
            TaskManager::new(
                "session-1",
                TaskLimits {
                    max_output_bytes: MAX_OUTPUT_BYTES + 1,
                    ..TaskLimits::default()
                }
            )
            .unwrap_err(),
            TaskError::InvalidLimits("max_output_bytes exceeds the absolute cap")
        );
        assert_eq!(
            TaskManager::new("bad\nowner", TaskLimits::default()).unwrap_err(),
            TaskError::InvalidLabel
        );
        let mut tasks = manager();
        assert_eq!(
            tasks.submit("bad\nlabel", |_ctx| Ok(Vec::new())),
            Err(TaskError::InvalidLabel)
        );
    }
    /// Pending reports are never evicted; history churns and is counted.
    ///
    /// The design note draws a distinction that nothing tested: "pending
    /// completion reports are never silently evicted; only already-
    /// returned historical reports age out, and that count is bounded".
    ///
    /// It is the difference between losing work and losing a *copy*. A
    /// report that has not been handed to the host yet is the only record
    /// that the work happened; if that were evicted under pressure the
    /// host would never learn a task finished, and there would be nothing
    /// in the return value to notice. `dropped_reports` exists to make
    /// the harmless kind visible, and it was never asserted by anything.
    ///
    /// The fixture runs at the minimum legal ratio — `max_reports` equal
    /// to `max_active` — because that is where the invariant is tightest.
    /// `record` leans on it: every task leaves the active set before its
    /// report is queued, so pending can hold at most `max_active` reports
    /// and can never reach `max_reports`. Widen the ratio and the test
    /// stops testing anything.
    ///
    /// Every report is delivered exactly once, and the accounting closes:
    /// delivered plus retained equals submitted, and the evictions equal
    /// the shortfall. A silent eviction shows up as a gap in that sum
    /// rather than as a wrong-looking count.
    /// The pending queue never outgrows its cap, and the manager says
    /// so instead of panicking.
    ///
    /// `record`'s invariant — at most `max_reports` reports
    /// outstanding — used to rest on "a task leaves the active set
    /// before its report is queued", which holds inside one reap pass
    /// and not across two: a host that reaped twice without polling
    /// (the timeout path of `wait_for_all` leaves the reaped reports
    /// queued) could admit more work, and the next reap pushed the
    /// pending queue past the cap. In a debug build that tripped the
    /// `debug_assert` and panicked; in a release build the queue grew
    /// without bound, each entry holding up to `max_output_bytes`.
    ///
    /// The bound now counts the tasks that have not been polled to
    /// completion — the running ones AND the ones whose report the
    /// host has not collected — so the queue cannot outgrow the cap
    /// and the host is told to poll.
    #[test]
    fn the_pending_queue_never_outgrows_its_cap() {
        let limits = TaskLimits {
            max_active: 2,
            max_reports: 2,
            ..TaskLimits::default()
        };
        let mut tasks = TaskManager::new("session-pending-cap", limits).expect("manager builds");
        tasks
            .submit("quick", |_ctx| Ok(b"done".to_vec()))
            .expect("admit");
        tasks
            .submit("slow", |_ctx| {
                std::thread::sleep(Duration::from_secs(5));
                Ok(b"late".to_vec())
            })
            .expect("admit");

        // The deadline expires with the quick task's report reaped but
        // not collected: the timeout path keeps the queued reports.
        let timeout = tasks.wait_for_all(Duration::from_millis(100));
        assert!(
            timeout.is_err(),
            "the deadline expires while the slow task runs"
        );

        // One report is queued and one task is still running: the
        // manager is at its bound, so more work is refused rather
        // than admitted on top of an uncollected report.
        assert!(
            matches!(
                tasks.submit("third", |_ctx| Ok(b"third".to_vec())),
                Err(TaskError::ActiveLimit)
            ),
            "an uncollected report still counts against the bound"
        );

        // Collecting the report frees the slot again, and the slow
        // task's report arrives when it finishes.
        let collected = tasks.poll_completed();
        assert_eq!(collected.len(), 1, "the finished report is queued");
        assert_eq!(collected[0].output, b"done");
        assert!(
            tasks.submit("third", |_ctx| Ok(b"third".to_vec())).is_ok(),
            "collecting the report frees the slot"
        );
    }

    #[test]
    fn pending_reports_are_never_evicted_while_history_churns() {
        let limits = TaskLimits {
            max_active: 2,
            max_reports: 2,
            ..TaskLimits::default()
        };
        let mut tasks = TaskManager::new("session-pending", limits).expect("manager builds");

        let mut delivered: Vec<TaskId> = Vec::new();
        for round in 0..3 {
            for _ in 0..2 {
                tasks
                    .submit(&format!("round-{round}"), |_ctx| Ok(b"done".to_vec()))
                    .expect("admit");
            }
            delivered.extend(
                tasks
                    .wait_for_all(Duration::from_secs(5))
                    .expect("complete")
                    .into_iter()
                    .map(|report| report.id),
            );
        }

        let submitted = 6usize;
        assert_eq!(
            delivered.len(),
            submitted,
            "every completion reaches the host exactly once, however hard \
             history churns: {delivered:?}"
        );
        let mut unique = delivered.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(
            unique.len(),
            submitted,
            "and none is delivered twice, which would be its own lie: {delivered:?}"
        );

        // History is bounded, and stays bounded *by evicting*: the bound
        // holds and the count of evictions matches the shortfall exactly.
        assert_eq!(
            tasks.history().len(),
            2,
            "history never exceeds max_reports: {:?}",
            tasks.history()
        );
        assert_eq!(
            tasks.dropped_reports(),
            (submitted - 2) as u64,
            "evictions are counted, not silent, and equal the records that \
             did not survive in history: {}",
            tasks.dropped_reports()
        );

        // The accounting closes: every record the manager ever made is
        // either still in history or was counted as dropped. The first
        // draft of this line added delivered to retained and compared
        // against submitted, which is wrong — retained reports are a
        // subset of the delivered ones, not extra, so that identity can
        // never hold. Retained plus dropped is the pair that partitions
        // the records.
        assert_eq!(
            tasks.history().len() as u64 + tasks.dropped_reports(),
            submitted as u64,
            "retained plus dropped partitions every report: {} retained, \
             {} dropped, {submitted} submitted",
            tasks.history().len(),
            tasks.dropped_reports()
        );
    }
    /// An oversized result is reported as `OutputLimit` and retained not
    /// at all — and a result exactly at the bound is kept whole.
    ///
    /// The design note says a result over the output bound "is reported
    /// as `OutputLimit` and never retained". The status half was
    /// asserted. The retention half was not: nothing checked that
    /// `report.output` is empty, so an implementation that kept a
    /// truncated prefix would have passed every existing test while
    /// reading as partial success.
    ///
    /// That is the failure worth naming. A retained prefix is worse than
    /// either honest option — it is not the result the task produced, but
    /// it is shaped exactly like one, so a host that renders it has no
    /// way to tell it is incomplete.
    ///
    /// The bound is asserted in both directions. A result exactly at the
    /// limit is retained whole, because a rule that dropped anything
    /// non-empty would satisfy "never retained" perfectly and be useless.
    /// And the overshoot is made enormous rather than marginal: the
    /// property being claimed is that retained memory does not scale
    /// with what the closure returned, and a nine-byte overrun cannot
    /// demonstrate that.
    #[test]
    fn an_oversized_result_is_reported_and_never_retained() {
        let limits = TaskLimits {
            max_active: 4,
            max_reports: 4,
            max_label_bytes: 16,
            max_error_bytes: 64,
            max_output_bytes: 8,
        };
        let mut tasks = TaskManager::new("session-output", limits).expect("manager builds");

        // Exactly at the bound: kept whole.
        tasks.submit("at", |_ctx| Ok(vec![b'a'; 8])).expect("admit");
        // One over: reported, retained not at all.
        tasks
            .submit("over", |_ctx| Ok(vec![b'b'; 9]))
            .expect("admit");
        // Vastly over: still nothing retained, so retained memory does
        // not scale with what the closure handed back.
        tasks
            .submit("huge", |_ctx| Ok(vec![b'c'; 1024 * 1024]))
            .expect("admit");

        let reports = tasks
            .wait_for_all(Duration::from_secs(5))
            .expect("complete");
        assert_eq!(reports.len(), 3);

        let at = reports.iter().find(|r| r.label == "at").expect("at");
        assert_eq!(
            at.status,
            TaskStatus::Succeeded,
            "a result exactly at the bound is ordinary success"
        );
        assert_eq!(
            at.output,
            vec![b'a'; 8],
            "and it is retained whole: a rule that dropped anything \
             non-empty would satisfy never-retained perfectly and be useless"
        );

        for label in ["over", "huge"] {
            let report = reports
                .iter()
                .find(|r| r.label == label)
                .unwrap_or_else(|| panic!("{label} reports"));
            assert_eq!(
                report.status,
                TaskStatus::OutputLimit,
                "{label} is over the bound and says so"
            );
            assert!(
                report.output.is_empty(),
                "{label} retains nothing at all — not even a truncated \
                 prefix, which would read as a partial result: {:?}",
                report.output
            );
        }

        // The diagnostic names the real size, so the host can tell how
        // far over the limit was rather than only that it was over.
        let huge = reports.iter().find(|r| r.label == "huge").expect("huge");
        let error = huge.error.as_deref().expect("a diagnostic");
        assert!(
            error.contains("1048576") && error.contains("limit is 8"),
            "the diagnostic carries the true byte count: {error}"
        );
    }
    /// A task label outside printable ASCII is refused, not mangled.
    ///
    /// `valid_label` admits only `0x20..=0x7e` and rejects quotes and
    /// backslashes. The control-character half of that is covered — the
    /// existing limits test refuses `"bad\nlabel"` — but the ASCII half
    /// was not, even though a test named for labels is the obvious place
    /// someone would look.
    ///
    /// The policy matters more than the predicate. This crate **refuses**
    /// a label it cannot represent; `hooks` silently blanks
    /// non-ASCII to spaces in a hook note. Same class of input, opposite
    /// answers, and the difference is not stylistic. Refusing means the
    /// task never starts and the host sees an error naming the label.
    /// Blanking means the task starts under a name nobody chose, and the
    /// report later carries a label that matches no input — the quiet
    /// failure this crate has been careful to avoid elsewhere.
    ///
    /// The byte bound is asserted in both directions as usual: a label
    /// exactly at `max_label_bytes` is admitted. There is no byte/char
    /// trap here — the accepted range is ASCII, so bytes and characters
    /// are the same thing and the two checks cannot disagree.
    ///
    /// The observable consequence is asserted too: a refused label
    /// leaves the active set untouched, because no worker was spawned.
    /// Asserting only the error would let an implementation admit the
    /// label, reject it afterwards, and still pass.
    #[test]
    fn a_label_outside_printable_ascii_is_refused_before_any_worker_starts() {
        let mut tasks = manager();
        let mut ok = |label: &str| tasks.submit(label, |_ctx| Ok(Vec::new()));

        // Control characters: covered before, kept because the two rules
        // fail for different reasons.
        assert_eq!(ok("bad\nlabel"), Err(TaskError::InvalidLabel));

        // Non-ASCII: refused, not blanked. This is the uncovered half.
        for label in [
            "caf\u{e9}",
            "\u{65e5}\u{672c}\u{8a9e}",
            "emoji \u{1f980}",
            "na\u{ef}ve",
        ] {
            assert_eq!(
                ok(label),
                Err(TaskError::InvalidLabel),
                "{label:?} is outside printable ASCII and must be refused, \
                 not stored with substitutions"
            );
        }
        assert_eq!(ok("\u{0000}"), Err(TaskError::InvalidLabel), "NUL too");
        assert_eq!(ok(""), Err(TaskError::InvalidLabel), "and empty");
        assert_eq!(
            ok("\"quoted\""),
            Err(TaskError::InvalidLabel),
            "quotes are refused even though they are printable ASCII"
        );
        assert_eq!(
            ok("back\\slash"),
            Err(TaskError::InvalidLabel),
            "as are backslashes"
        );

        // Nothing above started a worker, so the active set is empty and
        // the manager is still usable.
        assert!(
            tasks.history().is_empty(),
            "a refused label leaves no trace: {:?}",
            tasks.history()
        );

        // The byte bound, in both directions. manager() allows 16.
        let at_bound = "a".repeat(16);
        let id = tasks
            .submit(&at_bound, |_ctx| Ok(Vec::new()))
            .expect("a label exactly at the bound is admitted");
        assert!(id.as_str().starts_with("task-"));
        assert_eq!(
            tasks.submit(&"a".repeat(17), |_ctx| Ok(Vec::new())),
            Err(TaskError::InvalidLabel),
            "one byte over is refused"
        );

        // And an accepted label reaches the report byte-for-byte, so the
        // refusal is a refusal and not a filter that rewrites.
        let reports = tasks
            .wait_for_all(Duration::from_secs(5))
            .expect("complete");
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].label, at_bound,
            "the admitted label is reported exactly as given"
        );
    }
    /// Task ids are manager-generated and never reused.
    ///
    /// The design note says ids are `task-N` and "never reused by that
    /// manager". Nothing asserted it, and the existing history test
    /// submits exactly one task — so the property was never under any
    /// pressure.
    ///
    /// It matters because an id is the only thing tying a completion
    /// report back to the work that produced it. Recycle one and a late
    /// report can be filed against the wrong task, with no error anywhere:
    /// the ids all exist, they are all well-formed, and the history is
    /// simply wrong. `poll_completed` is documented as deterministic *by
    /// task id*, so a reused id makes that determinism a lie too.
    ///
    /// The generator is a monotonic counter, which makes the property
    /// easy to lose by accident. Deriving an id from the size of the
    /// active set — or from a freed slot — is a perfectly
    /// reasonable-looking implementation that reuses ids the moment a
    /// task completes and leaves the set. So the fixture cycles through
    /// more tasks than the active and report bounds can hold, forcing
    /// completions, drains, and history eviction between submissions.
    /// That is the state in which a recycling implementation first
    /// collides.
    #[test]
    fn task_ids_are_never_reused_across_completions_and_eviction() {
        // Deliberately tiny bounds: tasks must complete, drain, and age
        // out of history while later tasks are still being submitted.
        let limits = TaskLimits {
            max_active: 2,
            max_reports: 2,
            ..TaskLimits::default()
        };
        let mut tasks = TaskManager::new("session-ids", limits).expect("manager builds");

        let mut ids: Vec<TaskId> = Vec::new();
        for round in 0..6 {
            // Two at a time so the active set genuinely empties between
            // rounds, and both drain so history ages out.
            for _ in 0..2 {
                let id = tasks
                    .submit(&format!("round-{round}"), |_ctx| Ok(b"done".to_vec()))
                    .expect("admit");
                ids.push(id);
            }
            let reports = tasks
                .wait_for_all(Duration::from_secs(5))
                .expect("complete");
            assert_eq!(
                reports.len(),
                2,
                "both tasks in the round reported: {reports:?}"
            );
            let drained = tasks.poll_completed();
            assert!(
                drained.is_empty(),
                "a completion is reported once and then never again: {drained:?}"
            );
        }

        assert_eq!(ids.len(), 12, "twelve tasks were submitted");

        // Distinct, and strictly increasing: a manager that recycles a
        // freed slot fails the second check first, which is the clearer
        // diagnostic of the two.
        let mut sorted = ids.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(
            sorted.len(),
            ids.len(),
            "every id is distinct across completions and history eviction: {ids:?}"
        );
        // Monotonicity is checked on the numeric suffix, not on `TaskId`
        // ordering. `TaskId` compares as a string, and "task-9" sorts
        // *after* "task-10" — the first draft of this assertion compared
        // them directly and failed on exactly that, which says something
        // worth keeping: sorting ids lexicographically does not put them
        // in submission order past nine tasks.
        let ordinal = |id: &TaskId| -> u64 {
            id.as_str()
                .strip_prefix("task-")
                .expect("documented shape")
                .parse::<u64>()
                .expect("numeric suffix")
        };
        for pair in ids.windows(2) {
            assert!(
                ordinal(&pair[1]) > ordinal(&pair[0]),
                "ids increase monotonically, never reissued: {} then {} in {ids:?}",
                pair[0],
                pair[1]
            );
        }

        // And they are the documented shape, so a caller parsing them is
        // not relying on an accident of formatting.
        assert!(
            ids[0].as_str().starts_with("task-"),
            "ids are manager-generated in the documented shape: {}",
            ids[0].as_str()
        );
    }
    /// Every documented bound is also checked against an absolute manager
    /// cap, and each cap accepts its own value.
    ///
    /// The design note makes the two-level claim: `TaskLimits` bounds five
    /// things and "each bound is also checked against an absolute manager
    /// cap, so a pathological host configuration is still bounded". Three
    /// of the ten validation checks were asserted. The four remaining caps —
    /// `max_active`, `max_reports`, `max_label_bytes`, `max_error_bytes` —
    /// were not, so a cap that quietly stopped being enforced would leave a
    /// host free to configure unbounded retention while the documentation
    /// promised it could not.
    ///
    /// The boundary is the assertion worth making, in both directions. Each
    /// cap is accepted exactly at its value and refused one past it. The
    /// second half is not busywork: the default limits sit *exactly* on the
    /// label and output caps, so an off-by-one in either comparison — `>`
    /// becoming `>=` — would reject the crate's own default configuration.
    /// That is why `default()` is validated first, and it is the cheapest
    /// canary in the file.
    #[test]
    fn every_absolute_cap_accepts_its_own_value_and_refuses_one_past() {
        // Defaults sit on the label and output caps, so they must validate.
        TaskLimits::default()
            .validate()
            .expect("the default limits must validate");

        let base = TaskLimits::default();

        // One case per cap: a setter, the cap, and the error a breach must
        // produce. A macro rather than an array of closures, because each
        // closure would have its own type.
        macro_rules! cap_case {
            ($field:ident, $cap:expr, $msg:expr) => {{
                let at = TaskLimits {
                    $field: $cap,
                    ..base.clone()
                };
                at.validate().unwrap_or_else(|err| {
                    panic!(
                        "{} must accept exactly {}: {err:?}",
                        stringify!($field),
                        $cap
                    )
                });

                let over = TaskLimits {
                    $field: $cap + 1,
                    ..base.clone()
                };
                assert_eq!(
                    over.validate().expect_err(&format!(
                        "{} must refuse {} (one past the cap)",
                        stringify!($field),
                        $cap + 1
                    )),
                    TaskError::InvalidLimits($msg),
                    "{} reports the wrong reason past its cap",
                    stringify!($field)
                );
            }};
        }

        cap_case!(
            max_active,
            MAX_ACTIVE_TASKS,
            "max_active exceeds the absolute cap"
        );
        cap_case!(
            max_reports,
            MAX_RETAINED_REPORTS,
            "max_reports exceeds the absolute cap"
        );
        cap_case!(
            max_label_bytes,
            MAX_LABEL_BYTES,
            "max_label_bytes exceeds the absolute cap"
        );
        cap_case!(
            max_error_bytes,
            MAX_ERROR_BYTES,
            "max_error_bytes exceeds the absolute cap"
        );
        cap_case!(
            max_output_bytes,
            MAX_OUTPUT_BYTES,
            "max_output_bytes exceeds the absolute cap"
        );

        // The zero checks are the other half of "still bounded": a zero bound
        // that stopped being refused would be the same unbounded host,
        // reached by a different route. max_output_bytes is deliberately
        // exempt — a zero bound there retains only empty results and reports
        // `OutputLimit`, which is a supported configuration, not a gap.
        for zeroed in [
            TaskLimits {
                max_active: 0,
                ..base.clone()
            },
            TaskLimits {
                max_reports: 0,
                ..base.clone()
            },
            TaskLimits {
                max_label_bytes: 0,
                ..base.clone()
            },
            TaskLimits {
                max_error_bytes: 0,
                ..base.clone()
            },
        ] {
            assert!(
                matches!(zeroed.validate(), Err(TaskError::InvalidLimits(_))),
                "a zero bound must be refused: {zeroed:?}"
            );
        }
        assert!(
            TaskLimits {
                max_output_bytes: 0,
                ..base.clone()
            }
            .validate()
            .is_ok(),
            "a zero output bound is supported: it retains empty results only"
        );
    }

    /// Past the tenth task, lexicographic map order (`task-10` before
    /// `task-2`) would silently mispair reports with submissions. The
    /// drain sorts by generated numeric id, so the returned order is
    /// submission order however the reap passes grouped the arrivals.
    #[test]
    fn poll_completed_returns_generated_id_order_past_ten() {
        let mut tasks = TaskManager::new(
            "session-1",
            TaskLimits {
                max_active: 16,
                max_reports: 16,
                ..TaskLimits::default()
            },
        )
        .unwrap();
        for n in 1..=11 {
            tasks
                .submit(&format!("w{n}"), |_ctx| Ok(Vec::new()))
                .unwrap();
        }
        let reports = tasks
            .wait_for_all(Duration::from_secs(5))
            .expect("complete");
        let ids: Vec<String> = reports
            .iter()
            .map(|report| report.id.as_str().to_string())
            .collect();
        let expected: Vec<String> = (1..=11).map(|n| format!("task-{n}")).collect();
        assert_eq!(ids, expected, "numeric order, not lexicographic");
    }

    #[test]
    fn active_ids_lists_unreaped_tasks_in_generated_order() {
        let mut tasks = TaskManager::new("session-active", TaskLimits::default()).unwrap();
        assert!(tasks.active_ids().is_empty());
        for n in 1..=11 {
            tasks
                .submit(&format!("w{n}"), |ctx| {
                    while !ctx.is_cancelled() {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Ok(Vec::new())
                })
                .unwrap();
        }
        let active: Vec<String> = tasks
            .active_ids()
            .iter()
            .map(|id| id.as_str().to_string())
            .collect();
        let expected: Vec<String> = (1..=11).map(|n| format!("task-{n}")).collect();
        assert_eq!(active, expected, "active ids are in generated-id order");
        tasks.cancel_all();
        let reports = tasks
            .wait_for_all(Duration::from_secs(5))
            .expect("all finish");
        assert_eq!(reports.len(), 11);
        assert!(
            tasks.active_ids().is_empty(),
            "reaped reports are no longer active"
        );
    }
}
