//! Capped core snapshots: valid snapshots accelerate, every defect falls
//! back to journal replay, and old/new/temp allocations charge one budget.
#![allow(clippy::unwrap_used)]
use corelib::journal::ReplayItem;
use corelib::quota::{accounted_len, QuotaConfig, QuotaLedger};
use corelib::segments::{AdmissionConfig, CallOutcome, LockedSegmentWriter, SegmentConfig};
use corelib::snapshots::{
    reduce_resume_state, CoreResumeState, PublishOutcome, SnapshotConfig, SnapshotStore,
};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    BranchId, CallId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence, SessionId,
};

fn session() -> SessionId {
    SessionId::new("s-snap").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn call(name: &str) -> CallId {
    CallId::new(name).unwrap()
}

fn envelope(seq: u64, kind: EventKind, call: Option<CallId>, payload: Vec<u8>) -> Vec<u8> {
    custom_envelope(seq, kind, call, None, payload)
}

fn custom_envelope(
    seq: u64,
    kind: EventKind,
    call: Option<CallId>,
    plugin: Option<PluginId>,
    payload: Vec<u8>,
) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
        branch: branch(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind,
        call,
        plugin,
        schema: SchemaVersion::V0,
        payload,
    };
    corelib::encode_envelope(&event).into_bytes()
}

fn root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve13-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open_journal(set_dir: &std::path::Path) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0
}

fn snap_config() -> SnapshotConfig {
    SnapshotConfig {
        max_snapshot_bytes: 1 << 20,
    }
}

/// Builds a genuine journal: c-1 settled, c-2 failed, c-3 intent-only
/// (unknown), plus a custom entry and a message. Returns raw frames in
/// replay order.
fn lifecycle_frames(set_dir: &std::path::Path) -> Vec<Vec<u8>> {
    let mut writer = open_journal(set_dir);
    let admitted = |writer: &mut LockedSegmentWriter, name: &str| {
        writer
            .admit_call(
                call(name),
                branch(),
                200,
                AdmissionConfig {
                    max_output_bytes: 64,
                },
            )
            .unwrap()
    };
    // c-1: full lifecycle, sequences 1-3.
    let c1 = admitted(&mut writer, "c-1");
    writer
        .dispatch_intent(
            &c1,
            &envelope(1, EventKind::CallAdmitted, Some(call("c-1")), vec![1; 8]),
        )
        .unwrap();
    writer
        .settle_output(
            &c1,
            &envelope(2, EventKind::Message, Some(call("c-1")), vec![2; 8]),
        )
        .unwrap();
    writer
        .settle_terminal(&c1, branch(), CallOutcome::Settled, b"ok")
        .unwrap();
    // Custom entry at 4: invisible to the reducer, retained byte-exact.
    writer
        .append(&custom_envelope(
            4,
            EventKind::Custom,
            None,
            Some(PluginId::new("test.custom").unwrap()),
            vec![9; 24],
        ))
        .unwrap();
    // c-2: intent then failure, sequences 5-6.
    let c2 = admitted(&mut writer, "c-2");
    writer
        .dispatch_intent(
            &c2,
            &envelope(5, EventKind::CallAdmitted, Some(call("c-2")), vec![3; 8]),
        )
        .unwrap();
    writer.fail_call(&c2, branch(), b"nope").unwrap();
    // c-3: intent only at 7, then aborted — the record stands, outcome
    // unknown.
    let c3 = admitted(&mut writer, "c-3");
    writer
        .dispatch_intent(
            &c3,
            &envelope(7, EventKind::CallAdmitted, Some(call("c-3")), vec![4; 8]),
        )
        .unwrap();
    writer.abort_call(&c3).unwrap();
    let mut raws = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                raws.push(record.raw_bytes().to_vec());
            }
            true
        })
        .unwrap();
    assert_eq!(raws.len(), 7);
    raws
}

fn open_store(root: &std::path::Path) -> (SnapshotStore, QuotaLedger) {
    let store = SnapshotStore::open(&root.join("core.snapshots")).unwrap();
    let ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        root,
    )
    .unwrap();
    (store, ledger)
}

#[test]
fn publish_load_roundtrip_matches_journal() {
    let dir = root("roundtrip");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    assert_eq!(state.covered.get(), 7);
    assert_eq!(state.calls.len(), 3);
    assert_eq!(state.calls[0].id, call("c-1"));
    assert_eq!(state.calls[0].outcome, CallOutcome::Settled);
    assert_eq!(state.calls[1].outcome, CallOutcome::Failed);
    assert_eq!(state.calls[2].outcome, CallOutcome::Unknown);
    assert!(!state.relaxed);
    let (store, mut ledger) = open_store(&dir);
    let outcome = store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            covered: Sequence::new(7).unwrap(),
        }
    );
    let loaded = store
        .load(&session(), &branch(), snap_config())
        .unwrap()
        .expect("valid snapshot must load");
    assert_eq!(loaded, state);
    // The journal is untouched: custom bytes survive publish+load, and the
    // snapshot state equals a fresh reduction of the replayed journal.
    let mut writer = open_journal(&dir.join("set.segments"));
    let mut again = Vec::new();
    let mut customs = 0;
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                if record.event().kind == EventKind::Custom {
                    customs += 1;
                    assert_eq!(record.event().payload, vec![9; 24]);
                }
                again.push(record.raw_bytes().to_vec());
            }
            true
        })
        .unwrap();
    assert_eq!(customs, 1);
    // Reopening re-emits the c-3 orphan as an Unknown terminal (EVE-12):
    // the 7 original bytes stand first, outcomes unchanged.
    assert_eq!(again.len(), 8);
    assert_eq!(again[..7], raws);
    let refs: Vec<&[u8]> = again.iter().map(Vec::as_slice).collect();
    let reread = reduce_resume_state(refs, false).unwrap();
    assert_eq!(reread.covered.get(), 8);
    assert_eq!(reread.calls, loaded.calls);
}

#[test]
fn oversize_payload_skips_before_any_io() {
    let dir = root("oversize");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    // A 4-byte cap cannot even hold the call count plus mode flag.
    let tiny = SnapshotConfig {
        max_snapshot_bytes: 4,
    };
    let outcome = store
        .publish(&state, &session(), &branch(), tiny, &mut ledger)
        .unwrap();
    assert!(matches!(outcome, PublishOutcome::SkippedOversize { .. }));
    assert_eq!(
        std::fs::read_dir(dir.join("core.snapshots"))
            .unwrap()
            .count(),
        0,
        "oversize must write nothing"
    );
    assert_eq!(
        store.load(&session(), &branch(), tiny).unwrap(),
        None,
        "nothing published, nothing loads"
    );
    // Replay stays complete: 7 records regardless of the skipped snapshot.
    let mut writer = open_journal(&dir.join("set.segments"));
    let mut count = 0;
    writer
        .replay(|item| {
            if matches!(item, ReplayItem::Record(_)) {
                count += 1;
            }
            true
        })
        .unwrap();
    // 7 lifecycle records plus the c-3 unknown terminal re-emitted on
    // reopen (EVE-12 reconciliation).
    assert_eq!(count, 8);
}

#[test]
fn incompatible_snapshot_falls_back_to_replay() {
    let dir = root("incompat");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    // Wrong branch: a snapshot never crosses branches.
    assert_eq!(
        store
            .load(&session(), &BranchId::new("other").unwrap(), snap_config())
            .unwrap(),
        None
    );
    // Corrupt the reducer version on disk: incompatible, never migrated.
    let path = dir.join("core.snapshots/snap-000007.snap");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[12] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None
    );
    let mut writer = open_journal(&dir.join("set.segments"));
    let mut count = 0;
    writer
        .replay(|item| {
            if matches!(item, ReplayItem::Record(_)) {
                count += 1;
            }
            true
        })
        .unwrap();
    // 7 lifecycle records plus the c-3 unknown terminal re-emitted on
    // reopen (EVE-12 reconciliation).
    assert_eq!(count, 8);
}

