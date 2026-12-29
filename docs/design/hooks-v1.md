# Hooks v1 — event maps, channel scopes, and session retirement

Status: implemented contract (additive over
[`hooks-tasks-v0.md`](hooks-tasks-v0.md) and
[`policy-hooks-v0.md`](policy-hooks-v0.md)). EVE-65's six session
events, four hook points, and fail-closed pre-dispatch permission
admission stay exactly as v0 defined them; v1 adds a declarative
per-file event map, the `*` wildcard over a closed fact vocabulary,
channel-scoped hook declarations, and a retire verdict that ends a
session with a journaled cause.

## Honesty bounds

- **Ambient user authority.** A hook handler is still a supervised
  plugin subprocess running as the operator's OS user with the
  operator's authority. Nothing here sandboxes hook code, confines its
  filesystem access, or adds a permission prompt around it.
- **No mutation of facts.** A hook observes a fact after the host has
  decided it; a hook cannot rewrite a tool result, edit args, replace
  the provider stream, or unsend a journaled frame. The only durable
  effect a hook can cause in v1 is a retirement record.
- **No network action from the hook contract.** The hook protocol has
  no network operation, no URL, no download, and no callback. A plugin
  handler can still do whatever its own plugin authority allows — that
  is the ambient-authority bound above, not a sandbox claim.
- **Receipts are a separate additive contract.** v1 itself kept no
  per-invocation journal; the bounded in-memory error log was all there
  was. Per-invocation receipts now ship in
  [`hook-receipts-v0.md`](hook-receipts-v0.md) — they add an audit
  record, never a verdict or authority.
- **No authored hook code in wisp files.** A hook declaration is data:
  the name, class, event map, and optional channel scope bind an
  existing plugin hook contribution to facts. The markdown body is
  operator notes and is never executed, compiled, or evaluated.
- **No isolation claim.** See `docs/design/safety-yolo-v0.md`.

## What v0 remains

The v0 surface is frozen and unchanged:

- `SessionEvent` values and wire names `session_started`,
  `turn_started`, `tool_completed`, `turn_completed`, `task_completed`,
  `session_finished`; flat bounded bodies on `hook/session` and
  `hook/observe`.
- Hook points `pre_tool`, `post_tool`, `turn`, `session`;
  `hook/pre_tool`, `hook/post_tool`, `hook/turn`,
  `hook/session`, `hook/observe` method names.
- Classes `permission`, `advisory`, `observer`; permission hooks are
  invoked only at pre-tool admission, and any permission failure —
  deny, timeout, transport death, plugin error, malformed reply —
  fails closed pre-dispatch before the tool runs.
- User-config subscriptions `hooks.<name> = permission|advisory|observer`
  in file order, validated against the active loadout's committed
  registry at loop open, project-layer `hooks.*` ignored.
- Observers are fire-and-forget: `try_notify` on `hook/observe` never
  blocks dispatch; an enqueue failure is recorded.

v1 changes none of those. A subscription built by `HookChain::build`
(and every existing test) behaves identically to v0: its event map is
`*` and its channel scope is any.

## Declarative hook files

A hook declaration is a markdown file under the project's
`.wisp-chat/hooks/` directory, following the repo's frontmatter
convention (`---` delimited `key: value` lines, as schedules, skills,
commands, and agents use).

```markdown
---
name: audit
class: advisory
events: session_started, turn_completed, tool_completed
channel: slack
description: Record lifecycle facts for the Slack audit trail
---

Operator notes only; this prose is never executed.
```

### Discovery rules

1. `.wisp-chat/hooks/` under the project root. A missing directory is
   an empty hook set, not an error.
2. Every regular file whose name ends in `.md` is a candidate. A
   directory, a symlink, a hidden file (leading `.`), and any other
   extension are **not** discovered.
3. Files are read in sorted path order. A discovered file that fails to
   parse **is a discovery error**: `wisp hooks list` prints it as an
   invalid entry and exits 1; a host building a chain from a set with
   one broken file refuses rather than running a partial set.
