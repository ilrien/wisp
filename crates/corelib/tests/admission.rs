//! Admission and settlement reservations: reject before dispatch, settle
//! within reservations, journal failure marks outcome-unknown.
use corelib::journal::{JournalError, ReplayItem};
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, CallOutcome, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriterError;
use corelib::{
    decode_envelope, encode_envelope, BranchId, CallId, EventEnvelope, EventKind, SchemaVersion,
    Sequence, SessionId,
};

fn session() -> SessionId {
    SessionId::new("s-admit").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn call(name: &str) -> CallId {
    CallId::new(name).unwrap()
}

fn envelope(seq: u64, kind: EventKind, call: Option<CallId>, payload: Vec<u8>) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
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

fn root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve12-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open(set_dir: &std::path::Path, budget: u64, max_segment_bytes: u64) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session(),
        corelib::writer::WriteMode::Strict,
        SegmentConfig { max_segment_bytes },
        QuotaConfig {
            budget_bytes: budget,
        },
    )
    .unwrap()
    .0
}

fn replay_kinds(writer: &mut LockedSegmentWriter) -> Vec<(u64, String, Option<String>)> {
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                let kind = match event.kind {
                    EventKind::Message => "message",
                    EventKind::CallAdmitted => "admitted",
                    EventKind::CallSettled => "settled",
                    EventKind::Usage => "usage",
                    EventKind::Custom => "custom",
                };
                out.push((
                    event.sequence.get(),
                    kind.to_string(),
                    event.call.clone().map(|c| c.as_str().to_string()),
                ));
            }
            true
        })
        .unwrap();
    out
}

#[test]
fn exhaustion_rejects_dispatch_before_any_effect() {
    let dir = root("reject");
    let set_dir = dir.join("set.segments");
    // Budget ends at creation: no admission fits, so dispatch never starts.
    let creation = corelib::quota::accounted_len(256) + corelib::quota::accounted_len(64);
    let mut writer = open(&set_dir, creation, 300);
    let files_before = std::fs::read_dir(&set_dir).unwrap().count();
    let err = writer
        .admit_call(
            call("c-1"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, WriterError::QuotaExceeded { .. }),
        "unexpected error: {err}"
    );
    // The refusal dispatched nothing and kept nothing.
    assert_eq!(std::fs::read_dir(&set_dir).unwrap().count(), files_before);
    assert!(writer.unknown_calls().is_empty());
    assert_eq!(writer.high_water(), None);
}

/// A near-cap output settles within its earmark: the journaled
/// frame carries the payload base64-encoded, so the earmark
/// must be sized on the encoded worst case. Sized on raw, the
/// CLI's 18432-byte cap always refused at the top of its range
/// with RecordSize, and the loop journaled the call Unknown.
#[test]
fn a_near_cap_output_settles_within_its_earmark() {
    let dir = root("earmark");
    let set_dir = dir.join("set.segments");
    let budget = 1 << 22;
    let mut writer = open(&set_dir, budget, 1 << 20);
    let max_output = 18_432;
    let config = AdmissionConfig {
        max_output_bytes: max_output,
    };
    let token = writer
        .admit_call(call("c-1"), branch(), 200, config)
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-1")), vec![1; 16]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(
                2,
                EventKind::Message,
                Some(call("c-1")),
                vec![2; max_output as usize],
            ),
        )
        .expect("a worst-case output settles within the encoded earmark");
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
        .unwrap();
}

#[test]
fn admitted_call_settles_within_reservation() {
    let dir = root("settle");
    let set_dir = dir.join("set.segments");
    let budget = 1 << 20;
    let mut writer = open(&set_dir, budget, 1 << 20);
    let config = AdmissionConfig {
        max_output_bytes: 128,
    };
    let token = writer
        .admit_call(call("c-1"), branch(), 200, config)
        .unwrap();
    assert!(writer.quota_total() > 0);
    assert!(writer.quota_total() <= budget);

    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-1")), vec![1; 16]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(2, EventKind::Message, Some(call("c-1")), vec![2; 32]),
        )
        .unwrap();
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
        .unwrap();

    assert!(writer.quota_total() <= budget);
    assert!(writer.unknown_calls().is_empty());
    assert_eq!(
        replay_kinds(&mut writer),
        vec![
            (1, "admitted".to_string(), Some("c-1".to_string())),
            (2, "message".to_string(), Some("c-1".to_string())),
            (3, "settled".to_string(), Some("c-1".to_string())),
        ]
    );
    // Settled terminal carries the outcome discriminant and reason.
    let mut payloads = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                if record.event().sequence.get() == 3 {
                    payloads.push(record.event().payload.clone());
                }
            }
            true
        })
        .unwrap();
    assert_eq!(payloads.len(), 1);
    assert_eq!(payloads[0][0], 0); // payload version
    assert_eq!(payloads[0][1], 0); // Settled discriminant
    assert_eq!(&payloads[0][4..], b"ok");
}

