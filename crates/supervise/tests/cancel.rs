//! Structured cancellation against real fixture processes: admissions
//! stop, cooperative children drain through the signal, cancel-ignored
//! children reach bounded termination with durable outcome-unknown,
//! and idle cancel is an empty no-op. No test sleeps: every wait is a
//! supervisor-side deadline, a bounded condition poll, or an explicit
//! thread handoff — outcomes never depend on timing.
use corelib::ids::PluginId;
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, CallOutcome, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, CallId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId,
};
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use supervise::cancel::{CancelError, CancelReport, CancelSession, WorkOutcome, CANCELLED_CODE};
use supervise::{CallFailure, SuperviseConfig, Supervisor};

fn fixture() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-plugin"))
}

fn pid(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
}

fn test_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(2),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn session_with(plugin: &str, mode: &str) -> CancelSession {
    let session = CancelSession::new(Supervisor::new(test_config()));
    session
        .supervisor()
        .lock()
        .unwrap()
        .spawn(pid(plugin), &fixture(), &[mode.to_string()])
        .unwrap();
    session
}

/// Bounded readiness wait: the condition is guaranteed by pipe
/// causality (the fixture writes the marker only after consuming the
/// call bytes), so only a bug -- never timing -- can trip the bound.
fn wait_for_marker(marker: &std::path::Path, what: &str) {
    let start = Instant::now();
    while !marker.exists() {
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{what}: readiness marker never appeared"
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

fn shutdown(session: &CancelSession) {
    session.supervisor().lock().unwrap().shutdown_all();
}

fn session_id() -> SessionId {
    SessionId::new("s-cancel").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn call(name: &str) -> CallId {
    CallId::new(name).unwrap()
}

fn envelope(seq: u64, kind: EventKind, call: Option<CallId>, payload: Vec<u8>) -> Vec<u8> {
    let event = EventEnvelope {
        session: session_id(),
        branch: branch(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind,
        call,
        plugin: None,
        schema: SchemaVersion::V0,
        payload,
    };
    encode_envelope(&event).into_bytes()
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve17-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open_journal(root_dir: &std::path::Path) -> LockedSegmentWriter {
    // The quota ledger scans the session root (the parent), so the
    // segment set lives in a dedicated child directory.
    let set_dir = root_dir.join("segs");
    std::fs::create_dir_all(&set_dir).unwrap();
    LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session_id(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 64 * 1024,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0
}

#[test]
fn cancel_closes_admissions_and_settles_unstarted() {
    let session = session_with("p-ok", "ok");
    let w1 = session
        .admit(pid("p-ok"), "tool/echo".to_string(), vec![1])
        .unwrap();
    let w2 = session
        .admit(pid("p-ok"), "tool/echo".to_string(), vec![2])
        .unwrap();
    assert_eq!(w1.to_string(), "w-1");
    assert_eq!(w2.to_string(), "w-2");
    assert_eq!(session.pending(), (2, 0));

    let report = session.cancel(Duration::from_millis(100));
    assert_eq!(report.settled_unstarted, 2);
    assert!(report.signalled.is_empty());
    assert!(report.signal_failed.is_empty());
    assert_eq!(report.drained, 0);
    assert!(report.terminated.is_empty());
    assert!(report.fully_settled(0));
    // Settled without ever touching the child: known-absent, and the
    // idle child is untouched by cancel.
    assert_eq!(session.outcome(w1), Some(WorkOutcome::CancelledBeforeStart));
    assert_eq!(session.outcome(w2), Some(WorkOutcome::CancelledBeforeStart));
    assert!(session
        .supervisor()
        .lock()
        .unwrap()
        .is_running(&pid("p-ok")));

    // Admissions stay closed, and a second cancel is an empty no-op.
    assert_eq!(
        session.admit(pid("p-ok"), "tool/echo".to_string(), vec![3]),
        Err(CancelError::AdmissionClosed)
    );
    assert_eq!(
        session.cancel(Duration::from_millis(50)),
        CancelReport::default()
    );
    assert_eq!(session.pending(), (0, 0));
    shutdown(&session);
}

#[test]
fn cooperative_plugin_drains_through_cancel() {
    let dir = root("coop");
    let marker = dir.join("called");
    let session = CancelSession::new(Supervisor::new(test_config()));
    session
        .supervisor()
        .lock()
        .unwrap()
        .spawn(
            pid("p-ack"),
            &fixture(),
            &[
                "cancel-ack".to_string(),
                marker.to_string_lossy().into_owned(),
            ],
        )
        .unwrap();
    let work = session
        .admit(pid("p-ack"), "tool/echo".to_string(), vec![9; 8])
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let worker_outcome = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            let unit = session.claim().expect("unit is queued");
            assert_eq!(unit.work(), work);
            started_tx.send(()).expect("main waits for in-flight");
            session.run_claimed(unit, Duration::from_secs(30))
        });
        started_rx.recv().expect("worker reaches in-flight");
        // The marker proves the call bytes crossed the pipe, hence the
        // worker-side write (and its stdin lock) is done: the signal
        // deterministically lands instead of racing the writer.
        wait_for_marker(&marker, "cooperative cancel");
        let report = session.cancel(Duration::from_secs(5));
        assert_eq!(report.settled_unstarted, 0);
        assert_eq!(report.signalled, vec![work]);
        assert!(report.signal_failed.is_empty());
        assert_eq!(report.drained, 1);
        assert!(report.terminated.is_empty());
        assert!(report.fully_settled(1));
        handle.join().expect("worker joins")
    });
    // The worker recorded first, so cancel stole nothing: both agree.
    let expected = WorkOutcome::Failed(CallFailure {
        code: CANCELLED_CODE,
        message: "cancelled".to_string(),
    });
    assert_eq!(worker_outcome, expected);
    assert_eq!(session.outcome(work), Some(expected));
    // The child exited itself after settling; shutdown reaps the rest.
    shutdown(&session);
    assert!(session.supervisor().lock().unwrap().is_empty());
}

#[test]
fn ignored_cancel_escalates_to_bounded_kill_and_durable_unknown() {
    let segdir = root("segs");
    let mut writer = open_journal(&segdir);
    let token = writer
        .admit_call(
            call("call-x"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 128,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(
                1,
                EventKind::CallAdmitted,
                Some(call("call-x")),
                vec![1; 16],
            ),
        )
        .unwrap();

    let session = session_with("p-ign", "ignore-eof");
    let work = session
        .admit(pid("p-ign"), "tool/echo".to_string(), vec![7; 8])
        .unwrap();
    let (started_tx, started_rx) = mpsc::channel();
    let worker_outcome = std::thread::scope(|scope| {
        let handle = scope.spawn(|| {
            let unit = session.claim().expect("unit is queued");
            started_tx.send(()).expect("main waits for in-flight");
            session.run_claimed(unit, Duration::from_secs(30))
        });
        started_rx.recv().expect("worker reaches in-flight");
        let before = Instant::now();
        let report = session.cancel(Duration::from_millis(500));
        let elapsed = before.elapsed();
        // The fixture ignores the signal and parks at EOF: escalation
        // kills the direct child and records unknown — bounded, with a
        // generous upper bound only (no timing dependence).
        assert_eq!(report.settled_unstarted, 0);
        assert_eq!(report.drained, 0);
        assert_eq!(report.terminated.len(), 1);
        assert_eq!(report.terminated[0].0, work);
        let status = report.terminated[0].1;
        // Killed by signal, so there is no exit code: `None` honestly
        // means signaled (EVE-16 doctrine), not missing evidence. The
        // kill itself is proven by the unknown outcome plus the
        // elapsed bound below.
        assert_eq!(status, None);
        assert!(report.fully_settled(1));
        assert!(
            elapsed < Duration::from_secs(5),
            "escalation took {elapsed:?}"
        );
        let outcome = session.outcome(work);
        assert_eq!(outcome, Some(WorkOutcome::UnknownAfterCancel { status }));
        handle.join().expect("worker joins")
    });
    // The late worker return was discarded: the stolen unknown stands.
    assert_eq!(
        worker_outcome,
        session.outcome(work).expect("exactly one outcome")
    );

    // The owner persists the unknown durably; it survives reopen.
    writer.abandon_unknown(&call("call-x")).unwrap();
    writer
        .settle_unknown(&call("call-x"), b"cancelled while started")
        .unwrap();
    drop(writer);
    let mut reopened = open_journal(&segdir);
    // The Unknown terminal was journaled before the drop, so there is
    // no phantom unknown -- and the durable trace replays discriminant
    // 2 (Unknown) after reopen.
    assert!(reopened.unknown_calls().is_empty());
    assert_eq!(unknown_discriminants(&mut reopened), vec![2]);
    shutdown(&session);
    assert!(session.supervisor().lock().unwrap().is_empty());
}

#[test]
fn abandon_unknown_is_idempotent_but_refuses_terminal() {
    let segdir = root("abandon");
    let mut writer = open_journal(&segdir);
    let admitted = writer
        .admit_call(
            call("c-1"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 128,
            },
        )
        .unwrap();
    // Unknown ids are refused loudly; abandon is idempotent.
    assert!(writer.abandon_unknown(&call("nope")).is_err());
    writer.abandon_unknown(&call("c-1")).unwrap();
    writer.abandon_unknown(&call("c-1")).unwrap();
    writer.settle_unknown(&call("c-1"), b"gone").unwrap();
    drop(admitted);

    // A settled call can never become unknown afterwards.
    let token = writer
        .admit_call(
            call("c-2"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 128,
            },
        )
        .unwrap();
    // Sequences chain across calls: c-1's Unknown terminal took seq 1
    // (admissions journal nothing), so c-2 continues at seq 2.
    writer
        .dispatch_intent(
            &token,
            &envelope(2, EventKind::CallAdmitted, Some(call("c-2")), vec![1; 16]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(3, EventKind::Message, Some(call("c-2")), vec![2; 32]),
        )
        .unwrap();
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
        .unwrap();
    assert!(writer.abandon_unknown(&call("c-2")).is_err());
}

/// Outcome discriminants of every `CallSettled` terminal in replay order.
fn unknown_discriminants(writer: &mut LockedSegmentWriter) -> Vec<u8> {
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.kind == EventKind::CallSettled {
                    out.push(event.payload[1]);
                }
            }
            true
        })
        .unwrap();
    out
}

#[test]
fn idle_cancel_is_empty_and_unknown_plugins_refused() {
    let session = CancelSession::new(Supervisor::new(test_config()));
    assert_eq!(
        session.admit(pid("nope"), "tool/echo".to_string(), vec![]),
        Err(CancelError::UnknownPlugin {
            plugin: pid("nope")
        })
    );
    let report = session.cancel(Duration::from_millis(50));
    assert_eq!(report, CancelReport::default());
    assert!(report.fully_settled(0));
    assert_eq!(session.pending(), (0, 0));
}
