//! Bounded subagent fan-out over supervised worker processes (v0).
//!
//! One [`Fanout`] owns a parent's fan-out: it journals one
//! [`subagents::HandoffRequest`] per worker *before* any worker runs,
//! starts each worker as a supervised subprocess through
//! [`supervise::Supervisor`], runs the admitted calls on bounded
//! threads, and settles exactly one terminal record per worker -- including
//! a worker that died, was killed, or never started.
//!
//! What this crate is:
//!
//! * a *parent-side* contract. Workers inherit the host's user authority;
//!   nothing here is a sandbox (see `docs/design/orchestration-v0.md` and
//!   `docs/design/subprocess-supervision-v0.md`);
//! * a *supervision* client. Every worker process is a child of
//!   [`eve_supervise`], so bounded pipes, the handshake deadline, the call
//!   deadline, the stderr tail, cooperative cancellation, and kill/reap are
//!   the existing layer's, not a second process manager;
//! * a *durable* record. Every worker's spawn fact and terminal are
//!   [`subagents::HandoffRecord`]s in the parent handoff journal, and
//!   [`read_workers`] projects that journal for a reader (the workbench).
//!
//! What it is not: a worker runtime. A worker is any program that
//! completes the [`eve_plugin_api`] handshake and answers one
//! [`RUN_METHOD`] call with a bounded reply. The repository ships
//! `wisp worker` for that role; a test can ship its own.

use corelib::ids::PluginId;
use corelib::{BranchId, SessionId};
use pluginapi::MAX_FRAME_BYTES;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use subagents::{
    ChildError, ChildEvent, ChildRuntime, ChildTicket, FailureStage, HandoffBudget,
    HandoffCoordinator, HandoffError, HandoffJournal, HandoffRecord, HandoffRequest, JournalConfig,
    MAX_HANDOFF_DEPTH,
};
use supervise::cancel::{CancelSession, WorkId, WorkOutcome};
use supervise::{SuperviseConfig, Supervisor};

/// The call every worker answers. A worker that is not asked this question
/// has nothing to do with a fan-out.
pub const RUN_METHOD: &str = "subagent/run";
/// Environment variable carrying the nesting depth of the session running
/// a fan-out, stamped into every worker a fan-out starts.
///
/// Worker-reported code: the brief could not be read.
pub const ERR_BRIEF: i32 = -32_010;
/// Worker-reported code: the worker's own turn failed or was refused.
pub const ERR_TURN: i32 = -32_011;
/// Worker-reported code: the brief was a session command, not a task.
pub const ERR_TASK_SHAPE: i32 = -32_012;
/// Worker-reported code: the worker's answer does not fit one call.
pub const ERR_OUTPUT_CAP: i32 = -32_013;
/// Hard cap on one fan-out, independent of configuration. A parent that
/// asks for more is refused whole: the cap is a property of the contract,
/// not of the operator's config file.
pub const MAX_WORKERS: usize = 8;
/// Longest name a worker may carry, excluding the digits the fan-out
/// appends to build its durable identity.
pub const MAX_WORKER_NAME_LEN: usize = 32;
/// Directory under the session root that holds the parent handoff journal.
pub const HANDOFF_DIR: &str = "handoffs";
/// Directory under the session root that holds each worker's own session
/// root. A worker owns this; the handoff journal never writes into it.
pub const WORKER_DIR: &str = "workers";
/// Summary reported for a completed worker, in bytes. The reply may be far
/// larger; the summary is the first line of it, bounded here.
pub const MAX_SUMMARY_BYTES: usize = 512;
/// Longest encoded-brief header accepted by a worker (`<context> <task>`).
const MAX_BRIEF_HEADER_BYTES: usize = 64;

/// A stop signal a parent can raise while a fan-out runs.
///
/// Raising it never orphans a worker: in-flight children get the
/// cooperative cancel signal and then a bounded kill, and every promised
/// worker still ends with exactly one terminal record.
#[derive(Debug, Clone, Default)]
pub struct StopFlag(Arc<AtomicBool>);

impl StopFlag {
    /// A new unset flag.
    pub fn new() -> Self {
        Self::default()
    }

    /// Raise the flag (idempotent).
    pub fn raise(&self) {
        self.0.store(true, Ordering::SeqCst);
    }

    /// True once raised.
    pub fn stopped(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// One bounded brief, as it crosses the call boundary.
///
/// The wire form is `context_len task_len\n<context><task>`: two decimal
/// lengths and then exactly those bytes. A length prefix is what keeps a
/// brief with spaces, newlines, or NULs in it from being re-parsed as a
/// different brief by the worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Brief {
    /// Bounded facts the parent chose to hand over.
    pub context: Vec<u8>,
    /// The task, and the only instruction in the fresh context.
    pub task: Vec<u8>,
}

impl Brief {
    /// Encodes the brief for [`RUN_METHOD`] params.
    pub fn encode(&self) -> Vec<u8> {
        let mut out = format!("{} {}\n", self.context.len(), self.task.len()).into_bytes();
        out.reserve(self.context.len() + self.task.len());
        out.extend_from_slice(&self.context);
        out.extend_from_slice(&self.task);
        out
    }

    /// Decodes a brief, refusing anything that is not exactly one header
    /// plus the two byte runs it announces.
    pub fn decode(bytes: &[u8]) -> Result<Brief, BriefError> {
        if bytes.len() > MAX_FRAME_BYTES as usize {
            return Err(BriefError::TooLarge { bytes: bytes.len() });
        }
        let split = bytes
            .iter()
            .position(|byte| *byte == b'\n')
            .ok_or(BriefError::Malformed)?;
        if split > MAX_BRIEF_HEADER_BYTES {
            return Err(BriefError::Malformed);
        }
        let header = std::str::from_utf8(&bytes[..split]).map_err(|_| BriefError::Malformed)?;
        let (context, task) = header.split_once(' ').ok_or(BriefError::Malformed)?;
        let context_len: usize = context.parse().map_err(|_| BriefError::Malformed)?;
        let task_len: usize = task.parse().map_err(|_| BriefError::Malformed)?;
        let body = &bytes[split + 1..];
        if body.len() != context_len.saturating_add(task_len) {
            return Err(BriefError::Malformed);
        }
        let (context, rest) = body.split_at(context_len);
        Ok(Brief {
            context: context.to_vec(),
            task: rest.to_vec(),
        })
    }
}

/// Whether the composed worker prompt is a *task* rather than a session
/// line. `exec_turn` (and the Enter key) fork on a leading `/` or `!`
/// and run a slash command in the worker's own session — including
/// `/fanout`, which would nest a fan-out inside a worker with no depth
/// cap. The composed prompt is the thing the worker will see, so it is
/// the thing the guard inspects: `brief.context` is public contract
/// ("optional bounded facts supplied explicitly by the parent", in
/// `wisp-subagents`) and a parent may set it, which means a context
/// line that leads with `/` or `!` would land in `exec_turn` if the
/// guard only checked `brief.task`. Leading whitespace is stripped
/// first so a context that starts with a blank or newline still
/// refuses the slash underneath.
pub fn composed_prompt_is_task(prompt: &str) -> bool {
    let head = prompt.trim_start();
    !head.starts_with('/') && !head.starts_with('!')
}

#[cfg(test)]
mod prompt_shape_tests {
    use super::Brief;

    /// The composition a worker builds: "context\n\ntask" when the
    /// parent supplied a context, otherwise the task alone. The
    /// tests below use this helper so they exercise the guard on
    /// the same string shape the worker hands to `exec_turn`.
    fn compose(brief: &Brief) -> String {
        let context = String::from_utf8_lossy(&brief.context);
        if context.is_empty() {
            String::from_utf8_lossy(&brief.task).into_owned()
        } else {
            format!("{context}\n\n{}", String::from_utf8_lossy(&brief.task))
        }
    }

    #[test]
    fn an_empty_context_with_a_normal_task_is_a_task() {
        let brief = Brief {
            context: Vec::new(),
            task: b"read the readme and summarize it".to_vec(),
        };
        assert!(super::composed_prompt_is_task(&compose(&brief)));
    }