#[test]
fn oversize_output_fails_closed_then_terminal_failure() {
    let dir = root("oversize");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    let token = writer
        .admit_call(
            call("c-9"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 16,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-9")), vec![1; 8]),
        )
        .unwrap();
    // Output past the bound journals nothing and keeps the entry.
    let err = writer
        .settle_output(
            &token,
            &envelope(2, EventKind::Message, Some(call("c-9")), vec![2; 9000]),
        )
        .unwrap_err();
    assert!(
        matches!(err, WriterError::Journal(JournalError::RecordSize)),
        "unexpected error: {err}"
    );
    assert_eq!(writer.high_water().map(|s| s.get()), Some(1));
    // The owner closes the call with a Failed terminal record.
    writer
        .fail_call(&token, branch(), b"output over bound")
        .unwrap();
    let kinds = replay_kinds(&mut writer);
    assert_eq!(kinds.len(), 2);
    assert_eq!(kinds[1].1, "settled");
    let mut payloads = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                if record.event().sequence.get() == 2 {
                    payloads.push(record.event().payload.clone());
                }
            }
            true
        })
        .unwrap();
    assert_eq!(payloads[0][1], 1); // Failed discriminant
}

#[test]
fn journal_failure_marks_unknown_and_replay_never_redispatches() {
    let dir = root("unknown");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 300);
    // Fill the head so the next frame must roll over, then block the
    // rollover with a squatter file: a deterministic journal failure.
    let seed = writer
        .admit_call(
            call("seed"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &seed,
            &envelope(1, EventKind::CallAdmitted, Some(call("seed")), vec![0; 8]),
        )
        .unwrap();
    // Abort the seed admission: its intent record stands as history, but no
    // output or terminal capacity stays held.
    writer.abort_call(&seed).unwrap();
    std::fs::write(set_dir.join("seg-000002.wispj"), vec![9; 10]).unwrap();

    let token = writer
        .admit_call(
            call("c-u"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    // Sequence 2 keeps dense order behind the seeded intent record.
    let err = writer
        .dispatch_intent(
            &token,
            &envelope(2, EventKind::CallAdmitted, Some(call("c-u")), vec![3; 120]),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::Journal(JournalError::Corrupt("segment file already exists"))
        ),
        "unexpected error: {err}"
    );
    assert_eq!(writer.unknown_calls(), vec![call("c-u")]);
    // The acknowledged prefix survives; replay is a read, not a dispatch:
    // two replays agree byte for byte and change nothing.
    let first = replay_kinds(&mut writer);
    let second = replay_kinds(&mut writer);
    assert_eq!(first, second);
    assert_eq!(first.len(), 1);
    assert_eq!(writer.unknown_calls(), vec![call("c-u")]);
    // Owner reconciliation releases the held remainder.
    let available_before = writer.quota_available();
    writer.resolve_unknown(&call("c-u")).unwrap();
    assert!(writer.unknown_calls().is_empty());
    assert!(
        writer.quota_available() >= available_before,
        "resolve must release the held remainder"
    );
    assert!(
        writer.resolve_unknown(&call("c-u")).is_err(),
        "double resolve must fail"
    );
}

#[test]
fn output_triggered_rollover_stays_within_earmark() {
    let dir = root("out-roll");
    let set_dir = dir.join("set.segments");
    // Tiny segments: the output frame must roll over, drawing the fresh
    // header from its own earmark rather than failing as oversize.
    let mut writer = open(&set_dir, 1 << 20, 300);
    let token = writer
        .admit_call(
            call("c-r"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-r")), vec![0; 8]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(2, EventKind::Message, Some(call("c-r")), vec![1; 64]),
        )
        .unwrap();
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
        .unwrap();
    assert_eq!(writer.summaries().len(), 3);
    assert_eq!(writer.high_water().map(|s| s.get()), Some(3));
    assert!(writer.unknown_calls().is_empty());
    // All three records replay dense across both rollovers.
    let kinds = replay_kinds(&mut writer);
    assert_eq!(kinds.len(), 3);
    assert_eq!(kinds[0].0, 1);
    assert_eq!(kinds[2].0, 3);
}

#[test]
fn fail_call_validates_reason_before_releasing() {
    let dir = root("fail-reason");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    let token = writer
        .admit_call(
            call("c-f"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-f")), vec![0; 8]),
        )
        .unwrap();
    let total_before = writer.quota_total();
    // Oversize reason refuses before any release: budget and state hold.
    let err = writer
        .fail_call(&token, branch(), &vec![7u8; 512])
        .unwrap_err();
    assert!(
        matches!(err, WriterError::InvalidMetadata),
        "unexpected error: {err}"
    );
    assert_eq!(writer.quota_total(), total_before);
    assert_eq!(writer.high_water().map(|s| s.get()), Some(1));
    // Retry with a good reason still settles: nothing was double-held.
    writer.fail_call(&token, branch(), b"nope").unwrap();
    assert_eq!(writer.high_water().map(|s| s.get()), Some(2));
}

#[test]
fn terminal_frame_fits_bound_with_max_length_ids() {
    let dir = root("term-bound");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    let big_branch = BranchId::new("b".repeat(128)).unwrap();
    let big_call = call(&"c".repeat(128));
    let token = writer
        .admit_call(
            big_call.clone(),
            big_branch.clone(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(big_call.clone()), vec![]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(2, EventKind::Message, Some(big_call.clone()), vec![]),
        )
        .unwrap();
    writer
        .settle_terminal(&token, big_branch, CallOutcome::Failed, &vec![9u8; 256])
        .unwrap();
    let mut raws = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                if record.event().sequence.get() == 3 {
                    raws.push(record.raw_bytes().to_vec());
                }
            }
            true
        })
        .unwrap();
    assert_eq!(raws.len(), 1);
    assert!(
        (raws[0].len() as u64) < 1024,
        "terminal frame {} exceeds bound",
        raws[0].len()
    );
}

#[test]
fn abort_releases_everything_and_state_machine_holds() {
    let dir = root("abort");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    let before = writer.quota_available();
    let token = writer
        .admit_call(
            call("c-a"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .unwrap();
    assert!(writer.quota_available() < before);
    writer.abort_call(&token).unwrap();
    assert_eq!(writer.quota_available(), before);
    // Terminal lifecycle steps refuse after abort; double abort refuses.
    assert!(writer
        .settle_output(&token, &envelope(1, EventKind::Message, None, vec![]))
        .is_err());
    assert!(writer.abort_call(&token).is_err());
    // Duplicate admission ids refuse.
    let _first = writer
        .admit_call(
            call("c-d"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64,
            },
        )
        .unwrap();
    assert!(writer
        .admit_call(
            call("c-d"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 64
            }
        )
        .is_err());
    // Zero output bound is a caller bug.
    assert!(writer
        .admit_call(
            call("c-z"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 0
            }
        )
        .is_err());
    // Oversize terminal reasons refuse before I/O.
    let big = vec![7u8; 512];
    assert!(writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, &big)
        .is_err());
}

#[test]
fn terminal_frame_decodes_through_shared_codec() {
    let dir = root("decode");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    let token = writer
        .admit_call(
            call("c-t"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-t")), vec![]),
        )
        .unwrap();
    writer
        .settle_output(
            &token,
            &envelope(2, EventKind::Message, Some(call("c-t")), vec![]),
        )
        .unwrap();
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"done")
        .unwrap();
    // The terminal record's raw journal bytes decode through the shared
    // envelope codec as a CallSettled envelope for this call.
    let mut raws = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                if record.event().sequence.get() == 3 {
                    raws.push(record.raw_bytes().to_vec());
                }
            }
            true
        })
        .unwrap();
    assert_eq!(raws.len(), 1);
    let event = decode_envelope(&raws[0]).unwrap();
    assert_eq!(event.kind, EventKind::CallSettled);
    assert_eq!(event.call, Some(call("c-t")));
    assert_eq!(event.sequence.get(), 3);
}

