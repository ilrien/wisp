# EVE-28 validation — agent-policy interposition hooks

## Contract

`docs/design/policy-hooks-v0.md`: ordered pre/post tool and
turn-boundary steering through the SAME external plugin
lifecycle and public contracts, with permission fail-closed,
advisory fail-open + recorded errors, nonblocking observers.
No hook branch in `wisp-core`, `wisp-supervise`,
`wisp-plugin-api` (one additive read-only accessor), or
`wisp-loop` (untouched).

## Implementation

- `crates/pluginapi/src/registry.rs`: additive
  `hook_class(name)` (owner → manifest class lookup,
  read-only, no signature changes).
- `crates/hooks/src/wire.rs`: strict flat-object JSON
  (exact-keys with required+optional, explicit duplicate
  rejection, `\u`/surrogates), padded base64, hook shapes
  (`pre_tool`/`post_tool`/`turn`/`observe`/`observed`/
  `calls`); 3 unit tests pin adversarial shapes.
- `src/lib.rs`: `HookChain::build` (registry owner+class
  verification, zero-deadline permission refusal),
  `pre_tool` (permission order, first-deny/first-failure
  short-circuit, advisory fail-open notes),
  `post_tool` (advisory fail-open + observer fan-out, never
  mutates results), `turn` (first-stop short-circuit,
  failure-as-continue), `notify_observers` (`try_notify`
  only, enqueue failures recorded), bounded error log
  (128 + overflow count), `HookExecutor` (deny never touches
  inner; journal shape identical to tool failure),
  `SteeringProvider` (notes as `TextChunk`s, `Stop` →
  `RunEnd` without inner poll, inner `RunEnd` passes
  through, cancel latches drained).
- `src/bin/fixture-hook.rs`: argv-driven
  (`--pre/--post/--turn` modes + `--blackhole`; no env,
  parallel-safe); `hook/observe` counts, `hook/observed` +
  `hook/calls` test seams.

## Fixtures (`tests/hooks.rs`, 8 tests)

Real supervised subprocesses, no sleeps: build refusals
(unknown/mismatch/zero-deadline); permission order +
short-circuit (crasher never called, alive); deny through
the loop (tool never runs, `calls_failed=1`); advisory
fail-open with ordered notes + recorded `Transport`; hang
(`Timeout`) + crash (`Transport`) fail-closed; observers
(blackhole wedged yet dispatch proceeds, live observer gets
both events); repeated steering (2 continues + stop →
messages `[t1,guide,t2,guide,t3]`, `Completed`, 3 turns);
error-log bound (300 faults → 128 kept + 172 counted).

Evidence: `docs/design/reviews/eve28-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.

## Review response (`eve28-review.md`, BLOCKERS none)

- P2-1 (no permission-malformed e2e): closed — `garbage`
  permission fixture added to the fail-closed test (Deny +
  `Malformed`, no phantom allow).
- P2-2 (no ordered live post-note case): closed — advisory
  test now pins `[first-post, third-post]` around the corpse
  with `PostTool`/`Transport` recorded.
- P2-3 (re-poll/cancel-after-stop undocumented): accepted as
  v0 — terminal latch now documented on `SteeringProvider`;
  unreachable in `run()` (stops at first `RunEnd`).
- P2-4 (`try_notify` pipe fill under hot-loop blackhole):
  accepted as v0 — pre-existing `wisp-supervise` limit, not
  introduced here; needs nonblocking stdin writes if
  observers must survive wedged plugins at volume.
