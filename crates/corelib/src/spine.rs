//! Bounded live event spine (EVE-07).
//!
//! Semantics are normative in `docs/design/event-spine-v0.md`. Transport
//! only: no journal, no replay, no threads, no async runtime. A spine is
//! scoped to exactly one session, so retained metadata is bounded by
//! construction (one high-water word) and gap markers are unambiguous.
//! Every subscriber owns a fixed ring bounded in both messages and bytes;
//! overflow drops oldest and inserts explicit [`SpineEvent::Lagged`] gap
//! markers. Control signals use per-subscriber rings fanned out
//! all-or-nothing, independent of bulk data. Subscriber tokens are bound
//! to their owning spine.

use crate::envelope::EventEnvelope;
use std::collections::VecDeque;

/// Per-subscriber bulk bounds, fixed at subscribe time. Both must be >= 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SubscriberLimits {
    /// Maximum simultaneously buffered records (events + pending gap
    /// markers); admission keeps the ring within this bound.
    pub max_messages: usize,
    /// Maximum buffered accounted bytes (see `event_bytes` accounting).
    pub max_bytes: usize,
}

/// Control-ring bounds, independent of bulk data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ControlLimits {
    /// Maximum buffered control signals per subscriber; overflow is
    /// refused all-or-nothing, never silently queued.
    pub max_pending: usize,
}

/// Whole-spine limits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpineLimits {
    /// Maximum simultaneous subscribers; further subscriptions are refused.
    pub max_subscribers: usize,
    /// Suggested bulk bounds; `subscribe` takes explicit limits.
    pub default_subscriber: SubscriberLimits,
    /// Control ring bounds shared by all subscribers.
    pub control: ControlLimits,
}

impl Default for SpineLimits {
    fn default() -> Self {
        Self {
            max_subscribers: 16,
            default_subscriber: SubscriberLimits {
                max_messages: 256,
                max_bytes: 256 * 1024,
            },
            control: ControlLimits { max_pending: 16 },
        }
    }
}

/// What a subscriber observes: payloads, ordered gap markers, lifecycle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SpineEvent {
    /// A published envelope, delivered in publish order.
    Event(EventEnvelope),
    /// An ordered, non-overlapping gap marker: `count` events with
    /// sequences in `first_dropped..=last_dropped` were dropped by this
    /// subscriber. Under marker pressure, ranges coalesce conservatively
    /// (a range may then cover sequences that were actually delivered;
    /// consumers deduplicate by sequence on resync). Ranges never
    /// under-cover: every dropped sequence is inside some marker.
    Lagged {
        /// How many events were dropped in this run.
        dropped: usize,
        /// First dropped sequence, for journal-resync computation.
        first_dropped: u64,
        /// Last dropped sequence (inclusive).
        last_dropped: u64,
    },
    /// The spine closed; no further events will arrive on this subscriber.
    /// Emitted exactly once, after buffered events.
    Closed,
}

/// Errors from spine operations; all typed, none panic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpineError {
    /// Subscriber count is at `max_subscribers`.
    SubscriberLimit,
    /// The spine is closed; no further publish or subscribe.
    Closed,
    /// At least one control ring is full; nothing was delivered.
    ControlOverflow,
    /// A subscriber token belongs to a different spine instance.
    ForeignSubscriber,
    /// The envelope's session differs from the spine's session.
    ForeignSession,
    /// Subscriber limits must be at least 1 message and 1 byte.
    InvalidLimits,
    /// Insufficient exact-counter headroom; no publication state changed.
    CounterExhausted,
}

impl core::fmt::Display for SpineError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let text = match self {
            SpineError::SubscriberLimit => "subscriber limit reached",
            SpineError::Closed => "spine is closed",
            SpineError::ControlOverflow => "control ring full; nothing delivered",
            SpineError::ForeignSubscriber => "subscriber token is from another spine",
            SpineError::ForeignSession => "event belongs to another session",
            SpineError::InvalidLimits => "limits must be at least 1 message and 1 byte",
            SpineError::CounterExhausted => "drop counter headroom exhausted; nothing published",
        };
        f.write_str(text)
    }
}
impl std::error::Error for SpineError {}

/// One control signal; tiny and separate from bulk data.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// Cancel in-flight work for the spine's session.
    Cancel,
    /// Request a durable flush barrier for the spine's session.
    Flush,
}

