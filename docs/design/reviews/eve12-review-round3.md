# EVE-12 Round-3 Focused Review — Crash-Durability Fixes

**Verdict: OK** — both auditor-required fixes verified in code + tests + gates. No merge blockers.

## Fix 1 — Journal-failure Unknown trace (durable, best-effort)
- Correct: all four fallible arms mark Unknown then best-effort journal:
  - `crates/corelib/src/segments.rs:468/491` (`dispatch_intent`), `:500/520` (`settle_output`), `:530/546` (`settle_terminal`), `:555/574` (`fail_call`) — each `mark_unknown` + `try_journal_unknown` in catch-all `Err` arm only. Early `RecordSize`/owner-bug returns correctly skip it (validation precedes I/O, nothing journaled).
- Correct: `admit_call` stores branch (`segments.rs:426`, insert `(Admitted, total, branch)`); `try_journal_unknown` (`:742`) reads stored `(Unknown, remaining, branch)`, truncates error text to `MAX_TERMINAL_REASON_BYTES`, calls `append_charged` directly — non-recursive, ignored result.
- Correct: `settle_unknown` (`:600`) draws from held `remaining`, journals `CallOutcome::Unknown`, mutates nothing except earmark consumption — entry stays `Unknown` until `resolve_unknown`.
- Correct: discriminant mapping `Settled=0/Failed=1/Unknown=2` (`:131/142`); frame layout `payload[1]=discriminant` (`:~793`); test helper reads `payload[1]` (`tests/admission.rs:~650`).
- Correct: `unknown_terminal_journaled_when_writable` (`admission.rs:549`) proves blocked-then-writable path persists `vec![2]` in replay bytes, entry stays Unknown, `resolve_unknown` releases quota, late settle refused.

## Fix 2 — Crash-orphan reconcile on open (reopen + re-emit)
- Correct: `open_locked` runs `reconcile_unknown_on_open` (`segments.rs:1034/1138`) before returning.
- Correct: `reconcile_unknown_on_open` (`:623`) scans full replay into `BTreeMap intents` (`CallAdmitted`) minus `BTreeSet terminals` (`CallSettled`); orphans inserted as `(Unknown, 0, branch)` — zero remainder, sorted id order via `unknown_calls()` (`:667`, `ids.sort()`); re-emit loops `for id in unknown_calls`, `terminal_frame(Unknown, "recovered without terminal outcome")`, `self.append(&raw)` quota-checked, `break` on first refusal. Settled/failed/previously-unknown emit nothing.
- Correct: `unknown_survives_drop_and_recover_with_reemit` (`admission.rs:614`) proves drop with intent-only orphan → reopen `unknown_calls==[seed]` + `discriminants==[2]` → resolve → second reopen emits nothing (`unknown empty`, `high_water == high_after_reemit`, still single `vec![2]`).

## Gates
- Correct: `docs/design/reviews/eve12-evidence/gates.log:2,6,14,253,258` — 5/5 `PASS` (fmt/check/clippy/test/msrv); summed `test result: ok` counts = 114 passed, 0 failed, including both new tests (`gates.log:65,68`).

## BLOCKERS: none.