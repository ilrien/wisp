//! Projection parity: one journal, two consumers, the same ordered facts.
//!
//! `tui-read-v0.md` states it as the contract — "Headless parity is
//! projection parity: the same event stream projected into `ChatView`
//! must carry the same facts, in order, as the headless
//! `TranscriptReducer` consumes — asserted, not folklore" — and then
//! listed the gate as not written. This is that gate.
//!
//! Two consumers, one input: the journal on disk is reduced by the
//! headless reducer and replayed into the shared view model, and the two
//! are compared after **every** event, not only at the end. A consumer
//! that drops a fact, reorders two, shows one twice, or invents one is
//! caught at the event where it happened and named in the failure — a
//! comparison at the end would report a diff without saying which event
//! caused it, and a view that duplicates an early fact can still match
//! the tail.
//!
//! The expected side is a model written here, in the test, from the
//! projection's documented shape. It is deliberately *not* built by
//! calling `apply_event` again: a gate whose oracle is the code under
//! test cannot fail.

use corelib::resync::ResyncReducer;
use corelib::{BranchId, EventEnvelope, EventKind, SchemaVersion, SessionId};
use frontend::headless::{HeadlessRunner, TranscriptReducer};
use frontend::view::{Role, SessionView, ToolStatus};

/// What a consumer is holding, as ordered facts: the transcript lines in
/// order, then the tool rows in order.
///
/// Two separate sequences, because the view holds them separately and a
/// fact that moved from one to the other is a change a reader would see.
type Facts = (Vec<(Role, String)>, Vec<(String, ToolStatus)>);

fn facts_of(view: &SessionView) -> Facts {
    (
        view.lines()
            .iter()
            .map(|line| (line.role, line.text.clone()))
            .collect(),
        view.tools()
            .iter()
            .map(|row| (row.name.clone(), row.status))
            .collect(),
    )
}

/// The same facts, projected by hand from one reducer fact.
///
/// This is the oracle. Each rule is the documented meaning of the kind:
/// a message appends to the open answer or opens one, an admission and a
/// settle set one tool row, and usage and custom each add a system line
/// carrying their payload.
fn project(facts: &Facts, sequence: u64, kind: &str, call: Option<&str>, payload: &[u8]) -> Facts {
    let (mut lines, mut tools) = facts.clone();
    let text = String::from_utf8_lossy(payload).into_owned();
    match kind {
        "message" => match lines.last_mut() {
            // Streaming appends to the answer that is still open, and
            // opens one when none is: two messages either side of a tool
            // call are one line, two messages in a row are one line.
            Some((role, existing)) if *role == Role::Assistant => existing.push_str(&text),
            _ => lines.push((Role::Assistant, text)),
        },
        "call-admitted" => {
            let name = call.unwrap_or("?").to_string();
            match tools.iter_mut().find(|(row, _)| row == &name) {
                Some((_, status)) => *status = ToolStatus::Running,
                None => tools.push((name, ToolStatus::Running)),
            }
        }
        "call-settled" => {
            let name = call.unwrap_or("?").to_string();
            // A settlement payload's second byte is the outcome
            // discriminant — 0 settled, anything else failed — so a
            // settle that does not carry one fails closed rather than
            // reading as success.
            let status = if payload.get(1) == Some(&0) {
                ToolStatus::Done
            } else {
                ToolStatus::Failed
            };
            match tools.iter_mut().find(|(row, _)| row == &name) {
                Some((_, held)) => *held = status,
                None => tools.push((name, status)),
            }
        }
        "usage" => lines.push((Role::System, format!("usage: {text}"))),
        "custom" => lines.push((Role::System, format!("custom: {text}"))),
        other => panic!("the projection has no meaning for {other:?} at {sequence}"),
    }
    (lines, tools)
}

