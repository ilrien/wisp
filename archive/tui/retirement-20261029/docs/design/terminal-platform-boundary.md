# Terminal/platform ownership boundary

## Status and scope

**Target:** This ownership blueprint complements [Pi terminal parity](pi-terminal-parity.md)
and the [loadout direction](plugin-loadout-v0.md). It authorizes no runtime,
ABI, manifest, or web removal changes. Preserve Pi habits, not its implementation
or every extension API. “Everything is a plugin” is capability direction, not a
claim about today's compiled handlers.

**Shipped:** Source baseline is `52172dac` on `main`. Observations below are
source review, not live terminal/auth acceptance. Paths are repository-relative;
named symbols are the lookup authority. **Shipped** means present implementation
(including explicitly named limitations); **target** means ownership or intended
migration behavior; **future contract** means an interface/behavior still requiring
independent specification and conformance coverage. Table cells carry these labels
so intended behavior cannot be mistaken for working support.

**Target:** The user cut the browser workbench from the product direction
and it has since been retired (`docs/design/web-retirement.md`).
Browser automation may be a plugin capability, independent of the
removed browser-based Wisp UI. No hosted registry, network
distribution, in-process plugin loading, TypeScript compatibility layer,
or automatic Pi-data conversion is proposed.

## Ownership rules

| Concern | Boundary |
|---|---|
| Rendering | **Target:** Host owns terminal geometry, restoration, transcript/status projection and bounded display. Capabilities return data, not a terminal or injected raw widgets. |
| Input | **Target:** Host owns composer/history, focus, contextual named actions, key configuration, modal precedence and external-editor terminal handoff. Plugins do not capture keys or control modal priority. |
| State and turns | **Target:** One authoritative `AgentLoop` writer owns durable turn admission/settlement and journal recovery. Input/render separation must not introduce another agent runtime or journal writer. Host also owns session metadata and coordinated resource replacement; capabilities cannot write authoritative session state. |
| Lifecycle | **Target:** Host owns project/session identity, inert discovery, preflight, activation, rollback, cancellation, supervision and disposal. Capability availability is projected into host status. |
| Dispatch | **Target:** Host resolves names, validates schemas/identity, admits execution and routes requests. Filesystem, shell, git, provider adapters/catalog/auth operations, skills and optional enabled tools are loadout capabilities. |
| Safety | **Target:** Credential storage, trust decisions, allowlisting, approval and execution admission remain host mechanisms. Policy can be configurable/replaceable, but no capability may bypass host enforcement. Provider-specific auth behavior is a capability; secret persistence and redaction remain host responsibilities. |
| Selection | **Target:** Provider+model identity validation, atomic switching, durable selected identity and explicit startup-default persistence are host responsibilities. Provider capabilities supply request/auth/catalog behavior, not selection authority. |

**Shipped:** Linked first-party libraries are not dynamically loaded in-process
plugins, and are not independently replaceable subprocess capabilities. The
current loadout contains both linked libraries and subprocesses. **Target:** Move
capability execution toward the supported subprocess boundary through separately
reviewed migrations, not by calling all current features plugins or moving host
mechanisms into an unrestricted extension.

## Current implementation and built-in migration inventory

**Shipped:** `dist/loadout/default.json` contains exactly six members: `core`
(`wisp-core`), `provider` (`wisp-provider`), and `skills` (`wisp-skills`) are
`library`; `fs`, `bash`, and `git` are `subprocess`. Their methods are
`fs/read`, `fs/list`, `fs/write`, `fs/edit`; `bash/run`; and `git/status`,
`git/diff`, `git/log`. `crates/cli/src/loadout.rs::LoadoutName`, `preflight`
and `activate_with_local_plugins` make `default` and `coding` aliases of this
manifest, not different capability sets. **Target:** Core's inclusion in a
bundle does not transfer durable host authority to a tool subprocess.