/// Accounted byte cost of one envelope: payload plus a fixed per-record
/// overhead so tiny payloads cannot evade the byte bound via unbounded
/// message counts. This is an admission-control model, not a measurement
/// of allocator usage (identifiers and vector capacity are excluded by
/// design and documented as such in the spec).
fn event_bytes(env: &EventEnvelope) -> usize {
    env.payload.len().saturating_add(64)
}

/// One ordered gap range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct GapRun {
    first: u64,
    last: u64,
    count: usize,
}

/// Fixed-capacity bulk ring for one subscriber, bounded in messages
/// (events + pending gap markers) and accounted bytes.
#[derive(Debug)]
struct BulkRing {
    max_messages: usize,
    max_bytes: usize,
    events: VecDeque<EventEnvelope>,
    bytes: usize,
    /// Gap runs sorted by `first`; overlapping/adjacent runs are merged.
    /// Never longer than `max_messages`; under pressure, coalesces
    /// conservatively (over-coverage, never under-coverage).
    runs: Vec<GapRun>,
}

impl BulkRing {
    fn new(limits: SubscriberLimits) -> Self {
        Self {
            events: VecDeque::new(),
            bytes: 0,
            runs: Vec::new(),
            max_messages: limits.max_messages,
            max_bytes: limits.max_bytes,
        }
    }

    fn slots(&self) -> usize {
        self.events.len() + self.runs.len()
    }

    /// Records one dropped sequence, merging with an adjacent/overlapping
    /// run or inserting in sorted position. At marker capacity, the new
    /// range merges into the nearest run (conservative over-coverage) so
    /// the buffer stays bounded. Arithmetic is saturating: a terminal
    /// `u64::MAX` sequence is a valid input and never panics.
    fn record_drop(&mut self, sequence: u64) {
        if let Some(candidate) = self
            .runs
            .iter_mut()
            .find(|r| sequence.saturating_add(1) >= r.first && sequence <= r.last.saturating_add(1))
        {
            candidate.first = candidate.first.min(sequence);
            candidate.last = candidate.last.max(sequence);
            candidate.count += 1;
            self.normalize();
            return;
        }
        if self.runs.len() >= self.max_messages {
            // Marker pressure: merge into the nearest run by distance.
            self.coalesce_into_nearest(sequence);
            return;
        }
        let pos = self.runs.partition_point(|r| r.first < sequence);
        self.runs.insert(
            pos,
            GapRun {
                first: sequence,
                last: sequence,
                count: 1,
            },
        );
    }

    /// Conservative pressure coalescing: expands the nearest run to
    /// cover `sequence` (over-coverage is documented and legal), then
    /// normalizes so runs stay sorted and non-overlapping.
    fn coalesce_into_nearest(&mut self, sequence: u64) {
        if let Some(nearest) = self
            .runs
            .iter_mut()
            .min_by_key(|r| sequence.abs_diff(r.first).min(sequence.abs_diff(r.last)))
        {
            nearest.first = nearest.first.min(sequence);
            nearest.last = nearest.last.max(sequence);
            nearest.count += 1;
        }
        self.normalize();
    }

    /// Restores the sorted, non-overlapping, adjacent-merged normal form.
    /// Bounded: at most `max_messages` runs.
    fn normalize(&mut self) {
        self.runs.sort_by_key(|r| (r.first, r.last));
        let mut index = 1;
        while index < self.runs.len() {
            if self.runs[index].first <= self.runs[index - 1].last.saturating_add(1) {
                let run = self.runs.remove(index);
                let last = &mut self.runs[index - 1];
                last.last = last.last.max(run.last);
                last.count += run.count;
            } else {
                index += 1;
            }
        }
    }

    /// Admits one event by accounted cost, drop-oldest with exact gap
    /// markers. The caller guarantees `event_bytes(&env) <= max_bytes`
    /// (the borrowed check happens in `publish` before any clone).
    fn push(&mut self, env: EventEnvelope) {
        let need = event_bytes(&env);
        let seq = env.sequence.get();
        while self.slots() >= self.max_messages || need > self.max_bytes - self.bytes {
            if !self.events.is_empty() {
                let Some(oldest) = self.events.pop_front() else {
                    break;
                };
                self.bytes -= event_bytes(&oldest);
                self.record_drop(oldest.sequence.get());
                continue;
            }
            // Only markers occupy slots: coalesce the two oldest runs to
            // free one; if fewer than two exist, the incoming event itself
            // cannot fit and is announced dropped instead.
            if self.runs.len() >= 2 {
                let first = self.runs.remove(0);
                let second = &mut self.runs[0];
                second.first = second.first.min(first.first);
                second.last = second.last.max(first.last);
                second.count += first.count;
                continue;
            }
            self.record_drop(seq);
            return;
        }
        self.bytes += need;
        self.events.push_back(env);
    }

