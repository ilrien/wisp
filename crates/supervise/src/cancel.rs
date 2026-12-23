//! Structured cancellation and escalation (EVE-17): stop admissions,
//! signal started work, settle unstarted requests, drain against a
//! deadline, and terminate what remains — with exactly one outcome per
//! unit and durable outcome-unknown for started work whose effects can
//! no longer be observed.
//!
//! The session owns admission state (queue, in-flight, outcomes) and
//! shares the [`Supervisor`] behind a mutex. `cancel` takes that lock
//! only for the best-effort sweep (and skips it when contended):
//! signal and terminate go through pre-distributed [`ChildControl`]
//! clones cached at admit time, so a worker blocked inside a long call
//! cannot stall cancellation. `admit` briefly takes the supervisor lock
//! (it can queue behind an in-progress call; admissions are rare and
//! never on the cancel path), and `run_claimed` holds it for the call
//! duration — inherent to `Supervisor::call` itself.
//!
//! Lock order is absolute: session state first, then supervisor, never
//! the reverse. Cancel holds session state only to snapshot or steal
//! entries, never across notification, drain polling, or kills.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use corelib::ids::PluginId;

use crate::{CallFailure, ChildControl, SuperviseError, Supervisor};

/// Notification name carried on the cooperative cancel signal.
pub const CANCEL_EVENT: &str = "eve/cancel";
/// JSON-RPC server-error code a cooperative plugin answers with.
pub const CANCELLED_CODE: i32 = -32_000;
/// Drain poll step: production-only pacing, never test timing.
const DRAIN_POLL_STEP: Duration = Duration::from_millis(1);

/// Session-scoped work handle: `w-{n}`, allocated densely from 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct WorkId(u64);

impl WorkId {
    fn first() -> Self {
        Self(1)
    }

    fn next(&self) -> Self {
        Self(self.0.saturating_add(1))
    }
}

impl fmt::Display for WorkId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "w-{}", self.0)
    }
}

/// Exactly one of these is recorded per admitted unit, either by the
/// worker that ran it or by the cancel that stole it mid-flight.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkOutcome {
    /// The plugin settled the call normally.
    Completed { output: Vec<u8> },
    /// The plugin answered with an error (including cooperative
    /// cancellation: code [`CANCELLED_CODE`]).
    Failed(CallFailure),
    /// The child died on its own mid-call; EVE-16 exit status carried.
    SupervisionFailed(SuperviseError),
    /// Never dispatched: settled by cancel out of the queue, so its
    /// effects are known-absent, never unknown.
    CancelledBeforeStart,
    /// Started but killed (or lost) past the drain: effects
    /// unobservable by construction. The owner must persist this with
    /// `abandon_unknown` + `settle_unknown`; `status` is the reaped
    /// exit code when the kill produced one.
    UnknownAfterCancel { status: Option<i32> },
}

/// Cancel-time refusal with plugin provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CancelError {
    /// Admissions closed by an earlier cancel.
    AdmissionClosed,
    /// No such supervised child to attach work to.
    UnknownPlugin { plugin: PluginId },
}

impl fmt::Display for CancelError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AdmissionClosed => write!(f, "cancel session: admissions closed"),
            Self::UnknownPlugin { plugin } => {
                write!(f, "cancel session: unknown plugin {plugin}")
            }
        }
    }
}

impl std::error::Error for CancelError {}

/// What one `cancel` pass did, in ladder order.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CancelReport {
    /// Queued units settled without ever touching a child.
    pub settled_unstarted: usize,
    /// In-flight units whose child accepted the cooperative signal.
    pub signalled: Vec<WorkId>,
    /// In-flight units whose signal was skipped (contended/closed
    /// pipe): they went straight to the drain/escalate path.
    pub signal_failed: Vec<WorkId>,
    /// In-flight units that completed during the drain (worker
    /// outcomes stand; cancel stole nothing from them).
    pub drained: usize,
    /// In-flight units past the drain: killed, reaped, and recorded
    /// unknown, with the reaped status per unit.
    pub terminated: Vec<(WorkId, Option<i32>)>,
}

impl CancelReport {
    fn empty() -> Self {
        Self::default()
    }

    /// Every started unit left the in-flight set with an outcome.
    pub fn fully_settled(&self, in_flight_before: usize) -> bool {
        self.drained + self.terminated.len() == in_flight_before
    }
}

#[derive(Debug)]
struct QueuedUnit {
    work: WorkId,
    plugin: PluginId,
    method: String,
    params: Vec<u8>,
    control: ChildControl,
}

