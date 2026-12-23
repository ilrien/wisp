//! Slow-consumer conformance for the bounded event spine (EVE-07).
//!
//! Doctrine: no sleeps, no threads in assertions; causality is expressed
//! by explicit publish/drain operations. Logical record/byte bounds and
//! exact coverage are asserted without deduplication masking. These
//! assertions are not allocator measurements. Oversized rejection uses
//! borrow-before-clone admission; control fan-out is checked separately.

use corelib::envelope::EventEnvelope;
use corelib::ids::{BranchId, SessionId};
use corelib::versioning::Sequence;
use corelib::{
    Control, ControlLimits, Spine, SpineError, SpineEvent, SpineLimits, SubscriberLimits,
};

fn env(session: &str, sequence: u64, payload_len: usize) -> EventEnvelope {
    EventEnvelope {
        session: SessionId::new(session).expect("valid"),
        branch: BranchId::new("main").expect("valid"),
        sequence: Sequence::new(sequence).expect("nonzero"),
        parent: None,
        kind: corelib::EventKind::Message,
        call: None,
        plugin: None,
        schema: corelib::SchemaVersion::V0,
        payload: vec![0xaa; payload_len],
    }
}

fn sub(max_messages: usize, max_bytes: usize) -> SubscriberLimits {
    SubscriberLimits {
        max_messages,
        max_bytes,
    }
}

fn tight_limits(max_messages: usize, max_bytes: usize) -> SpineLimits {
    SpineLimits {
        max_subscribers: 4,
        default_subscriber: sub(max_messages, max_bytes),
        control: ControlLimits { max_pending: 4 },
    }
}

fn session(name: &str) -> SessionId {
    SessionId::new(name).expect("valid")
}

