//! Headless fleet mode: many sessions under one observer.
//!
//! One [`Fleet`] owns N sessions; one [`FleetObserver`] sees them all.
//! Each session runs on its own thread with its own root dir (own
//! journal, own kernel lock — sessions never share state), a scripted
//! provider, and an echo executor. Sessions report home over an mpsc
//! channel; a session that fails to open reports [`SessionReport`]
//! with `opened: false` instead of wedging the observer.
//!
//! The workers are a **pool**, not one thread per session: the briefs
//! queue and a worker takes the next one when it finishes, so the
//! fleet's resident cost is the pool's and not the session count's.
//! That is the difference between a fleet of a hundred agents and a
//! machine that can hold a hundred agents.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, SegmentConfig};
use corelib::{BranchId, SessionId};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunReport, ToolError, ToolExecutor,
};
use pluginapi::approval::{ApprovalPolicy, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};

/// Hard cap on sessions per fleet: bounded fan-out, never implicit.
pub const MAX_SESSIONS: usize = 100;

/// Hard cap on simultaneously active workers.
pub const MAX_CONCURRENCY: usize = 64;

/// Re-exported: session outcomes ride on [`SessionReport`].
pub use looplib::RunOutcome;

/// One scripted provider step, cloned into every session.
#[derive(Debug, Clone)]
pub enum ScriptEvent {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        args: Vec<u8>,
    },
    TurnEnd,
    RunEnd,
}

/// What the fleet runs: isolated sessions, one brief each.
#[derive(Debug, Clone)]
pub struct FleetSpec {
    /// Session count, capped at [`MAX_SESSIONS`].
    pub sessions: usize,
    /// How many workers may run at once, capped at [`MAX_CONCURRENCY`].
    ///
    /// A fleet's memory is its pool's memory: sixty-four workers open
    /// at once are sixty-four agents' worth of resident bytes at the
    /// same moment, which is the thing a machine cannot hold. The
    /// briefs queue instead, and a worker takes the next one when it
    /// finishes — so the fleet's cost is the pool's cost, not the
    /// session count's.
    ///
    /// The width is a cap, not a demand: a fleet of four with a pool
    /// of eight runs four, and a pool wider than the fleet is the
    /// fleet's own width.
    pub concurrency: usize,
    /// Turn budget per session.
    pub turns_each: u32,
    /// Tool names every session commits.
    pub tools: Vec<String>,
    /// One provider script per session, in session order.
    ///
    /// A fleet is a fleet because its workers do **different** things:
    /// one brief each, so a table of the fleet shows one row per task
    /// rather than the same task N times. The count must match
    /// `sessions` — a fleet that quietly repeats a brief is a fixture
    /// pretending to be a fleet.
    pub scripts: Vec<Vec<ScriptEvent>>,
    /// The repository the fleet cultivates, when the workers are real.
    ///
    /// `None` keeps the scripted-echo workers that never touch a
    /// repository. `Some` puts each session on its own worktree —
    /// branch `wisp/<session>`, beside the repository — with an
    /// executor rooted at that tree, and merges each finished branch
    /// back. The journals stay under the fleet dir either way: the
    /// session's project is where its tools run, the session's root
    /// is where its transcript lives.
    pub project: Option<std::path::PathBuf>,
}

/// What one worker is doing, as the fleet can see it.
///
/// The vocabulary is the operator's, not the loop's: a hundred
/// workers need one word per row, and the word has to say what the
/// operator should do next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerState {
    /// The worker has not had its turn yet: the pool is full.
    ///
    /// A fleet with a pool has more briefs than workers, and a brief
    /// that has not started is not a worker that failed. The two are
    /// different rows, and a table that cannot tell them apart is a
    /// table the operator cannot act on.
    Queued,
    /// Cancellation took the brief out of the queue before it could run.
    Cancelled,
    /// The run has not finished yet.
    Running,
    /// The run stopped without delivering a completed result — out of
    /// turns, out of budget, or cancelled. The work is unfinished and
    /// unproven, so someone has to look at it.
    Verifying,
    /// A call the policy asked about went unanswered. In a headless
    /// fleet nobody answers, so the worker is left **waiting for a
    /// human** — the state the fleet table exists to show, because it
    /// is the one a person can unblock.
    WaitingForHuman,
    /// The run completed.
    Done,
    /// The session never opened, or the run broke.
    Failed,
}