/// A unit checked out by a worker: carry it to
/// [`CancelSession::run_claimed`] to execute and record exactly one
/// outcome. The work id and plugin are visible for logging; the
/// method, params, and child control stay session-private.
#[derive(Debug, Clone)]
pub struct ClaimedUnit {
    work: WorkId,
    plugin: PluginId,
    method: String,
    params: Vec<u8>,
    control: ChildControl,
}

impl ClaimedUnit {
    pub fn work(&self) -> WorkId {
        self.work
    }

    pub fn plugin(&self) -> &PluginId {
        &self.plugin
    }
}

#[derive(Debug)]
struct SessionState {
    next_work: WorkId,
    admissions_open: bool,
    queue: VecDeque<QueuedUnit>,
    in_flight: BTreeMap<WorkId, ClaimedUnit>,
    outcomes: BTreeMap<WorkId, WorkOutcome>,
}

/// Structured-cancellation session over supervised children. `Clone`
/// shares the session (one `Arc`); `Send + Sync` so workers run on
/// plain threads while cancel drives from another.
#[derive(Debug, Clone)]
pub struct CancelSession {
    state: Arc<Mutex<SessionState>>,
    supervisor: Arc<Mutex<Supervisor>>,
}

impl CancelSession {
    /// Takes ownership of the supervisor; reach it afterwards through
    /// [`CancelSession::supervisor`] for shutdown and assertions.
    pub fn new(supervisor: Supervisor) -> Self {
        Self {
            state: Arc::new(Mutex::new(SessionState {
                next_work: WorkId::first(),
                admissions_open: true,
                queue: VecDeque::new(),
                in_flight: BTreeMap::new(),
                outcomes: BTreeMap::new(),
            })),
            supervisor: Arc::new(Mutex::new(supervisor)),
        }
    }

    pub fn supervisor(&self) -> &Arc<Mutex<Supervisor>> {
        &self.supervisor
    }