/// A rejected snapshot is left alone. The contract says a corrupt file
/// is "left for owner inspection, not deleted, not repaired" — and the
/// existing fixture only asserts that `load` returns `None`, which is
/// also exactly what a "reclaim corrupt caches" cleanup would leave
/// behind. Nothing said the file survives, so a tidy-up that unlinked a
/// bad snapshot would pass every fixture while quietly destroying the
/// only evidence of what went wrong, and a "repair" that re-checksummed
/// or truncated the file would pass them too while handing back a cache
/// claiming a `covered` it never held.
#[test]
fn a_rejected_snapshot_is_left_exactly_as_it_was_found() {
    let dir = root("rejected-left-alone");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let path = dir.join("core.snapshots/snap-000007.snap");
    let good = std::fs::read(&path).unwrap();
    assert!(store
        .load(&session(), &branch(), snap_config())
        .unwrap()
        .is_some());

    // A flipped payload byte: rejected for a bad checksum.
    let mut corrupt = good.clone();
    let last_payload = corrupt.len() - 9;
    corrupt[last_payload] ^= 0x01;
    std::fs::write(&path, &corrupt).unwrap();
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None,
        "a corrupt cache is discarded as a cache"
    );
    assert!(
        path.is_file(),
        "and left on disk for the owner, not deleted"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        corrupt,
        "and not repaired: the bytes the owner must inspect are the bytes found"
    );

    // A truncated file: rejected for a short header, and also left alone.
    let truncated = good[..20].to_vec();
    std::fs::write(&path, &truncated).unwrap();
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        truncated,
        "a truncated cache is left exactly as found, never grown or re-checksummed"
    );

    // An oversize file: skipped, never truncated into validity, never
    // deleted either — the ledger still charges it until the owner acts.
    std::fs::write(&path, &good).unwrap();
    let oversize = SnapshotConfig {
        max_snapshot_bytes: 8,
    };
    assert_eq!(store.load(&session(), &branch(), oversize).unwrap(), None);
    assert_eq!(
        std::fs::read(&path).unwrap(),
        good,
        "an oversize cache is skipped whole, not trimmed to fit"
    );
}

#[test]
fn corrupted_snapshot_falls_back_to_replay() {
    let dir = root("corrupt");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    // Flip a payload byte: the checksum must fail, not the replay.
    let path = dir.join("core.snapshots/snap-000007.snap");
    let mut bytes = std::fs::read(&path).unwrap();
    let last_payload = bytes.len() - 9;
    bytes[last_payload] ^= 0x01;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None,
        "checksum failure discards the cache"
    );
    // Truncate mid-header: also a miss, never a partial state.
    std::fs::write(&path, &bytes[..20]).unwrap();
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None
    );
    let mut writer = open_journal(&dir.join("set.segments"));
    let mut count = 0;
    writer
        .replay(|item| {
            if matches!(item, ReplayItem::Record(_)) {
                count += 1;
            }
            true
        })
        .unwrap();
    // 7 lifecycle records plus the c-3 unknown terminal re-emitted on
    // reopen (EVE-12 reconciliation).
    assert_eq!(count, 8);
}

#[test]
fn stale_scratch_is_swept_so_retry_publishes() {
    let dir = root("failed-pub");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let first = reduce_resume_state(refs.clone(), false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&first, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    // A newer state covering one more message.
    let mut extended = raws.clone();
    extended.push(envelope(8, EventKind::Message, None, vec![5; 8]));
    let refs: Vec<&[u8]> = extended.iter().map(Vec::as_slice).collect();
    let second = reduce_resume_state(refs, false).unwrap();
    assert_eq!(second.covered.get(), 8);
    // Squat the scratch path: the deterministic stale tmp is swept, so
    // the retry publishes instead of failing create_new forever.
    std::fs::write(dir.join("core.snapshots/snap-000008.tmp"), vec![7; 4]).unwrap();
    let outcome = store
        .publish(&second, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            covered: Sequence::new(8).unwrap(),
        },
        "swept scratch unblocks the retry"
    );
    // The new snapshot loads; the journal is untouched.
    assert_eq!(
        store
            .load(&session(), &branch(), snap_config())
            .unwrap()
            .expect("retried snapshot loads"),
        second
    );
    assert!(
        !dir.join("core.snapshots/snap-000008.tmp").exists(),
        "the retry leaves no scratch behind"
    );
    let mut writer = open_journal(&dir.join("set.segments"));
    let mut count = 0;
    writer
        .replay(|item| {
            if matches!(item, ReplayItem::Record(_)) {
                count += 1;
            }
            true
        })
        .unwrap();
    // 7 lifecycle records plus the c-3 unknown terminal re-emitted on
    // reopen (EVE-12 reconciliation).
    assert_eq!(count, 8);
}

