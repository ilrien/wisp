# Session state v0 — durable state slots and the session context surface

Status: implemented contract (eve.dev parity, Phase 4.8 slice). Additive
over the durable journal in `crates/looplib` and `crates/corelib`, the
opt-in host-tool catalog in `crates/cli/src/authority.rs`, and the
declarative-asset conventions of
[`dynamic-capabilities-v0.md`](dynamic-capabilities-v0.md). Eve's
`defineState(name, initial)` declares typed per-session state once at
module scope and persists it across step boundaries; its `ctx` runtime
carries session identity, turn metadata, and lineage into tool executors,
hooks, and channel handlers, and session views/selectors read the same
session state across surfaces. The **same owner posture** applies here:
Rust-native, declarative, offline-testable, with the journal as the only
source of truth. No authored code and no embedded interpreter ship.

## Claim

A project may declare named session state slots as markdown assets under
`.wisp-chat/state/*.md`. Each slot has a declared JSON initial value and a
per-slot byte bound. The optional built-in `tool/state` (user config
`tools.builtins = state`) lets a turn `get`, `set`, or shallow-`update` a
declared slot, and read a bounded `view` projection of the session's
context and slots.

Every successful `set` or `update` journals one durable
`eve/state-set-v0` fact. A reopened session reconstructs each declared
slot from the journal — last fact wins — so the value survives process
death, restart, and restore. The initial value in the declaration applies
only while the journal holds no fact for that slot. Bounds, unknown
slots, unknown fields, malformed declarations, and oversized values fail
closed as failed tool calls with named reasons; none of them crashes a
turn or widens authority.

The same slice adds the executor-side session context: a loop-dispatched
tool call now carries a `SessionContext` (session id, branch id, and the
turn number) on `ExecutorCtx`, readable with `ctx.session()`. The
`tool/state` `view` operation projects that context beside the declared
slots; it is the documented read projection v0 ships.

With no declarations and the built-in disabled, sessions are byte-for-byte
unchanged.

## Declaration form and discovery

A declaration is a markdown file under the project's `.wisp-chat/state/`
directory, following the repo's frontmatter convention (`---` delimited
`key: value` lines, as dynamics, hooks, schedules, skills, and commands
use):

```markdown
---
name: progress
initial: {"step": 0, "notes": []}
max_bytes: 2048
description: Durable progress for the current session
---

Operator notes only; this prose is never executed.
```

### Discovery rules

1. `.wisp-chat/state/` under the project root. A missing directory is an
   empty slot set, not an error.
2. Every regular file whose name ends in `.md` is a candidate. A
   directory, a symlink, a hidden file (leading `.`), and any other
   extension are not discovered.
3. Files are read in sorted path order. Discovery collects valid slots and
   invalid files; an invalid file never partially applies.
4. Two files declaring the same `name` is a discovery error naming the
   slot and both paths; neither enters the slot set.
5. More than `16` candidate slots is a discovery error; the whole set is
   invalid.
6. Frontmatter grammar mirrors the dynamics/hooks assets: `key: value`
   lines between a leading `---` line and a closing line that is exactly
   `---`; blank lines and `#` comment lines are ignored; duplicate keys,
   unknown fields, a line without `:`, invalid field names, and
   unterminated quotes are refused; single- and double-quoted scalar
   values are unquoted with backslash/`''` escapes; CRLF is normalised to
   LF.
7. Body: operator notes, bounded at 8192 bytes. It is never parsed as code
   and never affects state.
8. Project trust `never` skips loading declared slots (like declared hooks,
   skills, and dynamics): the slot set is empty and no fact is written.
9. **Any** invalid declaration (or duplicate, or count overflow) invalidates
   the whole set: every `tool/state` operation fails closed with a reason
   naming the offending file and field, and the journal is left untouched.

The file name is a convention only: the declared `name` is the identity.

### Fields