#[test]
fn unknown_terminal_journaled_when_writable() {
    let dir = root("unknown-durable");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 20, 300);
    let seed = writer
        .admit_call(
            call("seed"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &seed,
            &envelope(1, EventKind::CallAdmitted, Some(call("seed")), vec![0; 8]),
        )
        .unwrap();
    writer.abort_call(&seed).unwrap();
    // Squatter blocks the rollover: the intent fails, the call is unknown,
    // and the best-effort Unknown trace fails too (same squatter).
    std::fs::write(set_dir.join("seg-000002.wispj"), vec![9; 10]).unwrap();
    let token = writer
        .admit_call(
            call("c-u"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    let err = writer
        .dispatch_intent(
            &token,
            &envelope(2, EventKind::CallAdmitted, Some(call("c-u")), vec![3; 120]),
        )
        .unwrap_err();
    assert!(
        matches!(
            err,
            WriterError::Journal(JournalError::Corrupt("segment file already exists"))
        ),
        "unexpected error: {err}"
    );
    assert_eq!(writer.unknown_calls(), vec![call("c-u")]);
    assert_eq!(unknown_discriminants(&mut writer), Vec::<u8>::new());
    // Journal writable again: the owner journals the Unknown terminal from
    // the held remainder. The trace is durable but not reconciliation —
    // the entry stays unknown until resolved.
    std::fs::remove_file(set_dir.join("seg-000002.wispj")).unwrap();
    writer.settle_unknown(&call("c-u"), b"reconciled").unwrap();
    assert_eq!(writer.unknown_calls(), vec![call("c-u")]);
    assert_eq!(unknown_discriminants(&mut writer), vec![2]);
    let available_before = writer.quota_available();
    writer.resolve_unknown(&call("c-u")).unwrap();
    assert!(writer.unknown_calls().is_empty());
    assert!(writer.quota_available() >= available_before);
    // Settle-after-resolve is refused: the entry is gone.
    assert!(writer.settle_unknown(&call("c-u"), b"late").is_err());
}

#[test]
fn unknown_survives_drop_and_recover_with_reemit() {
    let dir = root("unknown-reopen");
    let set_dir = dir.join("set.segments");
    {
        let mut writer = open(&set_dir, 1 << 20, 1 << 20);
        let seed = writer
            .admit_call(
                call("seed"),
                branch(),
                200,
                AdmissionConfig {
                    max_output_bytes: 8,
                },
            )
            .unwrap();
        writer
            .dispatch_intent(
                &seed,
                &envelope(1, EventKind::CallAdmitted, Some(call("seed")), vec![0; 8]),
            )
            .unwrap();
        writer.abort_call(&seed).unwrap();
        // Dropped with an intent but no terminal: a crash orphan.
    }
    // Reopen rebuilds the orphan as unknown and re-emits a durable Unknown
    // terminal through the normal quota-checked path.
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    assert_eq!(writer.unknown_calls(), vec![call("seed")]);
    assert_eq!(unknown_discriminants(&mut writer), vec![2]);
    let high_after_reemit = writer.high_water();
    writer.resolve_unknown(&call("seed")).unwrap();
    assert!(writer.unknown_calls().is_empty());
    drop(writer);
    // Second reopen finds intent plus terminal: nothing re-emitted, no
    // phantom unknown, high-water unchanged.
    let mut writer = open(&set_dir, 1 << 20, 1 << 20);
    assert!(writer.unknown_calls().is_empty());
    assert_eq!(writer.high_water(), high_after_reemit);
    assert_eq!(unknown_discriminants(&mut writer), vec![2]);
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

fn seed_orphan(set_dir: &std::path::Path) {
    let mut writer = open(set_dir, 1 << 20, 64);
    let token = writer
        .admit_call(
            call("orphan"),
            branch(),
            200,
            AdmissionConfig {
                max_output_bytes: 8,
            },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(1, EventKind::CallAdmitted, Some(call("orphan")), vec![0; 8]),
        )
        .unwrap();
}

/// Open-time reconciliation fails the open loudly on journal
/// faults: only quota refusal stops re-emission quietly. Here a
/// corrupt recovery sidecar breaks the rollover the re-emit needs.
#[test]
fn reconcile_journal_fault_fails_the_open_loudly() {
    let dir = root("reconcile-loud");
    let set_dir = dir.join("set.segments");
    seed_orphan(&set_dir);
    std::fs::write(set_dir.join("seg-000002.wispj.recovery"), vec![9; 65537]).unwrap();
    let error = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        corelib::writer::WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 64,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .expect_err("journal fault fails the open");
    assert!(
        format!("{error:?}").contains("recovery evidence"),
        "unexpected error: {error:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// An exhausted budget still stops re-emission quietly: the open
/// succeeds and the orphans stay in-memory only.
#[test]
fn reconcile_quota_refusal_stays_quiet_and_in_memory() {
    let dir = root("reconcile-quiet");
    let set_dir = dir.join("set.segments");
    seed_orphan(&set_dir);
    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        corelib::writer::WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 64,
        },
        QuotaConfig { budget_bytes: 0 },
    )
    .expect("quota refusal keeps the open quiet");
    assert_eq!(writer.unknown_calls(), vec![call("orphan")]);
    let _ = std::fs::remove_dir_all(&dir);
}

/// `open` without the unwrap, for locating the least budget a segment
/// set can be created at.
fn try_open(budget: u64, set_dir: &std::path::Path) -> Option<LockedSegmentWriter> {
    LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session(),
        corelib::writer::WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: budget,
        },
    )
    .ok()
    .map(|(writer, _)| writer)
}

/// A segment directory under its own parent. The quota root is the
/// *parent* of the segment directory, so two segment sets sharing one
/// parent share one budget and account for each other's bytes.
fn isolated(root: &std::path::Path, tag: &str) -> std::path::PathBuf {
    let parent = root.join(tag);
    std::fs::create_dir_all(&parent).unwrap();
    parent.join("set.segments")
}

/// "Reserve all or refuse; partial reservations never escape the gate"
/// and "the rejected call ... leaves no reservation behind" were never
/// measured. `exhaustion_rejects_dispatch_before_any_effect` opens a
/// budget that cannot admit *anything*, so every call is refused
/// whatever the gate does with the ones it took: a gate that reserved
/// intent, then failed on output, then returned without releasing would
/// pass that test unchanged.
///
/// Only a budget admitting real calls first can show that a *refused*
/// gate reserves zero, and only the right remaining room shows a
/// *partial* leak. A leak needs room for one class but not all three —
/// with no room the first reserve fails too, so a single saturated
/// budget catches nothing, and with room for all three nothing is
/// refused at all. The sweep walks the room down in sixteenths of an
/// admission, sampling that band instead of hoping one budget lands in
/// it, with a fresh isolated writer each time so nothing carries over.
///
/// The reservation and the creation floor are both measured, so no
/// earmark or header constant is hardcoded here.
#[test]
fn a_refused_admission_leaves_no_reservation_behind() {
    let dir = root("noleak");
    // A worst-case intent frame, so one class is a real share of the
    // reservation and the leak band is wide enough to sample.
    let intent = 8_192u64;
    let config = AdmissionConfig {
        max_output_bytes: 128,
    };

    // The least budget a segment set can be created at: below it the
    // refusal happens in creation and never reaches the gate.
    let (mut low, mut high) = (0u64, 1u64 << 20);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if try_open(mid, &isolated(&dir, &format!("f{mid:012}"))).is_some() {
            high = mid;
        } else {
            low = mid;
        }
    }
    let floor = high;
    assert!(floor > 0, "creation has a cost: {floor}");

    let mut calibration = open(&isolated(&dir, "cal"), 1 << 30, 1 << 20);
    let before = calibration.quota_total();
    calibration
        .admit_call(call("c-cal"), branch(), intent, config)
        .expect("an unlimited budget admits");
    let per_call = calibration.quota_total() - before;
    assert!(per_call > 0, "an admission reserves something: {per_call}");
    drop(calibration);

    let step = (per_call / 16).max(1);
    let mut refusals = 0usize;
    let mut admissions = 0usize;
    // Two admissions of room down to none: the threshold is at one, so
    // the sweep brackets it and then samples all the way below it,
    // where the room fits some classes but not all three.
    for k in 0..32u64 {
        let room = per_call * 2 - k * step;
        let mut writer = open(&isolated(&dir, &format!("s{k:02}")), floor + room, 1 << 20);
        let held = writer.quota_total();
        let free = writer.quota_available();
        match writer.admit_call(call(&format!("c-{k}")), branch(), intent, config) {
            Ok(_) => admissions += 1,
            Err(error) => {
                assert!(
                    matches!(error, WriterError::QuotaExceeded { .. }),
                    "k={k} at room {room} refused for another reason: {error}"
                );
                refusals += 1;
                assert_eq!(
                    writer.quota_total(),
                    held,
                    "k={k} at room {room}: the refused call reserved {} bytes of a \
                     reservation it never received",
                    writer.quota_total() as i64 - held as i64
                );
                assert_eq!(
                    writer.quota_available(),
                    free,
                    "k={k} at room {room}: and left {} fewer bytes for the next caller",
                    free as i64 - writer.quota_available() as i64
                );
            }
        }
    }
    assert!(
        refusals >= 8,
        "the sweep must sample the band, not one point in it: {refusals} refusals"
    );
    assert!(
        admissions >= 1,
        "and must admit at some budgets, or it proves nothing: {admissions} admissions"
    );
}