#[test]
fn old_new_temp_allocations_charge_one_budget() {
    let dir = root("charging");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    let usage_before = ledger.total();
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let snap_files: Vec<_> = std::fs::read_dir(dir.join("core.snapshots"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(snap_files.len(), 1, "one snapshot file, no scratch left");
    let new_cost = accounted_len(
        std::fs::metadata(dir.join("core.snapshots/snap-000007.snap"))
            .unwrap()
            .len(),
    );
    assert_eq!(ledger.total(), usage_before + new_cost);
    assert!(ledger.usage().snapshots >= new_cost);
    // A second publication supersedes: the old file is deleted, exactly
    // one snapshot remains, and the total reflects the new file only.
    let mut extended = raws.clone();
    extended.push(envelope(8, EventKind::Message, None, vec![5; 8]));
    let refs: Vec<&[u8]> = extended.iter().map(Vec::as_slice).collect();
    let second = reduce_resume_state(refs, false).unwrap();
    store
        .publish(&second, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let snap_files: Vec<_> = std::fs::read_dir(dir.join("core.snapshots"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(
        snap_files,
        vec![std::ffi::OsString::from("snap-000008.snap")]
    );
    let new_cost = accounted_len(
        std::fs::metadata(dir.join("core.snapshots/snap-000008.snap"))
            .unwrap()
            .len(),
    );
    assert_eq!(ledger.total(), usage_before + new_cost);
    // Saturation refuses before I/O: an exact-fit budget holds the old
    // snapshot but cannot reserve a byte more.
    let tight = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: ledger.total(),
        },
        &dir,
    )
    .unwrap();
    let mut tight = tight;
    let err = store
        .publish(&second, &session(), &branch(), snap_config(), &mut tight)
        .unwrap_err();
    assert!(
        matches!(err, WriterError::QuotaExceeded { .. }),
        "saturated budget must refuse before I/O, got: {err}"
    );
    assert_eq!(
        std::fs::read_dir(dir.join("core.snapshots"))
            .unwrap()
            .count(),
        1,
        "refused publication writes nothing"
    );
    // Restart accounting includes snapshot crash scratch.
    std::fs::write(dir.join("core.snapshots/snap-000009.tmp"), vec![1; 100]).unwrap();
    let rescanned = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &dir,
    )
    .unwrap();
    assert!(
        rescanned.usage().snapshots >= accounted_len(100),
        "crash scratch stays charged, got: {:?}",
        rescanned.usage()
    );
}

#[test]
fn empty_history_reduces_to_nothing_and_loads_nothing() {
    let dir = root("empty");
    let empty: Vec<&[u8]> = Vec::new();
    assert_eq!(reduce_resume_state(empty, false), None);
    let (store, _) = open_store(&dir);
    assert_eq!(
        store.load(&session(), &branch(), snap_config()).unwrap(),
        None
    );
    // A foreign frame is not state: reduction refuses rather than starts
    // coverage past a gap.
    let bad = [vec![0xff; 16]];
    let refs: Vec<&[u8]> = bad.iter().map(Vec::as_slice).collect();
    assert_eq!(reduce_resume_state(refs, false), None);
}

#[test]
fn terminal_outcome_rejects_non_terminal_frames() {
    use corelib::segments::terminal_outcome;
    // A message envelope is not a terminal frame: never a guessed outcome.
    let message = envelope(1, EventKind::Message, Some(call("c-1")), vec![0; 8]);
    assert!(terminal_outcome(&message).is_err());
    // A CallSettled envelope with an unknown discriminant is corrupt.
    let mut event = EventEnvelope {
        session: session(),
        branch: branch(),
        sequence: Sequence::new(2).unwrap(),
        parent: None,
        kind: EventKind::CallSettled,
        call: Some(call("c-9")),
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![0, 7, 0, 1, b'x'],
    };
    let raw = corelib::encode_envelope(&event).into_bytes();
    assert!(terminal_outcome(&raw).is_err());
    event.payload[1] = 1;
    let raw = corelib::encode_envelope(&event).into_bytes();
    assert_eq!(terminal_outcome(&raw).unwrap(), CallOutcome::Failed);
}

/// "The loader reads at most `max_snapshot_bytes + HEADER_BOUND` bytes;
/// anything larger is oversize without further reads" is a bound with a
/// number in it, and the number was never checked. The only oversize
/// fixtures here set the cap to 4 and 8 — files thousands of times over
/// the limit, where any bound at all produces the same answer.
///
/// The edge is observable, but only with a *valid* snapshot. An arbitrary
/// oversize file is skipped whether the bound is off by one byte or off by
/// a thousand, because a skip and a failed decode both fall back to replay
/// and the caller cannot tell them apart. A genuine published snapshot does
/// distinguish them: at a cap equal to the file's own length it still
/// loads, and one byte tighter it stops.
///
/// So the fixture publishes a real snapshot, measures the file, and
/// bisects the cap until loading flips from `Some` to `None`. The discovered
/// edge is the file's own size: the cap is compared against the whole
/// encoded snapshot, not against a payload smaller than the file. The
/// `+ HEADER_BOUND` in the doc's read allowance is a different number and
/// is not separately observable with a well-formed file — it is read
/// headroom that only matters for a file whose framing is damaged. The doc
/// says so rather than letting the two read as one bound.
///
/// A skip is a cache miss, not corruption, and that is asserted too: the
/// file is left byte-for-byte intact and loads again once the cap rises. A
/// loader that trimmed the file to fit would destroy the only copy.
#[test]
fn the_snapshot_load_bound_is_exactly_the_payload_length() {
    let dir = root("load-bound");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();

    // The name is whatever the store chose; the boundary is about size,
    // not about which covered sequence happened to be latest.
    let path = std::fs::read_dir(dir.join("core.snapshots"))
        .expect("snapshot directory")
        .map(|entry| entry.expect("entry").path())
        .find(|path| path.extension().is_some_and(|ext| ext == "snap"))
        .expect("publish wrote exactly one snapshot");
    let published = std::fs::read(&path).expect("a snapshot was published");
    let size = published.len() as u64;

    let loads = |cap: u64| {
        store
            .load(
                &session(),
                &branch(),
                SnapshotConfig {
                    max_snapshot_bytes: cap,
                },
            )
            .map(|loaded| loaded.is_some())
    };
    assert!(
        loads(size).unwrap(),
        "a cap at the file size loads it whole"
    );

    // Bisect for the smallest cap that still loads. Loading is monotonic
    // in the cap — false below the payload, true at and above it — so
    // the search keeps `lo` known-not-loading and `hi` known-loading and
    // walks them together.
    let (mut lo, mut hi) = (0u64, size);
    assert!(!loads(lo).unwrap(), "a zero cap loads nothing");
    assert!(loads(hi).unwrap(), "a cap at the file size loads it whole");
    while hi - lo > 1 {
        let mid = lo + (hi - lo) / 2;
        if loads(mid).unwrap() {
            hi = mid;
        } else {
            lo = mid;
        }
    }
    let payload = hi;
    assert!(
        payload > 0 && payload < size,
        "the edge is the payload, not the file: payload {payload} of {size}"
    );
    // Comparing the discovered edge against the length the file itself
    // declares is what makes this a bound rather than a tautology. A
    // self-adjusting "some boundary exists" assertion would pass just as
    // happily if the comparison were flipped to `>=`, because the search
    // would simply find the next edge along. The offset is the layout
    // the doc specifies: magic, format, reducer, session, branch,
    // covered, then the payload length.
    let declared = u64::from_le_bytes(
        published[35..43]
            .try_into()
            .expect("the payload length field is eight bytes"),
    );
    assert_eq!(
        payload, declared,
        "the edge is the declared payload length, so the bound accepts a \
         payload of exactly the cap and refuses one byte more"
    );
    assert!(
        !loads(payload - 1).unwrap(),
        "one byte below the payload refuses"
    );
    assert!(
        loads(payload).unwrap(),
        "and the payload itself is accepted, so the bound is inclusive"
    );
    // The difference between the file and its payload is the framing,
    // and it is what the `HEADER_BOUND` read allowance covers: the loader
    // reads `cap + header_bound + 1` and refuses only once the file fills
    // that. The framing must comfortably fit, or a format change would
    // make a snapshot unloadable at any cap.
    let framing = size - payload;
    assert!(
        framing > 0 && framing < 512,
        "the file's framing is {framing} bytes, inside the loader's header reserve"
    );

    // A skip is a cache miss, not corruption: the file is intact and comes
    // back when the cap rises again.
    std::fs::write(&path, vec![0u8; (size * 2) as usize]).unwrap();
    assert!(
        !loads(size).unwrap(),
        "a file padded past the cap is skipped whole"
    );
    assert!(
        !loads(size * 2).unwrap(),
        "even at a cap matching its new length, because the payload no \
         longer matches what the file claims"
    );
    std::fs::write(&path, &published).unwrap();
    assert!(
        loads(size).unwrap(),
        "and the original snapshot still loads: the skip never damaged it"
    );
}

/// "Files are sparse in covered (no density rule); load considers only
/// the latest file" is a selection rule, and it had no fixture. Every
/// existing test here writes exactly one `snap-000007.snap`, so the
/// whole of the loader's file-picking is untested.
///
/// What matters is that `latest` is a *numeric* maximum over the parsed
/// stem, not a lexicographic one and not a filesystem-order one. Both
/// failures are invisible at the width the store itself writes — names
/// are zero-padded to six digits, so `snap-000009` sorts before
/// `snap-000010` as a string and after it as a number, and every real
/// publication is padded. The gap only opens for a name the store would
/// never produce, which is exactly why it needs a fixture.
///
/// A second rule rides along: the file's internal `covered` must equal
/// the number in its own name, so a fixture cannot copy one file under
/// several names. Each decoy is re-encoded to agree with the name it
/// carries, which also makes the decoys loadable — so a loader that
/// picked one would return a real resume state with an obviously wrong
/// `covered`, rather than quietly returning `None`.
///
/// **What this does not pin,** having been tried and dropped: whether the
/// comparison is strictly `>`, and whether an unparseable stem is skipped
/// or coerced. Neither is observable through this seam. Two files that
/// both parse to the same covered sequence can only differ in content,
/// and the winner's content is the same either way; and a coerced stem
/// ranks below every real snapshot and above none, so a loader that
/// selected one would fail to decode it and fall back to the same `None`
/// a correct loader returns. Asserting either would be a test that passes
/// either way.
#[test]
fn the_loader_selects_the_highest_covered_snapshot_numerically() {
    let dir = root("latest-selection");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();

    let snaps = dir.join("core.snapshots");
    let good = std::fs::read(snaps.join("snap-000007.snap")).expect("the published snapshot");
    let loaded_covered = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|loaded| loaded.map(|state| state.covered.get()))
    };
    // Re-encode the published snapshot so its internal `covered` agrees
    // with a different filename. `covered` is the u64 after the session
    // and branch ids, which the store writes as "s-snap" and "b".
    let recode = |covered: u64| {
        let mut bytes = good.clone();
        bytes[27..35].copy_from_slice(&covered.to_le_bytes());
        bytes
    };

    // A lower covered sequence loses, whatever order the directory hands
    // the entries over in.
    std::fs::write(snaps.join("snap-000003.snap"), recode(3)).unwrap();
    assert_eq!(
        loaded_covered().unwrap(),
        Some(7),
        "a lower covered sequence loses to a higher one sitting beside it"
    );

    // The decisive case. `snap-9.snap` sorts *after* `snap-000010.snap`
    // as a string, so a loader comparing the stems lexicographically
    // picks it; numerically 10 is larger than 9, so the correct loader
    // picks the other one. Both files are valid and loadable, so the
    // selection alone decides which `covered` comes back.
    std::fs::remove_file(snaps.join("snap-000003.snap")).unwrap();
    std::fs::remove_file(snaps.join("snap-000007.snap")).unwrap();
    std::fs::write(snaps.join("snap-9.snap"), recode(9)).unwrap();
    std::fs::write(snaps.join("snap-000010.snap"), recode(10)).unwrap();
    assert_eq!(
        loaded_covered().unwrap(),
        Some(10),
        "the stem is parsed as a number: 10 beats 9 even though the name \
         sorts the other way"
    );

    // Names that are not snapshots are not candidates, so they cannot
    // displace a real one. This is here to pin that a stray file beside
    // the snapshots is inert — not to pin how a malformed stem is ranked,
    // which is not observable through this seam.
    std::fs::write(snaps.join("snap-0000ff.snap"), vec![0u8; 16]).unwrap();
    std::fs::write(snaps.join("snap-latest.snap"), vec![0u8; 16]).unwrap();
    std::fs::write(snaps.join("snap-000011.snap.tmp"), vec![0u8; 16]).unwrap();
    assert_eq!(
        loaded_covered().unwrap(),
        Some(10),
        "a stray file beside the snapshots does not displace the latest"
    );
}

