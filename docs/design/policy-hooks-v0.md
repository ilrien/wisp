# Agent-policy interposition hooks (v0)

## Claim

Policy hooks steer the agent loop through the SAME external
plugin lifecycle as every tool/provider plugin — supervised
spawn, handshake, framed `call`, `eve/cancel` notify, death
reaping — and the SAME public host contracts (`ToolExecutor`,
`Provider`, `Supervisor::call`, `Registry::hook_owner`).
No hook-specific branch exists in `core`,
`supervise`, `pluginapi` (one additive read-only
accessor excepted), or `loop` (untouched).

Interposition is decorator-only: `HookExecutor<E>`
implements `ToolExecutor` (pre/post tool), `SteeringProvider<P>`
implements `Provider` (turn-boundary steering). The loop is
never modified; hook semantics (ordering, fail-closed/open,
timeouts, error log) live entirely in the new `hooks`
crate. Rationale: EVE-27 proved core-agnostic drivers keep
the audit surface in one crate; hooks follow the same
doctrine.

## Hook classes (failure semantics, host-enforced)

- `Permission` (pre-tool only): verdict allow/deny. ANY hook
  failure — deny, timeout, transport death, `CallFailure`,
  malformed reply — denies the call (fail-CLOSED). Denial
  returns `ToolError::Failed(b"hook denied: <reason>")` from
  the decorator, so the journal shape is identical to a
  failing tool (intent admitted, `fail_call` with reason).
  The tool NEVER runs on deny.
- `Advisory` (pre/post tool, turn boundary, session lifecycle):
  may attach a note. ANY hook failure is ignored except for the
  error log (fail-OPEN): the run proceeds as if the hook allowed.
- `Observer` (post tool, turn boundary, session lifecycle):
  fire-and-forget `try_notify("hook/observe", …)` on the shared
  stdin pipe — dispatch NEVER waits (nonblocking by construction).
  Only a notify-enqueue failure is recorded; delivery is best-effort.

Class is authoritative from the registry: chain build reads
`Registry::hook_owner` (owner) plus new additive
`Registry::hook_class` (class) and refuses on unknown names
or caller-declared/registered class mismatch — before any
spawn or call.

## Wire contract (public, versioned by method names)

- Registration: `ContributionKind::Hook(class)` under a name;
  the chain resolves owners in caller-specified order
  (deterministic; order is the chain).
- `hook/pre_tool` with strict params
  `{"tool":s,"args":"<base64>"}` → exactly
  `{"verdict":"allow"|"deny","reason"?:s,"note"?:s}`
  (exact-keys; `reason` required on deny, `note` optional
  advisory text).
- `hook/post_tool` with
  `{"tool":s,"ok":u,"output":"<base64>"}` (`ok`: 1/0) →
  exactly `{"note"?:s}`.
  Both sides are pinned byte-for-byte, request and reply
  (`post_tool_and_turn_wire_shapes_are_exact_on_both_sides`). `ok` is a
  *number* `1`/`0`, not `true`/`false` — a shape that invites tidying
  and that no protocol-level check would object to, while every v0 hook
  parsing it would. The reply parsers accept a known key set and refuse
  anything else, so a hook cannot smuggle a field past a host that
  dispatches on what it understands.
- `hook/turn` with `{"turn":u,"outcome":s}` →
  exactly `{"steer":"continue"|"stop","note"?:s}`.
- `hook/observe` EVENT (no reply):
  `{"point":s,"tool"?:s,"turn"?:u,"note"?:s}` for the
  existing tool/turn observations. Session lifecycle observations
  use the same notification method with a flat body containing
  `{"event":s,"session":s,...}`. The v0 event names are
  `session_started`, `turn_started`, `tool_completed`,
  `turn_completed`, `task_completed`, and `session_finished`.
  The enumeration is the contract, and every name is asserted exactly as
  spelled, encoder to parser, with the name leading the frame
  (`the_six_v0_session_event_names_are_exactly_as_documented`). These
  cross to plugins written against a frozen v0 protocol, so a rename is
  an ABI break that surfaces as a hook silently no longer firing rather
  than as an error. `parse_session_event_name` deliberately has no
  allowlist — it returns whatever it was given — so this test is the
  only thing holding the set closed;
  task results are represented by bounded `bytes` metadata, not
  copied into a hook frame. The frame's exact key set is asserted, so a
  future payload field cannot appear by accident
  (`a_task_completion_frame_carries_a_count_and_no_result_payload`).
  This is worth pinning because the likely change is not a leak but a
  feature — giving hooks a few hundred bytes of output "for progress
  reporting" — which would hand every hook in the chain a slice of task
  output with nothing else objecting. The optional `error` is the one
  field that legitimately carries host text, and it is bounded
  separately.
- `hook/session` call for advisory lifecycle hooks: the same
  session body and the existing optional `{"note":s}` reply shape;
  failures are fail-open. Permission hooks are never invoked for
  lifecycle facts.
- `hook/observed` call (fixture test seam only) →
  `{"count":u}`.

## Dispatcher semantics (`HookChain`)

- `pre_tool(tool, args)`: permission hooks in order; first
  deny (or first hook failure) short-circuits — later hooks
  are NOT called — and the call is refused. Advisory pre
  hooks run in order after all permissions allow; notes
  accumulate in chain order. Returns `PreDecision::Allow(notes)`
  or `Deny(reason)`. *(This corrects an earlier draft, which said
  `PreVerdict` — that is the wire-side parsed reply shape in
  `wire.rs`, not the type `HookChain::pre_tool` hands back.)*