/// "Output past the bound fails the call closed (truncation is a
/// silent lie; refusal is visible)" and "settlement never exceeds the
/// reservation" were asserted only at comfortable distances from the
/// boundary. `admitted_call_settles_within_reservation` settles a
/// 32-byte payload and `oversize_output_fails_closed_then_terminal_failure`
/// blows past the bound by a wide margin, so nothing located the edge
/// between the two: a change to the earmark arithmetic could move it
/// and every test would still pass.
///
/// The edge is located by bisection rather than hardcoded, because the
/// point is that a boundary *exists* and is closed on the far side —
/// not that it sits at some particular byte. Each probe needs a fresh
/// writer: `settle_output` advances the call state on success, so a
/// single call can only answer one probe. Every refusal along the way
/// is checked to be a visible `RecordSize` rather than a quota error
/// or, worst, a silent truncation.
#[test]
fn output_past_its_reservation_bound_fails_closed() {
    let dir = root("bound");
    let intent = 8_192u64;
    let config = AdmissionConfig {
        max_output_bytes: 65_536,
    };

    let (mut low, mut high) = (0u64, 1u64 << 20);
    while high - low > 1 {
        let mid = low + (high - low) / 2;
        if try_open(mid, &isolated(&dir, &format!("f{mid:012}"))).is_some() {
            high = mid;
        } else {
            low = mid;
        }
    }
    let floor = high;

    let mut calibration = open(&isolated(&dir, "cal"), 1 << 30, 1 << 20);
    let before = calibration.quota_total();
    calibration
        .admit_call(call("c-cal"), branch(), intent, config)
        .expect("an unlimited budget admits");
    let per_call = calibration.quota_total() - before;
    drop(calibration);

    // Room for exactly one admission, so a settlement that drew more
    // than it reserved would have to push the session past budget —
    // which is the invariant the doc claims cannot happen.
    let budget = floor + per_call;
    let mut tag = 0usize;

    /// One call, admitted and dispatched, with `payload` bytes of
    /// output offered for settlement. Fresh state every time.
    let mut probe = |tag: &mut usize, payload: usize| -> Result<u64, WriterError> {
        *tag += 1;
        let mut writer = open(&isolated(&dir, &format!("p{tag:04}")), budget, 1 << 20);
        let token = writer
            .admit_call(call("c-1"), branch(), intent, config)
            .expect("the one admission that fits");
        writer
            .dispatch_intent(
                &token,
                &envelope(
                    1,
                    EventKind::CallAdmitted,
                    Some(token.id().clone()),
                    vec![1; 16],
                ),
            )
            .expect("intent draws from its own earmark");
        let settled = writer.settle_output(
            &token,
            &envelope(
                2,
                EventKind::Message,
                Some(token.id().clone()),
                vec![2; payload],
            ),
        );
        // Whatever happened, settlement must not have taken the
        // session past the budget it was admitted against.
        assert!(
            writer.quota_total() <= budget,
            "settlement took the session to {} over a {budget} budget at {payload} bytes",
            writer.quota_total()
        );
        match settled {
            Ok(_) => {
                writer
                    .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
                    .expect("a settled output closes");
                Ok(writer.quota_total())
            }
            Err(error) => Err(error),
        }
    };

    // Bisect for the largest payload that settles. The refusal side is
    // a `RecordSize`; a quota error here would contradict the doc.
    let (mut fits, mut refuses) = (0usize, 1usize << 20);
    while refuses - fits > 1 {
        let mid = fits + (refuses - fits) / 2;
        match probe(&mut tag, mid) {
            Ok(_) => fits = mid,
            Err(error) => {
                assert!(
                    matches!(error, WriterError::Journal(JournalError::RecordSize)),
                    "a refusal at {mid} bytes was {error:?}, not a visible RecordSize"
                );
                refuses = mid;
            }
        }
    }
    assert!(
        fits > 0,
        "something settles; a bound of zero would be a different bug"
    );

    // The far side: one byte more is refused, and refused *visibly* —
    // the output is not journaled, so the call is still awaiting a
    // close rather than half-settled.
    let mut writer = open(&isolated(&dir, "edge"), budget, 1 << 20);
    let token = writer
        .admit_call(call("c-1"), branch(), intent, config)
        .expect("the one admission that fits");
    writer
        .dispatch_intent(
            &token,
            &envelope(
                1,
                EventKind::CallAdmitted,
                Some(token.id().clone()),
                vec![1; 16],
            ),
        )
        .expect("intent draws from its own earmark");
    let refused = writer
        .settle_output(
            &token,
            &envelope(
                2,
                EventKind::Message,
                Some(token.id().clone()),
                vec![2; refuses],
            ),
        )
        .expect_err("one byte past the bound is refused");
    assert!(
        matches!(refused, WriterError::Journal(JournalError::RecordSize)),
        "the refusal is visible, not a quota error: {refused:?}"
    );
    // The call never advanced, so nothing was journaled for it: the
    // output record is still the next sequence the set expects.
    assert!(
        writer
            .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
            .is_err(),
        "the refused output left the call unsettled, so terminal is refused too"
    );
    let kinds = replay_kinds(&mut writer);
    assert_eq!(
        kinds,
        vec![(1, "admitted".to_string(), Some("c-1".to_string()))],
        "only the intent record is durable: {kinds:?}"
    );

    // And the boundary itself is a real edge, not a cliff: the byte
    // below it settles.
    let mut writer = open(&isolated(&dir, "edge-ok"), budget, 1 << 20);
    let token = writer
        .admit_call(call("c-1"), branch(), intent, config)
        .expect("the one admission that fits");
    writer
        .dispatch_intent(
            &token,
            &envelope(
                1,
                EventKind::CallAdmitted,
                Some(token.id().clone()),
                vec![1; 16],
            ),
        )
        .expect("intent draws from its own earmark");
    writer
        .settle_output(
            &token,
            &envelope(
                2,
                EventKind::Message,
                Some(token.id().clone()),
                vec![2; fits],
            ),
        )
        .expect("the last payload inside the bound settles");
    writer
        .settle_terminal(&token, branch(), CallOutcome::Settled, b"ok")
        .expect("and closes");
    assert!(
        writer.quota_total() <= budget,
        "a settlement at the bound stayed within budget: {}",
        writer.quota_total()
    );
}

