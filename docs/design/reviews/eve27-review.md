# EVE-27 review — provider-over-subprocess conformance (round 1)

Scope read: `docs/design/provider-subprocess-v0.md`, `docs/design/reviews/eve27-validation.md`,
`crates/provider-host/{Cargo.toml,src/lib.rs,src/wire.rs,src/bin/fixture-provider.rs,tests/conformance.rs}`,
spot-checks in `wisp-core`, `wisp-supervise`, `wisp-plugin-api`, `wisp-loop`, workspace `Cargo.toml`.
Read-only; no tests or git commands run.

## BLOCKERS

NONE — no P0 found. The notes below are P1/P2 and do not block merge on correctness grounds,
but P1-1 through P1-4 should be answered (fix or documented wont-fix) before the driver is
relied on past single-turn conformance.

## Review

### Correct (with evidence)

- **Driver uses only public paths.** `src/lib.rs` touches the supervised world at exactly three
  seams: `registry.provider_owner` (`src/lib.rs:172`), `supervisor.call` for `provider/poll`
  (`src/lib.rs:228`) and `provider/cancel` (`src/lib.rs:318`), and
  `supervisor.control_for` → `ChildControl::try_notify` (`src/lib.rs:315-316`).
  A grep over `crates/provider-host` for `supervisor\.|registry\.|control_for|try_notify|\.call\(`
  returns only those sites in `src/` (test-only `supervisor.call`/`is_running`/`shutdown_all`
  live in `tests/conformance.rs`). Imports are public types only
  (`eve_core::ids::PluginId`, `eve_loop::{Provider, ProviderEvent}`,
  `eve_plugin_api::registry::Registry`, `eve_supervise::Supervisor`).
  `Cargo.toml` depends only on `wisp-core`, `wisp-loop`, `wisp-supervise`, `wisp-plugin-api` —
  notably not on `wisp-provider`.
- **No provider-specific branches in the four untouched crates (spot-check).**
  `wisp-core/src/lib.rs:4` states the boundary invariant explicitly. Grep for
  `provider|subprocess` in `wisp-core/src` returns only that comment; in `wisp-supervise/src`
  only the generic `subprocess-supervision-v0.md` doc link and test fixture name; in
  `wisp-loop/src` only the pre-existing generic `Provider` trait / `provider: P` plumbing
  (`wisp-loop/src/lib.rs:38-55,166-266,485`); in `wisp-plugin-api/src` zero hits for
  `provider/poll|provider/cancel|SubprocessProvider|fixture-provider`.
  `Registry::provider_owner` (`wisp-plugin-api/src/registry.rs:370`) and
  `ContributionKind::Provider` are the pre-existing generic contribution index, not a new
  provider-subprocess branch. Workspace membership is present (`Cargo.toml:17`
  `"crates/provider-host"`).
- **finish-ends-turn vs run_end-ends-stream is implemented as specified.**
  `WireEvent::Finish` (`src/lib.rs:252-257`) latches `last_finish` and `Complete` but does
  **not** set `finished`, so the next `poll` reaches the plugin; `WireEvent::RunEnd`
  (`src/lib.rs:270-275`) sets `finished = true` and returns `RunEnd`; drained states return
  `TurnEnd` without touching the plugin (`src/lib.rs:285-286`). `tests/conformance.rs:137`
  (`streams_scripted_turn`) proves the sequence: `TurnEnd` (finish) → `RunEnd` → drained
  `TurnEnd`, with `Complete` held throughout.
- **Cancelled-exclusivity, one direction, is sound.** Provider-sent `finish/cancelled` maps to
  `Complete`, never `Cancelled` (`src/lib.rs:252-257` has no reason branch); only
  `cancel()` sets `Cancelled` (`src/lib.rs:304-309`). The loop contract supports the reading:
  `RunEnd` with a dirty turn closes it as completed (`wisp-loop/src/lib.rs:317-324`).
- **Unknown-never-phantom-success holds for the single-turn paths tested.**
  Transport (`src/lib.rs:243`), plugin `CallFailure` (`src/lib.rs:238-241`), wire-parse
  (`src/lib.rs:246`), stall (`src/lib.rs:295`), and oversize refusal all funnel through
  `fail()` (`src/lib.rs:213-224`) → `Unknown` + `finished` + `TurnEnd`, with `last_finish`
  untouched. `transport_death_ends_turn_unknown` (`tests/conformance.rs:298-325`) and
  `oversize_event_refuses_without_phantom_finish` (`tests/conformance.rs:411-435`) both assert
  `Unknown`, `last_finish() == None`, and child-gone-while-supervisor-healthy.
