# EVE-17 validation — structured cancellation and escalation

## Spec

`docs/design/structured-cancellation-v0.md`: the cancel ladder (close
admissions → settle unstarted as `CancelledBeforeStart` → signal
started with one `eve/cancel` notification → drain to a deadline →
terminate leftovers as `UnknownAfterCancel`), exactly-one-outcome per
unit, the outcome→journal rule (`abandon_unknown` + `settle_unknown`
for started-and-killed work), cancel bounds (drain deadline plus one
kill-and-reap per leftover; cancel never takes the supervisor lock),
and explicit platform limits (direct children only — process-group
kill needs platform signal APIs outside the workspace's safe-std
boundary; cooperative cancel needs a plugin that observes
notifications).

## Implementation

- `wisp-core` (`segments.rs`): public `abandon_unknown` on
  `SegmentSet` + `LockedSegmentWriter` passthrough.
  Owner-declared outcome-unknown for calls that left
  `Admitted`/`Dispatched` with unobservable effects; journals nothing
  itself, feeds `settle_unknown`. Already-`Unknown` is idempotent;
  settled-output, terminal, and unknown ids are refused loudly with
  the existing `Corrupt("admission state out of order")`.
- `wisp-supervise` (`lib.rs`): child pipes shared as
  `Arc<Mutex<...>>` so pre-distributed `ChildControl` clones can
  `try_notify` (non-blocking single event frame, false on
  contended/closed/failed) and `terminate` (kill + blocking reap)
  without the supervisor lock. All internal uses reworked through a
  poison-tolerant `lock()` helper with per-poll locking in
  `wait_grace`; `control_for` hands out controls; `sweep_exited`
  reaps exited-but-unreaped entries without touching live children.
- `wisp-supervise` (`cancel.rs`, new): `CancelSession` (`Clone`
  shares, `Send + Sync`) with `admit` (caches control, refuses
  unknown plugins and post-cancel admissions), `claim` (atomic
  queue→flight move), `run_claimed` (calls with no session locks
  held; records unless cancel stole the entry first), `cancel`
  (the ladder; idempotent), `outcome`/`pending`, and a best-effort
  `Drop` backstop. Lock order is absolute: session state first, then
  supervisor, never the reverse.
- Root-cause fixes during testing:
  - Match-scrutinee temporaries live through the arms, so `reap`
    locked the same non-reentrant mutex twice and hung every
    exit-evidence path. Fixed by binding the observation before the
    match (same pattern in the `Fault` arm). EVE-16 suite still 9/9
    in ~0.3 s, proving behavior unchanged.
  - Cancel's steal and unknown-record were two lock holds; a worker
    returning in the gap read no outcome and fell back wrongly.
    Steal + placeholder-record is now one atomic hold; the kill
    status fills the placeholder afterwards.
  - The cooperative test assumed the best-effort signal always lands;
    under parallel load the worker can still hold the stdin lock, so
    `try_notify` legitimately skips. The `cancel-ack` fixture now
    takes a marker path and writes readiness after consuming the call
    bytes — pipe causality proves the host-side write (and its lock)
    is done, so the signal deterministically lands.
- `fixture-plugin.rs`: new `cancel-ack` mode (holds one call, settles
  it with `{-32000: cancelled}` on `eve/cancel`, exits 0; remembers
  an early cancel across pipe reordering instead of mis-parsing it).
  `ignore-eof` reused unchanged for the escalation branch.

## Transaction matrix (each proven by a real-process regression)

- Stop admissions: 2 queued units settle `CancelledBeforeStart`
  without touching the idle child; further admits refused;
  repeat cancel reports all-empty.
- Cooperative drain: signalled=[w], drained=1, nothing terminated;
  worker and session agree on `Failed{-32000: cancelled}`; child
  reaped by shutdown.
- Ignored cancel: drain expires, direct child killed (signaled ⇒
  `status: None`, honestly), `UnknownAfterCancel` recorded, worker's
  late return discarded; elapsed bounded (< 5 s for a 500 ms drain);
  owner `abandon_unknown` + `settle_unknown` journals discriminant-2
  terminal that replays after reopen with no phantom unknown.
- `abandon_unknown`: unknown ids refused loudly, already-`Unknown`
  idempotent, and settled calls can never become unknown.
- Idle cancel is empty; unknown-plugin admits refused with provenance.

Evidence: `docs/design/reviews/eve17-evidence/{gates.log,gates-traced.log,sha256.txt}`
(10 entries, all verified).