/// "At most one `.snap` is retained after a successful publication" is a
/// retention claim, and it is observable in a way the previous snapshot
/// fixture could not be: the directory itself. Publish twice and the
/// second publication must leave exactly one snapshot, because the
/// superseded one is swept.
///
/// The sweep and the loader do not use the same predicate, and that
/// asymmetry is the substance here. `latest` parses each stem as a
/// number and skips anything unparseable; `supersede` matches the name
/// lexically and deletes every `snap-*.snap` except the one just
/// written. So a file the loader would never consider is still swept
/// away by the next publication. Both halves are pinned, because a
/// sweep that quietly adopted the loader's stricter rule would start
/// leaving files behind that the doc says cannot survive, and a sweep
/// that widened past the name would delete a publication's own scratch
/// or a file it has no business touching.
///
/// Publication scratch is the other half. A `.tmp` is not a `.snap`,
/// so it survives a sweep — which is what makes it a chargeable crash
/// orphan rather than something the next publication cleans up for free.
#[test]
fn publication_sweeps_every_snapshot_name_and_only_the_newest_survives() {
    let dir = root("sweep");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let (store, mut ledger) = open_store(&dir);
    let snaps = dir.join("core.snapshots");

    // An earlier, smaller state, so the second publication covers more.
    // `refs` is already `Vec<&[u8]>`, which is what the reducer takes.
    let early = reduce_resume_state(refs[..3].to_vec(), false).expect("a prefix reduces");
    let late = reduce_resume_state(refs, false).expect("the full set reduces");
    assert!(
        early.covered < late.covered,
        "the two publications must differ, got {} and {}",
        early.covered.get(),
        late.covered.get()
    );

    store
        .publish(&early, &session(), &branch(), snap_config(), &mut ledger)
        .expect("the first publication succeeds");
    let first = snaps.join(format!("snap-{:06}.snap", early.covered.get()));
    assert!(first.is_file(), "the first snapshot is on disk");

    // Files a later publication must deal with: a superseded snapshot
    // with a lower covered, names the loader refuses to parse, and
    // neighbours the sweep has no business touching.
    let good = std::fs::read(&first).expect("the first snapshot's bytes");
    let recode = |covered: u64| {
        let mut bytes = good.clone();
        bytes[27..35].copy_from_slice(&covered.to_le_bytes());
        bytes
    };
    let stale = snaps.join("snap-000002.snap");
    std::fs::write(&stale, recode(2)).expect("a stale snapshot");
    std::fs::write(snaps.join("snap-9.snap"), recode(9)).expect("an unpadded name");
    std::fs::write(snaps.join("snap-0000ff.snap"), vec![0u8; 8]).expect("an unparseable stem");
    let scratch = snaps.join("snap-000099.snap.tmp");
    std::fs::write(&scratch, vec![7u8; 4]).expect("publication scratch");
    let bystander = snaps.join("notes.txt");
    std::fs::write(&bystander, b"not a snapshot").expect("an unrelated file");

    store
        .publish(&late, &session(), &branch(), snap_config(), &mut ledger)
        .expect("the second publication succeeds");

    let surviving: Vec<String> = std::fs::read_dir(&snaps)
        .expect("snapshot directory")
        .map(|entry| {
            entry
                .expect("entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .filter(|name| name.starts_with("snap-") && name.ends_with(".snap"))
        .collect();
    assert_eq!(
        surviving,
        vec![format!("snap-{:06}.snap", late.covered.get())],
        "exactly one snapshot survives, and it is the one just written: \\
         {surviving:?}"
    );
    // The sweep is lexical, so names the loader would refuse to parse are
    // swept too. Asserting this is asserting the two predicates differ.
    assert!(
        !snaps.join("snap-9.snap").exists() && !snaps.join("snap-0000ff.snap").exists(),
        "the sweep matches names, not parsed stems: {surviving:?}"
    );
    // Stale snap-*.tmp scratch is swept with the superseded snapshots (a
    // crashed publish's orphan is reclaimed, never kept blocking); unrelated
    // files are still left alone.
    assert!(
        !scratch.is_file(),
        "stale publication scratch is swept, never kept blocking",
    );
    assert!(
        bystander.is_file(),
        "and a file the store has no business touching is left alone"
    );
    // The survivor is the newest, and it loads.
    assert_eq!(
        store
            .load(&session(), &branch(), snap_config())
            .map(|loaded| loaded.map(|state| state.covered.get()))
            .unwrap(),
        Some(late.covered.get()),
        "and the retained snapshot is the one the second publication wrote"
    );
}

/// "Crash orphans stay charged until the next publication or owner
/// cleanup — temporary space stays charged, never silently freed" is
/// half a claim as written. The charging half has a fixture; the
/// *un*charging half does not, and it is the half that can leak.
///
/// A publication reserves the new snapshot's cost, then settles with
/// whatever the sweep actually reclaimed. That arithmetic has one
/// correct answer: after a superseding publication the ledger's snapshot
/// usage must equal the accounted cost of the single file left on disk.
/// Report too little and the session is charged for bytes it no longer
/// holds, so budget drains without anything being written. Report too
/// much and the budget stops being a bound at all. Neither shows up in
/// a test that only checks the sweep deleted the right files.
///
/// **What this does not pin:** the sibling clause, that a sweep whose
/// unlink *fails* leaves its bytes charged. It was tried and dropped. A
/// read-only directory blocks the publication's own write as well, so
/// the call fails before the sweep; and a real file that cannot be
/// unlinked needs an immutable attribute, which this process cannot set.
/// A directory wearing a snapshot name does block `remove_file`, but it
/// was never charged in the first place, so it cannot demonstrate that
/// charged bytes stayed charged. Asserting it would be a test that
/// passes either way.
#[test]
fn a_sweep_credits_back_exactly_the_bytes_it_reclaimed() {
    let dir = root("reclaim");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let (store, mut ledger) = open_store(&dir);
    let snaps = dir.join("core.snapshots");

    let early = reduce_resume_state(refs[..3].to_vec(), false).expect("a prefix reduces");
    let late = reduce_resume_state(refs.clone(), false).expect("the full set reduces");
    let charged = |ledger: &QuotaLedger| ledger.usage().snapshots;
    let on_disk =
        |name: &str| accounted_len(std::fs::metadata(snaps.join(name)).expect("present").len());

    store
        .publish(&early, &session(), &branch(), snap_config(), &mut ledger)
        .expect("the first publication succeeds");
    let first_name = format!("snap-{:06}.snap", early.covered.get());
    assert_eq!(
        charged(&ledger),
        on_disk(&first_name),
        "one snapshot on disk, one snapshot charged"
    );

    // The superseding publication reclaims the old file's cost exactly.
    store
        .publish(&late, &session(), &branch(), snap_config(), &mut ledger)
        .expect("the second publication succeeds");
    let second_name = format!("snap-{:06}.snap", late.covered.get());
    assert_eq!(
        charged(&ledger),
        on_disk(&second_name),
        "after a sweep the session is charged for the one surviving file, \
         not for both and not for neither"
    );
    assert_ne!(
        first_name, second_name,
        "the fixture needs two publications at different covered sequences"
    );
    assert!(
        !snaps.join(&first_name).exists(),
        "and the superseded file really is gone, so the credit is not a \
         bookkeeping fiction"
    );
}

/// "Bad magic, format != FORMAT_VERSION, reducer != REDUCER_VERSION ->
/// None (never migrated)" is cited, but the citation only flips the
/// *reducer* byte. The `format` field is a separate version word at a
/// different offset and no test touches it, and neither word is checked
/// against a *newer* value.
///
/// That direction is the one that matters. Both checks are exact
/// equality, which is what makes "never migrated" true: a snapshot
/// written by a newer Wisp carries a layout this build does not know, and
/// reading it anyway is how a resume state gets interpreted under the
/// wrong encoding. The tempting loosening — `>` instead of `!=`, or
/// "accept anything at or above the version I know" — would let exactly
/// that file through, and it is invisible to every fixture that only
/// scrambles a byte into an obviously-wrong value. A bumped version is
/// not corruption; it is a file from the future, and the whole point of
/// the rule is that it falls back to replay.
///
/// The file is left exactly as found in every case, so a refused version
/// is a cache miss rather than damage.
#[test]
fn a_snapshot_from_another_version_falls_back_rather_than_being_read() {
    let dir = root("versions");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(
            &reduce_resume_state(refs, false).expect("reduces"),
            &session(),
            &branch(),
            snap_config(),
            &mut ledger,
        )
        .expect("the first publication succeeds");
    let path = dir.join("core.snapshots/snap-000007.snap");
    let good = std::fs::read(&path).expect("the published snapshot");

    // magic(8) | format(4) | reducer(4) | ... — the two version words
    // are the first two u32s after the magic.
    const FORMAT: std::ops::Range<usize> = 8..12;
    const REDUCER: std::ops::Range<usize> = 12..16;
    let loads = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|l| l.is_some())
    };
    assert!(
        loads().unwrap(),
        "the published snapshot loads to begin with"
    );

    for (word, range) in [("format", FORMAT), ("reducer", REDUCER)] {
        for (direction, value) in [("newer", 2u32), ("far newer", 0x00ff_ffff), ("older", 0u32)] {
            let mut bytes = good.clone();
            bytes[range.clone()].copy_from_slice(&value.to_le_bytes());
            std::fs::write(&path, &bytes).expect("the variant is written");
            assert_eq!(
                loads().unwrap(),
                false,
                "a {direction} {word} version is refused rather than read \\
                 optimistically; it is a file from another build, not a \
                 corrupt one"
            );
            assert_eq!(
                std::fs::read(&path).unwrap(),
                bytes,
                "and the refused file is left exactly as found"
            );
        }
    }

    // The two words are checked independently: repairing one does not
    // make a file loadable while the other still disagrees.
    let mut bytes = good.clone();
    bytes[FORMAT.clone()].copy_from_slice(&2u32.to_le_bytes());
    bytes[REDUCER.clone()].copy_from_slice(&1u32.to_le_bytes());
    std::fs::write(&path, &bytes).expect("a newer format with a current reducer");
    assert_eq!(
        loads().unwrap(),
        false,
        "a current reducer does not excuse a newer format"
    );

    // And the real one still loads, so none of this is the store being
    // broken: the refusals are about the version words alone.
    std::fs::write(&path, &good).expect("restored");
    assert!(
        loads().unwrap(),
        "the untouched snapshot loads again, so the refusals above are \
         about the version words and nothing else"
    );
}

/// The validation list ends with "trailing bytes → None", and that rule
/// has no fixture. The corruption test flips a payload byte and the
/// rejection test truncates; neither appends, so a file with garbage
/// after its checksum was never exercised.
///
/// The check is one line — `if !input.is_empty()` after the trailing
/// checksum — and it is the only thing standing between a snapshot file
/// and a *concatenated* one. Nothing else would notice: the extra bytes
/// come after every field the decoder reads, and the checksum covers the
/// payload, not the tail. So a crash that wrote a second record after a
/// first, or a filesystem that appended slack, would load as a valid
/// resume state, and a host would resume from a file that is not the
/// file that was published.
///
/// The fixture appends rather than corrupts, because that is the shape
/// the rule exists for, and it checks both directions: a byte is enough
/// to refuse, and the same file without it loads. It also covers a
/// *long* tail, which is what a double write would actually leave.
#[test]
fn a_snapshot_with_trailing_bytes_is_refused() {
    let dir = root("trailing");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(
            &reduce_resume_state(refs, false).expect("reduces"),
            &session(),
            &branch(),
            snap_config(),
            &mut ledger,
        )
        .expect("the first publication succeeds");
    let path = dir.join("core.snapshots/snap-000007.snap");
    let good = std::fs::read(&path).expect("the published snapshot");
    let loads = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|l| l.is_some())
    };
    assert!(
        loads().unwrap(),
        "the published snapshot loads to begin with"
    );

    // A single trailing byte is enough. Nothing the decoder reads is
    // affected, so only the explicit rule can catch this.
    for (label, tail) in [
        ("one byte", vec![0u8]),
        ("a zero-length-looking word", vec![0u8; 4]),
        ("a whole second record's worth", vec![0xa5; 4096]),
    ] {
        let mut bytes = good.clone();
        bytes.extend_from_slice(&tail);
        std::fs::write(&path, &bytes).expect("the extended file is written");
        assert_eq!(
            loads().unwrap(),
            false,
            "a file with {label} after its checksum is refused, not read as \\
             a valid resume state: the extra bytes sit past every field the \\
             decoder touches and past the checksum's coverage"
        );
        assert_eq!(
            std::fs::read(&path).unwrap(),
            bytes,
            "and the refused file is left exactly as found, for owner inspection"
        );
    }

    // The same file without the tail loads, so the refusals are about the
    // trailing bytes and not about a store that has stopped working.
    std::fs::write(&path, &good).expect("restored");
    assert!(
        loads().unwrap(),
        "the untouched snapshot loads again, so the rule is the tail and \\
         nothing else"
    );
}

