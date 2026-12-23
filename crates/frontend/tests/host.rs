//! Frontend host contract: versioned handshake, pinned wire tags,
//! capability gating, bounded replay, and headless-vs-test-frontend
//! parity over the same session and resync paths. No sleeps, no wall
//! clock, no rendering: both consumers are in-process drivers.

use corelib::quota::QuotaConfig;
use corelib::resync::ResyncReducer;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, CallId, EventEnvelope, EventKind, PluginId, Sequence, SessionId,
    SpineEvent,
};
use frontend::headless::{HeadlessRunner, TranscriptReducer};
use frontend::{Capability, FrontendHello, FrontendKind, HostError, Session, CONTRACT_VERSION};

fn session() -> SessionId {
    SessionId::new("s-front").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp20-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn writer(set_dir: &std::path::Path) -> LockedSegmentWriter {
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
    .expect("writer opens")
    .0
}

fn envelope(seq: u64, kind: EventKind, call: Option<&str>, payload: Vec<u8>) -> EventEnvelope {
    EventEnvelope {
        session: session(),
        branch: branch(),
        sequence: Sequence::new(seq).unwrap(),
        parent: if seq > 1 {
            Some(Sequence::new(seq - 1).unwrap())
        } else {
            None
        },
        kind,
        call: call.map(|c| CallId::new(c).unwrap()),
        plugin: if kind == EventKind::Custom {
            Some(PluginId::new("p").unwrap())
        } else {
            None
        },
        schema: corelib::SchemaVersion::V0,
        payload,
    }
}

fn journal_message(writer: &mut LockedSegmentWriter, seq: u64, text: &str) -> EventEnvelope {
    let event = envelope(seq, EventKind::Message, None, text.as_bytes().to_vec());
    writer
        .append(&encode_envelope(&event).into_bytes())
        .expect("append works");
    event
}

fn hello(kind: FrontendKind, version: u32, want: Vec<Capability>) -> FrontendHello {
    FrontendHello {
        name: "test-fe".to_string(),
        kind,
        contract_version: version,
        want,
    }
}

fn all_caps() -> Vec<Capability> {
    vec![
        Capability::History,
        Capability::LiveEvents,
        Capability::SessionInfo,
    ]
}

/// Independent test-frontend reducer: same trait, separately written
/// transcript — parity with the headless runner is earned, not shared.
#[derive(Debug, Default)]
struct TestReducer {
    transcript: Vec<(u64, &'static str, Option<String>, Vec<u8>)>,
}

impl ResyncReducer for TestReducer {
    fn reducer_version() -> u32 {
        corelib::snapshots::SNAPSHOT_REDUCER_VERSION
    }

    fn reduce(&mut self, event: &EventEnvelope) {
        let kind = match event.kind {
            EventKind::Message => "message",
            EventKind::CallAdmitted => "call-admitted",
            EventKind::CallSettled => "call-settled",
            EventKind::Usage => "usage",
            EventKind::Custom => "custom",
        };
        self.transcript.push((
            event.sequence.get(),
            kind,
            event.call.as_ref().map(|c| c.as_str().to_string()),
            event.payload.clone(),
        ));
    }
}

#[test]
fn handshake_negotiates_exact_version_and_echoes_kind() {
    let dir = root("handshake");
    let set_dir = dir.join("s.segments");
    std::fs::create_dir_all(&set_dir).unwrap();

    let (_, grant) = Session::handshake(
        &set_dir,
        session(),
        &hello(FrontendKind::Headless, CONTRACT_VERSION, all_caps()),
    )
    .expect("v1 headless negotiates");
    assert_eq!(grant.contract_version, CONTRACT_VERSION);
    assert_eq!(grant.kind, FrontendKind::Headless);
    assert_eq!(grant.granted, all_caps());

    // Every wrong version is refused, and the wrong versions are derived
    // from the constant rather than written as literals. A hardcoded `2`
    // was correct while the contract sat at 1 and silently became the
    // *current* version the moment it moved — turning this negative case
    // into a positive one that unwraps a successful handshake.
    for bad in [
        0,
        CONTRACT_VERSION.saturating_sub(1),
        CONTRACT_VERSION.saturating_add(1),
        u32::MAX,
    ] {
        assert_eq!(
            Session::handshake(
                &set_dir,
                session(),
                &hello(FrontendKind::Rpc, bad, all_caps())
            )
            .unwrap_err(),
            HostError::IncompatibleContract {
                have: CONTRACT_VERSION,
                want: bad
            }
        );
    }
    let mut nameless = hello(FrontendKind::Rpc, CONTRACT_VERSION, all_caps());
    nameless.name = String::new();
    assert_eq!(
        Session::handshake(&set_dir, session(), &nameless).unwrap_err(),
        HostError::InvalidHello("name must be 1-128 bytes")
    );
    let mut long = hello(FrontendKind::Rpc, CONTRACT_VERSION, all_caps());
    long.name = "x".repeat(129);
    assert!(matches!(
        Session::handshake(&set_dir, session(), &long).unwrap_err(),
        HostError::InvalidHello(_)
    ));
    assert_eq!(
        FrontendKind::parse("hologram").unwrap_err(),
        HostError::UnknownKind("hologram".to_string())
    );
    assert_eq!(
        Capability::parse("mind-meld").unwrap_err(),
        HostError::UnknownCapability("mind-meld".to_string())
    );
}

#[test]
fn wire_tags_are_pinned() {
    // Exhaustive by construction, on purpose. Three loose
    // `assert_eq!(kind.wire_tag(), "...")` lines pin only the kinds
    // somebody remembered to write down: add a fourth variant and this
    // test still compiles and still passes while the new tag ships
    // unpinned. A `match` is the one construct the compiler refuses to
    // let go stale, so a missing arm is a build failure instead of a
    // silent hole in the contract.
    fn pinned(kind: FrontendKind) -> &'static str {
        match kind {
            FrontendKind::Rpc => "rpc",
            FrontendKind::Headless => "headless",
            FrontendKind::Tui => "tui",
        }
    }

    let kinds = [FrontendKind::Rpc, FrontendKind::Headless, FrontendKind::Tui];
    for kind in kinds {
        assert_eq!(
            kind.wire_tag(),
            pinned(kind),
            "{} is pinned to a different tag than the contract documents",
            pinned(kind)
        );
    }

    // The tags are distinct, so no two kinds can collapse onto one name
    // on the wire and make the list above ambiguous.
    let mut tags: Vec<&str> = kinds.iter().map(|k| k.wire_tag()).collect();
    let total = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(
        tags.len(),
        total,
        "every kind has its own wire tag: {tags:?}"
    );

    assert_eq!(Capability::History.wire_tag(), "history");
    assert_eq!(Capability::LiveEvents.wire_tag(), "live-events");
    assert_eq!(Capability::SessionInfo.wire_tag(), "session-info");

    // Every journaled kind projects to its documented tag.
    let dir = root("tags");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "m");
    for (seq, kind, call) in [
        (2, EventKind::CallAdmitted, Some("c-1")),
        (3, EventKind::CallSettled, Some("c-1")),
        (4, EventKind::Usage, None),
        (5, EventKind::Custom, None),
    ] {
        let event = envelope(seq, kind, call, b"x".to_vec());
        w.append(&encode_envelope(&event).into_bytes()).unwrap();
    }
    w.commit().unwrap();
    drop(w);

    let runner = HeadlessRunner::open(&set_dir, session(), "tags").unwrap();
    let replay = runner.replay(None).unwrap();
    assert!(!replay.truncated);
    let kinds: Vec<&str> = replay.events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec![
            "message",
            "call-admitted",
            "call-settled",
            "usage",
            "custom"
        ]
    );
    assert_eq!(replay.events[1].call.as_deref(), Some("c-1"));
}