| Source anchors | Shipped inventory | Target disposition / migration boundary |
|---|---|---|
| `crates/cli/src/main.rs::{run_tui,tui_step,tui_input_key}`; `crates/tuilib/src/{term,layout,render}.rs` | **Shipped:** Terminal guard/event loop and key translation are compiled host code; geometry/render/restoration live in `wisp-tui`. Submit runs synchronously; idle Escape exits; only Ctrl+C/D control chords map. | **Target:** Retain host mechanism; redesign scheduling/actions before extracting concurrency. |
| `crates/frontend/src/view.rs::{SessionView,handle_key}`; `CommandPalette::open_models` | **Shipped:** Shared view owns composer/transcript, palette, model picker and overlays. `InputKey::ShiftEnter` is a named composer newline that never submits; Up/Down browse a bounded composer history (fed by the Enter path; slash commands excluded) with a stashed draft, and no longer scroll the transcript — `kk`/`jj`/`gg`/`GG`, PageUp/PageDown, Home/End and the wheel do (T05, `231d0ff3`). | **Target:** Retain host state/projection; add draft/history/precedence semantics independently. No plugin-owned frontend. |
| `crates/cli/src/session.rs::{ChatSession,open}` | **Shipped:** Compiled orchestrator owns live provider, root, approvals, loadout, registry, checkpoints, goal ledger and UI persistence; merges host and active-loadout catalogs. | **Target:** Retain session/resource controller and authoritative writer; migrate specific capabilities only, not the whole session object. |
| `session.rs::{chat_catalog,ChatExecutor::execute,submit_shell,submit_edit}` | **Shipped:** `tool/shell` and `tool/edit` are `wisp-host` pseudo-plugin catalog entries executing locally. `!command` and `/edit` reach host tool paths; bundled/local subprocess tools coexist. Host edit execution records before/after and diff accounting. | **Target:** Candidate capability migrations, with compatibility adapters and preserved admission, schemas, path checks, output limits, edit/diff/undo and recovery accounting. Renaming `tool/shell` to `bash/run` is not a migration proof. |
| `main.rs::{discover_live,apply_startup_model}`; `session.rs::{LiveProvider,cmd_model}`; `crates/provider/src`; `crates/config/src/credentials.rs` | **Shipped:** Linked adapters plus compiled discovery/auth/catalog handlers; `/model` changes active-provider model and remembers a startup default. Secret file storage is permission-checked and atomic. | **Target:** Provider-specific execution/catalog/auth belongs to capability migration; selection transaction, credential storage and default semantics stay host-owned. No immediate provider migration is authorized. |
| `crates/cli/src/command_registry.rs::{CommandId,CommandSpec,CommandRegistry}`; `session.rs::run_slash` | **Shipped:** Static built-in vocabulary drives argv/session resolution, help and palette. Session handlers include help, model, docs, policy, trust, edit, checkpoint, restore, compact, resume, diff, undo, loadout, tools, status, goal and fanout. Login/auth/logout, models, skills and plugin management have compiled argv handlers. | **Target:** Retain resolution, surface/trust enforcement and control commands. Classify capability-facing adapters (model/auth/catalog/skills/tool invocation) before migration; goal/fanout/checkpoint/compaction remain host orchestration/state seams, not evidence of contributed commands. |
| `session.rs::{cmd_resume,cmd_docs,cmd_policy,cmd_trust}` | **Shipped:** Resume rebuilds current-root journal view; docs context and policy/trust are host handlers. | **Target:** Retain recovery and enforcement; distinguish reconciliation from future session switching. Skill context is capability data, not permission to execute foreign instructions. |
| `loadout.rs::{preflight_local_plugins,activate_with_local_plugins,ActiveLoadout::drop}`; `crates/install/src` | **Shipped:** Installed/enabled/user-allowlisted local static ABI descriptors are verified before spawn; activation rolls back; teardown unregisters before shutting down children. | **Target:** Retain inert discovery, provenance, checksums and lifecycle. Richer contribution discovery requires a separate contract. |
| `crates/pluginapi/src/registry.rs::ContributionKind`; `approval.rs::{ToolCatalog,ApprovalGate}`; `crates/looplib/src/lib.rs::AgentLoop` | **Shipped:** Tool/Provider/Hook registration classes exist; catalog validation, approval, execution and journaling are host seams. | **Target:** Keep these seams authoritative. Registration metadata alone proves neither terminal provider integration nor commands/shortcuts/UI integration. |
| `main.rs::run_tui`; `command_registry.rs::CommandId::Web` (retired stub; see `web-retirement.md`); shared session/view paths | **Shipped (2026-Q?):** Web workbench entry, crate, adapter and workbench-only session methods removed; `CommandId::Web` resolves only to print the retirement notice and exit 2; non-TTY guidance names `wisp exec` only. | **Target:** Retirement landed per `web-retirement.md`; shared runtime/state mechanisms preserved (pending-approval refusal, fan-out stop/projection, projection parity). Browser automation stays a separate optional capability. |