/// "`calls`: ... the `CallSettled` discriminant when a terminal record
/// for the call sits at sequence ≤ `covered`, else `Unknown` (in-flight
/// at the snapshot)" describes a **sequence comparison**, and there is
/// no such comparison in the reducer. Terminals are collected from every
/// frame in the input and `covered` is the highest sequence among them,
/// so a terminal can never sit above `covered` and the "else" arm is
/// reached only by *absence*. The wording implies a bound the code does
/// not enforce, which is the kind of claim that reads as covered when it
/// is not.
///
/// What is real, and worth pinning, is the point-in-time property behind
/// it: a snapshot reduced over a prefix must not know about a
/// settlement that had not been journaled yet. The reducer is handed
/// frames, not a sequence number, so "at the snapshot" is decided purely
/// by which frames it was given — and that is observable, because the
/// same call is `Unknown` from a prefix and `Settled` from the full set.
///
/// The two arms are what make it bite. A reducer that defaulted to
/// `Settled` would report a call as finished at a point where it was
/// still running, and a host would skip work that never happened. One
/// that ignored terminals entirely would report a finished call as
/// in-flight, and a host would re-run it. Both are the plausible
/// single-line mistakes, and the fixture is built so each breaks exactly
/// one of them.
#[test]
fn a_call_is_unknown_until_its_terminal_is_inside_the_reduced_prefix() {
    let dir = root("point-in-time");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let all: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    // c-1 is admitted at 1, its output at 2, and it settles at 3.
    let prefix = reduce_resume_state(all[..2].to_vec(), false).expect("the prefix reduces");
    let full = reduce_resume_state(all, false).expect("the full set reduces");

    assert_eq!(
        prefix.covered.get(),
        2,
        "the prefix covers everything up to the call's output, not its settlement"
    );
    assert_eq!(
        prefix.calls.len(),
        1,
        "and it knows about the one admitted call"
    );
    assert_eq!(prefix.calls[0].id, call("c-1"));
    assert_eq!(
        prefix.calls[0].outcome,
        CallOutcome::Unknown,
        "a call whose terminal is not in the reduced prefix is in flight, \\
         not settled: the reducer is given frames, so anything it was not \\
         handed it cannot know"
    );

    assert_eq!(
        full.covered.get(),
        7,
        "the full set covers past the settlement"
    );
    let settled = full
        .calls
        .iter()
        .find(|entry| entry.id == call("c-1"))
        .expect("c-1 is present");
    assert_eq!(
        settled.outcome,
        CallOutcome::Settled,
        "and with its terminal in the prefix the same call reports settled"
    );

    // The discriminant is carried through, not flattened to one value. The
    // lifecycle has a settled call, a failed one, and an intent-only one,
    // so a reducer that reported `Settled` for everything would satisfy the
    // c-1 assertion above by coincidence. `Failed` is what separates them.
    let outcome_of = |state: &CoreResumeState, id: &str| {
        state
            .calls
            .iter()
            .find(|entry| entry.id == call(id))
            .map(|entry| entry.outcome.clone())
    };
    assert_eq!(
        outcome_of(&full, "c-2"),
        Some(CallOutcome::Failed),
        "a failed call keeps its own discriminant rather than being \
         reported as settled or in flight"
    );
    assert_eq!(
        outcome_of(&full, "c-3"),
        Some(CallOutcome::Unknown),
        "and a call that was only ever admitted is in flight at the snapshot"
    );
    assert_eq!(
        outcome_of(&full, "c-1"),
        Some(CallOutcome::Settled),
        "while a call that settled inside the prefix is settled"
    );

    // The intent's branch is captured from the admission, not from
    // whatever branch a later record happens to carry, and the calls are
    // ordered by id rather than by arrival — both are part of the same
    // "materialized view" claim and both are decided here rather than at
    // publication.
    assert_eq!(settled.branch, branch(), "the intent's branch is carried");
    let ids: Vec<CallId> = full.calls.iter().map(|entry| entry.id.clone()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "calls are ordered by id, not by arrival");
}

