# EVE-27 validation — provider-over-subprocess conformance

## Contract

`docs/design/provider-subprocess-v0.md`: a provider
implementation runs through the SAME external plugin lifecycle
as every tool plugin (supervised spawn, handshake, framed
`call`, `eve/cancel` notify, death reaping) and the SAME
public provider contract the loop polls
(`eve_loop::Provider`). No provider-specific branch in
`wisp-core`, `wisp-supervise`, `wisp-plugin-api`, or `wisp-loop`
(all four untouched — verify with `git status` / review).

## Implementation

- `crates/provider-host/src/wire.rs`: strict flat-object
  JSON (exact-keys per shape, string/u64 only, `\u` incl.
  surrogates), canonical padded base64, `parse_poll_params`
  (`now_ms` required), `parse_event` (`text`/`tool_call`/
  `finish`/`usage`/`idle`/`run_end`), `parse_script` (plain
  strings for humans), builders for every shape. Shared by
  driver and fixture so the two cannot drift.
- `src/lib.rs`: `SubprocessProvider` implements
  `eve_loop::Provider` over `Supervisor::call` +
  `Registry::provider_owner` + `ChildControl::try_notify`
  only. `finish` ends one TURN (stream stays open);
  `run_end`/cancel/failure end the stream. `Cancelled` comes
  exclusively from the driver's own `cancel()`; every other
  finish-less terminal is `Unknown` with a latched diagnostic
  head (≤300 chars, never payloads). Usage accumulates
  saturating; idle budget (default 1000) bounds liveness.
- `src/bin/fixture-provider.rs`: argv-driven scripted plugin
  (`<script> [die-after=N] [big]`; no env, parallel-safe);
  sequential dispatch (handlers answer instantly, cancel never
  stalls); notify and `provider/cancel` both arm cancel, the
  ack reports notify-receipt; encode-failure falls back to
  `-32603` with the child alive.

## Fixtures (`tests/conformance.rs`, 13 tests)

Real supervised subprocesses, no sleeps: unregistered-name
refusal before any spawn; scripted stream (exact events,
usage, `Complete`, stream-open-past-finish, `RunEnd`,
post-run drain); `AgentLoop` smoke (`Completed`, 1 turn);
mid-stream cancel (`Cancelled`, both channels observed via
FIFO ack, plugin-side `finish/cancelled` latched); transport
death (`Unknown`, `ExitedDuringCall` latched, child gone);
exhaustion-without-finish (`Stalled` after 50 instant idles);
usage accumulation + `Length`; backpressure (5 pulls consume
5 of 200, fresh driver resumes, 195 more intact, `ToolCalls`);
128 KiB oversize (`CallOutputLimit`, `Unknown`, child reaped,
supervisor healthy). Session roots live in separate scratch
dirs (quota ledger scans the segments dir's parent).

## Fixture-caught bugs (all fixed, all covered)

1. Fixture panicked on oversize: `reply()` fell back only on
   `Frame::new` failure, but 2 MiB failed later in
   `encode_frame`. `reply()` now falls back on encode failure
   too — and `big` is 128 KiB (frame-legal, over the 64 KiB
   call budget), which is the actually reachable refusal.
2. `finish` latched the stream drained, making `run_end`
   unreachable and every loop run `TurnLimit`. `finish` now
   ends the turn only; `run_end`/cancel/failure end the
   stream. This also forced the wire to gain `run_end` — run
   termination must come from the provider stream.
3. Loop smoke hit `foreign file in session root`: the quota
   ledger scans the segments dir's parent. Session roots are
   separate scratch dirs (spec records the rule).

Evidence: `docs/design/reviews/eve27-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.

## Review response (round 1 + round 2, both BLOCKERS NONE)

Archived at `docs/design/reviews/eve27-review.md` (round 1,
P1-1…P1-4 + P2-1…P2-6) and `eve27-review-round2.md` (P2s).
All findings answered in code, tests, or spec:

- P1-1 / sticky-outcome: `turn_outcome()` is now per-turn — a
  delivered `finish` with an open stream arms `turn_ended`, and
  the next turn's first poll resets to `Pending`
  (`second_turn_failure_reports_unknown`).
- P1-2 / usage-vs-idle: `poll_once` classifies frames as
  `Yield`/`Progress`/`Idle`; productive frames reset (not
  burn) the idle budget
  (`usage_frames_do_not_burn_idle_budget`: 60 usages under a
  budget of 50 never stall).
- P1-3 / loop-level failure visibility: accepted as inherent
  to the error-free `Provider` trait (no loop branch); now
  documented in the spec ("Known v0 limitation") and pinned
  by `provider_death_through_loop_journals_completed_until_turn_limit`
  (`TurnLimit`, 3 journaled turns).
- P1-4 / self-cancelled converse: pinned by
  `provider_sent_finish_cancelled_is_complete`.
- Round-2 fixture fallback id: the `-32603` fallback now keeps
  the correlation `id`, so it settles the call and the child
  genuinely stays alive (comment fixed).
- Round-2 `head()` hardening: `parse_event` failures are
  wrapped in `head()` like every other terminal.
- Round-2 base64 wording: "canonical" softened to padded
  with placement enforced (trailing pad bits unchecked —
  documented, encoder-only interop).
- Spec drift fixed: argv-driven fixture (was "env-driven"),
  `Supervisor::control_for` listed, idle-bound wording
  ("more than `max_idle_polls` consecutive idles"), empty
  text ("non-empty → chunk; empty counts as idle"),
  cancel-ack `false` arm, fixture-group/test counts.
- P2-6 wire unit tests: 4 tests pin base64 rejections,
  exact-`now_ms`, unknown/duplicate-key/bad-value rejection,
  and script-shape mirroring.
- Death assertion tightened to exactly `ExitedDuringCall`
  (the genuine exit-without-reply path; stable 5/5).
- P2-4 noted as accepted v0 gap: the `cancel_ack` bool shape
  has no parser-level strictness (driver discards it, tests
  assert raw bytes); recorded in code-adjacent review, not
  the wire.
