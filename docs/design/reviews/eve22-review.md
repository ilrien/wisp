# EVE-22 M0 Gate Review

## 1. Gate plan honesty (`docs/design/m0-gate-v0.md`)

- Correct: Plan explicitly marks (f) startup-cancellation and (g) shutdown-drain as NEW with no prior coverage. Spot-checks confirm per-crate files exist: `wisp-loop/tests/loop.rs`, `wisp-core/tests/{recovery,journal,segments,quota,admission,resync,snapshots,spine}.rs`, `wisp-supervise/tests/supervise.rs`, `wisp-frontend/tests/host.rs`, `wisp-plugin-api/tests/{framing,registry}.rs`. Verified symbols: `journal.rs:216 write_flush_sync...poison_writer`, `admission.rs:232 journal_failure_marks_unknown...`, `resync.rs:280 lagging_reducer_matches...`.
- Partial: Read budget precluded exhaustive verification of every sub-claim in (a)(b)(c)(d)(e)(h)(i)(j)(k)(l) row text (e.g. `cancel.rs::ignored_cancel_escalates...` not grepped in `wisp-supervise/tests/`). No contradiction found; no gate claimed covered that is visibly absent.

## 2. CLI run path (`crates/cli/src/main.rs`, `tests/run.rs`)

- Correct: `ScriptedProvider::poll` defaults to `RunEnd`, `cancel(){}` matches `Provider` shape; `ScriptedExecutor` settles `tool/read` → `m0-demo-bytes`, else `Unavailable` — valid. Exit codes honest: `usage→2`, invalid session→2, `create/root/stage/activate/open/run/non-Completed/headless-open/replay-fail→1`. `run.rs` asserts `outcome=Some(Completed)`, `settled=1`, `replayed=5`, `high-water=5`, `call-settled`.
- Finding P2, weak-binary-check: `run_headless` replays but never fails on content — it only `println!("replayed=...")`. Replay-match is enforced by test stdout parsing, not by binary exit code. Matches plan wording but binary alone could exit 0 with wrong replay length.

## 3. Startup cancellation (`crates/supervise/tests/m0_startup.rs`)

- Correct: `hang-handshake → thread::park()` confirmed at `fixture-plugin.rs:85`. Test uses 300ms `handshake_deadline`, `max_restarts:0`, asserts `HandshakeTimeout` + `is_empty()`, then opens `LockedSegmentWriter`, appends seq-1, reopens and counts 1. Drop-before-reopen proves writer usable afterwards. No sleeps in test (grep: only doc comment).

## 4. Integration gate (`crates/m0/tests/gate.rs`)

- Correct — no sleeps (grep hit only line 6 comment). Drain orders genuinely differ: A = in-band `ctx.cancel()` → `Cancelled`; B = `max_turns=1` with doubled stream → `TurnLimit`, `turns_completed==1`, then resume → `Completed`, `next_turn()==3`. Both assert `assert_dense` + `high_water==len`.
- Correct — chain asserts all three stages: loop `Completed`/`settled==1`, headless `len==5`/`!truncated`, TUI `m0 gate run` + `custom: ` + `call-1/Done` + `TestBackend` renders transcript + `prompt`.
- Correct — quota proves stop (`QuotaExhausted` twice), replay (`assert_dense`), bounded growth (`<=len+5`, `quota_total<=budget`). Snapshot proves skip-before-I/O (`snapshots.rs:256-257` returns before `reserve/tmp`) + `!exists(snap-000005.snap)` + `len==5` dense.
- Finding P2, minor gaps: quota test omits `high_water==len` check that drain tests include; chain `len==5` and `snap-000005` filename are exact/brittle but correct for fixture.

## 5. Validation deltas (`docs/design/reviews/eve22-validation.md`)

- Correct — all three honest: Send reframing: `AgentLoop` holds `ApprovalGate` (`wisp-loop/src/lib.rs:171`), which holds `Option<Box<dyn Approver>>` (`approval.rs:411`) where `trait Approver: Debug` (`approval.rs:312`, no `Send`) → `!Send`, so cross-thread cancel reframed to turn-limit abandon is required. Quota one-more-turn: `lib.rs:355-359` emits `quota-halted` marker, so `bounded growth + refusal` assertion matches code. Call-id strip: `chat.rs:262-267` keys `set_tool` on `event.call`, comment at `:252` states lossy-opaque; asserting `call-1/Done` not tool name follows doctrine.

## BLOCKERS: none