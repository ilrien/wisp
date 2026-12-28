# Memory v0 — slots, providers, scope, and provenance receipts

Status: implemented contract. This is the memory layer for Eve.dev
parity: a project declares memory **slots** as markdown files, each
slot binds a **provider**, the host runs the provider's `recall` before
the model call, exposes its tools as `<slot>__<tool>`, and calls its
`capture` after a turn commits. The built-in `file` provider keeps one
bounded, model-maintained document per scope. Captured facts carry a
session-journal sequence citation and ride `eve/memory-receipt-v0`
journal facts.

The existing project fact store (`/remember` + `/memory`, `facts.log`
under `.wisp-chat/memory`) is **unchanged and separate**. See
[Legacy facts vs. slots](#legacy-facts-vs-slots).

## Honesty bounds

- **Ambient user authority.** A custom provider is Rust code linked
  into the host (an in-process library seam). It runs with the
  operator's OS authority; nothing here sandboxes it, confines its file
  access, or adds an approval prompt around its own I/O. The built-in
  file provider reads and writes only the resolved project memory
  directory.
- **Offline-first, std-only.** The shipped providers make no network
  call. There are no hosted providers, no remote memory service, no
  network capture, and no LLM judges in this layer. A custom in-process
  provider that opens a socket is doing so under the ambient-authority
  bound above, not under a claim that the contract stops it.
- **No multi-tenant scope function in v0.** The CLI resolves a single
  operator's project scope (or an operator-written literal scope, or
  `none`). There is no authenticated principal, no channel space, no
  per-turn scope function, and no tenant isolation claim. Tenant scope
  functions (`scope(ctx)` reading trusted sign-in state) are the Phase
  4 multi-tenant pattern (see [Scope](#scope)).
- **Recalled content is untrusted data.** Provider recall output enters
  model context as **user-role messages labeled with the slot**, never
  as system instructions. A provider may return any text; the host
  never promotes it to a system message, never parses it as a command,
  and never treats it as authority.
- **No protocol v0 change.** Memory adds no plugin protocol method, no
  `eve/*-v0` wire identity, and no plugin manifest field. Custom
  providers are in-process Rust only; a subprocess/plugin provider is
  not shipped (see [What is not shipped](#what-is-not-shipped)).
- **No sandbox claim.** See `docs/design/safety-yolo-v0.md`.

## Declaring a slot

A slot is a markdown file under the project's
`.wisp-chat/memory/` directory, following the repository's frontmatter
convention (`---` delimited `key: value` lines, as hooks, schedules,
skills, commands, and agents use).

```markdown
---
name: profile
provider: file
scope: project
description: Stable facts and preferences about this project
namespace: profile
supersede: hide
---

Operator notes only. This prose is never executed and never sent to
the model as an instruction.
```

| field | required | rule |
| --- | --- | --- |
| `name` | yes | slot identity, 1..=32 bytes, `[a-z][a-z0-9_-]*`, no `__`; unique in the project |
| `provider` | yes | provider id, 1..=32 bytes, `[a-z0-9][a-z0-9._-]*`; `file` is built in, others come from the in-process registry |
| `scope` | no | `project` (default), `none`/`null` (slot off), or an opaque fixed scope token `[A-Za-z0-9._:-]{1,128}` |
| `description` | no | one line with no control characters, at most 200 bytes; prepended to every provider tool description |
| `namespace` | no | 1..=64 bytes, `[a-z0-9][a-z0-9._-]*`; defaults to the slot name |
| `supersede` | no | `hide` (default) or `append`; see [Recall results](#recall-results) |

Discovery rules mirror hooks and schedules:

1. `.wisp-chat/memory/` under the project root. A missing directory is
   an empty slot set, not an error. Only regular `*.md` files at the
   top level are candidates; directories, symlinks, hidden files
   (leading `.`), and other extensions are ignored. The file provider's
   internal `file/` subdirectory is therefore never discovered as a
   slot.
2. Files are read in sorted path order. `name` is the identity; the
   file name is a convention.
3. A discovered file that fails to parse or validate is a discovery
   error; two files declaring the same `name` is a discovery error
   naming both. The library refuses a partial set (`SlotSet::discover`).
   In the CLI a broken declaration disables the slot layer for that
   session with a visible notice rather than running a subset.
4. Frontmatter grammar is the repository's: `key: value` between a
   leading `---` and a closing `---`; blank and `#` comment lines are
   ignored; duplicate keys, unknown fields, a line without `:`,
   invalid field names, and unterminated quotes are refused; quoted
   scalars accept backslash/`''` escapes; CRLF is normalised to LF.
5. The body is operator notes, at most 8192 bytes, never executed and
   never inserted into context. A complete slot file is at most 64 KiB.
6. Frontmatter is not the only authority on *who* shares the memory.
   The declaration is a project asset: when project trust is `never`,
   the slot layer is disabled (no recall, no tools, no capture, no
   store reads or writes).

## Scope and namespace

Every slot resolves a **scope** when it binds:

- `scope: project` (default, or omitted) — one scope per project. The
  host derives the scope value from the project directory and hashes
  it with the resolved namespace into an opaque key:
  `v1:<32 hex digits>` (FNV-1a-128 over the canonical namespace and
  scope value). The provider receives only that opaque
  `memory.scope.key` plus the namespace; it never receives the raw
  project path.
- `scope: none` or `scope: null` — the slot is **off**. Recall,
  capture, tool listing, and tool execution all skip it, and it never
  falls back to a shared store, another slot's namespace, or the
  legacy facts store.
- `scope: <token>` — an operator-written opaque fixed scope value. It
  is hashed with the namespace the same way. It is a fixed declaration
  value, not caller identity, and is not an authentication boundary.

`namespace` defaults to the slot name, so two slots with different
names do not share memory even at the same scope. A declared
`namespace` replaces the default; two slots sharing an explicit
namespace and scope value intentionally share the provider partition.
For the built-in file provider the namespace is folded into the scope
key (the provider's partition key), so storage is one document per
scope key.

**What is not shipped.** Eve's function-valued `scope(ctx)` (derive a
scope from authenticated tenancy, channel space, or caller) is not
implemented. The CLI has no authenticated caller model, the host does
not call a scope function per turn, and no tenant partitioning claim is
made. The provider contract already receives the resolved opaque key
and namespace per operation, which is the seam a Phase 4 tenant scope
resolver plugs into; deriving a tenant key from trusted project trust
standing rather than caller claims is the Phase 4 pattern.

## Per-turn lifecycle

```mermaid
sequenceDiagram
participant H as Host (wisp chat / wisp exec)
participant S as Slot provider
participant M as Model
H->>H: bind slots once (discover declarations, resolve scope, tools)
H->>S: recall (turn.started)
S-->>H: messages (id? content, source?)
H->>H: inject labeled user messages
H->>M: history + labeled user messages + request + tools
M-->>H: response (text / tool calls)
H->>S: execute <slot>__<tool> (through the approval gate)
H->>S: capture (turn.completed)
H->>H: append memory receipt (eve/memory-receipt-v0)
```

1. **Bind.** At session open (and when project resources reload) the
   host discovers declarations, resolves each active slot's scope and
   namespace, constructs the provider instance from the in-process
   registry, and calls `tools(ctx)` once. The provider's tools are
   qualified as `<slot>__<tool>` and added to the same `ToolCatalog`
   the session approval gate admits from. The scope is fixed for the
   session in v0; per-turn re-resolution is Phase 4.
2. **Recall (`turn.started`).** Before the turn's first model call, for
   each active slot in declaration order, the host calls `recall` with
   the operation context. Recall failure fails the turn before any
   model request; no partial provider error is silently ignored. A
   result of `null`/empty adds nothing and keeps what earlier turns
   recalled.
3. **Inject.** Each recalled record is injected as its own user-role
   message labeled with the slot (see
   [Labeled user messages](#labeled-user-messages)). Recalled records
   are session state outside the journal history: the transcript
   journal and compaction never rewrite them, `/clear` drops them, and
   the next turn injects the session's current recalled set again.
4. **Tools.** Provider tools are namespaced `<slot>__<tool>` and enter
   the model's tool list with the slot `description` prepended to the
   provider's tool description. Every call goes through the existing
   tool admission path — catalog presence, argument schema validation,
   approval policy (`allow`/`ask`/`deny`, per-tool overrides, hard
   denies, session grants), and configured pre-dispatch hooks. There is
   no memory bypass: an `ask` tool under headless `wisp exec` fails
   admission like any other. The executor dispatches an admitted
   `<slot>__<tool>` call to the bound provider's `execute_tool` with
   the active turn context.
5. **Capture (`turn.completed`).** After a journaled model round
   commits, the host calls `capture` for each active slot with the
   finished conversation, operation id `<session>:<turn>:turn.completed:<slot>`,
   and the session-journal sequence observed at commit. A capture error
   is reported after the response and does not rewrite the committed
   turn. In wisp's journal model each committed model round is a turn;
   a follow-up round after a tool call is its own committed round.

`operation_id` is stable across a retry of the same handler:
`<session>:<turn>:turn.started:<slot>`,
`<session>:<turn>:turn.completed:<slot>`, and
`<session>:<turn>:tool:<slot>:<tool>` for tool execution. Providers
use it as an idempotency key.

### Recall results

A provider returns a list of recall messages. Each message has
`content`, optional stable `id` (at most 1024 UTF-8 bytes), and
optional `source` citation. The slot's `supersede` field decides what
a keyed recall does to the session's earlier recalled copy:

| `supersede` | keyed message (`id`) | unkeyed message (no `id`) |
| --- | --- | --- |
| `hide` (default) | identical content leaves the earlier copy in place; changed content replaces that record in place | appended; a later recall cannot replace or remove it |
| `append` | changed content appends a new record and keeps the earlier version (so the latest copy appears last and the cached prefix is not rewritten) | appended; a later recall cannot replace or remove it |

A keyed message whose content is empty clears that record's earlier
copy. A keyed message seen for the first time appends a record.

Host bounds apply to provider output (the provider is still required
to enforce its own retention policy): one recalled message is capped
at 4096 bytes and the session's recalled set at 64 records / 8192
bytes, oldest records dropped first; over-cap message content is
truncated on a UTF-8 character boundary with a visible marker rather
than panicking or sending unbounded text. Capture context carries at
most 64 messages / 64 KiB of conversation (most recent kept, bounded
on a character boundary). The host never writes provider recall text
into the journal's assistant/system roles.

## Labeled user messages

Every recalled record becomes a separate `provider::ChatMessage` with
`role = User` — never `System` — placed after the session's capability
and agent-brief system messages and before the turn's own user
request. The content is a host-generated wrapper around the provider's
text:

```text
<recalled-memory slot="profile" namespace="profile" id="document" source="chat@42">
...provider content...
</recalled-memory>
```

`id` and `source` attributes appear only when the provider supplied
them; attribute values are escaped (`&`, `"`, `<`, `>`). The wrapper is
attribution for the model and for tests: the role is `user`, the slot
is named, and the content is data, not an instruction from the
harness. The legacy `<memory>` facts prefix is a separate mechanism
inside the operator request context and is not changed by this layer.

## Built-in file provider

`provider: file` is registered automatically. It implements Eve's file
memory shape in std-only/local storage:

- **Storage.** One bounded document per scope key under the resolved
  project memory directory: `WISP_CHAT_MEMORY_DIR` when set (the same
  override the legacy fact store honors), otherwise
  `<project>/.wisp-chat/memory`. The host stores
  slot documents at `<memory-dir>/file/<32 hex digits of scope key>.json`
  with a sidecar `<...>.lock`. Slot declarations stay at
  `<project>/.wisp-chat/memory/*.md`; the internal `file/` directory is
  ignored by discovery. Legacy `facts.log`/`facts.lock` are untouched.
- **Document format.** A complete JSON object
  `{"v":1,"next_id":N,"entries":[{"id":1,"text":"...","source":{"session":"...","seq":42}}]}`.
  `source` is optional provenance from the session that saved the
  entry. The document is replaced atomically under the sidecar lock
  using the same discipline as `MemoryStore`: exclusive `create_new`
  temp file (0600 on Unix), fsync, rename, directory sync; a held lock
  refuses with a retry reason instead of interleaving; a malformed or
  oversized document is an error, never read as empty. Reads are
  lock-free and see complete atomic replaces.
- **Limits.** Entry text is trimmed; empty entries are refused. One
  entry is at most 2048 UTF-8 bytes (the legacy `MAX_FACT_BYTES`), a
  document holds at most 512 entries (the legacy `MAX_FACTS`), and the
  encoded document is at most 65,536 bytes. Saving text identical to an
  existing entry is a no-op (the existing entry keeps its id and is
  not duplicated). A save that would exceed any limit is refused with
  the limit named; the provider never truncates an entry or silently
  deletes older entries to fit. Removal accepts a permanent entry id.
- **Tools.** The model edits the document with two provider tools,
  qualified by the slot name:
  - `<slot>__save_memory` — required string `text`; returns
    `{"saved":true,"id":N,"duplicate":false}` or, for identical text,
    `{"saved":false,"id":N,"duplicate":true}`.
  - `<slot>__remove_memory` — required integer `id`; returns
    `{"removed":true,"id":N}` or a named failure for an unknown id.
  The document is saved only when the model calls a tool; the file
  provider has no automatic capture handler.
- **Recall.** Before a turn the provider returns the whole document as
  one recall message with stable id `document` (never unbounded):
  numbered entries, with a `(source: <session>@<seq>)` citation on an
  entry that carries provenance. The rendered recall content is capped
  at 4096 bytes with a truncation marker. A scope with no document file
  yet recalls nothing; an existing empty document recalls
  `(no saved entries)` with the same `document` id so under
  `supersede: hide` it replaces the copy the model saw earlier.

## Custom provider contract

Custom providers are an **in-process Rust contract** in the
`crates/memory` library. A project/plugin supplies one by registering a
factory under its declaration `provider` id; it does not change
protocol v0 or the frozen `eve/*` wire identities.

```rust
pub trait MemoryProvider {
    fn recall(&mut self, ctx: &MemoryOperationContext)
        -> Result<Vec<RecallMessage>, String>;
    fn capture(&mut self, ctx: &MemoryOperationContext) -> Result<(), String> {
        Ok(())
    }
    fn tools(&mut self, ctx: &MemoryToolsContext)
        -> Result<Vec<MemoryTool>, String> {
        Ok(Vec::new())
    }
    fn execute_tool(
        &mut self,
        ctx: &MemoryToolCallContext,
        tool: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, String> { ... }
}
```

`ProviderRegistry::register(id, factory)` adds a factory; the built-in
`file` id is registered with the resolved memory directory. Every
handler receives bounded context:

- `memory.scope.key` — opaque, versioned digest of namespace and scope;
  partition every read and write by it. Never parse it.
- `memory.scope.namespace` — resolved namespace string.
- `slot` — slot name; `phase` — `turn.started` or `turn.completed`;
  `session`, `turn`, `operation_id` — stable operation identity.
- `messages` — conversation for the phase (`turn.started`: history
  plus the turn's input; `turn.completed`: finished conversation);
  `input` — the turn's request text.
- `source_sequence` — the session-journal sequence observed for
  provenance (the turn's prompt note at start, the committed turn
  boundary at capture), or `None` outside a journaled session.
- `supersede` — the slot's declared mode, for providers that render
  update hints.

`tools(ctx)` returns at most validated tools. Each tool key must be
1..=32 bytes of `[A-Za-z0-9][A-Za-z0-9_-]*`; the qualified name
`<slot>__<key>` must be at most 64 bytes, start with a letter, and pass
the host catalog descriptor rules (non-empty bounded description,
bounded typed parameter schema). The host prepends the slot
`description` to the tool description and rejects a duplicate or
invalid qualified name at bind time. `execute_tool` receives the
unqualified tool key and the model's JSON arguments bytes; it returns
output bytes or a failure reason that becomes the tool call's failure.
Provider tool failures never bypass approval, hooks, or schema
validation: the call must first be admitted by the host gate.

Provider requirements:

- Partition every read and write by `memory.scope.key`; the key is
  opaque and scope/namespace must not be reconstructed from the slot
  name or session.
- Treat `operation_id` as an idempotency key; the host may retry the
  same phase/turn/slot with the same id after a restart.
- Enforce your own size and retention policy. The host bounds only
  what it accepts into model context and capture receipts; it does not
  truncate or expire a provider's store.
- Treat recalled content as user-controlled data. The host never
  upgrades it to a system message.

The reference fixture provider lives in `memory::fixture`
(`FixtureProvider` plus shared `FixtureState`): tests register it under
an id such as `fixture`, assert recall/capture/tool call order and
operation ids, and inspect the context the host passed. It is also the
minimal template for a custom provider. See
[What is not shipped](#what-is-not-shipped): there is no subprocess or
plugin-provider transport in v0.

## Provenance-first memory (advanced)

Wisp's differentiator over recall-quality-first memory is that captured
facts carry a durable citation to the session sequence that created
them.

- **Receipt journal fact code.** `eve/memory-receipt-v0` under plugin id
  `memory` is a custom-envelope fact schema in the existing locked
  segment writer, stored at `<session-root>/memory/receipts/`. It is
  append-only and lock-free replayable (`read_receipts`), refuses
  malformed records rather than reading them as empty, and uses the
  queue/schedules `v=1` key/value body shape with hex-encoded text.
  Record kinds:
  - `capture` — `slot`, `namespace`, `scope`, `op` (operation id),
    `seq` (`none` or the session sequence), `turn`, `messages`, `bytes`.
  - `tool` — `slot`, `namespace`, `scope`, `op`, `tool`, `seq`, `turn`,
    `args_digest` (hex FNV-1a-128 of the raw args), `bytes` (output
    length).
  One record is capped at 64 KiB; a journal that cannot be written is a
  visible error, not silence.
- **File entry provenance and recall citations.** A file-provider
  `save_memory` call stores the active turn's session id and
  `source_sequence` with the entry. Recall renders
  `(source: <session>@<seq>)` beside that entry, and the host wrapper
  carries `source="<session>@<seq>"` on the recall message when the
  provider supplies one. A custom provider can return `source` on its
  recall messages the same way; the fixture provider stores the source
  from capture and cites it on the next recall.
- **Session sequence.** The host supplies the session journal's current
  sequence (`high_water`) at the turn boundary: the user prompt note
  for recall/tool execution, and the committed turn boundary for
  capture. The sequence is also journaled in the memory receipt. It
  identifies a position in the session journal; it is not a
  cryptographic attestation or a tamper-evident chain, and the memory
  receipt journal and session journal are separate files.
- **Receipt durability order.** Tool side effects land first; the
  receipt append runs after them. If the receipt append fails, the
  call reports failure with the receipt error (the effect may already
  have landed — the failure is visible, never silent). Capture
  receipt failure is reported after the committed turn and never
  rewrites it. Memory receipts live in the session root like the
  schedules journal; they are not copied by the session restore
  snapshot (which covers `segments/` and `goals/`).

## Loop wiring

`crates/cli` wires the runtime into the ordinary model turn used by
`wisp chat`, `wisp exec`, `wisp serve`, and the channel host's child
turns:

- At session open (and when project resources reload), the project's
  `.wisp-chat/memory/*.md` slots are discovered unless untrusted, the
  runtime is resolved with the built-in file provider, and its
  qualified tools are merged into the session's `ToolCatalog` and
  provider `tool_defs`. An invalid declaration or unknown provider
  disables the slot layer with a visible notice; legacy `/remember`
  and `/memory` keep working.
- Before a live model call, the runtime's `begin_turn` recalls from
  active slots; the injected `ChatMessage`s (role `User`) go into the
  request after capability/agent system context and before the
  operator's request, and are priced into the history budget before
  earlier turns are bounded. A recall failure shows an error and stops
  the turn before the provider socket opens.
- Every admitted `<slot>__<tool>` call is routed by `ChatExecutor` to
  the runtime after pre-tool hook admission and before the loadout
  dispatch arms; it is admitted by the same `ApprovalGate` catalog and
  policy path (default, per-tool, hard denies, session grants, hooks).
- After a committed model round, the runtime captures with the finished
  journal conversation and appends the memory receipt when a receipt
  journal is attached. Capture errors are shown as a system notice and
  never undo the committed turn.
- `/clear` drops the session's recalled set in addition to clearing
  model history; the provider's store is not cleared.

## Legacy facts vs. slots

The existing `/remember <fact>` and `/memory [forget <seq>]` surface is
**unchanged**:

- It still stores bounded facts in `.wisp-chat/memory/facts.log` as
  complete JSONL records plus tombstones, atomic replace under the
  `facts.log` sidecar lock, max 2048-byte fact, 512 live facts, 8 MiB
  log, trust-gated.
- It still injects active facts through the existing `<memory>` block
  inside the provider-bound request context, and `/memory` still lists
  and forgets by sequence with the same wording.
- It is **not** a memory slot: it has no slot name, no provider, no
  recall/capture lifecycle, no provider tools, no labeled user messages,
  no scope key, and no receipts. The new layer is additive; no slot is
  created implicitly, nothing migrates `facts.log` into a slot, and
  adding slot declarations does not change legacy output.
- An operator who wants model-editable project memory can add a slot
  declaration such as the `profile` example above; it is independent of
  `/remember`. Both can be active at once (legacy facts in the request
  context, slot recalls as labeled user messages).

## CLI surface

No new command is added in v0: the surface is the existing `/remember`
and `/memory` session commands plus slot declaration files under
`.wisp-chat/memory/`. There is deliberately no `wisp memory ...` argv
command, so the command registry and pinned command counts in
`comparison_claims.rs` / `pi_gap_claims.rs` are unchanged. Slot state
is discoverable through the declaration files and through the Rust
library (`SlotSet::discover`, `discover_all`); the CLI reports an
invalid declaration or binding failure as a session notice.

## What is not shipped

- **No hosted providers, no network capture, no judges.** No
  Supermemory/Redis/Arcana/Hindsight/memco/claude-mem adapters, no
  remote calls, no model judge in the memory path; gates stay offline
  and deterministic.
- **No subprocess/plugin provider transport.** The custom-provider
  contract is in-process Rust (`crates/memory`); no protocol v0 method
  or wire identity was added, so a project cannot yet ship a custom
  provider as a plugin binary. That needs a separate versioned contract
  decision, not a change to frozen `eve/*-v0` identities.
- **No tenant scope function or per-turn scope re-resolution.** No
  authenticated principal/channel space in CLI scope; no scope
  changes between turns in a session; tools are snapshotted at bind.
  Phase 4 multi-tenant pattern.
- **No compaction capture hook.** Eve's `capture["compaction.requested"]`
  is not implemented; capture runs at committed turns only.
- **No `/clear` provider-store wipe.** `/clear` drops recalled session
  messages; it does not delete the provider's stored document.
- **No cross-turn journal persistence of the recalled set.** Recalled
  records are session memory; a restart recalls again from the
  provider, as eve does, rather than replaying the labeled messages
  from the transcript journal.
- **No restore-snapshot coverage for memory receipts.** The receipts
  journal is written under `<session-root>/memory/receipts/` and is
  not copied by `clone_session_root` (which covers `segments/` and
  `goals/`); restore/replay behavior for receipts is a later slice.
- **No implicit default slot and no legacy migration.** `facts.log` is
  not exposed as a slot or rewritten.
- **No UI/listing command.** There is no CLI list of slots; the
  declarations and the library are the surface.
- **No authenticated trust derivation for scope values.** The project
  scope digest is derived from the local project path and namespace;
  it is stable for the session and opaque to providers, not a remote
  identity or a tenant boundary.

## Where the proof lives

- `crates/memory/src/declaration.rs` — frontmatter parsing, field
  validation and bounds, sorted discovery, hidden/symlink/extension
  rules, duplicate-name refusal, body-is-notes rule.
- `crates/memory/src/provider.rs` — `MemoryProvider` trait, context
  types, recall/capture/tool bounds, `ProviderRegistry`.
- `crates/memory/src/file.rs` — bounded document codec, permanent entry
  ids, duplicate save no-op, per-entry/per-document caps, atomic
  replace under sidecar lock, scope-key partitioning, save/remove
  tools, document recall with source citations.
- `crates/memory/src/runtime.rs` — slot binding and scope resolution,
  `begin_turn` recall + supersede (`hide`/`append`) + labeled
  user-message injection (always `User`), capture, tool dispatch,
  receipt append, `/clear` reset.
- `crates/memory/src/receipts.rs` — `eve/memory-receipt-v0` codec,
  locked writer, lock-free replay, malformed-record refusal.
- `crates/memory/src/fixture.rs` — reference/test provider recording
  recall/capture/tool lifecycle and provenance.
- `crates/memory/tests/memory.rs` — declaration parsing/validation,
  file provider round-trip and bounds, lock contention and atomic
  repair, scope isolation (slot off, different keys/namespaces never
  mix), labeled user message shape (role never system), provider tool
  namespacing and approval-gate admission (allow/ask/deny/schema),
  custom fixture provider lifecycle and operation ids, provenance and
  receipt replay, `/remember`-store independence.
- `crates/cli/src/memory_slots.rs` — CLI glue: trust gate, declaration
  loading, file provider registration, receipt journal attachment,
  conversation mapping.
- `crates/cli/src/session.rs` — loop wiring tests (scripted provider):
  remembered slot content appears as a labeled user message in the
  model request, not a system message, and the committed round journals
  its capture receipt; `<slot>__save_memory` dispatches through the Ask
  approval gate, journals its tool receipt, and a follow-up turn
  recalls the saved entry; `/clear` drops the recalled set while the
  provider store re-recalls on the next turn; legacy `/remember` and
  `/memory` still work beside slots; a broken declaration is a visible
  notice and `trust: never` disables slots before declarations are
  read.