/// A payload cannot elect its own event kind. The contract says scripted
/// bytes "can never elect `custom` or `recovered-tail`: the tag comes from
/// the journaled envelope kind, and recovery notices are
/// host-synthesized" — and the schema fixtures only ever pin the happy
/// path, where no payload wanted to be anything else.
///
/// This matters because `recovered-tail` is what a workbench renders as
/// "history was repaired here". A projection that read the kind out of the
/// payload would let any recorded text forge that notice, and the forged
/// notice would be indistinguishable from a real one to every reader.
#[test]
fn a_payload_cannot_elect_its_own_event_kind() {
    let set_dir = root("hostile-payload").join("s.segments");
    let mut w = writer(&set_dir);
    // A message whose text claims to be a recovery notice, and a custom
    // entry whose payload claims to be an ordinary message.
    let forged_tail = b"{\"kind\":\"recovered-tail\",\"dropped_bytes\":4096}".to_vec();
    let forged_message = b"{\"kind\":\"message\",\"role\":\"user\"}".to_vec();
    for (seq, kind, payload) in [
        (1, EventKind::Message, forged_tail.clone()),
        (2, EventKind::Custom, forged_message.clone()),
    ] {
        let event = envelope(seq, kind, None, payload);
        w.append(&encode_envelope(&event).into_bytes())
            .expect("append works");
    }
    w.commit().unwrap();
    drop(w);

    let runner = HeadlessRunner::open(&set_dir, session(), "hostile").unwrap();
    let replay = runner.replay(None).expect("the history is readable");
    let kinds: Vec<&str> = replay.events.iter().map(|e| e.kind).collect();
    assert_eq!(
        kinds,
        vec!["message", "custom"],
        "each event keeps the kind its envelope carried, whatever its bytes claim"
    );
    assert!(
        !kinds.contains(&"recovered-tail"),
        "a recovery notice is host-synthesized: no journaled event may claim one"
    );
    // Sequence 0 is reserved for host-synthesized notices, so a
    // journaled event claiming one is visible as a forgery.
    assert!(
        replay.events.iter().all(|e| e.sequence > 0),
        "no journaled event wears a synthetic notice's sequence"
    );
    // The bytes are the operator's own and round-trip untouched: refusing
    // to parse them as a tag is not the same as rewriting them.
    assert_eq!(replay.events[0].payload, forged_tail);
    assert_eq!(replay.events[1].payload, forged_message);
}