- **Wire strictness core is real.** `exact_keys` (`src/wire.rs:277-283`) is applied to every
  shape: poll params (`src/wire.rs:318`), all six event shapes (`src/wire.rs:328,332,340,352,360,364`)
  and all six script shapes (`src/wire.rs:398-431`). Unknown fields fail by length mismatch;
  duplicate keys are thereby also rejected despite the "last wins" comment (`src/wire.rs:85`
  vs `259-261`). Integers are digit-only `u64` (no negatives/floats), strings enforce
  `\u`/surrogate discipline (`src/wire.rs:153-235`), trailing bytes fail
  (`src/wire.rs:106,144`). Base64 rejects whitespace, bad length, misplaced/multiple padding,
  out-of-alphabet bytes (`src/wire.rs:34-70`).
- **Error heads are bounded and payload-free.** `MAX_ERROR_CHARS = 300` (`src/lib.rs:27`),
  `head()` sanitises to graphic-or-space (`src/lib.rs:129-143`), applied to plugin messages
  (`src/lib.rs:239`) and `Debug`-formatted transport errors (`src/lib.rs:243`). Wire errors
  themselves are static heads (`"malformed event: …"`, `"base64 …"`), never echoes of payload.
  Poll params carry only `now_ms`, so there is nothing secret to leak.
- **Fixture honesty on the big claims.** Argv-driven (`src/bin/fixture-provider.rs:149-159`,
  no `env::var`); no sleeps/threads (grep for `sleep|thread::` in the bin is empty);
  sequential instant dispatch (`src/bin/fixture-provider.rs:197-212`); death is a genuine
  `exit(1)` without reply (`:48-50`); oversize is a genuine 128 KiB event
  (`:53-54`, `BIG_EVENT_BYTES = 128*1024`) that is frame-legal under the 1 MiB
  `MAX_FRAME_BYTES` (`wisp-plugin-api/src/lib.rs:7`) but over the 64 KiB
  `MAX_CALL_OUTPUT_BYTES` (`wisp-plugin-api/src/transport.rs:8`), so the supervisor's
  `CallOutputLimit` kill path (`wisp-supervise/src/lib.rs:156,676-686`) is genuinely exercised.
  Cancel arms both channels (`:208-209`) and the ack reports notify-receipt (`:84-85`);
  encode-failure fallback to `-32603` with the child alive is implemented (`:111-140`),
  matching the in-transport fallback (`wisp-plugin-api/src/transport.rs:139-161`).
- **Cancel FIFO proof is valid for what the test actually sets up.**
  `mid_stream_cancel_ends_turn_cancelled` (`tests/conformance.rs:251-295`) cancels between
  polls (no call in flight, stdin lock free), drains the driver, then proves via direct
  `supervisor.call` that the plugin saw both the notify (`{"cancelled":true}` ack, `:280`)
  and the latched `finish/cancelled` (`:282-294`). No sleeps anywhere.

### Findings

- **P1-1 — First-terminal-wins `outcome` masks later-turn `Unknown`.**
  `fail()` (`src/lib.rs:219-220`), `Finish` (`src/lib.rs:254-255`), `RunEnd`
  (`src/lib.rs:272-273`), and `cancel()` (`src/lib.rs:308-309`) all guard on
  `outcome == Pending`. After the first turn completes (`Complete`), a second turn's
  transport death / plugin error / stall still latches `error` but leaves
  `turn_outcome() == Complete`. `AgentLoop` holds one `Provider` across the whole run
  (`wisp-loop/src/lib.rs:173,222,266`), so any multi-turn run's diagnostics are stuck at the
  first turn's outcome. `take_error()` is the only signal, and it contradicts `turn_outcome()`.
  Smallest fix: pick one — (a) reset `outcome`/`error` per turn boundary and document that
  `turn_outcome()` is per-turn-of-driver, or (b) document the driver as single-turn-diagnostic
  and forbid reuse across turns (which then contradicts `AgentLoop` holding one provider —
  resolve the contradiction explicitly). The existing tests never catch this because every
  outcome assertion is single-turn, and `provider_drives_agent_loop_unchanged`
  (`tests/conformance.rs:193`) is a 1-turn happy path that never reads `turn_outcome()`.
- **P1-2 — `Usage` frames consume the idle budget.**
  `poll_once` returns `Ok(None)` for `Usage` (`src/lib.rs:259-269`), and `poll` increments
  `idles` for **every** `Ok(None)` (`src/lib.rs:290-296`). The spec promises
  "`usage` → accumulate, keep polling; `idle` → re-poll up to `max_idle_polls`", i.e. the
  budget is for `idle`/empty, not for productive `usage` frames. 51 consecutive `usage`
  frames under the test config (`max_idle_polls: 50`) spuriously stall. Smallest fix: only
  increment (or only fail to reset) on `Idle`/empty-text, not on `Usage`.