    #[test]
    fn a_normal_context_with_a_normal_task_is_a_task() {
        let brief = Brief {
            context: b"the only facts this worker gets".to_vec(),
            task: b"summarize the readme".to_vec(),
        };
        assert!(super::composed_prompt_is_task(&compose(&brief)));
    }

    #[test]
    fn a_slash_leading_context_is_refused_even_though_the_task_is_clean() {
        // The finding's sharp case: `brief.context` starts with `/`,
        // `brief.task` is benign. The composed prompt begins with
        // the context, so the old task-only guard let it through
        // and the slash forked `exec_turn` in the worker.
        let brief = Brief {
            context: b"/fanout 2 ctx".to_vec(),
            task: b"summarize the readme".to_vec(),
        };
        assert!(!super::composed_prompt_is_task(&compose(&brief)));
    }

    #[test]
    fn a_bang_leading_context_is_refused() {
        let brief = Brief {
            context: b"!echo via worker".to_vec(),
            task: b"summarize the readme".to_vec(),
        };
        assert!(!super::composed_prompt_is_task(&compose(&brief)));
    }

    #[test]
    fn leading_whitespace_before_a_slash_is_still_refused() {
        // A parent that pads its context must not bypass the guard.
        let brief = Brief {
            context: b"   \n\t/quit".to_vec(),
            task: b"summarize".to_vec(),
        };
        assert!(!super::composed_prompt_is_task(&compose(&brief)));
    }

    #[test]
    fn a_slash_in_the_task_alone_is_refused() {
        // The pre-existing guard path, now expressed through the
        // composed prompt: an empty context plus a slash task is
        // still a slash line, and must still be refused.
        let brief = Brief {
            context: Vec::new(),
            task: b"/help".to_vec(),
        };
        assert!(!super::composed_prompt_is_task(&compose(&brief)));
    }
}

/// Why a brief could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BriefError {
    /// The header or the announced byte runs do not match the body.
    Malformed,
    /// The encoded brief is past the wire cap.
    TooLarge { bytes: usize },
}

impl std::fmt::Display for BriefError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Malformed => write!(f, "brief header does not match its bytes"),
            Self::TooLarge { bytes } => write!(f, "brief of {bytes} bytes exceeds the wire cap"),
        }
    }
}

impl std::error::Error for BriefError {}

/// One worker's request: a name the parent chose and the bounded brief it
/// will receive. The name is cosmetic; the durable identity the fan-out
/// assigns (`worker-<name>-<n>`) is what the journal and the workbench
/// show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerSpec {
    /// 1..=[`MAX_WORKER_NAME_LEN`] bytes of `[A-Za-z0-9._-]`.
    pub name: String,
    /// The task. Bounded with the context by the handoff budget.
    pub task: Vec<u8>,
    /// Optional bounded facts, handed to the worker explicitly.
    pub context: Vec<u8>,
}

/// The program a fan-out starts, once per worker. The program must be an
/// absolute path: the supervisor never searches `PATH`, and a fan-out
/// resolves a program the same way it resolves a plugin binary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerProgram {
    program: PathBuf,
    args: Vec<String>,
}

impl WorkerProgram {
    /// A worker program with optional leading arguments. The fan-out
    /// appends `--session-root <dir> --session <id>`; a program that does
    /// not understand them must say so, not ignore them.
    pub fn new(program: impl Into<PathBuf>, args: Vec<String>) -> Result<Self, FanoutError> {
        let program = program.into();
        if !program.is_absolute() {
            return Err(FanoutError::Invalid(format!(
                "worker program must be an absolute path: {}",
                program.display()
            )));
        }
        Ok(Self { program, args })
    }

    /// The absolute program path.
    pub fn program(&self) -> &Path {
        &self.program
    }
}

/// Fan-out bounds. Every one of them is checked before a child exists.
///
/// A fan-out MAY carry a **parent quota** that the workers carve
/// from: [`FanoutConfig::parent_budget`] arms it, the fan-out
/// reserves each worker's share of the parent's remaining budget
/// before the worker starts, and the settle reconciles the actual
/// spend. Without one, N workers each receive the full
/// [`HandoffBudget`] below, never `budget / N`.
///
/// This note used to say the opposite — that no aggregate budget
/// existed here at all, and that an audit scout had invented one. The
/// field and its reserve helper ship, and
/// [`docs/design/subagent-fanout-v0.md`](../docs/design/subagent-fanout-v0.md)
/// states the contract under "Stamped depth, carved budgets, no
/// streaming": *"A child's spend is carved from a parent quota when
/// the fan-out configures one"*. The claim was wrong, and a reader
/// who trusted it would skip the shipped path.
#[derive(Debug, Clone)]
pub struct FanoutConfig {
    /// How many worker calls may be in flight at once. Always clamped to
    /// the worker count and to [`MAX_WORKERS`].
    pub concurrency: usize,
    /// Deadline for one worker's call. Past it the supervisor kills and
    /// reaps the child, and the worker settles failed.
    pub call_deadline: Duration,
    /// Per-worker handoff bounds (input, output, turns, tools, events).
    /// Applied to every worker at full strength.
    pub budget: HandoffBudget,
    /// Optional parent aggregate the per-worker budgets carve from,
    /// in the same handoff units. `None` is the uncarved fan-out: a
    /// fan-out of eight workers is bounded eight times over by
    /// [`Self::budget`] rather than once over by an aggregate. `Some`
    /// reserves every worker's full budget up front — a batch whose
    /// total does not fit is refused before anything is journaled —
    /// and each settle reconciles the worker's measured spend back,
    /// leaving the remainder in
    /// [`FanoutReport::parent_remaining`]. Never additive: the
    /// aggregate only shrinks.
    pub parent_budget: Option<HandoffBudget>,
    /// Journal bounds for the handoff parent and child records.
    pub journal: JournalConfig,
    /// Supervision bounds for each worker process.
    pub supervise: SuperviseConfig,
    /// How long a cancelled child gets to exit before it is killed.
    pub cancel_grace: Duration,
    /// Whether each worker gets its own git worktree.
    ///
    /// Two workers in one repository do not merely overwrite each
    /// other's files: they contend for the same index, the same
    /// `.git/index.lock` and the same branch, and the contention shows
    /// up as a worker's commit failing for a reason that has nothing
    /// to do with its work.
    ///
    /// The worktree is named after the worker's own identity, so the
    /// tree a worker works in is the tree its branch lives on and the
    /// tree that is merged back. The fan-out does not make the
    /// worktrees: the worker does, in the directory it is started in,
    /// before its session opens.
    pub worktrees: bool,
}

impl Default for FanoutConfig {
    fn default() -> Self {
        Self {
            concurrency: 4,
            // A worker is an agent, not a request: the default is minutes,
            // and a host with a faster worker should lower it.
            call_deadline: Duration::from_secs(300),
            budget: HandoffBudget::default(),
            parent_budget: None,
            journal: JournalConfig::default(),
            supervise: SuperviseConfig::default(),
            cancel_grace: Duration::from_secs(1),
            worktrees: false,
        }
    }
}

/// One worker's charge against the parent aggregate, in handoff
/// units. A completed worker reconciles its measured actuals; a
/// worker that failed, died, or never settled reconciles its full
/// reservation — death never mints budget — and a worker that never
/// started charges nothing, because nothing ran.
struct ParentSpend {
    input_bytes: u32,
    output_bytes: u32,
    turns: u32,
    tool_calls: u32,
    events: u32,
    review_bytes: u32,
}

impl ParentSpend {
    fn full(budget: &HandoffBudget) -> Self {
        ParentSpend {
            input_bytes: budget.max_input_bytes,
            output_bytes: budget.max_output_bytes,
            turns: budget.max_turns,
            tool_calls: budget.max_tool_calls,
            events: budget.max_events,
            review_bytes: budget.max_review_bytes,
        }
    }