#[test]
fn slow_consumer_allocation_stays_bounded_and_gaps_are_exact() {
    let mut spine = Spine::new(session("s"), tight_limits(4, 64 * 1024));
    let subscriber = spine.subscribe(sub(4, 64 * 1024)).expect("under limit");
    // Publish 100 well-formed events into a 4-slot ring.
    for sequence in 1..=100u64 {
        spine.publish(&env("s", sequence, 32)).expect("open");
    }
    let (bulk, _control) = spine.drain(&subscriber).expect("live subscriber");
    // Events and markers share ONE four-record limit.
    let events: Vec<u64> = bulk
        .iter()
        .filter_map(|event| match event {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    assert!(events.len() <= 4, "events exceed ring: {events:?}");
    assert!(
        bulk.len() <= 4,
        "markers+events exceed bound: {}",
        bulk.len()
    );
    // Every sequence 1..=100 is accounted exactly once across markers and
    // delivered events, with markers sorted and non-overlapping.
    let mut covered: Vec<u64> = Vec::new();
    let mut last_marker_end = 0u64;
    for event in &bulk {
        if let SpineEvent::Lagged {
            dropped,
            first_dropped,
            last_dropped,
        } = event
        {
            assert!(
                *first_dropped > last_marker_end,
                "markers must be sorted and non-overlapping"
            );
            assert_eq!(*dropped as u64, last_dropped - first_dropped + 1);
            covered.extend(*first_dropped..=*last_dropped);
            last_marker_end = *last_dropped;
        }
    }
    covered.extend_from_slice(&events);
    covered.sort_unstable();
    assert_eq!(
        covered.len(),
        100,
        "coverage must be exact without dedup mask"
    );
    assert_eq!(covered, (1..=100).collect::<Vec<u64>>());
}

#[test]
fn byte_cap_bounds_ring_and_oversize_events_are_marked_dropped() {
    let mut spine = Spine::new(session("s"), tight_limits(8, 512));
    let subscriber = spine.subscribe(sub(8, 512)).expect("under limit");
    // One event larger than the entire channel can never be delivered;
    // it is announced, not silently truncated, and never copied into the
    // channel (publish borrows; rejection records the sequence only).
    spine.publish(&env("s", 1, 600)).expect("open");
    let (bulk, _) = spine.drain(&subscriber).expect("live subscriber");
    assert_eq!(
        bulk,
        vec![SpineEvent::Lagged {
            dropped: 1,
            first_dropped: 1,
            last_dropped: 1
        }]
    );
    // Bounded-byte fills: 400 accounted bytes (payload+64) each.
    for sequence in 2..=10u64 {
        spine.publish(&env("s", sequence, 336)).expect("open");
    }
    let (bulk, _) = spine.drain(&subscriber).expect("live subscriber");
    let events: Vec<u64> = bulk
        .iter()
        .filter_map(|e| match e {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    assert!(events.len() <= 1, "byte cap exceeded: {events:?}");
    // Exact ordered records: marker(s) first, then the retained event.
    let mut all: Vec<u64> = Vec::new();
    for event in &bulk {
        match event {
            SpineEvent::Lagged {
                dropped,
                first_dropped,
                last_dropped,
            } => {
                assert_eq!(*dropped as u64, last_dropped - first_dropped + 1);
                all.extend(*first_dropped..=*last_dropped);
            }
            SpineEvent::Event(env) => all.push(env.sequence.get()),
            SpineEvent::Closed => panic!("not closed"),
        }
    }
    all.sort_unstable();
    assert_eq!(all.len(), 9, "no double-covered or missing sequences");
    assert_eq!(all, (2..=10).collect::<Vec<u64>>());
}

#[test]
fn control_signals_stay_responsive_under_bulk_flood() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 4096));
    let subscriber = spine.subscribe(sub(2, 4096)).expect("under limit");
    // Saturate the bulk ring: far more events than capacity, no drains.
    for sequence in 1..=50u64 {
        spine.publish(&env("s", sequence, 128)).expect("open");
    }
    // One drain observes BOTH channels: control arrives and the bounded,
    // lossy-with-markers bulk flood is visible in the same drain.
    spine
        .publish_control(Control::Cancel)
        .expect("control ring is independent");
    let (bulk, controls) = spine.drain(&subscriber).expect("live subscriber");
    assert_eq!(controls, vec![Control::Cancel]);
    assert!(
        bulk.iter()
            .filter(|e| matches!(e, SpineEvent::Event(_)))
            .count()
            <= 2
    );
    assert!(bulk.iter().any(|e| matches!(e, SpineEvent::Lagged { .. })));
    // Filling control rings to capacity (4) is accepted; the 5th is
    // refused all-or-nothing, not queued.
    for _ in 0..4 {
        spine.publish_control(Control::Flush).expect("bound is 4");
    }
    assert_eq!(
        spine.publish_control(Control::Flush),
        Err(SpineError::ControlOverflow)
    );
    // Refusal delivered nothing: exactly the four accepted signals remain.
    let (_, controls) = spine.drain(&subscriber).expect("live subscriber");
    assert_eq!(controls, vec![Control::Flush; 4]);
}

#[test]
fn control_is_observed_independently_of_bulk_and_reaches_every_subscriber() {
    let mut spine = Spine::new(session("s"), tight_limits(1, 256));
    let a = spine.subscribe(sub(1, 256)).expect("a");
    let b = spine.subscribe(sub(1, 256)).expect("b");
    for sequence in 1..=5u64 {
        spine.publish(&env("s", sequence, 16)).expect("open");
    }
    spine
        .publish_control(Control::Cancel)
        .expect("delivered to both");
    // Control-only polling must not traverse or consume either backlog.
    assert_eq!(spine.drain_controls(&a).unwrap(), vec![Control::Cancel]);
    assert_eq!(spine.drain_controls(&b).unwrap(), vec![Control::Cancel]);
    assert!(spine.drain_controls(&a).unwrap().is_empty());
    let (bulk_a, controls_a) = spine.drain(&a).unwrap();
    let (bulk_b, controls_b) = spine.drain(&b).unwrap();
    assert_eq!(bulk_a, vec![gap(5, 1, 5)]);
    assert_eq!(bulk_b, bulk_a);
    assert!(controls_a.is_empty() && controls_b.is_empty());
}

#[test]
fn publisher_never_blocks_and_subscribers_are_isolated() {
    let mut spine = Spine::new(session("s"), tight_limits(1, 256));
    let lagging = spine.subscribe(sub(1, 256)).expect("under limit");
    let draining = spine.subscribe(sub(16, 16 * 1024)).expect("under limit");
    // Phase 1: exactly what fits the healthy ring (16) arrives intact
    // while the 1-slot subscriber lags hard.
    for sequence in 1..=16u64 {
        spine
            .publish(&env("s", sequence, 16))
            .expect("publish never blocks");
    }
    let (healthy, _) = spine.drain(&draining).expect("live subscriber");
    let got: Vec<u64> = healthy
        .iter()
        .filter_map(|e| match e {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    assert_eq!(
        got,
        (1..=16).collect::<Vec<u64>>(),
        "healthy subscriber lost nothing"
    );
    assert!(!healthy
        .iter()
        .any(|e| matches!(e, SpineEvent::Lagged { .. })));
    // Phase 2: keep flooding; the healthy ring now also overflows, but
    // its drops are its own (bounded, marked) and drops stay per-channel.
    for sequence in 17..=40u64 {
        spine
            .publish(&env("s", sequence, 16))
            .expect("publish never blocks");
    }
    let (healthy2, _) = spine.drain(&draining).expect("live subscriber");
    let got2: Vec<u64> = healthy2
        .iter()
        .filter_map(|e| match e {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    assert!(
        got2.len() <= 16,
        "healthy ring overflowed its own bound: {got2:?}"
    );
    assert!(healthy2
        .iter()
        .any(|e| matches!(e, SpineEvent::Lagged { .. })));
    let (lagged_bulk, _) = spine.drain(&lagging).expect("live subscriber");
    let mut lagging_view: Vec<u64> = lagged_bulk
        .iter()
        .filter_map(|e| match e {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    for event in &lagged_bulk {
        if let SpineEvent::Lagged {
            first_dropped,
            last_dropped,
            ..
        } = event
        {
            lagging_view.extend(*first_dropped..=*last_dropped);
        }
    }
    lagging_view.sort_unstable();
    assert_eq!(lagging_view, (1..=40).collect::<Vec<u64>>());
}

#[test]
fn mixed_fitting_and_oversized_events_keep_exact_ordered_markers() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let subscriber = spine.subscribe(sub(2, 128)).expect("under limit");
    // Sequence 1 fits (64 accounted). Sequence 2 (payload 65 -> 129) is
    // over-channel and rejected. Sequence 3 fits but forces eviction.
    spine.publish(&env("s", 1, 0)).expect("open");
    spine
        .publish(&env("s", 2, 65))
        .expect("rejected event is announced");
    spine.publish(&env("s", 3, 0)).expect("open");
    let (bulk, _) = spine.drain(&subscriber).expect("live subscriber");
    // Both drops merge into one conservative coalesced range (spec allows
    // over-coverage under marker pressure), then the retained event 3.
    assert_eq!(bulk.len(), 2);
    assert!(matches!(
        &bulk[0],
        SpineEvent::Lagged {
            dropped: 2,
            first_dropped: 1,
            last_dropped: 2
        }
    ));
    assert_eq!(bulk[1], SpineEvent::Event(env("s", 3, 0)));
}

#[test]
fn close_lifecycle_high_water_and_single_session() {
    let mut spine = Spine::new(session("sess"), SpineLimits::default());
    let subscriber = spine.subscribe(sub(8, 8 * 1024)).expect("under limit");
    for sequence in 1..=3u64 {
        spine.publish(&env("sess", sequence, 8)).expect("open");
    }
    assert_eq!(spine.high_water(), Some(3));
    // Non-monotonic publishes do not lower the high-water mark.
    spine.publish(&env("sess", 2, 8)).expect("open");
    assert_eq!(spine.high_water(), Some(3));
    // Foreign sessions are refused; high-water stays session-scoped.
    assert_eq!(
        spine.publish(&env("other", 9, 8)),
        Err(SpineError::ForeignSession)
    );
    assert_eq!(spine.high_water(), Some(3));
    spine.close();
    assert_eq!(spine.publish(&env("sess", 4, 8)), Err(SpineError::Closed));
    assert!(spine.subscribe(sub(1, 1024)).is_err());
    assert_eq!(
        spine.publish_control(Control::Cancel),
        Err(SpineError::Closed)
    );
    let (bulk, _) = spine.drain(&subscriber).expect("closed but drainable");
    // Buffered in publish order: 1, 2, 3, then the re-published 2, plus
    // the terminal Closed marker.
    let seqs: Vec<u64> = bulk
        .iter()
        .filter_map(|e| match e {
            SpineEvent::Event(env) => Some(env.sequence.get()),
            _ => None,
        })
        .collect();
    assert_eq!(seqs, vec![1, 2, 3, 2]);
    assert_eq!(bulk.last(), Some(&SpineEvent::Closed));
    // Repeated close before and after drains cannot re-arm Closed.
    spine.close();
    spine.close();
    let (tail, _) = spine.drain(&subscriber).expect("drain again");
    assert!(tail.is_empty(), "no second Closed marker: {tail:?}");
    spine.close();
    let (tail2, _) = spine.drain(&subscriber).expect("drain third");
    assert!(tail2.is_empty());
}

fn gap(dropped: usize, first: u64, last: u64) -> SpineEvent {
    SpineEvent::Lagged {
        dropped,
        first_dropped: first,
        last_dropped: last,
    }
}

#[test]
fn oversized_rejection_at_full_ring_preserves_combined_cap() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let token = spine.subscribe(sub(2, 128)).unwrap();
    assert_eq!(spine.publish(&env("s", 1, 0)), Ok(0));
    assert_eq!(spine.publish(&env("s", 2, 0)), Ok(0));
    // One eviction plus the rejected publication: marker must share the
    // two-slot cap, not become an extra third record.
    assert_eq!(spine.publish(&env("s", 3, 65)), Ok(2));
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![gap(2, 1, 3), SpineEvent::Event(env("s", 2, 0))]
    );
}

/// A marker's count is dropped *publications*, not distinct sequences.
///
/// The contract says duplicates are accepted and that "counts represent
/// dropped publications (including duplicates), not range cardinality",
/// and nothing tested either half: a consumer that read `dropped` as
/// "how many sequences am I missing" would mis-model its catch-up the
/// first time a session republished a sequence — which the loop does
/// whenever a follow-up chain re-emits an unknown terminal.
///
/// The range is the safe half and stays a superset, so this fixture also
/// pins that a duplicate-dropped marker still normalises: the next
/// marker starts after it, so a consumer deduplicating by sequence
/// converges exactly as the resync contract requires.
#[test]
fn a_marker_counts_dropped_publications_not_distinct_sequences() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let token = spine.subscribe(sub(2, 128)).unwrap();
    // The same sequence published twice: both are accepted, both are
    // buffered, and neither is coalesced away.
    assert_eq!(spine.publish(&env("s", 5, 0)), Ok(0));
    assert_eq!(spine.publish(&env("s", 5, 0)), Ok(0));
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![
            SpineEvent::Event(env("s", 5, 0)),
            SpineEvent::Event(env("s", 5, 0))
        ],
        "a duplicate publication is buffered, not folded into the first"
    );

    // Overflowing now drops both copies of sequence 5: two publications,
    // one distinct sequence.
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let token = spine.subscribe(sub(2, 128)).unwrap();
    spine.publish(&env("s", 5, 0)).unwrap();
    spine.publish(&env("s", 5, 0)).unwrap();
    assert_eq!(spine.publish(&env("s", 9, 0)), Ok(2));
    assert_eq!(spine.high_water(), Some(9));
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![gap(2, 5, 5), SpineEvent::Event(env("s", 9, 0))],
        "two dropped publications, reported over a range one sequence wide"
    );

    // The range half a consumer actually resyncs from: a later drop
    // starts after the previous range's end, so deduplicating by
    // sequence still converges and no sequence is claimed twice.
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let token = spine.subscribe(sub(2, 128)).unwrap();
    spine.publish(&env("s", 5, 0)).unwrap();
    spine.publish(&env("s", 5, 0)).unwrap();
    spine.publish(&env("s", 9, 0)).unwrap();
    spine.publish(&env("s", 10, 0)).unwrap();
    spine.publish(&env("s", 12, 0)).unwrap();
    spine.publish(&env("s", 13, 0)).unwrap();
    spine.publish(&env("s", 20, 0)).unwrap();
    let drained = spine.drain(&token).unwrap().0;
    let ranges: Vec<(usize, u64, u64)> = drained
        .iter()
        .filter_map(|event| match event {
            SpineEvent::Lagged {
                dropped,
                first_dropped,
                last_dropped,
            } => Some((*dropped, *first_dropped, *last_dropped)),
            _ => None,
        })
        .collect();
    assert!(
        !ranges.is_empty(),
        "the overflow was reported as a marker, never silently"
    );
    assert!(
        ranges.windows(2).all(|pair| pair[0].2 < pair[1].1),
        "ranges are sorted and never overlap, so a consumer deduplicating by sequence converges: {ranges:?}"
    );
    assert!(
        ranges.iter().all(|(_, _, last)| *last <= 20),
        "no range names a sequence past what the spine published: {ranges:?}"
    );
    // Under marker pressure the ranges coalesce: one marker covering
    // 5..=13 for six dropped publications, so it names sequences 6-8 and
    // 11 that were in fact delivered. That over-coverage is the documented
    // safe direction -- a consumer resyncing that range re-reads a few
    // sequences twice and converges -- and the duplicate pair is inside
    // it, so its second publication is counted without the range
    // pretending to name two distinct sequences.
    assert_eq!(
        ranges,
        vec![(6, 5, 13)],
        "marker pressure coalesces into one conservatively over-covering range"
    );
    assert_eq!(
        ranges[0].0 as u64, 6,
        "the count stays the number of dropped publications, duplicates included"
    );
    assert!(
        ranges[0].2 - ranges[0].1 + 1 > ranges[0].0 as u64,
        "and the range is wider than its count: over-coverage, which deduplication absorbs"
    );
    assert_eq!(
        drained.last(),
        Some(&SpineEvent::Event(env("s", 20, 0))),
        "the event that fit is still delivered, after the markers"
    );
    assert_eq!(
        spine.high_water(),
        Some(20),
        "the high-water is the last publication, not the last drop"
    );
}

#[test]
fn terminal_sequence_and_bridging_drops_normalize_without_overflow() {
    let mut spine = Spine::new(session("s"), tight_limits(4, 1));
    let token = spine.subscribe(sub(4, 1)).unwrap();
    for sequence in [u64::MAX - 2, u64::MAX, u64::MAX - 1] {
        assert_eq!(spine.publish(&env("s", sequence, 0)), Ok(1));
    }
    assert_eq!(spine.high_water(), Some(u64::MAX));
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![gap(3, u64::MAX - 2, u64::MAX)]
    );
    // Also exercise the fitting-event eviction path at the terminal value.
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let token = spine.subscribe(sub(2, 128)).unwrap();
    for sequence in [u64::MAX - 2, u64::MAX, u64::MAX - 1, 1] {
        spine.publish(&env("s", sequence, 0)).unwrap();
    }
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![
            gap(3, u64::MAX - 2, u64::MAX),
            SpineEvent::Event(env("s", 1, 0))
        ]
    );
}

