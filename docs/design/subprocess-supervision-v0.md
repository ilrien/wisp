# Subprocess supervision v0 — owned child lifetimes (EVE-16)

The supervisor spawns plugin executables, drives the EVE-06 handshake
over their stdio, issues sequential calls with deadlines, and owns every
child lifetime: unexpected death, malformed output, or a missed deadline
kills, reaps, and unregisters the child while the host stays usable.
Crash, hang, malformed-output, and shutdown fixtures prove host
responsiveness (`crash_reports_status_and_host_survives`,
`stalled_startup_is_dropped_and_writer_reopens`,
`cooperative_plugin_drains_through_cancel`,
`ignored_cancel_escalates_to_bounded_kill_and_durable_unknown`). This is **not a sandbox** (see Ambient authority).

## Activation is explicit

- `spawn` takes an **absolute executable path** plus argv. Relative
  programs are refused before any process exists: the host never
  searches `PATH`, so activation cannot resolve to a surprise binary.
- Spawn wires piped stdin/stdout/stderr, writes one handshake request,
  and reads exactly one frame back within `handshake_deadline`.
  Anything else (timeout, EOF/exit, rejection, malformed bytes) kills
  and reaps the child and returns a provenanced error. No half-open
  child is ever registered
  (`hang_hits_handshake_deadline`, `activation_is_explicit_and_roundtrip_echoes`).
- One child per plugin id. A second spawn for a running id is
  `AlreadyRunning`, not a replacement: replacement would orphan the
  first child's lifetime.

## Calls are sequential with deadlines

- v0 issues one outstanding call per child (`&mut self` enforces it).
  Each call carries a caller deadline; the pump loop ignores advisory
  events and returns only the correlated response id. A response for an
  unknown id, a missed deadline, EOF, or a decoder fault kills, reaps,
  and unregisters the child with its bounded stderr tail attached
  (`hang_call_hits_deadline_and_kills`, `malformed_output_kills_and_reports`,
  `call_write_obeys_deadline_when_child_stops_draining_stdin`).
  One decoder answer is not a supervision failure: an error frame
  that the frozen token rule refuses is decoded to its id and code
  and settles its call as a per-call failure, so the connection
  survives a message one rule too long or with one bad character
  (`an_invalid_error_frame_settles_one_call_and_the_child_survives`);
  every other decoder fault still kills, reaps, and unregisters,
  and so does an invalid error frame before the handshake settles.
- Success bytes are charged to a per-call `CallOutputBudget` (64 KiB).
  Over-limit output kills the child and fails the call: truncation
  would be a silent lie, and the connection is no longer trustworthy
  (`oversize_reply_kills_without_truncation`).
- Plugin error responses (`CallFailed` with code/message) are ordinary
  outcomes, not supervision failures: the child stays registered, and
  answers the next call
  (`a_plugin_error_is_an_outcome_and_the_child_stays_registered`, driven
  by a fixture plugin that fails its first call and then stays alive: a
  refused tool call must not tear down the session's plugin, which is
  what routing it through the fatal kill-reap-remove path would do).

## The wait yields

- A call's response wait does not park on the whole deadline. It polls
  in short slices (80 ms, the cadence the provider's own read yields
  at) and hands the turn back to the caller on every slice that finds
  nothing, so the caller keeps its frame and its keyboard while the
  child is quiet. A call that held the turn for its whole deadline
  left the operator watching a frame that never moved
  (`a_silent_child_hands_the_turn_back_before_the_deadline`).
- The deadline and the caller's stop both stay in that wait's own
  loop. The deadline is the same deadline the call was given: the
  slice never sleeps past it, and a call that is not answered still
  ends as `CallTimeout` at the deadline it was promised
  (`hang_call_hits_deadline_and_kills`).
