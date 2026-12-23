# Bounded event spine v0 (EVE-07)

Normative behavior of the in-core live event spine, implemented in
`crates/corelib/src/spine.rs`. Authority:
`docs/design/wisp-architecture.md` ("Event delivery and persistence",
"Host-side bounded queues"). This is transport only: durable history is the
journal's job (EVE-08+); the spine never stores, replays or reconstructs
state. Durable-state reconstruction reads the journal, not the live bus.

## Invariants

1. **Bounded in messages AND bytes.** Every subscriber channel has fixed
   `max_messages` and `max_bytes` bounds fixed at construction (minimum
   one of each; zero is refused). Allocation is bounded by those
   constants regardless of publisher or subscriber speed; retained spine
   metadata is one high-water word (single-session scope); there is no
   unbounded fallback queue, no unbounded growth path.
2. **Overflow policy is drop-oldest with observable, ordered markers.**
   When an event does not fit a lagging subscriber, the oldest buffered
   events are dropped (oldest first) until it fits; each dropped sequence
   is recorded in a sorted, non-overlapping `SpineEvent::Lagged {
   dropped, first_dropped, last_dropped }` range. Under marker pressure
   ranges coalesce conservatively — a merged range may cover sequences
   that were actually delivered (over-coverage), but never under-covers,
   so consumers can resync by deduplicating sequences against the
   journal. A single event whose accounted cost exceeds the whole empty
   channel is never delivered nor copied; it is announced as dropped
   (`byte_cap_bounds_ring_and_oversize_events_are_marked_dropped`,
   `mixed_fitting_and_oversized_events_keep_exact_ordered_markers`).

   The asymmetry is load-bearing and is asserted as containment, not as
   an example: every sequence that was published but not delivered falls
   inside some announced range, checked across message-count pressure,
   byte pressure, and oversized events, since each drops through a
   different path (`every_dropped_sequence_is_inside_an_announced_gap`).
   Over-coverage is harmless — a consumer re-reads sequences it already
   has and deduplicates them on resync. **Under-coverage is not**: a
   dropped sequence that no marker announces is simply gone, the
   consumer resyncs from the announced ranges and concludes the history
   is complete. That failure is invisible by construction, since a
   lagging subscriber's view is self-consistent and its markers are
   well-formed — the protocol is being followed exactly and still
   losing an event. Ranges are also asserted ordered and disjoint, so a
   consumer can walk them as a resync plan.
   Rejection shares the same combined event-plus-marker record cap: if
   the ring is full of events, evict the oldest to create a marker slot;
   otherwise expand an existing marker conservatively
   (`oversized_rejection_at_full_ring_preserves_combined_cap`,
   `marker_pressure_coalesces_across_holes_and_bridging_normalizes`,
   `terminal_sequence_and_bridging_drops_normalize_without_overflow`).
   Counts represent
   dropped publications (including duplicates), not range cardinality:
   a sequence published twice and dropped twice reports `dropped: 2`
   over a range one sequence wide, and marker pressure merges ranges
   into one that over-covers rather than under-covers
   (`a_marker_counts_dropped_publications_not_distinct_sequences`, which
   also pins that ranges stay sorted, non-overlapping, and inside the
   published high-water). A consumer must therefore resync from the
   *range* and treat `dropped` as a count, never as a sequence count.
   A drop is never silent
   (`slow_consumer_allocation_stays_bounded_and_gaps_are_exact`,
   `byte_cap_bounds_ring_and_oversize_events_are_marked_dropped`).
   Before fan-out, checked arithmetic reserves
   worst-case counter headroom (all buffered events plus this publication
   dropping per subscriber, and the aggregate return count). Insufficient
   headroom returns `CounterExhausted` before any state/high-water change;
   draining restores headroom. No counts silently wrap or saturate. **What
   no fixture can show:** the `CounterExhausted` path itself. The
   headroom is a `usize` sum over ring contents that the fixed
   `max_messages`/`max_bytes` bounds keep tiny, so no publication can
   drive it near overflow and the branch is defence in depth rather than
   a reachable outcome.
3. **Control/cancellation is independent of bulk data.** Each subscriber
   has a small bounded control ring; `drain_controls` polls only controls,
   without traversing or consuming bulk
   (`control_is_observed_independently_of_bulk_and_reaches_every_subscriber`,
   `control_signals_stay_responsive_under_bulk_flood`). `drain` is a
   convenience that
   returns both bulk and control buffers. Fan-out to all live subscribers is all-or-nothing: if any ring
   is at capacity, nothing is delivered and `ControlOverflow` is
   returned loudly — never silently queued or partially delivered
   (`control_overflow_fanout_is_atomic_when_only_one_subscriber_is_full`).