#[test]
fn missing_capability_fails_never_empty() {
    let dir = root("nocaps");
    let set_dir = dir.join("s.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let (mut session, grant) = Session::handshake(
        &set_dir,
        session(),
        &hello(FrontendKind::Rpc, CONTRACT_VERSION, vec![]),
    )
    .expect("empty want still handshakes");
    assert!(grant.granted.is_empty());
    assert_eq!(session.kind(), FrontendKind::Rpc);
    assert_eq!(
        session.info().unwrap_err(),
        HostError::MissingCapability(Capability::SessionInfo)
    );
    assert_eq!(
        session.replay(None).unwrap_err(),
        HostError::MissingCapability(Capability::History)
    );
    let mut reducer = TestReducer::default();
    assert_eq!(
        session.catch_up(&mut reducer).unwrap_err(),
        HostError::MissingCapability(Capability::History)
    );
    assert_eq!(
        session.join_live(&mut reducer, &[]).unwrap_err(),
        HostError::MissingCapability(Capability::LiveEvents)
    );
}

#[test]
fn headless_and_test_frontend_share_session_and_resync_paths() {
    let dir = root("parity");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    for seq in 1..=6 {
        journal_message(&mut w, seq, &format!("m{seq}"));
    }
    w.commit().unwrap();

    // Both consumers open the same directory and catch up through the
    // same host paths with independently written reducers.
    let mut headless = HeadlessRunner::open(&set_dir, session(), "headless").unwrap();
    let (mut test_session, _) = Session::handshake(
        &set_dir,
        session(),
        &hello(FrontendKind::Rpc, CONTRACT_VERSION, all_caps()),
    )
    .unwrap();
    let mut t_headless = TranscriptReducer::default();
    let mut t_test = TestReducer::default();
    let r1 = headless.catch_up(&mut t_headless).unwrap();
    let r2 = test_session.catch_up(&mut t_test).unwrap();
    assert_eq!((r1.applied, r1.high_water), (6, Some(6)));
    assert_eq!((r2.applied, r2.high_water), (6, Some(6)));
    assert_eq!(t_headless.transcript, t_test.transcript);
    assert_eq!(headless.consumed().map(|s| s.get()), Some(6));

    // Dual-write two more facts (durable truth first), then deliver a
    // live batch with a duplicate and a gap marker to both consumers.
    let e7 = journal_message(&mut w, 7, "m7");
    let e8 = journal_message(&mut w, 8, "m8");
    w.commit().unwrap();
    let batch = vec![
        SpineEvent::Event(e7.clone()),
        SpineEvent::Event(e7.clone()),
        SpineEvent::Lagged {
            dropped: 1,
            first_dropped: 8,
            last_dropped: 8,
        },
    ];
    let j1 = headless.join_live(&mut t_headless, &batch).unwrap();
    let j2 = test_session.join_live(&mut t_test, &batch).unwrap();
    assert_eq!((j1.applied, j1.duplicates, j1.gap), (1, 1, true));
    assert_eq!((j2.applied, j2.duplicates, j2.gap), (1, 1, true));

    // Second catch-up converges the gap identically on both sides.
    let r1 = headless.catch_up(&mut t_headless).unwrap();
    let r2 = test_session.catch_up(&mut t_test).unwrap();
    assert_eq!((r1.applied, r2.applied), (1, 1));
    assert_eq!(t_headless.transcript, t_test.transcript);
    let seqs: Vec<u64> = t_headless
        .transcript
        .iter()
        .map(|(s, _, _, _)| *s)
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 7, 8]);

    // Close is observed, not assumed, by both.
    let j1 = headless
        .join_live(&mut t_headless, &[SpineEvent::Closed])
        .unwrap();
    assert!(j1.closed);
    let _ = e8;
    drop(w);
}

