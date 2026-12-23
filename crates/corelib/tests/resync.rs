//! Frontend resync: a lagging version-compatible reducer converges with
//! an uninterrupted consumer — no missing or duplicated durable facts —
//! across repeated gaps, snapshot seeding, snapshot fallback, and a newly
//! installed custom-entry projection.
use corelib::journal::ReplayItem;
use corelib::quota::{QuotaConfig, QuotaLedger};
use corelib::resync::{JoinReport, ResyncCursor, ResyncError, ResyncReducer};
use corelib::segments::{CallOutcome, LockedSegmentWriter, SegmentConfig};
use corelib::snapshots::{
    reduce_resume_state, CoreResumeState, SnapshotConfig, SnapshotStore, SNAPSHOT_REDUCER_VERSION,
};
use corelib::spine::{Spine, SpineLimits, Subscriber, SubscriberLimits};
use corelib::writer::WriteMode;
use corelib::{
    decode_envelope, BranchId, CallId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId, SpineEvent,
};
use std::collections::BTreeMap;

fn session() -> SessionId {
    SessionId::new("s-resync").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn call(name: &str) -> CallId {
    CallId::new(name).unwrap()
}

fn admitted(seq: u64, name: &str) -> Vec<u8> {
    frame(
        seq,
        EventKind::CallAdmitted,
        Some(call(name)),
        None,
        vec![1; 8],
    )
}

fn settled(seq: u64, name: &str, discriminant: u8) -> Vec<u8> {
    frame(
        seq,
        EventKind::CallSettled,
        Some(call(name)),
        None,
        vec![0, discriminant, 0, 1, b'x'],
    )
}

fn message(seq: u64) -> Vec<u8> {
    frame(seq, EventKind::Message, None, None, vec![2; 8])
}

fn custom(seq: u64, fill: u8) -> Vec<u8> {
    frame(
        seq,
        EventKind::Custom,
        None,
        Some(PluginId::new("test.custom").unwrap()),
        vec![fill; 16],
    )
}

fn frame(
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
        "eve14-{name}-{}-{}",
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

fn open_spine() -> Spine {
    Spine::new(session(), SpineLimits::default())
}

fn roomy() -> SubscriberLimits {
    SubscriberLimits {
        max_messages: 1024,
        max_bytes: 1 << 20,
    }
}

fn cramped() -> SubscriberLimits {
    SubscriberLimits {
        max_messages: 4,
        max_bytes: 200,
    }
}

/// Core call-outcome reducer: the snapshotted durable state plus the exact
/// sequence each fold applied (the no-missing-no-duplicate proof).
#[derive(Debug, Default)]
struct CallStateReducer {
    calls: BTreeMap<CallId, (BranchId, u8)>,
    applied: Vec<u64>,
}

impl CallStateReducer {
    fn install_snapshot(&mut self, state: &CoreResumeState) {
        self.calls.clear();
        for call in &state.calls {
            let outcome = match call.outcome {
                CallOutcome::Settled => 0,
                CallOutcome::Failed => 1,
                CallOutcome::Unknown => 2,
            };
            self.calls
                .insert(call.id.clone(), (call.branch.clone(), outcome));
        }
    }
}

impl ResyncReducer for CallStateReducer {
    fn reducer_version() -> u32 {
        SNAPSHOT_REDUCER_VERSION
    }

    fn reduce(&mut self, event: &EventEnvelope) {
        self.applied.push(event.sequence.get());
        match event.kind {
            EventKind::CallAdmitted => {
                if let Some(id) = event.call.clone() {
                    self.calls.insert(id, (event.branch.clone(), 2));
                }
            }
            EventKind::CallSettled => {
                if let Some(id) = event.call.clone() {
                    if let Some(discriminant) = event.payload.get(1) {
                        self.calls.insert(id, (event.branch.clone(), *discriminant));
                    }
                }
            }
            _ => {}
        }
    }
}

/// Late-installed custom projection: raw custom entries only.
#[derive(Debug, Default)]
struct CustomCollector {
    customs: Vec<(u64, Vec<u8>)>,
    applied: Vec<u64>,
}

impl ResyncReducer for CustomCollector {
    fn reducer_version() -> u32 {
        SNAPSHOT_REDUCER_VERSION
    }

    fn reduce(&mut self, event: &EventEnvelope) {
        self.applied.push(event.sequence.get());
        if event.kind == EventKind::Custom {
            self.customs
                .push((event.sequence.get(), event.payload.clone()));
        }
    }
}

struct Fixture {
    journal: LockedSegmentWriter,
    spine: Spine,
}

impl Fixture {
    fn new(dir: &std::path::Path) -> Self {
        Self {
            journal: open_journal(&dir.join("set.segments")),
            spine: open_spine(),
        }
    }

    /// Dual-writes one durable fact: journal first (durable truth), then
    /// live fan-out.
    fn publish(&mut self, raw: &[u8]) {
        self.journal.append(raw).unwrap();
        self.spine.publish(&decode_envelope(raw).unwrap()).unwrap();
    }

    /// One normative resync cycle: capture durable H, replay through H,
    /// join one drained live batch.
    fn cycle<R: ResyncReducer>(
        &mut self,
        cursor: &mut ResyncCursor,
        reducer: &mut R,
        subscriber: &Subscriber,
    ) -> (usize, JoinReport) {
        let high = self.journal.high_water();
        let mut frames = Vec::new();
        self.journal
            .replay(|item| {
                if let ReplayItem::Record(record) = item {
                    if high.is_none_or(|h| record.event().sequence <= h) {
                        frames.push(record.event().clone());
                    }
                }
                true
            })
            .unwrap();
        let caught = cursor.catch_up(reducer, frames, high).unwrap();
        let (bulk, _) = self.spine.drain(subscriber).unwrap();
        let report = cursor.join_live(reducer, &bulk).unwrap();
        (caught, report)
    }

    /// Cycles until the batch carries no gap marker (bounded: each cycle
    /// without new publications drains the ring).
    fn converge<R: ResyncReducer>(
        &mut self,
        cursor: &mut ResyncCursor,
        reducer: &mut R,
        subscriber: &Subscriber,
    ) -> (usize, usize) {
        let mut gaps = 0;
        let mut duplicates = 0;
        for _ in 0..8 {
            let (_, report) = self.cycle(cursor, reducer, subscriber);
            duplicates += report.duplicates;
            if !report.gap {
                return (gaps, duplicates);
            }
            gaps = gaps.saturating_add(1);
        }
        panic!("resync did not converge within 8 cycles");
    }
}

fn full_sequence(applied: &[u64], end: u64) {
    let expect: Vec<u64> = (1..=end).collect();
    assert_eq!(
        applied, &expect,
        "every durable sequence exactly once, in order"
    );
}

#[test]
fn lagging_reducer_matches_uninterrupted_consumer() {
    let dir = root("parity");
    let mut fx = Fixture::new(&dir);
    let steady_sub = fx.spine.subscribe(roomy()).unwrap();
    let lagging_sub = fx.spine.subscribe(cramped()).unwrap();
    let mut steady_cursor = ResyncCursor::new(session());
    let mut steady = CallStateReducer::default();
    // The steady consumer joins every publication live; the lagging one
    // never drains until the burst is over.
    for i in 0..10 {
        let base = i * 3 + 1;
        fx.publish(&admitted(base, &format!("c-{i}")));
        fx.publish(&settled(base + 1, &format!("c-{i}"), (i % 3) as u8));
        fx.publish(&custom(base + 2, i as u8));
        let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
        steady_cursor.join_live(&mut steady, &bulk).unwrap();
    }
    let mut lagging_cursor = ResyncCursor::new(session());
    let mut lagging = CallStateReducer::default();
    let (gaps, duplicates) = fx.converge(&mut lagging_cursor, &mut lagging, &lagging_sub);
    assert!(gaps >= 1, "the burst must overflow the cramped ring");
    assert!(
        duplicates > 0,
        "capture-to-drain overlap must exercise dedupe"
    );
    full_sequence(&lagging.applied, 30);
    assert_eq!(lagging.calls, steady.calls);
    assert_eq!(lagging_cursor.consumed(), fx.journal.high_water());
}

#[test]
fn lagged_batch_does_not_consume_post_gap_events() {
    let cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let mut cursor = cursor;
    let first = decode_envelope(&message(1)).unwrap();
    let second = decode_envelope(&message(2)).unwrap();
    let report = cursor
        .join_live(
            &mut reducer,
            &[
                SpineEvent::Event(first),
                SpineEvent::Lagged {
                    dropped: 1,
                    first_dropped: 2,
                    last_dropped: 2,
                },
                SpineEvent::Event(second),
            ],
        )
        .unwrap();
    assert_eq!(report.applied, 1);
    assert_eq!(cursor.consumed().map(|sequence| sequence.get()), Some(1));
    assert_eq!(reducer.applied, vec![1]);
}

/// A closed ring is not a gap, and a closed ring does not cancel one.
///
/// The contract says a `Closed` marker "ends joining; it is not a gap",
/// while every `Lagged` marker "triggers a fresh cycle". Nothing
/// asserted the `closed` flag at all, so both failure directions were
/// open: a consumer that treated `Closed` as a gap would re-cycle
/// forever against a ring that will never produce another fact, and one
/// that let `Closed` override an earlier `Lagged` would declare a clean
/// join over a ring that had already dropped facts — the exact silent
/// loss this cursor exists to prevent.
#[test]
fn a_closed_ring_is_not_a_gap_and_does_not_cancel_one() {
    // A closed ring on its own: joining ends, and nothing re-cycles.
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let first = decode_envelope(&message(1)).unwrap();
    let report = cursor
        .join_live(
            &mut reducer,
            &[SpineEvent::Event(first), SpineEvent::Closed],
        )
        .unwrap();
    assert_eq!(
        report.applied, 1,
        "the event before the close still applied"
    );
    assert!(report.closed, "the close is reported as a close");
    assert!(
        !report.gap,
        "a closed ring is not a gap: a consumer keyed on gap must not re-cycle forever against a ring that will never produce another fact"
    );

    // The dangerous order: the ring overflowed, then closed. The gap
    // stands, because the dropped range still has to be replayed.
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let first = decode_envelope(&message(1)).unwrap();
    let after = decode_envelope(&message(9)).unwrap();
    let report = cursor
        .join_live(
            &mut reducer,
            &[
                SpineEvent::Event(first),
                SpineEvent::Lagged {
                    dropped: 1,
                    first_dropped: 2,
                    last_dropped: 2,
                },
                SpineEvent::Closed,
                SpineEvent::Event(after),
            ],
        )
        .unwrap();
    assert!(report.closed, "the close is still reported");
    assert!(
        report.gap,
        "and the gap survives it: a later close must not report a clean join over dropped facts"
    );
    assert_eq!(
        report.applied, 1,
        "nothing after the gap marker applies, close or not"
    );
    assert_eq!(
        cursor.consumed().map(|sequence| sequence.get()),
        Some(1),
        "the resume point stopped at the last safely applied fact"
    );
    assert_eq!(reducer.applied, vec![1], "the reducer saw no post-gap fact");

    // And the two markers stay distinguishable in isolation, so a
    // consumer can branch on them rather than guessing.
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let only_close = cursor
        .join_live(&mut reducer, &[SpineEvent::Closed])
        .unwrap();
    assert!(
        only_close.closed && !only_close.gap,
        "Closed alone: closed, never a gap"
    );
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let only_lag = cursor
        .join_live(
            &mut reducer,
            &[SpineEvent::Lagged {
                dropped: 1,
                first_dropped: 2,
                last_dropped: 2,
            }],
        )
        .unwrap();
    assert!(
        only_lag.gap && !only_lag.closed,
        "Lagged alone: a gap, never a close"
    );
}

#[test]
fn repeated_gaps_converge() {
    let dir = root("gaps");
    let mut fx = Fixture::new(&dir);
    let lagging_sub = fx.spine.subscribe(cramped()).unwrap();
    let mut cursor = ResyncCursor::new(session());
    let mut lagging = CallStateReducer::default();
    let mut steady = CallStateReducer::default();
    let mut steady_cursor = ResyncCursor::new(session());
    let steady_sub = fx.spine.subscribe(roomy()).unwrap();
    for episode in 0..2 {
        for i in 0..4 {
            let base = episode * 12 + i * 3 + 1;
            fx.publish(&admitted(base, &format!("e{episode}-{i}")));
            fx.publish(&message(base + 1));
            fx.publish(&settled(base + 2, &format!("e{episode}-{i}"), 0));
            let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
            steady_cursor.join_live(&mut steady, &bulk).unwrap();
        }
        // Each episode overflows the cramped ring: a fresh gap, a fresh
        // cycle, same resume-point discipline.
        let (gaps, _) = fx.converge(&mut cursor, &mut lagging, &lagging_sub);
        assert!(gaps >= 1, "episode {episode} must gap");
    }
    full_sequence(&lagging.applied, 24);
    assert_eq!(lagging.calls, steady.calls);
}

#[test]
fn incompatible_snapshot_falls_back_to_full_replay() {
    let dir = root("fallback");
    let mut fx = Fixture::new(&dir);
    let steady_sub = fx.spine.subscribe(roomy()).unwrap();
    let mut steady = CallStateReducer::default();
    let mut steady_cursor = ResyncCursor::new(session());
    for i in 0..4 {
        let base = i * 3 + 1;
        fx.publish(&admitted(base, &format!("c-{i}")));
        fx.publish(&settled(base + 1, &format!("c-{i}"), 1));
        fx.publish(&message(base + 2));
        let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
        steady_cursor.join_live(&mut steady, &bulk).unwrap();
    }
    // Publish a snapshot, then corrupt its reducer version on disk.
    let mut raws = Vec::new();
    fx.journal
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                raws.push(record.raw_bytes().to_vec());
            }
            true
        })
        .unwrap();
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    let store = SnapshotStore::open(&dir.join("core.snapshots")).unwrap();
    let mut ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &dir,
    )
    .unwrap();
    let config = SnapshotConfig {
        max_snapshot_bytes: 1 << 20,
    };
    store
        .publish(&state, &session(), &branch(), config, &mut ledger)
        .unwrap();
    let path = dir.join("core.snapshots/snap-000012.snap");
    let mut bytes = std::fs::read(&path).unwrap();
    bytes[12] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    assert_eq!(store.load(&session(), &branch(), config).unwrap(), None);
    // The cursor refuses foreign sessions and stale reducer versions
    // without moving its resume point.
    let mut cursor = ResyncCursor::new(session());
    assert!(!cursor.seed(
        &state,
        &SessionId::new("other").unwrap(),
        CallStateReducer::reducer_version()
    ));
    assert!(!cursor.seed(&state, &session(), 999));
    assert_eq!(cursor.consumed(), None);
    // Full replay from scratch reaches the same state.
    let lagging_sub = fx.spine.subscribe(roomy()).unwrap();
    let mut lagging = CallStateReducer::default();
    let (caught, report) = fx.cycle(&mut cursor, &mut lagging, &lagging_sub);
    assert_eq!(caught, 12);
    assert!(!report.gap);
    full_sequence(&lagging.applied, 12);
    assert_eq!(lagging.calls, steady.calls);
}

