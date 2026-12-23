//! Frontend resync cursor (EVE-14): capture-H → replay-through-H →
//! join-live-after-H with `(session, sequence)` dedupe.
//!
//! The cursor owns the resume point and nothing else. Owners drive cycles
//! explicitly: seed from a snapshot (or start fresh), [`ResyncCursor::catch_up`]
//! over replayed records through the captured durable high-water, then
//! [`ResyncCursor::join_live`] over one drained bulk batch. A batch that
//! contains a [`SpineEvent::Lagged`] marker reports `gap: true` and the
//! owner runs another cycle; cycles compose because the resume point only
//! advances. Every durable sequence reaches the reducer exactly once no
//! matter how replay and live overlap.

use crate::snapshots::{CoreResumeState, SNAPSHOT_REDUCER_VERSION};
use crate::spine::SpineEvent;
use crate::{EventEnvelope, Sequence, SessionId};

/// A reducer that can resync: a stable version for snapshot compatibility
/// plus a single fold step. Custom projections implement this too,
/// filtering to their kinds inside `reduce`.
pub trait ResyncReducer {
    /// Must equal [`SNAPSHOT_REDUCER_VERSION`] for snapshot seeding;
    /// replay-only resync ignores it.
    fn reducer_version() -> u32;
    /// Folds one durable event above the resume point. Called exactly once
    /// per durable sequence across a cycle series.
    fn reduce(&mut self, event: &EventEnvelope);
}

/// Cursor refusal: fail-closed on session confusion, never skip.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ResyncError {
    /// A replayed or live event belongs to another session.
    ForeignSession,
    /// A replayed sequence jumps ahead of the resume point: the
    /// missing range was never reduced and must be replayed, not
    /// jumped over. Carries the resume point and the first sequence
    /// past the missing range.
    Gap {
        consumed: Option<Sequence>,
        found: Sequence,
    },
}

impl core::fmt::Display for ResyncError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ForeignSession => f.write_str("resync event belongs to another session"),
            Self::Gap { .. } => f.write_str("resync gap in replayed history"),
        }
    }
}
impl std::error::Error for ResyncError {}

/// What one live batch did. `gap` demands another cycle; `closed` ends
/// joining and is not a gap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JoinReport {
    pub applied: usize,
    pub duplicates: usize,
    pub gap: bool,
    pub closed: bool,
}

/// Resume point plus session binding for one resyncing consumer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResyncCursor {
    session: SessionId,
    consumed: Option<Sequence>,
}

impl ResyncCursor {
    /// Starts fresh: nothing consumed, full replay ahead.
    pub fn new(session: SessionId) -> Self {
        Self {
            session,
            consumed: None,
        }
    }

    /// Highest contiguous durable sequence folded so far, if any.
    pub fn consumed(&self) -> Option<Sequence> {
        self.consumed
    }

    /// Installs snapshot coverage: only when the session matches and the
    /// reducer version matches the snapshot's reducer version. Returns
    /// `false` with the cursor unchanged otherwise — an incompatible or
    /// foreign snapshot is ignored, and the owner replays from scratch.
    /// The owner installs the snapshot's call table into its reducer; the
    /// cursor takes the resume point.
    pub fn seed(
        &mut self,
        state: &CoreResumeState,
        session: &SessionId,
        reducer_version: u32,
    ) -> bool {
        if session != &self.session || reducer_version != SNAPSHOT_REDUCER_VERSION {
            return false;
        }
        self.consumed = Some(state.covered);
        true
    }

    /// Folds replayed records through the captured durable high-water:
    /// every record above the resume point and at or below `durable_high`
    /// reaches the reducer exactly once and advances the point. A
    /// foreign-session frame aborts the cycle (never skipped), and a
    /// sequence that jumps ahead of the resume point aborts with
    /// [`ResyncError::Gap`] instead of permanently skipping the
    /// missing range: records applied before the gap stay applied,
    /// and the owner replays the hole. Returns the number of applied
    /// records.
    pub fn catch_up<R: ResyncReducer>(
        &mut self,
        reducer: &mut R,
        replayed: impl IntoIterator<Item = EventEnvelope>,
        durable_high: Option<Sequence>,
    ) -> Result<usize, ResyncError> {
        let mut applied = 0;
        for event in replayed {
            if event.session != self.session {
                return Err(ResyncError::ForeignSession);
            }
            let above = self.consumed.is_none_or(|at| event.sequence > at);
            let within = durable_high.is_none_or(|high| event.sequence <= high);
            if above && within {
                if !self.contiguous_with(event.sequence) {
                    return Err(ResyncError::Gap {
                        consumed: self.consumed,
                        found: event.sequence,
                    });
                }
                reducer.reduce(&event);
                self.consumed = Some(event.sequence);
                applied += 1;
            }
        }
        Ok(applied)
    }

    /// Whether `found` is exactly the next sequence after the resume
    /// point: the first sequence on a fresh cursor, otherwise the
    /// successor of `consumed`.
    fn contiguous_with(&self, found: Sequence) -> bool {
        match self.consumed {
            None => found == Sequence::FIRST,
            Some(at) => at.next().is_ok_and(|expected| expected == found),
        }
    }

    /// Folds one drained live batch: events strictly above the resume
    /// point apply (advancing it); events at or below are duplicates from
    /// the capture-to-drain overlap or marker over-coverage and are
    /// skipped. A foreign-session event aborts the batch. `Lagged`
    /// markers set `gap` (resync again); `Closed` sets `closed`.
    pub fn join_live<R: ResyncReducer>(
        &mut self,
        reducer: &mut R,
        batch: &[SpineEvent],
    ) -> Result<JoinReport, ResyncError> {
        let mut report = JoinReport {
            applied: 0,
            duplicates: 0,
            gap: false,
            closed: false,
        };
        for item in batch {
            match item {
                SpineEvent::Event(event) => {
                    if event.session != self.session {
                        return Err(ResyncError::ForeignSession);
                    }
                    if report.gap {
                        // Events after a gap marker are not safe to apply:
                        // the missing range must be replayed first.
                        report.duplicates += 1;
                    } else if self.consumed.is_none_or(|at| event.sequence > at) {
                        reducer.reduce(event);
                        self.consumed = Some(event.sequence);
                        report.applied += 1;
                    } else {
                        report.duplicates += 1;
                    }
                }
                SpineEvent::Lagged { .. } => {
                    report.gap = true;
                }
                SpineEvent::Closed => {
                    report.closed = true;
                }
            }
        }
        Ok(report)
    }
}
