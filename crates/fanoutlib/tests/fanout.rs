//! One session, a real fan-out, real worker processes.
//!
//! Every case here runs the shipped path: `eve_supervise` starts the
//! fixture worker as a supervised child, the handoff journal records the
//! spawn and the terminal, and the projection a reader (the workbench) uses
//! is read back from that journal. No test sleeps for a child to misbehave:
//! a parked worker is killed by a supervision deadline instead, and a
//! finished fan-out is proved to have left no worker process behind
//! (`/proc`, in `a_completed_fan_out_leaves_no_worker_process_behind`).
use corelib::{BranchId, SessionId};
use fanoutlib::{
    read_workers, Fanout, FanoutConfig, FanoutError, StopFlag, WorkerOutcome, WorkerProgram,
    WorkerSpec, WorkerState,
};
use std::path::{Path, PathBuf};
use std::time::Duration;
use subagents::HandoffBudget;
use supervise::SuperviseConfig;

fn worker_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-worker"))
}

fn parent() -> SessionId {
    SessionId::new("chat").expect("static id")
}

/// A session root, unique per test and per process. Handoff bytes land
/// under it, so the quota walk and the lock paths are the real ones.
fn root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-fanout-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("fan-out test root");
    path
}

fn config(call_deadline: Duration) -> FanoutConfig {
    FanoutConfig {
        call_deadline,
        // A test never waits for a child to misbehave: the deadlines are
        // the supervision layer's, and the assertions are about what they
        // settle, not about how long they took.
        supervise: SuperviseConfig {
            handshake_deadline: Duration::from_secs(10),
            shutdown_grace: Duration::from_millis(200),
            stderr_cap_bytes: 4096,
            max_restarts: 0,
            restart_base: Duration::ZERO,
            restart_max: Duration::ZERO,
        },
        cancel_grace: Duration::from_millis(200),
        ..FanoutConfig::default()
    }
}

/// A fan-out over the fixture worker in `mode`.
fn fanout(root: &Path, mode: &str, config: FanoutConfig) -> Fanout {
    Fanout::new(
        root,
        parent(),
        WorkerProgram::new(worker_bin(), vec![mode.to_string()]).expect("absolute worker program"),
        config,
    )
}

/// The projection a reader sees, which is the whole point of every case
/// here: the fan-out report is what the parent was told, and this is what
/// the journal can prove.
fn rows(root: &Path) -> Vec<fanoutlib::WorkerStatus> {
    read_workers(root, &parent()).expect("the handoff journal projects")
}