#[test]
fn marker_pressure_coalesces_across_holes_and_bridging_normalizes() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 1));
    let token = spine.subscribe(sub(2, 1)).unwrap();
    // Two runs occupy both slots. 7 coalesces with 10 across the 8..9
    // hole, then dropping 8 adds a count within the conservative range.
    for sequence in [1, 10, 7, 8] {
        spine.publish(&env("s", sequence, 0)).unwrap();
    }
    // 7 is nearest to 10, yielding [1], [7..10]; 8 is within that range.
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![gap(1, 1, 1), gap(3, 7, 10)]
    );
    for sequence in [1, 5, 3, 4, 2] {
        spine.publish(&env("s", sequence, 0)).unwrap();
    }
    assert_eq!(spine.drain(&token).unwrap().0, vec![gap(5, 1, 5)]);
}

#[test]
fn control_overflow_fanout_is_atomic_when_only_one_subscriber_is_full() {
    let mut spine = Spine::new(session("s"), tight_limits(2, 128));
    let a = spine.subscribe(sub(2, 128)).unwrap();
    let b = spine.subscribe(sub(2, 128)).unwrap();
    for _ in 0..4 {
        spine.publish_control(Control::Flush).unwrap();
    }
    assert_eq!(spine.drain(&a).unwrap().1, vec![Control::Flush; 4]);
    assert_eq!(
        spine.publish_control(Control::Cancel),
        Err(SpineError::ControlOverflow)
    );
    assert!(spine.drain(&a).unwrap().1.is_empty());
    assert_eq!(spine.drain(&b).unwrap().1, vec![Control::Flush; 4]);
    spine.publish_control(Control::Cancel).unwrap();
    assert_eq!(spine.drain(&a).unwrap().1, vec![Control::Cancel]);
    assert_eq!(spine.drain(&b).unwrap().1, vec![Control::Cancel]);
}

