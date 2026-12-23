# EVE-07 validation — round 3 candidate

Round-1 and round-2 BLOCK verdicts remain archived. Round 3 returned
OK-with-notes with no blockers (`eve07-spine-review-round3.md`); its one
P2 note — drop-count overflow on unbounded undrained republication — is
implemented inline as the typed `CounterExhausted` preflight (below).
This report describes current-state evidence, not historical checksum
proof or review approval.

## Changes since round 2

- Oversized rejection respects combined event-plus-marker slots, evicting
  one oldest event only if no marker slot exists, otherwise coalescing.
- Saturating sequence adjacency handles u64::MAX. In-place normalization
  merges bridging ranges without an auxiliary queue.
- close is idempotent even after terminal drain.
- Exact-coverage assertions no longer deduplicate; four slots means four
  total buffered records, not eight.
- New regressions cover full-ring oversize rejection, terminal sequences,
  non-monotonic bridging, conservative pressure across holes, and atomic
  fan-out refusal when just one subscriber's control ring is full.
- drain_controls polls controls without consuming or traversing bulk.
- Internal deterministic test checks logical bounds, collection capacities,
  count conservation, sorted nonoverlap and coverage after each of
  8 message caps * 4 byte caps * 4096 operations = 131072 operations.
- Counter exhaustion: publish preflight reserves worst-case headroom for
  every pending event plus this publication across all subscribers and the
  aggregate return; insufficiency returns `CounterExhausted` before any
  mutation (no state change, no high-water move). The internal regression
  seeds a near-`usize::MAX` run, saturates it exactly, verifies refusal,
  then verifies recovery after drain (`bounded_storage` covers ordinary
  paths; the near-exhaustion case is the dedicated `counter_exhaustion...`
  test).

## Evidence

- `timeout --kill-after=5s 660s bash scripts/verify.sh`: PASS fmt, check,
  clippy, test, msrv. `eve07-evidence/gates.log`.
- `timeout --kill-after=5s 660s bash -x scripts/verify.sh`: same five PASS;
  `eve07-evidence/gates-traced.log` records exact locked/offline commands.
- 61 workspace tests pass, zero failures: 13 spine integration tests plus
  two internal spine tests (storage model and counter exhaustion) among
  the core unit tests.
- `sha256.txt` identifies current sources, docs, gate logs, this checklist,
  gate script and workspace manifests. Verify with `sha256sum -c` from root.

## Limits of claims

The byte cap accounts payload length + 64 per retained envelope, not RSS or
allocator overhead. Separate record bounds cover marker and envelope
metadata. Tests inspect retained Vec/VecDeque capacities under bounded
fixtures; they do not instrument the global allocator. Output drained to
callers is caller-owned; retaining unlimited drain results is not spine
storage. Close uses one lifecycle flag beyond the bulk record cap.
Control responsiveness is synchronous polling, not a scheduler latency SLA.
Conservative markers can cover delivered/unpublished sequence holes; counts
are dropped publications, not interval cardinality. Drop counts are exact
until a subscriber's worst-case headroom is genuinely exhausted, which is a
loud typed refusal (`CounterExhausted`), not a wrapped count. Journal
replay is EVE-08+.
