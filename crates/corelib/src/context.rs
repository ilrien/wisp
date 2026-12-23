//! Bounded model-context budgeting (EVE-36).
//!
//! See `docs/design/context-budget-v0.md`. Selection is pure: hosts
//! feed replayed fact metadata oldest-first, core returns which facts
//! fit the byte budget. Reduction here never touches the journal —
//! the journal only grows, and compaction summaries are appended
//! entries, not edits.

use crate::ids::BranchId;
use crate::versioning::Sequence;

/// Byte budget for one model-context view. Zero is degenerate but
/// total: only protected entries are admitted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ContextBudget {
    pub max_bytes: u64,
}

/// One journaled fact as context-selection metadata. Hosts map real
/// events to these: turn markers, compaction summaries and the
/// session root are `protected`; foreign custom entries are never
/// eligible for summary coverage (a loop concern, not selection's).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContextEvent {
    pub sequence: Sequence,
    pub branch: BranchId,
    pub bytes: u64,
    pub protected: bool,
}

/// The selected view: admitted facts in original oldest-first order,
// plus exact counts of what the view leaves out. `dropped_events > 0`
/// is the one signal that compaction is due.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ContextWindow {
    pub included: Vec<ContextEvent>,
    pub dropped_events: u64,
    pub dropped_bytes: u64,
}

impl ContextBudget {
    /// Admits the most-recent fitting suffix plus every protected
    /// entry. An oversized input is never force-fit and never an
    /// error: the view degrades to protected-only rather than lying
    /// about coverage.
    ///
    /// The walk is a **suffix, not a packing**: once an ordinary event
    /// does not fit, the older ones are older still and the walk stops
    /// there. A hole — an old small event admitted behind a newer big
    /// one — is a view that skipped a turn, and a view that skipped a
    /// turn is not a window: the model would be given an answer whose
    /// question it never saw, and a summary covering the gap would
    /// claim a turn it never summarized. Protected entries are still
    /// admitted wherever they are: protection is about navigability,
    /// not size.
    pub fn select(&self, events: &[ContextEvent]) -> ContextWindow {
        let mut admitted = vec![false; events.len()];
        let mut used = 0u64;
        let mut stopped = false;
        for (index, event) in events.iter().enumerate().rev() {
            if event.protected {
                admitted[index] = true;
                used = used.saturating_add(event.bytes);
                continue;
            }
            if stopped {
                continue;
            }
            if used.saturating_add(event.bytes) <= self.max_bytes {
                admitted[index] = true;
                used = used.saturating_add(event.bytes);
            } else {
                stopped = true;
            }
        }
        let mut window = ContextWindow::default();
        for (event, keep) in events.iter().cloned().zip(admitted) {
            if keep {
                window.included.push(event);
            } else {
                window.dropped_events += 1;
                window.dropped_bytes = window.dropped_bytes.saturating_add(event.bytes);
            }
        }
        window
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(seq: u64, bytes: u64, protected: bool) -> ContextEvent {
        ContextEvent {
            sequence: Sequence::new(seq).expect("valid"),
            branch: BranchId::new("b").expect("valid"),
            bytes,
            protected,
        }
    }

    fn seqs(window: &ContextWindow) -> Vec<u64> {
        window.included.iter().map(|e| e.sequence.get()).collect()
    }

    #[test]
    fn selects_most_recent_fitting_suffix() {
        let budget = ContextBudget { max_bytes: 10 };
        let events = vec![event(1, 4, false), event(2, 4, false), event(3, 4, false)];
        let window = budget.select(&events);
        assert_eq!(seqs(&window), vec![2, 3]);
        assert_eq!(window.dropped_events, 1);
        assert_eq!(window.dropped_bytes, 4);
    }

    #[test]
    fn protected_entries_always_admit_even_past_budget() {
        let budget = ContextBudget { max_bytes: 3 };
        let events = vec![
            event(1, 100, false),
            event(2, 2, true),
            event(3, 100, false),
        ];
        let window = budget.select(&events);
        assert_eq!(seqs(&window), vec![2], "view degrades, never lies");
        assert_eq!(window.dropped_events, 2);
    }

    #[test]
    fn zero_budget_admits_only_protected() {
        let budget = ContextBudget { max_bytes: 0 };
        let events = vec![event(1, 1, false), event(2, 1, true)];
        let window = budget.select(&events);
        assert_eq!(seqs(&window), vec![2]);
        assert_eq!(window.dropped_events, 1);
    }

    /// The walk stops at the first event that does not fit.
    ///
    /// The older events are older still, so a small one behind a big one
    /// is not admitted either: the view is the newest fitting suffix,
    /// and a hole in it would be a turn the model never saw.
    #[test]
    fn the_walk_stops_at_the_first_event_that_does_not_fit() {
        let budget = ContextBudget { max_bytes: 50 };
        // The newest event is too big, and the old small one behind it
        // must not be admitted either.
        let events = vec![event(1, 10, false), event(2, 100, false)];
        let window = budget.select(&events);
        assert_eq!(seqs(&window), Vec::<u64>::new(), "no hole behind the gap");
        assert_eq!(window.dropped_events, 2);
        assert_eq!(window.dropped_bytes, 110);
    }

    /// A protected entry is admitted even when the walk has stopped.
    ///
    /// Protection is about navigability, not size: the root marker and
    /// the summaries stay in the view whatever the budget says.
    #[test]
    fn a_protected_entry_is_admitted_behind_a_stopped_walk() {
        let budget = ContextBudget { max_bytes: 50 };
        let events = vec![
            event(1, 10, true),
            event(2, 100, false),
            event(3, 10, false),
        ];
        let window = budget.select(&events);
        assert_eq!(
            seqs(&window),
            vec![1, 3],
            "the newest fits, the walk stops at the oversized one, and the protected entry is admitted anyway"
        );
        assert_eq!(window.dropped_events, 1);
    }
}