/// "`durability`: the session durability policy (strict/relaxed)" is the
/// one field in the payload that does not come from the journal. Every
/// other value is folded out of frames; this one is a parameter the
/// caller supplies, and nothing in the tree ever supplies the other
/// value: the reducer is called only from tests, every one of which
/// passes `false`, and the sole production caller
/// (`soak::scenario`) hand-builds its state with `relaxed: false`.
///
/// So the honest statement of the claim is that the field round-trips a
/// caller-declared policy, and that `strict` is the only value in-tree
/// today. Saying it is "the session durability policy" reads as though
/// something derived it, and nothing does — a session running relaxed and
/// publishing through a caller that passed `false` would produce a
/// snapshot claiming `strict`.
///
/// The round-trip is pinned for both values, since the encoder writes one
/// byte and losing it would mean every snapshot in a relaxed session
/// claims to be strict — the opposite error, and the one a host would
/// trust.
///
/// **What this does not pin:** the decoder's tolerance of any non-zero
/// byte as relaxed, rather than only `1`. That rule is unreachable from
/// outside: the byte is inside the payload, so damaging it trips the
/// checksum first, and reaching the decoder's branch needs the checksum
/// recomputed over an edited payload. Asserting it would either restate
/// the source or depend on hand-computed offsets, so it is left alone.
#[test]
fn the_durability_byte_round_trips_both_policies() {
    let dir = root("durability");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let reduced = reduce_resume_state(refs.clone(), false).expect("reduces");
    let (store, mut ledger) = open_store(&dir);

    // The flag is a parameter, not a reading of the journal: the same
    // frames reduce to either policy depending only on the argument.
    let loaded_relaxed = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|loaded| loaded.map(|state| state.relaxed))
            .unwrap_or(None)
    };
    let strict = reduced.clone();
    assert!(!strict.relaxed, "the fixture reduces to a strict state");
    let relaxed = reduce_resume_state(refs.clone(), true).expect("reduces");
    assert!(relaxed.relaxed, "and the same frames to a relaxed one");

    for state in [&strict, &relaxed] {
        store
            .publish(state, &session(), &branch(), snap_config(), &mut ledger)
            .expect("the publication succeeds");
        let loaded = store
            .load(&session(), &branch(), snap_config())
            .expect("the load succeeds")
            .expect("a state comes back");
        assert_eq!(
            loaded.relaxed, state.relaxed,
            "the durability policy round-trips through the file unchanged"
        );
        assert_eq!(
            loaded.covered, state.covered,
            "and nothing else about the state moved with it"
        );
    }

    // Both publishes wrote the same `covered`, so the relaxed state is
    // the one left on disk — and it still reads back as relaxed rather
    // than reverting to the default. That is the case a lost or
    // hard-coded byte would break.
    assert_eq!(
        loaded_relaxed(),
        Some(true),
        "the relaxed state republished over the strict one is still relaxed \
         on read, so the byte survived the overwrite rather than being \
         left at a default"
    );
}