| field | required | rule |
| --- | --- | --- |
| `name` | yes | 1..=64 bytes of `[A-Za-z0-9._-]`; unique in the project |
| `initial` | no | one JSON value in the provider JSON subset; default `null`; encoded compactly at most the slot's `max_bytes` |
| `max_bytes` | no | integer in `64..=16384`, default `4096`; the bound on one encoded slot value |
| `description` | no | one line, at most 200 bytes |

## Operations: the opt-in `tool/state`

Opt-in through the user layer's `tools.builtins = state`; the tool is not
in the default catalog, is not advertised when the option is off, and runs
through the same catalog, hard-deny, approval, sandbox, hook, and journal
paths as every host tool. The tool arguments are exact JSON:

- `{"op":"get","slot":"<name>"}`
- `{"op":"set","slot":"<name>","value":<any JSON value>}`
- `{"op":"update","slot":"<name>","patch":{...}}`
- `{"op":"view"}`

No other fields are accepted; a missing, unknown, or mistyped field fails
as a normal failed tool call with a named reason.

### Semantics

- **get** returns the slot's current value and its revision (`0` while the
  initial value is still in force; `1` for the first successful `set` or
  `update`; increments per successful mutation).
- **set** replaces the slot's value with the encoded argument, validates it
  against the slot's `max_bytes`, and journals one `eve/state-set-v0` fact.
- **update** is a **shallow** JSON-object merge: the current value must be
  a JSON object, `patch` must be a JSON object, a present member replaces
  the same-named member, and a `null` member removes that key. The result
  is validated against `max_bytes` and journals one fact. Nested objects
  are replaced whole, never recursively merged.
- **view** returns a read projection of the session context and every
  declared slot in sorted slot-name order.

### Results

Success results are exact compact JSON:

- get/set/update:
  `{"status":"ok","op":"get","slot":"progress","revision":1,"value":...}`
- view:
  `{"status":"ok","op":"view","session":"chat","branch":"b","turn":2,"slots":[{"slot":"progress","revision":1,"value":...}]}`

Failures are ordinary failed tool calls (`ToolError::Failed`) carrying one
named reason. Every refusal — unknown slot, invalid declaration set,
oversized value, non-object `update`, malformed JSON — names the field or
slot it refused.

## Durability model

The journal is the source of truth. Each successful `set` or `update` by
`tool/state` records a pending fact and the session appends and commits
one `eve/state-set-v0` custom frame immediately after the call settles,
through the loop's schema-tagged `Custom` envelope
(`crates/looplib/src/lib.rs`), so the frozen protocol v0 event-kind
identities are untouched.

Payload (compact JSON, at most 32768 bytes):

```json
{"slot":"progress","revision":1,"value":{"step":1,"notes":[]}}
```

- `slot` is the declared slot name.
- `revision` is the slot revision the mutation produced.
- `value` is the complete slot value after the mutation.

Reconstruction rules on session open, reopen, `/new`, and restore, after
journal replay:

- The session reads every `eve/state-set-v0` frame in journal order. For a
  declared slot, the last well-formed fact wins and sets both the live
  value and its revision. Facts for undeclared slots are ignored (the
  declaration set is authoritative about what is exposed).
- A malformed fact body is ignored; the journal remains intact and the
  slot keeps the last well-formed value (or its initial value).
- A slot with no fact keeps its declared `initial` value at revision `0`.
- If the journal refuses the fact for a mutation (for example a storage
  quota error), the session reports it and rolls the slot back to its last
  journaled value: a value that is not in the journal is not the truth.
- Restoring a checkpoint rewinds the journal, and state is reconstructed
  from the restored journal: facts written after the checkpoint no longer
  apply.

## Bounds

| bound | value |
| --- | --- |
| declaration file | 16384 bytes |
| slot name | 64 bytes |
| slots per project | 16 |
| slot value (`max_bytes`) | default 4096, ceiling 16384 |
| description | 200 bytes |
| declaration notes body | 8192 bytes |
| state-set fact payload | 32768 bytes |
| `view` result | 65536 bytes (refused when larger) |

No loops, no expressions, no arbitrary code, no network or filesystem
access from a slot operation beyond reading declarations at open and
journal replay.

## The `ctx` surface

The executor context now carries the session identity the loop already
owns. `crates/looplib` exposes:

