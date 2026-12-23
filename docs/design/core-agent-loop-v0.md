# Core agent loop v0 (`loop`)

Minimal core-owned turn engine. It orchestrates scripted provider
streams, tool dispatch through the existing approval and admission
contracts, bounded per-turn output, and durable per-turn settlement.
It invents no new durability, authorization, or concurrency primitive:
every guarantee below names the contract that already provides it.

## Non-goals

- No real model transport. The provider is a dependency-injected event
  source; production transports arrive later behind the same trait.
- No autonomous retry, planning, or prompt construction. v0 is an
  open-loop turn engine: it executes the scripted stream exactly once,
  in order, and settles what happened.
- No sandbox or containment claim. Tool effects run in the injected
  executor; authorization (EVE-18) is not containment.
- No history rewrite. Turns append; restart replays.

## Components

- `Provider` (injected): `poll(now_ms) -> ProviderEvent`,
  `cancel()`. Events: `TextChunk(Vec<u8>)`, `ToolCall{id, name,
  args}`, `TurnEnd`, `RunEnd`. `now_ms` comes from the caller's
  clock (tests: `ManualClock`); the loop never reads wall time.
- `ToolExecutor` (injected): `execute(ctx, name, args) ->
  Result<Vec<u8>, ToolError>` with `ctx.cancel()` available, so a
  tool can request cancellation. `ToolError::Failed(Vec<u8>)`
  (tool-reported) vs `ToolError::Unavailable(&'static str)`
  (host-side: binary missing, spawn refused) — both close the call
  as `Failed`; neither retries.
- `AgentLoop` (core): owns one `LockedSegmentWriter` (EVE-09/10),
  one `ApprovalGate` + `ToolCatalog` (EVE-18), the executor, and the
  provider. `LoopConfig { max_turns: u32, max_turn_bytes: u32,
  admission: AdmissionConfig }`.

## Turn lifecycle

1. Poll provider until `TurnEnd` / `RunEnd` / cancel / limit.
2. `TextChunk`: append as `Message` frame while the turn's text
   total stays within `max_turn_bytes`; the first chunk that would
   cross the bound ends the turn as `OutputBound` (chunk dropped,
   nothing partially journaled for it).
3. `ToolCall`: approval `check` (schema first, EVE-18) BEFORE any
   admission. Denied/unknown/schema-rejected calls journal nothing;
   the denial lives in the approval audit log and the turn's report.
   Approved calls follow EVE-12 exactly: `admit_call` (branch =
   loop branch, intent worst-case = frame bytes) →
   `dispatch_intent` → executor → `settle_output` (oversize output
   fails closed via `fail_call`) → `settle_terminal(Settled)`; an
   executor error closes via `fail_call(Failed)`.
4. Turn end: journal one `Custom` frame, schema
   `eve/loop-turn-v0`, payload `turn=<N> outcome=<o> parent=<p>`
   where `o` is
   `completed | output-bound | cancelled | quota-halted` and `<p>` is
   the journal sequence of the marker the turn descends from (`root`
   for a turn that descends from nothing), then
   `commit()` (group-commit fsync, EVE-08). Markers carry
   `plugin: loop` provenance — the journal requires provenance
   on custom entries, and this names the core loop as the producer
   for forensics (no sandbox claimed, nothing granted).
   `TurnEnd` with no new facts still journals its marker so restart
   numbering cannot slip. The parent pointer is what makes the turns a
   tree, and a branch is that tree: see
   `docs/design/session-branch-v0.md`.

## Cancellation

`AgentLoop::cancel()` sets a flag the executor can also set via
`ctx`. Checkpoints: before every provider poll, before dispatch,
after the executor returns. Cancelling with an admitted call in
flight runs `abandon_unknown` + `settle_unknown(b"cancelled")`
(EVE-17 pattern, in-process): the journal gains a durable Unknown
terminal, never a phantom success. Cancelling with nothing admitted
journals only the `cancelled` turn marker. Cancel-before-run polls
the provider zero times. `cancel()` is idempotent.

## Restart and initialization order

- The writer is opened (created or recovered, EVE-09) in
  `AgentLoop::open`, before the provider is ever polled. A second
  opener on the same directory fails loudly on the session lock
  (EVE-09 single-writer); the loop adds no second lock.
- `run()` replays the journal before the first poll: it counts
  `eve/loop-turn-v0` markers to resume numbering (no duplicate turn
  numbers) and relies on the writer's open-time unknown
  reconciliation (EVE-12) for crash-orphaned intents. Replay takes a
  read-only visitor and never re-dispatches (EVE-12). Dense
  sequencing is read live from the writer's high-water mark — the
  journal is the single source of truth, so core-built terminal
  frames (which consume sequences inside the admission contract)
  can never slip the loop's cursor, and a refused frame burns no
  sequence number.
- Crash between commit and marker is impossible by construction:
  the marker is part of the committed turn. A crash before commit
  loses at most the uncommitted turn tail (Strict mode acknowledges
  only `commit`).

## Quota exhaustion

`admit_call` refusing with `QuotaExceeded` ends the run with
`RunOutcome::QuotaExhausted`: no new turns start, already-admitted
calls settle within their reservations first, and the journal stays
readable (EVE-11/12). The refused call journals nothing. Quota
failure while journaling turn text or markers (after admission
succeeded) is NOT a graceful halt: `run` returns `Err`, because a
run that cannot afford its marker cannot honestly mark. Committed
facts stay replayable; uncommitted tails follow the crash rule.

## Run report

`run()` returns a `RunReport { turns_completed, outcome,
calls_settled, calls_failed, calls_unknown, calls_denied }` where
`outcome` is `Completed | Cancelled | TurnLimit | QuotaExhausted |
Failed`. Counts are loop-observed (journaled facts plus
approval-log denials); the journal remains the authority on what is
durable.

`Failed` is a provider-side failure: a driver that dies
(transport, plugin error, stalled) ends its stream, and the loop
journals that turn `failed` rather than `Completed` and ends the
run as `Failed`. An in-process provider event is not silent text
polling — `TurnFailed` is the failure the driver yields instead of
the fake `TurnEnd` a failure used to be journaled as.
