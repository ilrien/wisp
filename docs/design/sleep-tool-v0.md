# Durable timer wait v0 — the opt-in `tool/sleep` built-in

Status: implemented contract (Phase 2 parity slice, eve.dev parked work
on `execution-model-and-durability#parked-work`). Additive over the
opt-in built-ins in [`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md)
and the journal custom-fact seam in `crates/looplib`. Eve's
`createSleep({ maxSeconds })` built-in is the reference; wisp keeps its
own approval gate and durable journal rather than executing authored
workflow code.

## Claim

Wisp's optional built-in `tool/sleep` lets the model ask for a bounded
wait. The turn **parks**: the model call returns no result yet, the
call is recorded in the session journal with its deadline, and the
session process waits on a clock seam until the deadline (or a cancel).
On expiry the original call is dispatched through the ordinary gate and
journal as an ordinary tool result stating the requested and elapsed
seconds, and the model's follow-up round reads it.

The park fact is **durable**: the journal records the parked call and
its wall-clock deadline before the wait begins. A session reopened after
a process death resumes an open timer park — an unexpired park keeps
waiting until its deadline, an expired one settles immediately — never
lost and never duplicated.

Opt-in through the user layer's `tools.builtins = sleep`; the tool is
not in the default catalog, is not advertised when the option is off,
and runs through the same catalog, hard-deny, approval, sandbox, hook,
and journal paths as every host tool.

## Honesty bounds

- **Foreground only.** The wait lives in the session process and holds
  the foreground loop until its deadline or a cancel. No background
  scheduler, no detached worker, no wake on a sleeping machine, no
  webhook wait, and no cron — recurring and one-time schedules remain
  the separate `tool/schedule` / `crates/schedules` surface.
- **No process-death bypass of approvals.** The resumed call still goes
  through the approval gate: a park that was confirmed before parking
  re-seeds the one-shot grant on resume; a park recorded under `Allow`
  is evaluated again by the reopened session's policy, and a policy
  that now asks/denies is honored.
- **One park at a time.** Wisp dispatches one model plan at a time, so
  the model has at most one open sleep park. Sibling calls behind a
  parked call stay in the in-memory plan queue; a restart resumes the
  parked call itself and the model may re-issue anything that was
  queued behind it.
- **No claim about other parks.** The durable timer resume is for
  `tool/sleep` only. `tool/ask_question` and approval prompts keep
  their existing process-local wait (documented in
  [`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md)).
- **No sandbox or side-effect claim.** The tool performs no I/O beyond
  the journal facts; it runs with the session's ambient authority like
  every host tool.
- **No unbounded wait.** Every call is bounded by the configured maximum
  and the configured ceiling below.

## Configuration

| surface | rule |
| --- | --- |
| user `tools.builtins` | `sleep` enables the built-in (user layer only, like every optional built-in) |
| user `tools.sleep_max_seconds` | optional integer 1–3600; default 300. A value outside that range is a user-layer config error; a project-layer suggestion is ignored with a notice |
| catalog | `tool/sleep` is advertised only when enabled |
| `policy.deny_tools` | exact `tool/sleep` denies before any park |

The tool arguments and results are exact JSON:

- arguments: `{"seconds": <positive integer>}` — no other fields. A
  missing, non-integer, zero, oversized, or unknown-field call fails as
  a normal failed tool call with a named reason and never parks.
- expired result: `{"status":"slept","requested_seconds":N,"elapsed_seconds":M}`
- cancelled result: `{"status":"cancelled","requested_seconds":N,"elapsed_seconds":M}`
- direct dispatch with no staged park (for example a host call routed
  around the park path): `{"status":"unavailable"}`

`elapsed_seconds` is the whole seconds actually waited, measured by the
clock seam from park time to settle time, and is never less than zero.

## Call flow

1. The model emits a `tool/sleep` call. The ordinary sandbox and
   approval resolution run first: `Deny` or a denied approval shape
   dispatches the denial without parking; an `Ask` prompt shows the
   call's subject and only an approved call reaches the park.
2. The session validates the arguments against the configured maximum
   and parks:
   - sets the tool row pending and reports the wait on the status line;
   - appends and commits the `eve/sleep-park-v0` custom loop fact with
     the durable call id, tool name, raw arguments, requested seconds,
     parked-at milliseconds, deadline milliseconds, and whether the call
     already passed an approval prompt;
   - waits on the clock seam until `now >= deadline`, a cancel arrives,
     or the session process dies.
