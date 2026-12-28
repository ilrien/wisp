# Tool result shaping v0 (`toModelOutput`, `offloadContent`, `endsTurn`, `deferred`)

Phase 2 parity slice: eve's tool-result shaping and deferral fields.
Contract first; the host path lands against this document.

Cited eve docs (main-branch docs; read 2026-12-28):
`https://eve.dev/docs/tools` (sections "Shape what the model sees with
`toModelOutput`", "Keep large results out of context with
`offloadContent`", "End the turn after a tool call", "Keep a tool out of
the tool list"), and `https://eve.dev/docs/concepts/built-in-tools`
(sections `eve__search`, `eve__tool`, and `eve__skill`, and `no_reply`).
Wisp reimplements the behaviour in Rust; only the semantics are cited
here.

## What eve does (the target semantics)

- `toModelOutput` receives the tool's return value and changes only what
  the model sees: `{type: "text", value}`, `{type: "json", value}`, or
  `{type: "error-text", value}`. Channel handlers and hooks still get
  the full output on `call.settled`, so a channel can render rich data
  the model never sees.
- `offloadContent` builds a `toModelOutput` that writes a result over a
  UTF-8 byte limit to `/tmp/.eve/tool-results/<tool>-<call>.json`
  (`.txt` for a string). `maxBytes` defaults to 20,000 bytes and is the
  largest result that reaches the model unchanged. The file holds what
  the model would have seen without offloading (the tool output, or the
  output of a `toModelOutput` passed alongside, so a removed field never
  reaches the file). The model sees the path, the size, a short shape
  description (for text: line count and first 20 lines), and a hint to
  read parts of the file. Channels and hooks still get the full output
  on `call.settled`. A result over 10 MB is never written; if saving
  fails, `fallback` decides between `"inline"` (the default) and
  `"summary"`. Error results are never written. A sandbox keeps at most
  100 saved results and 100 MB, removing the oldest first.
- `endsTurn: true` (or a predicate over the output) ends the turn once
  a call succeeds: eve does not call the model again, so channels post
  no reply. The sentence eve appends to the model-facing description
  is exact: `Calling this tool ends your turn once it succeeds, after
  any other tool calls in the same step finish: do not write a reply,
  and you will not see those calls' results. If it fails, you will see
  the error and can continue.` Other calls in the same step still run
  and settle, whatever their outcome; the model does not see their
  results. A failed call does not end the turn. Eve ignores `endsTurn`
  in delegated sessions and on structured-output turns.
- `deferred: true` leaves a tool out of the advertised tool list and
  does not name it in context. The model finds it with `eve__search`
  and calls it with `eve__tool({ name, input })`; a direct call to a
  known deferred tool is recovered through `eve__tool`. Approvals,
  `endsTurn`, `toModelOutput`, hooks, and stream events see the entry's
  own name.

## Wisp's declaration surface

Tool metadata lives in `pluginapi::approval::ToolDescriptor`
(`crates/pluginapi/src/approval.rs`). This slice adds one field:

```rust
pub struct ToolDescriptor {
    pub name: String,
    pub description: String,
    pub params: ParamSchema,
    pub shaping: ToolShaping,
}
```

`ToolShaping` is inert data (Debug/Clone/PartialEq/Eq/Default) so a
descriptor can still be validated, merged, and passed around without
running plugin code:

```rust
pub struct ToolShaping {
    pub model_output: ModelOutputShape,   // Full (default) | JsonFields(Vec<String>)
    pub offload: Option<OffloadContent>,  // None (default) | { max_bytes, fallback }
    pub ends_turn: bool,                  // default false
    pub deferred: bool,                   // default false
}
```

`ToolShaping::default()` is the existing behaviour of every tool: full
model output under the existing inline cap, no offload, no endsTurn, not
deferred. Descriptor validation (`ToolCatalog::build` /
`descriptor_is_valid`) also runs `validate_shaping` so every host that
assembles a catalog (chat host, loadout, MCP, memory, shared tools)
refuses a malformed shaping declaration with `InvalidDescriptor`.

Declaration sites:

1. **Host catalog** — `crates/cli/src/authority.rs` builds the host
   descriptors (`tool/shell`, `tool/search`, `tool/edit`, optional
   `tool/diagnostics` and `tool/ask_question`) and sets `shaping`
   explicitly. Plugin/members' descriptors come from their manifests.
2. **Plugin manifests** — the static `abi.tools[]` entries in
   `crates/install/src/abi.rs` accept the optional fields
   `toModelOutput`, `offloadContent`, `endsTurn`, and `deferred`
   (absent = default). The parsed descriptor carries them; the installed
   manifest re-emits them only when non-default, so existing manifests
   serialize byte-identically.
3. **Other catalog producers** — MCP, memory-slot, loadout, and skill
   descriptors construct `ToolShaping::default()`; a later slice can
   wire per-connection shaping.

**Protocol v0 ABI stays frozen.** No `eve/*-v0` wire identity, frame
method, journal envelope, or required manifest field changes. The new
manifest fields are optional extensions of the static `abi.tools`
objects; an old manifest parses with defaults, and a shaped manifest is
inert data until the normal registry/catalog/approval path accepts it.
The signed share envelope (`crates/share`, magic `EVESHR01` v1) carries
name/description/params only; exporting a descriptor with non-default
shaping is refused rather than silently dropping the shaping. MCP
`toolCall.toModelOutput` is not part of v0.

`toModelOutput` and the `endsTurn` predicate are native callbacks in
eve. Wisp descriptors are inert data and its host never executes plugin
callbacks in-process, so wisp ships a **declarative** projection and a
**boolean** `endsTurn`; see "Not shipped" for the exact gaps.

## The host path

The full tool output and the model-facing view are two different
artifacts in wisp and stay separate:

1. **Execution and the durable record.** `ChatExecutor`
   (`crates/cli/src/session.rs`) executes the admitted call and returns
   the raw output bytes to the loop. `looplib::AgentLoop` journals them
   unchanged as the call's output frame (`EventKind::Message`, keyed by
   call id, payload = full output) and settles the call with a
   `CallSettled` terminal (`crates/corelib/src/segments.rs`). Hooks
   observe `call_settled` (`crates/hooks/src/fact.rs`); frontends,
   channels, `wisp events`, and replay projections read the same
   journaled record. None of that changes in this slice: the record
   keeps the full output.
