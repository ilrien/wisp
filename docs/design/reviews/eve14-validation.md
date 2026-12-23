# EVE-14 validation — frontend resync semantics

## Spec

`docs/design/frontend-resync-v0.md`: capture-H → replay-through-H →
join-live-after-H cycle, `(session, sequence)` dedupe key, every
`Lagged` marker triggers a fresh cycle, compatible snapshots seed state
and narrow replay to the tail (incompatible = full replay, never an
error), kind-filtered custom projections share the cursor, and the
never-replayed list (live notifications, controls, external effects).

## Implementation

- `crates/corelib/src/resync.rs` (new): `ResyncReducer` trait
  (version + fold), `ResyncCursor` (session-bound resume point),
  `catch_up` (replay through captured H, foreign-session aborts),
  `join_live` (strictly-above applies, at-or-below skips as duplicates,
  `Lagged` → `gap`, `Closed` → `closed`), `JoinReport`, `ResyncError`.
- `crates/corelib/src/lib.rs`: `pub mod resync`.
- No journal/spine/snapshot changes: the cursor composes existing
  `replay`, `drain`, `high_water`, and snapshot `load` primitives.

## Parity matrix (each asserts exact-once sequences + state equality)

- Lagging vs uninterrupted over a 30-fact burst: ≥1 gap, >0 duplicates
  (overlap dedupe exercised), applied == 1..=30 exactly, call tables
  equal, cursor == durable high-water.
- Repeated gaps: two overflow episodes, each ≥1 gap, applied == 1..=24,
  tables equal.
- Snapshot fallback: corrupted reducer version → load `None`; foreign
  session / stale reducer version seeds refused with resume point
  unmoved; full replay reaches parity (12/12).
- Snapshot seeding: compatible snapshot installs (resume = covered 8),
  tail-only replay applies exactly 8/16, terminal tables equal.
- New custom projection: late collector rebuilds 10/10 customs from raw
  entries with full 20/20 coverage.
- Foreign session aborts both `catch_up` and `join_live` with nothing
  moved and nothing folded.

128 workspace tests pass (122 pre-existing + 6 new resync), 0 fail.
Evidence: `docs/design/reviews/eve14-evidence/{gates.log,gates-traced.log,sha256.txt}`.
