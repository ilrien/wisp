## EVE-12 Round-2 re-review — BLOCK-fix verification

Verdict: **OK** — all 4 Round-1 BLOCKERS fixed and proven; `MissingPlugin` confirmed; gates 5/5 PASS (112 tests).

### Fix 1 — `resolve_unknown` releases remainder, wrong-state untouched: FIXED
- Correct: `crates/corelib/src/segments.rs:603-619` — `Unknown` branch does `ledger.release(remaining)`; wrong-state branch re-inserts `(state, remaining)` before returning `Corrupt`, `None` errors.
- Proven by `crates/corelib/tests/admission.rs:286-295` — `quota_available() >= available_before` after resolve, double-resolve fails. No quota drain remains.

### Fix 2 — `output_earmark` includes fresh-header allowance: FIXED
- Correct: `crates/corelib/src/segments.rs:443-444` — `round_earmark(max+4) + accounted_len(MAX_SEGMENT_HEADER_BYTES)`, matching intent/terminal pattern (`:438-446`).
- Proven by `crates/corelib/tests/admission.rs:299-337` (`output_triggered_rollover_stays_within_earmark`) — tiny 300B segments, output rolls over, settles to 3 records across 3 segments, `high_water==3`, no `RecordSize`.

### Fix 3 — `fail_call` validates before releasing: FIXED
- Correct: `crates/corelib/src/segments.rs:557-560` — `terminal_frame(...)` built/validated *before* `release_earmark(output)`; comment states the ordering rationale.
- Proven by `crates/corelib/tests/admission.rs:339-373` (`fail_call_validates_reason_before_releasing`) — 512B reason → `InvalidMetadata`, `quota_total` unchanged, `high_water==1`, retry with `b"nope"` settles to seq 2 (no double-release).

### Fix 4 — `MAX_TERMINAL_FRAME_BYTES` raised + bound regression: FIXED
- Correct: `crates/corelib/src/segments.rs:123-127` — `1024` with comment citing measured worst ~900B with max-length ids (was 512).
- Proven by `crates/corelib/tests/admission.rs:375-416` (`terminal_frame_fits_bound_with_max_length_ids`) — 128B branch/call ids + 256B reason settles, asserts `raw.len() < 1024`.

### Note follow-up — `MissingPlugin` in `is_owner_bug`: FIXED
- Correct: `crates/corelib/src/segments.rs:783-793` now includes `JournalError::MissingPlugin` alongside `Envelope/ForeignSession/SequenceOrder`.

### Gates: PASS
- `docs/design/reviews/eve12-evidence/gates.log`: PASS fmt, check, clippy, test, msrv (5/5). Test gate: 25+9+7+8+7+5+7+13+10+2+8+6+4+1 = 112 passed, 0 failed.

## BLOCKERS: none.