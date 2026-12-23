# EVE-24 validation — first-party shell plugin

## Contract

`docs/design/shell-plugin-v0.md`: `bash/run` over `/bin/sh -c`
with absolute-path shell, group-scoped timeout/saturation kills,
bounded output, token-safe nonzero-exit diagnostics, approval
descriptor for host policy wiring.

## Implementation

- `crates/bash/src/lib.rs`: strict params parser (same
  string/int subset as `wisp-fs`), `run_command` (setsid group
  leader, threaded pumps into a 49152-byte shared buffer, waiter
  thread + `recv_timeout`, saturation kills from the pump that
  trips the cap), `head_line` sanitizer, `manifest()` +
  `descriptors()`. Only `unsafe` in the workspace outside
  `pre_exec`/`killpg`, both audited at the call site; crate opts
  out of `unsafe_code = "forbid"` and keeps the other workspace
  lint.
- `crates/bash/src/main.rs`: production handshake plus
  `bash/run` dispatch on stdio (mirrors `wisp-fs`).
- `crates/bash/tests/sh.rs` (8 tests, controlled fixtures
  only, no sleeps): echo/workdir; nonzero exit code with plugin
  survival; 500 ms timeout promptness + survival; `yes`-flood
  saturation with marker under the call budget; supervisor
  `try_notify("eve/cancel")` mid-`sleep` settles `-32022`
  promptly with grandchild reaped and plugin surviving;
  timeout-path grandchild reap (bounded `yield_now` watch,
  Z-or-gone); taxonomy-mapped malformed/bounds/unknown-method;
  manifest and descriptor shape.

## Semantics decisions

- Group kill, not child kill: the shell is a setsid leader so
  `sleep & wait` grandchildren die with it; saturation wins ties
  with timeout.
- Exit diagnostics are first non-blank lines flattened to the
  frame token alphabet: raw newlines in `RpcError` messages fail
  `Frame::validate` (`token(message, 1024)`) and surface as
  `-32603 invalid_handler_output`, found live during testing.
- Inherited environment, no pty, no signal forwarding past the
  group kill; approval-before-dispatch is the boundary, never a
  sandbox.

## Reviewer notes (round 2 — cancellation, BLOCKERS none)

- Auditor gap closed: cooperative cancellation is now a distinct
  fixture, not timeout. `main.rs` runs dispatch on a worker
  thread behind one channel carrying both stdin lines and worker
  results, so `eve/cancel` lands mid-call; `CancelState`
  (flag-first, store-then-recheck) makes the kill lossless;
  cancel wins all ties and drains the FIFO queue as `-32022`.
  Test drives the real binary through `Supervisor::call` +
  `control_for().try_notify("eve/cancel")`, synced on the
  shell's pid file (no sleeps).

## Reviewer notes (round 1, BLOCKERS none)
- Fixed inline: spec `-32013` row added (was misfiled under
  `-32602`); `Ok(Err)` waiter path now joins pumps; `io()`
  messages go through the token sanitizer; post-kill reap uses
  `recv_timeout` so non-unix never hangs (documented unix-only).

Evidence: `docs/design/reviews/eve24-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
