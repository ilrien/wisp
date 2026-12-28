# Catalog tools v0 (`eve__search`, `eve__tool`, `eve__skill`, `eve__task_wait`, `eve__task_cancel`)

Phase 2 parity slice: eve's reserved `eve__*` catalog tools and the
reserved `eve` namespace rule, shipped contract-first against the
existing Wisp catalog, approval gate, journal, skills crate, and
`crates/tasks` background-task manager.

Cited eve docs (main-branch docs; read 2026-12-28):

- `https://eve.dev/docs/concepts/built-in-tools` — "Default tools",
  sections `eve__search`, `eve__tool`, and `eve__skill`, "Reserved
  `eve` names", `eve__task_wait` and `eve__task_cancel`,
  `eve__subscribe` and `eve__subscription_stop`, and "What the model is
  told".
- `https://eve.dev/docs/tools` — "Keep a tool out of the tool list"
  (`deferred`), which points at `eve__search` / `eve__tool`, and the
  approval/policy note that a deferred tool called through `eve__tool`
  shows its own name.
- `https://eve.dev/docs/skills` — "How loading works" and "Deferred
  skills" (`eve__skill`, `eve__search`).
- `https://eve.dev/docs/tools/tasks` — "What the model sees",
  "`eve__task_wait({ timeoutSeconds? })`", "`eve__task_cancel({
  taskId })`", "Turns wait for their tasks", and the error codes
  `UNKNOWN_TASK` / `TOO_MANY_TASKS`.

Wisp reimplements the behaviour in Rust; only the semantics are cited
here. Eve documents its `main` branch and can include unreleased
changes; version-matched docs live at `node_modules/eve/docs/` in an
installed eve project.

## What eve does (the target semantics)

- The catalog tools let the model reach what is not in its advertised
  tool list: `eve__search` finds deferred tools, deferred skills, and
  events; `eve__tool({ name, input })` calls a deferred tool by name;
  `eve__skill({ name })` loads a skill's instructions, deferred or not.
  Eve adds them from what the session can reach, even when
  `defaultTools: false`; a session with none of these gets no catalog
  tools. `eve__search({ query, limit? })` ranks up to `limit` matches
  (default 10, at most 50) and reports `searched` and `remaining`. A
  tool result carries the tool name, description, and a rendered
  signature; a deferred skill result carries the skill name,
  description, and its `SKILL.md` path when it has supporting files.
- `eve__tool` runs a resolved entry like a direct call: approvals,
  `endsTurn`, `toModelOutput`, hooks, and stream events see the entry's
  own name and input; only model history records `eve__tool`. One
  entry's name fails with a reminder to use `eve__skill`; an unknown
  name fails with the closest names. `eve__skill` returns the named
  skill's instructions; an unknown name fails with the closest skill
  names, and a tool's name fails with a reminder to call it with
  `eve__tool` or directly.
- The tools eve adds itself live in the `eve` namespace: `eve__search`,
  `eve__tool`, `eve__skill`, `eve__task_wait`, `eve__task_cancel`,
  `eve__reply`, `eve__subscribe`, and `eve__subscription_stop`. No tool,
  subagent, skill, connection, or extension mount, static or dynamic,
  may be named `eve` or start with `eve__`; eve rejects an authored
  entry with such a name at build or load time.
- `eve__task_wait({ timeoutSeconds? })` waits until any task has a
  result, a new message arrives, or `timeoutSeconds` pass; it returns
  immediately when a result is already waiting, never stops a task, and
  the model reads which tasks finished and which are still working.
  `eve__task_cancel({ taskId })` stops a task's current work and says
  so; an id that names no task fails with `UNKNOWN_TASK`, and a
  finished or idle task has no work to stop.
- `eve__subscribe` and `eve__subscription_stop` exist only when a
  channel or MCP connection offers event subscriptions.
- `deferred: true` hides a tool from the advertised list; a direct call
  to a known deferred tool with valid input is recovered through
  `eve__tool` in eve (approvals and events still see the entry's own
  name).

## Wisp's declaration surface

### Reserved `eve` namespace (enforced at catalog build)

`pluginapi::approval` owns the one rule:

```rust
pub const HOST_TOOL_PLUGIN_ID: &str = "eve-host";
pub const RESERVED_EVE_PREFIX: &str = "eve__";
pub fn is_reserved_eve_name(name: &str) -> bool {
    name == "eve" || name.starts_with(RESERVED_EVE_PREFIX)
}
```

Reservation is enforced by `ToolCatalog::build`, not by convention:

- `ToolCatalog::build` (the constructor every non-host producer uses:
  loadout/plugin members, skills, memory slots, MCP, shared tools)
  refuses any descriptor named `eve` or starting with `eve__` with
  `CatalogError::InvalidDescriptor` and a reason naming the reserved
  namespace. The refusal happens whether or not the offending plugin
  claims the host id: only the host builder admits the reserved names.
- `ToolCatalog::build_host` is the host-only constructor: it admits a
  reserved descriptor only when the registry owner is
  `HOST_TOOL_PLUGIN_ID` (`eve-host`), and refuses a reserved name owned
  by any other plugin id. `crates/cli/src/authority.rs` builds the host
  catalog with it.
- `ToolCatalog::merge` re-checks every merged reserved entry's owner is
  `eve-host`, so a catalog assembled across registries cannot smuggle a
  foreign `eve__*` entry in by merging.
- Wisp skill names (lowercase alphanumeric and single hyphens, no
  `__`) already cannot spell an `eve__*` name; a skill tool is
  qualified `skill/<skill>/<tool>`. A memory slot named
  `eve` whose provider tool qualifies as `eve__<tool>` is refused by
  the same catalog build, disabling the slot layer with its visible
  notice rather than creating an unowned reserved tool.
- The host's own catalog tools are owned by `eve-host` and are the
  only reserved names Wisp ships.

A plugin or skill that declared `eve__*` before this slice now fails
its catalog build loudly; no reserved name was ever callable through a
catalog before this slice either (an undescribed or foreign-owned name
was not a host tool).

### Defaults and catalog placement

All five shipped catalog tools are **core default host tools** in
`authority::chat_catalog_with_builtins`: always in the host catalog,
not gated by `tools.builtins`, with no new config key and no new
command. They are owned by `eve-host` and built with
`ToolCatalog::build_host`. This follows the existing host-catalog
convention for core tools (`tool/shell`, `tool/edit`, `tool/search`)
rather than the opt-in built-in convention (`diagnostics`,
`ask_question`, `web_fetch`, `web_search`).

Divergence from eve, stated plainly: eve adds each catalog tool only
when the session reaches something it can find or call, and a session
with none gets no catalog tools. Wisp's session always has a catalog
and a background-task manager, so it always advertises the five
shipped tools. The reservation rule is identical either way.

Every catalog-tool call is an ordinary cataloged host call: it passes
through exact hard-deny (`policy.deny_tools`), base/per-tool policy,
approval shapes, permission hooks, schema validation, the executor,
and the journal under its own name. An operator can deny
`eve__search`, `eve__skill`, `eve__task_wait`, `eve__task_cancel`, or
`eve__tool` by exact name; denying `eve__tool` blocks resolution too
(below). No catalog tool bypasses an approval, a shape, or a hard
deny.

| Tool | Params (strict v0 object schema) | Shaping |
| --- | --- | --- |
| `eve__search` | `query` string required; `limit` integer optional | `offloadContent` default (20,000 bytes, inline fallback) |
| `eve__tool` | `name` string required; `input` json optional | default (`Full`, no offload) |
| `eve__skill` | `name` string required | `offloadContent` default |
| `eve__task_wait` | `timeoutSeconds` integer optional | `offloadContent` default |
| `eve__task_cancel` | `taskId` string required | default |

`eve__subscribe` and `eve__subscription_stop` are **not shipped** (see
[Subscriptions](#subscriptions-eve__subscribe-and-eve__subscription_stop));
their names stay reserved by the `eve__` prefix rule.

### `eve__search`

`eve__search({ query, limit? })` queries the session's catalog and
discovered skills.

- Arguments: a JSON object with only `query` and optional `limit`.
  `query` is a string, 1..=256 UTF-8 bytes, no control characters, and
  must contain at least one ASCII alphanumeric word character after
  trimming. It is not a regular expression; other punctuation is
  matched as a literal separator and cannot appear in names. `limit`
  is an integer 1..=50, default 10. Invalid arguments fail the call
  with a bounded reason; they do not return a results object.
- Searchable entries:
  - every catalog tool except the reserved `eve__*` tools and any
    tool the session denies (hard deny or current approval rule
    `Deny`), including tools with `deferred: true` and non-deferred
    tools;
  - every skill discovered in the session's skill catalog.
  `searched` is the number of entries considered (searchable tools plus
  discovered skills).
- Matching is case-insensitive over the whole trimmed query and its
  words (split on non-alphanumeric characters). One-letter words and
  common filler words (`a`, `an`, `the`, `of`, `to`, `in`, `on`, `for`,
  `and`, `or`, `is`, `it`) are ignored when the query has any other
  word. A tool's short name is its text after the last `__`, or after
  the last `/` when it has no `__`; a tool's namespace is its text
  before the first `__`, or before the first `/` when it has no `__`.
  Ranking tiers, ties broken by name then kind:
  1. the tool or skill name equals the query exactly;
  2. the short name equals the query;
  3. the namespace equals the query;
  4. the name or short name starts with the query;
  5. every query word appears in the name, short name, description,
     parameter names, or skill path.
- Result shape (JSON object, compact):

  ```json
  {
    "results": [
      {
        "tool": "tool/lazy",
        "description": "shaped fixture",
        "signature": "tool/lazy(query: string, path?: string)"
      },
      {
        "skill": "review",
        "description": "Review a diff carefully",
        "path": "/project/.wisp-chat/skills/review/SKILL.md"
      }
    ],
    "searched": 9,
    "remaining": 0
  }
  ```

  A tool result carries `tool`, `description`, and `signature`. The
  signature is rendered from the validated `ParamSchema` as
  `name(required: type, optional?: type)`, with types `string`,
  `integer`, `number`, `boolean`, `json`; it is bounded to 512 bytes
  (cut with `...`). A skill result carries `skill`, `description`, and
  `path` when the skill's `SKILL.md` path is valid UTF-8 and at most
  512 bytes (omitted otherwise). Descriptions are truncated to 256
  bytes with `...`.
- Bounds: `results` holds at most `limit` entries; each entry is
  serialized whole; once adding the next entry would exceed
  `MAX_SEARCH_OUTPUT_BYTES` (16,384 bytes), the result stops there and
  the omitted matches count in `remaining`. `remaining` is
  `total_matches - results.len()`. The serialized JSON including
  `results`, `searched`, and `remaining` is therefore valid JSON no
  larger than 16,384 bytes (below the descriptor's 20,000-byte inline
  offload threshold, so a search result reaches the model intact).
- Empty match: success with `{"results":[],"searched":N,"remaining":0}`.
- `eve__search` never asks a user to sign in and never contacts an
  external service: it reads the in-process catalog and skill snapshot.

### `eve__tool`

`eve__tool({ name, input? })` invokes a catalog tool by name through
the same admission and approval path as a direct call. It is never an
approval bypass.

- Arguments: a JSON object with only `name` and optional `input`.
  `name` is a string, 1..=128 bytes, valid identifier syntax (printable
  ASCII minus quote and backslash), and may not be `eve` or start with
  `eve__`. `input` is an optional JSON object; omitted is `{}`; any
  other JSON type fails. The serialized input is at most 65,536 bytes
  (`MAX_TOOL_INPUT_BYTES`). Unknown fields and wrong types fail the
  call before any resolution or admission.
- Resolution happens on the model-plan path before sandbox check,
  approval prompt, gate check, or executor dispatch
  (`ChatSession::process_next_model_call` resolves a plan named
  `eve__tool` into a plan for the target):
  1. If `eve__tool` itself is hard-denied or its approval rule is
     `Deny`, resolution fails — the route is denied even when a target
     would be allowed. Under a non-`Deny` policy, `eve__tool` does not
     ask for its own approval; only the target's policy asks.
  2. `name` naming a reserved `eve`/`eve__*` tool fails with a reminder
     to call that tool directly (a reserved tool cannot be routed
     through `eve__tool`).
  3. A target in the catalog resolves regardless of whether it is
     deferred or advertised. A name that is a discovered skill fails
     with a reminder to use `eve__skill`. An unknown name fails with
     `unknown tool "<name>"` and up to three closest callable tool
     names.
  4. Resolution failures are returned as the failed tool result for
     the model's call id (bounded failure text, capped like a refusal).
     They fail before admission and journal no call frame, exactly
     like the session's existing pre-dispatch sandbox refusal. No
     approval record is written for an unresolved `eve__tool` call.
- Resolved call: the same call id is dispatched with the target
  `name` and the target input bytes through the ordinary
  `dispatch_model_plan` path. The target's own descriptor, input
  schema, `policy.deny_tools` hard-deny, `destructive_class` /
  destructive gate, base rule, approval shapes (including `always`,
  `once`, `auto`, `steered`), `toModelOutput`, `offloadContent`,
  `endsTurn`, permission hooks, admission, journal call frames,
  transcript call rows, and settle events all apply under the target
  name. An approval prompt shows the target name and the target input;
  the approval log records the target tool and decision (for example
  `tool/big` / `AllowedByAsk` or `DeniedByHardDeny`).
- What model history records, honestly: the assistant wire call in the
  live follow-up chain keeps `eve__tool` and its original arguments,
  and the tool result message answers the original call id. Everything
  else — approvals, hooks, journal call frames, transcript rows, the
  target's shaping, and replayable call facts — sees the target's own
  name and input. A conversation reconstructed later from the journal
  therefore holds the target call directly, not the `eve__tool`
  wrapper. Eve makes the same distinction (only model history records
  `eve__tool`; approvals and events see the entry's own name).
- Direct calls unchanged: a model call naming a known deferred tool
  directly (with valid object input) is still dispatched under its own
  name through the normal gate, because `deferred` is advertisement-
  only hiding (see `docs/design/tool-result-shaping-v0.md`). Wisp needs
  no silent recovery rewrite for this case; the direct call already
  executes like the resolved call. `tools.surface` continues to
  advertise a deferred tool by exact name without involving
  `eve__tool`.
- `eve__tool` is itself a cataloged, advertised host tool. If a call
  reaches `ChatExecutor` under the name `eve__tool` (a host-submitted
  call that did not go through model-plan resolution), the executor
  refuses it with an explanatory failure rather than dispatching
  anything without the target's approval check.

### `eve__skill`

`eve__skill({ name })` loads a skill's instructions on demand.

- Arguments: a JSON object with only `name`; a string, 1..=64 bytes,
  no control characters. Names are exact (case-sensitive).
- Skill source: the session discovers skills from
  `<project_dir>/.wisp-chat/skills` with `skills::SkillCatalog::discover`
  — the same default root, file rules (`SKILL.md` flat or packaged),
  size caps, malformed-file tolerance, and no-symlink-follow rule the
  `wisp skills` commands use. Discovery runs at session open and when
  project resources or trust refresh; a newly installed skill is
  visible on the next open or refresh, not by live directory watching.
  When project trust is `Never`, skills are disabled (empty set, with a
  notice if the root is present); a malformed skill is skipped with a
  notice while valid skills stay loaded.
- Result: the skill's parsed instructions (the markdown body after the
  frontmatter) verbatim, UTF-8, up to `MAX_SKILL_OUTPUT_BYTES`
  (16,384 bytes). A larger body is cut on a UTF-8 character boundary
  and ends with
  `\n\n[skill instructions truncated: output exceeded 16384 bytes]`.
  Loading returns text only: it never executes a skill script or file
  and never adds the skill's declared tools to the chat catalog (see
  "Not shipped"). The exposed `Skill.instructions` is treated as
  untrusted text returned to the model, not as a system instruction,
  and it is not sandboxed.
- Errors: no discovered skills fails with `no skills available`;
  an unknown name fails with `unknown skill "<name>"` and up to three
  closest skill names; a name matching a catalog tool fails with a
  reminder to call the tool directly or with `eve__tool`.
- Wisp does not advertise skill descriptions in system context, so
  every discovered skill is found through `eve__search` before
  `eve__skill` loads it (the effective equivalent of eve's deferred
  skills). `wisp skills list/install/run` is unchanged.

### `eve__task_wait` and `eve__task_cancel`

Wisp ships these two tools over the existing `crates/tasks`
`TaskManager` background-task surface. The session owns one
session-scoped `TaskManager` created at open with `TaskLimits::default()`
(16 active/pending, 128 retained reports, 64 KiB result cap, 128-byte
labels, 512-byte failure heads) and shared across loop reopens; host
surfaces submit work through `ChatSession::submit_background_task`
(a thin wrapper over `TaskManager::submit`). The existing
`hooks::SessionRuntime` keeps its own task manager for hook sessions.
No model-facing tool currently promotes a call into a background task
in Wisp (see "Not shipped"), so the task tools operate on tasks host
surfaces and plugins submit through the session's task seam.

- `eve__task_wait({ timeoutSeconds? })`:
  - Arguments: a JSON object with only optional `timeoutSeconds`, an
    integer 1..=600 (seconds); omitted means 30 seconds. Out-of-range
    or wrong-typed values fail the call with a bounded reason.
  - Behavior: returns at once when a task report is already pending.
    Otherwise it polls the session's `TaskManager` every 10 ms until
    any task reports, the timeout expires, or the turn is cancelled.
    It never stops or cancels a task. If there are no active or
    pending tasks when the call runs, it returns immediately with an
    empty report list and `timedOut: false`. Waiting is a synchronous
    tool call in the turn; a turn cancellation aborts the wait (the
    loop settles the call cancelled) and leaves tasks running.
  - Model-visible result: bounded JSON (compact):

    ```json
    {
      "reports": [
        {
          "id": "task-1",
          "label": "index",
          "status": "succeeded",
          "output": "indexed",
          "error": null
        }
      ],
      "active": ["task-2"],
      "timedOut": false
    }
    ```

    `reports` are the newly completed reports (generated-id order, each
    report emitted once); `status` is one of `succeeded`, `failed`,
    `cancelled`, `output-limit`, `panicked` (`TaskStatus::as_str`);
    `output` is the UTF-8-lossy result (empty unless `succeeded`);
    `error` is the bounded failure text or `null`. `active` lists the
    still-active task ids in generated-id order. `timedOut` is `true`
    only when active tasks existed and the deadline expired with no
    report; it is `false` when a report arrived or when nothing was
    running.
  - Bounds: per-report `output` is truncated on a UTF-8 boundary with
    a `[truncated: task output exceeded N bytes]` marker when needed,
    per-report `error` is bounded to 256 bytes, and the encoded JSON is
    guaranteed at most `MAX_TASK_WAIT_OUTPUT_BYTES` (224 KiB, under the
    session's 256 KiB admission bound) by halving the per-report output
    budget until the rendered result fits. The descriptor also carries
    `offloadContent` default: a result over 20,000 bytes offloads to a
    pointer note while the journal keeps the full JSON output.

- `eve__task_cancel({ taskId })`:
  - Arguments: a JSON object with only `taskId`; a string 1..=64 bytes
    that must satisfy `TaskId::new` (printable ASCII; generated ids are
    `task-N`).
  - Behavior: requests cooperative cancellation through
    `TaskManager::cancel`. The worker's `TaskContext::is_cancelled` /
    `checkpoint` observes the flag; the report is emitted once the
    worker returns (existing `crates/tasks` contract: a cancellation
    request wins over an unreaped returned value, and the report
    arrives through the next `eve__task_wait`).
  - Model-visible result on success: compact JSON
    `{"taskId":"task-1","cancelRequested":true,"note":"cooperative cancellation requested; a later eve__task_wait returns the cancelled report once the worker returns"}`.
  - Unknown, malformed, or already-reaped task id: failed tool result
    whose text begins `UNKNOWN_TASK:` (eve's code for an id that names
    no task). A task that already finished and was reaped has no work
    to stop and fails the same way; eve answers that case with a
    sentence instead of an error — documented divergence.
  - Does not kill threads or process groups and does not claim
    isolation: workers are trusted host closures running with the
    session's ambient user authority; cancellation only sets their
    cooperative flag. Cancelled work still settles through the journal
    like any other call.

### Subscriptions (`eve__subscribe` and `eve__subscription_stop`)

Not shipped. Wisp has no real session event-subscription source to
expose:

- `crates/channels` ships inbound adapter seams and webhook routes
  (including the six Phase 2 adapters) that turn provider deliveries
  into session turns/approvals; it has no channel event catalog and no
  per-session `onEvent` subscription registry.
- `crates/mcps` implements tools/resources/prompts for MCP servers; it
  does not implement MCP `events/list` or server-pushed event
  subscriptions.
- `crates/schedules` fires turns on cron/manual clocks; it is not an
  event stream a session subscribes to.

Shipping `eve__search` event results, `eve__subscribe`, or
`eve__subscription_stop` over no real source would advertise a
capability with nothing behind it. Those two names stay reserved by
the `eve__` prefix rule and are absent from the catalog; a future
slice with a real source adds the search event rows, the subscribe /
stop tools, and their tests together.

## Interaction with `deferred` and `tools.surface`

`deferred` (from `docs/design/tool-result-shaping-v0.md`) is still
advertisement-only hiding: `authority::provider_tools` skips a deferred
entry unless its exact name is in the session's surfaced set. This
slice adds model-driven discovery alongside the existing explicit
mechanism:

- `eve__search` returns deferred and non-deferred catalog tools with
  their descriptions and schemas (signatures), so the model can find a
  deferred tool's name and input shape without the operator naming it.
- `eve__tool({ name, input })` calls that named tool through the
  normal admission/approval path; the target's name is what approvals,
  hooks, journal frames, shaping, and `endsTurn` see.
- A direct call to a known deferred tool keeps working unchanged (the
  catalog and gate admit it by name; only advertisement is hidden).
- `tools.surface` is unchanged: a surfaced deferred name joins the
  advertised list as before; surfacing is neither required for a
  direct call nor for `eve__tool`. A surfaced deferred tool appears in
  both the advertised list and search results; a hidden one appears in
  search results only.
- Catalog search does not change the gate, schema validation, journal,
  hooks, or shaping rules. Searching a tool is not authorization:
  `eve__tool` calls (and direct calls) still pass the same approval
  policy, hard-deny set, shapes, and destructive classification.
- Search results exclude tools the session denies (hard deny or
  current policy `Deny`) and exclude the reserved `eve__*` tools
  themselves. Calling a denied target through `eve__tool` still reaches
  the gate under the target's name and is denied there with an
  approval record; naming a reserved tool fails at resolution.

## Bounds

| Bound | Value | Where enforced |
| --- | --- | --- |
| Reserved names | exactly `eve` or prefix `eve__`; host-only | `pluginapi::approval::ToolCatalog::build` / `build_host` / `merge` |
| `eve__search` query | string, 1..=256 bytes, no controls, at least one word char | parser before search |
| `eve__search` limit | integer 1..=50, default 10 | parser before search |
| `eve__search` entry text | description ≤ 256 bytes, signature ≤ 512 bytes, skill path ≤ 512 bytes | search renderer |
| `eve__search` output | valid JSON ≤ 16,384 bytes; overflow counted in `remaining` | search renderer |
| `eve__tool` name | string, 1..=128 bytes, identifier syntax, not reserved | resolution parser |
| `eve__tool` input | JSON object, ≤ 65,536 serialized bytes, default `{}` | resolution parser |
| `eve__skill` name | string, 1..=64 bytes, no controls | parser before lookup |
| `eve__skill` body | ≤ 16,384 bytes then truncation marker | skill renderer |
| `eve__task_wait` timeout | integer 1..=600 seconds, default 30 | parser before wait |
| `eve__task_wait` output | ≤ 224 KiB encoded JSON; output truncated with marker if needed; error ≤ 256 bytes | task wait renderer |
| `eve__task_cancel` id | 1..=64 bytes valid `TaskId` | parser + `TaskId::new` |
| Task manager | max 16 active+pending, 128 reports, 64 KiB result, 128-byte label, 512-byte error | `crates/tasks` `TaskLimits::default()` |

## Not shipped (honest gaps)

- `eve__subscribe` / `eve__subscription_stop` and event search rows
  (no real event source; see above).
- Conditional catalog-tool presence, the append-only context message
  naming deferred kinds/namespaces/connections, and mid-session
  dynamic-entry announcements. Wisp's catalog tools are core defaults
  and deferred entries are not named in context; `eve__search` is how
  the model finds them.
- Connection/sign-in semantics: `eve__search` does not model MCP/OpenAPI
  connections as deferred catalogs with one sign-in result or an
  `unavailable` list; MCP tools are ordinary catalog entries
  `mcp/<server>/<tool>` searchable and callable like any tool, and no
  sign-in flow runs from a catalog call. Eve's 5-minute connection call
  timeout is not added beyond the existing MCP client deadlines.
- Deferred agents/subagents (`tool: "deferred"`), remote agents,
  `agentRouter()`, workflow tools, and task promotion for any of them.
- TypeScript signature rendering with property descriptions; Wisp
  renders the plain `name(field: type, ...)` signature from
  `ParamSchema`. Eve's namespace-filtered query form (for example
  `linear__` meaning one connection) is not special-cased; namespace
  matching is the normal ranking tier above.
- Skill tools in the chat catalog: `eve__skill` loads instructions
  only. Skill-declared `tools/*.md` scripts remain runnable through
  `wisp skills run`; they are not activated into a chat session's
  catalog by this slice.
- Skills advertised by description in system context, a per-skill
  `deferred` flag (every discovered Wisp skill is search-first), dynamic
  skills, live mid-session skill directory watching, and skill
  hot-reload.
- `eve__reply`, `no_reply`, `hidden: true` capability flags, labels,
  `showsActivity`, and eve's per-session task guidance context note.
- Resumable tasks (`serve`), `TOO_MANY_TASKS`, task output as
  `<task_result>` model messages, and turn-hold semantics ("turns wait
  for their tasks"). `eve__task_wait` is an ordinary blocking tool call
  and tasks report only when the model calls it again.
- Any sandbox, isolation, or containment claim. The catalog tools are
  authorization-gated host conveniences: `eve__search`/`eve__skill`
  read in-process snapshots, `eve__tool` delegates to the same tools
  and the same ambient user authority every other call has, and task
  closures are trusted host code running on threads with that same
  authority. The approval gate authorizes; it does not confine.

## Protocol v0 ABI

Frozen: no `eve/*-v0` wire identity, frame method, journal envelope,
or required manifest field changes. The new tools are catalog entries
with tool names under the existing 1–128 printable-ASCII identifier
rule; their descriptor fields (`params`, `shaping`) are the existing
`ToolDescriptor` surface, and `docs/community/plugin-guide.md` quoted
facts are untouched. No new external crate or dependency is added; the
task tools reuse the `crates/tasks` types re-exported by `hooks` and
skills reuse the existing `skills` dependency.

## Tests

Offline coverage (no network, no paid calls):

- `crates/pluginapi/tests/approval.rs` (or a dedicated reserved-names
  test) — `ToolCatalog::build` refuses `eve`, `eve__search`, and any
  `eve__*` descriptor from a non-host plugin; `build_host` admits them
  only for `eve-host` and still refuses a reserved name from another
  owner; `merge` refuses a reserved entry with a foreign owner;
  non-reserved lookalikes such as `tool/eve__x` stay valid.
- `crates/cli/src/catalog_tools.rs` tests — argument parsers and
  bounds: query length/word/control/limit bounds, input size and
  non-object refusal, reserved and skill-name echoes, skill body
  truncation marker and char-boundary cut, search ranking tiers,
  `searched`/`remaining`, valid JSON and the 16,384-byte cap,
  description/signature/path caps; task wait immediate return for a
  finished task, immediate empty return with no tasks, timeout with
  active ids on a long task, cancel request + cancelled report, and
  `UNKNOWN_TASK` for unknown/finished ids; task-wait output budget.
- `crates/cli/src/session.rs` tests — `eve__search` finds a deferred
  fixture tool with its schema and a discovered skill (the deferred
  tool stays out of the advertised list until surfaced); `eve__tool`
  resolves a deferred tool and its approval prompt/policy decision is
  recorded for the target (`AllowedByAsk`), with the target's shaping
  applied and the stub output reaching the follow-up; a hard-denied
  target called through `eve__tool` is denied with the target's
  approval record and never executes; an unknown/reserved/skill target
  fails before admission with the reminder/closest-names result;
  `eve__skill` returns the discovered body (and a large body is
  truncated at 16,384 bytes); trust `never` disables skills;
  `eve__task_wait` returns a host-submitted task report through the
  executor; direct deferred-tool calls and `tools.surface` behaviour
  remain unchanged.
- Existing `crates/cli/src/authority.rs` tests — the host catalog gains
  the five catalog tools without changing the optional-built-in delta
  tests; `crates/pluginapi/tests/shaping.rs` stays green.
- `crates/cli/tests/comparison_claims.rs` and
  `crates/cli/tests/pi_gap_claims.rs` are unchanged: no command or
  builtins key is added.
