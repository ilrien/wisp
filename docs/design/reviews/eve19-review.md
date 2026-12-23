# EVE-19 Review — core agent loop v0

Authority: READ ONLY. Zero execution performed; no tests/clippy run. Evidence from read-only inspection only.

## 1. Objective verdicts

- Scripted streams: PASS. `Provider::poll(now_ms)/cancel` (`lib.rs:60-63`), loop never reads wall time, `run(clock_ms)` threads caller clock (`lib.rs:248,265`). `ScriptedProvider` queue in `tests/loop.rs:125-149` proves determinism.
- Tool dispatch via approval→admission→executor→settlement: PASS. `dispatch_call` order `gate.check` (`lib.rs:380`) → `cancelled` (`lib.rs:383`) → `admit_call` (`lib.rs:389`) → `dispatch_intent` (`lib.rs:402`) → `execute` → `settle_output/fail_call/settle_terminal` (`lib.rs:422-457`). Approval before admission; reserve before effect.
- Bounded output: PASS. Per-turn `text_bytes` vs `max_turn_bytes`, whole-chunk drop + `OutputBound` marker (`lib.rs:267-280`); tool output pre-checked vs `admission.max_output_bytes` → `fail_call` (`lib.rs:418-424`). Covered by `output_bound_drops_chunk_whole_and_closes_turn` (`tests/loop.rs:579`).
- Durable settlement: PASS. Every turn ends marker + `commit()` (`lib.rs:335-350`); calls settle inline (`Settled/Failed/Unknown`). Multi-turn dense `1..7` + markers asserted (`tests/loop.rs:283-331`).
- Multi-turn deterministic: PASS (`tests/loop.rs:283`).
- Tool-error: PASS. `Failed`→`fail_call`, turn continues, discriminants `1,0` asserted (`tests/loop.rs:333-383`, `lib.rs:444-454`).
- Cancellation: PASS. Pre-run zero-poll + idempotent (`lib.rs:255-257`, `tests/loop.rs:471-496`); mid-call `abandon_unknown+settle_unknown(b"cancelled")` + `provider.cancel()` (`lib.rs:469-478`), durable `Unknown(2)` + `cancelled` marker asserted (`tests/loop.rs:427-469`). Checkpoints before poll (`lib.rs:260`), before admission (`lib.rs:383`), after admit (`lib.rs:399`), after exec (`lib.rs:413`).
- Restart + init order: PASS. `open` create/recover → `count_turn_markers` replay → `high_water` parent (`lib.rs:194-227`, `lib.rs:214`, `lib.rs:581-595`), never polls before open. `next_turn()==2` after limit, second opener `is_err`, dense `1..4` across restart (`tests/loop.rs:498-577`).
- Composed contracts unchanged:
  - EVE-09 single-writer: PASS. Delegates to `LockedSegmentWriter`, no second lock; second-open refusal tested (`tests/loop.rs:529-543`).
  - EVE-12 admit→dispatch→settle/fail, no replay re-dispatch: PASS. Read-only visitor (`lib.rs:581-595`), crash orphans via writer open-time reconcile; `unknown_calls` check on `dispatch_intent` failure (`lib.rs:402-407`).
  - EVE-18 schema-before-policy, denials journal nothing: PASS. Single `gate.check` (which itself does unknown→schema→policy); `Denied` returns before `admit` (`lib.rs:380-382`); `denied_and_schema_rejected` asserts 1 marker, 0 intents (`tests/loop.rs:385-425`).
  - EVE-11 reserve-before-effect: PASS. `admit_call(intent=len, admission)` before `dispatch_intent`/executor; `QuotaExceeded`→`QuotaExhausted`, refused journals nothing (`lib.rs:389-398`, `lib.rs:288-297`, `tests/loop.rs:625-670`).
- Architecture invariants: PASS. Docs state authorization≠containment (`lib.rs:1-9`, `lib.rs:30-32`, `lib.rs:536`); no sandbox/containment copy. Ask headless fail-closed inherited from `ApprovalGate::new` without approver.
- MSRV/clippy/deps: PASS by inspection (not executed). `wisp-loop/Cargo.toml` only `wisp-core+wisp-plugin-api` path deps; `Cargo.toml:9` member present; `rust-version.workspace=true` (1.75); code uses `is_some_and/split_once/saturating_add` (≥1.70) compatible; `#[allow(clippy::too_many_arguments)]` + manual `Debug` present. Must still run `cargo test -p wisp-loop` + `clippy -D warnings` (supervisor action).

## 2. Spec-vs-implementation mismatches (non-blocking)

- `LoopConfig::max_turns` doc (`lib.rs:97-98`): "(max+1)-st TurnEnd stops" misdescribes code. Code stops immediately after max-th turn via `more_turns` (`lib.rs:327-329` + `308-313,270-275`). Behavior matches test (`max=1`→1 turn+`TurnLimit`); fix comment only. P2.
- `RunReport.outcome: Option<RunOutcome>` (`lib.rs:126`) vs spec `RunReport { turns_completed, outcome, ... }` (non-optional). Always `Some` on `Ok` paths; tests assert `Some`. Cosmetic. P2.
- `settle_terminal` failure (`lib.rs:431-436`) maps to `DispatchHalt::Writer` unconditionally, while `dispatch_call` docs promise "Unknown exactly when admission holds unknown". `SegmentSet::settle_terminal` marks Unknown before Err, so a journal failure here aborts `run` with `Err` instead of counting `Unknown` (contrast `dispatch_intent` path `lib.rs:402-407` which checks `unknown_calls`). Journal stays safe (unknown trace + reopen reconcile); only report/continuation differs, unhit by 8 tests. P1 (rare failure path).
- `settle_output` `Err(_)=>Unknown` (`lib.rs:440`) does not distinguish owner-bug `drop_call` (no unknown held) from journal-failure unknown. Eventual reconcile fixes durability; immediate count may claim durable Unknown early. P2.
- Normal text/marker `QuotaExceeded` (`append_frame/append_custom` via `?`, `end_turn` `lib.rs:342-343`) returns `Err`, not `RunOutcome::QuotaExhausted`; graceful `quota-halted` path exists only for admit refusal (`lib.rs:353-366`). Spec only defines admit-quota halt, so not a violation, but document the asymmetry. P2.

## 3. Soundness (checked, no issue)

- Fail-open: none. All `gate.check` errs → `Denied`, no journal, no dispatch.
- Lost settlement: none in covered paths. Inline settle; oversize→`fail_call`; exec-err→`fail_call`→`Unknown` on journal fail; cancel→`abandon+settle_unknown`. Panic mid-call leaves intent durable → reopen Unknown reconcile.
- Gaps: none. `peek_sequence` live from `high_water` (`lib.rs:485-492`) + `sync_parent` after each mutation (`lib.rs:496-498`); refused frame burns nothing (writer validates before I/O); tests assert dense.
- Cancel races: none (single-threaded `&mut run`, flag + `ExecutorCtx` shared `Arc<AtomicBool>`).
- Quota bypass: none. No executor call before successful `admit_call`.
- Marker forgery by scripted text: none. Counting requires `Custom` kind + `eve/loop-turn-v0\n` + parse (`lib.rs:581-607`); `TextChunk`/tool output journal as `Message`, intents as `CallAdmitted`, terminals as `CallSettled`. Scripted bytes cannot elect `Custom`.

## 4. Limits

Read-only: did not run tests, clippy, or MSRV build. Supervisor must run `cargo test -p wisp-loop` and `cargo clippy -p wisp-loop -- -D warnings`.

```
BLOCKERS: none
```