## Seven migration-essential workflows

| Workflow | Current support | Host mechanism and capability boundary | Missing interaction / design |
|---|---|---|---|
| Startup | **Shipped:** Bare Wisp enters terminal; `discover_live` requires one ready provider with no partial failures (none configured can use fallback). Cached startup choice is separate from TUI; OAuth resolution may refresh online. Strict loadout preflight precedes terminal entry. | **Target:** Host resolves project/session identity, activates/disposes resources and reports readiness/refusals. Bundle supplies tools/providers/skills. | **Future contract:** Unified startup selection/status with visible unavailable credentials; do not call all startup network-free or silently switch providers. |
| Provider/model picking | **Shipped:** Searchable `/model` picker is active-provider-only; explicit IDs remain supported; choice also saves startup memory (`cmd_model`). Ctrl+L opens the same picker (`open_model_picker`, T06, `87a020a0`); the catalog is auth-aware across providers and reads only cache files (T07, `547f366c`). In-session login and Ctrl+P/S are absent. | **Target:** Host owns cached picker/focus/cancel, pair validation and durable switching; capabilities supply auth/catalog/request adapters. | **Future contract:** Multi-provider identity and atomic switch; cancel/failure preserves old pair; explicit save distinct from session-only selection. |
| Composer/shortcuts | **Shipped:** UTF-8 editing exists; Shift+Enter is a named composer newline that never submits and inserts at the caret; Up/Down browse the bounded composer history with a stashed draft instead of scrolling the transcript; Ctrl+C/D quit; the draft survives an overlay cancel (T05, `231d0ff3`). The external-editor chord is still absent; Tab completion ships (T15, `39013fc4`). | **Target:** Host owns editor/history, modal precedence and editor handoff. Resource completion metadata is data for host resolvers, never key ownership. | **Future contract:** Named configurable actions, newline/history/completion, draft preservation, non-accidental Ctrl+C/idle exit and external editor roundtrip. |
| Command discovery | **Shipped:** Built-in help/palette use registry metadata (`open`, `run_slash`). `wisp-commands` asset parsing does not establish reachable template commands. | **Target:** Host resolves namespace/collision/surface/trust; enabled resources may supply inert metadata only through an approved bridge. | **Future contract:** Specify command/template/skill contribution discovery, disable semantics and compatibility before implementing it. No dynamic registration or reload claim today. |
| Streaming/cancel | **Shipped:** Provider fragments redraw via synchronous submit callback; terminal input polling waits for submit. Transport cancellation is not proof of live terminal Escape abort. ABI-v0 tool calls return one terminal response. | **Target:** Host concurrently processes input/render, schedules/settles turns and bounded events; provider streaming/tool execution are capabilities. | **Future contract:** Cancel ownership/channels, one durable settlement, no unknown-side-effect replay; steering/follow-up queue consumption and recoverable drafts. |
| Session resume | **Shipped:** `/resume` clears/rebuilds current root, resets pending chain, reconciles journal IDs. Reopen durability and argv listing/headless resume are not interactive switching. | **Target:** Host owns read-only project inventory/picker, resource replacement, journal recovery and session names/info; selected capabilities rebind to session. | **Future contract:** Search/select/cancel and transactional switching/continuation; failures preserve a usable old session. No plugin-owned session store. |
| Plugin/loadout discovery | **Shipped:** Six-member bundle and local ABI-v0 tools activate transactionally; optional locals require installed/enabled/allowlisted state. Provider/hook metadata is not terminal integration. | **Target:** Host owns inert inventory, provenance/refusal status, checksums, admission, rollback/disposal; enabled tools provide bounded capabilities. | **Future contract:** Commands/shortcuts/UI contributions and hot reload are unsupported; define lifecycle and trust semantics independently rather than implying Pi extension parity. |