#[test]
fn replay_is_bounded_and_resumable() {
    let dir = root("bounded");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    for seq in 1..=4106u64 {
        journal_message(&mut w, seq, "x");
    }
    w.commit().unwrap();
    drop(w);

    let runner = HeadlessRunner::open(&set_dir, session(), "bounded").unwrap();
    let info = runner.info().unwrap();
    assert_eq!(info.high_water, Some(4106));
    let first = runner.replay(None).unwrap();
    assert_eq!(first.events.len(), frontend::MAX_REPLAY_EVENTS);
    assert!(first.truncated, "past-cap replay must flag truncation");
    let rest = runner.replay(Some(Sequence::new(4096).unwrap())).unwrap();
    assert_eq!(rest.events.len(), 10);
    assert!(!rest.truncated);
    assert_eq!(rest.events.last().map(|e| e.sequence), Some(4106));
}

#[test]
fn reader_paths_refuse_gaps_and_foreign_history() {
    // Gap: two segment files with a missing middle index refuse.
    let dir = root("gap");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "m1");
    w.commit().unwrap();
    drop(w);
    std::fs::copy(
        set_dir.join("seg-000001.wispj"),
        set_dir.join("seg-000003.wispj"),
    )
    .unwrap();
    let runner = HeadlessRunner::open(&set_dir, session(), "gap").unwrap();
    let err = runner.replay(None).unwrap_err();
    assert!(
        matches!(err, HostError::HistoryCorrupt(reason) if reason.contains("gap")),
        "gap refuses loudly, got {err:?}"
    );

    // Foreign session: another session's directory never leaks across.
    let other = root("foreign");
    let other_set = other.join("s.segments");
    let mut w = LockedSegmentWriter::create_or_recover_with_quota(
        &other_set,
        SessionId::new("s-other").unwrap(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0;
    let foreign = EventEnvelope {
        session: SessionId::new("s-other").unwrap(),
        branch: branch(),
        sequence: Sequence::new(1).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: corelib::SchemaVersion::V0,
        payload: b"nope".to_vec(),
    };
    w.append(&encode_envelope(&foreign).into_bytes()).unwrap();
    w.commit().unwrap();
    drop(w);
    let runner = HeadlessRunner::open(&other_set, session(), "foreign").unwrap();
    assert_eq!(
        runner.info().unwrap_err(),
        HostError::HistoryCorrupt("foreign session in history")
    );
}

#[test]
fn head_torn_tail_reports_recovery_pending_not_corruption() {
    let dir = root("headtorn");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "m1");
    w.commit().unwrap();
    drop(w);
    // Unrepaired torn head: the writer has not run recovery, so a
    // reader must retry-after-writer, not declare the prefix dead.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(set_dir.join("seg-000001.wispj"))
            .unwrap();
        file.write_all(b"\x00\x00\x00\x10truncated!!").unwrap();
        file.sync_all().unwrap();
    }
    let runner = HeadlessRunner::open(&set_dir, session(), "headtorn").unwrap();
    assert_eq!(runner.replay(None).unwrap_err(), HostError::RecoveryPending);
    assert_eq!(runner.info().unwrap_err(), HostError::RecoveryPending);
}