/// One journal written by hand: every kind the projection names, in an
/// order that is not its own — a settle after another tool's admission, a
/// usage frame between two messages, a settle for a call nobody saw
/// admitted. An order that only ever repeats itself would not catch a
/// consumer that reorders.
fn the_stream() -> Vec<EventEnvelope> {
    let session = SessionId::new("parity").expect("session id");
    let branch = BranchId::new("b").expect("branch id");
    let envelope =
        |sequence: u64, kind: EventKind, call: Option<&str>, payload: &[u8]| EventEnvelope {
            session: session.clone(),
            branch: branch.clone(),
            sequence: corelib::Sequence::new(sequence).expect("valid sequence"),
            parent: None,
            kind,
            call: call.map(|name| corelib::CallId::new(name).expect("valid call id")),
            // A custom entry carries provenance: the journal refuses one
            // without a plugin, so the stream a real writer would accept
            // names one.
            plugin: Some(corelib::PluginId::new("host").expect("plugin id")),
            schema: SchemaVersion::V0,
            payload: payload.to_vec(),
        };
    vec![
        envelope(1, EventKind::Message, None, b"the first answer"),
        envelope(
            2,
            EventKind::CallAdmitted,
            Some("tool/shell"),
            b"tool=tool/shell",
        ),
        envelope(3, EventKind::Message, None, b", streamed on"),
        envelope(
            4,
            EventKind::CallSettled,
            Some("tool/shell"),
            &settled(0, b""),
        ),
        envelope(
            5,
            EventKind::CallAdmitted,
            Some("tool/read"),
            b"tool=tool/read",
        ),
        envelope(6, EventKind::Usage, None, b"in=12 out=34"),
        envelope(
            7,
            EventKind::CallSettled,
            Some("tool/read"),
            &settled(1, b"exit 1"),
        ),
        envelope(8, EventKind::Custom, None, b"note from the host"),
        // A settle for a call that was never admitted: the strip has to
        // carry a row for a call the stream never announced.
        envelope(
            9,
            EventKind::CallSettled,
            Some("tool/never-seen"),
            &settled(2, b"gone"),
        ),
        // Two frames with the same payload and kind: a consumer that
        // deduplicates instead of projecting loses one of them.
        envelope(10, EventKind::Message, None, b"the second answer"),
        envelope(11, EventKind::Message, None, b"the second answer"),
    ]
}

/// A settlement payload as the writer lays it out: a zero tag, the
/// outcome discriminant, the reason's length, then the reason.
///
/// The view reads the discriminant, so a fixture that invented its own
/// bytes would be testing the view's parser against nonsense and the
/// statuses would be an accident of which byte happened to be zero.
/// The discriminants are the writer's: 0 settled, 1 failed, 2 unknown.
fn settled(outcome: u8, reason: &[u8]) -> Vec<u8> {
    let mut payload = vec![
        0u8,
        outcome,
        (reason.len() >> 8) as u8,
        (reason.len() & 0xff) as u8,
    ];
    payload.extend_from_slice(reason);
    payload
}

/// Writes the stream to a real session directory through the public
/// writer, so the consumers read what production would have written, and
/// returns the *segments* directory a reader opens.
///
/// The directory outlives this call: two sessions read it, and the guard
/// that would delete it is released deliberately rather than by a clone
/// that races the readers.
fn journalled() -> std::path::PathBuf {
    let dir = testsupport::scratch::scratch("wisp-projection-parity");
    let session = SessionId::new("parity").expect("session id");
    let segments = dir.as_path().join("segments");
    std::fs::create_dir_all(&segments).expect("segments directory");
    {
        use corelib::segments::{LockedSegmentWriter, SegmentConfig};
        let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
            &segments,
            session,
            corelib::writer::WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            corelib::quota::QuotaConfig {
                budget_bytes: 1 << 26,
            },
        )
        .expect("writer opens");
        for event in the_stream() {
            writer
                .append(&corelib::encode_envelope(&event).into_bytes())
                .expect("frame appends");
            writer.commit().expect("frame commits");
        }
    }
    // The guard would delete the journal out from under the readers, so
    // it hands the path over deliberately — and the path handed over is
    // the segments directory, because that is what a reader opens.
    let root = dir.into_path();
    root.join("segments")
}