    /// Records the rejection of an undeliverable (over-channel) event
    /// without copying its payload. The combined event+marker record cap
    /// is enforced here too: under slot pressure the marker coalesces
    /// conservatively (documented over-coverage) instead of growing the
    /// ring past `max_messages` records.
    fn reject(&mut self, sequence: u64) {
        let merges_adjacent = self
            .runs
            .iter()
            .any(|r| sequence.saturating_add(1) >= r.first && sequence <= r.last.saturating_add(1));
        if merges_adjacent || self.slots() < self.max_messages {
            self.record_drop(sequence);
            return;
        }
        // Ring is at the combined record cap. If only events occupy it,
        // evict the oldest so a marker slot exists; its drop merges with
        // the coalesced range below.
        if self.runs.is_empty() {
            if let Some(oldest) = self.events.pop_front() {
                self.bytes -= event_bytes(&oldest);
                let evicted = oldest.sequence.get();
                self.record_drop(evicted);
            }
        }
        self.coalesce_into_nearest(sequence);
    }

    /// Drains in order: sorted gap markers first, then buffered events.
    fn drain(&mut self, out: &mut Vec<SpineEvent>) {
        for run in self.runs.drain(..) {
            out.push(SpineEvent::Lagged {
                dropped: run.count,
                first_dropped: run.first,
                last_dropped: run.last,
            });
        }
        for env in self.events.drain(..) {
            out.push(SpineEvent::Event(env));
        }
        self.bytes = 0;
    }
}

/// Everything the spine stores for one subscriber.
#[derive(Debug)]
struct Channel {
    bulk: BulkRing,
    control: VecDeque<Control>,
    closed: bool,
}

/// Process-unique spine identity binding subscriber tokens to their owner.
fn next_spine_id() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Capability token for draining one subscriber channel; bound to its
/// spine instance, rejected by any other.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Subscriber {
    spine: u64,
    index: usize,
}

/// The live fan-out spine for ONE session. No threads; publish fans out
/// synchronously and never blocks.
#[derive(Debug)]
pub struct Spine {
    session: crate::ids::SessionId,
    /// Process-unique instance tag binding tokens to this spine.
    tag: u64,
    limits: SpineLimits,
    channels: Vec<Option<Channel>>,
    closed: bool,
    /// Highest sequence published for this session (single slot: bounded).
    high_water: Option<u64>,
}

impl Spine {
    /// Creates a single-session spine with fixed limits.
    pub fn new(session: crate::ids::SessionId, limits: SpineLimits) -> Self {
        Self {
            session,
            tag: next_spine_id(),
            limits,
            channels: (0..limits.max_subscribers).map(|_| None).collect(),
            closed: false,
            high_water: None,
        }
    }

    /// Registers a subscriber; returns its drain token. Limits must be
    /// at least one message and one byte; zero-capacity channels are
    /// refused rather than silently redefined.
    pub fn subscribe(&mut self, limits: SubscriberLimits) -> Result<Subscriber, SpineError> {
        if self.closed {
            return Err(SpineError::Closed);
        }
        if limits.max_messages == 0 || limits.max_bytes == 0 {
            return Err(SpineError::InvalidLimits);
        }
        let Some(slot) = self.channels.iter().position(|c| c.is_none()) else {
            return Err(SpineError::SubscriberLimit);
        };
        self.channels[slot] = Some(Channel {
            bulk: BulkRing::new(limits),
            control: VecDeque::with_capacity(self.limits.control.max_pending),
            closed: false,
        });
        Ok(Subscriber {
            spine: self.tag,
            index: slot,
        })
    }

