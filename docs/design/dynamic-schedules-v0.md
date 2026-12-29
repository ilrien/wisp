# Dynamic schedules (v0)

Status: implemented. `schedules` owns the dynamic store and its
`ScheduleProvider` seam, payload validation, the per-fire creator access
check, and the runner's integration of dynamic entries beside static
ones; `cli` owns the `wisp schedules add|update|enable|disable|remove`
verbs, the optional `tool/schedule` built-in, and the project-trust
check. This contract extends
[`schedules-v0.md`](schedules-v0.md); the fire journal, recovery rules,
defer-once overlap, and UTC-minute semantics are unchanged and shared.

Eve.dev parity source:
<https://eve.dev/docs/dynamic-schedules> (`defineDynamicSchedules`:
creator-owned runtime schedules, required `inputSchema` payload
validation, recorded creator, creator access re-checked "each time the
schedule fires", management operations, and the swappable
`ScheduleProvider`), with static schedules at
<https://eve.dev/docs/schedules>. What wisp deliberately does not copy
from the hosted definition contract is listed under [What is not
shipped](#what-is-not-shipped-explicitly).

## What a dynamic schedule is

A dynamic schedule is a **runtime-created message a project fires into a
session on a cadence**, alongside the project's static
`.wisp-chat/schedules/*.md` schedules. An operator or the model creates
it while the agent runs; it is durably recorded in the project, survives
restarts, is listed and managed with enable/disable/update/remove, and
fires through the same foreground runner (`wisp schedules run`) and the
same fire journal as a static schedule.

v0 ships one built-in collection (`default`). It has no definition file:
the input schema and delivery are fixed by this contract. A dynamic
schedule is identified by its `name`, unique across the project's live
dynamic entries and the project's static schedule names.

| field | meaning |
| --- | --- |
| `name` | durable identity; 1..=64 bytes of `[A-Za-z0-9._-]`, same rule as a static schedule name |
| timing | exactly one of a recurring five-field `cron` (same grammar and timezone-free UTC-minute evaluation as [`schedules-v0.md`](schedules-v0.md#the-cron-grammar)) or a one-time `at` minute (`YYYY-MM-DDThh:mmZ`, a valid canonical UTC minute) |
| payload | a required JSON object matching the pinned input schema below; it is delivered verbatim as the fired message |
| creator | recorded identity of the creator; in single-operator wisp this is always `project-owner` |
| enabled | new schedules are active (`true`); a disabled dynamic schedule is listed and never fires until enabled again |
| state | `active` or `terminal`; a one-time schedule is terminalised once its fire settles |

### Timing

- **`cron`** is the five-field grammar in `schedules-v0.md` (ranges,
  lists, steps from the range start, month/day names, `7` as Sunday,
  dom/dow OR). Evaluation is timezone-free: a dynamic cron schedule fires
  at the UTC minute the runner's clock reads inside the matching bucket.
- **`at`** is one absolute UTC minute (`YYYY-MM-DDThh:mmZ`). The minute
  must round-trip a valid civil date and time; `2026-02-30T10:00Z` and
  non-canonical forms (`2026-12-29T4:00Z`, offsets, seconds) are refused.
- Both kinds fire **only when the runner's clock reads the due minute**,
  exactly like static schedules: there is no catch-up. A one-time
  schedule whose `at` minute passed while no runner was observing it
  stays active until removed; it never fires late.
- A recurring schedule that is denied by the access check keeps its
  cadence (the next due minute is a new fire). A one-time schedule is
  terminalised after its single fire settles with any outcome.

### Payload and input schema

A dynamic schedule's payload is a UTF-8 JSON object serialized as text,
2..=8192 bytes. It is validated against the pinned input schema
`wisp-dynamic-payload-v0` on create/update and **again before each
fire**, before any handler runs:

```json
{
  "type": "object",
  "required": ["task"],
  "additionalProperties": false,
  "properties": {
    "task": { "type": "string", "minLength": 1, "maxLength": 4096 },
    "context": { "type": "string", "maxLength": 2048 }
  }
}
```

- Strict object: only `task` and `context`; duplicate keys, unknown keys,
  non-object roots, non-string values, and invalid JSON are refused.
- `task`, when trimmed, must be non-empty and at most 4096 bytes; `context`
  is optional and at most 2048 bytes. Neither may contain control
  characters other than newline and tab.
- The stored payload text is the fired message: the runner sends it
  verbatim as one headless turn (the same path a static schedule body
  takes). It is not re-rendered, templated, or merged with the schedule
  name or minute. A definition that wants metadata in its message puts
  it in the payload itself.
- The CLI accepts raw JSON text (`--payload <json>`); `tool/schedule`
  accepts a JSON object with the same fields and serializes it to compact
  JSON text. The stored text is what the validator accepted and what the
  fire delivers.
- The payload lives unencrypted in the project journal and is readable by
  anyone who can read the project. Store stable instructions and
  references, never credentials or secrets.

### Creator

Every create records a creator identity, and every payload replacement
on update records the updating caller as the new creator (a timing-only
update preserves the stored creator and payload). In single-operator
wisp the host passes the constant `project-owner`; the CLI and the model
tool both run for the project's local operator. The recorded creator is
returned by `get` and shown by `wisp schedules list`; the durable record
is the authority for who owned a schedule.

Multi-tenant principals, per-caller identity types and authenticators,
account lookups, OAuth subjects, and named scopes are **not** part of
v0 (see [What is not shipped](#what-is-not-shipped-explicitly)). The
single-operator creator check is specified next.

### Operations

| operation | behaviour |
| --- | --- |
| create | validates `name`, timing, payload, and `creator`; refuses a duplicate live dynamic name (active or disabled) or a name declared by a static schedule; refuses past `MAX_DYNAMIC_SCHEDULES` live entries; journals `schedule-created` with the entry active |
| get | returns one active or terminal entry's metadata and, for `tool/schedule get`, its payload; a removed or absent name is a not-found refusal |
| list | returns every non-removed entry (active and terminal), bounded by the store caps; the model tool returns metadata only, including `state` |
| update | changes timing, replaces the whole payload, or both (at least one); validates the resulting entry; refuses a terminal or removed schedule; timing-only updates keep payload and creator, payload replacement validates and sets the updating caller as creator; journals `schedule-updated` with the resulting snapshot; enabled state is preserved |
| enable / disable | changes future firing only; refuses a terminal or removed schedule; idempotent when already in the requested state; journals `schedule-state` when changed |
| remove | drops a live or terminal entry from the live view (journal history stays); refuses an absent name; does not erase fire-journal history |

An update never enables a disabled schedule and never reactivates a
terminal one. Remove-and-create reuses a name as a new lifecycle; the
fire journal still identifies fires by `(name, minute)`, so a minute
that already has a terminal for that name is never fired again by a
recreated schedule either.

## Bounds

| bound | value |
| --- | --- |
| live dynamic schedules per project | 64 (`active` + disabled; terminalised entries do not count toward creation) |
| schedule name | 1..=64 bytes, `[A-Za-z0-9._-]`, unique among live dynamic names and static schedule names |
| creator identity | 1..=128 bytes; v0 host value is `project-owner` |
| payload | 2..=8192 bytes UTF-8 JSON text |
| `task` | 1..=4096 bytes after trimming; non-empty; no control chars except `\n` and `\t` |
| `context` | 0..=2048 bytes; optional; no control chars except `\n` and `\t` |
| dynamic journal record | 64 KiB cap at encode time (the payload is hex-encoded in the envelope) |
| dynamic journal segment | 1 MiB rollover, same locked segment writer discipline as other Wisp journals |
| trust-check reason | bounded at 512 bytes in the journal record |

The dynamic store is a project asset under
`<project>/.wisp-chat/schedules/dynamic/`. It is created on the first
mutating operation; read-only operations (`list`, `get`, `status`) never
materialise it. Static discovery ignores the `dynamic` directory and its
`dynamic.lock` sidecar because static discovery only reads regular
`*.md` files directly in `.wisp-chat/schedules/`.

## The durable record

Dynamic schedule facts are journaled in custom envelopes with schema
`eve/schedule-dynamic-v0`, plugin `schedules`, in the same
locked-segment-writer `v=1` key/value discipline as the fire journal:
one record per envelope, text and identifiers hex-encoded, fields
space-separated, a record cap, and durable-before-visible commits. The
journal lives at `<project>/.wisp-chat/schedules/dynamic/` under fixed
session id `dynamic`; a writer holds the segment lock only for one
append operation (open, replay, append, commit, release), so the
creator surface and the foreground runner can append/read without
holding each other out. Reads replay lock-free; a journal that fails to
decode is unreadable corruption, never read as empty.

| record | fields | meaning |
| --- | --- | --- |
| `schedule-created` | `name`, `kind` (`cron` or `once`), `expression` (cron text or `at` minute), `payload`, `creator` | a new active schedule |
| `schedule-updated` | `name`, `kind`, `expression`, `payload`, `creator` | full resulting snapshot after an update; enabled state is preserved by the reducer |
| `schedule-state` | `name`, `enabled` (`true`/`false`) | enable or disable |
| `schedule-removed` | `name` | remove from the live view |
| `schedule-terminal` | `name`, `minute`, `outcome` (`completed`, `failed`, or `unknown`) | one-time schedule settled; terminal |
| `trust-check` | `name`, `minute`, `creator`, `allowed` (`true`/`false`), `reason` | creator access check outcome for one fire |

Reduction replays records in durable order:

- `schedule-created` inserts an active entry; a duplicate live name in a
  well-formed journal is corruption.
- `schedule-updated` replaces timing, payload, and creator on an active
  entry; it does not change `enabled`, `state`, or `name`.
- `schedule-state` changes `enabled` on a non-removed entry.
- `schedule-removed` drops the entry from the live view.
- `schedule-terminal` marks the entry terminal (preserving its name,
  timing, payload, and creator for reads); a terminal record for an
  absent or already-terminal lifecycle is ignored without inventing an
  entry.
- `trust-check` is an audit fact and does not mutate the schedule. It may
  repeat for the same `(name, minute)` if a resumed fire is checked
  again; each evaluation is recorded.

Fire facts stay in the existing `eve/schedule-fire-v0` journal at
`<session-root>/schedules/<name>/` (`schedules-v0.md`), unchanged in
schema and semantics: `fire-due`, `fire-started`, exactly one terminal
`fire-settled`, `fire-deferred`, and `fire-coalesced`. Dynamic and
static entries share the journal and therefore one fire identity space
`(name, minute)`, one runner loop, one fire at a time, and one
defer-once policy across both sets.

### Fire sequence for a dynamic entry

1. `fire-due { name, minute }` in the fire journal (once per fire).
2. `fire-started { name, minute, from }` in the fire journal.
3. `trust-check { name, minute, creator, allowed, reason }` in the
   dynamic journal — the creator access check at fire time.
4. If allowed and the stored payload still validates: the handler sends
   the payload text as one turn and the runner journals exactly one
   `fire-settled { outcome: completed|failed, reason, bytes, to }`.
   - A handler error journals `failed` with the reason.
   - If the payload re-validation fails (corrupt store), the handler is
     not called and the fire settles `failed` naming the validation
     error.
   - If the access check denies, or the check fact cannot be recorded,
     the handler is not called and the fire settles `failed` with the
     denial/recording reason. Nothing is delivered.
5. If the entry is one-time and the schedule is still active, the runner
   appends `schedule-terminal { name, minute, outcome }` with the fire
   terminal's outcome (this is the entry's terminalisation).

A kill after step 2 settles `unknown` on restart by the existing
recovery rule and never re-runs; a kill between `fire-due` and
`fire-started` resumes and re-runs the access check before delivery; a
deferred fire survives restart exactly as in `schedules-v0.md`. On
restart the runner also reconciles active one-time entries whose `at`
minute already has a fire terminal in the journal by appending
`schedule-terminal`, so a crash between steps 4 and 5 cannot leave a
settled one-time schedule active or re-fire it.

The runner reloads the dynamic provider on each tick. A schedule created,
updated, enabled, disabled, or removed while a runner is alive affects
future ticks; an in-flight fire completes against the snapshot it
started with. A settled minute is never fired again, including after a
one-time entry is terminalised or removed.

## The access check each fire

In single-operator wisp the **creator is the project owner**. At each
dynamic fire, after `fire-started` and before payload delivery, the
runner asks the `CreatorAccess` seam for the creator's current project
trust standing. The CLI implementation resolves the stored trust
decision for the project's canonical path from the existing trust store
(`~/.config/wisp/trust`, or `WISP_TRUST_FILE`), the same gate
`/trust` writes and `.wisp-chat/memory`, connections, agents, and
skills read:

| standing | check outcome | effect |
| --- | --- | --- |
| `Trust::Always` | allowed (`project trusted`) | fire proceeds |
| no stored decision (undecided) | allowed (`project trust undecided`) | fire proceeds; matches the other `.wisp-chat` asset dirs, which disable only on `Never` |
| `Trust::Never` | denied (`project untrusted (/trust always to load them)`) | nothing delivered; fire settles `failed` with `creator access denied: …`; `trust-check` records `allowed=false` |
| trust store unreadable, malformed, or canonicalisation fails | denied (`project trust unchecked: …`) | nothing delivered; fail-closed like the repo-local skills check; `trust-check` records `allowed=false` |

The check outcome is recorded as a `trust-check` fact in the dynamic
journal for every dynamic fire, allowed or denied. A project that lost
trust (`/trust never`) fires nothing dynamic: every due fire is checked,
recorded as denied, and settled `failed` without calling the handler.
A recurring schedule continues to be evaluated each due minute; a
one-time schedule is terminalised after its denied fire.

**Multi-tenant principal checks are Phase 4.** v0 has no per-caller
principal, no identity attributes, no account-status lookup, no OAuth
subject match, no `scope`/`scopes` namespace, and no fallback to an app
identity. The recorded creator is a single-operator label, and the only
access check is the project's trust standing above.

## The `ScheduleProvider` seam

`crates/schedules/src/dynamic.rs` exposes a trait over the dynamic
store so the backend is swappable:

```rust
pub trait ScheduleProvider: core::fmt::Debug {
    fn kind(&self) -> &'static str;
    fn list(&self) -> Result<Vec<DynamicSchedule>, DynamicError>;
    fn get(&self, name: &str) -> Result<Option<DynamicSchedule>, DynamicError>;
    fn create(&mut self, request: NewDynamicSchedule) -> Result<DynamicSchedule, DynamicError>;
    fn update(&mut self, name: &str, patch: DynamicPatch) -> Result<DynamicSchedule, DynamicError>;
    fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<DynamicSchedule, DynamicError>;
    fn remove(&mut self, name: &str) -> Result<DynamicSchedule, DynamicError>;
    fn record_trust_check(&mut self, check: &TrustCheck) -> Result<(), DynamicError>;
    fn terminalise(&mut self, name: &str, minute: &str, outcome: FireOutcome) -> Result<(), DynamicError>;
}
```

The shipped backend is `JournalScheduleProvider` over
`eve/schedule-dynamic-v0`. The runner takes `&mut dyn ScheduleProvider`
and `&dyn CreatorAccess` through `Runner::with_dynamic`, reloads
`list()` each tick, and records `trust-check`/`schedule-terminal` facts
through the provider. A different backend implements the same trait;
storage, timing, and delivery stay the provider's concern, while
validation, access checking, and fire facts stay in the runner.

`CreatorAccess` is the second narrow seam:

```rust
pub trait CreatorAccess {
    fn check(&self, schedule: &DynamicSchedule) -> TrustVerdict;
}

pub struct TrustVerdict {
    pub allowed: bool,
    pub reason: String,
}
```

The CLI ships `ProjectTrustAccess` over the trust store; tests inject
fixed verdicts or a file-backed store.

## The creator surface

Both surfaces call the same store, validation, bounds, and creator rules.

### CLI

```
wisp schedules add    <project-dir> <name> (--cron <expr> | --at <minute>) --payload <json>
wisp schedules update <project-dir> <name> [--cron <expr> | --at <minute>] [--payload <json>]
wisp schedules enable <project-dir> <name>
wisp schedules disable <project-dir> <name>
wisp schedules remove <project-dir> <name>
wisp schedules list   [project-dir] [--json] [--dynamic]
```

- `add` requires exactly one timing flag and `--payload`; it prints
  `added <name> kind=<cron|once> expression="<...>" enabled=true state=active creator=project-owner`
  and exits `0`. Validation, duplicate-name,
  static-name collision, bounds, and not-found refusals exit `2`;
  unreadable/corrupt store or journal I/O exits `1`.
- `update` requires at least one of `--cron`/`--at`/`--payload` and
  refuses both timing flags together; prints `updated <name> …` with the
  resulting snapshot metadata.
- `enable`, `disable`, `remove` print a one-line result and exit `0`;
  an absent name, terminal schedule for enable/disable/update, or
  already-removed entry is a refusal (`2`).
- `list` without `--dynamic` keeps its existing static output (one line
  per static schedule, `invalid …` lines, exit `1` when any static file
  is invalid) and appends one line per dynamic entry
  (`{name} dynamic kind=<cron|once> expression=<...> next=<minute|never> enabled=<bool> state=<active|terminal> creator=<...> payload_bytes=<n> path=<dynamic-dir>`).
  With `--json` the existing object keeps `schedules` and `invalid` and
  adds `dynamic: [...]`; each dynamic object carries `name`, `kind`,
  `expression`, `next`, `enabled`, `state`, `creator`, and
  `payload_bytes` (metadata only, never payload text). `--dynamic`
  limits listing to the dynamic store (static discovery is skipped; a
  missing store is an empty dynamic list and creates nothing). Dynamic
  read errors are reported on stderr with exit `1`. `list` creates
  nothing.
- Static-file collision: a dynamic name equal to a static schedule name
  is refused by `add`/`update` (exit `2`), and `wisp schedules run`
  refuses such a store before opening a session/journal (exit `2`).
- These verbs are argv-only under the existing `wisp schedules` command;
  the registry, completion spec, usage lines, and pinned surface docs are
  updated together. `wisp schedules check` and `status` are unchanged.

### Model tool `tool/schedule`

- Opt-in built-in: enabled only by user-layer config
  `tools.builtins = schedule` (constant `BUILTIN_SCHEDULE`), never in
  the default catalog, exactly like `diagnostics`, `ask_question`,
  `web_fetch`, and `web_search`. Project-layer attempts are ignored with
  the existing notice.
- It flows through the ordinary catalog, hard-deny, approval policy,
  approval shapes, hooks, stubs, and journal path as every host tool.
  Approval covers the whole tool call (all actions share the one
  descriptor); v0 has no per-operation approval policy, and reads are
  not exempted from the session's approval policy.
- JSON arguments:
  - `action`: one of `create`, `get`, `list`, `update`, `enable`,
    `disable`, `remove`.
  - `create`: `name`, exactly one of `cron` or `at`, and `payload` (a
    JSON object matching the pinned input schema).
  - `update`: `name`, optional `cron` or `at` (not both), optional
    `payload` object; at least one of timing/payload is required.
  - `get`, `enable`, `disable`, `remove`: `name` only.
  - `list`: no other fields.
  - Any other field, missing required field, wrong type, or invalid
    value is refused with a named reason as the tool result.
- Results are bounded JSON text: `get` returns
  `{name, kind, expression, enabled, state, creator, payload}` (with the
  stored payload text); mutations return the metadata fields
  `{name, kind, expression, enabled, state, creator, payload_bytes}`;
  `list` returns `{schedules: [...]}` with the same metadata fields per
  entry and no payload text. No secrets are redacted because the payload
  is not secret by contract.
- The tool records creator `project-owner` and refuses every action when
  the session's project trust is `Never` (the same trust standing that
  makes the project's assets unread), with
  `project untrusted: dynamic schedules disabled (/trust always to load them)`.
  Fire-time checking still happens independently for every fire.

## What is not shipped (explicitly)

- **No hosted scheduler or daemon.** `wisp schedules run` is foreground
  only. Stop it and nothing fires, dynamic or static. There is no
  Vercel Schedules, no cloud trigger, no systemd unit, and no supervisor.
- **No distributed locks or cross-machine coordination.** One fire
  journal is one runner; the dynamic store serializes individual
  appends with its segment lock but does not elect a runner. Two
  runners on different session roots against one project produce two
  independent fire journals (and each fire's access check is recorded in
  the shared dynamic journal).
- **No cross-project sharing.** The dynamic store belongs to one project
  directory; nothing syncs or shares schedules across projects or
  machines.
- **No per-caller principals, multi-tenant identities, scopes, or
  account checks.** Multi-tenant creator access is Phase 4. v0 checks
  only the project's trust standing for the single project-owner
  creator.
- **No `invoke`.** The management tool and CLI do not offer an extra
  manual occurrence; a fire happens only on cadence.
- **No `preparePayload`, `approval` per-operation policies, named
  scopes, cursor pagination/limit, `validateExpression` provider hook,
  `occurrence.dispatched`/`occurrence.failed` events, or at-least-once
  retry/deduplication machinery.** A fire is one attempt with exactly
  one terminal; a failed fire is not retried.
- **No timezone selection, DST handling, or relative `delay` timing.**
  `cron` is timezone-free UTC-minute evaluation; one-time `at` is an
  absolute UTC minute.
- **No catch-up.** Starting the runner after a due minute does not fire
  it; only the current minute (plus durable deferred/resume fire facts)
  fires.
- **No isolation or approval inside a fire.** A fire is a headless
  session turn with the operator's ambient authority, exactly like a
  static schedule fire. Headless has no approver; a turn that needs
  approval fails its fire. The access check authorizes *whether the
  occurrence runs*, not what tools it may call.
- **No payload secrets or encryption.** Payloads are plaintext in the
  project journal and readable to anyone who can read the project.
- **No provider bundled for host schedulers.** `JournalScheduleProvider`
  is the only shipped backend; the trait is the seam for another.

## Failure semantics

| failure | what happens |
| --- | --- |
| create with bad name / timing / payload / creator | refusal naming the field; nothing journaled |
| create duplicate live dynamic name or static name collision | refusal; nothing journaled |
| create past live-schedule bound | refusal; nothing journaled |
| update with no timing or payload | refusal; nothing journaled |
| update/enable/disable on removed or terminal schedule | refusal; nothing journaled |
| remove absent name | refusal |
| stored payload fails re-validation at fire | no handler; terminal `failed` naming the validation error; one-time terminalised |
| creator trust denied or unreadable at fire | `trust-check` fact `allowed=false`; no handler, nothing delivered; terminal `failed` with the denial reason; one-time terminalised |
| trust-check fact cannot be written | no handler; terminal `failed` recording the failure; fail closed |
| handler returns `Err` | terminal `failed` with reason; recurring keeps cadence, one-time terminalised |
| runner killed mid-fire | next start settles `unknown` (never re-run); one-time terminalised by reconciliation |
| runner killed with a deferred dynamic fire pending | next start runs the deferred fire once before computing a new due set |
| runner killed between fire terminal and one-time terminalisation | restart reconciliation appends `schedule-terminal`; the settled minute never re-fires |
| dynamic journal corrupt/unreadable | reads and mutations refuse with a corruption/IO error; `list`/`run` fail loudly rather than reading it as empty |

## Where the proof lives

- `crates/schedules/src/dynamic.rs` — record codec and reducer,
  `JournalScheduleProvider`, bounds, and unit tests for
  create/list/update/enable/disable/remove, creator and enabled
  preservation, corrupt journal refusal, bounds, and terminalisation;
  `crates/schedules/src/payload.rs` — the pinned payload validator and
  its unit tests.
- `crates/schedules/tests/dynamic_fixtures.rs` — `ManualClock` fixtures
  with the real journal provider: recurring dynamic schedule fires once
  per due minute; one-time fires once then is terminal and never
  re-fires; creator is recorded; denied trust check records a fact,
  delivers nothing, and settles `failed`; remove/disable stops future
  fires; restart recovery (pending due resumes, settled minute never
  re-fires, deferred dynamic fire survives restart and defer-once holds
  beside static entries); cross-set name collision; payload re-validation
  refusal; bounds.
- `crates/cli/src/schedules_cli.rs` — `wisp schedules
  add|update|enable|disable|remove|list` and the trust-standing helper;
  `crates/cli/tests/dynamic_schedules.rs` — shipped-binary CLI surface
  tests (create/list/update/disable/enable/remove, refusal exit codes,
  payload/list JSON, no-create-on-list, static collision, argv
  completion/usage); `crates/cli/src/schedule_tool.rs` — `tool/schedule`
  parsing, execution, bounded JSON results, and unit tests (action
  parsing, creator output, trust refusal, static collision, bounds);
  `crates/cli/tests/optional_builtins.rs` — the opt-in `tools.builtins =
  schedule` workflow test.
- `crates/cli/src/authority.rs` — `creator_trust_standing` (and its
  explicit-store test) over the existing trust store; `crates/cli/src/
  schedules_cli.rs` and `crates/schedules/src/runner.rs` — runner
  integration, static/dynamic name-collision refusal, and projection of
  the dynamic store into `list`.