impl WorkerState {
    /// The stable wire word for the state.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Cancelled => "cancelled",
            Self::Running => "running",
            Self::Verifying => "verifying",
            Self::WaitingForHuman => "waiting-for-human",
            Self::Done => "done",
            Self::Failed => "failed",
        }
    }

    /// Whether this state is the one a person can unblock.
    pub const fn needs_a_human(self) -> bool {
        matches!(self, Self::WaitingForHuman)
    }
}

/// Per-session outcome, mirroring the loop's [`RunReport`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionReport {
    pub session: String,
    pub opened: bool,
    pub outcome: Option<RunOutcome>,
    pub turns_completed: u32,
    pub calls_settled: u32,
    pub calls_failed: u32,
    pub calls_denied: u32,
    pub error: Option<String>,
}

impl SessionReport {
    /// The worker's state, as the fleet can see it.
    ///
    /// The order of the answers is the order of the operator's
    /// questions. A worker that hit a call the policy asked about is
    /// **waiting for a human** even when its turn ended: the denial
    /// is the thing that needs a person, and it outranks the run's
    /// own completion. A worker whose run stopped without delivering
    /// is **verifying** — the work is unfinished and unproven, which
    /// is not the same as broken.
    pub fn state(&self) -> WorkerState {
        if self.error.is_some() {
            return WorkerState::Failed;
        }
        if !self.opened {
            if self.outcome == Some(RunOutcome::Cancelled) {
                return WorkerState::Cancelled;
            }
            return WorkerState::Queued;
        }
        if self.calls_denied > 0 {
            return WorkerState::WaitingForHuman;
        }
        match self.outcome {
            None => WorkerState::Running,
            Some(RunOutcome::Completed) => WorkerState::Done,
            Some(_) => WorkerState::Verifying,
        }
    }

    /// Whether the fleet knows this worker's counts yet.
    ///
    /// A queued worker has done nothing and a running worker has done
    /// something the fleet cannot see, so a count of zero for either
    /// is a false zero. The counts are known once the run has an
    /// outcome, and they are known to be whatever the loop reported
    /// before it stopped when the run broke.
    pub fn counts_known(&self) -> bool {
        self.outcome.is_some() || self.error.is_some()
    }
}

/// The single observer over every fleet session.
pub struct FleetObserver {
    _private: (),
    rx: Receiver<SessionReport>,
    /// The latest report per session, in session order.
    ///
    /// A worker reports three times — queued, running, and its
    /// outcome — so the observer keeps the latest of each rather than
    /// the stream. What a caller wants is the fleet's rows, not its
    /// history.
    latest: Vec<SessionReport>,
}

impl FleetObserver {
    /// The fleet's current rows, one per session, in session order;
    /// never blocks.
    ///
    /// The rows are the fleet as it is now: a session that has not
    /// had its turn yet is **queued**, one that is running says so,
    /// and one that has finished carries its outcome. A caller that
    /// wants to know what changed can compare two polls.
    pub fn poll(&mut self) -> Vec<SessionReport> {
        while let Ok(report) = self.rx.try_recv() {
            match self
                .latest
                .iter_mut()
                .find(|row| row.session == report.session)
            {
                Some(row) => *row = report,
                None => self.latest.push(report),
            }
        }
        // Session order is numeric, not lexicographic: `s-10`
        // must follow `s-9`, not precede `s-2`. Names that are
        // not `s-<number>` keep the plain string order.
        fn session_order(left: &str, right: &str) -> std::cmp::Ordering {
            let number = |name: &str| {
                name.strip_prefix("s-")
                    .and_then(|suffix| suffix.parse::<u64>().ok())
            };
            match (number(left), number(right)) {
                (Some(a), Some(b)) => a.cmp(&b).then_with(|| left.cmp(right)),
                _ => left.cmp(right),
            }
        }
        self.latest
            .sort_by(|left, right| session_order(&left.session, &right.session));
        self.latest.clone()
    }
}