    fn lock_state(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Admits one unit of work against a running child, caching its
    /// control for lock-free signal/terminate later. Refuses unknown
    /// plugins and post-cancel admissions loudly.
    pub fn admit(
        &self,
        plugin: PluginId,
        method: String,
        params: Vec<u8>,
    ) -> Result<WorkId, CancelError> {
        let mut state = self.lock_state();
        if !state.admissions_open {
            return Err(CancelError::AdmissionClosed);
        }
        // State first, supervisor second: the documented order.
        let control = self
            .supervisor
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .control_for(&plugin)
            .ok_or(CancelError::UnknownPlugin { plugin })?;
        let work = state.next_work;
        state.next_work = work.next();
        state.queue.push_back(QueuedUnit {
            work,
            plugin: control.plugin().clone(),
            method,
            params,
            control,
        });
        Ok(work)
    }

    /// Claims the oldest queued unit for a worker: the queue-to-flight
    /// move is one atomic step under the state lock.
    pub fn claim(&self) -> Option<ClaimedUnit> {
        let mut state = self.lock_state();
        let queued = state.queue.pop_front()?;
        let claimed = ClaimedUnit {
            work: queued.work,
            plugin: queued.plugin,
            method: queued.method,
            params: queued.params,
            control: queued.control,
        };
        state.in_flight.insert(claimed.work, claimed.clone());
        Some(claimed)
    }

    /// Runs a claimed unit to completion through the supervisor (no
    /// session locks held during the call) and records the outcome —
    /// unless cancel stole the in-flight entry first, in which case
    /// the recorded unknown stands and is returned. Either way the
    /// session holds exactly one outcome per unit afterwards. The unit
    /// moves by value: a claimed unit runs once; a second run would
    /// re-execute the child call while the first outcome stands.
    pub fn run_claimed(&self, unit: ClaimedUnit, deadline: Duration) -> WorkOutcome {
        let outcome = match self
            .supervisor
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .call(&unit.plugin, &unit.method, &unit.params, deadline)
        {
            Ok(Ok(output)) => WorkOutcome::Completed { output },
            Ok(Err(failure)) => WorkOutcome::Failed(failure),
            Err(error) => WorkOutcome::SupervisionFailed(error),
        };
        let mut state = self.lock_state();
        if state.in_flight.remove(&unit.work).is_some() {
            state.outcomes.insert(unit.work, outcome.clone());
            outcome
        } else {
            // Stolen by cancel mid-call: the unknown stands.
            state
                .outcomes
                .get(&unit.work)
                .cloned()
                .unwrap_or(WorkOutcome::CancelledBeforeStart)
        }
    }

    /// Recorded outcome for a settled unit, if any.
    pub fn outcome(&self, work: WorkId) -> Option<WorkOutcome> {
        self.lock_state().outcomes.get(&work).cloned()
    }

    /// Current `(queued, in-flight)` depth for assertions and drain math.
    pub fn pending(&self) -> (usize, usize) {
        let state = self.lock_state();
        (state.queue.len(), state.in_flight.len())
    }

    /// Runs the cancel ladder: close admissions, settle unstarted,
    /// signal started, drain to `drain_deadline`, terminate leftovers
    /// as outcome-unknown, then sweep cooperative exits. Never takes
    /// the supervisor lock except for the best-effort sweep; all
    /// signal/terminate work uses cached controls. Idempotent: a
    /// second call with nothing pending reports all-empty.
    pub fn cancel(&self, drain_deadline: Duration) -> CancelReport {
        let mut report = CancelReport::empty();
        // Ladder steps 1+2: close admissions and settle the queue
        // under one lock hold; snapshot the in-flight set (with
        // their cached controls) for lock-free signaling below.
        let in_flight: Vec<(WorkId, ChildControl)> = {
            let mut state = self.lock_state();
            state.admissions_open = false;
            while let Some(queued) = state.queue.pop_front() {
                state
                    .outcomes
                    .insert(queued.work, WorkOutcome::CancelledBeforeStart);
                report.settled_unstarted += 1;
            }
            state
                .in_flight
                .iter()
                .map(|(work, unit)| (*work, unit.control.clone()))
                .collect()
        };

        // Ladder step 3: signal started work without holding any lock.
        for (work, control) in &in_flight {
            if control.try_notify(CANCEL_EVENT, work.to_string().as_bytes()) {
                report.signalled.push(*work);
            } else {
                report.signal_failed.push(*work);
            }
        }

        // Ladder step 4: drain to the deadline. Workers record their
        // own outcomes; cancel only polls the in-flight set.
        let in_flight_before = in_flight.len();
        let started = Instant::now();
        loop {
            if self.lock_state().in_flight.is_empty() {
                break;
            }
            if started.elapsed() >= drain_deadline {
                break;
            }
            std::thread::sleep(DRAIN_POLL_STEP);
        }
        report.drained = in_flight_before.saturating_sub(self.lock_state().in_flight.len());

        // Ladder step 5: steal whatever is left and record unknown
        // atomically, then kill outside the lock. The steal and the
        // placeholder share one hold so a worker returning in between
        // can never observe a stolen-but-unrecorded unit; the kill
        // status fills the placeholder in afterwards. A late worker
        // return is discarded, never double-recorded.
        let leftovers: Vec<(WorkId, ChildControl)> = {
            let mut state = self.lock_state();
            let stolen: Vec<(WorkId, ChildControl)> = state
                .in_flight
                .iter()
                .map(|(work, unit)| (*work, unit.control.clone()))
                .collect();
            stolen
                .into_iter()
                .filter_map(|(work, control)| {
                    state.in_flight.remove(&work).map(|_| {
                        state
                            .outcomes
                            .insert(work, WorkOutcome::UnknownAfterCancel { status: None });
                        (work, control)
                    })
                })
                .collect()
        };
        for (work, control) in leftovers {
            let status = control.terminate();
            let mut state = self.lock_state();
            if matches!(
                state.outcomes.get(&work),
                Some(WorkOutcome::UnknownAfterCancel { .. })
            ) {
                state
                    .outcomes
                    .insert(work, WorkOutcome::UnknownAfterCancel { status });
            }
            report.terminated.push((work, status));
        }

        // Tidy cooperative exits (children that settled and exited on
        // the signal): best-effort, never blocking on workers.
        if let Ok(mut supervisor) = self.supervisor.try_lock() {
            supervisor.sweep_exited();
        }
        report
    }
}

impl Drop for CancelSession {
    /// Best-effort backstop: close admissions, settle the queue, and
    /// terminate in-flight leftovers as unknown. Prefer explicit
    /// [`CancelSession::cancel`] (drain + sweep) followed by
    /// `shutdown_all`; this never blocks on the supervisor.
    fn drop(&mut self) {
        // Only the last clone runs the backstop.
        if Arc::strong_count(&self.state) != 1 {
            return;
        }
        let leftovers: Vec<(WorkId, ChildControl)> = {
            let mut state = self.lock_state();
            state.admissions_open = false;
            while let Some(queued) = state.queue.pop_front() {
                state
                    .outcomes
                    .entry(queued.work)
                    .or_insert(WorkOutcome::CancelledBeforeStart);
            }
            state
                .in_flight
                .iter()
                .map(|(work, unit)| (*work, unit.control.clone()))
                .collect::<Vec<_>>()
                .into_iter()
                .map(|(work, control)| {
                    state.in_flight.remove(&work);
                    (work, control)
                })
                .collect()
        };
        for (work, control) in leftovers {
            let status = control.terminate();
            self.lock_state()
                .outcomes
                .entry(work)
                .or_insert(WorkOutcome::UnknownAfterCancel { status });
        }
    }
}