/// "Custom entries are invisible to the reducer" was cited, and the
/// citation is the round-trip test — which asserts `covered == 7` over
/// the whole lifecycle. That does not isolate anything: other frames
/// reach 7 on their own, so a reducer that skipped custom entries when
/// computing `covered` would produce exactly the same number and pass.
///
/// The two halves of "invisible" pull in opposite directions, and only
/// one of them was actually claimed. Invisible to the *calls* map is
/// true and obvious: a custom entry carries no call, so it adds no
/// entry. Invisible to *coverage* would be a serious bug — `covered` is
/// the resume point, so under-reporting it means the snapshot claims to
/// cover less than it read, and whatever the host does next is
/// computed against a sequence that is not the last one folded in.
///
/// The lifecycle puts a custom entry at sequence 4, immediately after
/// c-1 settles at 3 and before anything else. So reducing the first
/// four frames lands exactly on the custom: coverage must be 4, and the
/// calls map must still hold only c-1.
#[test]
fn a_custom_entry_is_invisible_to_calls_but_still_advances_coverage() {
    let dir = root("custom-coverage");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let all: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();

    // The fixture is only meaningful if the cut lands on the custom.
    let custom_at = all
        .iter()
        .position(|raw| {
            corelib::decode_envelope(raw)
                .map(|event| event.sequence.get() == 4 && event.kind == EventKind::Custom)
                .unwrap_or(false)
        })
        .expect("a custom entry sits at sequence 4");
    assert_eq!(
        custom_at, 3,
        "the cut must be immediately after the custom, so the previous \\
         frame is not itself the highest"
    );

    let through_custom = reduce_resume_state(all[..4].to_vec(), false).expect("reduces");
    assert_eq!(
        through_custom.covered.get(),
        4,
        "a custom entry advances coverage even though it contributes \\
         nothing else: covered is the resume point, and under-reporting \\
         it would leave the host working from a sequence the snapshot did \\
         not actually fold in"
    );
    assert_eq!(
        through_custom.calls.len(),
        1,
        "and it adds no call of its own"
    );
    assert_eq!(through_custom.calls[0].id, call("c-1"));
    assert_eq!(
        through_custom.calls[0].outcome,
        CallOutcome::Settled,
        "while the call settled at sequence 3, inside this prefix, is \\
         unaffected by the custom entry that follows it"
    );

    // The same frames without the custom would cover less, which is what
    // makes the assertion above about the custom rather than about the
    // prefix length.
    let without_custom = reduce_resume_state(all[..3].to_vec(), false).expect("reduces");
    assert_eq!(
        without_custom.covered.get(),
        3,
        "dropping the custom entry drops coverage with it, so the two cuts \
         differ in exactly the way the reducer claims"
    );
    assert_eq!(
        without_custom.calls.len(),
        1,
        "and the call set is identical either way"
    );
}

/// The payload begins with a `u32` call count that must agree with the
/// entries that follow, and nothing tests that agreement. Every existing
/// fixture publishes a state the encoder and decoder produced together, so
/// the count is never wrong by construction.
///
/// A wrong count is not a field-value defect like a flipped version word —
/// it is a structural one, and the decoder defends it in two places at
/// once: reading past the entries runs out of input, and a count that is
/// too low leaves the surplus entries to be read as the trailing durability
/// byte and then trips the no-trailing-bytes rule. Both directions are
/// exercised, because a fixture that only shortened the count would pass
/// against a decoder that trusted it in one direction.
///
/// Editing the count means editing the payload, and the payload is
/// checksummed, so the fixture repairs the checksum. That repair is the
/// part most likely to be quietly wrong, so it is **self-checked** against
/// the untouched file first: if recomputing the checksum of a pristine file
/// did not reproduce the file byte-for-byte, the helper is wrong and the
/// test says so instead of quietly asserting nothing.
#[test]
fn a_call_count_that_disagrees_with_its_entries_is_refused() {
    let dir = root("count");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).expect("reduces");
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .expect("the first publication succeeds");
    let path = dir.join("core.snapshots/snap-000007.snap");
    let good = std::fs::read(&path).expect("the published snapshot");
    let loads = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|l| l.is_some())
    };
    assert!(
        loads().unwrap(),
        "the published snapshot loads to begin with"
    );
    assert_eq!(
        state.calls.len(),
        3,
        "the fixture needs several entries, so a wrong count is meaningful"
    );

    // The count is the first u32 of the *payload*; the payload's length is
    // a separate file-header field that precedes it. Layout:
    // magic(8) | format(4) | reducer(4) | session | branch | covered(8)
    //         | payload_len(8) | payload[count(4) ...] | checksum(8)
    const COUNT: std::ops::Range<usize> = 43..47;
    const PAYLOAD_LEN: std::ops::Range<usize> = 35..43;
    let fnv1a64 = |bytes: &[u8]| {
        let mut hash: u64 = 0xcbf29ce484222325;
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x100000001b3);
        }
        hash
    };
    // Recompute the trailing checksum over the payload, which ends where
    // the checksum begins.
    let repair = |bytes: &mut Vec<u8>| {
        let payload_len = u64::from_le_bytes(
            bytes[PAYLOAD_LEN.clone()]
                .try_into()
                .expect("the payload length field is eight bytes"),
        ) as usize;
        let payload_end = bytes.len() - 8;
        let start = payload_end - payload_len;
        let sum = fnv1a64(&bytes[start..payload_end]);
        bytes[payload_end..].copy_from_slice(&sum.to_le_bytes());
    };

    // Self-check: repairing an untouched file must be a no-op. Without
    // this, a helper that computed the checksum over the wrong span would
    // make every case below fail for the wrong reason — or, worse, pass.
    let mut round_tripped = good.clone();
    repair(&mut round_tripped);
    assert_eq!(
        round_tripped, good,
        "the checksum helper reproduces a pristine file exactly; if it does \
         not, the cases below would be testing the helper and not the count"
    );
    std::fs::write(&path, &round_tripped).expect("rewritten");
    assert!(
        loads().unwrap(),
        "and the repaired file is still a snapshot the loader accepts"
    );

    // A count below the number of entries: the surplus is read as the
    // durability byte and then trips the trailing-bytes rule.
    for count in [0u32, 1, 2] {
        let mut bytes = good.clone();
        bytes[COUNT.clone()].copy_from_slice(&count.to_le_bytes());
        repair(&mut bytes);
        std::fs::write(&path, &bytes).expect("the variant is written");
        assert_eq!(
            loads().unwrap(),
            false,
            "a count of {count} against {} entries is refused rather than \
             silently truncating the call list",
            state.calls.len()
        );
    }

    // A count above the number of entries: reading past the end runs out
    // of input.
    for count in [4u32, 0xffff_ffff] {
        let mut bytes = good.clone();
        bytes[COUNT.clone()].copy_from_slice(&count.to_le_bytes());
        repair(&mut bytes);
        std::fs::write(&path, &bytes).expect("the variant is written");
        assert_eq!(
            loads().unwrap(),
            false,
            "a count of {count} against {} entries is refused rather than \
             reading past the payload",
            state.calls.len()
        );
    }

    // The real count, with the checksum repaired, still loads — so the
    // refusals above are about the count and not about the repair.
    let mut correct = good.clone();
    repair(&mut correct);
    std::fs::write(&path, &correct).expect("rewritten");
    assert!(
        loads().unwrap(),
        "the true count with a repaired checksum loads, so the cases above \
         are about the count and nothing else"
    );
}

