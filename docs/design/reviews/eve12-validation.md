# EVE-12 validation

## Objective mapping

- Reserve bounded intent/output/terminal capacity before side-effecting
  dispatch: `SegmentSet::admit_call` reserves all three earmarks through
  the EVE-11 ledger in one atomic check (`crates/corelib/src/segments.rs`);
  `AdmittedCall` token carries the per-step earmarks.
- Stop new work at quota saturation while preserving read-only replay:
  admission refuses with `storage_quota_exceeded` before any external
  effect; `replay`/`summaries`/`high_water` never touch the ledger.
- Admitted calls settle within reserved capacity: charged appends
  (`append_charged`) draw from the call's own earmarks — never fresh
  budget — so an admitted call can always settle; oversize output fails
  closed with `RecordSize`, journals nothing, and the owner closes via
  `fail_call`; settle replaces estimates with rescanned actuals.
- Journal failure is outcome-unknown, never external-effect replay:
  post-validation journal errors mark the call `Unknown` (remainder held
  for owner reconciliation via `unknown_calls`/`resolve_unknown`); owner
  bugs (envelope/session/order) release without unknown-marking; replay
  takes a read-only visitor and cannot dispatch by construction.
- Regressions (`crates/corelib/tests/admission.rs`, 6 tests):
  exhaustion rejects dispatch with no files/state; full lifecycle settles
  within budget with `CallAdmitted`/`CallSettled` replay shape and
  discriminant bytes; oversize output fails closed then `Failed`
  terminal; squatter-blocked rollover marks unknown, prefix survives,
  double replay agrees, resolve releases; abort/state-machine/duplicate/
  zero-bound/oversize-reason refusals; terminal frame decodes through the
  shared envelope codec.

## Gates

`bash scripts/verify.sh`: PASS fmt, check, clippy, test, msrv.
109 workspace tests pass (103 pre-existing + 6 new admission), 0 fail.
Evidence: `docs/design/reviews/eve12-evidence/{gates.log,gates-traced.log,sha256.txt}`.

## Post-review BLOCK fixes (all four applied, gates rerun)

Round-1 verdict was BLOCK with four valid bugs, each fixed as prescribed:

1. `resolve_unknown` leaked the held remainder — now releases it from the
   ledger on the `Unknown` branch (wrong-state resolve restores the entry
   untouched); the unknown regression asserts `quota_available` recovery.
2. `output_earmark` omitted the rollover-header allowance — now carries
   the same fresh-header earmark as intent/terminal; new regression
   `output_triggered_rollover_stays_within_earmark` settles across two
   rollovers with dense replay.
3. `fail_call` released output before validating the terminal reason —
   now builds/validates the frame first; new regression
   `fail_call_validates_reason_before_releasing` asserts `InvalidMetadata`,
   unchanged budget, no advance, and successful retry.
4. `MAX_TERMINAL_FRAME_BYTES=512` under-covered worst-case ids — raised
   to 1024 with headroom comment; new regression
   `terminal_frame_fits_bound_with_max_length_ids` (128-char branch/call,
   256-byte reason) asserts raw length under the bound.
Notes adopted: `MissingPlugin` added to `is_owner_bug`; live-call
reason-oversize covered by the `fail_call` regression.
Final: 112 workspace tests (103 pre-existing + 9 admission), 0 fail.

## Auditor-required durability fixes (crash-durable outcome-unknown)

The first claim was disapproved: `Unknown` lived only in memory, so a
restart silently forgot in-flight calls. Both required fixes landed:

1. Durable `Unknown` terminal when writable. Every journal-failure arm
   (`dispatch_intent`, `settle_output`, `settle_terminal`, `fail_call`)
   now calls `try_journal_unknown`: best-effort `Unknown` terminal from
   the call's remaining reservation, using the stored branch (new
   `admit_call` parameter) and the truncated failure text. Success
   leaves the entry `Unknown` — trace journaled, effect still
   unreconciled. `settle_unknown(id, reason)` lets the owner journal the
   trace once the journal is writable again; regression
   `unknown_terminal_journaled_when_writable` proves discriminant `2`
   persists in replay bytes, the entry stays unknown until resolved,
   and settle-after-resolve is refused.
2. Open-time reconciliation. `open_locked` runs
   `reconcile_unknown_on_open`: a bounded scan collects
   `CallAdmitted` intents minus `CallSettled` terminals; orphans reopen
   as `Unknown` (remainder zero, reservations evaporated) and a durable
   `Unknown` terminal is re-emitted per orphan through the normal
   quota-checked path, id order, stopping at first refusal. Regression
   `unknown_survives_drop_and_recover_with_reemit` proves unknown
   survives drop+recover, a second reopen emits nothing new
   (high-water unchanged, no phantom unknown).
Final: 114 workspace tests (103 pre-existing + 11 admission), 0 fail.