impl core::fmt::Debug for FleetObserver {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FleetObserver").finish_non_exhaustive()
    }
}

/// Join handle for the fleet's session threads.
pub struct FleetHandle {
    threads: Vec<JoinHandle<()>>,
    _private: (),
}

impl core::fmt::Debug for FleetHandle {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FleetHandle")
            .field("threads", &self.threads.len())
            .finish()
    }
}

impl FleetHandle {
    /// Joins every session thread; reports already went to the observer.
    pub fn join(self) {
        for thread in self.threads {
            let _ = thread.join();
        }
    }

    /// Whether every worker has finished.
    ///
    /// A caller that watches a fleet needs to know when the last brief
    /// is done without blocking on the join: the rows are a view of
    /// the fleet, and a view that only appears after the last worker
    /// stops is not a view of a running fleet.
    pub fn is_finished(&self) -> bool {
        self.threads.iter().all(|thread| thread.is_finished())
    }
}

#[derive(Debug)]
struct EchoExecutor;

impl ToolExecutor for EchoExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        _name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        Ok(args.to_vec())
    }
}

/// How long one worktree operation may take: add, list-inside-add,
/// and merge are all local git, so thirty seconds is a hung git
/// rather than a slow one.
const GIT_TIMEOUT: Duration = Duration::from_secs(30);

/// Executes a cultivating worker's calls against its own tree: `fs/*`
/// dispatches to the file tools scoped at the tree root, and
/// everything else is unavailable — a fleet script writes files, it
/// never executes. A brief that reaches for a shell fails its call
/// rather than running one, so the refusal is in the report.
#[derive(Debug)]
struct TreeExecutor {
    tree: PathBuf,
}

impl ToolExecutor for TreeExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        if !name.starts_with("fs/") {
            return Err(ToolError::Unavailable(
                "fleet scripts write files; execution is unavailable",
            ));
        }
        fs::dispatch(&self.tree, name, args).map_err(|error| {
            ToolError::Failed(format!("{} ({})", error.message, error.code).into_bytes())
        })
    }
}

/// What a worker runs: the echo fixture, or a tree-rooted executor
/// when the fleet cultivates a project. One type for both keeps the
/// loop's construction single — the two modes differ in policy and
/// executor, not in quota, turns, or shape.
#[derive(Debug)]
enum FleetExecutor {
    Echo(EchoExecutor),
    Tree(TreeExecutor),
}

impl ToolExecutor for FleetExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        match self {
            Self::Echo(inner) => inner.execute(ctx, name, args),
            Self::Tree(inner) => inner.execute(ctx, name, args),
        }
    }
}

/// The git the worktree side shells to: `WISP_GIT_BINARY` when it
/// names an absolute file, else the first `git` on `PATH`. The
/// worktree library takes an absolute argv and never searches, so the
/// fleet resolves it the way the supervisor does.
fn resolve_git() -> Result<PathBuf, String> {
    if let Some(value) = std::env::var_os("WISP_GIT_BINARY") {
        let path = PathBuf::from(value);
        if !path.is_absolute() {
            return Err("WISP_GIT_BINARY must be absolute".to_string());
        }
        if !path.is_file() {
            return Err(format!("git binary {} is missing", path.display()));
        }
        return Ok(path);
    }
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("git");
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err("fleet project mode needs a git binary on PATH (or WISP_GIT_BINARY)".to_string())
}