#[test]
fn subscriber_limit_and_invalid_limits_are_refused() {
    let mut spine = Spine::new(
        session("s"),
        SpineLimits {
            max_subscribers: 1,
            ..SpineLimits::default()
        },
    );
    let _first = spine.subscribe(sub(1, 128)).expect("first fits");
    assert!(matches!(
        spine.subscribe(sub(1, 128)),
        Err(SpineError::SubscriberLimit)
    ));
    assert_eq!(spine.subscribe(sub(0, 128)), Err(SpineError::InvalidLimits));
    assert_eq!(spine.subscribe(sub(1, 0)), Err(SpineError::InvalidLimits));
}

#[test]
fn foreign_tokens_and_sessions_are_rejected() {
    let mut spine_a = Spine::new(session("a"), tight_limits(2, 1024));
    let mut spine_b = Spine::new(session("b"), tight_limits(2, 1024));
    let token_a = spine_a.subscribe(sub(2, 1024)).expect("a token");
    let token_b = spine_b.subscribe(sub(2, 1024)).expect("b token");
    spine_a.publish(&env("a", 1, 8)).expect("open");
    // B's token cannot drain A's channel and vice versa.
    assert_eq!(spine_a.drain(&token_b), Err(SpineError::ForeignSubscriber));
    assert_eq!(
        spine_a.drain_controls(&token_b),
        Err(SpineError::ForeignSubscriber)
    );
    assert_eq!(spine_b.drain(&token_a), Err(SpineError::ForeignSubscriber));
    // Cross-session publish is refused on both spines.
    assert_eq!(
        spine_a.publish(&env("b", 2, 8)),
        Err(SpineError::ForeignSession)
    );
    assert_eq!(
        spine_b.publish(&env("a", 2, 8)),
        Err(SpineError::ForeignSession)
    );
    // A's own data is untouched by the rejected operations.
    let (bulk, _) = spine_a.drain(&token_a).expect("a drains own");
    assert_eq!(bulk, vec![SpineEvent::Event(env("a", 1, 8))]);
}