#[test]
fn empty_directory_reads_as_empty_history() {
    let dir = root("empty");
    let set_dir = dir.join("s.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let mut runner = HeadlessRunner::open(&set_dir, session(), "empty").unwrap();
    assert_eq!(
        runner.info().unwrap().high_water,
        None,
        "unwritten session has no top"
    );
    let replay = runner.replay(None).unwrap();
    assert!(replay.events.is_empty() && !replay.truncated);
    let mut reducer = TranscriptReducer::default();
    let report = runner.catch_up(&mut reducer).unwrap();
    assert_eq!((report.applied, report.high_water), (0, None));
}

#[test]
fn recovery_notices_are_visible_to_readers() {
    let dir = root("recovered");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "m1");
    journal_message(&mut w, 2, "m2");
    w.commit().unwrap();
    drop(w);
    // Torn tail: garbage frame bytes the writer never committed.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(set_dir.join("seg-000001.wispj"))
            .unwrap();
        file.write_all(b"\x00\x00\x00\x10truncated!!").unwrap();
        file.sync_all().unwrap();
    }
    // Writer recovery repairs the tail (recovery path is the writer's
    // job; the reader only observes the notice).
    let mut w = writer(&set_dir);
    let mut saw_tail = false;
    w.replay(|item| {
        if matches!(item, corelib::journal::ReplayItem::RecoveredTail(_)) {
            saw_tail = true;
        }
        true
    })
    .unwrap();
    assert!(saw_tail, "repair happened");
    drop(w);

    let mut runner = HeadlessRunner::open(&set_dir, session(), "recovered").unwrap();
    let replay = runner.replay(None).unwrap();
    let kinds: Vec<&str> = replay.events.iter().map(|e| e.kind).collect();
    assert!(
        kinds.contains(&"recovered-tail"),
        "repair notice visible, got {kinds:?}"
    );
    assert_eq!(replay.recovery_notices.len(), 1);
    let seqs: Vec<u64> = replay
        .events
        .iter()
        .filter(|e| e.kind == "message")
        .map(|e| e.sequence)
        .collect();
    assert_eq!(seqs, vec![1, 2], "durable prefix intact");
    let mut reducer = TranscriptReducer::default();
    let first = runner.catch_up(&mut reducer).unwrap();
    assert_eq!(first.recovery_notices.len(), 1);
    let second = runner.catch_up(&mut reducer).unwrap();
    assert!(second.recovery_notices.is_empty(), "notice is not replayed");
}

