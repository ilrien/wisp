# Admission and settlement reservations v0 — EVE-12

Companion to `quota-accounting-v0.md` (EVE-11), `session-journal-v0.md`
(EVE-08), and `session-writer-v0.md` (EVE-09). EVE-11 bounded bytes on disk;
this milestone bounds work in flight. Every side-effecting dispatch must
reserve its worst-case capacity before it runs, settle within that
reservation when it finishes, and leave an outcome-unknown trace — never an
automatic external-effect replay — when the journal fails underneath it.
Backlog gate: "Reject before dispatch; preserve acknowledged prefix"
(M0 (j), M0 (l)). No real session data is touched; tests use fixture roots
and scripted dispatch doubles only.

## Capacity classes

One session budget (`QuotaConfig::budget_bytes`, EVE-11) covers three
reservation classes per admitted call, all charged in `accounted_len` units
so disk truth and reservation math share one ruler:

- **intent**: the journal frame for the call-intent record (call id, target,
  bounded arguments). Reserved before dispatch; settled when the intent
  record is durably appended.
- **output**: bounded call-output bytes (`max_output_bytes`, host
  configuration, must be > 0). Reserved before dispatch; settled against
  actual output length on completion. Output past the bound fails the call
  closed (truncation is a silent lie; refusal is visible).
- **terminal**: the journal frame for the terminal outcome record
  (result reference or outcome-unknown marker, below). Reserved before
  dispatch alongside intent and output, settled when the outcome record is
  durably appended.

A reservation is an `Admission { call: CallId, intent: u64, output: u64,
terminal: u64 }` token held by the dispatcher. Outstanding reservations
count toward the budget exactly like EVE-11 byte reservations — they ride
the same `QuotaLedger::reserve` / `settle` / `release` paths — so byte
admissions and call admissions cannot overshoot through interleaving.

## Dispatch gate

No side-effecting dispatch runs without an admission:

1. Size the worst case: `intent` = frame bytes for the intent record,
   `output` = `max_output_bytes` plus frame framing, `terminal` = worst-case
   outcome frame. All three reserve through the ledger before any external
   effect, in one atomic check (reserve-all-or-refuse; partial reservations
   never escape the gate).
2. If `accounted_total + intent + output + terminal > budget`, reject with
   `storage_quota_exceeded` before dispatch. The rejected call never
   dispatches — no subprocess spawn, no plugin invocation, no journal
   write — and leaves no reservation behind. That last half is a
   measurement, not a reading of the code: a gate that took intent,
   then failed on output, then returned without releasing would leak,
   and a saturated budget cannot see it because with no room the first
   reserve fails too. `a_refused_admission_leaves_no_reservation_behind`
   sweeps the remaining room down in sixteenths of an admission with a
   fresh writer each time, and every refusal must leave `quota_total`
   and `quota_available` bit-for-bit unchanged.
3. Read-only work (replay, summaries, high-water, export reads) bypasses
   the gate: a saturated session stays inspectable.

Admission order is FIFO by request arrival; there is no priority lane in v0.
A saturated session stops new work but keeps settling already-admitted calls
within their reservations.

## Settlement

Settlement replaces estimates with actuals, bounded above by the
reservation:

1. On call completion, append the output (actual length ≤ reserved output,
   else the call fails closed with a typed oversize refusal and no output
   is journaled) and the terminal outcome record, then settle each class:
   ledger `settle` releases the reservation and charges rescanned actuals.
   The edge between "settles" and "fails closed" is located by bisection,
   not assumed: a test that only settles small payloads and only blows past
   the bound by a wide margin would not notice the earmark arithmetic
   moving underneath it. Every refusal must be a visible `RecordSize` — a
   quota error would be a different claim, and silent truncation is the lie
   this rule exists to prevent
   (`output_past_its_reservation_bound_fails_closed`).
2. On call failure (non-journal), journal the terminal failure record and
   settle normally; the output reservation is released unused.
3. Settlement never exceeds the reservation: actuals were pre-authorized by
   the gate, so settle cannot hit `storage_quota_exceeded`. That is a
   mechanism, not a promise: `settle` refreshes from disk truth and fails
   only on a corrupt scan, never on the budget, because the reservation it
   draws down was itself reserved against that budget. So a settlement at
   the very top of its bound is measured to stay within the budget it was
   admitted against, in a session admitted with room for exactly one call
   (`output_past_its_reservation_bound_fails_closed`). If settle
   observes ledger corruption (foreign file, torn scan), it fails closed
   with the scan error and the reservation is released, never re-reserved
   silently.

## Journal failure and outcome-unknown recovery

When the journal fails under an admitted call (ENOSPC, fsync error, torn
tail, poisoned writer), the dispatcher must not retry the external effect
and must not acknowledge what it cannot prove:

1. The call is marked **outcome-unknown**: a terminal record carrying
   `Outcome::Unknown { reason }` is journaled through the normal recovery
   path if the journal is writable at all; if the journal is unwritable,
   the unknown status lives in the in-memory admission table and is
   re-emitted as the first record after recovery (same evidence-first rule
   as EVE-09 `RecoveredTail`).
2. Replay and recovery never re-dispatch external effects. Journal replay
   is read-only by construction; the dispatcher replays intent records only
   to rebuild the unknown/admitted table, never to re-invoke targets.
   Exactly-once external effects are out of scope — the guarantee is
   no-automatic-replay plus a visible unknown marker, so a human or policy
   layer can reconcile.
3. The acknowledged durable prefix is preserved: journal recovery
   truncates only the torn tail (EVE-09), so settled calls stay settled and
   only the in-flight call at the failure point can become unknown.

## Exhaustion behavior

Quota exhaustion rejects dispatch with the same typed refusal as EVE-11
(`storage_quota_exceeded`, carrying `requested`/`available`). Admitted calls
settle within their reservations; replay, summaries, and high-water keep
working. Regaining capacity is an explicit owner action (deletion/export or
quota change), never automatic reclamation.