/// Where one cultivating worker's branch lives, for the landing.
struct Cultivation {
    git: PathBuf,
    tree: PathBuf,
}

/// Commits the tree's work under the fleet's own identity, when the
/// tree has any: `add -A` plus a fixed-shape message naming the
/// session. Identity rides on `-c` flags — including a signing opt
/// out, so an operator's `commit.gpgsign` never parks a headless
/// worker at a passphrase prompt — never in a config file. Returns
/// whether anything was committed: a tree the worker left clean has
/// nothing to land, so it skips the merge too. Every verb runs through
/// [`git::run_git`] with [`GIT_TIMEOUT`], so a hung git — or a
/// configured helper holding the pipes — fails the landing instead of
/// hanging the fleet, and no verb's output grows without bound.
fn commit_tree(git: &Path, tree: &Path, name: &str) -> Result<bool, String> {
    let status = git::run_git(
        git,
        tree,
        &["status", "--porcelain=v1", "--untracked-files=all"],
        GIT_TIMEOUT,
    )
    .map_err(|error| format!("git status: {}", error.message))?;
    if status.iter().all(|byte| byte.is_ascii_whitespace()) {
        return Ok(false);
    }
    let message = format!("fleet {name} work");
    for argv in [
        vec!["add", "-A"],
        vec![
            "-c",
            "user.name=fleet",
            "-c",
            "user.email=fleet@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-m",
            message.as_str(),
        ],
    ] {
        let verb = argv[argv.len() - 1].to_string();
        git::run_git(git, tree, &argv, GIT_TIMEOUT)
            .map_err(|error| format!("git {verb}: {}", error.message))?;
    }
    Ok(true)
}

/// Lands one finished branch: commits the tree's work and merges it
/// back, under the fleet's merge lock — two merges at once on the
/// main repository are the contention the worktrees exist to remove.
/// A branch that fails to land is kept, worktree and all, for the
/// supervisor to inspect.
fn land_branch(
    cultivation: &Cultivation,
    project: &Path,
    name: &str,
    merge_lock: &Mutex<()>,
) -> Result<(), String> {
    if !commit_tree(&cultivation.git, &cultivation.tree, name)? {
        return Ok(());
    }
    let _guard = merge_lock.lock().unwrap_or_else(|error| error.into_inner());
    git::worktree::merge(&cultivation.git, project, name, GIT_TIMEOUT)
        .map(|_| ())
        .map_err(|error| format!("merge: {error}"))
}

#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::TurnEnd)
    }

    fn cancel(&mut self) {}
}

#[derive(Debug)]
struct NullHandle;

impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "fleet-fixture".to_string()
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn session_catalog(tools: &[String]) -> Result<ToolCatalog, String> {
    let mut registry = Registry::new();
    let contributions: Vec<Contribution> = tools
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: name.clone(),
        })
        .collect();
    let staged = registry
        .stage(
            PluginId::new("fleet-fixture").map_err(|e| format!("plugin id: {e:?}"))?,
            contributions,
        )
        .map_err(|e| format!("stage: {e}"))?;
    let activators: Vec<Activator> = tools
        .iter()
        .map(|_| {
            let maker: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            maker
        })
        .collect();
    registry
        .activate(staged, activators)
        .map_err(|e| format!("activate: {e}"))?;
    // The catalog describes the tools the executor actually runs:
    // `fs/*` names take the file tools' own descriptors (with their
    // schemas, so a well-formed write validates), and anything else
    // keeps the fixture descriptor whose empty schema takes `{}`.
    let fs = fs::descriptors();
    let descriptors: Vec<ToolDescriptor> = tools
        .iter()
        .map(|name| {
            fs.iter()
                .find(|real| real.name == *name)
                .cloned()
                .unwrap_or_else(|| ToolDescriptor {
                    name: name.clone(),
                    description: "fleet fixture tool".to_string(),
                    params: ParamSchema::default(),
                    shaping: Default::default(),
                })
        })
        .collect();
    ToolCatalog::build(&registry, descriptors).map_err(|e| format!("catalog: {e}"))
}

