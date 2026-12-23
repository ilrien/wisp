# EVE-13 validation — optional capped core snapshots

## Spec

`docs/design/core-snapshots-v0.md`: layout (`core.snapshots/snap-{covered:06}.snap`
plus `.tmp` scratch), hand-rolled LE encoding (magic `EVESNAP01`, format 1,
reducer 1, session/branch/covered/payload/FNV-1a-64), exact resume-state
contents (covered sequence, sorted admitted-call outcomes, durability
policy), ordered load validation with every defect → `None` → journal
replay, all-or-nothing quota-charged publication, old/new/temp charging,
version-bump rules.

## Implementation

- `crates/corelib/src/snapshots.rs` (new): `SnapshotConfig`,
  `SnapshotStore::open/publish/load`, `reduce_resume_state` pure reducer
  over replayed raw frames, `PublishOutcome::{Published, SkippedOversize}`,
  FNV-1a-64 integrity, bounded loader reads (`take(limit)`, no
  `read_to_string`/collect-all).
- `crates/corelib/src/segments.rs`: `terminal_outcome` helper so the
  terminal-frame layout stays owned by the admission module; snapshots
  never parse it ad hoc.
- `crates/corelib/src/lib.rs`: `pub mod snapshots`.
- No new dependencies (still only `fs2`); no `classify` change (snapshot
  files already land in the snapshots bucket by name, scratch included).

## Fallback matrix (each proven by a regression asserting full replay)

- Oversize: payload past cap → `SkippedOversize` before any I/O, zero
  files; oversize file on load → `None`.
- Incompatible: branch mismatch → `None`; on-disk reducer-version flip →
  `None`, never migrated.
- Corrupted: payload-byte flip → checksum `None`; mid-header truncation →
  `None`; undecodable reducer input → `None` (no coverage past a gap).
- Failed publication: squatted scratch → `Io` error, reservation
  released, scratch discarded, prior snapshot still loads, journal
  untouched. Saturated budget → `QuotaExceeded` before I/O, old snapshot
  intact.
- Custom entries: retained byte-exact across publish/load; invisible to
  the reducer; sequences still advance coverage.
- Charging: new-file cost added to ledger total; supersede deletes olds
  (exactly one `.snap`); crash `.tmp` scratch counted on rescan.

## Interplay note

Reopening a journal with an aborted intent-only call re-emits the EVE-12
unknown terminal, so reopened journals hold 8 records (7 lifecycle + 1
re-emit). Snapshot assertions account for this; outcomes are unchanged.

122 workspace tests pass (114 pre-existing + 8 new snapshots), 0 fail.
Evidence: `docs/design/reviews/eve13-evidence/{gates.log,gates-traced.log,sha256.txt}`.