## Interfaces and data flow

- **Shipped:** Startup config + bundle + installed static manifests → inert
  preflight → registry/supervisor activation → merged tool catalog → approval
  gate and provider tool definitions → host status projection (`loadout.rs`,
  `ChatSession::open`). Discovery does not mean arbitrary project code is safe.
- **Target:** Terminal event → contextual host action → typed command/prompt →
  session controller → durable admission/approval → executor → supervised existing
  method (or current host tool pending migration). Preserve dispatch-time checks.
- **Target:** Bounded result/provider event → authoritative runtime settlement and
  journal → host view projection → renderer. Input/render channels must preserve
  one writer; current `Rc<RefCell<...>>` session state precludes naïve thread extraction.
- **Future contract:** Contribution metadata must be validated, inert, explicitly
  scoped, collision-checked and disabled consistently. Listing/completion must not
  execute project resources. Evaluate declarative host adapters to existing tools
  before richer APIs; this document chooses neither a new wire method nor bridge.

## Frozen-v0 compatibility and safety constraints

**Shipped:** [Protocol v0](plugin-protocol-v0.md) framing is LF JSON-RPC with
opaque base64 application bytes, a 1,048,576-byte frame cap (including LF),
65,536-byte decoded success-output cap, and one correlated terminal response.
Notifications are advisory, not streaming call output or an accounting escape.
Unknown well-formed fields are ignored; that does not implement new behavior.
Frontend kind does not travel on the wire; no raw terminal/UI integration follows
from a plugin frame.

**Shipped:** Version prose has drift: the protocol document says exact `0.1.0`,
but `crates/pluginapi/src/lib.rs::{PROTOCOL_V0,PROTOCOL_V1,PROTOCOL_VERSION}`,
`framing.rs::Frame::validate`, `transport.rs::{HostHandshake,PluginProtocol}` and
`tests/framing.rs::handshake_version_order_and_correlation` accept `0.1.0` and
`1.0.0` labels with unchanged framing; host default offer is `0.1.0`.
[The compatibility matrix](compat-matrix-v0.md) documents this promotion.
**Target:** Preserve this existing behavior, caps, framing and handshake; do not
“fix” the drift with ABI edits here. A separately bounded documentation correction
should reconcile the exact-label wording against production tests.

**Target:** Migration must preserve existing command surfaces, tool schemas,
approval/admission, bounded outputs, path/policy checks, edit/diff accounting,
journal compatibility and recovery. No new wire methods, version negotiation,
in-process loading, automatic import/rewrite, registry or network distribution
is authorized by this blueprint.

**Shipped:** Subprocesses run with ambient user authority. Allowlists, trust,
approval, path checks and supervision are not a sandbox. The loadout plan's
Key Decisions explicitly leave broader repo-local skills/templates/community
plugin project-trust coverage to EVE-83; foreign-doc trust and local-plugin
user allowlisting must not be described as universal project-resource gating.
**Target:** Configurable policy cannot bypass admission, secret handling or
journal authority, even with default-permissive tool execution.

## Bounded follow-ups (not implementation authorization)