4. Two files declaring the same `name` is a discovery error naming both
   paths. The name is the subscription identity.
5. Frontmatter grammar: `key: value` lines between a leading `---`
   line and a closing line that is exactly `---`; blank lines and
   `#` comment lines are ignored; duplicate keys, unknown fields, a
   line without `:`, invalid field names, and unterminated quotes are
   refused; single- and double-quoted scalar values are unquoted with
   backslash/`''` escapes. CRLF is normalised to LF.
6. Body: operator notes, bounded at 8192 bytes. It is never parsed as
   code and never affects dispatch.

The file name is a convention (naming `audit.md` for `name: audit`), not
a second identity: like schedules, the declared `name` is the identity
and the file name is free, so two files can collide on `name` and be
refused by the duplicate rule.

### Fields

| field | required | rule |
| --- | --- | --- |
| `name` | yes | 1..=64 bytes of `[A-Za-z0-9._-]`; unique in the project |
| `class` | yes | `advisory` or `observer`; `permission` is refused (see below) |
| `events` | yes | comma-separated fact names from [the vocabulary](#hookable-facts), or `*`; at least one token; duplicates refused; unknown names refused naming the token |
| `channel` | no | `*`, `<adapter>`, or `<adapter>:<scope>`; adapter `[a-z0-9][a-z0-9._-]{0,31}`; scope `dm`, `channel`, or `thread`; omitted or `*` means any fact |
| `description` | no | one line, at most 200 bytes, shown by `list` |
| `enabled` | no | `true` (default) or `false`; a disabled file is listed, validated, and never enters a chain |

`class` is the subscription's declared class and must equal the
registered class of the hook contribution named `name` in the active
loadout (the same rule v0 config subscriptions use). A mismatch,
unknown hook name, or invalid declaration refuses chain construction
before the first call.

**Why `class: permission` is refused in a file.** A permission hook is
an admission gate: it is called only at `hook/pre_tool` before a tool
dispatches, and any failure denies. An event map describes facts that
have already happened, where a permission verdict can mean nothing —
the v0 rule is total (`permission_hooks_are_invoked_only_at_pre_tool_admission`).
Permission subscriptions therefore stay in user config
(`hooks.<name> = permission`), where fail-closed pre-dispatch admission
is unchanged. The declaration parser refuses `class: permission` with
its own reason; hand-constructed declarations with that class are
refused by `HookChain::build_declared`.

### Handler binding

The declaration names an existing hook subscription: the plugin that
contributed hook `name` (with the declared class) in the loadout
registry is the handler. The file supplies **which facts** reach it
(the event map) and **which channel conversations** they may come from
(the optional channel selector). No new plugin protocol, no new plugin
manifest field, and no execution of the markdown file is involved.

## Hookable facts

The vocabulary is closed in `hooks::FactName` (`crates/hooks/src/fact.rs`):
every fact a hook event map can name, and the exact wire `event`
discriminator for a hook fact frame. Adding a fact later is an additive
contract extension; existing `*` maps see it automatically. Renaming one
is an ABI break (a hook silently stops firing), so names are pinned.

A fact frame is a flat JSON object with `event` first, `session`
second, optional `channel` (the conversation key), and bounded flat
fields — the same strict shape and `MAX_SESSION_FIELD_BYTES` (128)
bound the six v0 session events use. Control characters in a field are
refused, not escaped; non-ASCII is kept verbatim. Generic field keys
are lowercase `[a-z0-9_]`, at most 32 bytes, unique, and may not be
`event`, `session`, or `channel`.

### Session hook facts (v0, frozen names)

| fact | producer | payload fields |
| --- | --- | --- |
| `session_started` | `SessionRuntime::start` | `session` |
| `turn_started` | `SessionRuntime::turn_started` | `session`, `turn` |
| `tool_completed` | `SessionRuntime::tool_completed`, session-bound `HookExecutor` | `session`, `tool`, `ok` (1/0) |
| `turn_completed` | `SessionRuntime::turn_completed`, session-bound `SteeringProvider` | `session`, `turn`, `outcome` |
| `task_completed` | `SessionRuntime` task drain | `session`, `task`, `label`, `status`, `bytes`, optional `error` |
| `session_finished` | `SessionRuntime::finish` | `session`, `outcome` (`retired` when a hook retired the session) |

### Session journal facts

These name the durable facts the loop and its journals write. The
host projects them from the journal; the vocabulary names them exactly.

| fact | source / schema |
| --- | --- |
| `session_phase` | `eve/session-phase-v0` (`RUNNING`, `WAITING_FOR_HUMAN`, `DONE`, `FAILED`) |
| `turn_marker` | `eve/loop-turn-v0` turn boundary marker |
| `message` | journal `EventKind::Message` (operator/model conversation message) |
| `call_admitted` | journal `EventKind::CallAdmitted` |
| `call_settled` | journal `EventKind::CallSettled` |
| `usage` | journal `EventKind::Usage` (`CallUsage` ledger frame) |
| `user_prompt` | `eve/chat-user-v0` operator prompt note |
| `steer_note` | `eve/chat-steer-v0` supervisor steered prompt |
| `cmd_note` | `eve/chat-cmd-v0` supervisor command receipt |
| `compaction` | `eve/loop-compact-v0` compaction summary |
| `context_cleared` | `eve/session-clear-v0` in-place clear boundary |
| `agent_tool_scope` | `eve/agent-tool-scope-v0` agent tool allowlist scope |
| `provider_failure` | `eve/provider-failure-v0` |
| `image_attached` | `eve/image-attached-v0` |
| `edit_receipt` | `eve/edit-receipt-v0` |
| `turn_provider` | `eve/turn-provider-v0` |
| `abandoned_branch` | `eve/loop-abandoned-v0` |
| `run_fact_call` | `eve/run-fact-v0` kind `call` |
| `run_fact_approval` | `eve/run-fact-v0` kind `approval` |
| `spend_attempt` | `eve/spend-attempt-v0` |
| `spend_reservation` | `eve/spend-reservation-v0` |
| `paid_reservation` | `eve/paid-reservation-v0` |

### Goal-ledger facts

| fact | source |
| --- | --- |
| `goal_opened` | `eve/goal-ledger-v0` `Opened` |
| `goal_progress` | `eve/goal-ledger-v0` `Progress` |
| `goal_completed` | `eve/goal-ledger-v0` `Completed` |
| `goal_blocked` | `eve/goal-ledger-v0` `Blocked` |

### Subagent handoff facts

| fact | source |
| --- | --- |
| `subagent_spawned` | `eve/subagent-handoff-v0` `Spawned` |
| `subagent_child_started` | `eve/subagent-handoff-v0` `ChildStarted` |
| `subagent_child_completed` | `eve/subagent-handoff-v0` `ChildCompleted` |
| `subagent_failed` | `eve/subagent-handoff-v0` `Failed` |
| `subagent_review_started` | `eve/subagent-handoff-v0` `ReviewStarted` |
| `subagent_review_completed` | `eve/subagent-handoff-v0` `ReviewCompleted` |

### Queue facts

| fact | source (`eve/queue-run-v0`) |
| --- | --- |
| `queue_run_opened` | `QueueRecord::RunOpened` |
| `queue_item_started` | `QueueRecord::ItemStarted` |
| `queue_item_settled` | `QueueRecord::ItemSettled` |
| `queue_run_closed` | `QueueRecord::RunClosed` |

### Schedule fire facts

| fact | source (`eve/schedule-fire-v0`) |
| --- | --- |
| `schedule_fire_due` | `FireRecord::FireDue` |
| `schedule_fire_started` | `FireRecord::FireStarted` |
| `schedule_fire_settled` | `FireRecord::FireSettled` |
| `schedule_fire_deferred` | `FireRecord::FireDeferred` |
| `schedule_fire_coalesced` | `FireRecord::FireCoalesced` |

### Channel seam facts

The typed channel seam (`crates/channels`, `looplib::channel`) has
three facts, built by `HookFact::channel_turn`, `HookFact::channel_decision`,
and `HookFact::channel_reply`:

| fact | source | channel scope | payload fields |
| --- | --- | --- | --- |
| `channel_turn` | `ChannelTurn` handed to `SessionSink::deliver` | the turn's `conversation` key | `receipt` |
| `channel_decision` | `ChannelDecision` handed to `SessionSink::decide` | the conversation supplied by the host, if any | `qid`, `allow` (1/0), `receipt` |
| `channel_reply` | `ChannelReply` handed to `Channel::deliver` | the reply's `conversation` key | `route` |

The inbound prompt text is deliberately **not** copied into a channel
fact: it is model-facing content already carried by the session turn
and journal, and hook frames carry bounded metadata, the same stance as
task output in v0. `ChannelDecision` in the v0 seam carries no
conversation field; a host that wants a decision fact channel-scoped
supplies the adapter's conversation key (`ConversationKey::key()`)
when constructing the fact. Without it the decision fact is unscoped
and only unscoped hooks receive it — no guessed adapter.

### What the dispatcher emits today

The vocabulary above is complete and `HookChain::fact` dispatches any
`HookFact` a host builds. `SessionRuntime` projects the six session
facts; the channel constructors build the three channel facts from
seam values; journal, goal, subagent, queue, and schedule facts are
vocabulary for a host that projects those journals (there is no
built-in journal-tailing watcher in this crate yet). None of this
changes the v0 interposition points: `hook/pre_tool`, `hook/post_tool`,
and `hook/turn` are still class-based calls, not fact events, and are
not filtered by event maps.

### `*` wildcard semantics

- `events: *` (including quoted `"*"`) matches every fact in the closed
  vocabulary, present and future: `EventMap::matches` is true for every
  `FactName` when the wildcard is set. Mixing `*` with names in one
  list is allowed and equivalent to `*`; the parser still refuses
  duplicate tokens and unknown names.
- Without `*`, only exactly named facts match. There is no prefix,
  suffix, or glob grammar (`turn_*` is an unknown event name and is
  refused, not interpreted) — a typo cannot become a silent filter
  that matches nothing or everything.
- An empty event list is a parse error; a hook with no events matches
  nothing by construction only if it is disabled, which is a distinct
  field.
- A hook without an event-map declaration (v0 `HookChain::build`,
  config `hooks.<name>`) has the implicit map `*`, so v0 behaviour is
  preserved byte for byte.
- Event maps narrow the **fact stream** (`hook/session` calls and
  `hook/observe` notifications). Non-matching advisory hooks are not
  called for that fact and non-matching observers are not notified;
  they are not recorded as errors.

## Channel-scoped hooks

A channel-scoped hook binds a declaration to one adapter or one
adapter scope through the optional `channel` field:

- `channel: slack` matches facts whose conversation key's adapter is
  `slack` (`slack:dm:...`, `slack:channel:...`, `slack:thread:...`).
- `channel: slack:thread` matches only Slack thread conversations.
- `channel: discord` matches only Discord facts, and never Slack ones.
- No `channel` (or `*`) matches every fact, including channel-less
  session/journal facts.
- A channel-scoped hook **never** matches a fact with no channel key,
  and never matches a fact from another adapter or scope. The scope
  check is exact on the parsed `<adapter>:<scope>:<id>` key: an
  unparsable or two-segment key fails closed (no match), and a key
  with a colon inside its id is split at the first two colons only.

This is wisp's equivalent of eve's channel `events` configuration: the
hook's `events` map lists the facts and its `channel` selector scopes
them to the channel, composed in the hook declaration rather than in
the adapter. The channel crate's configuration stays env-name-only
(`docs/design/channels-v0.md`), and the host sink and
`wisp channels serve` now ship in `crates/cli`
(`docs/design/channels-host-v0.md`); the v0 channel host does not yet
dispatch its turns, decisions, or replies into a hook chain, so a host
that wants hook coverage wires channel facts into the chain itself.
`HookFact::channel_turn`, `channel_decision`, and `channel_reply` are the
seam values it turns into facts; the scope comes from the adapter's own
conversation key.

## Session retirement

### Hook reply

An **advisory** hook answering the `hook/session` call may return a
retire verdict instead of the v0 note-only reply:

```json
{"verdict":"retire","reason":"policy violation","note":"optional note"}
```

Exact reply grammar on `hook/session`:

- v0 shapes remain valid and mean continue: `{}` or `{"note":"..."}`.
- `{"verdict":"continue"}` (optionally `note`; `reason` refused) means
  continue.
- `{"verdict":"retire"}` with optional `reason` and optional `note`
  means retire. No other keys are accepted; an empty `reason` is
  refused by the wire parser like an empty deny reason is.
- Permission hooks are never called for facts; observers receive the
  fire-and-forget `hook/observe` notification and have no reply, so
  only advisory hooks can retire.
- A malformed advisory reply stays fail-open and is recorded as
  `Malformed` against the hook and point, exactly as v0. A transport
  failure, timeout, or plugin error on an advisory fact call stays
  fail-open. Retire is a successful verdict, not an error-log entry.

Hook-supplied `reason` and `note` go through the same v0 `head`
sanitiser as all hook text (ASCII graphics and space only, truncated
to `MAX_HOOK_TEXT_CHARS` 300) and are stored bounded.

### Dispatch and ordering

- Fact dispatch runs advisory hooks in chain order (the order the
  chain was built; see [Ordering](#ordering)).
- The **first** retire verdict short-circuits the advisory loop: later
  advisory hooks are not called for that fact, matching the first-deny
  and first-stop rules. Earlier advisory notes on the same fact are
  kept in the returned notes; the retiring hook's optional `note` is
  also returned.
- Matching observers are still notified of the triggering fact (they
  observe that the fact happened); observers are not told a verdict and
  cannot change one.
- The chain latches the retirement (`HookChain::retirement` /
  `take_retirement`). `SessionRuntime` records it as the session's
  retirement and answers the same verdict through
  `FactOutcome`/`SessionEventOutcome`.
- No fact is dispatched for a retired session after the triggering
  fact except the terminal `session_finished` projected by `finish`;
  the runtime refuses further projections with `SessionError::Retired`.
  A retire verdict returned while handling `session_finished` is
  ignored — the session is already terminal and has no later fact to
  affect.

### What the session records

The retirement's **cause** is the hook that returned it:
`{"hook":"<name>","reason":"<bounded text or empty>"}`. The runtime
journals it in the session's durable journal as one custom envelope:

- schema `eve/hook-retire-v0`, plugin provenance `hooks`, `EventKind::Custom`;
- payload after the schema line is one flat JSON object with the exact
  keys `v` (1), `hook`, `reason`, `note`, and `event` (the triggering
  fact name);
- written with the session's locked segment writer and committed
  before the runtime reports the retirement (a durable cause, not just
  an in-memory flag).

`RetireJournal` owns the writer: `open(dir, session, branch)` opens
the session's `segments/` directory with the same locked writer
discipline as the queue, goal, and schedule journals; `append`
commits one record; `read_retirements(dir, session)` replays the
journal lock-free for readers and refuses malformed retire records
rather than reading them as empty. `SessionRuntime` takes an optional
`RetireJournal` through `with_retire_journal`; when one is attached,
the cause is appended as soon as retirement lands. If the append fails,
the method returns `SessionError::RetireJournal(reason)` and the
session stays retired — the runtime never un-retires a session because
its journal refused the record. A host that holds the session's own
writer implements the same seam by appending the same envelope.

### In-flight turns, tasks, and parked work

Retirement takes effect at the fact boundary; it cannot un-run an
effect that already settled.

- **In-flight turn.** A retire verdict can only arrive from a fact
  (for example `tool_completed` or `turn_started`). The host stops the
  running turn at the next cooperative boundary; the runtime marks the
  session retired and refuses new `turn_started`, `tool_completed`, and
  `turn_completed` projections with `SessionError::Retired`. The
  terminal record the host already needs is `session_finished` with
  outcome `retired`; the host does not project further turn lifecycle
  facts into the hook stream.
- **Owned background tasks.** Retirement requests cooperative
  cancellation of every active task (`cancel_all_tasks`). A worker
  that has not returned is still owned until it does; `poll_tasks` and
  `wait_for_tasks` keep reaping reports so `finish` can drain them,
  but they do not project `task_completed` facts after retirement.
  `finish` still refuses while active tasks remain
  (`SessionError::OutstandingTasks`), exactly as v0.
- **Parked work.** The runtime owns tasks, not approvals. A host that
  parks approvals, queued channel turns, or inbox commands must refuse
  new work for a retired session, drop queued follow-ups, and never
  auto-answer a parked approval: the retire verdict is a stop, not a
  consent. An unanswered park stays unanswered; answering a retired
  session's question is a host refusal.
- **Terminal event.** `finish(outcome)` on a retired session projects
  `session_finished` with outcome `retired` regardless of the caller's
  word, then marks the runtime finished. Exactly one terminal fact is
  delivered, as in v0.

## Ordering

- Discovery returns files in sorted path order; a declaration's
  frontmatter field order has no effect on dispatch.
- A host that composes both sources runs user-config `hooks.<name>`
  subscriptions in config file order, then discovered hook files in
  sorted path order, refusing a name declared by both before any call.
  `HookChain::build` preserves config order, `HookChain::build_declared`
  preserves declaration order, refuses duplicates inside one set with
  `BuildError::DuplicateHook`, refuses a permission declaration, and
  skips disabled declarations, and `HookChain::build_composed` combines
  both sources in that order and refuses a name declared by both with
  `BuildError::DuplicateHook`. The shipped session surfaces use the
  composed builder (`docs/design/hooks-wiring-v0.md`).
- Within a fact dispatch, advisory hooks run in chain order and the
  first retire short-circuits the rest; observers are notified after
  the advisory loop in chain order. `pre_tool` keeps permission hooks
  first in chain order (first deny or failure fails closed and
  short-circuits) then advisory hooks; `turn` keeps first-stop
  short-circuits; notes accumulate in chain order.
- Duplicate names inside one declaration set are refused with
  `BuildError::DuplicateHook` rather than letting two entries shadow
  each other.

## CLI surface

```
wisp hooks list [project-dir] [--json]
```

- Discovers and validates `.wisp-chat/hooks/*.md` under `project-dir`
  (default `.`). It creates nothing, starts no session or plugin,
  executes no hook code, and makes no network call.
- Text output: one line per valid declaration —
  `name class=<class> events=<list|*> channel=<scope|*> enabled=<bool> path=<path>` —
  then one `invalid <path>: <reason>` line per refused file. An empty
  set prints `no hooks under <project>/.wisp-chat/hooks`.
- `--json`: `{"hooks":[{"name","class","events":[...],"channel","description","enabled","path"}],"invalid":[...]}`;
  wildcard `events` renders as `["*"]`, an unscoped channel as `"*"`,
  and an invalid file's error as a string.
- Exit codes: `0` clean, `1` one or more invalid files, `2` usage
  error. `--help` prints the usage line and exits 0. Like channels and
  schedules, `hooks` is an argv-only command with a recorded decision
  in the registry.
- The declaration path is also available to Rust hosts through
  `hooks::declaration` (`HookSet::discover`, `discover_all`,
  `read_declaration`, `parse_declaration`), `HookChain::build_declared`,
  and `HookChain::build_composed`. `wisp exec`, `wisp chat`, `wisp
  serve`, and `wisp channels serve` compose declared hook files with
  user-config `hooks.<name>` subscriptions at session open
  (`docs/design/hooks-wiring-v0.md`); wiring the journal/queue/schedule/
  channel fact streams into the interactive CLI loop is still not part
  of this slice.

## What is not shipped (explicitly)

- **No ActiveTurnSnapshot / `ctx` inspection.** Wisp's hooks are
  subprocess RPC handlers, not authored code running inside a session
  process; there is no `ctx` object and no `Session.getTurnState()` /
  `ctx.activeTurn()` call a hook could make. Fact bodies carry their
  own bounded fields (turn number, tool name, status), but a hook
  cannot query live server-side turn state. That waits on a host state
  API or authored-code runtime decision, not on this crate.
- **No hook receipts in v1.** Per-invocation outcomes were not
  journaled in v1; receipt facts ship separately in
  [`hook-receipts-v0.md`](hook-receipts-v0.md).
- **No right to mutate facts or run network actions.** No arg/result
  rewrite, no provider replacement, no journal write except the
  retirement record above, no network operation in the hook contract.
- **No automatic journal tailer.** Queue, schedule, goal, subagent,
  and session-journal facts are in the vocabulary and dispatchable
  through `HookChain::fact`; a host projects them. The crate does not
  tail journals on its own.
- **No combined config+declaration builder beyond `build_composed`.**
  `HookChain::build` takes user-config subscriptions,
  `HookChain::build_declared` takes declaration files, and
  `HookChain::build_composed` takes both in config-then-declaration
  order, refusing a name declared by both before any call.
- **No hook emission from the channel host.** `wisp channels serve` and
  the host `SessionSink` ship in `docs/design/channels-host-v0.md`, but
  the v0 host does not yet build channel facts into a `HookChain`; the
  facts are constructible from seam values and dispatch correctly, and
  wiring the shipped host sink to emit them is a later slice.
- **No permission hooks in declaration files.** Permission admission
  stays in user config and keeps fail-closed pre-dispatch; event maps
  cannot turn a permission hook into a fact observer or a failing
  permission hook into an allow.
- **No heuristic active-turn snapshot.** See above: not implemented,
  and the report says so.

## Where the proof lives

- `crates/hooks/src/fact.rs` — `FactName` closed vocabulary parsing
  and exact wire names, `EventMap` wildcard/named/refusal rules,
  `ChannelScope` parsing and key matching, `HookFact` builders for the
  channel seam.
- `crates/hooks/src/declaration.rs` — frontmatter parser, field
  bounds, file discovery, free file names with duplicate-name
  detection, permission-class refusal, disabled files.
- `crates/hooks/src/wire.rs` — fact frame encoder, extended
  `hook/session` reply parser (`SessionReply`), retirement payload
  codec round-trips.
- `crates/hooks/src/retire.rs` — `RetireJournal` locked append,
  `read_retirements` lock-free replay, and malformed-record refusal.
- `crates/hooks/tests/hooks_v1.rs` — event-map matching (named,
  wildcard, non-matching), channel-scoped binding only on its channel's
  facts, declarative discovery/parse/refusal rules, retire verdict
  recorded with cause in a real session journal, retirement with an
  active task and refused post-retire turns/tasks, and negative
  fixtures keeping fail-closed permission pre-dispatch intact.
- `crates/cli/src/hooks_cli.rs` and `crates/cli/tests/hooks_decl.rs` —
  the `wisp hooks list` surface, JSON shape, exit codes, and
  read-only discovery; `crates/cli/src/argv_spec.rs` and the registry
  tests pin the argv-only entry and completion, and the comparison and
  Pi-gap claim tests pin the updated command counts.