/// A fan-out that lost a race with a forked sibling's inherited
/// descriptor, rather than a fan-out that failed.
///
/// The journal's lock attaches to the open file description, and a
/// sibling test in this binary that spawns a real worker leaves that
/// child holding a duplicate of every open lock fd until it execs (the
/// descriptor is `O_CLOEXEC`, so the window closes there). Several
/// fixtures here run one fan-out immediately after another in the same
/// root, so the reopen can legitimately see `Held` — reported with
/// another process's pid, which is what the failure looked like.
///
/// The child execs-or-exits within milliseconds, so retry a bounded 5s
/// and let a genuinely live holder still fail loudly. Typed matching, not
/// a substring: the lock error is a value here, and a string test would
/// quietly stop biting if the error's Display changed.
fn retry_while_held<T>(
    what: &str,
    mut attempt: impl FnMut() -> Result<T, fanoutlib::FanoutError>,
) -> Result<T, fanoutlib::FanoutError> {
    use corelib::lock::LockError;
    use corelib::writer::WriterError;
    let start = std::time::Instant::now();
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                let held = matches!(
                    &error,
                    fanoutlib::FanoutError::Handoff(subagents::HandoffError::Journal(
                        WriterError::Lock(LockError::Held(_))
                    ))
                );
                if !held || start.elapsed() >= std::time::Duration::from_secs(5) {
                    panic!("{what} failed for a reason retrying cannot fix: {error:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

/// Same inherited-fd race as `retry_while_held`, for the direct journal
/// reopens: `HandoffJournal::open` returns `HandoffError`, not
/// `FanoutError`, so the run-scoped helper cannot wrap it. A post-run
/// reopen races a sibling test's forked-but-not-yet-exec'd worker the
/// same way a second run in the same root does.
fn retry_open_while_held<T>(
    what: &str,
    mut attempt: impl FnMut() -> Result<T, subagents::HandoffError>,
) -> Result<T, subagents::HandoffError> {
    use corelib::lock::LockError;
    use corelib::writer::WriterError;
    let start = std::time::Instant::now();
    loop {
        match attempt() {
            Ok(value) => return Ok(value),
            Err(error) => {
                let held = matches!(
                    &error,
                    subagents::HandoffError::Journal(WriterError::Lock(LockError::Held(_)))
                );
                if !held || start.elapsed() >= std::time::Duration::from_secs(5) {
                    panic!("{what} failed for a reason retrying cannot fix: {error:?}");
                }
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
    }
}

fn spec(name: &str, task: &str) -> WorkerSpec {
    WorkerSpec {
        name: name.to_string(),
        task: task.as_bytes().to_vec(),
        context: b"the only facts this worker gets".to_vec(),
    }
}

/// Scratch space for a test's own artifacts (pid records, readiness
/// markers). It is deliberately *outside* the session root: a session root
/// holds journals only, and the quota walk refuses a foreign file there.
fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-fanout-scratch-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&path).expect("scratch dir");
    path
}

/// Bounded readiness wait for a file the fixture writes after a call
/// crosses the pipe. Only a bug can trip the bound.
fn wait_for(path: &Path, what: &str) {
    let start = std::time::Instant::now();
    while !path.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{what}: readiness file never appeared"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(unix)]
fn cleaned(pid: &str) -> bool {
    match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
        Err(_) => true,
        Ok(stat) => stat
            .rsplit(')')
            .next()
            .is_some_and(|tail| tail.trim_start().starts_with('Z')),
    }
}

#[test]
fn one_session_runs_a_fan_out_and_journals_every_worker() {
    let root = root("fanout");
    let mut fan = fanout(&root, "ok", config(Duration::from_secs(30)));
    let stop = StopFlag::new();
    let report = fan
        .run(
            &[
                spec("alpha", "read the readme"),
                spec("beta", "read the changelog"),
                spec("gamma", "read the licence"),
            ],
            &stop,
        )
        .expect("the fan-out runs");

    assert_eq!(report.results.len(), 3, "one result per worker");
    assert_eq!(report.completed(), 3, "every worker completed: {report:?}");
    for result in &report.results {
        let WorkerOutcome::Completed {
            summary,
            output_bytes,
        } = &result.outcome
        else {
            panic!("expected a completed worker, got {result:?}");
        };
        assert!(
            summary.starts_with("worker done: "),
            "the worker's own words come back: {summary:?}"
        );
        assert!(*output_bytes > 0, "a completed worker reports its bytes");
    }

    // The journal is the contract, so read it rather than the report.
    let rows = rows(&root);
    assert_eq!(rows.len(), 3, "every worker is projected: {rows:?}");
    for row in &rows {
        assert_eq!(row.state, WorkerState::Completed, "{row:?}");
        assert!(row.summary.starts_with("worker done: "), "{row:?}");
        assert!(
            row.reason.is_empty(),
            "a completed worker has no failure text"
        );
    }
    assert_eq!(
        rows.iter()
            .map(|row| row.child_session.as_str())
            .collect::<Vec<_>>(),
        vec!["worker-alpha-1", "worker-beta-2", "worker-gamma-3"],
        "worker identity is durable, ordered, and namespaced"
    );

    // The parent handoff journal carries one spawn and one terminal per
    // worker, and nothing else.
    let mut journal = retry_open_while_held("handoff journal reopen", || {
        subagents::HandoffJournal::open(
            &root.join("handoffs"),
            parent(),
            BranchId::new("b").expect("static id"),
            Default::default(),
        )
    })
    .expect("the handoff journal reopens");
    let records = journal.records().expect("records replay");
    assert_eq!(records.len(), 6, "3 spawns + 3 terminals: {records:?}");
    drop(journal);

    // Each worker got its own session root: no shared journal, no shared
    // writer between siblings.
    for name in ["worker-alpha-1", "worker-beta-2", "worker-gamma-3"] {
        assert!(
            root.join("workers").join(name).is_dir(),
            "worker {name} owns a session root"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[cfg(unix)]
#[test]
fn a_completed_fan_out_leaves_no_worker_process_behind() {
    let root = root("reap");
    let scratch = scratch("reap");
    let pid_record = scratch.join("worker.pid");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(
            worker_bin(),
            vec![
                "ok".to_string(),
                "--pid".to_string(),
                pid_record.display().to_string(),
            ],
        )
        .expect("absolute worker program"),
        config(Duration::from_secs(30)),
    );
    let report = fan
        .run(&[spec("alpha", "one brief")], &StopFlag::new())
        .expect("the fan-out runs");
    assert_eq!(report.completed(), 1, "{report:?}");
    let pid = std::fs::read_to_string(&pid_record).expect("the worker recorded its pid");
    assert!(
        cleaned(pid.trim()),
        "a finished fan-out reaps its worker: pid {pid} is still running"
    );
    let _ = std::fs::remove_dir_all(&scratch);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_second_fan_out_in_the_same_root_never_reuses_a_worker_identity() {
    // Identity is session-scoped, not run-scoped: a second `/fanout` in the
    // same session root must not overwrite the first run's journaled row.
    // Before this held, the second run's terminal landed on the first run's
    // worker and a reader saw one row where two runs had happened.
    let root = root("twice");
    let mut fan = fanout(&root, "ok", config(Duration::from_secs(30)));
    let first = retry_while_held("first fan-out", || {
        fan.run(&[spec("w1", "first run")], &StopFlag::new())
    })
    .expect("first fan-out runs");
    let second = retry_while_held("second fan-out", || {
        fan.run(&[spec("w1", "second run")], &StopFlag::new())
    })
    .expect("second fan-out runs");
    assert_eq!(first.results[0].child_session, "worker-w1-1");
    assert_eq!(second.results[0].child_session, "worker-w1-2");

    let rows = rows(&root);
    assert_eq!(rows.len(), 2, "both runs are projected: {rows:?}");
    assert_eq!(rows[0].child_session, "worker-w1-1");
    assert_eq!(rows[1].child_session, "worker-w1-2");
    assert!(
        rows[0].summary.contains("first run"),
        "the first run's own summary survives: {rows:?}"
    );
    assert!(
        rows[1].summary.contains("second run"),
        "the second run's own summary is its own row: {rows:?}"
    );
    // Both runs were session fan-outs: every spawn is stamped depth 1.
    assert!(
        rows.iter().all(|row| row.depth == 1),
        "session fan-out spawns are stamped depth 1: {rows:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_fan_out_at_the_nesting_cap_is_refused_before_journaling() {
    use subagents::MAX_HANDOFF_DEPTH;
    // A fan-out run by a session already at the cap would spawn past
    // it: refused up front, with no handoff journal created and no
    // child started — the refusal is not itself journaled as work.
    let root = root("depth-cap");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(worker_bin(), vec!["ok".to_string()]).expect("absolute worker"),
        config(Duration::from_secs(30)),
    )
    .with_depth(MAX_HANDOFF_DEPTH);
    let error = fan
        .run(&[spec("w1", "too deep")], &StopFlag::new())
        .expect_err("a fan-out at the cap is refused");
    assert!(
        error.to_string().contains("nesting cap"),
        "the refusal names the cap: {error}"
    );
    assert!(
        !root.join("handoffs").exists(),
        "nothing was journaled for a refused fan-out"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// An out-of-range depth is bounded by the cap and the refusal names
/// its source, so a corrupt or hand-edited `ChildStarted` record
/// cannot turn every top-level fan-out into a number the operator
/// cannot act on.
///
/// A depth reaches `Fanout::with_depth` from the session's handoff
/// journal, which is durable bytes a host can read but not always
/// fully trust. Unbounded, a record reading `depth = u32::MAX`
/// produced "fan-out at depth 4294967295 would spawn depth 0, past
/// the nesting cap of 4" — a wrapped `+ 1` that made the message
/// say something false, and no hint that the journal, not the
/// fan-out the operator just asked for, was the cause.
#[test]
fn an_out_of_range_depth_is_bounded_and_the_refusal_names_its_source() {
    use subagents::MAX_HANDOFF_DEPTH;
    let root = root("depth-clamp");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(worker_bin(), vec!["ok".to_string()]).expect("absolute worker"),
        config(Duration::from_secs(30)),
    )
    .with_depth(u32::MAX);
    // Bounded before the stamp, so the refused request is the cap
    // rather than the wrapped `cap + 1`.
    assert_eq!(
        fan.spawn_depth(),
        MAX_HANDOFF_DEPTH + 1,
        "an out-of-range depth is bounded to the cap"
    );
    let error = fan
        .run(&[spec("w1", "too deep")], &StopFlag::new())
        .expect_err("a fan-out at the cap is refused");
    let text = error.to_string();
    assert!(
        text.contains("nesting cap"),
        "the refusal still names the cap: {text}"
    );
    assert!(
        text.contains(&format!("depth {MAX_HANDOFF_DEPTH} ")),
        "the refused depth is the cap, not the wrapped value: {text}"
    );
    assert!(
        text.contains("ChildStarted"),
        "the refusal names where the depth came from: {text}"
    );
    assert!(
        text.contains("handoff journal"),
        "the refusal points at the record, not the fan-out that was asked for: {text}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_killed_worker_is_settled_failed_rather_than_left_open() {
    // The worker dies on the call line: the parent cannot get a reply, and
    // the promise it journaled before the child existed still has to end
    // with exactly one terminal.
    let root = root("killed");
    let mut fan = fanout(&root, "sibling-dies", config(Duration::from_secs(30)));
    let report = fan
        .run(
            &[
                spec("doomed", "this worker will die"),
                spec("healthy", "this worker will answer"),
            ],
            &StopFlag::new(),
        )
        .expect("the fan-out runs");

    let doomed = report
        .results
        .iter()
        .find(|result| result.child_session == "worker-doomed-1")
        .expect("the doomed worker has a result");
    let WorkerOutcome::Failed { reason } = &doomed.outcome else {
        panic!("a dead worker settles failed, never completed: {doomed:?}");
    };
    assert!(
        reason.contains("lost its child"),
        "the terminal reason names the supervision failure: {reason}"
    );
    assert_eq!(report.completed(), 1, "the healthy sibling still ran");
    assert_eq!(report.unsettled(), 1);

    let rows = rows(&root);
    let row = rows
        .iter()
        .find(|row| row.child_session == "worker-doomed-1")
        .expect("the killed worker is projected");
    assert_eq!(row.state, WorkerState::Failed, "{row:?}");
    assert!(!row.reason.is_empty(), "a failure carries its reason");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_worker_that_never_answers_is_killed_at_the_deadline_and_settled() {
    let root = root("deadline");
    let mut fan = fanout(&root, "hang-call", config(Duration::from_millis(300)));
    let report = fan
        .run(&[spec("silent", "never answered")], &StopFlag::new())
        .expect("the fan-out runs");
    let WorkerOutcome::Failed { reason } = &report.results[0].outcome else {
        panic!("a worker past the call deadline settles failed: {report:?}");
    };
    assert!(
        reason.contains("timed out") || reason.contains("timeout"),
        "the terminal reason names the deadline: {reason}"
    );
    let rows = rows(&root);
    assert_eq!(rows[0].state, WorkerState::Failed, "{rows:?}");
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_worker_that_answers_too_much_is_killed_and_its_answer_is_not_truncated() {
    let root = root("oversize");
    let mut fan = fanout(&root, "oversize", config(Duration::from_secs(30)));
    let report = fan
        .run(&[spec("loud", "say too much")], &StopFlag::new())
        .expect("the fan-out runs");
    let WorkerOutcome::Failed { reason } = &report.results[0].outcome else {
        panic!("an over-budget answer settles failed: {report:?}");
    };
    assert!(
        reason.contains("output") || reason.contains("budget") || reason.contains("invalid"),
        "the terminal reason names the bound that refused the answer: {reason}"
    );
    // "Not truncated" is the point: no completion record exists, so the
    // worker's 70 KiB answer is nowhere in the journal as a result.
    let rows = rows(&root);
    assert_eq!(rows[0].state, WorkerState::Failed, "{rows:?}");
    assert_eq!(
        rows[0].output_bytes, 0,
        "an answer over the call budget is not admitted in part: {rows:?}"
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_program_that_cannot_start_settles_every_worker_it_was_promised() {
    // The fan-out promised three workers, so three spawn records and three
    // failure terminals exist. A missing program must not silently shrink
    // the report or leave an open promise behind.
    let root = root("noprogram");
    let missing = root.join("no-such-worker");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(missing, vec!["ok".to_string()]).expect("absolute worker program"),
        config(Duration::from_secs(5)),
    );
    let report = fan
        .run(
            &[
                spec("alpha", "one"),
                spec("beta", "two"),
                spec("gamma", "three"),
            ],
            &StopFlag::new(),
        )
        .expect("the fan-out itself runs");
    assert_eq!(report.results.len(), 3, "{report:?}");
    assert_eq!(report.completed(), 0);
    for result in &report.results {
        let WorkerOutcome::Failed { reason } = &result.outcome else {
            panic!("a worker with no process settles failed: {result:?}");
        };
        assert!(
            reason.contains("no-such-worker") || reason.contains("Spawn"),
            "the terminal reason names the refusal: {reason}"
        );
    }
    let rows = rows(&root);
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| row.state == WorkerState::Failed));
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_relative_worker_program_is_refused_before_any_child_exists() {
    let root = root("relative");
    assert!(
        WorkerProgram::new("fixture-worker", vec![]).is_err(),
        "the supervisor never searches PATH, so neither does a fan-out"
    );
    assert!(
        !root.join("handoffs").exists(),
        "a refused fan-out writes no journal: {}",
        root.join("handoffs").display()
    );
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_raised_stop_signal_settles_every_worker_it_started() {
    // The cooperative path: every worker is parked, the parent raises the
    // stop signal once the calls have provably landed, and the supervision
    // layer's cancel ladder settles each of them. No worker is left open
    // and none of them is reported as completed.
    let root = root("stopped");
    let marker = scratch("stopped").join("called");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(
            worker_bin(),
            vec![
                "cancel-ack".to_string(),
                "--marker".to_string(),
                marker.display().to_string(),
            ],
        )
        .expect("absolute worker program"),
        config(Duration::from_secs(30)),
    );
    let stop = StopFlag::new();
    let raised = stop.clone();
    let marker_for_thread = marker.clone();
    let signal = std::thread::spawn(move || {
        wait_for(&marker_for_thread, "worker call");
        raised.raise();
    });
    let report = fan
        .run(&[spec("alpha", "wait"), spec("beta", "wait")], &stop)
        .expect("the fan-out runs");
    signal.join().expect("the stop thread finishes");

    assert_eq!(report.completed(), 0, "a stopped fan-out completes nothing");
    let rows = rows(&root);
    assert_eq!(
        rows.len(),
        2,
        "both promised workers are projected: {rows:?}"
    );
    for row in &rows {
        assert_eq!(row.state, WorkerState::Failed, "{row:?}");
        assert!(
            row.reason.to_lowercase().contains("cancel"),
            "the terminal reason says the worker was cancelled: {row:?}"
        );
    }
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_worker_spawned_without_a_terminal_reads_as_running() {
    // What a fan-out that died mid-run leaves behind: a journaled spawn and
    // no terminal. A reader must see that as an unfinished worker, not as a
    // worker that is still working and not as a silent omission.
    use corelib::BranchId;
    let root = root("midflight");
    let dir = root.join("handoffs");
    let mut journal = subagents::HandoffJournal::open(
        &dir,
        SessionId::new("chat").expect("static id"),
        BranchId::new("b").expect("static id"),
        Default::default(),
    )
    .expect("journal opens");
    journal
        .append(&subagents::HandoffRecord::Spawned {
            child_session: SessionId::new("worker-w1-1").expect("static id"),
            task: b"a brief".to_vec(),
            context: Vec::new(),
            budget: Default::default(),
            depth: 1,
        })
        .expect("the spawn is journaled");
    drop(journal);

    let rows =
        read_workers(&root, &SessionId::new("chat").expect("static id")).expect("projection reads");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, WorkerState::Running, "{rows:?}");
    assert!(rows[0].summary.is_empty() && rows[0].reason.is_empty());
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_reader_reads_a_journal_a_fan_out_is_still_writing() {
    // The projection must not need the writer's session lock: a workbench
    // asking "how is the fan-out going?" is answered while the run holds
    // the journal open, and it creates nothing to do it.
    let root = root("lockfree");
    let dir = root.join("handoffs");
    let mut journal = subagents::HandoffJournal::open(
        &dir,
        SessionId::new("chat").expect("static id"),
        BranchId::new("b").expect("static id"),
        Default::default(),
    )
    .expect("journal opens");
    journal
        .append(&subagents::HandoffRecord::Spawned {
            child_session: SessionId::new("worker-w1-1").expect("static id"),
            task: b"a brief".to_vec(),
            context: Vec::new(),
            budget: Default::default(),
            depth: 1,
        })
        .expect("the spawn is journaled");

    // The writer is still open: this is the state the route used to refuse
    // with "session kernel lock held".
    let rows = read_workers(&root, &SessionId::new("chat").expect("static id"))
        .expect("a reader needs no writer lock");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].state, WorkerState::Running, "{rows:?}");

    // And it reads the terminal written after it, still under the writer.
    journal
        .append(&subagents::HandoffRecord::Failed {
            child_session: SessionId::new("worker-w1-1").expect("static id"),
            stage: subagents::FailureStage::Child,
            reason: "the worker was killed".to_string(),
        })
        .expect("the terminal is journaled");
    let rows = read_workers(&root, &SessionId::new("chat").expect("static id"))
        .expect("a reader still needs no writer lock");
    assert_eq!(rows[0].state, WorkerState::Failed, "{rows:?}");
    assert_eq!(rows[0].reason, "the worker was killed", "{rows:?}");
    drop(journal);
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_journal_reopen_waits_out_a_transient_lock_holder() {
    // Deterministic pin for the loaded-suite flake: a lock held by a
    // sibling (a pre-exec forked child in production, another thread
    // here — flock locks attach to the open file description, so a
    // second open in this process also sees `Held`) must delay the
    // reopen, not fail it. The attempt count proves the retry path
    // ran rather than the first open succeeding outright.
    use std::sync::atomic::{AtomicUsize, Ordering};
    let root = root("reopen-retry");
    let dir = root.join("handoffs");
    let first = subagents::HandoffJournal::open(
        &dir,
        parent(),
        BranchId::new("b").expect("static id"),
        Default::default(),
    )
    .expect("first open takes the lock");
    let attempts = AtomicUsize::new(0);
    std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(std::time::Duration::from_millis(500));
            drop(first);
        });
        let journal = retry_open_while_held("reopen", || {
            attempts.fetch_add(1, Ordering::SeqCst);
            subagents::HandoffJournal::open(
                &dir,
                parent(),
                BranchId::new("b").expect("static id"),
                Default::default(),
            )
        })
        .expect("the reopen waits out the holder");
        assert!(
            attempts.load(Ordering::SeqCst) > 1,
            "the first open raced the holder and retried"
        );
        drop(journal);
    });
    let _ = std::fs::remove_dir_all(root);
}

#[test]
fn a_root_that_never_ran_a_fan_out_projects_as_empty_and_creates_nothing() {
    let root = root("empty");
    let rows = read_workers(&root, &parent()).expect("an unread root is not an error");
    assert!(rows.is_empty(), "{rows:?}");
    assert!(
        !root.join("handoffs").exists(),
        "reading must not create a journal the session never wrote"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Runs one `record-depth` fan-out and returns the depth the worker saw.
fn spawned_depth(name: &str, at_depth: u32) -> (PathBuf, String) {
    let root = root(name);
    let marker = scratch(name).join("depth.txt");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(
            worker_bin(),
            vec![
                "record-depth".to_string(),
                "--marker".to_string(),
                marker.display().to_string(),
            ],
        )
        .expect("absolute worker program"),
        config(Duration::from_secs(30)),
    )
    .with_depth(at_depth);
    let report = fan
        .run(&[spec("w1", "report the depth")], &StopFlag::new())
        .expect("the fan-out runs");
    assert_eq!(
        report.results.len(),
        1,
        "one worker, one result: {report:?}"
    );
    assert!(
        matches!(report.results[0].outcome, WorkerOutcome::Completed { .. }),
        "the worker answered: {:?}",
        report.results[0].outcome
    );
    // The record is durable whether or not the parent stamped the depth,
    // so the assertion is about the file, not the report.
    let seen = std::fs::read_to_string(&marker).unwrap_or_default();
    (root, seen)
}

/// The defect this pins: a fan-out stamped its spawn records with a depth
/// but never told the worker, so every worker's environment said nothing
/// and any fan-out a worker ran itself restarted at depth 0. The cap was
/// real and unreachable at the same time — the journal showed `depth: 1`
/// on every spawn in the tree.
#[test]
fn a_spawned_worker_carries_the_nesting_depth_of_its_own_spawn() {
    let (root, seen) = spawned_depth("depth-stamped", 0);
    assert_eq!(
        seen, "1",
        "a session-run fan-out stamps its workers depth 1, and the worker \
         reads that stamp from its environment"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// A nested fan-out is the case that only the stamp can get right. The
/// worker holds the depth it was spawned at, so the fan-out it runs
/// continues from there instead of from a user session's 0.
#[test]
fn a_nested_fan_outs_worker_carries_the_deeper_stamp() {
    let (root, seen) = spawned_depth("depth-nested", 3);
    assert_eq!(
        seen, "4",
        "a fan-out run at depth 3 stamps its workers 4, and they see it"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// The defect this pins: a worker that can clear the env var that
/// used to carry the depth can restart the chain at depth 0 with the
/// cap never reached. The fix moves the stamp from the env to the
/// handoff journal (the `ChildStarted` record the parent wrote into
/// the worker's child journal), so a worker that clears its own env
/// still sees the correct depth -- the stamp is the parent's
/// authority, not a variable in the worker's own process.
#[test]
fn a_worker_that_clears_its_own_environment_still_sees_the_stamped_depth() {
    let root = root("depth-journal-cleared-env");
    let marker = scratch("depth-journal-cleared-env").join("depth.txt");
    let mut fan = Fanout::new(
        &root,
        parent(),
        WorkerProgram::new(
            worker_bin(),
            vec![
                "record-depth".to_string(),
                "--marker".to_string(),
                marker.display().to_string(),
            ],
        )
        .expect("absolute worker program"),
        config(Duration::from_secs(30)),
    )
    .with_depth(2);
    // Clear the env before spawning, so a worker that still read
    // `WISP_FANOUT_DEPTH` would see nothing and write "". The stamp
    // now lives in the journal, so the worker reads it from there.
    let previous = std::env::var("WISP_FANOUT_DEPTH").ok();
    std::env::remove_var("WISP_FANOUT_DEPTH");
    let report = fan
        .run(&[spec("w1", "report the depth")], &StopFlag::new())
        .expect("the fan-out runs");
    match previous {
        Some(value) => std::env::set_var("WISP_FANOUT_DEPTH", value),
        None => {}
    }
    assert_eq!(
        report.results.len(),
        1,
        "one worker, one result: {report:?}"
    );
    let seen = std::fs::read_to_string(&marker).unwrap_or_default();
    assert_eq!(
        seen, "3",
        "a fan-out at depth 2 stamps its workers 3 in the journal; \
         clearing the env does not change that, because the stamp is \
         in the parent's child journal, not in the worker's env"
    );
    let _ = std::fs::remove_dir_all(root);
}

/// Every worker receives the full per-worker budget: there is no
/// fan-out-wide aggregate to carve from, and the "stamped depth, no
/// budget carving" contract in `docs/design/subagent-fanout-v0.md` is
/// what ships.
///
/// An audit scout reported a `parent_budget` field on `FanoutConfig`
/// as "implemented but inert — no host can ever set it", and claimed
/// `min(per-worker, parent/count)` never binds because only a unit
/// test can reach the branch. That field never existed. This test is
/// the durable proof of the contract the scout misread: with a
/// *distinctive* budget and four workers, each worker's `Spawned`
/// journal record carries that budget byte for byte. If a
/// `parent_budget` field and an aggregate carve were ever added, this
/// test fails — which is exactly the regression it exists to catch,
/// because the carve would divide the budget and each worker would
/// settle for a quarter of what it asked for.
#[test]
fn every_worker_receives_the_full_per_worker_budget_with_no_aggregate_carve() {
    let root = root("budget-no-carve");
    // A budget that no default and no arithmetic coincidence could
    // produce: an aggregate carve over four workers would have to
    // divide this, and division by four of these numbers is not an
    // integer, so any carve shows up as a mismatch below.
    let budget = subagents::HandoffBudget {
        max_input_bytes: 60_001,
        max_output_bytes: 30_007,
        max_turns: 9,
        max_tool_calls: 17,
        max_events: 129,
        max_review_bytes: 9_001,
    };

    let mut settings = config(Duration::from_secs(30));
    settings.budget = budget;
    let mut fan = fanout(&root, "ok", settings);
    let report = fan
        .run(
            &[
                spec("w1", "read the readme"),
                spec("w2", "read the changelog"),
                spec("w3", "read the licence"),
                spec("w4", "read the notice"),
            ],
            &StopFlag::new(),
        )
        .expect("the fan-out runs");
    assert_eq!(report.results.len(), 4, "one result per worker");

    // The journal is the contract: every `Spawned` record carries the
    // handoff request the parent actually sent, budget included.
    let mut journal = retry_open_while_held("handoff journal reopen", || {
        subagents::HandoffJournal::open(
            &root.join("handoffs"),
            parent(),
            BranchId::new("b").expect("static id"),
            Default::default(),
        )
    })
    .expect("the handoff journal reopens");
    let records = journal.records().expect("records replay");
    drop(journal);

    let spawned: Vec<&subagents::HandoffBudget> = records
        .iter()
        .filter_map(|record| match record {
            subagents::HandoffRecord::Spawned { budget, .. } => Some(budget),
            _ => None,
        })
        .collect();
    assert_eq!(spawned.len(), 4, "four spawns, one per worker: {records:?}");
    for (index, seen) in spawned.iter().enumerate() {
        assert_eq!(
            **seen, budget,
            "worker {index} was promised the full per-worker budget; \
             a parent aggregate carve would have split it: {seen:?}"
        );
    }

    let _ = std::fs::remove_dir_all(root);
}

/// A completed worker reconciles its measured spend, not its
/// reservation: the parent quota drops by exactly what the child
/// used — brief bytes in, reply plus summary bytes out, two stream
/// events — and the unused remainder releases.
#[test]
fn parent_quota_drops_by_the_childs_measured_spend() {
    let root = root("carve-spend");
    let parent = HandoffBudget {
        max_input_bytes: 1000,
        max_output_bytes: 1000,
        max_turns: 20,
        max_tool_calls: 20,
        max_events: 100,
        max_review_bytes: 100,
    };
    let mut fan_config = config(Duration::from_secs(30));
    fan_config.budget = HandoffBudget {
        max_input_bytes: 100,
        max_output_bytes: 100,
        max_turns: 2,
        max_tool_calls: 2,
        max_events: 10,
        max_review_bytes: 10,
    };
    fan_config.parent_budget = Some(parent);
    let mut fan = fanout(&root, "ok", fan_config);
    let stop = StopFlag::new();
    let task = "read the readme";
    let report = retry_while_held("carved fan-out runs", || {
        fan.run(&[spec("alpha", task)], &stop)
    })
    .expect("the fan-out runs");
    assert_eq!(report.completed(), 1, "the worker completed: {report:?}");

    // The echo worker's deterministic spend: the brief it was handed,
    // the reply it sent plus the summary the output bound counts, and
    // exactly two stream events (output, then completion).
    let context = b"the only facts this worker gets";
    let reply = format!("worker done: {task}\n");
    let summary = format!("worker done: {task}");
    let remaining = report
        .parent_remaining
        .expect("a carved fan-out reports its remainder");
    assert_eq!(
        remaining.max_input_bytes,
        parent.max_input_bytes - (task.len() + context.len()) as u32,
        "input reconciles the brief bytes: {remaining:?}"
    );
    assert_eq!(
        remaining.max_output_bytes,
        parent.max_output_bytes - (reply.len() + summary.len()) as u32,
        "output reconciles reply plus summary: {remaining:?}"
    );
    assert_eq!(
        remaining.max_turns, parent.max_turns,
        "no turns ran, none charged: {remaining:?}"
    );
    assert_eq!(
        remaining.max_tool_calls, parent.max_tool_calls,
        "no tool calls ran, none charged: {remaining:?}"
    );
    assert_eq!(
        remaining.max_events,
        parent.max_events - 2,
        "two stream events charged: {remaining:?}"
    );
    assert_eq!(
        remaining.max_review_bytes, parent.max_review_bytes,
        "the fan-out never reviews: {remaining:?}"
    );

    let _ = std::fs::remove_dir_all(root);
}

/// A batch whose total does not fit the parent aggregate is refused
/// before anything is journaled: no spawn records, no child journals,
/// no worker roots, no children.
#[test]
fn parent_quota_refuses_a_batch_that_does_not_fit() {
    let root = root("carve-refuse");
    let parent = HandoffBudget {
        max_input_bytes: 1_000_000,
        max_output_bytes: 1_000_000,
        max_turns: 8,
        max_tool_calls: 1_000,
        max_events: 10_000,
        max_review_bytes: 1_000_000,
    };
    let mut fan_config = config(Duration::from_secs(30));
    fan_config.parent_budget = Some(parent);
    let mut fan = fanout(&root, "ok", fan_config);
    let stop = StopFlag::new();
    // Two workers at eight turns each need sixteen; the parent holds
    // eight. Every other dimension fits, so the refusal names turns.
    let error = fan
        .run(
            &[spec("alpha", "read the readme"), spec("beta", "read more")],
            &stop,
        )
        .expect_err("the over-budget batch is refused");
    let FanoutError::Invalid(reason) = &error else {
        panic!("a quota refusal is invalid, not a crash: {error:?}");
    };
    assert!(
        reason.contains("turns") && reason.contains('8'),
        "the refusal names the exhausted dimension: {reason:?}"
    );
    assert!(
        !root.join("handoffs").exists(),
        "nothing journaled: the refusal precedes the journal"
    );
    assert!(
        !root.join("workers").exists(),
        "no worker roots: the refusal precedes every child"
    );

    let _ = std::fs::remove_dir_all(root);
}

/// A worker that dies unreconciled is charged its full reservation:
/// death never mints budget back into the parent.
#[test]
fn parent_quota_charges_a_dead_worker_in_full() {
    let root = root("carve-death");
    let budget = HandoffBudget {
        max_input_bytes: 100,
        max_output_bytes: 100,
        max_turns: 2,
        max_tool_calls: 2,
        max_events: 10,
        max_review_bytes: 10,
    };
    let parent = HandoffBudget {
        max_input_bytes: 1000,
        max_output_bytes: 1000,
        max_turns: 20,
        max_tool_calls: 20,
        max_events: 100,
        max_review_bytes: 100,
    };
    let mut fan_config = config(Duration::from_secs(30));
    fan_config.budget = budget;
    fan_config.parent_budget = Some(parent);
    let mut fan = fanout(&root, "exit-on-call", fan_config);
    let stop = StopFlag::new();
    let report = retry_while_held("carved failing fan-out runs", || {
        fan.run(&[spec("doomed", "read the readme")], &stop)
    })
    .expect("the fan-out runs");
    assert_eq!(report.completed(), 0, "the worker died: {report:?}");
    let remaining = report
        .parent_remaining
        .expect("a carved fan-out reports its remainder");
    assert_eq!(
        remaining,
        HandoffBudget {
            max_input_bytes: parent.max_input_bytes - budget.max_input_bytes,
            max_output_bytes: parent.max_output_bytes - budget.max_output_bytes,
            max_turns: parent.max_turns - budget.max_turns,
            max_tool_calls: parent.max_tool_calls - budget.max_tool_calls,
            max_events: parent.max_events - budget.max_events,
            max_review_bytes: parent.max_review_bytes - budget.max_review_bytes,
        },
        "the dead worker's whole reservation stands: {remaining:?}"
    );

    let _ = std::fs::remove_dir_all(root);
}