4. **Per-subscriber isolation.** One lagging subscriber never blocks the
   publisher or steals capacity from other subscribers; drops are local
   to the lagging channel
   (`publisher_never_blocks_and_subscribers_are_isolated`). Subscriber
   tokens are bound to their owning
   spine and rejected by any other (`foreign_tokens_and_sessions_are_rejected`).
   A subscriber or limit that is out of bounds refuses at construction
   (`subscriber_limit_and_invalid_limits_are_refused`).
5. **Total operations, no hangs, no threads spawned.** All operations are
   synchronous and deterministic; tests use explicit operations, never
   sleeps (fixture doctrine).
6. **One session per spine.** The spine is constructed for a single
   `SessionId`; publishing an envelope of another session is refused
   (`ForeignSession`)
   (`close_lifecycle_high_water_and_single_session`,
   `foreign_tokens_and_sessions_are_rejected`). This bounds metadata and keeps gap markers
   session-unambiguous; multi-session hosts create one spine per
   session.

## API

`Spine::new(session, SpineLimits { max_subscribers: N, .. })` publishes typed
`SpineEvent::Event(EventEnvelope)` records plus spine-generated markers
(`Lagged`, `Closed`). A spine is scoped to exactly ONE session: retained
metadata is a single high-water word, cross-session events are refused
(`ForeignSession`), and gap markers are unambiguous. `subscribe(limits)`
with limits >= 1/1 returns a `Subscriber` token bound to that spine
instance (foreign tokens are rejected); `publish(&envelope)` checks
admissibility on the borrowed envelope BEFORE cloning, so an oversized
payload is never copied into a channel that will reject it;
`publish_control` fans out all-or-nothing into per-subscriber control
rings (any ring full ⇒ nothing delivered, loud refusal, no retry);
`drain` yields that subscriber's buffered events, ordered gap markers,
its own pending controls, and exactly one terminal `Closed` after close.
Gap markers are sorted, non-overlapping, and never under-cover; under
marker pressure they coalesce conservatively (a merged range may over-
cover sequences that were delivered — consumers deduplicate by sequence
on resync). Per-session high-water tracking exposes the replay range.
Closing the spine refuses further publishes and subscribers drain what
remains. `close()` is idempotent, including after terminal delivery.
`drain_controls(&subscriber)` leaves bulk and the terminal marker untouched.
Events retain publish order (duplicates and non-monotonic sequences are
accepted); markers are emitted first, ordered by their sequence ranges.
There is no promise of global sequence ordering between markers and events.

## Slow-consumer contract (tested)

- Publishing M events into a subscriber with capacity m << M leaves the
  subscriber's retained storage bounded as a function of m and its byte
  cap. Events AND markers together occupy at most m records; `Closed` is
  one separate lifecycle flag, returned once after buffered records.
  Collections grow lazily with bounded capacity rounding; they are not
  preallocated fixed-size arrays. Tests check retained capacities after
  every operation as well as logical record and byte counts.
- Byte cap: channels also enforce `max_bytes` on an accounted cost
  (payload + 64 fixed overhead per record — an admission-control model,
  not an allocator measurement); an event whose accounted cost exceeds
  the whole channel is announced by a `Lagged` marker covering that
  sequence (possibly merged conservatively), and is never copied into
  the channel (borrow-first admission in `publish`). Marker memory is
  bounded by the record cap, not charged to `max_bytes`; envelope IDs,
  struct layout and allocator overhead are also outside the byte model.
- Control independence: control rings are per-subscriber, bounded, and
  observed via `drain_controls` without consuming bulk; delivery to N
  subscribers is all-or-nothing — a full ring refuses the whole fan-out
  loudly. Cancelling is observed even while bulk data is being dropped.
- Publisher responsiveness: publish never blocks and returns an
  aggregate drop count; subscriber tokens are rejected by foreign
  spines; zero limits are refused (`InvalidLimits`).

## Non-goals at v0

No async runtime, no cross-process transport, no journal writes, no
resync/replay serving (EVE-08/14), no payload-update coalescing,
no per-subscriber filters. Slow-consumer supervision of
subprocesses remains EVE-16.