3. On expiry the session stages the elapsed outcome for the executor,
   appends the `eve/sleep-settle-v0` fact, and dispatches the original
   call under its durable call id through the same gate/journal path as
   any other tool call. The executor's `tool/sleep` arm returns the
   elapsed result, which is journaled as the call's output and handed to
   the model's follow-up round.
4. On cancel the park ends the same way with the cancelled result.
   A cancel is Escape/`Ctrl+C` on the pumped input seam while the wait
   runs, or the session's turn cancel latch; the turn's own cancel still
   ends the chain as a cancelled turn.
5. The wait never polls the model and never busy-spins: the system
   clock sleeps in short bounded slices (≤50 ms) checking the cancel
   seam, and the journal facts are written once per transition.

## Durable park facts and resume

Both facts ride the existing `EventKind::Custom` envelope owned by the
loop plugin, so protocol v0 wire identities are untouched:

| schema | body |
| --- | --- |
| `eve/sleep-park-v0` | JSON `{"call","name","args","seconds","parked_ms","deadline_ms","approved"}` |
| `eve/sleep-settle-v0` | JSON `{"call","outcome","elapsed_seconds"}` where outcome is `elapsed` or `cancelled` |

Resume rules on session open, after journal replay:

- A park fact whose call id is already in the replayed call frames (it
  dispatched, or the journal holds its settle) is ignored — the settle
  fact and the call frames are the dedupe key, so a crash between
  dispatch and the settle fact cannot dispatch twice.
- An open (park fact, no settle fact, no call frame) park is resumed:
  - if the clock is before its deadline, the session re-parks and waits
    until the deadline;
  - if the clock is at or past the deadline, the park settles
    immediately.
- Settling on resume re-seeds the follow-up conversation from the
  journaled conversation, adds the parked call to the last assistant
  message (or a fresh empty assistant message when the reply text was
  empty), dispatches the call, and sends the follow-up model request
  when the reopened session has a live provider. A resumed park with no
  live provider still settles the call and journals its result.
- Restoring a checkpoint (`/restore`) rewinds the journal to a point
  where the park fact is absent, so a restored session has no open park
  to resume.

`deadline_ms` is wall-clock Unix milliseconds. A restart on a machine
whose clock moved backwards past the deadline simply keeps waiting; a
restart after the deadline settles at once, reporting the elapsed wall
time from `parked_ms` to settle time.

## Explicitly not shipped

- No webhook wait, no external event wait, no cron or delayed wake
  beyond the deadline; those are separate surfaces (`tool/schedule`,
  `crates/schedules`).
- No async/detached park model: the process holds the loop (see
  Honesty bounds).
- No durable resume for `tool/ask_question` or approval prompts.
- No model-supplied `maxSeconds`; the maximum is operator configuration
  only.
- No sleep tool in the default loadout, and no project-layer enable.
- No decision model or approval bypass; the ordinary gate applies.

## Regression coverage (shipped with the implementation)

- `crates/cli/src/session.rs`: a scripted turn calling `tool/sleep`
  parks (journaled `eve/sleep-park-v0`) and resumes after a manual
  clock advances, with the elapsed tool result and the follow-up model
  request carrying it; a restart mid-wait reopens, resumes, and settles
  at the deadline (and an expired park settles immediately); a cancel
  ends the wait with the cancelled result; a bounds refusal never
  parks; the question policy under `Ask` confirms before parking; the
  disabled built-in is not in the catalog.
- `crates/cli/src/sleep_tool.rs`: argument bounds, result shapes, park
  record round-trip, and the manual clock seam.
- `crates/config` tests: `tools.builtins = sleep` and
  `tools.sleep_max_seconds` validation (user layer only, range, project
  suggestion ignored).
- `crates/cli/src/authority.rs`: `tool/sleep` is absent from the default
  catalog and present when the built-in is enabled.
- The park and settle custom facts are written through the loop's
  schema-tagged `Custom` envelope (`eve/sleep-park-v0`,
  `eve/sleep-settle-v0`) and are exercised by the session tests above.