#[test]
fn snapshot_seeds_tail_only_replay() {
    let dir = root("seeded");
    let mut fx = Fixture::new(&dir);
    let steady_sub = fx.spine.subscribe(roomy()).unwrap();
    let mut steady = CallStateReducer::default();
    let mut steady_cursor = ResyncCursor::new(session());
    for i in 0..4 {
        let base = i * 2 + 1;
        fx.publish(&admitted(base, &format!("c-{i}")));
        fx.publish(&settled(base + 1, &format!("c-{i}"), (i % 2) as u8));
        let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
        steady_cursor.join_live(&mut steady, &bulk).unwrap();
    }
    // Snapshot the first 8 facts; 8 more arrive after.
    let mut raws = Vec::new();
    fx.journal
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                raws.push(record.raw_bytes().to_vec());
            }
            true
        })
        .unwrap();
    let refs: Vec<&[u8]> = raws.iter().map(Vec::as_slice).collect();
    let state = reduce_resume_state(refs, false).unwrap();
    assert_eq!(state.covered.get(), 8);
    let store = SnapshotStore::open(&dir.join("core.snapshots")).unwrap();
    let mut ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        &dir,
    )
    .unwrap();
    let config = SnapshotConfig {
        max_snapshot_bytes: 1 << 20,
    };
    store
        .publish(&state, &session(), &branch(), config, &mut ledger)
        .unwrap();
    for i in 4..8 {
        let base = i * 2 + 1;
        fx.publish(&admitted(base, &format!("c-{i}")));
        fx.publish(&settled(base + 1, &format!("c-{i}"), (i % 2) as u8));
        let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
        steady_cursor.join_live(&mut steady, &bulk).unwrap();
    }
    // The lagging consumer installs the snapshot and replays only the
    // tail: 8 applied of 16 durable, same terminal state.
    let loaded = store
        .load(&session(), &branch(), config)
        .unwrap()
        .expect("compatible snapshot must load");
    let mut cursor = ResyncCursor::new(session());
    let mut lagging = CallStateReducer::default();
    assert!(cursor.seed(&loaded, &session(), CallStateReducer::reducer_version()));
    lagging.install_snapshot(&loaded);
    let lagging_sub = fx.spine.subscribe(roomy()).unwrap();
    let (caught, report) = fx.cycle(&mut cursor, &mut lagging, &lagging_sub);
    assert_eq!(caught, 8, "only the post-snapshot tail replays");
    assert!(!report.gap);
    let tail: Vec<u64> = (9..=16).collect();
    assert_eq!(lagging.applied, tail);
    assert_eq!(lagging.calls, steady.calls);
    assert_eq!(cursor.consumed(), fx.journal.high_water());
}