2. **The model-facing tool message.** After the call settles,
   `ChatSession::dispatch_model_plan` builds the tool message that
   enters the follow-up history (`push_tool_result`). Shaping runs here,
   on the success path only:
   - `toModelOutput` (`ModelOutputShape::JsonFields`) projects the raw
     output before anything else;
   - an `offloadContent` declaration checks the shaped candidate against
     `max_bytes` and either passes it through unchanged, writes it to a
     tool-results file and replaces the model message with a bounded
     pointer note, or uses the declared fallback when the file cannot be
     written;
   - a descriptor without `offloadContent` keeps the existing
     `cap_result_output` inline bound (8 KiB with a truncation marker).
   Failed calls (denials, failures without a successful result, tool
   errors) keep today's bounded failure text: `toModelOutput` and
   `offloadContent` apply to successful results only, matching eve
   ("error results ... are never written").
3. **Why the admission bound moved.** The CLI session loop previously
   admitted at most `SHELL_REPORT_MAX` (18,688 bytes) of raw output and
   failed the call closed above that. That bound is below eve's default
   20,000-byte `maxBytes`, which would make the default offload
   unreachable in the session path. The session's `AdmissionConfig`
   `max_output_bytes` is raised to 256 KiB
   (`crates/cli/src/session.rs`), so results up to 256 KiB are journaled
   in full and offload at the default threshold; results above the
   admission bound still fail closed as before (nothing journaled).
   The 8 KiB model-facing inline cap for non-offload tools is unchanged.

## `toModelOutput`

`ModelOutputShape`:

- `Full` (default): the model sees the output unchanged (then the
  inline cap or offload policy applies).
