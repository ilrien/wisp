# EVE-11 validation

## Objective mapping

- All-files accounting: `QuotaLedger::scan` walks the session root and
  classifies segments, recovery sidecars, locks, snapshots, temps, and caches
  (`crates/corelib/src/quota.rs`); crash leftovers (`*.tmp`, orphan
  sidecars) are counted, foreign files/symlinks refuse the open.
- Overhead, metadata, reservations: deterministic `accounted_len`
  (4 KiB allocation rounding + 256 B metadata, no `stat` dependence);
  outstanding reservations count toward the budget until settled/released.
- Rejection before exceeding: `SegmentSet::append` reserves frame plus fresh
  segment header before any I/O and fails with `QuotaExceeded`
  (`storage_quota_exceeded`) leaving no files, segments, or reservations;
  creation reserves the fresh header (the lock is already scanned).
  Past exhaustion replay/inspection keep working.
- Restart with leftovers and deterministic refusal are regressed:
  `restart_accounting_includes_crash_leftovers`,
  `rejects_allocations_before_budget_exceeded`,
  `rollover_needing_a_new_file_is_refused_without_side_effects`,
  plus ledger determinism and foreign-file refusal (6 tests in
  `crates/corelib/tests/quota.rs`).

## Gates

`bash scripts/verify.sh`: PASS fmt, check, clippy, test, msrv.
102 workspace tests pass (96 pre-existing + 6 new quota), 0 fail.
Evidence: `docs/design/reviews/eve11-evidence/{gates.log,gates-traced.log,sha256.txt}`.

## Post-review P1 (fixed inline, gates rerun)

Round-1 verdict was OK with a substantive P1: no-roll reservations covered
only the bare frame, so a 4 KiB boundary crossing could settle over budget.
Fixed per the prescribed remedy — no-roll reservations now round up to the
allocation unit (`need.checked_next_multiple_of(ALLOCATION_UNIT)`), which
provably bounds the worst accounted delta — plus a discriminating regression
(`growth_across_block_boundary_never_exceeds_budget`: tight budget, assert
`quota_total() <= budget` after every append, second crossing refuses, dense
replay intact). Spec P2s scoped in text: budget is explicit per-open host
config (only durability mode persists); the before-I/O rule covers
admissions, with lock/dir creation justified as safety-first and scanned.
Final: 103 workspace tests (96 pre-existing + 7 quota), 0 fail.