    fn apply(&self, ledger: &mut HandoffBudget) {
        ledger.max_input_bytes = ledger.max_input_bytes.saturating_sub(self.input_bytes);
        ledger.max_output_bytes = ledger.max_output_bytes.saturating_sub(self.output_bytes);
        ledger.max_turns = ledger.max_turns.saturating_sub(self.turns);
        ledger.max_tool_calls = ledger.max_tool_calls.saturating_sub(self.tool_calls);
        ledger.max_events = ledger.max_events.saturating_sub(self.events);
        ledger.max_review_bytes = ledger.max_review_bytes.saturating_sub(self.review_bytes);
    }
}

/// Reserves every worker's full budget up front from the parent
/// aggregate: a batch whose total does not fit in any dimension is
/// refused before anything is journaled and before any child exists.
/// The arithmetic is u64 — a u32 bound times at most [`MAX_WORKERS`]
/// cannot overflow it — so the refusal names real numbers.
fn reserve_parent_budget(
    parent: &HandoffBudget,
    per_worker: &HandoffBudget,
    workers: usize,
) -> Result<(), FanoutError> {
    let count = workers as u64;
    let check = |what: &str, each: u32, have: u32| {
        let need = count.saturating_mul(u64::from(each));
        if need > u64::from(have) {
            return Err(FanoutError::Invalid(format!(
                "fan-out of {workers} workers needs {need} {what}, parent quota holds {have}"
            )));
        }
        Ok(())
    };
    check(
        "input bytes",
        per_worker.max_input_bytes,
        parent.max_input_bytes,
    )?;
    check(
        "output bytes",
        per_worker.max_output_bytes,
        parent.max_output_bytes,
    )?;
    check("turns", per_worker.max_turns, parent.max_turns)?;
    check(
        "tool calls",
        per_worker.max_tool_calls,
        parent.max_tool_calls,
    )?;
    check("events", per_worker.max_events, parent.max_events)?;
    check(
        "review bytes",
        per_worker.max_review_bytes,
        parent.max_review_bytes,
    )?;
    Ok(())
}

/// Why a fan-out could not start at all. A worker that fails is not an
/// error here: it is a settled `failed` record.
#[derive(Debug)]
pub enum FanoutError {
    /// The request or configuration is not runnable.
    Invalid(String),
    /// More workers than [`MAX_WORKERS`].
    TooManyWorkers { asked: usize, limit: usize },
    /// Two workers with the same name in one fan-out.
    DuplicateName { name: String },
    /// The durable handoff record could not be written or read.
    Handoff(HandoffError),
}

impl std::fmt::Display for FanoutError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(reason) => write!(f, "invalid fan-out: {reason}"),
            Self::TooManyWorkers { asked, limit } => {
                write!(f, "fan-out of {asked} workers exceeds the cap of {limit}")
            }
            Self::DuplicateName { name } => write!(f, "duplicate worker name {name:?}"),
            Self::Handoff(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FanoutError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Handoff(error) => Some(error),
            _ => None,
        }
    }
}

impl From<HandoffError> for FanoutError {
    fn from(error: HandoffError) -> Self {
        Self::Handoff(error)
    }
}

/// How one worker ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerOutcome {
    /// The worker answered within its bounds.
    Completed {
        /// First line of the reply, bounded by [`MAX_SUMMARY_BYTES`].
        summary: String,
        /// Reply bytes admitted under the output bound.
        output_bytes: usize,
    },
    /// The worker failed, was killed, refused, or never started. It has a
    /// terminal `Failed` record either way.
    Failed {
        /// Bounded reason, the same text the journal carries.
        reason: String,
    },
    /// A cancel took the worker mid-call, so its effects are unobservable
    /// by construction. The journaled terminal is a `Failed` whose reason
    /// says so, because the record schema has no third terminal.
    Unknown {
        /// Bounded reason naming the unobservable state.
        reason: String,
    },
    /// The terminal could not be written. The journal still shows this
    /// worker as running, and the reason is why the write failed. A
    /// report that claimed `failed` here would be claiming a durable fact
    /// the disk refused to record.
    Unsettled {
        /// Bounded reason from the journal error.
        reason: String,
    },
}

impl WorkerOutcome {
    /// Short label for a view line or a table cell.
    pub fn label(&self) -> &'static str {
        match self {
            Self::Completed { .. } => "completed",
            Self::Failed { .. } => "failed",
            Self::Unknown { .. } => "unknown",
            Self::Unsettled { .. } => "unsettled",
        }
    }
}

/// One worker's result, in plan order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerResult {
    /// Durable worker identity: `worker-<name>-<n>`.
    pub child_session: String,
    /// How it ended.
    pub outcome: WorkerOutcome,
}

/// Everything one fan-out did. `results` is in request order and has one
/// entry per worker: a fan-out never returns a partial report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FanoutReport {
    /// One result per worker, in request order.
    pub results: Vec<WorkerResult>,
    /// The parent aggregate left after every worker's charge, in
    /// handoff units. `None` when no parent budget was configured.
    /// Report-only: the journal carries the same arithmetic's inputs
    /// — per-worker budgets on `Spawned`, measured actuals on
    /// `ChildCompleted` — so a host replays it after a crash, with
    /// spawns that never reached a terminal charged in full.
    pub parent_remaining: Option<HandoffBudget>,
}

impl FanoutReport {
    /// Workers that completed.
    pub fn completed(&self) -> usize {
        self.results
            .iter()
            .filter(|result| matches!(result.outcome, WorkerOutcome::Completed { .. }))
            .count()
    }

    /// Workers that did not complete, for any reason.
    pub fn unsettled(&self) -> usize {
        self.results.len() - self.completed()
    }
}

/// One worker's state as read back from the journal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkerStatus {
    /// Durable worker identity.
    pub child_session: String,
    /// Depth stamped on the worker's spawn record (0 for records
    /// written before depth stamping).
    pub depth: u32,
    /// `running` until a terminal record exists.
    pub state: WorkerState,
    /// Bounded summary of a completed worker.
    pub summary: String,
    /// Bounded reason for a failed or unknown worker.
    pub reason: String,
    /// Admitted output bytes of a completed worker.
    pub output_bytes: u64,
    /// Latest review, tracked separately from the worker's execution.
    pub review: Option<WorkerReview>,
}

/// Latest review recorded for a worker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkerReview {
    Pending,
    Completed { approved: bool, summary: String },
    Failed { reason: String },
}

/// Projected state of a journaled worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    /// Spawned, with no terminal record yet. A fan-out that died mid-run
    /// leaves exactly these.
    Running,
    /// A completion terminal is durable.
    Completed,
    /// A failure terminal is durable.
    Failed,
}

impl WorkerState {
    /// The wire token for this state.
    pub fn token(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
        }
    }
}

/// A parent that can run a fan-out of supervised workers.
#[derive(Debug)]
pub struct Fanout {
    root: PathBuf,
    parent: SessionId,
    branch: BranchId,
    program: WorkerProgram,
    config: FanoutConfig,
    depth: u32,
}

impl Fanout {
    /// Binds a fan-out to a session root and the worker program it starts.
    pub fn new(
        root: &Path,
        parent: SessionId,
        program: WorkerProgram,
        config: FanoutConfig,
    ) -> Self {
        Self {
            root: root.to_path_buf(),
            parent,
            branch: BranchId::new("b").expect("static branch id"),
            program,
            config,
            depth: 0,
        }
    }

    /// Sets the nesting depth of the session running this fan-out
    /// (0 = a user session). Every spawn record is stamped
    /// `depth + 1`; a fan-out whose own depth reaches
    /// [`MAX_HANDOFF_DEPTH`] is refused before anything is
    /// journaled or started.
    ///
    /// The value is clamped to the cap. A depth comes from the
    /// journal's `ChildStarted` record, which is durable bytes a host
    /// can read but not always fully trust, so without a bound a
    /// corrupt or hand-edited record would surface as
    /// `fan-out at depth 4294967295 would spawn depth 0, past the nesting
    /// cap of 4` — a number the operator cannot act on, and a wrapping
    /// `+ 1` that makes the message say something false. Clamping keeps
    /// the value in the message the largest the cap can speak about
    /// and keeps the refusal fail-closed: a depth at the cap is still
    /// refused, only with a number that names a real bound.
    pub fn with_depth(mut self, depth: u32) -> Self {
        self.depth = depth.min(MAX_HANDOFF_DEPTH);
        self
    }

