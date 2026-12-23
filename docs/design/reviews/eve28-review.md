# EVE-28 Review — agent-policy interposition hooks

## Scope read
- `docs/design/policy-hooks-v0.md`, `docs/design/reviews/eve28-validation.md`
- `crates/hooks/{Cargo.toml,src/lib.rs,src/wire.rs,src/bin/fixture-hook.rs,tests/hooks.rs}`
- `crates/pluginapi/src/registry.rs` (`hook_class`), workspace `Cargo.toml`
- Spot-check `wisp-core`, `wisp-supervise/src`, `wisp-loop`, `wisp-plugin-api` for hook branches

## Correct (with evidence)
- **Workspace + registry seam minimal:** workspace `Cargo.toml` lists `crates/hooks`; `registry.rs:384-390` `hook_class(name)` is read-only owner→manifest lookup, no signature changes. `ContributionKind::Hook(HookClass)` routing (`registry.rs:295,311,338`) treats hooks as one index like tools/providers.
- **No hook branches elsewhere (case-insensitive grep):** `wisp-core`, `wisp-loop`, `wisp-supervise/src` return zero `hook` hits. `wisp-plugin-api` hits are pre-existing `Hook`/`hook_owner`/approval-hook prose plus the one allowed accessor. `wisp-loop` untouched.
- **(1) Dispatcher uses only allowed paths:** `wisp-hooks/src/lib.rs:265` `supervisor.call(...)`, `:465-466` `control_for(...).try_notify("hook/observe",...)`, `:200/:204` `hook_owner`/`hook_class`. No `spawn/kill/shutdown/reap/is_running` in `src/lib.rs` (only comments). `try_notify` (`wisp-supervise/src/lib.rs:354`) is `try_lock` + single frame write, never waits on reply.
- **(2) Permission fail-closed + short-circuit:** `lib.rs:327-370` — first deny / `Err(_)` / `parse` failure returns `Deny`, later indices never called. `call_hook (:260-286)` maps `CallFailure→Plugin`, `CallTimeout→Timeout`, other `Err→Transport`, each recorded. `Deny` → `HookExecutor (:529-534)` returns `ToolError::Failed("hook denied: ...")` without touching inner. Proven by `tests/hooks.rs:permission_order_and_short_circuit` (crasher `hook/calls==(0,0,0)` + `is_running`), `permission_deny_through_loop` (`calls_failed=1`, `ran==false`), `permission_timeout_and_crash_fail_closed` (`Timeout`+`Transport` deny).
- **(3) Advisory fail-open ordered:** `lib.rs:371-386,394-415,423-451` — `Err`/malformed `continue`, notes pushed in chain order via `self.note(index,..)`. Proven by `advisory_fail_open_and_notes` (`["first","third"]` with provenance, `Transport` recorded).
- **(4) Observers nonblocking:** `notify_observers (:457-471)` only `try_notify`, return ignored except `false→Transport`. Proven by `observers_never_block`: 2 events with `--blackhole` wedged yet dispatch returns; live `hook/observed==2`; direct `call` on blackhole times out proving wedged. Fixture `--blackhole (:260-266)` parks after handshake, never reads.
- **(5) Turn steering:** `lib.rs:581-607` — `TurnEnd→turn_no+=1→chain.turn`; `Continue` latches notes as `TextChunk`s delivered one-per-poll before next inner poll; `Stop→stopped=true→RunEnd` without inner poll; inner `RunEnd` passes through. Proven by `turn_steering_repeated_then_stop`: `steer:2:guide` → messages `[t1,guide,t2,guide,t3]`, `Completed`, `turns_completed==3`.
- **(6) Error-log bound:** `lib.rs:14,229-247` `MAX_HOOK_ERRORS=128`, `record()` caps + `dropped_errors+=1`. Proven by `hook_error_log_bounded` (300 faults → 128 kept + 172 dropped, `take_errors` drains).
- **(7) Wire strictness:** `wire.rs:291-318` `exact_keys_opt` rejects unknown/duplicate (bitmask)/missing; `parse_flat:89` duplicates fail by length; `parse_pre_reply:351-367` verdict enum + non-empty `reason` on deny; `parse_turn_reply:396-404` steer enum; `b64decode:37-71` rejects whitespace/bad padding/non-alphabet. Unit tests pin `verdict allow+dup`, `unknown key`, `empty reason`, `steer later`, extra keys.
- **(8) Fixture honesty:** `fixture-hook.rs:229` argv-only (`--pre=/--post=/--turn=/--blackhole`), no `env` reads, no `sleep` (grep clean); `hang→thread::park`, `die→exit(1)`, `garbage→not-json/truncated/[]`, `hook/observe→observed+=1` with `hook/observed`/`hook/calls` seams. Tests use real supervised subprocesses, no sleeps, bounded deadlines.

## Findings
- P2 (note only): permission-malformed fail-closed has no dedicated supervised e2e (only `garbage` mode + unit parse + code path `:361-367`); hang/crash/deny are e2e-proven. Suggest one `gate-garbage` permission test.
- P2 (note only): `advisory_fail_open_and_notes` asserts ordered pre-notes but post-path only asserts `is_empty()` on a dead-plugin chain; no ordered live post-note case.
- P2 (note only): `SteeringProvider` after `RunEnd` returns `TurnEnd` on further polls (`lib.rs:581-582`); unreachable in normal `run()` (loop stops at first `RunEnd`), and `cancel()` latching to `TurnEnd` is undocumented vs loop `Cancelled` handling. No test covers re-poll/cancel-after-stop.
- P2 (note only): sustained hot-loop + live-but-wedged observer could fill the OS pipe inside `try_notify`'s blocking `write_all` (`wisp-supervise/src/lib.rs:354`); current observer test does 2 events so pipe never fills. Pre-existing `try_notify` limit, not introduced by this diff; would need nonblocking stdin write in supervise if observers must survive hot loops with blackholes.

## BLOCKERS: none

## Merge verdict: OK with notes
- Implementation matches `policy-hooks-v0.md` on all 8 focus areas; change is confined to `wisp-hooks` + one additive `hook_class` accessor; tests are supervised, deterministic, and honest.