#[test]
fn the_view_and_the_headless_reducer_carry_the_same_ordered_facts() {
    let dir = journalled();
    let session = SessionId::new("parity").expect("session id");

    // The headless side: the reference consumer, reducing the journal.
    let mut reducer = TranscriptReducer::default();
    {
        let mut runner = HeadlessRunner::open(&dir, session.clone(), "parity-test")
            .expect("headless session opens");
        runner.catch_up(&mut reducer).expect("headless catches up");
    }
    assert_eq!(
        reducer.transcript.len(),
        the_stream().len(),
        "the reducer consumed every journaled fact"
    );

    // The view side: the same journal, replayed through the host's
    // projection into the shared view model the TUI draws.
    let events = {
        let runner =
            HeadlessRunner::open(&dir, session, "parity-view").expect("view session opens");
        runner.replay(None).expect("replay").events
    };
    assert_eq!(
        events.len(),
        the_stream().len(),
        "the projection surfaced every journaled fact"
    );

    // And the two inputs are the same events, not two similar ones.
    for (index, ((_, kind, call, payload), event)) in
        reducer.transcript.iter().zip(&events).enumerate()
    {
        assert_eq!(*kind, event.kind, "kind agrees at event {index}");
        assert_eq!(
            call.as_deref(),
            event.call.as_deref(),
            "call agrees at event {index}"
        );
        assert_eq!(*payload, event.payload, "payload agrees at event {index}");
    }

    let mut view = SessionView::new();
    let mut expected: Facts = (Vec::new(), Vec::new());
    for (index, event) in events.iter().enumerate() {
        expected = project(
            &expected,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
        view.apply_event(event);
        let actual = facts_of(&view);
        assert_eq!(
            actual, expected,
            "after event {} (sequence {}, kind {:?}) the view and the reducer's \\
             facts diverge: a fact dropped, reordered, duplicated or added shows \\
             here",
            index, event.sequence, event.kind
        );
    }

    // The end state, stated once more as a whole: the transcript reads in
    // the order the journal recorded, and the strip carries one row per
    // call the stream touched.
    let (lines, tools) = facts_of(&view);
    assert_eq!(
        lines
            .iter()
            .map(|(_, text)| text.as_str())
            .collect::<Vec<&str>>(),
        vec![
            // Two messages with a non-message between them still land in
            // one answer, because streaming appends to the open line;
            // the last two share a line too, and both are *present*.
            "the first answer, streamed on",
            "usage: in=12 out=34",
            "custom: note from the host",
            "the second answerthe second answer",
        ],
        "the transcript is the journal's messages and notices, in order, with \\
         both identical frames projected rather than deduplicated"
    );
    assert_eq!(
        tools,
        vec![
            ("tool/shell".to_string(), ToolStatus::Done),
            ("tool/read".to_string(), ToolStatus::Failed),
            // Settled with the unknown discriminant: the strip shows a
            // failure, because that is the row an operator can act on.
            ("tool/never-seen".to_string(), ToolStatus::Failed),
        ],
        "one row per call the stream touched, settled as it settled"
    );
}

/// The oracle is the test's own code, so check it can be wrong: a
/// projection that loses a fact has to be visible as a diff, not
/// swallowed by the comparison above.
#[test]
fn the_oracle_notices_a_dropped_a_reordered_and_a_duplicated_fact() {
    let events = {
        let dir = journalled();
        let session = SessionId::new("parity").expect("session id");
        HeadlessRunner::open(&dir, session, "oracle-test")
            .expect("session opens")
            .replay(None)
            .expect("replay")
            .events
    };
    let mut view = SessionView::new();
    for event in &events {
        view.apply_event(event);
    }
    let actual = facts_of(&view);

    let mut model: Facts = (Vec::new(), Vec::new());
    for event in &events {
        model = project(
            &model,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
    }
    assert_eq!(actual, model, "the model and the view agree");

    // Dropped: skip one message and the model no longer matches.
    let mut dropped: Facts = (Vec::new(), Vec::new());
    for event in events.iter().filter(|event| event.sequence != 1) {
        dropped = project(
            &dropped,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
    }
    assert_ne!(actual, dropped, "a dropped fact is a difference");

    // Reordered: swap the two messages that a non-message frame keeps in
    // different answer lines. Swapping a message with a tool call would
    // move nothing a reader can see — it lands in a different collection —
    // so the swap has to be one that changes the transcript.
    let mut swapped = events.clone();
    let first = swapped
        .iter()
        .position(|event| event.sequence == 1)
        .expect("the first message");
    let third = swapped
        .iter()
        .position(|event| event.sequence == 3)
        .expect("the second message");
    swapped.swap(first, third);
    let mut reordered: Facts = (Vec::new(), Vec::new());
    for event in &swapped {
        reordered = project(
            &reordered,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
    }
    assert_ne!(actual, reordered, "a reordered fact is a difference");

    // Duplicated: apply one message twice.
    let mut duplicated: Facts = (Vec::new(), Vec::new());
    for event in &events {
        duplicated = project(
            &duplicated,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
        if event.sequence == 10 {
            duplicated = project(
                &duplicated,
                event.sequence,
                event.kind,
                event.call.as_deref(),
                &event.payload,
            );
        }
    }
    assert_ne!(actual, duplicated, "a duplicated fact is a difference");

    // Added: a fact the journal never recorded.
    let mut added: Facts = (Vec::new(), Vec::new());
    for event in &events {
        added = project(
            &added,
            event.sequence,
            event.kind,
            event.call.as_deref(),
            &event.payload,
        );
    }
    added.0.push((Role::System, "invented".to_string()));
    assert_ne!(actual, added, "an added fact is a difference");
}

/// The schema the projection and the reducer both name: every kind the
/// host can emit is one both consumers understand, and neither invents a
/// kind the other has never heard of.
#[test]
fn every_emitted_kind_has_a_meaning_on_both_sides() {
    let kinds = [
        EventKind::Message,
        EventKind::CallAdmitted,
        EventKind::CallSettled,
        EventKind::Usage,
        EventKind::Custom,
    ];
    let mut reducer = TranscriptReducer::default();
    let session = SessionId::new("parity").expect("session id");
    for (index, kind) in kinds.iter().enumerate() {
        let event = EventEnvelope {
            session: session.clone(),
            branch: BranchId::new("b").expect("branch id"),
            sequence: corelib::Sequence::new(index as u64 + 1).expect("valid sequence"),
            parent: None,
            kind: *kind,
            call: Some(corelib::CallId::new("call-kind").expect("valid call id")),
            plugin: None,
            schema: SchemaVersion::V0,
            payload: b"payload".to_vec(),
        };
        reducer.reduce(&event);
        assert_eq!(
            reducer.transcript.last().map(|(_, kind, _, _)| *kind),
            Some(match kind {
                EventKind::Message => "message",
                EventKind::CallAdmitted => "call-admitted",
                EventKind::CallSettled => "call-settled",
                EventKind::Usage => "usage",
                EventKind::Custom => "custom",
            }),
            "the reducer names {kind:?}"
        );
    }
    // The view accepts what the reducer names and does not fall through to
    // its "unknown kind" branch for any of them.
    for kind in [
        "message",
        "call-admitted",
        "call-settled",
        "usage",
        "custom",
    ] {
        let mut unknown = SessionView::new();
        unknown.apply_event(&frontend::FrontendEvent {
            sequence: 1,
            kind,
            call: Some("call-kind".to_string()),
            payload: b"payload".to_vec(),
        });
        assert!(
            !unknown
                .lines()
                .iter()
                .any(|line| line.text.starts_with("unknown kind")),
            "{kind} is understood by the view: {:?}",
            unknown.lines()
        );
        assert!(
            !unknown
                .lines()
                .iter()
                .any(|line| line.text.contains("usage:") || line.text.contains("custom:"))
                || kind == "usage"
                || kind == "custom",
            "{kind} is projected, not reported as unknown"
        );
    }
}

/// Compile-time reminder that the reducer version is pinned: a
/// snapshot-seeded consumer has to agree with a fresh one about what a
/// fact is.
#[test]
fn the_reducer_declares_a_version_for_snapshot_seeding() {
    assert_eq!(
        TranscriptReducer::reducer_version(),
        corelib::snapshots::SNAPSHOT_REDUCER_VERSION,
        "the headless reducer is the one snapshots seed"
    );
}
