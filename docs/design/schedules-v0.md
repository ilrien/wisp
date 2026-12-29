# Schedules (v0)

Status: implemented. `schedules` owns the cron grammar, the schedule-file
format, the fire journal, and the runner loop; `cli` owns the argv surface
(`wisp schedules …`) and the per-fire turn. The durable shape is the queue
run's ([`headless-queue-run-v0.md`](headless-queue-run-v0.md)), reused
deliberately: a fire is an *attempt* with one start and exactly one
terminal, and a journal that holds a terminal is never replayed.

## What a schedule is

A schedule is a **message a project fires into a session on a cadence**. It
is not a hosted cron service, not a distributed job runner, and not a task
queue with producers: the operator declares the cadence in a file, and one
foreground process (`wisp schedules run`) wakes, computes which
(project, schedule, minute) firings are due, and runs them. Every firing
journals before it runs and journals its terminal after.

```
wisp schedules list  [project-dir] [--json]
wisp schedules check <schedule-file> [--count <n>] [--json]
wisp schedules run   [project-dir] [--session-root <dir>] [--name <schedules>] [--events <path>]
wisp schedules status [session-root] [--name <schedules>] [--json]
```

- **`list`** discovers the project's schedules, validates each one's cron,
  and prints name, cadence, source path, and the next fire time. It
  creates nothing and writes nothing.
- **`check`** validates one file — cron parse, every field, the discovery
  rules, the body — and prints the next N fire times (default 5) so an
  operator can see the expression do what they meant. It is the same
  parser `list` and `run` use; a file `check` refuses is a file `run`
  refuses to load.
- **`run`** is the runner. It is **foreground only**: it blocks, it owns
  its journal for its lifetime, and `Ctrl-C` (SIGINT) ends it after the
  in-flight fire settles. Its session root defaults to the project
  directory, so `wisp schedules run` journals under the project it
  serves; `--events` writes the transition stream as JSON lines.
- **`status`** replays the fire journal lock-free. It creates nothing, so
  an inspection never materialises a journal directory.

Exit codes match `wisp queue`: `0` clean, `1` ran and something failed,
`2` a refusal (usage, unreadable or invalid schedule file, journal
corruption). `run` exits `0` unless a fire failed or the journal could not
be written.

## Declaring a schedule

A schedule is a markdown file under the project's `.wisp-chat/schedules/`
directory, following the same `---` frontmatter conventions as
`.wisp-chat/skills/`, `.wisp-chat/commands/`, and `.wisp-chat/agents/`.

```markdown
---
name: nightly-release-notes
cron: "0 2 * * *"
description: Draft the release notes from the day's merged work
---

Draft the release notes from today's merged pull requests. Group by
area, name the pull request numbers, and leave the draft in
`docs/release-notes.md` for review.
```

