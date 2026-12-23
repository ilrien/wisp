# Frontend resync v0 — journal-resync/replay primitive

A lagging (or fresh) consumer converges with an uninterrupted consumer
without missing or duplicating durable facts. The protocol is
capture → replay → join, driven by a `ResyncCursor` that owns the resume
point and the dedupe key. Control signals are out of scope (separate
channel, EVE-07); external effects are never replayed (journal failure
marks unknown, EVE-12).

## The cycle

1. **Seed (optional).** Load a snapshot (EVE-13). Install it only when the
   session matches **and** the reducer version matches the snapshot's
   reducer version; anything else ignores the snapshot and starts fresh.
   Seeding sets the resume point to `covered` and installs the snapshot's
   call table into the reducer.
2. **Capture H.** Read the durable high-water from the segment set. H is
   the replay target: a durable read, so facts journaled before the
   capture are all replayed, and facts journaled after it are joined
   live.
3. **Replay through H.** Fold every replayed record with sequence above
   the resume point and at or below H into the reducer (custom entries go
   to the custom projection, not the core reducer). The resume point
   advances to H. Replay is dense by journal construction; a frame that
   decodes foreign-session aborts the cycle rather than skipping facts
   (`foreign_session_aborts_the_cycle`, with a gap refusing rather than
   silently skipping in `gapped_replay_aborts_and_complete_replay_converges`).
   **The "at or below H" half had no fixture at all.** Every replay fixture
   goes through the `cycle` helper, which *pre-filters* the replayed frames
   to `<= h` before calling `catch_up` — so the cursor's own bound never saw
   a record above H, and the production caller computes
   `high = replayed.last()`, which makes it true by construction there too.
   The guard was dead in every fixture and in production: with it removed,
   a record the owner had not confirmed would be folded and the resume
   point would advance past it, leaving the live join nothing to deliver
   (`replay_above_the_captured_high_water_is_left_for_the_live_join`, which
   also pins that `None` — no captured high-water — folds the whole replay,
   so the rule reads as a bound and not as a filter).
4. **Join live.** Drain the subscriber bulk ring and fold events strictly
   above the resume point. Events at or below it are duplicates — the
   capture-to-drain window overlaps replay by construction, and gap
   markers may over-cover (EVE-07) — and are skipped. A `Lagged` marker
   means the ring dropped facts: run another cycle (capture a new H,
   replay, join). `Closed` ends joining; it is not a gap, and it does not
   cancel one: the two markers stay distinguishable in both directions, so
   a consumer can branch on them instead of guessing
   (`a_closed_ring_is_not_a_gap_and_does_not_cancel_one` — a close alone
   reports `closed` and never `gap`, a close that follows a lag leaves the
   gap standing, and nothing after a gap marker applies either way).

## Dedupe key

`(session, sequence)`. The cursor is bound to one session and refuses
foreign-session events; within the session, sequence order decides:
above the resume point applies exactly once, at or below is a duplicate.
A reducer therefore observes every durable sequence exactly once per
cycle series, regardless of how replay and live overlap
(`lagging_reducer_matches_uninterrupted_consumer` drives a burst that
overflows the ring and requires the lagging consumer's state to equal an
uninterrupted one).

## Repeated gaps

Every `Lagged` marker triggers a fresh cycle; cycles compose because the
resume point only advances (`repeated_gaps_converge`,
`lagged_batch_does_not_consume_post_gap_events`). There is no gap counter
and no backoff in
v0: a consumer that lags faster than it resyncs re-cycles until its ring
stops overflowing (the owner sizes rings, EVE-07).

## Snapshot seeding vs fallback

A compatible snapshot seeds state **and** narrows replay to the tail
above `covered` (`snapshot_seeds_tail_only_replay`). An incompatible or
missing snapshot is not an error:
the cycle runs from scratch and reaches the same state by replay alone
(`incompatible_snapshot_falls_back_to_full_replay`).
Snapshot state plus tail replay equals full replay for every consumer
implementing the snapshotted reducer version — the parity invariant the
regressions assert.

## Custom-entry projections

A newly installed custom projection runs the same cycle with a
kind-filtered reducer: capture H, collect raw custom entries through H,
join live customs after H with the same dedupe key
(`new_custom_projection_rebuilds_from_raw_entries`). The journal retains
every custom byte (EVE-13), so a late projection rebuilds exactly what
an uninterrupted collector saw. Core reducers never see custom payloads
and custom projections never see core outcomes; both share the cursor.

## What is never replayed

Live notifications, control signals, external effects, and
nondeterministic plugin outputs. The cycle covers durable journal facts
only; anything else is reconstructed by the owner, not the cursor.