```rust
pub struct SessionContext {
    pub session: SessionId,
    pub branch: BranchId,
    pub turn: u32,
}
```

`ExecutorCtx::session()` returns `Option<&SessionContext>`: `Some` for a
loop-dispatched call, with the current turn number (`AgentLoop::next_turn`
at dispatch time) and the loop's branch id, and `None` for the
`ExecutorCtx::for_tests()` handle. Every executor arm — host tools, plugin
tools, and future executors — can read it without changing the
`ToolExecutor` trait. Hook dispatch and channel handlers keep their
existing fact shapes in v0 (see honest limits).

The `tool/state` `view` operation is the session-view/selector read
projection: one documented JSON document carrying the context
(`session`, `branch`, `turn`) and every declared slot with its revision
and value. It is deliberately the only selector surface v0 ships; there is
no query language.

## Fail-closed behaviour

- An invalid declaration file (or duplicate, or more than 16 slots)
  invalidates the whole slot set; every operation refuses with the
  discovery reason and journals nothing.
- An operation naming an undeclared slot refuses before any mutation.
- A value (or update result) over the slot's `max_bytes` refuses before
  any mutation and journals no fact.
- `update` on a non-object current value or with a non-object patch
  refuses before any mutation.
- A value that is not valid JSON in the provider subset refuses; the
  declaration's `initial` is validated the same way at load.
- A failed journal write rolls the slot back to its last journaled value
  and surfaces the error; it never leaves an unjournaled value authoritative.
- A refused call never crashes the turn and never widens authority. The
  ordinary catalog and approval gate still decide whether the tool runs at
  all.

## Honest limits and explicitly not shipped

- **No authored code.** There is no `defineState` function body, no
  TypeScript/JavaScript runtime, no computed initializers, and no user
  expressions. Slots are declared JSON values mutated only through the
  exact operations above.
- **No typed schema beyond JSON.** Values are any JSON value the provider
  subset parses; there is no per-field type system, validation schema, or
  migration engine. The declaration fixes the initial value and bound only.
- **No cross-session or tenant state.** Slots are per-session; there is no
  shared/global slot scope, tenant partition, or replication.
- **No hook or channel `ctx` forwarding yet.** The `ctx.session()` snapshot
  reaches tool executors. Hook frames and channel handlers keep their
  existing wire shapes; forwarding the context into hook facts or channel
  turn metadata would change those pinned contracts and is not shipped.
- **No selector language or HTTP/CLI state surface.** The read projection
  is the `tool/state` `view` result; there is no new CLI command, no
  `wisp session --context` subcommand, and no `wisp serve` route for slots.
- **No `ctx.memo`.** There is no cross-call memo cache; a durable memo
  would be its own contract.
- **No dynamic slot set.** Declarations are discovered at open/refresh
  (`/reload`, `/new`, restore, resume); there is no runtime slot creation
  or deletion.
- **No isolation claim.** The tool runs with the session's existing
  ambient authority posture (`docs/design/safety-yolo-v0.md`).

## Regression coverage (shipped with the implementation)

- `crates/cli/src/state_slots.rs`: declaration parsing and refusals
  (unknown fields, duplicate slots, bad names, invalid initial JSON,
  out-of-range `max_bytes`), discovery of sorted files with invalid/duplicate
  reporting, `get`/`set`/`update`/`view` result shapes, bounds refusals,
  unknown-slot refusals, shallow-merge semantics, fact encoding/decoding,
  and reconstruction from facts.
- `crates/looplib`: `eve/state-set-v0` append/schema coverage and a
  scripted-executor test that the loop-dispatched `ExecutorCtx` carries the
  session context (id, branch, turn).
- `crates/cli/src/session.rs`: declare → default `get` → `set` → journal
  fact → reopen reconstruction; unknown slot refused; oversized value
  refused; the tool goes through the approval gate under `Ask`; the
  built-in is absent from the default catalog and present when enabled.
- `crates/config`: `tools.builtins = state` validates as a known built-in,
  including the unknown-built-in diagnostic listing.
