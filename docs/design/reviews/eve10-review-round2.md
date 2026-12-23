# EVE-10 Round-2 Re-review — Empty-Head Rollover Fix

**Verdict: OK** — Round-1 BLOCKER 1 is correctly and completely fixed. No new blockers.

## Fix verification
- `crates/corelib/src/segments.rs:184-192` — `append` computes `head_empty = head.count == 0` and gates budget rollover on `!head_empty`. Empty head never seals; oversized first frame admitted whole into current head. Matches round-1 prescribed minimal fix.
- Pre-validation order preserved (`segments.rs:166-170` decode/session/order checks before any `rollover()`), so `rejected_inputs_leave_no_empty_segments` invariant still holds.
- Post-append accounting (`segments.rs:195-204`) unconditionally `count += 1` / sets `base_sequence`, so over-budget head correctly becomes non-empty; second append then rollovers normally.
- Opener invariant unchanged and now satisfiable: `segments.rs:429-432` still refuses empty non-head with `SequenceOrder`. Fix removes the only writer path that produced that state.
- `rollover()` body otherwise unchanged: `commit()` first, `create_new`, header + parent-dir sync, push empty-head summary (`segments.rs:205-233`). Error kind still `Corrupt`.
- `path.exists()` message now distinct `"segment file already exists"` (`segments.rs:214-217`) vs gap `"segment gap refuses open"` (`segments.rs:96`). Resolves round-1 misleading-message note without behavior change.
- `MIN_SEGMENT_BYTES = 64` value + `validate()` unchanged; doc comment (`segments.rs:26-31`) now states admit-whole policy (empty head vs fresh segment) — consistent with code.
- Spec `docs/design/segment-rollover-v0.md:52-57` now states "empty head never triggers rollover… oversized first frame admitted whole into the current head" plus floor-64 wording. Matches implementation; normal-case "frame goes wholly into the new segment" retained for non-empty head.

## Test verification
- `crates/corelib/tests/segments.rs:oversized_first_frame_is_admitted_without_sealing_an_empty_head` proves the fix by inspection: asserts `big.len()+4 > max`, appends seq 1, asserts `summaries().len() == 1` (old code would leave 2), appends seq 2, asserts rollover (`> 1`), then drops, reopens via `stream_set` (`create_or_recover` + replay), asserts `seqs == [1,2]` and byte-exact `bytes[0] == big`. Old code would fail both the count assert and reopen (empty sealed seg-000001 → `SequenceOrder`).
- No other test logic altered by inspection (6 prior tests intact, 7 total now).

## Scope check
- No other behavior changed within reviewed surface: budget check arithmetic (`checked_add`, `map_or(true,…)`), `high` tracking, seal-then-create ordering all intact.
- Prior non-blocker (version errors not naming segment index) intentionally unchanged — out of scope, not a regression.

**BLOCKERS: none.**

*Limitation: read-only review; test suite not executed (no shell tool in this role). Correctness established by code/test/spec inspection.*