    /// Fans out one envelope to every live subscriber, drop-oldest per
    /// lagging ring. Never blocks and never clones a payload into a
    /// channel that will reject it: admissibility is checked on the
    /// borrowed envelope first. Returns the aggregate number of events
    /// dropped across subscribers; per-subscriber attribution is
    /// observable via that subscriber's own gap markers. Counter preflight
    /// conservatively reserves headroom for all buffered events plus this
    /// publication to drop. Exhaustion refuses before any state mutation;
    /// draining pending data restores headroom.
    pub fn publish(&mut self, env: &EventEnvelope) -> Result<usize, SpineError> {
        if self.closed {
            return Err(SpineError::Closed);
        }
        if env.session != self.session {
            return Err(SpineError::ForeignSession);
        }
        // Reserve worst-case drop counts before touching any channel or
        // high-water. This also protects every intermediate merge/sum.
        let mut aggregate_headroom = 0usize;
        for channel in self.channels.iter().flatten() {
            let potential = channel
                .bulk
                .events
                .len()
                .checked_add(1)
                .ok_or(SpineError::CounterExhausted)?;
            channel.bulk.runs.iter().try_fold(potential, |total, run| {
                total
                    .checked_add(run.count)
                    .ok_or(SpineError::CounterExhausted)
            })?;
            aggregate_headroom = aggregate_headroom
                .checked_add(potential)
                .ok_or(SpineError::CounterExhausted)?;
        }
        self.high_water = Some(
            self.high_water
                .map_or(env.sequence.get(), |h| h.max(env.sequence.get())),
        );
        let mut dropped = 0;
        for channel in self.channels.iter_mut().flatten() {
            let before = channel.bulk.runs.iter().map(|r| r.count).sum::<usize>();
            if event_bytes(env) > channel.bulk.max_bytes {
                channel.bulk.reject(env.sequence.get());
            } else {
                channel.bulk.push(env.clone());
            }
            dropped += channel.bulk.runs.iter().map(|r| r.count).sum::<usize>() - before;
        }
        Ok(dropped)
    }

    /// Delivers a control signal to every live subscriber's control ring,
    /// all-or-nothing: if any ring is at capacity, nothing is delivered
    /// and [`SpineError::ControlOverflow`] is returned; the spine never
    /// retries. Observation happens on that subscriber's `drain`, which
    /// does not depend on bulk consumption.
    pub fn publish_control(&mut self, control: Control) -> Result<(), SpineError> {
        if self.closed {
            return Err(SpineError::Closed);
        }
        let capacity = self.limits.control.max_pending;
        if self
            .channels
            .iter()
            .flatten()
            .any(|c| c.control.len() >= capacity)
        {
            return Err(SpineError::ControlOverflow);
        }
        for channel in self.channels.iter_mut().flatten() {
            channel.control.push_back(control);
        }
        Ok(())
    }

    /// Drains one subscriber's bulk events (with inline gap markers and a
    /// terminal `Closed` once), and that subscriber's own pending control
    /// signals. Control observation is independent of bulk consumption.
    /// Errors on a foreign token.
    pub fn drain(
        &mut self,
        subscriber: &Subscriber,
    ) -> Result<(Vec<SpineEvent>, Vec<Control>), SpineError> {
        if subscriber.spine != self.tag {
            return Err(SpineError::ForeignSubscriber);
        }
        let Some(Some(channel)) = self.channels.get_mut(subscriber.index) else {
            return Err(SpineError::SubscriberLimit);
        };
        let mut bulk = Vec::new();
        channel.bulk.drain(&mut bulk);
        if channel.closed {
            bulk.push(SpineEvent::Closed);
            channel.closed = false; // terminal marker is emitted exactly once
        }
        let mut controls = Vec::new();
        while let Some(signal) = channel.control.pop_front() {
            controls.push(signal);
        }
        Ok((bulk, controls))
    }

    /// Poll only this subscriber's control ring, without traversing,
    /// allocating for, or consuming its bulk backlog.
    pub fn drain_controls(&mut self, subscriber: &Subscriber) -> Result<Vec<Control>, SpineError> {
        if subscriber.spine != self.tag {
            return Err(SpineError::ForeignSubscriber);
        }
        let Some(Some(channel)) = self.channels.get_mut(subscriber.index) else {
            return Err(SpineError::SubscriberLimit);
        };
        Ok(channel.control.drain(..).collect())
    }

    /// True once the spine has closed; buffered events remain drainable.
    pub fn is_closed(&self) -> bool {
        self.closed
    }

    /// Closes the spine: no further publish/subscribe/control; buffered
    /// bulk events remain drainable, then each live subscriber observes
    /// one terminal `Closed` marker on its next drain. Idempotent:
    /// repeated calls never re-arm already-delivered terminal markers.
    pub fn close(&mut self) {
        if self.closed {
            return; // idempotent: do not re-arm terminal markers
        }
        self.closed = true;
        for channel in self.channels.iter_mut().flatten() {
            channel.closed = true;
        }
    }

