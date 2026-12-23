# EVE-12 review — admission and settlement reservations

Verdict: **BLOCK** (3 quota/state-machine safety bugs + 1 wrong worst-case constant; all with file:line evidence below).

## Correct (verified)

- `admit_call` is atomic reserve-all-or-refuse: `ledger.reserve(total)` before `calls.insert` (`segments.rs:443-447`); refusal leaves no entry. Exhaustion test proves no files/unknown/high-water change.
- `dispatch_intent` / `settle_output` validate session + dense order before I/O and check `required > earmark => RecordSize` before rollover/append (`segments.rs:718-736`); oversize does no I/O, matching spec.
- `append_charged` draws from the call's own earmark, never fresh `reserve`, so settle cannot hit `QuotaExceeded`; `ledger.settle(earmark)` replaces estimate with rescanned actuals. No double-count deadlock on the happy path.
- Terminal payload layout (version `0`, discriminant `Settled=0/Failed=1/Unknown=2`, be16 len, reason) and `CallSettled` envelope via shared codec proven by `admitted_call_settles_within_reservation` and `terminal_frame_decodes_through_shared_codec`.
- Unknown path holds remainder, `unknown_calls`/`resolve_unknown` double-resolve refusal, replay-is-read-only with surviving prefix proven by `journal_failure_marks_unknown_and_replay_never_redispatches`.
- State machine (`Admitted->Dispatched->OutputSettled->settled`, `Unknown` from pre-terminal, abort only pre-terminal) enforced by `require_state`; duplicate-id and zero-output-bound refusals tested.

## BLOCKERS

### 1. `resolve_unknown` leaks the held reservation — quota drain
- Location: `crates/corelib/src/segments.rs:594-605` (`resolve_unknown` just `calls.remove(id)`).
- Evidence: doc comment says "Releases the reservation remainder", but code releases nothing. Contrast `drop_call` (`segments.rs:655-658`: `ledger.release(remaining)`) and `release_earmark` (`segments.rs:647-648`). `mark_unknown` (`segments.rs:633-635`) intentionally keeps the remainder, so every journal-failure call permanently inflates `ledger.reserved` / shrinks `quota_available` (`quota.rs: reserve/settle/release`), ending in false `QuotaExceeded`. The unknown test never asserts `quota_available` restoration, so it passes despite the leak.
- Fix: capture `remaining` and `ledger.release(remaining)` on the `Unknown` branch, mirroring `drop_call`.

### 2. `output_earmark` omits rollover-header allowance — in-bound output can be refused
- Location: `crates/corelib/src/segments.rs:438-442` (intent `+ accounted_len(256)`, output bare `round(max+4)`, terminal `+ accounted_len(256)`); check `segments.rs:730-736` (`required = need + accounted_len(header)` when `will_roll`).
- Evidence: an output within `max_output_bytes` that triggers rollover needs `need+4352` but holds only `round(max+4)`. E.g. `max_output_bytes=8`, earmark `4096`, rollover `required ~= 4500 > 4096 => RecordSize`. Call is forced into `fail_call` though it was admitted as settlable, violating "settle within reservation". No test covers output-triggered rollover (settle tests use 1 MiB segments).
- Fix: `output_earmark = round(max+4) + accounted_len(MAX_SEGMENT_HEADER_BYTES)`, same as intent/terminal.

### 3. `fail_call` releases output before validating the terminal reason — double-release on retry corrupts budget
- Location: `crates/corelib/src/segments.rs:551-553` (`require_state` → `release_earmark(output)` → `terminal_frame(...)`); validation `crates/corelib/src/segments.rs:672-673` (`reason.len() > 256 => InvalidMetadata`).
- Evidence: oversize reason fails *after* the output earmark left both `ledger.reserved` and the table remainder. State stays `Dispatched`, so a retry releases `output_earmark` a second time: `ledger.release` (`quota.rs`) `saturating_sub`s below what is held, inflating `available` and permitting budget overshoot. `settle_terminal` builds the frame first and is safe; `fail_call` is not.
- Fix: build `terminal_frame` first; only on `Ok(raw)` call `release_earmark(output)` then `append_charged`.

### 4. `MAX_TERMINAL_FRAME_BYTES=512` does not cover the worst-case terminal frame
- Location: `crates/corelib/src/segments.rs:123-126` (reason cap 256, frame bound 512); IDs `crates/corelib/src/ids.rs:12` (`MAX_ID_LEN=128`); base64 expansion `crates/corelib/src/envelope.rs:b64_encode`.
- Evidence: worst payload `4+256=260` → base64 `348`. Canonical JSON adds `branch/call/session` up to `128*3=384` + `kind/batch/schema/sequence/parent` overhead `~150-200` → worst raw `~850-900 > 512`. The comment claims 512 is the worst case. It only passes today because `round_earmark` quantizes both sides to 4 KiB (`quota.rs: ALLOCATION_UNIT=4096`); the constant is wrong and brittle to any quantization change, and `terminal_frame` itself never enforces 512.
- Fix: raise to `>=1024` (or compute exact bound) and add a max-length-ID + max-reason terminal test asserting `raw.len() <= MAX_TERMINAL_FRAME_BYTES`.

## Notes (non-blocking, for follow-up)

- `admission.rs: abort_releases_everything_and_state_machine_holds` checks oversize reason (`vec![7;512]`) against an already-aborted token, so it proves state refusal, not pre-I/O reason refusal on a live call. Add a live-call `settle_terminal`/`fail_call` reason-oversize test asserting `InvalidMetadata`, no sequence advance, and unchanged remainder.
- `is_owner_bug` (`segments.rs:~760`) covers `Envelope/ForeignSession/SequenceOrder` but not `MissingPlugin` from `active.append`; a `Custom`-without-plugin output would be marked `Unknown` instead of dropped as owner bug. Consider adding it.