    /// The depth this fan-out's spawns will be stamped with.
    pub fn spawn_depth(&self) -> u32 {
        self.depth + 1
    }

    /// The session root the handoff journal and worker roots live under.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// The parent session identity every handoff is recorded under.
    pub fn parent_session(&self) -> &SessionId {
        &self.parent
    }

    /// Runs one fan-out.
    ///
    /// Order is the contract, and it is the same for every fan-out:
    /// validate, journal every spawn, start every child, dispatch the
    /// admitted calls on bounded threads, then settle exactly one terminal
    /// per worker. A stop signal raised at any point stops *new* work; it
    /// never leaves a promised worker without a terminal.
    pub fn run(
        &mut self,
        workers: &[WorkerSpec],
        stop: &StopFlag,
    ) -> Result<FanoutReport, FanoutError> {
        // Depth is refused before the journal opens: a fan-out at
        // the nesting cap leaves no spawn records and starts no
        // children, so the refusal itself is not journaled as work.
        if self.depth >= MAX_HANDOFF_DEPTH {
            return Err(FanoutError::Invalid(format!(
                "fan-out at depth {} would spawn depth {}, past the nesting cap of {MAX_HANDOFF_DEPTH} \
                 (this session's nesting depth comes from the ChildStarted record its parent \
                 stamped into this session's handoff journal, so the record is the cause — inspect \
                 or rebase that journal rather than the fan-out you just asked for)",
                self.depth,
                self.depth + 1,
            )));
        }
        // The parent aggregate is reserved before the journal opens:
        // a batch that does not fit leaves no spawn records and starts
        // no children, so the refusal itself is not journaled as work.
        if let Some(parent) = &self.config.parent_budget {
            reserve_parent_budget(parent, &self.config.budget, workers.len())?;
        }
        let mut remaining = self.config.parent_budget;
        let mut coordinator = self.open_coordinator()?;
        // Worker identity continues across runs in the same session root, so
        // a second fan-out never overwrites the first run's projected row.
        let plan = Plan::build(
            workers,
            self.config.concurrency,
            promised_workers(&mut coordinator)?,
        )?;

        // 1. Every spawn is durable before any child exists. A parent that
        //    dies here leaves N open spawns a reader can see, never a child
        //    whose promise was never recorded. A refusal part way through
        //    the batch settles the workers it did promise: an early return
        //    must not leave a reader looking at a spawn forever.
        let mut begun: Vec<Begun> = Vec::with_capacity(plan.entries.len());
        for entry in &plan.entries {
            let request = HandoffRequest {
                child_session: entry.child.clone(),
                child_branch: self.branch.clone(),
                task: entry.spec.task.clone(),
                context: entry.spec.context.clone(),
                review_prompt: Vec::new(),
                budget: self.config.budget,
            };
            let child_dir = self.child_journal_dir(&entry.child);
            let started = ensure_dir(&child_dir)
                .and_then(|()| ensure_dir(&self.worker_root(&entry.child)))
                .and_then(|()| {
                    coordinator
                        .begin(&child_dir, request)
                        .map_err(FanoutError::from)
                });
            let ticket = match started {
                Ok(ticket) => ticket,
                Err(error) => {
                    let reason = HandoffError::Child(bounded(&error.to_string()));
                    for mut open in begun {
                        if let Some(ticket) = open.ticket.take() {
                            let _ = coordinator.abandon(ticket, &reason);
                        }
                    }
                    return Err(error);
                }
            };
            begun.push(Begun {
                entry: entry.clone(),
                ticket: Some(ticket),
                brief: Brief {
                    context: entry.spec.context.clone(),
                    task: entry.spec.task.clone(),
                }
                .encode(),
            });
        }

        // 2. Start the children. A refusal here is settled as this
        //    worker's failure, not the fan-out's: one broken program must
        //    not take the other workers down, and must not leave a
        //    promised worker without a terminal either.
        let mut fleet = Fleet::default();
        let mut never_started: Vec<(SessionId, String)> = Vec::new();
        for item in begun.iter_mut() {
            let plugin = item.entry.plugin();
            // The child's depth is stamped in its own handoff journal by
            // the parent's `begin` (the `ChildStarted` record carries the
            // depth the parent assigned). The child reads it back from
            // there when it runs a fan-out of its own -- the env channel
            // was a variable in the child's own environment, so a worker
            // that can start any process could clear it and restart the
            // chain at depth 0. The journal is the parent's authority,
            // not the child's, so a worker can lie about what it reads
            // but the lie is durably recorded against the real depth.
            let session = CancelSession::new(Supervisor::new(self.config.supervise.clone()));
            let started = session
                .supervisor()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .spawn(
                    plugin.clone(),
                    self.program.program(),
                    &self.worker_args(&item.entry.child),
                );
            match started {
                Ok(()) => match session.admit(plugin, RUN_METHOD.to_string(), item.brief.clone()) {
                    Ok(work) => fleet.admit(Admitted {
                        child: item.entry.child.clone(),
                        session,
                        work,
                    }),
                    Err(error) => {
                        // Admissions are only refused after a cancel, which
                        // this single-threaded parent has not issued; settle
                        // the worker rather than dropping it.
                        never_started.push((item.entry.child.clone(), error.to_string()));
                    }
                },
                Err(error) => {
                    never_started.push((item.entry.child.clone(), bounded(&error.to_string())));
                }
            }
        }

        // 3. Dispatch. The watcher is the only thing that reads `stop`
        //    while calls are in flight; the workers themselves do not.
        fleet.dispatch(
            self.config.call_deadline,
            stop,
            self.config.cancel_grace,
            plan.concurrency,
        );

        // 4. Settle. Every ticket is finished exactly once, whatever the
        //    worker did -- that is the whole ledger contract. A ticket the
        //    journal refuses to finish is reported as unsettled, never as
        //    a terminal that does not exist.
        let mut settled: Vec<WorkerResult> = Vec::with_capacity(plan.entries.len());
        for item in begun.iter_mut() {
            let Some(ticket) = item.ticket.take() else {
                continue;
            };
            let child = item.entry.child.clone();
            let runtime = SettledRuntime::new(fleet.outcome(&child));
            // A worker killed past the cancel drain has unobservable
            // effects. Its terminal is a `Failed` whose reason says so; the
            // report says `unknown` because that is the truth about what the
            // worker did, not about what the record is called.
            let killed_unknown = matches!(
                fleet.outcome(&child),
                Outcome::Work(WorkOutcome::UnknownAfterCancel { .. })
            );
            // Fail-closed default: every arm below charges the full
            // reservation unless it proves a smaller spend (a completed
            // worker with measured actuals) or no spend at all (a
            // worker that never started). An arm added later that
            // forgets to set this charges in full rather than minting
            // budget.
            let mut spend = Some(ParentSpend::full(&self.config.budget));
            let outcome = if let Some((_, reason)) =
                never_started.iter().find(|(id, _)| id == &child)
            {
                // The child process never existed, so there is no stream to
                // settle: the failure terminal is written directly, in both
                // journals, by the same path a failed runtime takes. Nothing
                // ran, so nothing is charged: the reservation releases.
                spend = None;
                let error = HandoffError::Child(reason.clone());
                match coordinator.abandon(ticket, &error) {
                    Ok(()) => WorkerOutcome::Failed {
                        reason: reason.clone(),
                    },
                    Err(journal_error) => WorkerOutcome::Unsettled {
                        reason: bounded(&journal_error.to_string()),
                    },
                }
            } else {
                match coordinator.settle(ticket, Box::new(runtime)) {
                    Ok(child) => {
                        // Reconciled actuals: the brief bytes handed at
                        // spawn, the output bytes plus the summary the
                        // output bound counts, and the counted stream.
                        // The fan-out never reviews, so review spends
                        // nothing. Every actual fits its reservation —
                        // the coordinator enforced the same bounds —
                        // and the unused remainder releases.
                        let input = item
                            .entry
                            .spec
                            .task
                            .len()
                            .saturating_add(item.entry.spec.context.len());
                        let output = child.output.len().saturating_add(child.summary.len());
                        spend = Some(ParentSpend {
                            input_bytes: u32::try_from(input).unwrap_or(u32::MAX),
                            output_bytes: u32::try_from(output).unwrap_or(u32::MAX),
                            turns: child.turns,
                            tool_calls: child.tool_calls,
                            events: child.events,
                            review_bytes: 0,
                        });
                        WorkerOutcome::Completed {
                            summary: summary_of(&child.summary),
                            output_bytes: child.output.len(),
                        }
                    }
                    Err(HandoffError::Child(reason)) if killed_unknown => WorkerOutcome::Unknown {
                        reason: bounded(&reason),
                    },
                    // A journal write failure leaves no terminal on the
                    // parent ledger, so `Failed` (which promises a durable
                    // terminal in its doc) would be claiming a fact the
                    // disk refused to record. `Unsettled` exists for exactly
                    // this case and is only produced here for that reason.
                    Err(HandoffError::Journal(error)) => WorkerOutcome::Unsettled {
                        reason: bounded(&error.to_string()),
                    },
                    Err(error) => WorkerOutcome::Failed {
                        reason: bounded(&error.to_string()),
                    },
                }
            };
            if let (Some(ledger), Some(charge)) = (remaining.as_mut(), spend) {
                charge.apply(ledger);
            }
            settled.push(WorkerResult {
                child_session: child.to_string(),
                outcome,
            });
        }

        // 5. Reap. A worker child is never left running behind a finished
        //    fan-out, even on the error paths above.
        drop(fleet);
        settled.sort_by_key(|result| plan.position(&result.child_session));
        Ok(FanoutReport {
            results: settled,
            parent_remaining: remaining,
        })
    }

