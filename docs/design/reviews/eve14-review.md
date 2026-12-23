# EVE-14 Review — frontend resync semantics

## Verdict: OK

Implementation matches `docs/design/frontend-resync-v0.md`; 6/6 resync tests + 5/5 gates pass per `eve14-evidence/gates.log`.

## Verified

- **(1) Cycle + dedupe key** — `resync.rs:98-120` (`catch_up`: above-resume and at-or-below-H applies) + `resync.rs:125-159` (`join_live`: strictly-above applies, at-or-below counts duplicate) both gate on `event.session != self.session → Err(ForeignSession)`. Key is exactly `(session, sequence)`; no branch/payload in decision. Matches spec capture→replay→join.
- **(2) Parity, exact-once, repeated gaps** — `tests/resync.rs:lagging_reducer_matches_uninterrupted_consumer` asserts ≥1 gap, >0 duplicates, `applied == 1..=30`, call tables equal, `consumed == high_water`. `repeated_gaps_converge` asserts per-episode gaps with `1..=24` exact-once across 2 overflow episodes. Resume only advances; `Lagged → gap:true`, `Closed → closed` (not gap) per `resync.rs:150-157`.
- **(3) Snapshot seeding vs fallback** — `resync.rs:77-93` sets `consumed = covered` only on session + `reducer_version == SNAPSHOT_REDUCER_VERSION`, else returns `false` unchanged. Seeded test applies tail-only 8/16 (`9..=16`) with equal tables; fallback test corrupts version byte → `load == None`, both bad seeds refused with `consumed == None`, full 12/12 replay reaches parity. Constant check is sound: `CoreResumeState` carries no version; `snapshots.rs:425-430` rejects non-current versions at load, so loaded state is definitionally current.
- **(4) Custom projection** — Late `CustomCollector` rebuilds 10/10 customs with 20/20 coverage, equality vs uninterrupted collector. Kind filtering lives inside `reduce` per `resync.rs:17-19` contract; cursor stays kind-agnostic and shared. Correct.
- **(5) Foreign-session fail-closed** — Both entry points return `Err(ForeignSession)` without skipping (`resync.rs:105-107`, `139-141`); test asserts `consumed == None` and `applied.is_empty()` on abort. Mid-batch partial prefix advancing is correct (valid prefix was exactly-once; foreign fact never skipped).
- **(6) Bounded work, no new deps** — Cursor state is `O(1)` (`session + Option<Sequence>`, `resync.rs:55-58`); both folds are single-pass with no allocation, no counter/backoff (per spec). `wisp-core/Cargo.toml`: only `fs2`; `lib.rs:12` adds `pub mod resync`, no journal/spine/snapshot changes. `gates.log`: fmt/check/clippy/test/msrv all PASS; test log shows 6/6 resync ok.

## BLOCKERS: none