- A stop pressed while the call waits for its response is a cancel, not
  the timeout it raced with: the wait asks the caller on every poll, and
  a true answer ends the call as `CallCancelled` — before the deadline,
  and before the child answers
  (`a_running_call_is_cancelled_before_it_ends`). The child is killed,
  reaped, and unregistered with it, exactly as a timeout does: the
  call's effects are unknown, and the difference between the two
  outcomes is who stopped it, not what is true about the work.
- The caller that stops a call is the surface: it repaints and reads
  the keyboard between polls, and it reports whether the operator
  asked to stop. The wait is the only thing that has to change for a
  running call to be stoppable at all — a surface that cannot ask is
  a surface that cannot stop (`ChatSession::live_call_hook`,
  `crates/cli/src/session.rs`).
- A call that answers is not disturbed by the yield: the response is
  correlated and returned as before
  (`a_child_that_answers_is_not_disturbed_by_the_yield`).

## Bounded pipes

- Stdout parses through the production `FrameDecoder`: the 1 MiB wire
  cap bounds the pump buffer, and any framing fault poisons that
  connection only.
- Stderr drains on its own thread into a last-N-bytes ring
  (`stderr_cap_bytes`, default 64 KiB) with a truncation flag, so a
  flooding child cannot grow the host. The tail rides along on fatal
  errors for diagnosis (`stderr_flood_stays_bounded_on_a_live_child`).
  **Keeping the *last* N, and the flag's exact edge, were both
  unasserted**: that fixture floods 1 MiB of a single repeated byte
  into a 4 KiB ring, so a first-N ring produces identical output, and
  it overrides the cap, so the 64 KiB default was never exercised.
  `the_stderr_ring_keeps_the_tail_and_flags_truncation_only_when_bytes_are_dropped`
  pins both using a counting payload, at the documented default: the
  cap is inclusive (exactly 65536 bytes keeps everything and leaves
  `truncated` false), one byte more sets the flag and drops from the
  front, and four caps in still yield the newest 65536 bytes. A
  first-N ring fails it while `stderr_flood_stays_bounded_on_a_live_child`
  still passes — that is the gap it closes.
  **`stderr_tail` is a snapshot, not a barrier.** The drain thread
  updates the ring asynchronously, so a caller can read it before
  every byte the child wrote has landed — the fixture above waits for
  the expected length precisely because of this, and an earlier
  version that read the tail the instant a correlated call returned
  flaked once under host load with an empty tail. A caller that needs
  the complete tail must poll for it; one that reads once may see a
  prefix. Polling is only sound because of two properties of the ring,
  both asserted by
  `the_stderr_ring_only_grows_and_its_truncation_flag_is_sticky`: a
  snapshot's **length never shrinks**, so a poller waiting for N bytes
  cannot be overtaken, and the **truncation flag is sticky**, so an
  in-between snapshot never leaves a caller believing nothing was
  dropped. Both are pure ring arithmetic, unit-tested with no child
  and no deadline.
- The frame channel holds at most 16 frames: a chatty child backs up on
  its own full pipe (natural backpressure), never on host memory.
  **What is test-asserted is the backpressure, not the number 16.**
  `a_burst_of_frames_pressures_the_child_and_never_the_host` has a
  child emit 8, 64, and 512 notification frames while the host reads
  nothing, then calls: every call completes. The alternative
  implementation — `try_send`, dropping frames when the channel is
  full — passes at 8 and **times out at 64 and 512**, because the
  dropped frame is the child's *response*, so this is data loss rather
  than backpressure. The bound itself is structural: `pump_stdout`
  takes a `SyncSender`, so replacing the bounded channel with an
  unbounded one does not compile. Reducing the bound to 1 still passes,
  which is why the doc's 16 is documentation rather than a fixture.

## Restarts are bounded

