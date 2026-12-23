# Fixture conventions and deterministic scenarios

Status: foundation stage. The reusable fixtures support later milestones.
EVE-06 has deterministic in-process protocol conformance tests in
`crates/pluginapi/tests/framing.rs`, using the production incremental
codec, handshake state, dispatcher, and output budget. EVE-07 adds spine
conformance in `crates/corelib/tests/spine.rs`: combined record bounds,
accounted payload-byte bounds, and explicit `Lagged` markers are asserted
without sleeps or deduplicating exact-coverage checks. These are logical
buffer assertions, not allocator measurements. Internal spine tests check
retained collection capacities and byte/record invariants after every step.
Control-only polling and atomic fan-out are tested with saturated rings.
EVE-08 journal conformance in `crates/corelib/tests/journal.rs` uses a
failure-injecting durable storage adapter and private temporary files:
original custom record bytes, branch/order, strict reopen, uncertain tails,
write/flush/sync refusal, and durable-before-live acknowledgement. Tests never
modify real session history. These do not consume the fixture subprocess;
plugin process supervision/conformance belongs to EVE-16.

## Where fixtures live

- `crates/testsupport`: reusable, dependency-free fixture library
  (scripted model, manual clock, memory persistence, subprocess owner).
- `tests/fixtures/quality/`: inert negative gate fixtures (EVE-03), never
  compiled as part of the workspace; the gate harness copies them into a
  temporary standalone package.

Do not add test-only dependencies to `core`. Fixture code stays in
`testsupport`, whose only dependency is `std`.

## Determinism rules

- Causality is expressed as explicit operations and replies; never as sleeps
  or wall-clock waits. `ManualClock` moves only when the test moves it.
- Fixed inputs, bounded buffers, and explicit capacity/step limits everywhere
  (see `model::MAX_STEPS`, `model::MAX_SCRIPT_BYTES`,
  `envelope::MAX_ENVELOPE_BYTES`, `process` watchdog bound).
- Failure injection is explicit and one-shot: `MemoryStore::inject(Fault::*)`
  arms exactly one operation, then disarms. Tests re-arm deliberately.
- Logical outcomes (`Finished`, `Cancelled`, `TransportDied`, `Eof`, exit
  codes) are the observable results; real elapsed time is only a hang
  watchdog, never an assertion target. A watchdog trip is a failure signal,
  not fixture behavior to assert on.
- No network, credentials, live provider calls, or external services. The
  subprocess fixture uses a Cargo-built binary with a cleared environment and
  a fixed line protocol; it is not a plugin-protocol implementation.

## Using the pieces

- `ScriptedModel::new(steps)` validates one terminal step and size caps; poll
  with a logical time from `ManualClock`; `WaitUntil(deadline)` stays `Pending`
  until the clock reaches it. `cancel()` is terminal; after any terminal event
  the stream reports `Closed` forever.
- `MemoryStore` records appended bytes; `durable_bytes()` only advances on
  successful `sync`. `crash()` drops unsynced bytes and disarms faults,
  modelling restart. A failed sync must be treated by consumers as "not
  acknowledged", never as "maybe it landed".
- `FixtureProcess::spawn` requires the Cargo-built `wisp-fixture-child` binary
  (`CARGO_BIN_EXE_wisp-fixture-child`) and a watchdog in 1..=30s. It enforces
  line-framed replies (`READY`, `CHUNK a`, `CHUNK b`, `FINISHED`,
  `CANCELLED`), bounded line length, and reaps the child on drop. Use
  `request(CommandStep::*)` for strict request/reply order, or `receive()`
  after a `Die` to observe EOF.
- The child exits nonzero on protocol violations (unknown command 64, missing
  newline 65, `DIE` 23). These codes are fixture-only and unrelated to any
  production exit-status contract.

## Adding new scenarios

Extend the existing modules rather than adding parallel fixture systems. Keep
every new behavior: (1) injectable without sleeps, (2) bounded in bytes/steps,
(3) assertable by value equality, and (4) covered by a test in this crate or
its integration tests. Fixture scripts must stay small and data-like; anything
smarter than a script belongs in the product, behind a trait, with its own tests.