/// The tags themselves are pinned by `wire_tags_are_pinned`, and the
/// refusal of an unknown tag is covered — but the *success* direction of
/// `Capability::parse` was never asserted anywhere. Every existing
/// fixture exercises only its failure case, or reads the literal back
/// out of `wire_tag` without going through `parse`.
///
/// That leaves a silent mis-routing: swapping two arms of `parse` — so
/// `"history"` yields `LiveEvents` — leaves the pinned literal test
/// green, leaves the unknown-tag rejection green, and hands every caller
/// the wrong capability. Since the host grants `want` verbatim rather
/// than filtering it, nothing downstream would notice either.
///
/// The round-trip is therefore pinned for every capability, and the tags
/// are checked to be distinct so two capabilities can never collapse onto
/// one name. That is the whole enforcement story: the host's hello takes
/// an already-parsed `Vec<Capability>`, so `parse` is the *only* place an
/// unknown or mis-routed tag can be caught, and it is the only place the
/// contract lives.
#[test]
fn every_capability_tag_parses_back_to_itself() {
    let all = [
        Capability::History,
        Capability::LiveEvents,
        Capability::SessionInfo,
    ];
    for capability in all {
        let tag = capability.wire_tag();
        assert_eq!(
            Capability::parse(tag).expect("a pinned tag parses"),
            capability,
            "{tag} must parse back to {capability:?}, or a caller asking for one \\
             capability is silently handed another"
        );
    }

    // Distinct tags, or the round-trip above would still pass while two
    // capabilities shared a name on the wire.
    let mut tags: Vec<&str> = all.iter().map(|c| c.wire_tag()).collect();
    let total = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(
        tags.len(),
        total,
        "every capability has its own wire tag: {tags:?}"
    );

    // The host grants exactly what was asked and filters nothing, which
    // is why the round-trip above is the only place a tag is validated.
    let dir = root("cap-round-trip");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "m");
    drop(w);
    let (_, grant) = Session::handshake(
        &set_dir,
        session(),
        &hello(
            FrontendKind::Headless,
            CONTRACT_VERSION,
            vec![Capability::SessionInfo],
        ),
    )
    .expect("a single-capability hello negotiates");
    assert_eq!(
        grant.granted,
        vec![Capability::SessionInfo],
        "the grant is the request verbatim: the host does no filtering of its own"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The success direction of `FrontendKind::parse`, pinned for every
/// kind — the counterpart to `every_capability_tag_parses_back_to_itself`
/// for the other hand-typed tag on the wire.
///
/// `wire_tags_are_pinned` reads each literal back out of `wire_tag`
/// without ever going through `parse`, so swapping two arms of `parse`
/// leaves it green while every caller is handed the wrong kind — and the
/// host echoes that kind into its grant and its log, so the mistake
/// propagates silently. `parse` is the only place an unknown or
/// mis-routed tag can be caught, so the round-trip is asserted there.
///
/// The `tui` kind added at contract version 2 is included: a new tag
/// with no round-trip assertion is exactly the case this covers.
#[test]
fn every_frontend_kind_tag_parses_back_to_itself() {
    let all = [FrontendKind::Rpc, FrontendKind::Headless, FrontendKind::Tui];
    for kind in all {
        let tag = kind.wire_tag();
        assert_eq!(
            FrontendKind::parse(tag).expect("a pinned tag parses"),
            kind,
            "{tag} must parse back to {kind:?}, or a frontend is silently \
             attached to the wrong surface"
        );
    }

    // Distinct tags, or the round-trip above would still pass while two
    // kinds shared a name on the wire.
    let mut tags: Vec<&str> = all.iter().map(|k| k.wire_tag()).collect();
    let total = tags.len();
    tags.sort_unstable();
    tags.dedup();
    assert_eq!(
        tags.len(),
        total,
        "every kind has its own wire tag: {tags:?}"
    );

    // The v1 tags are frozen: adding `tui` widened the set, it did not
    // rename anything a v1 host or frontend already spoke.
    assert_eq!(FrontendKind::Rpc.wire_tag(), "rpc");
    assert_eq!(FrontendKind::Headless.wire_tag(), "headless");

    // And the bump is the one the contract records.
    assert_eq!(CONTRACT_VERSION, 2, "the terminal kind landed at version 2");
}
