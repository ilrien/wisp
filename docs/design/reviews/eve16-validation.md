# EVE-16 validation — subprocess plugin supervision

## Spec

`docs/design/subprocess-supervision-v0.md`: explicit absolute-path
activation (no `PATH` search), phased deadlines, sequential calls with
id correlation, bounded stdout (1 MiB wire cap) / stderr (last-N ring)
/ call-output (64 KiB, kill-never-truncate) pipes, pure capped backoff
with bounded restarts, idempotent kill–reap–remove shutdown, per-error
plugin provenance, and an explicit non-sandbox ambient-authority
disclosure.

## Implementation

- `crates/supervise` (new workspace member): `Supervisor`
  (plugin-id-keyed session owner), `SuperviseConfig`,
  `BackoffPolicy::delay_for_attempt` (O(1), saturating, capped),
  `SuperviseError` (15 provenanced variants, `Display` leads with the
  plugin id), `ShutdownReport`, `CallFailure` (plugin error responses
  stay ordinary outcomes).
- Pump design: stdout thread through the production `FrameDecoder`
  into a 16-frame channel (backpressure, not memory); stderr thread
  into a last-N ring; sequential `&mut` calls; fatal paths snapshot
  stderr, then kill–reap–remove uniformly.
- Root-cause fix during testing: exit statuses come from a blocking
  reap wherever death is evidenced (EOF/EPIPE), never from
  `try_wait` — fds close before the zombie transition, so the probe
  raced and once reported `None` for an exit-code-3 child. Five
  consecutive 9/9 runs prove the race gone.
- `src/bin/fixture-plugin.rs`: ten argv-selected modes speaking the
  real protocol (`ok`, `exit-early`, `hang-handshake`, `hang-call`,
  `garbage`, `stderr-flood`, `exit-on-call`, `ignore-eof`,
  `exit-on-eof`, `oversize-reply`); parks use `thread::park`, never
  sleep. No test sleeps anywhere: all waits are supervisor deadlines.

## Transaction matrix (each proven by a real-process regression)

- Explicit activation + echo roundtrip; relative path refused with
  nothing spawned; unknown method fails the call, not the child;
  locally invalid calls never touch the child.
- Crash mid-call reports exit code 7; dead entry needs no shutdown;
  a fresh plugin serves immediately (host responsive).
- Handshake hang and call hang both hit their 300 ms deadlines with
  the plugin id, call id, and deadline in the error.
- Garbage first line rejects the handshake with the framing reason.
- 1 MiB stderr flood on a live child: tail capped at 4 KiB, truncated.
- Always-crashing spawn with 2 restarts: `RestartBudgetExhausted`
  after exactly 3 attempts, last error exit 3.
- Cooperative shutdown graceful/status-0/unkilled; stubborn shutdown
  killed after grace; both reaped; shutdown idempotent.
- 70 KiB reply kills the child with `CallOutputLimit`, never truncates.

Evidence: `docs/design/reviews/eve16-evidence/{gates.log,gates-traced.log,sha256.txt}`.