| field | required | rule |
| --- | --- | --- |
| `name` | yes | 1..=64 bytes of `[A-Za-z0-9._-]`, unique in the project |
| `cron` | yes | a five-field cron expression, see [the grammar](#the-cron-grammar) |
| `description` | no | one line, bounded at 200 bytes, shown by `list` |
| `enabled` | no | `true` (default) or `false`; a disabled file is listed and never fires |
| frontmatter | | any other field is refused, so a typo cannot silently disable a schedule |
| body | yes | the message the fire sends; 1..=8192 bytes after trimming |

Discovery rules, in order:

1. `.wisp-chat/schedules/` under the project root. A missing directory is
   an empty schedule set, not an error.
2. Every regular file whose name ends in `.md` is a schedule. A directory,
   a symlink, a hidden file (leading `.`), and any other extension are
   **not** discovered.
3. A discovered file that fails to parse **is a discovery error**: `list`
   prints it as an invalid entry and `run` refuses to start. A schedule
   set with one broken file is not partially runnable, because a broken
   expression is exactly the thing the operator asked about.
4. Two files declaring the same `name` is a discovery error naming both
   paths. The name is the durable identity the journal stores.

## The cron grammar

Five whitespace-separated fields, in the traditional order:

```
minute hour day-of-month month day-of-week
0-59   0-23 1-31         1-12  0-7  (0 and 7 are Sunday)
```

Each field accepts `*`, a literal, a `a-b` range, a `/step` on any of
those (`*/15`, `0-30/10`, `5/20`), and a comma list of any of them
(`1,15,30`, `1-5,10-20/2`). Month and day-of-week also accept the
three-letter English names, case-insensitively (`jan`, `Dec`, `MON`).

Semantics, pinned by tests rather than borrowed from another cron's
ambiguous corner:

- **`day-of-month` and `day-of-week` are OR-ed** when both are
  restricted, and the "restricted" test is whether the field is `*`, not
  whether it expanded to everything. This is the POSIX/vixie behaviour,
  and it is the behaviour most operators expect from a crontab line.
- **`day-of-week` is normalised to 0..=6** with `7` read as `0`. A range
  that wraps after normalisation (`6-0`) is refused, not silently
  reordered.
- **Steps start from the range's start**, so `5/20` means `5,25,45` and
  not `0,20,40`.
- **Names are allowed only where the field has names**: `jan` in the
  month field, `mon` in the day-of-week field. An unknown name is a
  parse error, not a zero.
- **Whitespace** is one or more spaces or tabs, with leading and trailing
  whitespace ignored. Interior blank fields (`0  * *`) are a refusal,
  because a missing field is ambiguous between two neighbouring fields.
- **Out-of-range is a refusal**: `0 24 * * *`, `0 0 32 * *`, and
  `0 0 0 * *` all fail with the field and the value named.

The UTC offset problem is deliberately not a scheduling problem: **cron
evaluation is timezone-free.** A schedule fires at the minute the
*runner's clock* reads inside the corresponding UTC minute bucket, which
means an operator computing next-fire times in a different timezone sees
times in their own local clock. Timezone selection (`cron_tz` or similar)
is not part of v0; a schedule that must fire at a wall-clock time in a
specific zone should use an expression that maps to that zone's fixed
offset plus the runner's documented UTC-minute semantics. This is
stated because it is a real limitation, not a detail.

## Fire semantics

A fire is a triple `(name, minute)` where `minute` is the UTC minute the
runner computed as due (`YYYY-MM-DDThh:mmZ`). A fire is **identified by
that triple in the journal**: the same schedule at the same minute is
one fire no matter how many times the runner looks at it.

The runner tick is not the minute. `wisp schedules run` wakes on a tick
(a few hundred milliseconds by default, and never more than a second),
asks the journal what has a terminal, and starts every due fire it does
not already hold a terminal for. This is why a tick that lands late —
machine suspended, process `SIGSTOP`ed, the runner started at `10:00:30`
— still fires the `10:00` minute exactly once: the due set is computed
from the *clock*, never from the tick count.

Each fire journals, in order:

1. `FireDue { name, minute }` — the runner decided this fire is due. A
   second `FireDue` for the same `(name, minute)` is corruption.
2. `FireStarted { name, minute }` — the handler is about to run.
3. exactly one terminal:
   - `FireSettled { name, minute, outcome, reason, bytes }`, where
     `outcome` is `completed`, `failed`, or `unknown`.

There is no fourth state: a fire that has been journaled `FireDue` but
not `FireStarted` is what a kill between the two records leaves behind,
and that is handled by the recovery rule below.

### Recovery: a fire with no terminal

On start, and on every tick, the runner resolves fires whose state is
not settled:

- `FireDue` with no `FireStarted` and no terminal: the handler never
  began. The runner journals `FireStarted` and runs it — the fire is
  **resumed**, not lost.
- `FireStarted` with no terminal: the process died mid-fire. The runner
  journals `FireSettled { outcome: unknown, reason: "process exited
  before the fire settled" }` and **does not re-run it**. A fire whose
  side effects are unknown is surfaced, never duplicated. This is the
  same stance the queue takes for an interrupted attempt, and it is the
  honest one: a message that may already have been sent must not be
  sent again by a restart.
- a terminal already present: the fire is **never** re-fired. A minute
  with a terminal fact is history.

Nothing else in the journal is guessed. A journal that contradicts
itself — a terminal without a start, a second terminal for the same
fire, a `FireDue` for a minute before a settled one with the same
identity, a `name` that no schedule declares — is corruption, and `run`
refuses to write to it rather than repairing it silently.

### Overlap policy: defer-once

A handler can run longer than the cron cadence. The documented policy is
**defer-once**, chosen because it neither loses a fire nor stacks
unbounded work:

1. The runner is a single loop. It does not start a second fire while a
   handler is executing, so a slow handler cannot multiply itself.
2. When a minute comes due while a handler is still running, the runner
   journals `FireDeferred { name, minute }` and does **not** start it.
3. When the running handler's terminal lands, the runner **immediately**
   runs the deferred fire — the same `FireStarted`/terminal sequence, at
   the minute it was deferred for — before it looks at the clock again.
4. If several minutes came due during one handler run, they **coalesce
   into the single pending fire**, keeping the **earliest** deferred
   minute. The later minutes are recorded as
   `FireCoalesced { name, minute, into }` so the journal says exactly
   which minutes were skipped and where their work went. They are never
   multiplied into several fires.
5. A deferred fire has no retry count and needs none: it runs at
   handler-settle time, and its own terminal closes the minute. If the
   handler that deferred it also failed, the deferred fire still runs —
   the deferral is about the cadence, not about the previous outcome.

A deferred fire is a durable fact, so it survives a restart:

- On start, the runner finds `FireDeferred` without a terminal and runs
  it **once** at the minute it was deferred for, before it computes a
  new due set. It does not repeat the abandoned minute's own run if that
  minute has a `FireStarted` with no terminal (that minute settles
  `unknown` by the recovery rule, and the deferred minute runs).
- A minute that already has a terminal fact is never deferred, started,
  or coalesced again. **A restart never re-fires a completed minute.**
  This holds for the deferred minute as well: the deferred fire writes
  its own terminal at the minute it represents, so a second restart sees
  it settled.

The runner prints one line per transition (due, started, deferred,
coalesced, settled) and `--events` writes the same transitions as JSON
lines for a supervisor, exactly as `wisp queue run --events` does.

## The journal

The journal lives at `<session-root>/schedules/<name>/` and is the same
locked segment writer every other Wisp journal uses. Records are custom
envelopes with schema `eve/schedule-fire-v0`, plugin `schedules`, one
record per envelope in the `v=1` key/value shape the queue uses.

| record | fields |
| --- | --- |
| `fire-due` | `name`, `minute` |
| `fire-started` | `name`, `minute`, `from` |
| `fire-settled` | `name`, `minute`, `outcome`, `reason`, `bytes`, `to` |
| `fire-deferred` | `name`, `minute` |
| `fire-coalesced` | `name`, `minute`, `into` |

`minute` is `YYYY-MM-DDThh:mmZ` (always UTC, always precise to the
minute). `from`/`to` are `none` or a session-journal sequence number,
stamped so a reader can correlate the fire with the session journal it
drove. Identifiers are hex-encoded in the envelope, because the custom
entry encoding is line-oriented; the reader decodes them.

The journal is replayed by a lock-free reader (`read_journal`) that takes
no lock and creates nothing, so `status` answers while `run` is writing.
A journal that fails to decode is unreadable, never read as empty.

## The handler

Every schedule fires the same way: the runner sends **the schedule's
body as one turn** to the session at the session root, through the same
headless turn `wisp queue run` drives. A fire is not a new kind of
execution; it is a turn that a clock started instead of an operator.

The crate exposes the seam a test (or a Phase 2 creator-owned schedule)
uses to run without a session:

```rust
pub trait FireHandler {
    fn fire(&mut self, schedule: &Schedule, fire: &Fire) -> Result<FireDone, String>;
}
```

A handler returns the reply's summary and byte count on success, or the
reason it failed. The runner journals the terminal, never the handler's
opinion of itself: a panicking handler is a crash of the runner, and the
next start settles the fire `unknown`, exactly like a kill.

## The clock

The runner never reads the wall clock directly. It asks a `Clock` trait
for the current UTC instant, and the shipped clock is the system one:

```rust
pub trait Clock {
    fn now(&self) -> UtcMinute;  // minute precision, UTC
}
```

`ManualClock` is the test clock: it holds a `UtcMinute` and advances only
when the test says so. Every semantic in this document — a fire landing
once at its minute, a deferred fire coalescing, a restart not re-firing a
settled minute, an interrupted fire settling `unknown` — is proven with
`ManualClock` fixtures, offline, with no sleeps and no real time.

Time is minute-precision on purpose: cron cannot express anything finer,
and comparing instants at second precision would make "the 10:00 fire"
ambiguous in exactly the case (a tick at 10:00:59) that must be
deterministic.

## Concurrency and bounds

- **One writer per journal.** The segment writer holds a kernel lock for
  its lifetime; a second `wisp schedules run` against the same journal
  refuses rather than interleaving records.
- **One fire at a time.** Overlap is handled by defer-once above; there
  is no parallel fire and no worker pool.
- **A bounded tick.** The tick never sleeps past the next due minute; a
  runner idling on a schedule an hour away wakes at that minute, not
  after a long fixed sleep that could straddle it.
- **Bounded records.** Reason text is truncated at the journal on write,
  the full length still travelling in `bytes`; one record is capped at
  64 KiB.

## Failure semantics

| failure | what happens |
| --- | --- |
| schedule file missing `cron` | discovery error, `run` refuses to start, `list` shows the entry invalid |
| cron expression invalid | same, naming the field and value |
| duplicate `name` | discovery error naming both files |
| handler returns `Err` | terminal `failed` with the reason; the schedule keeps its cadence |
| runner killed mid-fire | next start settles `unknown`; never re-run |
| handler slow across several minutes | defer-once; earliest deferred minute runs first, others coalesce into it |
| runner killed with a deferred fire pending | next start runs the deferred fire once before computing a new due set |
| journal unwritable / full | `run` exits non-zero and prints the writer error; it does not silently drop a fire |

A failure never deletes a schedule: the file is the declaration, the
journal is the history, and neither derives from the other.

## What is not shipped (explicitly)

- **No hosted scheduler.** `wisp schedules run` is a foreground process.
  Stop it and nothing fires. There is no daemon, no systemd unit, no
  supervisor, and no cloud trigger in this release.
- **No distributed locks.** One journal is one runner. There is no
  cross-machine election, no lease renewal, and no fencing token. Running
  two `wisp schedules run` processes against different session roots
  produces two independent journals and two independent fire streams;
  nothing coordinates them.
- **No dynamic creator-owned schedules in the static file format.** The
  dynamic contract is [`dynamic-schedules-v0.md`](dynamic-schedules-v0.md):
  runtime-created, creator-recorded schedules stored in a journal under
  `.wisp-chat/schedules/dynamic/`, fired by the same `wisp schedules run`
  runner beside files, with per-fire creator access checks against the
  project's trust standing. A static schedule file still carries no
  creator identity and is never edited by the model through the dynamic
  surface.
- **No timezone selection.** Cron evaluation is timezone-free (see above).
- **No catch-up.** Starting the runner at `10:05` does not fire `10:00`,
  `10:01`, … unless a fire for those minutes is already in the journal
  (it is not, because nothing ran). Only the current minute (and minutes
  the runner actually observed passing) fire. A restart resumes unsettled
  fires, not missed ones.
- **No isolation.** A fire is a session turn with the operator's ambient
  authority. Schedules do not sandbox, do not restrict tools, and do not
  add an approval path. Headless has no approver — a turn that needs
  approval fails its fire, which is journalled.
- **No retry budget.** A failed fire is not retried by the runner; the
  next minute is a new fire. An operator who wants retries writes a
  handler, and Phase 2 inherits the seam.

## Where the proof lives

- `crates/schedules/src/cron.rs` — grammar and expansion tests: ranges,
  steps, lists, names, dom/dow OR, `7` as Sunday, refusal cases.
- `crates/schedules/src/lib.rs` — journal codec round-trips, recovery of
  each unsettled shape, corruption refusals, and the lock-free reader.
- `crates/schedules/tests/` — `ManualClock` fixtures end to end: a fire
  at exactly its minute, defer-once coalescing, a restart not re-firing a
  settled minute, an interrupted fire settling `unknown`, and a deferred
  fire surviving a restart.
- `crates/cli/tests/` — the argv surface: `list`/`check`/`status`
  create nothing, `check` prints the documented next times, and a refused
  file exits 2.

## Extension mounts

Extension bundles (`docs/design/extensions-v0.md`) contribute static
schedules from `.wisp-chat/extensions/<name>/schedules/*.md`, named
`<name>__<schedule>`. `wisp schedules list` and the session schedule
tool read the prefixed set; a prefixed name colliding with a project
schedule refuses the mount.