    /// Highest sequence published for this session, if any (single
    /// session per spine; bounded metadata by construction).
    pub fn high_water(&self) -> Option<u64> {
        self.high_water
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{BranchId, EventKind, SchemaVersion, Sequence, SessionId};

    #[test]
    fn counter_exhaustion_refuses_before_fanout_and_recovers_after_drain() {
        let mut spine = Spine::new(SessionId::new("s").unwrap(), SpineLimits::default());
        let limits = SubscriberLimits {
            max_messages: 2,
            max_bytes: 1,
        };
        let first = spine.subscribe(limits).unwrap();
        let exhausted = spine.subscribe(limits).unwrap();
        spine.channels[exhausted.index].as_mut().unwrap().bulk.runs = vec![GapRun {
            first: 1,
            last: 1,
            count: usize::MAX - 1,
        }];
        let event = EventEnvelope {
            session: SessionId::new("s").unwrap(),
            branch: BranchId::new("b").unwrap(),
            sequence: Sequence::new(1).unwrap(),
            parent: None,
            kind: EventKind::Message,
            call: None,
            plugin: None,
            schema: SchemaVersion::V0,
            payload: vec![],
        };
        assert_eq!(spine.publish(&event), Ok(2));
        assert_eq!(
            spine.channels[exhausted.index].as_ref().unwrap().bulk.runs[0].count,
            usize::MAX
        );
        let mut later = event.clone();
        later.sequence = Sequence::new(2).unwrap();
        assert_eq!(spine.publish(&later), Err(SpineError::CounterExhausted));
        assert_eq!(spine.high_water(), Some(1));
        assert_eq!(
            spine.drain(&first).unwrap().0,
            vec![SpineEvent::Lagged {
                dropped: 1,
                first_dropped: 1,
                last_dropped: 1,
            }]
        );
        assert_eq!(
            spine.drain(&exhausted).unwrap().0,
            vec![SpineEvent::Lagged {
                dropped: usize::MAX,
                first_dropped: 1,
                last_dropped: 1,
            }]
        );
        assert_eq!(spine.publish(&later), Ok(2));
    }

    #[test]
    fn bounded_storage_and_gap_coverage_after_every_operation() {
        // A deterministic slow-consumer model: reorder and duplicate
        // sequences, vary byte/message pressure, and drain only in batches.
        // Check actual retained collection capacities, not just drain length.
        for max_messages in 1..=8 {
            for max_bytes in [1, 64, 128, 512] {
                let mut ring = BulkRing::new(SubscriberLimits {
                    max_messages,
                    max_bytes,
                });
                let mut seed = 42u64;
                let mut published = Vec::new();
                for step in 0..4096 {
                    seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                    let sequence = if step % 31 == 0 {
                        u64::MAX
                    } else {
                        1 + seed % 128
                    };
                    let payload_len = (seed >> 32) as usize % 600;
                    let event = EventEnvelope {
                        session: SessionId::new("s").unwrap(),
                        branch: BranchId::new("b").unwrap(),
                        sequence: Sequence::new(sequence).unwrap(),
                        parent: None,
                        kind: EventKind::Message,
                        call: None,
                        plugin: None,
                        schema: SchemaVersion::V0,
                        payload: vec![0; payload_len],
                    };
                    published.push(sequence);
                    if event_bytes(&event) > max_bytes {
                        ring.reject(sequence);
                    } else {
                        ring.push(event);
                    }
                    assert!(ring.slots() <= max_messages);
                    assert!(ring.bytes <= max_bytes);
                    assert_eq!(ring.bytes, ring.events.iter().map(event_bytes).sum());
                    assert!(ring.events.capacity() <= max_messages.next_power_of_two().max(4));
                    assert!(ring.runs.capacity() <= max_messages.next_power_of_two().max(4));
                    assert!(
                        ring.events
                            .iter()
                            .map(|e| e.payload.capacity())
                            .sum::<usize>()
                            <= max_bytes
                    );
                    for pair in ring.runs.windows(2) {
                        assert!(pair[0].last < pair[1].first);
                    }
                    assert!(ring.runs.iter().all(|r| r.first <= r.last));
                    assert_eq!(
                        ring.runs.iter().map(|r| r.count).sum::<usize>() + ring.events.len(),
                        published.len()
                    );
                    for seq in &published {
                        assert!(
                            ring.events.iter().any(|e| e.sequence.get() == *seq)
                                || ring.runs.iter().any(|r| r.first <= *seq && *seq <= r.last)
                        );
                    }
                    if step % 127 == 126 {
                        let mut out = Vec::new();
                        ring.drain(&mut out);
                        assert!(out.len() <= max_messages);
                        published.clear();
                    }
                }
            }
        }
    }
}