- **P1-3 — Failure `TurnEnd` is indistinguishable from clean `TurnEnd` at the loop layer.**
  `fail()` returns `ProviderEvent::TurnEnd` (`src/lib.rs:213-224`), and the loop maps **any**
  `TurnEnd` to `end_turn(Completed)` (`wisp-loop/src/lib.rs:308-315`). A provider death, stall,
  or oversize plugged into `AgentLoop` therefore journals the turn as `Completed` and keeps
  going until `TurnLimit` (drained `TurnEnd`s repeat forever) — a journal-level phantom
  success the driver's out-of-band `Unknown` cannot prevent, because the `Provider` trait
  (`wisp-loop/src/lib.rs:51-55`) has no error signal and the spec forbids a provider branch
  in the loop. This is arguably accepted v0 architecture, but it is currently undocumented:
  no failure-through-loop test exists and neither the spec nor the validation doc states that
  loop-journaled outcomes are unreliable for failed provider turns. Smallest fix: document the
  limitation explicitly and either add a failure-through-loop test pinning the current
  (misleading-but-bounded) behaviour or forbid wiring a fallible provider into the loop
  except via the smoke-tested happy path.
- **P1-4 — Cancelled-exclusivity converse has no driver-level test.**
  The invariant "provider-sent `finish/cancelled` with no driver `cancel()` → `Complete`
  + `last_finish == Cancelled`" is implemented (`src/lib.rs:252-257`) but never exercised
  through `SubprocessProvider::poll`. The cancel test asserts the plugin side only, via raw
  `supervisor.call` + `wire::parse_event` (`tests/conformance.rs:276-294`). Smallest fix: add
  a conformance case with script `[…, {"event":"finish","reason":"cancelled"}]` (no `cancel()`
  call) asserting driver `TurnEnd`, `turn_outcome() == Complete`, `last_finish() == Cancelled`,
  `take_error() == None`.
- **P2-1 — Spec drift: "env-driven" vs argv-driven fixture.**
  `docs/design/provider-subprocess-v0.md` describes the fixture as "env-driven modes for
  death, oversize, and cancel behaviors", but the fixture reads only argv
  (`src/bin/fixture-provider.rs:149-159`, `<script> [die-after=N] [big]`) and the validation
  doc correctly records "argv-driven … no env, parallel-safe". Fix the spec wording.
- **P2-2 — Spec omits `control_for`.**
  Spec and validation both say "over `Supervisor::call` + `Registry::provider_owner` +
  `ChildControl::try_notify` only", but the driver reaches `try_notify` via the public
  `supervisor.control_for` (`src/lib.rs:315`, cf. `wisp-supervise/src/lib.rs:700`). List
  `Supervisor::control_for` explicitly so the "only public paths" claim is auditable.
- **P2-3 — "Canonical" base64 is padded-but-not-fully-canonical.**
  `b64decode` (`src/wire.rs:34-70`) enforces alphabet/length/padding placement but never
  checks that trailing pad bits are zero, so non-canonical encodings of the same bytes decode
  identically. Harmless here (fixture only emits via `b64encode`; decoding is deterministic),
  but either tighten the decoder or soften "canonical" to "padded" in spec
  (`provider-subprocess-v0.md`) and `src/wire.rs:2,6,32-33`.
- **P2-4 — `cancel_ack` shape is outside the wire parser.**
  `cancel_ack` emits `{"cancelled":true}` with a bare JSON bool (`src/wire.rs:476-478`), which
  `parse_flat` cannot parse (values are string-or-`u64` only) — and nothing parses it: the
  driver discards the `provider/cancel` result (`src/lib.rs:318`), and the test asserts raw
  bytes (`tests/conformance.rs:280`). Fine for v0, but the spec's "`→ {"cancelled":true}`"
  contract has no parser-level strictness (exact-keys/unknown-field) behind it. Note as a
  known gap if the cancel shape ever gains fields.
- **P2-5 — Spec wording: empty `text` mapping.**
  Spec says "`text` (empty data = idle) → `TextChunk`", which reads as empty → chunk. The code
  maps empty to idle-skip (`src/lib.rs:247`). Reword to "non-empty → `TextChunk`; empty counts
  as idle".
- **P2-6 — Wire strictness has no direct unit tests.**
  Exact-keys rejection, unknown-field rejection, bad-base64, bad-`now_ms`, and bad-reason
  paths are only exercised implicitly through happy-path integration. Consider a small
  `wire` unit-test module pinning the adversarial cases the review enumerates above.

### Merge verdict

OK with notes. No blocker; P1-1–P1-4 and P2-1–P2-6 are precise, cited, and bounded. P1-3 is the
one to consciously accept: it is inherent to reusing the error-free `Provider` trait without
touching `wisp-loop`, and the current test suite correctly avoids asserting otherwise — but that
acceptance should be written down before this driver is used beyond single-turn conformance.