- `post_tool(tool, ok, output)`: advisory hooks in order
  (fail-open each); then observers are notified (never
  waited). Notes accumulate in chain order. A session-bound
  `HookExecutor` additionally projects `tool_completed`.
- `turn(turn_no, outcome)`: advisory turn hooks in order;
  first `stop` wins (later hooks still run? NO — first stop
  short-circuits like deny, documented —
  `the_first_turn_hook_to_stop_short_circuits_the_rest`, driven with a
  stopper followed by a hook that would have spoken; a chain that ran
  both would answer `Continue` carrying that note, so the two behaviours
  cannot produce the same observation); `continue` notes
  accumulate in chain order. Hook failure → treated as
  `continue` without note + recorded. Returns
  `Steer::Continue(notes)` or `Steer::Stop`. A session-bound
  `SteeringProvider` additionally projects `turn_completed`.
- Timeouts: per-hook `hook_deadline` (`Supervisor::call`
  enforces). Zero means "observe-only chain refuses to
  build with permission hooks" — a permission hook without a
  deadline cannot fail closed on hangs, so build refuses
  (`HookConfig::hook_deadline == 0` + any permission hook =
  `ConfigError`).
- Error log: every failure records `HookError{name, point,
  kind}` where kind ∈ `Denied | Timeout | Transport |
  Plugin | Malformed`. Bounded: first `MAX_HOOK_ERRORS`
  (128) kept, overflow counted in `dropped_errors`.
  Accessors: `errors()`, `take_errors()`, `dropped_errors()`.
- `SteeringProvider`: wraps `P: Provider`. Sees `TurnEnd`
  from the inner provider → runs `chain.turn()` → latches
  steering. Next poll: pending `continue` notes deliver as
  `TextChunk`s first (one per poll), then inner polling
  resumes. `Stop` → next poll returns `RunEnd` WITHOUT
  polling the inner provider (stream ends; drained `TurnEnd`
  after). Inner `RunEnd` passes through (turn hooks do NOT
  run on a provider-ended run — the run is already over).
  `cancel()` forwards to inner and latches drained
  (`cancelling_the_steering_provider_forwards_once_and_never_polls_inner_again`).
  "Drained" means the wrapper owes the loop a turn boundary and then owes
  it nothing else: every later poll replays that boundary rather than
  resuming the stream, and the inner provider is never polled again.
  Asserting the drain by counting inner polls is what separates "the
  wrapper latched" from "the inner happened to stop" — the observable
  result is identical, so the count is the only thing that can tell
  them apart. Forwarding matters separately: without it a supervisor
  cancel never reaches the provider actually making the call, and the
  plugin keeps streaming against a decision the host believes it made.
- `HookExecutor`: wraps `E: ToolExecutor`. `execute()` runs
  `chain.pre_tool`; on `Deny` returns `ToolError::Failed`
  WITHOUT touching inner; else runs inner, then
  `chain.post_tool` (advisory + observers), returning the
  inner result unchanged (post hooks never mutate results —
  `post_tool_hooks_observe_but_do_not_rewrite_the_executor_result`).
  That value is what the loop records and what the model subsequently
  reads, so a hook able to influence it could alter another tool's
  result, including one belonging to a different plugin, without any
  error and without touching the call that produced it. The inner error
  passes through equally untouched.
- `SessionRuntime`: owns the session-bound chain and task manager;
  it emits start/turn-start/task-complete/finish boundaries and
  refuses a terminal finish while owned tasks remain. See
  `docs/design/hooks-tasks-v0.md` for the full lifecycle contract.

## The six fixture groups (`tests/hooks.rs`, supervised)

1. `permission_order_and_short_circuit`: allow-A → deny-B →
   (crasher-C never called: still alive after) → tool never
   runs; journal holds intent + `fail_call("hook denied…")`;
   error log holds B's `Denied`.
2. `advisory_fail_open_and_notes`: advisory pre hooks attach
   ordered notes; a dying advisory mid-chain is skipped with
   a recorded `Transport` error; the tool still runs and
   settles; post notes ordered.
3. `permission_timeout_and_crash_fail_closed`: hanging hook
   (short deadline) and dying hook both deny; tool never
   runs; error log holds `Timeout` + `Transport`.
4. `observers_never_block`: slow (hanging-call) observer
   plugin still receives the event (polled via
   `hook/observed` count) while dispatch settles promptly;
   notify-enqueue path never awaits a reply.
5. `turn_steering_repeated_then_stop`: turn hook steers
   `continue`+note for 2 boundaries then `stop`; journal
   shows interleaved notes; run ends `Completed` (not
   `TurnLimit`); hook invoked exactly 3 times.
6. `hook_error_log_bounded`: failing advisory on a hot loop
   records at most `MAX_HOOK_ERRORS` with the overflow
   counted, never unbounded growth.

Plus `src/wire.rs` unit tests for the strict shapes
(exact-keys, verdict/steer enums, base64 payloads).

## Non-goals

- No full third-party driver replacement: hooks advise,
  permit, observe, and steer turns only. They cannot replace
  the provider stream, rewrite tool args/results, or journal
  directly (post hooks never mutate results; notes are
  provider-stream text, journaled as ordinary messages).
- No `https`, no retries, no cross-hook shared state: each
  hook call is independent; ordering is the only coupling.
- No journal writes from hooks: the error log is in-memory
  (host's responsibility to export); journal evidence is the
  ordinary tool/turn records plus steered note messages.