`spawn_supervised` retries spawn-plus-handshake at most `max_restarts`
times, waiting `min(base * 2^attempt, restart_max)` between attempts.
**The cap is applied last, so it wins even at attempt 0 whenever
`restart_max` is below `base`** — this doc previously wrote the policy
as "`base * 2^attempt` capped at `restart_max`", which reads as though
attempt 0 always waits `base`. With `base = 1s, restart_max = 100ms`
every attempt waits 100 ms, first retry included, so the arithmetic a
reader would do by hand does not match the code. The overflow edges
saturate the same way: a `Duration::checked_mul` that would wrap and
the `attempt >= 32` shift guard both end at the cap
(`the_backoff_cap_beats_the_base_even_at_attempt_zero`).
The policy is pure and unit-tested without sleeping:
`backoff_doubles_and_caps`, `backoff_zero_base_stays_zero`, and
`backoff_never_wraps_on_huge_attempts`. Exhaustion
returns `RestartBudgetExhausted` with the attempt count and the last
error (`restart_budget_exhausts_deterministically`). Calls never auto-restart: redelivery is a caller decision with
journal semantics (EVE-12), not a supervision reflex.

## Shutdown owns the lifetime

- `shutdown_plugin` is idempotent: unknown ids report `was_running:
  false`. **The rest of that record is a complete negative, not a
  partial success** — `graceful: false`, `status: None`,
  `killed: false`, and `reaped: false`, so `reaped` never claims a reap
  that did not happen
  (`shutting_down_an_unregistered_plugin_reports_nothing_happened`;
  the other two fixtures below check `was_running` alone). Otherwise it
  closes stdin, waits up to `shutdown_grace` for a
  clean exit (polled `try_wait`; production-only pacing, no test
  timing depends on it), then kills and reaps. The report states
  `graceful`, the exit status when known, whether kill was used, and
  that the child was reaped
  (`shutdown_reaps_cooperative_and_kills_stubborn`, with the
  process-group assertion in
  `shutdown_kills_the_plugins_whole_process_group`).
- `shutdown_all` tears down a whole session; `Drop` kills any remainder
  best-effort. Only explicit shutdown reaps: prefer it in tests and
  session teardown so no zombie is left for init.
- Every fatal path (deadline, malformed, unexpected exit) performs the
  same kill–reap–remove sequence, so the registry never holds a dead
  child and a dead child never holds a pipe thread: pump threads exit
  on the EOF that follows the kill.
- Exit statuses come from a blocking reap wherever death is already
  evidenced (EOF or EPIPE on the child's pipes), never from a
  non-blocking probe: file descriptors close before the zombie
  transition, so a probe can report "alive" for a child with no
  status yet. The reap's kill fallback also covers hostile live
  children that closed their pipes; `None` then honestly means
  signaled.

## Provenance

Every error leads with the plugin id, then the phase (handshake/call),
the call id where relevant, the deadline or exit status, and the
bounded stderr tail on fatal paths. `SuperviseError::stage()` reports
the stopping phase as `handshake`, `call`, or `restart` and
`SuperviseError::variant()` pins the stable variant name
(`stderr_tail_display_is_bounded_flattened_and_last_n`,
`restart_budget_names_the_restart_stage_and_member`). `Display` renders
this in one line for log attribution (`errors_lead_with_plugin_id`) and
appends the newest at most 512 bytes of the captured stderr ring as a
flattened `(stderr tail: …)` note; the ring itself remains bounded by
`stderr_cap_bytes` (64 KiB default). Transport heads built by
`providerhost` use the same `Display` plus variant tag, and the CLI
wraps supervision failures as `local plugin "<member>" stage=<stage>:
…` for member and lifecycle-stage attribution.

## Ambient authority (not a sandbox)

The supervisor makes **no sandbox claim**. A spawned child inherits the
host's environment variables, working directory, file descriptors, and
user id; CPU and memory inside the child are unbounded (caps bound host
pipes, not child allocation); termination is best-effort kill. Future
hardening (env scrubbing, rlimits, namespaces) layers on this explicit
ownership without changing the API shape. Anything that calls this a
sandbox is wrong.