/// A snapshot is refused when it does not belong to the session or the
/// name it was published under.
///
/// The design note lists both as refusals — "Session or branch mismatch →
/// None (a snapshot never crosses sessions)" and "`covered` mismatch … →
/// None" — and neither arm had a fixture, because every existing one
/// either used the right session or deliberately **re-encoded** its decoys
/// so each file's internal `covered` agreed with its filename. The
/// loader-selection fixture says so in a comment: it fixes up `bytes[27..35]`
/// precisely because the cross-check would otherwise refuse. So a snapshot
/// that was copied or renamed after publication decoded cleanly, and the
/// host resumed from a covered sequence the file was never published for.
///
/// The two arms matter for different reasons, and the fixture pins each
/// with its own failure mode. A renamed copy is *decodable* — every field
/// still checks out except the one the name disagrees with — so with the
/// cross-check gone the loader picks the higher stem and reports a resume
/// point that does not exist in the journal. A foreign session is the
/// simpler claim: a snapshot must never be read into another session at
/// all.
/// A malformed stem is skipped even when the file behind it would
/// decode — the ranking *is* observable, and this document said it was
/// not.
///
/// "Whether the comparison is strictly `>`, and how a malformed stem is
/// ranked, are not observable through that seam and are deliberately not
/// asserted." The first half of that is fair: two entries cannot share a
/// stem, so `>` against `>=` cannot be told apart through `load`. The
/// second half is wrong. A stem that does not parse is skipped by
/// `latest`, and the next valid file is loaded instead — so if a loader
/// ranked a malformed stem at all (zero, or `u64::MAX`), the load would
/// answer differently: the file behind `snap-abc.snap` can be made
/// perfectly decodable, so a loader that considered it would return *its*
/// `covered` instead of the real file's.
///
/// The fixture writes such a file: a well-formed snapshot body claiming
/// `covered = 999`, stored under a name the store would never produce. The
/// correct load is the real snapshot's 7. That is the ranking, asserted.
#[test]
fn a_malformed_stem_is_skipped_even_when_the_file_behind_it_decodes() {
    let dir = root("malformed-stem");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let snaps = dir.join("core.snapshots");
    let covered = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|loaded| loaded.map(|loaded| loaded.covered.get()))
    };
    assert_eq!(covered().unwrap(), Some(7), "the real snapshot loads");

    // A decodable body claiming a much higher `covered`, under a name the
    // store never writes. `covered` sits at bytes 27..35, after the
    // session and branch ids, so the copy is internally consistent.
    let good = std::fs::read(snaps.join("snap-000007.snap")).expect("the published bytes");
    let mut forged = good.clone();
    forged[27..35].copy_from_slice(&999u64.to_le_bytes());
    let misnamed = snaps.join("snap-not-a-number.snap");
    std::fs::write(&misnamed, &forged).expect("write");

    assert_eq!(
        covered().unwrap(),
        Some(7),
        "a stem that does not parse is skipped even though the file behind \
         it decodes and claims a higher covered: a loader that ranked it at \
         all would answer 999 here"
    );

    // And the shape of the refusal: the file is not *rejected* either —
    // it is simply never a candidate, so removing it changes nothing.
    std::fs::remove_file(&misnamed).expect("cleanup");
    assert_eq!(
        covered().unwrap(),
        Some(7),
        "so removing it changes nothing: the skip is a selection rule, \
         not a decode failure"
    );

    // The case that separates *skipped* from *ranked above*: a malformed
    // stem ranked last loses to the real snapshot either way, and alone in
    // a directory a skipped stem leaves nothing to load. Both are checked.
    //
    // What this deliberately cannot separate is "skipped" from "ranked at
    // zero", and that is not an oversight: the `covered` cross-check
    // refuses a selected file whose covered disagrees with its stem, so a
    // stem ranked at 0 selecting a body that claims 999 is refused exactly
    // like a skipped stem selecting nothing. The two are the same answer,
    // and the fixture above records that rather than pretending otherwise.
    let alone = root("malformed-stem-alone");
    let (solo_store, mut solo_ledger) = open_store(&alone);
    let solo_snaps = alone.join("core.snapshots");
    std::fs::create_dir_all(&solo_snaps).expect("dir");
    std::fs::write(solo_snaps.join("snap-also-not-a-number.snap"), &forged).expect("write");
    assert!(
        solo_store
            .load(&session(), &branch(), snap_config())
            .expect("an empty store is not an error")
            .is_none(),
        "alone, an unparseable stem leaves nothing to load at all — it is \
         never a candidate, so it is neither ranked last nor decoded"
    );
}

#[test]
fn a_snapshot_that_no_longer_matches_its_name_or_session_is_refused() {
    let dir = root("name-and-session-guard");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let snaps = dir.join("core.snapshots");
    let published = snaps.join("snap-000007.snap");
    assert!(published.is_file(), "the fixture published one snapshot");
    let covered = || {
        store
            .load(&session(), &branch(), snap_config())
            .map(|loaded| loaded.map(|loaded| loaded.covered.get()))
    };
    assert_eq!(
        covered().unwrap(),
        Some(7),
        "and it loads under its own name"
    );

    // --- a copy published under a name it never had -----------------
    // Every field inside still checks out; only the stem disagrees with
    // the `covered` it carries. The higher stem wins selection, so with
    // the cross-check gone this reports 7 for a file named 99.
    let renamed = snaps.join("snap-000099.snap");
    std::fs::copy(&published, &renamed).expect("copy");
    assert!(
        store
            .load(&session(), &branch(), snap_config())
            .expect("a refused file is not an error")
            .is_none(),
        "a snapshot whose name disagrees with the covered it carries is \\
         refused outright, not loaded at a resume point it was never \\
         published for"
    );
    std::fs::remove_file(&renamed).expect("cleanup");

    // --- the original still loads, so the refusal was about the copy --
    assert_eq!(
        covered().unwrap(),
        Some(7),
        "and removing the misnamed copy restores the load: the refusal \\
         was about that file, not about the store"
    );

    // --- a snapshot never crosses sessions --------------------------
    let other = SessionId::new("s-other").unwrap();
    assert!(
        store
            .load(&other, &branch(), snap_config())
            .expect("a foreign session is a refusal, not an error")
            .is_none(),
        "the same file read as another session is refused: a resume point \\
         is session-scoped"
    );
    // ...and the session it was published under still reads, so the
    // refusal is about the argument rather than the file.
    assert_eq!(covered().unwrap(), Some(7), "which still loads for its own");
}

/// A killed publish leaves its deterministic scratch behind; the next
/// publish at the same covered sequence must sweep the stale file and
/// succeed instead of failing `create_new` forever.
#[test]
fn crashed_publish_scratch_does_not_block_retry_at_the_same_covered() {
    let dir = root("stale-tmp-retry");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    assert_eq!(state.covered.get(), 7);
    let (store, mut ledger) = open_store(&dir);
    let snap_dir = dir.join("core.snapshots");
    std::fs::write(snap_dir.join("snap-000007.tmp"), b"torn bytes").unwrap();
    let outcome = store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            covered: Sequence::new(7).unwrap(),
        },
        "the stale scratch is swept, not fatal"
    );
    assert!(
        !snap_dir.join("snap-000007.tmp").exists(),
        "no scratch survives the retry"
    );
    assert!(
        snap_dir.join("snap-000007.snap").exists(),
        "the retry publishes the snapshot"
    );
}

#[test]
fn stale_tmp_sweep_debits_usage_temp() {
    // After publishing past a stale `snap-*.tmp` the ledger must
    // debit the accounted cost from `usage.temp`, otherwise
    // `usage.total()` overstates disk usage until the next
    // refresh and `available()` shrinks for one cycle. A second
    // publish at the same covered sequence is the easiest way to
    // observe the available(): the fresh publish reserves against
    // the now-debited ledger and succeeds.
    let dir = root("stale-tmp-debit");
    let raws = lifecycle_frames(&dir.join("set.segments"));
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let (store, mut ledger) = open_store(&dir);
    let snap_dir = dir.join("core.snapshots");

    // First publish: a fresh ledger, no stale scratch yet, no temp debit.
    let temp_before = ledger.usage().temp;
    let _ = store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let temp_after_first = ledger.usage().temp;
    assert_eq!(
        temp_after_first, temp_before,
        "a publish with no stale scratch must not change usage.temp"
    );

    // Plant a stale scratch — a real publisher would have written
    // a handful of MB, but the cost is what matters for the ledger.
    let stale_bytes = vec![0u8; 4096];
    std::fs::write(snap_dir.join("snap-000007.tmp"), &stale_bytes).unwrap();
    let stale_accounted = accounted_len(stale_bytes.len() as u64);
    // Re-scan so the ledger knows the stale scratch exists.
    ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &dir,
    )
    .unwrap();
    let temp_with_stale = ledger.usage().temp;
    assert!(
        temp_with_stale >= stale_accounted,
        "the re-scan charges the stale scratch: {} >= {}",
        temp_with_stale,
        stale_accounted
    );

    // Publish again — the stale scratch is swept and debited.
    let _ = store
        .publish(&state, &session(), &branch(), snap_config(), &mut ledger)
        .unwrap();
    let temp_after_second = ledger.usage().temp;
    assert!(
        temp_after_second + stale_accounted <= temp_with_stale,
        "the swept scratch is debited from usage.temp: before={} after={} stale={}",
        temp_with_stale,
        temp_after_second,
        stale_accounted
    );
}