#[test]
fn new_custom_projection_rebuilds_from_raw_entries() {
    let dir = root("custom");
    let mut fx = Fixture::new(&dir);
    let steady_sub = fx.spine.subscribe(roomy()).unwrap();
    let mut steady = CustomCollector::default();
    let mut steady_cursor = ResyncCursor::new(session());
    for i in 1..=20u64 {
        if i % 2 == 0 {
            fx.publish(&custom(i, i as u8));
        } else {
            fx.publish(&message(i));
        }
        let (bulk, _) = fx.spine.drain(&steady_sub).unwrap();
        steady_cursor.join_live(&mut steady, &bulk).unwrap();
    }
    // Installed late, the projection rebuilds from raw journal entries:
    // same customs, same coverage, no core outcomes involved.
    let late_sub = fx.spine.subscribe(roomy()).unwrap();
    let mut cursor = ResyncCursor::new(session());
    let mut late = CustomCollector::default();
    let (caught, report) = fx.cycle(&mut cursor, &mut late, &late_sub);
    assert_eq!(caught, 20);
    assert!(!report.gap);
    full_sequence(&late.applied, 20);
    assert_eq!(late.customs, steady.customs);
    assert_eq!(late.customs.len(), 10);
}

#[test]
fn foreign_session_aborts_the_cycle() {
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let foreign = EventEnvelope {
        session: SessionId::new("other").unwrap(),
        branch: branch(),
        sequence: Sequence::new(1).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![],
    };
    assert_eq!(
        cursor.catch_up(&mut reducer, vec![foreign.clone()], None),
        Err(ResyncError::ForeignSession)
    );
    assert_eq!(cursor.consumed(), None, "aborted cycle moves nothing");
    assert_eq!(
        cursor.join_live(&mut reducer, &[corelib::spine::SpineEvent::Event(foreign)]),
        Err(ResyncError::ForeignSession)
    );
    assert!(reducer.applied.is_empty());
}