**Target:** Each row is an independently scoped proposal with deterministic
acceptance checks. Split implementation further where needed; add authorized
scope to [roadmap](../roadmap.md), never `implementation-backlog.md` queue items.

| Task / affected seam | Acceptance check |
|---|---|
| **Future contract:** Input/execution ownership and cancellation: `wisp-cli/src/{main,session,turn}.rs`, frontend view, provider cancellation. | **Target:** Fake blocked stream proves input reaches cancel while rendering; one settlement, no replay; modal/active/idle Escape precedence fixtures. Preserve one runtime/journal writer. |
| **Future contract:** Composer actions: same terminal/view seam. | **Target:** Shift+Enter newline never submits; history differs from scrolling; draft survives overlay cancel; injected external-editor failure restores terminal and preserves draft. |
| **Future contract:** Cached provider/model selection and default semantics: CLI session/main, `wisp-config`, `wisp-provider`. | **Target:** Fake duplicate model IDs across providers, unavailable credentials/cache, cancel and failure preserve pair; next request and resume use recorded pair; session-only change does not rewrite explicit startup default. Ctrl+L reaches same picker. |
| **Future contract:** Read-only session inventory, then transactional picker replacement: CLI session and core storage. | **Target:** Scratch listing opens no writable journal; search/cancel preserves session; injected resource/open failures retain old session; chosen session alone owns rebound resources. |
| **Future contract:** Contribution design: command registry, install static ABI metadata, loadout and API registry. | **Target:** Design review specifies namespaces/collisions, surface restrictions, provenance/trust, enable/disable and lifecycle without unsupported wire behavior; inert discovery executes nothing. Conformance precedes implementation. |
| **Future contract:** Host-tool capability migration proposal: session executor, `wisp-fs`, `wisp-bash`, loadout manifest. | **Target:** Schema/command compatibility fixtures plus approval, output/path limits, before/after diff/undo and interrupted-call recovery equivalence; refusal never executes. No manifest/tool rename before proof. |
| **Future contract:** Startup diagnostics and queue/completion state: session/loadout projection and frontend view. | **Target:** Inert fixtures explain enabled/disabled/unavailable resources without secrets; bounded pure queue tests distinguish steering/follow-up and recover drafts; completion invokes no provider/tool. Input separation precedes queue wiring. |
| **Shipped (2026-Q?):** Web retirement inventory/removal: argv web entry
and shared frontend/session dependencies. Retirement landed per
`docs/design/web-retirement.md`; argv handler retired, crates and
tests moved/removed in green-gated steps; durable runtime/safety
mechanisms retained; browser automation remains a separate optional
capability, not a reason to retain workbench UI. |
| **Future contract:** Protocol-version documentation reconciliation only. | **Target:** Quote actual label acceptance and unchanged framing from production conformance tests; no ABI edits or new negotiation. |

## Verification and evidence limits

**Shipped:** This item changes only this ownership document. Source review checked
all seven workflow anchors, six manifest members, host pseudo-tools, static
command dispatch, activation/teardown, framing caps and version tests. Existing
`pi-terminal-parity.md` is preserved. No live credentials, network, interactive
terminal evidence or runtime suite execution is implied.

**Target:** Documentation acceptance checks exactly seven workflow rows, relative
links and source paths/symbols, explicit built-in migration inventory, and
qualified claims about plugins, sandboxing, streaming output, dynamic
providers/commands, reload and web removal. A doc-only diff must contain no
production/ABI/loadout or unrelated documentation changes.

**Target:** Before accepting runtime follow-ups, use deterministic fixtures plus
locked/offline `wisp-community` documentation tests and relevant CLI
`command_registry`, `default_surface`, `coding_session`, `local_plugins` tests
and `wisp-m0/tests/loadout_gate.rs`; run `bash scripts/verify.sh` and
`bash scripts/test-gates.sh` as required by [development](../development.md).
These are future gates, not test results for this documentation change.