    fn open_coordinator(&self) -> Result<HandoffCoordinator, FanoutError> {
        let parent = HandoffJournal::open(
            &self.root.join(HANDOFF_DIR),
            self.parent.clone(),
            self.branch.clone(),
            self.config.journal,
        )?;
        Ok(HandoffCoordinator::new(
            parent,
            self.config.journal,
            self.depth,
        ))
    }

    fn child_journal_dir(&self, child: &SessionId) -> PathBuf {
        self.root
            .join(HANDOFF_DIR)
            .join("children")
            .join(child.as_str())
    }

    /// A worker's own session root. It is created before the process starts
    /// so a worker never has to guess where its journal goes.
    fn worker_root(&self, child: &SessionId) -> PathBuf {
        self.root.join(WORKER_DIR).join(child.as_str())
    }

    fn worker_args(&self, child: &SessionId) -> Vec<String> {
        let mut args = self.program.args.clone();
        args.push("--session-root".to_string());
        args.push(self.worker_root(child).display().to_string());
        args.push("--session".to_string());
        args.push(child.as_str().to_string());
        if self.config.worktrees {
            // The worktree is named after the worker's own identity, so
            // the tree the worker works in is the tree its branch lives
            // on and the tree that is merged back. The worker makes it
            // in the directory it is started in, before its session
            // opens.
            args.push("--worktree".to_string());
            args.push(child.as_str().to_string());
        }
        args
    }
}

/// Projects the parent handoff journal of a session root into one row per
/// worker, oldest first.
///
/// The read is lock-free: it observes what was journaled, takes no writer
/// lock, and creates nothing. A root that never ran a fan-out has no
/// `handoffs/` directory and projects as empty, and a fan-out that is still
/// writing its terminals can be read while it runs.
pub fn read_workers(root: &Path, parent: &SessionId) -> Result<Vec<WorkerStatus>, FanoutError> {
    let dir = root.join(HANDOFF_DIR);
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut order: Vec<String> = Vec::new();
    let mut rows: std::collections::BTreeMap<String, WorkerStatus> =
        std::collections::BTreeMap::new();
    subagents::visit_records(&dir, parent, |record| match record {
        HandoffRecord::Spawned {
            child_session,
            depth,
            ..
        } => {
            let child = child_session.to_string();
            if !rows.contains_key(&child) {
                order.push(child.clone());
                rows.insert(
                    child.clone(),
                    WorkerStatus {
                        child_session: child,
                        depth,
                        state: WorkerState::Running,
                        summary: String::new(),
                        reason: String::new(),
                        output_bytes: 0,
                        review: None,
                    },
                );
            }
        }
        HandoffRecord::ChildCompleted {
            child_session,
            summary,
            output,
            ..
        } => {
            if let Some(row) = rows.get_mut(child_session.as_str()) {
                row.state = WorkerState::Completed;
                row.summary = summary_of(&summary);
                row.output_bytes = output.len() as u64;
            }
        }
        HandoffRecord::Failed {
            child_session,
            stage,
            reason,
        } => {
            if let Some(row) = rows.get_mut(child_session.as_str()) {
                let reason = bounded(&reason);
                if stage == FailureStage::Review {
                    row.review = Some(WorkerReview::Failed { reason });
                } else {
                    row.state = WorkerState::Failed;
                    row.reason = reason;
                }
            }
        }
        HandoffRecord::ReviewStarted { child_session, .. } => {
            if let Some(row) = rows.get_mut(child_session.as_str()) {
                row.review = Some(WorkerReview::Pending);
            }
        }
        HandoffRecord::ReviewCompleted {
            child_session,
            approved,
            summary,
        } => {
            if let Some(row) = rows.get_mut(child_session.as_str()) {
                row.review = Some(WorkerReview::Completed {
                    approved,
                    summary: summary_of(&summary),
                });
            }
        }
        HandoffRecord::ChildStarted { .. } => {}
    })?;
    Ok(order
        .into_iter()
        .filter_map(|child| rows.remove(&child))
        .collect())
}

fn summary_of(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let first = text.lines().next().unwrap_or_default();
    bounded(first)
}

