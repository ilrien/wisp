# EVE-19 validation — fake-provider core agent loop

## Spec

`docs/design/core-agent-loop-v0.md`: core-owned open-loop turn engine
over injected provider/executor. Approval (schema first) before any
admission; EVE-12 dispatch→execute→settle per call; bounded per-turn
text (whole-chunk drop, `output-bound` marker); per-turn marker +
`commit`; cancel checkpoints with durable Unknown (EVE-17 pattern);
persistence-open-before-first-poll; replay-resumed numbering; quota
halt without admitting; journal as single source of truth for dense
sequencing; `wisp-loop` plugin provenance on markers; authorization
explicitly not containment.

## Implementation

- `crates/looplib` (new workspace member): `Provider` /
  `ProviderEvent` / `ToolExecutor` / `ExecutorCtx` (cancel handle) /
  `LoopConfig` / `AgentLoop::open,run,cancel,next_turn` /
  `RunOutcome` / `RunReport`. Composes `LockedSegmentWriter`,
  `ApprovalGate`, `ToolCatalog` unchanged.
- Debug-found fix during testing: core-built terminal frames consume
  writer-side sequences invisibly, so the loop reads its cursor live
  from `high_water()` instead of shadowing it; refused frames burn
  nothing. Debug-found fix 2: custom markers require journal plugin
  provenance → `LOOP_PLUGIN = "wisp-loop"` attribution.
- `crates/looplib/tests/loop.rs` (8 tests): multi-turn durable
  settlement (dense 1..=7, markers turn=1/2 completed); tool-error
  Failed-vs-Settled discriminants with turn continuation;
  denial+schema-reject journaling nothing; mid-call cancel to durable
  Unknown discriminant 2 + `cancelled` marker; cancel-before-run with
  zero provider polls and empty journal; restart (single-writer
  refusal, `next_turn()==2` pre-poll, markers 1/2, dense 1..=4);
  output-bound whole-chunk drop; quota halt with no admitted frames.

## Review disposition (`eve19-review.md`, BLOCKERS: none)

- P1 fixed: `settle_terminal` failure now checks `unknown_calls`
  (Unknown exactly when the admission contract holds it, loud halt
  otherwise), mirroring the dispatch arm. No deterministic trigger
  exists without an I/O-fault seam (open fds survive chmod; the
  terminal earmark always fits), so no fake regression was added;
  `mark_unknown` semantics stay covered by the EVE-12 admission
  suite, and all 8 loop tests still pass.
- P2 fixed: `max_turns` doc wording; quota asymmetry (text/marker
  quota failure returns `Err`, cannot honestly mark) documented in
  the spec. P2 accepted: `RunReport.outcome` stays `Option` (no
  outcome exists before a run); `settle_output` owner-bug drops count
  as Unknown (the effect ran with no durable record — honestly
  unknown).

Evidence: `docs/design/reviews/eve19-evidence/{gates.log,gates-traced.log,sha256.txt}`.