- `JsonFields(fields)`: the raw output must parse as a JSON object. The
  model sees a compact JSON object holding only the named top-level
  fields that are present (in declaration order; absent fields are
  omitted). If the output is not a JSON object, shaping fails closed:
  the model sees `[tool result shaping failed: output is not a JSON
  object]`, never the unprojected output. The journal and hooks still
  hold the raw output.

`JsonFields` bounds (validated at catalog build and manifest parse):
1–32 fields; each name 1–128 bytes, non-empty, no control characters;
no duplicates.

Honest limit: `JsonFields` is **context shaping, not redaction or a
security boundary**. The full output remains in the journal record and
is visible to hooks, channels, and anyone reading the session; the
projection only keeps fields out of the model's context. The offload
file holds the *shaped* candidate, so a field removed by `JsonFields`
never reaches that file (matching eve), but the journal still has it.
`toModelOutput` cannot return `{type: "text", value}` templates or
arbitrary JSON transforms, and no provider-side `error-text` marking is
shipped (wisp's provider message has no tool-error flag; failed calls
already carry their failure text).

## `offloadContent`

`OffloadContent { max_bytes, fallback }`:

- `max_bytes` defaults to `DEFAULT_OFFLOAD_MAX_BYTES` = 20,000 bytes
  (eve's default) and must be in `1..=MAX_OFFLOAD_RESULT_BYTES`
  (10 MiB). A shaped candidate of at most `max_bytes` reaches the model
  unchanged (the legacy 8 KiB inline cap does not apply to an
  offload-enabled descriptor).
- A candidate over `max_bytes` is written as a whole to
  `<session-root>/tool-results/<tool>-<call>.<ext>` (`.json` when the
  candidate parses as JSON, `.txt` otherwise). `<tool>` and `<call>` are
  sanitized to ASCII letters, digits, `-`, and `_` (each capped at 64
  bytes), and a collision gets a `-2`, `-3`, ... suffix.
- The file holds the **shaped** candidate: `toModelOutput` runs first,
  so a field it removes never reaches the file. The journal still holds
  the raw full output.
- The model message becomes a bounded pointer note
  (`MAX_OFFLOAD_NOTE_BYTES` = 4096 bytes) naming the absolute path, the
  byte size, a shape summary, and a hint to read the file in parts with
  `tool/shell` (`head`, `sed`, ...) or file tools. For text the summary
  is the line count and the first 20 lines (each line capped at 200
  bytes); for JSON it is the top-level kind and key/item count (up to 20
  key names).
- Location: `<session-root>/tool-results/` (the session's state
  directory beside `segments/` and `assets/`), owner-only directory mode
  `0700` on Unix, files `0600` on Unix, staged through a `create_new`
  temp file, fsynced, then renamed. The directory is accounted by the
  session quota as its own `tool_results` category
  (`crates/corelib/src/quota.rs`), so the session budget still bounds
  it and a reopened session accepts it.
- Store caps: at most `MAX_OFFLOAD_FILES` = 100 saved results and
  `MAX_OFFLOAD_TOTAL_BYTES` = 16 MiB per session. Before writing, the
  oldest files (by mtime, then name) are removed until the new file
  fits; a candidate over 10 MiB (`MAX_OFFLOAD_RESULT_BYTES`) is never
  written, whatever `max_bytes` says. A file that ages out can be
  regenerated by running the tool again (eve's rule); a model holding a
  stale path must not treat it as durable.
- Fallback when saving fails (over 10 MiB, over the store cap, create /
  write / rename error):
  - `OffloadFallback::Inline` (default): the model gets the shaped
    candidate unchanged, as eve's `"inline"` says. Wisp's model request
    budget (`MAX_CHAT_INPUT_BYTES` / `check_history_request`) remains
    the outer bound; a degenerate huge fallback can fail the next round
    loudly rather than being silently truncated.
  - `OffloadFallback::Summary`: the model gets only the bounded size and
    shape note (no path); the rest of the result is not in context.

Bounds: descriptor `max_bytes` is validated at catalog build; the
10 MiB never-write rule, 100-file cap, 16 MiB total cap, and 4096-byte
note cap are enforced by the host path. Wisp's session admission bound
(256 KiB above) is smaller than the 10 MiB never-write rule, so through
the CLI a result larger than the admission bound still fails closed
before shaping; the 10 MiB rule remains the descriptor/host-level cap
for hosts with a larger admission configuration. Wisp does not log a
separate per-session warning on offload failure as eve does; the
descriptor's fallback is the whole declared behaviour.

## `endsTurn`

`ends_turn: true` adds eve's exact sentence to the model-facing tool
description (after a blank line; `wisp info`/descriptor text keeps the
authored description). It ends the turn only when the call **succeeds**
(a denied, failed, or unavailable call leaves the follow-up chain
running so the model sees the error and continues).

When a successful model-originated call with `ends_turn: true` settles:

- The session marks the running follow-up chain as ended by the tool.
  Remaining calls from the same model response still dispatch and
  settle, including calls that wait for approval, matching eve ("Other
  calls in the same step still run ... and the turn ends once they all
  settle, whatever their outcome"). Their results are appended to the
  in-flight history but are never sent: no further model call happens.
- The chain is ended without another provider request. The turn's
  journal already holds each call's `CallAdmitted`, full output
  `Message` frame, `CallSettled` terminal, and the loop's turn marker
  for the settled call; no new schema or journal fact is added.
- Journal facts are unchanged for every sibling call (they settle
  normally and are replayable). Hooks and channels see the full outputs
  as before.
- Wisp does not retract text the model already streamed before the
  call: the transcript is append-only and the journal keeps it. Eve's
  channels post no reply for the pre-call text; wisp's line/`exec`
  surface still settles on the assistant text already shown (or the
  call result when there is no assistant line). This is a documented
  divergence, not a claim of channel-reply suppression.
- `endsTurn` is honored on the model follow-up path; a host-invoked
  `!command` escape or slash-tool call has no model loop to end, so the
  flag has no effect there. The predicate form and eve's delegated /
  structured-output exemptions are not shipped.

## `deferred`

`deferred: true` hides a tool from the provider's advertised tool list.
`authority::provider_tools` skips deferred entries unless the tool name
is in the session's explicit surfaced set. The approval gate, catalog,
schema validation, and executor dispatch are unchanged: hiding is
advertisement-only, so a direct call by name still goes through the
normal approval gate and dispatch (the same reachability eve describes
when a model calls a known deferred tool directly). The hidden tool is
not named in any capability/system message.

**Model-driven discovery and explicit surfacing.** Wisp ships the
reserved `eve__*` catalog tools (`docs/design/catalog-tools-v0.md`):
`eve__search` finds deferred and advertised catalog tools with rendered
signatures plus discovered skills, and `eve__tool({ name, input })`
calls a named catalog tool through the normal admission and approval
path under the target's own name. A deferred tool stays discoverable
even though it is not in the advertised `tools` list; a direct call to
a known deferred tool still executes under its own name without a
`eve__tool` rewrite (Wisp's direct-call behaviour is unchanged).

The explicit surfacing mechanism is still the user-layer config key:

```text
tools.surface = tool/export_report, mcp/github/list_issues
```

- Comma-separated exact tool names (identifier rule, 1–128 printable
  ASCII bytes, no quotes/backslash), 1–32 names, no empty entries or
  duplicates; an invalid value is `InvalidValue` naming the user file
  and line and stops session startup. An empty value surfaces nothing.
- **User layer only**, like `policy.approval` and `tools.builtins`: a
  project-layer `tools.surface` is ignored with one notice and never
  surfaces anything.
- A surfaced name joins the advertised list if the tool exists and is
  not denied/hard-denied; a name that matches no tool is simply unused
  (no error, since a plugin may be absent this session). Hosts can
  also pass the surfaced set directly to `authority::provider_tools`.

Catalog search is advertisement discovery, not authorization:
`eve__tool` calls still pass the same approval policy, hard-deny set,
shapes, and destructive classification, and a direct call to a known
deferred tool still executes like a resolved call. Wisp advertises the
five catalog tools (`eve__search`, `eve__tool`, `eve__skill`,
`eve__task_wait`, `eve__task_cancel`) as core defaults even when
nothing is deferred; `eve__subscribe` / `eve__subscription_stop` and
event search rows are not shipped because Wisp has no real session
event source. The full contract and honest gaps are in
`docs/design/catalog-tools-v0.md`.

## Bounds and what is not shipped

| Bound | Value | Where enforced |
| --- | --- | --- |
| `toModelOutput` fields | 1–32 names, 1–128 bytes, no controls, unique | descriptor validation / manifest parse |
| `offloadContent` `maxBytes` | 1..=10 MiB, default 20,000 | descriptor validation / manifest parse |
| Saved result size | never write > 10 MiB | host offload path |
| Saved results per session | 100 files, 16 MiB total, oldest pruned | host offload path |
| Pointer/summary note | 4096 bytes | host offload path |
| Session admission output | 256 KiB (`max_output_bytes`) | loop admission (existing rule, raised) |
| Legacy inline model cap | 8 KiB, non-offload descriptors | `cap_result_output` (unchanged) |
| `endsTurn` sentence | exact eve sentence appended to provider description | `authority::provider_tools` |
| `tools.surface` | 1–32 exact names, user layer only | config |

Not shipped (honest gaps):

- No callback/closure execution in the host: `toModelOutput` is only the
  declarative `JsonFields` projection (no text templates, no arbitrary
  JSON transforms, no `{type:"error-text"}` provider flag), and
  `endsTurn` is a boolean (no output predicate).
- No media content parts in model output (images/files/URLs).
- No offload directory under a sandbox `/tmp/.eve`: wisp has no sandbox
  and writes under the session root with the user's ambient authority;
  the files are owner-only mode bits, not a confinement boundary.
- No per-session warning line on offload fallback.
- No share-envelope carrying of shaping (export refuses shaped
  descriptors); no MCP `toolCall.toModelOutput`.
- No catalog event search rows or `eve__subscribe` /
  `eve__subscription_stop` (no real session event source). The shipped
  catalog tools (`eve__search`, `eve__tool`, `eve__skill`,
  `eve__task_wait`, `eve__task_cancel`) are specified in
  `docs/design/catalog-tools-v0.md`; deferred tools are discoverable
  through `eve__search` / callable through `eve__tool` and the explicit
  `tools.surface` set above.
- No `label`, `availableInSubagents`, or `hidden: true` fields (separate
  parity items).

Shaping changes what the model is shown. It is not isolation, not a
sandbox, not redaction of the durable record, and not an approval
bypass: the approval gate, journal, hooks, and channels keep their
existing authority and full-output behaviour, and every tool still runs
with the ambient user authority of the session.

## Tests

Offline coverage (no network, no paid calls):

- `crates/pluginapi/tests/shaping.rs` — descriptor bounds and defaults,
  catalog refusal of malformed shaping (empty/oversized/duplicate
  fields, `maxBytes` 0 and over 10 MiB, boundary acceptance).
- `crates/install/tests/install.rs` — manifest `abi.tools[]` shaping
  fields parse, validate, and round-trip through install.
- `crates/config` tests — `tools.surface` user-layer parsing, bounds,
  project-layer notice, invalid values.
- `crates/cli/src/authority.rs` tests — deferred tools absent from
  `provider_tools` until surfaced; endsTurn sentence appended; default
  descriptors unchanged.
- `crates/cli/src/tool_result.rs` tests — JSON projection and
  fail-closed shaping, offload file write/pointer note/extension/file
  mode, shaped candidate written (removed field absent), fallback
  inline/summary, 10 MiB never-write, file/byte cap pruning.
- `crates/cli/src/session.rs` tests — a fixture tool with a large output
  offloads to the pointer while the journal's call frame keeps the full
  text; `toModelOutput` shapes the follow-up request while the journal
  keeps the full JSON; `endsTurn` stops the follow-up model call while
  same-step siblings settle; a failed endsTurn call continues; a
  deferred fixture tool is absent from the request `tools` until
  surfaced; a default descriptor keeps the legacy 8 KiB inline cap and
  full journal record.
- `crates/corelib/tests/quota.rs` and `crates/observe` — a
  `tool-results/` directory is accounted as `tool_results`, reopens,
  and nested/foreign files still refuse.