fn run_one_inner(
    spec: &FleetSpec,
    root: &Path,
    name: &str,
    script: &[ScriptEvent],
    merge_lock: &Mutex<()>,
    cancel: Arc<AtomicBool>,
) -> SessionReport {
    let blank = SessionReport {
        session: name.to_string(),
        opened: false,
        outcome: None,
        turns_completed: 0,
        calls_settled: 0,
        calls_failed: 0,
        calls_denied: 0,
        error: None,
    };
    let catalog = match session_catalog(&spec.tools) {
        Ok(catalog) => catalog,
        Err(error) => {
            let mut report = blank;
            report.error = Some(error);
            return report;
        }
    };
    let events: VecDeque<ProviderEvent> = script
        .iter()
        .map(|event| match event {
            ScriptEvent::Text(text) => ProviderEvent::TextChunk(text.as_bytes().to_vec()),
            ScriptEvent::ToolCall { id, name, args } => ProviderEvent::ToolCall {
                id: id.clone(),
                name: name.clone(),
                args: args.clone(),
            },
            ScriptEvent::TurnEnd => ProviderEvent::TurnEnd,
            ScriptEvent::RunEnd => ProviderEvent::RunEnd,
        })
        .collect();
    let session_id = match SessionId::new(name) {
        Ok(id) => id,
        Err(error) => {
            let mut report = blank;
            report.error = Some(format!("session id: {error:?}"));
            return report;
        }
    };
    let branch = match BranchId::new("b") {
        Ok(id) => id,
        Err(error) => {
            let mut report = blank;
            report.error = Some(format!("branch: {error:?}"));
            return report;
        }
    };
    // What the worker runs: the echo fixture, or its own tree when
    // the fleet cultivates a project. A cultivating worker makes its
    // tree before the session opens — the tree is the session's
    // working directory, not something the session makes for itself —
    // and runs under the same armed destructive gate as every other
    // worker: the supervisor delegated these trees, so the file tools
    // the tree executor actually serves (`fs/*`) are pinned to Allow,
    // while an execution-shaped call asks nobody and is denied, which
    // leaves the worker waiting for a human instead of failing as an
    // unavailable executor call.
    let (executor, policy, cultivation) = match &spec.project {
        None => (
            FleetExecutor::Echo(EchoExecutor),
            // The destructive gate is armed, so a worker that reaches
            // for an execution-shaped tool asks first. Nobody answers
            // in a headless fleet, so the call is denied and the
            // worker is left **waiting for a human** — the state the
            // fleet table exists to show.
            ApprovalPolicy::new(PolicyRule::Allow).with_destructive_gate(true),
            None,
        ),
        Some(project) => {
            let git = match resolve_git() {
                Ok(git) => git,
                Err(error) => {
                    let mut report = blank;
                    report.error = Some(error);
                    return report;
                }
            };
            let added = match git::worktree::add(&git, project, name, GIT_TIMEOUT) {
                Ok(added) => added,
                Err(error) => {
                    let mut report = blank;
                    report.error = Some(format!("worktree: {error}"));
                    return report;
                }
            };
            let cultivation = Cultivation {
                git,
                tree: added.path.clone(),
            };
            let mut policy = ApprovalPolicy::new(PolicyRule::Allow).with_destructive_gate(true);
            for method in fs::METHODS {
                policy = policy.with_rule(method.to_string(), PolicyRule::Allow);
            }
            (
                FleetExecutor::Tree(TreeExecutor { tree: added.path }),
                policy,
                Some(cultivation),
            )
        }
    };
    let mut agent_loop = match AgentLoop::open(
        &root.join("segments"),
        session_id,
        branch,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        catalog,
        policy,
        LoopConfig {
            max_turns: spec.turns_each,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        executor,
        ScriptedProvider { events },
    ) {
        Ok(agent_loop) => agent_loop.with_shared_cancellation(cancel),
        Err(error) => {
            let mut report = blank;
            report.error = Some(format!("open: {error}"));
            return report;
        }
    };
    match agent_loop.run(0) {
        Ok(report) => {
            // A finished branch lands: only a completed run merges,
            // so an unfinished worker's branch stays where the
            // supervisor can inspect it. A landing failure reads like
            // a run failure — the work did not land — with the branch
            // and its tree kept for forensics.
            if report.outcome == Some(RunOutcome::Completed) {
                if let (Some(project), Some(cultivation)) = (&spec.project, &cultivation) {
                    if let Err(error) = land_branch(cultivation, project, name, merge_lock) {
                        let mut landed = blank;
                        landed.opened = true;
                        landed.error = Some(error);
                        return landed;
                    }
                }
            }
            to_session_report(name, report)
        }
        Err(error) => {
            let mut report = blank;
            report.opened = true;
            report.error = Some(format!("run: {error}"));
            report
        }
    }
}

fn to_session_report(name: &str, report: RunReport) -> SessionReport {
    SessionReport {
        session: name.to_string(),
        opened: true,
        outcome: report.outcome,
        turns_completed: report.turns_completed,
        calls_settled: report.calls_settled,
        calls_failed: report.calls_failed,
        calls_denied: report.calls_denied,
        error: None,
    }
}

/// Spawns the fleet: a bounded pool of workers over a queue of
/// briefs, and one observer for all of them. Session `i` is named
/// `s-{i}` under `dir` and runs its own brief — `spec.scripts[i]`.
///
/// Returns the join handle plus the observer. Reports arrive as the
/// fleet moves: every session is **queued** before the first worker
/// starts, **running** when its worker picks it up, and carries its
/// outcome when it finishes. The observer therefore sees a fleet, not
/// a set of workers that happen to be running.
pub fn spawn(dir: &Path, spec: &FleetSpec) -> Result<(FleetHandle, FleetObserver), String> {
    spawn_with_cancellation(dir, spec, Arc::default())
}

/// Spawns a fleet sharing a one-shot cancellation latch. Workers settle at
/// loop checkpoints. Briefs still in the queue get an unopened cancelled
/// outcome. Worktree setup and landing operations already underway finish
/// through their normal deadlines.
pub fn spawn_with_cancellation(
    dir: &Path,
    spec: &FleetSpec,
    cancel: Arc<AtomicBool>,
) -> Result<(FleetHandle, FleetObserver), String> {
    if spec.sessions == 0 || spec.sessions > MAX_SESSIONS {
        return Err(format!(
            "fleet sessions {} outside 1..={}",
            spec.sessions, MAX_SESSIONS
        ));
    }
    // A pool with no workers is a fleet that never runs, and a pool
    // wider than the cap is a fleet that opens more than it should.
    if spec.concurrency == 0 || spec.concurrency > MAX_CONCURRENCY {
        return Err(format!(
            "fleet concurrency {} outside 1..={}",
            spec.concurrency, MAX_CONCURRENCY
        ));
    }
    // One brief per worker: a fleet that repeats a brief is a fixture
    // pretending to be a fleet, and the table it produces would be N
    // copies of one row.
    if spec.scripts.len() != spec.sessions {
        return Err(format!(
            "fleet briefs {} do not match its {} sessions",
            spec.scripts.len(),
            spec.sessions
        ));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("fleet dir: {e}"))?;
    let (tx, rx) = mpsc::channel();
    // Every session exists as a row before any worker starts: the
    // loop opens (never creates) its journal dir, so every root is
    // created here, and a missing dir can never read as an open
    // failure mid-run.
    for index in 0..spec.sessions {
        std::fs::create_dir_all(dir.join(format!("s-{index}")))
            .map_err(|e| format!("fleet root s-{index}: {e}"))?;
    }
    // And every session is queued before any worker starts, so the
    // table is a view of the fleet rather than of the workers that
    // happen to be running.
    for index in 0..spec.sessions {
        let _ = tx.send(queued_report(&format!("s-{index}")));
    }
    // The briefs queue: the pool takes from it, and a worker that
    // finishes takes the next one. The fleet's resident cost is the
    // pool's, not the session count's.
    let briefs: Vec<(usize, Vec<ScriptEvent>)> = spec
        .scripts
        .iter()
        .enumerate()
        .map(|(index, script)| (index, script.clone()))
        .collect();
    let queue = Arc::new(Mutex::new(briefs));
    // One merge at a time on the main repository: the worktrees remove
    // the contention between workers, and this removes the contention
    // between landings.
    let merge_lock = Arc::new(Mutex::new(()));
    let workers = spec.concurrency.min(spec.sessions);
    let mut threads = Vec::with_capacity(workers);
    for worker in 0..workers {
        let spec = spec.clone();
        let tx = tx.clone();
        let queue = Arc::clone(&queue);
        let merge_lock = Arc::clone(&merge_lock);
        let worker_cancel = Arc::clone(&cancel);
        let dir = dir.to_path_buf();
        let thread = std::thread::Builder::new()
            .name(format!("fleet-{worker}"))
            .spawn(move || {
                loop {
                    let next = queue
                        .lock()
                        .unwrap_or_else(|error| error.into_inner())
                        .pop();
                    let Some((index, script)) = next else {
                        break;
                    };
                    let name = format!("s-{index}");
                    if worker_cancel.load(Ordering::SeqCst) {
                        let mut report = queued_report(&name);
                        report.outcome = Some(RunOutcome::Cancelled);
                        let _ = tx.send(report);
                        continue;
                    }
                    let root = dir.join(&name);
                    // The worker is running: the table says so
                    // before it finishes.
                    let _ = tx.send(running_report(&name));
                    let report = run_one_inner(
                        &spec,
                        &root,
                        &name,
                        &script,
                        &merge_lock,
                        Arc::clone(&worker_cancel),
                    );
                    let _ = tx.send(report);
                }
            });
        match thread {
            Ok(thread) => threads.push(thread),
            Err(error) => {
                cancel.store(true, Ordering::SeqCst);
                for thread in threads {
                    let _ = thread.join();
                }
                return Err(format!("spawn: {error}"));
            }
        }
    }
    drop(tx);
    Ok((
        FleetHandle {
            threads,
            _private: (),
        },
        FleetObserver {
            rx,
            latest: Vec::new(),
            _private: (),
        },
    ))
}

/// A session that has not had its turn yet.
///
/// The pool is full, which is not a failure and not a run: the row
/// says queued and carries no counts, because nothing has happened in
/// it to count.
fn queued_report(name: &str) -> SessionReport {
    SessionReport {
        session: name.to_string(),
        opened: false,
        outcome: None,
        turns_completed: 0,
        calls_settled: 0,
        calls_failed: 0,
        calls_denied: 0,
        error: None,
    }
}

/// A session whose worker has started and has not finished.
///
/// Its counts are the ones the fleet cannot see yet, so the row shows
/// none rather than a zero it would be inventing.
fn running_report(name: &str) -> SessionReport {
    SessionReport {
        session: name.to_string(),
        opened: true,
        outcome: None,
        turns_completed: 0,
        calls_settled: 0,
        calls_failed: 0,
        calls_denied: 0,
        error: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fresh row is queued with no counts. The integration test
    /// cannot pin this on a live fleet — worker threads start
    /// reporting the moment `spawn` returns, so the all-queued table
    /// exists only in a scheduling window — but the mapping itself
    /// is pure and pinned here, load-independent.
    #[test]
    fn a_fresh_row_is_queued_with_no_counts() {
        let report = queued_report("s-9");
        assert_eq!(report.state(), WorkerState::Queued);
        assert!(
            !report.counts_known(),
            "a row that has not run has no counts to report"
        );
    }
}
