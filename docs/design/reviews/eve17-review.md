# EVE-17 review — structured cancellation and escalation

Scope: `docs/design/structured-cancellation-v0.md`, `abandon_unknown`
in `crates/corelib/src/segments.rs`, the `Arc`-shared child handles
(`ChildControl`, `control_for`, `sweep_exited`) in
`crates/supervise/src/lib.rs`, new `src/cancel.rs`, the
`cancel-ack` fixture mode, and `tests/cancel.rs` (5 tests).

Note: no fresh-context subagent reviewer is available in this
session, so this is a documented adversarial self-review; the goal
auditor remains the independent gate.

## BLOCKERS

None open. Three found during testing/review, all fixed with gates
re-run (see validation doc):

1. (Fixed) `RunningChild::reap` locked the same non-reentrant mutex
   twice: match-scrutinee temporaries live through the arms. Every
   exit-evidence path hung. Fixed by binding the observation before
   the match; EVE-16 suite still 9/9 in ~0.3 s.
2. (Fixed) Cancel's steal and unknown-record were two lock holds; a
   worker returning in the gap read no outcome. Steal + placeholder
   is now one atomic hold; kill status fills the placeholder after.
3. (Fixed) The cooperative test assumed best-effort `try_notify`
   always lands; under parallel load the worker can hold the stdin
   lock. The fixture now takes a marker path and signals readiness
   after consuming the call bytes, so pipe causality makes the signal
   deterministic.

Review-pass fixes (style/correctness, no behavior change):
`claim` builds once and clones into the map; `run_claimed` takes the
unit by value (one-shot affordance, documented); module docs now say
exactly which paths take the supervisor lock (`cancel` only for the
best-effort sweep; `admit` briefly and can queue behind a call;
`run_claimed` for the call duration).

## Non-blockers (accepted, documented)

- v0 terminates direct children only; grandchildren beyond a
  double-fork are out of reach (process-group kill needs platform
  signal APIs outside the workspace safe-std boundary). Explicit in
  the spec's platform-limits section, not claimed.
- `try_notify` is best-effort by design; a skipped signal converges
  through drain/escalate with the same unknown outcome. No test
  forces the contended path (timing-dependent by nature).
- Concurrent `cancel` calls are safe (steal is atomic; second call
  reports empty) but not regression-covered; single cancel per
  session is the documented flow.
- The test-side readiness marker is a file poll with a 10 s bound:
  the condition is guaranteed by pipe causality, so only a bug can
  trip it — an explicit op, not timing.

## Verdict

BLOCKERS: none. Design matches implementation; ladder order,
exactly-one-outcome, and the journal rule are all directly asserted
by regressions with real processes. Recommend auditor approval.