/// Every dropped sequence falls inside some announced gap range.
///
/// The type's own doc says it: "Ranges never under-cover: every dropped
/// sequence is inside some marker." The design note says the same, and
/// neither has a test — nothing in this file asserted containment at
/// all.
///
/// The asymmetry is the whole point. A range is allowed to be *wider*
/// than the loss: over-coverage makes a consumer re-read sequences it
/// already has, which it deduplicates on resync and which costs
/// nothing. Under-coverage is the opposite — a sequence that was dropped
/// and never announced. The consumer resyncs from the published range,
/// finds nothing missing, and concludes the history is complete. The
/// event is gone and nothing anywhere says so.
///
/// That failure is invisible by construction: a lagging subscriber's view
/// looks self-consistent, the gap markers are well-formed, and the
/// consumer is following the protocol exactly. The only way to catch it
/// is to compare what was published against what was announced, which is
/// what this does — by construction rather than by example, over a mix
/// of message-count pressure, byte pressure, and oversized events, since
/// each drops through a different path.
#[test]
fn every_dropped_sequence_is_inside_an_announced_gap() {
    use corelib::spine::SpineEvent;

    // Three regimes, because the three drop paths fail differently: the
    // ring filling by message count, the byte budget filling under small
    // messages, and single events too big to ever fit.
    for (label, max_messages, payload_len, publishes) in [
        ("message pressure", 3usize, 4usize, 12usize),
        ("byte pressure", 64, 40, 12),
        ("oversized events", 64, 4096, 8),
    ] {
        let mut spine = Spine::new(session(label), tight_limits(max_messages, 128));
        let subscriber = spine.subscribe(sub(max_messages, 4096)).expect("subscribe");
        let published: Vec<u64> = (1..=publishes as u64).collect();
        for sequence in &published {
            let _ = spine.publish(&env(label, *sequence, payload_len));
        }

        let (events, _) = spine.drain(&subscriber).expect("drain");

        let mut delivered: Vec<u64> = Vec::new();
        let mut ranges: Vec<(u64, u64)> = Vec::new();
        for event in &events {
            match event {
                SpineEvent::Event(envelope) => delivered.push(envelope.sequence.get()),
                SpineEvent::Lagged {
                    first_dropped,
                    last_dropped,
                    ..
                } => ranges.push((*first_dropped, *last_dropped)),
                SpineEvent::Closed => {}
            }
        }

        // What the subscriber never saw. This is the set that must not
        // contain a silent loss.
        let missing: Vec<u64> = published
            .iter()
            .copied()
            .filter(|sequence| !delivered.contains(sequence))
            .collect();

        for sequence in &missing {
            assert!(
                ranges
                    .iter()
                    .any(|(first, last)| sequence >= first && sequence <= last),
                "{label}: sequence {sequence} was dropped and no gap marker \
                 covers it — the subscriber would resync from the announced \
                 ranges and never learn it is missing. delivered={delivered:?} \
                 ranges={ranges:?}"
            );
        }

        // And the ranges are ordered and non-overlapping, which is what
        // lets a consumer walk them as a resync plan rather than a set.
        for pair in ranges.windows(2) {
            assert!(
                pair[0].1 < pair[1].0,
                "{label}: gap ranges stay ordered and disjoint: {ranges:?}"
            );
        }
    }
}