fn envelope(seq: u64) -> EventEnvelope {
    EventEnvelope {
        session: session(),
        branch: branch(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![],
    }
}

/// A replayed gap aborts the cycle instead of skipping the missing
/// range: the prefix stays applied, the cursor holds at the hole,
/// and a complete replay converges with every sequence exactly once.
#[test]
fn gapped_replay_aborts_and_complete_replay_converges() {
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let gapped = vec![
        envelope(1),
        envelope(2),
        envelope(3),
        envelope(6),
        envelope(7),
    ];
    let error = cursor
        .catch_up(&mut reducer, gapped, None)
        .expect_err("gap aborts the cycle");
    assert_eq!(
        error,
        ResyncError::Gap {
            consumed: Sequence::new(3).ok(),
            found: Sequence::new(6).unwrap(),
        }
    );
    assert_eq!(cursor.consumed().map(|s| s.get()), Some(3));
    assert_eq!(reducer.applied, vec![1, 2, 3]);
    let whole: Vec<EventEnvelope> = (1..=7).map(envelope).collect();
    let applied = cursor.catch_up(&mut reducer, whole, None).unwrap();
    assert_eq!(applied, 4);
    assert_eq!(cursor.consumed().map(|s| s.get()), Some(7));
    assert_eq!(reducer.applied, vec![1, 2, 3, 4, 5, 6, 7]);
}

/// A replayed record **above** the captured high-water is left for the
/// live join, never folded into the reducer.
///
/// The contract is "fold every replayed record with sequence above the
/// resume point **and at or below H**" — two conditions, and only the
/// first of them was exercised. Every fixture in this file goes through
/// `cycle`, which **pre-filters** the replayed frames to `<= h` before
/// calling `catch_up`, so the cursor's own `within` check never saw a
/// record above the bound. The production caller computes
/// `high = replayed.last()` and passes it, so the guard was dead there too
/// for the same reason. Nothing anywhere fed `catch_up` a record it was
/// meant to refuse.
///
/// That is the whole point of capture-then-replay: H is what was *durable*
/// at capture, so folding above it would apply a record the owner has not
/// confirmed, and would advance the resume point past it — after which
/// the live join has nothing left to deliver for it.
#[test]
fn replay_above_the_captured_high_water_is_left_for_the_live_join() {
    let mut cursor = ResyncCursor::new(session());
    let mut reducer = CallStateReducer::default();
    let replayed: Vec<EventEnvelope> = [1u64, 2, 3, 4]
        .into_iter()
        .map(|seq| decode_envelope(&message(seq)).expect("frame decodes"))
        .collect();

    // H = 3: sequences 1..=3 are folded, 4 is not.
    let applied = cursor
        .catch_up(
            &mut reducer,
            replayed.clone(),
            Some(Sequence::new(3).unwrap()),
        )
        .expect("a record above H is skipped, not a gap");
    assert_eq!(applied, 3, "only the records at or below H are applied");
    assert_eq!(
        reducer.applied,
        vec![1, 2, 3],
        "and 4 never reached the reducer"
    );
    assert_eq!(
        cursor.consumed(),
        Some(Sequence::new(3).unwrap()),
        "the resume point advances to H, not past it"
    );

    // The same replay with no bound folds everything: `None` is the other
    // arm of the same check, and pinning it keeps this fixture from being
    // read as "records above H are always dropped".
    let mut unbounded = ResyncCursor::new(session());
    let mut all = CallStateReducer::default();
    let applied = unbounded
        .catch_up(&mut all, replayed, None)
        .expect("with no captured high-water there is no bound to skip past");
    assert_eq!(applied, 4, "an unbounded catch-up folds the whole replay");
    assert_eq!(all.applied, vec![1, 2, 3, 4]);
    assert_eq!(
        unbounded.consumed(),
        Some(Sequence::new(4).unwrap()),
        "and the resume point follows the last record folded"
    );
}
