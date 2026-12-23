//! Context-window accounting is a partition: every event is included or
//! dropped, never both and never neither.
//!
//! `ContextBudget::select` walks backward admitting what fits, and it
//! **stops at the first event that does not fit**: the view is the
//! newest fitting suffix, not a packing with holes in it. That was an
//! open decision once (`docs/design/context-budget-v0.md`); it is now
//! decided, because a view with a hole in it is a view that skipped a
//! turn — and a summary covering the hole would claim a turn it never
//! summarized.
//!
//! This test pins the part that holds under any policy: the two sides
//! partition the input, and the view degrades to protected-only rather
//! than lying about coverage.
//!
//! "Not lying" is an accounting claim. `ContextWindow` reports what the
//! view leaves out in two counters, and a compaction hook reads them to
//! decide whether to summarize. If an event were counted as both
//! included and dropped, a host summing the two would double-count it; if
//! it were counted as neither, the view would silently understate what
//! it discarded — and the only signal that compaction is due is
//! `dropped_events > 0`. Both failures are silent: the numbers look
//! plausible.
//!
//! The protected case is the sharp one. A protected entry is admitted
//! *even when the budget is blown*, so its bytes are inside the budget
//! while its size exceeds it. Counting it as dropped would put the same
//! event on both sides of the partition — the exact double-count this
//! forbids, and the one a "did we already fit?" refactor would introduce.

use corelib::context::{ContextBudget, ContextEvent};

fn event(bytes: u64, protected: bool) -> ContextEvent {
    ContextEvent {
        sequence: corelib::versioning::Sequence::new(bytes.max(1)).expect("a sequence"),
        branch: corelib::ids::BranchId::new("b").expect("static branch"),
        bytes,
        protected,
    }
}

#[test]
fn every_event_is_either_included_or_dropped_and_never_both() {
    // Ordinary events, a protected root that fits, and a protected
    // summary that does not.
    let events = vec![
        event(10, false),
        event(100, false),
        event(5, true),
        event(999, true),
        event(1, false),
    ];
    let window = ContextBudget { max_bytes: 50 }.select(&events);

    assert_eq!(
        window.included.len() as u64 + window.dropped_events,
        events.len() as u64,
        "the two sides partition the input: {:?}",
        window.included
    );

    // Protected entries are admitted regardless of size, and therefore
    // never appear on the dropped side.
    for protected in events.iter().filter(|e| e.protected) {
        assert!(
            window.included.contains(protected),
            "a protected entry is admitted even when oversized: {protected:?}"
        );
    }

    // The oversized protected entry's bytes are counted as included,
    // not as dropped, so the two sides never overlap.
    let protected_bytes: u64 = events.iter().filter(|e| e.protected).map(|e| e.bytes).sum();
    assert!(
        window.included.iter().map(|e| e.bytes).sum::<u64>() >= protected_bytes,
        "protected bytes are inside the view, not in the dropped total"
    );

    // And the dropped byte total is exactly the unprotected events the
    // budget could not take.
    let dropped: u64 = events
        .iter()
        .filter(|e| !e.protected && !window.included.contains(e))
        .map(|e| e.bytes)
        .sum();
    assert_eq!(
        window.dropped_bytes, dropped,
        "dropped bytes are the excluded unprotected bytes and nothing else"
    );
}

#[test]
fn the_partition_holds_across_a_spread_of_budgets() {
    let events = vec![
        event(7, false),
        event(300, false),
        event(1, true),
        event(64, false),
        event(500, false),
    ];
    for max_bytes in [0u64, 1, 7, 64, 300, 1000, 10_000] {
        let window = ContextBudget { max_bytes }.select(&events);
        assert_eq!(
            window.included.len() as u64 + window.dropped_events,
            events.len() as u64,
            "budget {max_bytes}: still a partition, with {} included and {} dropped",
            window.included.len(),
            window.dropped_events
        );
        let dropped_bytes: u64 = events
            .iter()
            .filter(|e| !e.protected && !window.included.contains(e))
            .map(|e| e.bytes)
            .sum();
        assert_eq!(
            window.dropped_bytes, dropped_bytes,
            "budget {max_bytes}: dropped bytes track the excluded events"
        );
    }
}

/// The admitted ordinary events are the newest fitting suffix.
///
/// The walk stops at the first event that does not fit, so the view
/// never skips a turn to admit an older, smaller one behind it. A hole
/// here would be a hole in the conversation: the model would be given
/// an answer whose question it never saw.
#[test]
fn the_admitted_ordinary_events_are_the_newest_fitting_suffix() {
    let events = vec![
        event(2, false),
        event(100, false),
        event(5, false),
        event(40, false),
    ];
    let window = ContextBudget { max_bytes: 50 }.select(&events);
    let admitted: Vec<u64> = window
        .included
        .iter()
        .filter(|e| !e.protected)
        .map(|e| e.sequence.get())
        .collect();
    assert_eq!(
        admitted,
        vec![5, 40],
        "the two newest fit, and the walk stops at the 100-byte event behind them"
    );
    let dropped: Vec<u64> = events
        .iter()
        .filter(|e| !e.protected && !window.included.contains(e))
        .map(|e| e.sequence.get())
        .collect();
    assert_eq!(
        dropped,
        vec![2, 100],
        "the dropped events are the oldest prefix, so a summary of them is contiguous"
    );
}