fn bounded(text: &str) -> String {
    // Byte cap at a char boundary, like `bounded_string` in
    // wisp-subagents: MAX_SUMMARY_BYTES names bytes, so counting chars
    // would let a non-ASCII summary carry up to 4x the bound.
    if text.len() <= MAX_SUMMARY_BYTES {
        return text.to_string();
    }
    let mut end = MAX_SUMMARY_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// Creates one journal/worker directory chain. The journal lock is a
/// sibling file, so a parent that is two levels deep must exist before the
/// child journal is opened -- and creating it here is what makes a
/// worker's `--session-root` a real directory from the moment it starts.
fn ensure_dir(dir: &Path) -> Result<(), FanoutError> {
    std::fs::create_dir_all(dir).map_err(|error| {
        FanoutError::Invalid(format!(
            "cannot create fan-out directory {}: {error}",
            dir.display()
        ))
    })
}

/// One validated worker: its durable identity, its supervised plugin id,
/// and where it sits in the request.
#[derive(Debug, Clone)]
struct PlanEntry {
    position: usize,
    /// Session-wide worker ordinal: 1 for the first worker ever promised
    /// in this session root, counting up across fan-outs.
    ordinal: usize,
    name: String,
    child: SessionId,
    spec: WorkerSpec,
}

impl PlanEntry {
    fn plugin(&self) -> PluginId {
        PluginId::new(format!("wisp-worker-{}-{}", self.name, self.ordinal))
            .expect("worker plugin id is built from validated bytes")
    }
}

/// A validated fan-out request.
#[derive(Debug)]
struct Plan {
    entries: Vec<PlanEntry>,
    /// How many worker calls may be in flight, after clamping: never more
    /// than the workers asked for, never zero.
    concurrency: usize,
}

impl Plan {
    /// Validates the request and assigns each worker a durable identity.
    ///
    /// `promised` is how many workers this session's handoff journal has
    /// already promised across earlier fan-outs, so identity ordinals
    /// continue where the last run stopped instead of restarting at 1.
    fn build(
        workers: &[WorkerSpec],
        concurrency: usize,
        promised: usize,
    ) -> Result<Plan, FanoutError> {
        if workers.is_empty() {
            return Err(FanoutError::Invalid(
                "a fan-out needs at least one worker".to_string(),
            ));
        }
        if workers.len() > MAX_WORKERS {
            return Err(FanoutError::TooManyWorkers {
                asked: workers.len(),
                limit: MAX_WORKERS,
            });
        }
        let mut seen: Vec<&str> = Vec::with_capacity(workers.len());
        let mut entries = Vec::with_capacity(workers.len());
        for (position, spec) in workers.iter().enumerate() {
            validate_name(&spec.name)?;
            if seen.contains(&spec.name.as_str()) {
                return Err(FanoutError::DuplicateName {
                    name: spec.name.clone(),
                });
            }
            seen.push(&spec.name);
            let child = SessionId::new(format!("worker-{}-{}", spec.name, promised + position + 1))
                .map_err(|error| FanoutError::Invalid(error.to_string()))?;
            entries.push(PlanEntry {
                position,
                ordinal: promised + position + 1,
                name: spec.name.clone(),
                child,
                spec: spec.clone(),
            });
        }
        let concurrency = concurrency.clamp(1, workers.len());
        Ok(Plan {
            entries,
            concurrency,
        })
    }

    fn position(&self, child: &str) -> usize {
        self.entries
            .iter()
            .find(|entry| entry.child.as_str() == child)
            .map_or(usize::MAX, |entry| entry.position)
    }
}

/// How many workers this session has already promised across every
/// fan-out. The identity of a worker is `worker-<name>-<ordinal>`, so a
/// second fan-out in the same root never reuses the first run's identity
/// and a reader cannot confuse the two runs' outcomes.
fn promised_workers(coordinator: &mut HandoffCoordinator) -> Result<usize, FanoutError> {
    Ok(coordinator
        .parent_records()?
        .iter()
        .filter(|record| matches!(record, HandoffRecord::Spawned { .. }))
        .count())
}

fn validate_name(name: &str) -> Result<(), FanoutError> {
    if name.is_empty() || name.len() > MAX_WORKER_NAME_LEN {
        return Err(FanoutError::Invalid(format!(
            "worker name must be 1..={MAX_WORKER_NAME_LEN} bytes: {name:?}"
        )));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    {
        return Err(FanoutError::Invalid(format!(
            "worker name must be [A-Za-z0-9._-]: {name:?}"
        )));
    }
    Ok(())
}

/// A begun handoff and the brief its child will be asked for.
#[derive(Debug)]
struct Begun {
    entry: PlanEntry,
    ticket: Option<ChildTicket>,
    brief: Vec<u8>,
}

/// One worker that is running under supervision with its unit admitted.
#[derive(Debug, Clone)]
struct Admitted {
    child: SessionId,
    session: CancelSession,
    work: WorkId,
}

/// Every worker child this fan-out started.
///
/// `Drop` is the last line of defence: whatever ended the fan-out early,
/// every supervised child gets stdin closed, a bounded grace, a kill, and
/// a reap. Nothing outlives the fan-out that started it.
#[derive(Debug, Default)]
struct Fleet {
    admitted: Vec<Arc<Admitted>>,
}

impl Fleet {
    fn admit(&mut self, worker: Admitted) {
        self.admitted.push(Arc::new(worker));
    }

    /// Runs every admitted call on at most `concurrency` threads.
    ///
    /// The threads are plain threads over the existing supervision layer:
    /// each claims its own unit, runs it under the call deadline, and the
    /// layer records exactly one outcome per unit. The workers stay in the
    /// fleet afterwards, so the settle pass can read their outcomes and
    /// `Drop` can reap their children.
    fn dispatch(
        &mut self,
        call_deadline: Duration,
        stop: &StopFlag,
        cancel_grace: Duration,
        concurrency: usize,
    ) {
        let width = lanes(self.admitted.len(), concurrency);
        let done = Arc::new(AtomicBool::new(false));
        let watcher_stop = stop_fanout_watch(stop, &self.admitted, cancel_grace, &done);
        // Round-robin the workers over the threads: the first `width`
        // workers are not the slowest ones, so a fan-out never serializes
        // behind its own queue.
        let mut lanes: Vec<Vec<Arc<Admitted>>> = (0..width).map(|_| Vec::new()).collect();
        for (index, worker) in self.admitted.iter().enumerate() {
            lanes[index % width].push(worker.clone());
        }
        let mut handles = Vec::with_capacity(width);
        for lane in lanes {
            handles.push(std::thread::spawn(move || {
                for worker in lane {
                    let Some(unit) = worker.session.claim() else {
                        continue;
                    };
                    worker.session.run_claimed(unit, call_deadline);
                }
            }));
        }
        for handle in handles {
            if handle.join().is_err() {
                // A panicking worker thread still leaves its unit settled by
                // the layer's own accounting, and the settle pass below
                // refuses to leave a ticket open.
                eprintln!("fanout: a worker thread panicked; its unit is settled as failed");
            }
        }
        done.store(true, Ordering::SeqCst);
        drop(watcher_stop);
    }

    /// The layer's recorded outcome for a worker, if it dispatched.
    fn outcome(&self, child: &SessionId) -> Outcome {
        let Some(worker) = self
            .admitted
            .iter()
            .find(|worker| worker.child.as_str() == child.as_str())
        else {
            return Outcome::NeverDispatched;
        };
        match worker.session.outcome(worker.work) {
            Some(outcome) => Outcome::Work(outcome),
            // The layer promises one outcome per unit. If that promise is
            // ever broken, the worker is settled failed rather than left
            // open: a fan-out has no other way to finish a promise.
            None => Outcome::Unrecorded,
        }
    }
}

impl Drop for Fleet {
    fn drop(&mut self) {
        for worker in &self.admitted {
            worker
                .session
                .supervisor()
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .shutdown_all();
        }
    }
}

/// Starts the watcher that turns a raised stop signal into the layer's
/// own cancel ladder, and returns the handle that ends it.
fn stop_fanout_watch(
    stop: &StopFlag,
    admitted: &[Arc<Admitted>],
    grace: Duration,
    done: &Arc<AtomicBool>,
) -> std::thread::JoinHandle<()> {
    let sessions: Vec<CancelSession> = admitted
        .iter()
        .map(|worker| worker.session.clone())
        .collect();
    let stop = stop.clone();
    let done = done.clone();
    std::thread::spawn(move || {
        let mut cancelled = false;
        while !done.load(Ordering::SeqCst) {
            if !cancelled && stop.stopped() {
                cancelled = true;
                for session in &sessions {
                    session.cancel(grace);
                }
            }
            // A coarse poll: the ladder itself is bounded, and this thread
            // only exists while calls are in flight.
            std::thread::sleep(Duration::from_millis(20));
        }
    })
}

/// How many dispatch lanes a fan-out with `workers` workers and a
/// configured `concurrency` uses. The cap is a real bound on live calls,
/// not a hint: `min` of the two, and never zero lanes.
fn lanes(workers: usize, concurrency: usize) -> usize {
    workers.clamp(1, concurrency.max(1)).min(workers.max(1))
}

/// What the supervision layer recorded for a worker.
enum Outcome {
    /// Never dispatched (no child, or refused admission).
    NeverDispatched,
    /// Dispatched, but the layer recorded no outcome: settled failed.
    Unrecorded,
    /// The layer's own outcome.
    Work(WorkOutcome),
}

/// A runtime that replays one settled worker's events into the handoff
/// coordinator, which does the bounding and the journaling.
#[derive(Debug)]
struct SettledRuntime {
    events: VecDeque<Result<ChildEvent, ChildError>>,
}

impl SettledRuntime {
    fn new(outcome: Outcome) -> Self {
        let events = match outcome {
            Outcome::Work(WorkOutcome::Completed { output }) => {
                // The summary is the reply's first line, bounded here: a
                // worker can answer with pages, and a fan-out reports one
                // line of it plus the size it admitted.
                let summary = summary_of(&output).into_bytes();
                vec![
                    Ok(ChildEvent::Output(output)),
                    Ok(ChildEvent::Complete { summary }),
                ]
            }
            Outcome::Work(WorkOutcome::Failed(failure)) => {
                vec![Err(ChildError::new(failure.message))]
            }
            Outcome::Work(WorkOutcome::SupervisionFailed(error)) => {
                vec![Err(ChildError::new(error.to_string()))]
            }
            Outcome::Work(WorkOutcome::CancelledBeforeStart) => {
                vec![Err(ChildError::new("cancelled before dispatch"))]
            }
            Outcome::Work(WorkOutcome::UnknownAfterCancel { status }) => {
                vec![Err(ChildError::new(format!(
                    "cancelled; effects unknown (reaped status {status:?})"
                )))]
            }
            Outcome::NeverDispatched => vec![Err(ChildError::new(
                "worker never dispatched: no supervised call was made",
            ))],
            Outcome::Unrecorded => vec![Err(ChildError::new(
                "supervision recorded no outcome for this worker",
            ))],
        };
        Self {
            events: events.into(),
        }
    }
}

impl ChildRuntime for SettledRuntime {
    fn next_event(&mut self) -> Result<ChildEvent, ChildError> {
        self.events
            .pop_front()
            .unwrap_or_else(|| Err(ChildError::new("worker stream ended without completion")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worker that was told to use worktrees is told to make one,
    /// named after its own identity.
    ///
    /// The name is the worker's own, so the tree the worker works in is
    /// the tree its branch lives on and the tree that is merged back —
    /// and two workers of one fan-out never share a tree.
    #[test]
    fn a_worker_with_worktrees_is_named_after_its_own_identity() {
        let root = std::env::temp_dir().join("wisp-fanout-worktree-args");
        let program = WorkerProgram::new("/bin/true", vec!["worker".to_string()])
            .expect("the program is absolute");
        let mut config = FanoutConfig::default();
        config.worktrees = true;
        let fanout = Fanout::new(
            &root,
            SessionId::new("parent").expect("a session id"),
            program,
            config,
        );
        let child = SessionId::new("worker-w1-1").expect("a session id");
        let args = fanout.worker_args(&child);
        let worktree = args
            .iter()
            .position(|arg| arg == "--worktree")
            .expect("the worker is told to make a worktree");
        assert_eq!(
            args.get(worktree + 1).map(String::as_str),
            Some("worker-w1-1"),
            "and the tree is named after the worker: {args:?}"
        );
    }

    /// Without the flag, the worker's arguments are the ones it always
    /// had: a worktree is opt-in, never a surprise.
    #[test]
    fn a_worker_without_worktrees_is_asked_for_nothing_new() {
        let root = std::env::temp_dir().join("wisp-fanout-plain-args");
        let program = WorkerProgram::new("/bin/true", vec!["worker".to_string()])
            .expect("the program is absolute");
        let fanout = Fanout::new(
            &root,
            SessionId::new("parent").expect("a session id"),
            program,
            FanoutConfig::default(),
        );
        let child = SessionId::new("worker-w1-1").expect("a session id");
        let args = fanout.worker_args(&child);
        assert!(
            !args.iter().any(|arg| arg == "--worktree"),
            "no worktree is asked for: {args:?}"
        );
    }

    #[test]
    fn a_brief_round_trips_bytes_that_look_like_a_header() {
        // The lengths are the framing: a task whose own text reads
        // "3 4" must not re-parse as a different brief.
        let brief = Brief {
            context: b"5 7\next".to_vec(),
            task: b"read the file\nthen stop".to_vec(),
        };
        let decoded = Brief::decode(&brief.encode()).expect("round trip");
        assert_eq!(decoded, brief);
    }

    /// An oversize brief is `TooLarge`, and it is decided before the
    /// header is read.
    ///
    /// `Brief::decode` guards `bytes.len() > MAX_FRAME_BYTES` — the
    /// protocol's own frame cap, so a brief can never outgrow the frame
    /// it travels in — and returns `BriefError::TooLarge { bytes }`. That
    /// variant was **unasserted anywhere in the repository**: the only
    /// mentions of it were its definition, its construction and its
    /// `Display`. The brief fixtures all use short frames, so the size
    /// gate had no fixture at all, and the accepted side (a frame of
    /// exactly the cap) none either.
    ///
    /// The ordering is the part worth pinning. A brief is untrusted bytes
    /// from another process, and the refusal has to happen before the
    /// header scan: if the size check moved below the newline search, an
    /// oversize frame with no newline would be reported `Malformed`
    /// after a full scan of attacker-sized input, and the caller would
    /// lose the distinction between "too big" and "corrupt" — which is
    /// the only reason the two variants exist. The fixture below feeds a
    /// frame that is oversize *and* unparseable, so the error names
    /// which check fired.
    #[test]
    fn an_oversized_brief_is_too_large_not_malformed() {
        assert_eq!(
            MAX_FRAME_BYTES,
            1 << 20,
            "a brief shares the protocol frame cap, so it cannot outgrow its frame"
        );

        // The accepted side: exactly the cap is not a size refusal. It is
        // `Malformed` here because the body does not match the announced
        // lengths, and *that* is the point — the size gate let it through.
        let at_cap = vec![b'x'; MAX_FRAME_BYTES as usize];
        assert!(
            !matches!(Brief::decode(&at_cap), Err(BriefError::TooLarge { .. })),
            "a frame of exactly MAX_FRAME_BYTES is inside the cap"
        );

        // The refused side, oversize *and* carrying no newline: the size
        // check has to fire first, or this would be reported as a corrupt
        // header after scanning the whole frame.
        let oversize = vec![b'x'; MAX_FRAME_BYTES as usize + 1];
        assert_eq!(
            Brief::decode(&oversize),
            Err(BriefError::TooLarge {
                bytes: MAX_FRAME_BYTES as usize + 1
            }),
            "one byte over the cap is a size refusal, decided before the header"
        );

        // A well-formed header past the cap is refused the same way: the
        // gate is on the frame, not on the shape of the text in it.
        let mut announced = b"0 0\n".to_vec();
        announced.resize(MAX_FRAME_BYTES as usize + 1, b'x');
        assert!(
            matches!(Brief::decode(&announced), Err(BriefError::TooLarge { .. })),
            "a decodable header does not buy an oversize frame an exemption"
        );

        // The error carries the size, so a caller can report what it
        // refused rather than only that it refused.
        match Brief::decode(&oversize) {
            Err(BriefError::TooLarge { bytes }) => assert_eq!(
                bytes,
                MAX_FRAME_BYTES as usize + 1,
                "the refusal reports the size it saw"
            ),
            other => panic!("expected TooLarge, got {other:?}"),
        }
    }

    #[test]
    fn a_brief_that_understates_its_bytes_is_refused() {
        let mut bytes = b"16 4\nfour".to_vec();
        bytes.truncate(10);
        assert_eq!(Brief::decode(&bytes), Err(BriefError::Malformed));
        assert_eq!(Brief::decode(b"no header"), Err(BriefError::Malformed));
        assert_eq!(
            Brief::decode(b"1 1\nabc"),
            Err(BriefError::Malformed),
            "the body must match the announced lengths exactly"
        );
        assert_eq!(
            Brief::decode(b"1 1\nab")
                .expect("an exact body decodes")
                .task,
            b"b"
        );
    }

    /// A worker name is 1..=32 bytes, measured at both ends — and the
    /// bound is load-bearing for a second reason.
    ///
    /// The doc calls worker names "validated" and states the durable
    /// identity as `worker-<name>-<n>`. `validate_name` refuses an empty
    /// name or one past `MAX_WORKER_NAME_LEN`, and every existing plan
    /// fixture crosses the *charset* arm instead: `"../escape"`, a
    /// duplicate, an empty list, nine workers. No fixture ever submitted
    /// a name of 32 or 33 bytes, so the length arm had nothing behind it
    /// — a cap lowered to 16, or a `>=` that turned away a legal
    /// maximum-length name, would have left the suite green.
    ///
    /// The second reason is arithmetic. The name is not stored on its
    /// own: it is interpolated into a session id and a plugin id, both of
    /// which have their own 128-byte limit. The name cap therefore has to
    /// stay far enough below that for `worker-<name>-<n>` to fit, or
    /// raising it would not enlarge what a worker may be called — it would
    /// move the failure from a clear name refusal to an identity that
    /// cannot be built. That headroom is asserted here as a number, since
    /// it is the only place both constants are visible together.
    #[test]
    fn a_worker_name_of_the_maximum_length_is_accepted_and_one_byte_more_is_refused() {
        use corelib::ids::MAX_ID_LEN;
        // The identity both names are interpolated into.
        assert_eq!(MAX_ID_LEN, 128, "ids are capped at 128 bytes");
        // `worker-<name>-<n>` and `wisp-worker-<name>-<n>`, with an
        // ordinal wide enough for any session (u64, 20 digits).
        let longest_id = "wisp-worker-".len() + MAX_WORKER_NAME_LEN + 1 + 20;
        assert!(
            longest_id < MAX_ID_LEN,
            "the longest identity a maximal name can build is {longest_id} \
             bytes, inside the {MAX_ID_LEN}-byte id cap"
        );

        let spec = |name: &str| WorkerSpec {
            name: name.to_string(),
            task: b"t".to_vec(),
            context: Vec::new(),
        };

        // --- the accepted side ------------------------------------
        let at_cap = "w".repeat(MAX_WORKER_NAME_LEN);
        assert_eq!(at_cap.len(), MAX_WORKER_NAME_LEN);
        let plan = Plan::build(&[spec(&at_cap)], 1, 0).expect("a maximal name is legal");
        assert_eq!(plan.entries.len(), 1);
        assert_eq!(
            plan.entries[0].child.as_str(),
            format!("worker-{at_cap}-1"),
            "and the identity it mints is the documented shape"
        );
        assert_eq!(
            plan.entries[0].plugin().as_str(),
            format!("wisp-worker-{at_cap}-1"),
            "the plugin id is built from the same name"
        );

        // --- the refused side, with the bound in the message -----
        let over = "w".repeat(MAX_WORKER_NAME_LEN + 1);
        let error = Plan::build(&[spec(&over)], 1, 0).expect_err("one byte over is refused");
        assert!(
            matches!(&error, FanoutError::Invalid(reason)
                if reason.contains(&format!("1..={MAX_WORKER_NAME_LEN}"))),
            "the refusal states the range it enforces: {error}"
        );
        // The empty end shares the same arm, so it is pinned here too:
        // a nameless worker would mint `worker--1`, which is a legal
        // session id and therefore not caught anywhere downstream.
        assert!(
            matches!(Plan::build(&[spec("")], 1, 0), Err(FanoutError::Invalid(_))),
            "an empty name is refused rather than minting `worker--1`"
        );
    }

    #[test]
    fn a_plan_refuses_before_any_child_exists() {
        assert!(matches!(
            Plan::build(&[], 4, 0),
            Err(FanoutError::Invalid(_))
        ));
        let too_many: Vec<WorkerSpec> = (0..=MAX_WORKERS)
            .map(|index| WorkerSpec {
                name: format!("w{index}"),
                task: b"t".to_vec(),
                context: Vec::new(),
            })
            .collect();
        assert!(matches!(
            Plan::build(&too_many, 4, 0),
            Err(FanoutError::TooManyWorkers { .. })
        ));
        let duplicate = vec![
            WorkerSpec {
                name: "alpha".to_string(),
                task: b"t".to_vec(),
                context: Vec::new(),
            },
            WorkerSpec {
                name: "alpha".to_string(),
                task: b"t".to_vec(),
                context: Vec::new(),
            },
        ];
        assert!(matches!(
            Plan::build(&duplicate, 4, 0),
            Err(FanoutError::DuplicateName { .. })
        ));
        assert!(Plan::build(
            &[WorkerSpec {
                name: "../escape".to_string(),
                task: b"t".to_vec(),
                context: Vec::new(),
            }],
            1,
            0
        )
        .is_err());
    }

    #[test]
    fn a_worker_identity_is_stable_and_namespaced() {
        let plan = Plan::build(
            &[WorkerSpec {
                name: "alpha".to_string(),
                task: b"t".to_vec(),
                context: Vec::new(),
            }],
            1,
            0,
        )
        .expect("plan");
        assert_eq!(plan.entries[0].child.as_str(), "worker-alpha-1");
        assert_eq!(plan.entries[0].plugin().as_str(), "wisp-worker-alpha-1");
        // A second run in the same root continues the ordinal, so the first
        // run's rows and terminals stay addressable.
        let again = Plan::build(
            &[WorkerSpec {
                name: "alpha".to_string(),
                task: b"t".to_vec(),
                context: Vec::new(),
            }],
            1,
            1,
        )
        .expect("second plan");
        assert_eq!(again.entries[0].child.as_str(), "worker-alpha-2");
        assert_eq!(again.entries[0].plugin().as_str(), "wisp-worker-alpha-2");
    }

    #[test]
    fn the_concurrency_cap_is_the_number_of_lanes_a_fan_out_opens() {
        // The configured cap is a real bound: four workers under a cap of
        // two run on two lanes, and a cap above the worker count never opens
        // an empty lane.
        assert_eq!(lanes(4, 2), 2);
        assert_eq!(lanes(4, 8), 4);
        assert_eq!(lanes(1, 8), 1);
        assert_eq!(
            lanes(0, 0),
            1,
            "a fan-out with nothing to run still opens one lane"
        );
        let plan = Plan::build(
            &[
                WorkerSpec {
                    name: "a".to_string(),
                    task: b"t".to_vec(),
                    context: Vec::new(),
                },
                WorkerSpec {
                    name: "b".to_string(),
                    task: b"t".to_vec(),
                    context: Vec::new(),
                },
                WorkerSpec {
                    name: "c".to_string(),
                    task: b"t".to_vec(),
                    context: Vec::new(),
                },
            ],
            2,
            0,
        )
        .expect("plan");
        assert_eq!(plan.concurrency, 2);
    }

    #[test]
    fn a_killed_worker_is_a_failed_event_not_a_completion() {
        let mut runtime = SettledRuntime::new(Outcome::Work(WorkOutcome::SupervisionFailed(
            supervise::SuperviseError::ExitedDuringCall {
                plugin: PluginId::new("eve-worker-alpha-1").expect("id"),
                id: "c-1".to_string(),
                status: Some(9),
                stderr: Vec::new(),
            },
        )));
        let first = runtime.next_event().expect_err("a killed worker fails");
        assert!(
            first.reason.contains("lost its child"),
            "the terminal reason names the supervision failure: {}",
            first.reason
        );
    }

    #[test]
    fn a_completed_worker_emits_its_reply_then_completes() {
        let mut runtime = SettledRuntime::new(Outcome::Work(WorkOutcome::Completed {
            output: b"the answer\nsecond line".to_vec(),
        }));
        assert_eq!(
            runtime.next_event().expect("output"),
            ChildEvent::Output(b"the answer\nsecond line".to_vec())
        );
        assert_eq!(
            runtime.next_event().expect("complete"),
            ChildEvent::Complete {
                summary: b"the answer".to_vec()
            }
        );
        assert!(
            runtime.next_event().is_err(),
            "a stream that ends is not a success"
        );
    }

    /// Summary caps bind bytes: multi-byte chars cannot smuggle past
    /// MAX_SUMMARY_BYTES, and the cut lands on a char boundary.
    #[test]
    fn bounded_caps_bytes_not_chars() {
        let big: String = "\u{4e2d}".repeat(200);
        assert!(big.len() > MAX_SUMMARY_BYTES);
        let cut = bounded(&big);
        assert!(cut.len() <= MAX_SUMMARY_BYTES, "byte cap holds");
        assert!(cut.is_char_boundary(cut.len()));
    }
}