/// An admitted call must be able to settle: the reservation covers
/// the FRAME the settlement charges — the envelope plus its base64
/// payload — not the payload alone. A payload that landed within an
/// envelope's worth of bytes of an allocation boundary fell outside
/// the reservation, and the settle was refused with RecordSize: the
/// call was lost on a size the admission had already accepted, and a
/// rollover turned that refusal into a dead call.
#[test]
fn a_settled_output_at_the_allocation_boundary_is_not_refused() {
    let dir = root("boundary-window");
    let set_dir = dir.join("set.segments");
    let mut writer = open(&set_dir, 1 << 22, 8192);
    // Fill the active segment so the output frame rolls over: the
    // rollover branch charges a fresh header on top of the frame, and
    // that is the branch that refused the frame it had admitted.
    writer
        .append(&envelope(1, EventKind::Message, None, vec![3; 3900]))
        .unwrap();
    let call_id = call("c-boundary");
    // 3068 raw bytes encode to 4092 base64 bytes: the payload sits
    // exactly on the allocation boundary, where the envelope's own
    // bytes used to push the frame past the reservation.
    let max_output_bytes = 3068u64;
    let token = writer
        .admit_call(
            call_id.clone(),
            branch(),
            200,
            AdmissionConfig { max_output_bytes },
        )
        .unwrap();
    writer
        .dispatch_intent(
            &token,
            &envelope(
                2,
                EventKind::CallAdmitted,
                Some(call_id.clone()),
                vec![1; 16],
            ),
        )
        .unwrap();
    let output = envelope(
        3,
        EventKind::Message,
        Some(call_id),
        vec![7; max_output_bytes as usize],
    );
    writer
        .settle_output(&token, &output)
        .expect("the reservation covers the frame it admitted");
}
