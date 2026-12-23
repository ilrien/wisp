# Wisp architecture

> **Current implementation note:** the human frontend has two surfaces —
> a **fullscreen terminal surface** (what a bare `wisp` on a terminal opens,
> and `wisp tui [session-root]` opens by name) and a **line-oriented CLI**
> (`wisp chat`, a pipe, a redirect, a script), with `wisp exec` for a
> pipe-safe one-shot turn and a read-only headless/event-log seam. The
> fullscreen renderer was retired on 2026-10-29 and restored on 2026-11-12
> under [`tui-return-v0.md`](tui-return-v0.md); its earlier source, driver,
> tests, and captures remain archived under
> `archive/tui/retirement-20261029/` with pre-cut provenance, and the
> frozen frontend-v2 TUI tag is compatibility-only. The local web
> workbench stays retired. Remaining TUI and workbench references in this
> historical architecture document are superseded unless explicitly
> labelled as past implementation or research context.

Status: research and design complete; Designer checkpoint complete — verdict **proceed-with-changes, no P0 blockers** ([`designer-review.md`](designer-review.md)) — and its findings applied. Contract-rehearsal findings were addressed by the author (not a reviewer-issued passing verdict). Detached audit rounds 1–2 identified replay and storage-policy gaps; this revision adds lossless quota/admission semantics and the corresponding plan gates. The research/design package was approved on 2026-09-17 at 17:30:43 UTC in audit round 3 ([archived record](../../.pi-glla/archive/20260917163205-2fpzgf.md#audit-history)); this is not implementation verification. Execution ownership is mapped in [implementation-backlog.md](implementation-backlog.md).

## Goal shape

Wisp is a Rust coding-agent harness: a fullscreen terminal surface (what
a bare `wisp` on a terminal opens), a line CLI for pipes, redirects,
scripts, `wisp chat` and `wisp exec`, and headless/automation modes that
orchestrate LLM-driven agent sessions with tools. The local web
workbench was retired on 2026-Q? per `docs/design/web-retirement.md`.
Current priority is the terminal/headless contract, a tiny trusted
core, and bounded long-session resource behavior.

## Recommended architecture

Layered with one non-negotiable rule: **everything plugin-shipped — tools, providers, policy hooks, persistence projections, and presentation — is done through the same public contract a third party would use.** First-party code is just the first consumer; anything that cannot live behind the public contract must justify its presence in the trusted core. The agent driver is the one deliberate exception at v1: it stays core-owned (the pi and Codex posture, both viable at scale), with DeepSeek-style **loop interposition** as the supported extension surface (turn-boundary hooks that observe and steer without replacing the driver); the driver trait exists at v1 but third-party full replacement is explicitly interposition-first and not a v1 compatibility promise.

### Trusted core (minimal)

Only the following, all versioned and auditable:

1. **Process shell** — CLI parsing, config loading, lifecycle (startup/shutdown), crash handling.
2. **Event spine** — typed event stream with durable per-session journal plus bounded live fan-out to subscribers (see "Event delivery" below). This is transport, not history: durable state reconstructs from the journal (DeepSeek's append-only session facts + separate projections, pinned `ddefc45`, are the reference; Codex's unbounded event queues at `fcf05456` are the counterexample).
3. **Session store** — append-only local persistence, resume, compaction policy hooks.
4. **Agent loop + provider contract** — the turn engine as the default `AgentDriver` implementation, behind a versioned trait; loop-policy hooks follow DeepSeek's pattern where plugins interpose on turn boundaries without replacing the driver (`dsh-loop-continue` steering on `agent/turn-stopping`, pinned `a4c7a47`); full driver replacement stays possible through the same trait but is not promised at v1 compatibility level.
5. **Tool registry + permission gate** — capability declarations, approval policy, deny/allow decisions recorded to the session log.
6. **Plugin host(s)** — loader, manifest validation, lifecycle (install/enable/disable/remove), protocol negotiation, resource quotas.
7. **Headless host** — a consumer of the same public contracts as the
   terminal (the retired workbench's local web host was another such
   consumer; see `docs/design/web-retirement.md`).

Also core-owned: compaction (core-executed operation with policy hooks only), protocol codec and version negotiation. **Frontend-specific types and styling never enter core contracts** (Codex app-server lesson; zerostack's Engine↔frontend import cycle is the counterexample).
Explicitly **not** in core: specific providers, bash/fs/git tools, MCP client, web search, memory, subagents, UI widgets, skills/prompts, packaging client logic beyond minimal manifest validation.

### First-party features as plugins

Bundled-but-external architecture: `wisp-bash`, `wisp-fs`, `wisp-git`, `mcps` (client), `wisp-search`, `wisp-memory`, `subagents` ship in the same repository and are enabled by default, but are written against the public plugin API and can be disabled or replaced by configuration. This mirrors pi's practice of shipping user-visible capability through its extension surfaces (tools, commands, providers, UI hooks) while its agent loop and session storage remain core — Wisp's driver follows the same posture (interposition-first); zerostack is a small-core *scope* analogy only (its extras are compile-time feature flags, not runtime plugins — and its GPL-3.0-only license means no code copying; see research doc). It prevents the "core is a lie" failure where real functionality bypasses the plugin API.

### Plugin classes (recommended, in launch order)

| Class | Mechanism | First release? | Rationale |
|---|---|---|---|
| Tool providers (general community path) | Subprocess speaking a versioned JSON-RPC plugin protocol (MCP-compatible tool/resource/prompt subset plus Wisp-specific lifecycle methods) | Yes | Works for Rust, JS/TS, Python, Go authors from day one; crash isolation; matches how Goose composes MCP-style extensions (its `ExtensionConfig` stdio variant, pinned `d213a3b`) and how zerostack exposes MCP |
| MCP servers (existing ecosystem) | Adapter over MCP where capabilities align | Yes | Instant ecosystem reach; strictly a subset of the general plugin contract |
| In-process trusted modules | Compiled into host, behind the same public traits | Yes (first-party only) | Preferred path for core-shipped features — a labeled preference, not a measured zero-overhead claim; offered once the conformance suite covers the seams; not the third-party installation path |
| WASM components | Wasmtime-based, capability-gated, fuel/epoch limits | No — second phase | Adds enforced capability boundary and polyglot sandboxing; adopt only after the JSON-RPC contract has stabilized so the WASM ABI wraps a proven semantic contract, not a guess |
| Native dynamic libraries | Not offered as a general path | No | Unstable Rust ABI forces C-ABI discipline on every author; crashes take down the host; revisit only as a curated specialist lane |
| Embedded scripting (Lua/Rhai/JS) | Optional later plugin class | No | Convenient for small tweaks but adds a second runtime surface; only worth it if community demand shows up |

Subprocess is the deliberate default over WASM for v1: it is what lets a Python or Node author ship a plugin the day Wisp launches, which is the actual community goal. WASM is the upgrade path for users who want sandboxing, not the admission requirement.

### Extension points (public contracts, versioned)

- **Tools**: discovery, schema (Wisp's own versioned tool schema — MCP mapping lives only in the `mcps` adapter, so MCP's tool-schema assumptions never become Wisp's ceiling), invocation, cancellation, streaming results. Protocol v0 bakes in **max frame size, per-call output byte caps, and slow-consumer policy** — message counts alone did not bound Codex's or zerostack's resource paths — plus unknown-field/unknown-method tolerance so minor releases cannot break old plugins.
- **Providers**: `Provider`/`Model` traits for chat/completion backends; first-party OpenAI/Anthropic/OpenRouter/Ollama support ships as trusted modules implementing the same traits, with at least one shipped as an external subprocess plugin to keep the contract honest. Provider-class conformance (streaming chunk semantics, mid-stream cancellation, transport-death → outcome-unknown, usage/finish events, backpressure byte caps) is a day-one gate — no reviewed project ships a provider cross-process, so this seam is Wisp's own validated novelty, not a copied pattern.
- **Agent policy / loop interposition**: turn-boundary hooks (pre/post tool, permission asks, turn-stopping observers) with explicit ordering and failure semantics — DeepSeek's serial vs `next()` waterfall contracts and Pi's first-`{block:true}`-wins, fail-safe `tool_call` dispatch (both pinned) are the references; modeled loosely on OpenCode's hook names (pinned `5a833585`) but with specified per-class error policy rather than log-and-ignore.
- **Session observers / persistence projections**: durable event subscription with reconstruction from the journal; projections as separate versioned plugins (DeepSeek's persistence/projections split is the reference). The journal's format invariants stay core-owned (writer policy, torn-tail recovery, format version, segmentation/retention and snapshot-boundary policy); what plugins may replace is projection/custom-entry behavior — full persistence-engine replacement is not a v1 promise.
- **Frontend**: declarative UI contributions (panels, status items, prompt widgets) from any plugin class. The contribution contract specifies, already at the M0 seam freeze: **ownership** (host owns all rendering; a contribution is declarative content plus typed update events, never a draw loop), **update/disposal semantics** (updates arrive as typed events; a contribution is disposed with its owning plugin in reverse registration order), **validation and quotas** (host validates schema and enforces per-plugin item/byte budgets before display), and **mode fallback** (every contribution declares its web/RPC-dialog / headless-null representation; headless is explicit absence, never silent — closing pi's mode-dependent UI gap at `a8b3dd1`). Widget schema details are deliberately deferred to M5; the lifecycle contract above is not. Full frontend replacement is a separate, explicitly versioned "frontend contract" — Codex's app-server-client (init/capability handshake, typed request/notification flow, in-process/remote transports, pinned `fcf05456`) is the strongest observed seam and the model to beat, while avoiding its `legacy_core` leak. The current web/RPC and headless modes are the reference consumers of the identical contract (zerostack's Engine↔frontend import cycle at `9744dbd` is the parity counterexample).
- **Slash commands / prompts / skills**: declarative manifest entries, no code required for the simple cases.

### Permission and trust model

Three distinct layers (lesson from Goose's Stdio/Platform split and DeepSeek's "declarations, approvals and enforcement are different mechanisms", pinned `ddefc45`): (1) **execution class** (subprocess vs in-process vs WASM) determines containment; (2) **capability grants** determine authority regardless of container — a subprocess with your credentials is not sandboxed, and DeepSeek's own host-runner is explicitly not a security boundary; (3) **runtime policy** (allow/ask/deny per tool/capability, session-scoped allowlists) decides what happens at call time, zerostack-style. Installation trust is separate from runtime authority: a checksummed install (or npm build-script approval like DeepSeek's `approvedBuilds` flow) is not an authorization.

**v1 enforcement posture (explicit):** runtime approval policy plus process separation only. Capability manifests are **advisory** until the WASM class ships host-import authority (M3); v1 subprocess plugins run with ambient user authority and are labeled as such everywhere — no UI or API copy implies containment that does not exist. An OS-sandbox lane (DeepSeek's fail-closed bwrap/Landlock/Seatbelt/restricted-token chain is the reference) is an explicit post-M3 backlog decision, never an implied default. Sandbox enforcement, when later offered, fails closed (refuse argv rather than run unprotected) and reports partial enforcement where it exists (Windows).

Per-hook-class failure semantics (protocol-spec requirement, informed by the `dsh-loop-continue` fail-open exemplar at pinned `a4c7a47`): permission asks **fail-closed** (a failed ask blocks the action); advisory steer/policy hooks **fail-open** with the error recorded (a wedged judge must not wedge the turn); observers are fire-and-forget. The protocol spec carries the authoritative table.

### Event delivery and persistence

The following **lossless v0 policy supersedes the snapshot-based history-retirement proposal from audit round 1**. Finite storage cannot support indefinite admission of arbitrary unique facts. Wisp preserves acknowledged history and stops admissions rather than silently sacrificing replay correctness.

- Events are typed, versioned, and journaled per session (append-only file) before fan-out. Model-visible session state is reconstructable from the journal alone (DeepSeek requirement); extensions may append durable custom entries and rebuild state from the active branch (pi's JSONL tree sessions). The v0 journal schema carries a **format version and branch/parent IDs** from day one (branching is unused at M0 but reserving the fields avoids pi's v1→v3 migration retrofit).
- **Durability policy (v0):** session-fact appends are group-commit fsynced before the corresponding turn is acknowledged (Codex's acknowledged persist/flush seam at `fcf05456` is the reference); an opt-in relaxed mode (interval fsync) trades tail durability for throughput and is recorded per session. **Writer policy (v0):** single-writer per session via an advisory host file lock (PID-stamped, heartbeat-renewed); a second writer fails loudly instead of interleaving; readers/projections never take the lock. Torn-tail recovery (truncate partial final line with a recorded recovery marker) is specified and gated at M0. **Append-only does not bound file size** — without policy, a long session grows without limit (Codex's unbounded event path at `fcf05456` is the resource counterexample; zerostack re-parses ever-growing session files). Recommended policy (v0): **size-triggered segment rollover without automatic deletion of authoritative history**. Snapshots are optional, disposable acceleration caches, not substitutes for durable facts. Host-memory bounds require separate bounded replay, projection and cache designs (viewport rendering, indexed segments, incremental reconstruction), verified by measurement at M6 rather than inferred from storage format.
- **Snapshot contents and reconstruction:** a core snapshot contains its schema/reducer version, session/branch identity, covered journal sequence and checksum, and the core-defined resume state at that sequence (active context, branch references, tool-call statuses and session policy). It does not claim to summarize arbitrary historical facts. Every durable custom entry retains its original bytes, namespace/schema version, branch and sequence in the authoritative journal. Plugin projections are disposable derived caches: an absent/incompatible snapshot or a newly installed projection rebuilds from original entries. Only consumers implementing the same versioned deterministic reducer are promised equivalent reconstructed state; external effects, nondeterministic plugins and ephemeral live notifications are not replayed. Unsupported entry versions return an explicit compatibility error, not silently incomplete state. Snapshots have a configured byte cap; an oversized snapshot is skipped, with journal replay remaining available.
- **All-files quota and admission:** configure a finite per-session budget Q (recommended initial default 1 GiB, an engineering choice, not a measured target). Accounting includes journal segments, old/new snapshots, temporary rollover/snapshot files, indexes, core-managed projection caches, metadata and reserved in-flight settlement bytes, with conservative filesystem-allocation overhead. Snapshot scratch space and its maximum output are reserved before writing; if they cannot fit, skip the optimization. No automatic history retirement, export or quota increase occurs. Before any side-effecting invocation, reserve bounded input/output/terminal-record capacity under the protocol byte caps; cap concurrent admissions by remaining reservation capacity. When another fact or invocation cannot fit, reject it with `storage_quota_exceeded` before dispatch, stop new turns, settle already-admitted work within its reservation, and expose the session read-only for replay/export. Arbitrarily growing custom state will eventually reach this state: bounded storage is not a promise of unlimited progress. Explicit owner-authorized deletion/export or a quota change is required to regain capacity; external exports and ambient-authority plugin writes are outside this core-managed quota and are not claimed bounded.
- **Persistence failure:** snapshot publication uses a reserved temporary file, checksum verification, fsync, atomic replacement and directory fsync; any failure leaves the prior snapshot and authoritative journal intact, discards only the failed temporary cache when safe, and falls back to replay. A journal append/fsync failure stops admissions and emits a non-durable visible error; no success acknowledgement is sent for the failed write. Preserve the last durable prefix, recover a torn tail on reopen, and mark dispatched-but-unsettled calls outcome-unknown from their durable intent records; never automatically repeat external effects. Reserved quota cannot guarantee available physical disk against unrelated writers or hardware failure. The default durability guarantee covers successfully fsynced acknowledgements under the filesystem's durability assumptions; relaxed mode retains its explicit tail-loss caveat.
- Live subscribers get bounded channels with explicit lag policy (drop-oldest with a marker event, never unbounded growth), and the frontend contract includes an explicit **journal-resync/replay primitive** so a third-party UI that falls behind can recover state without a restart — replay is served from retained authoritative journal segments; a compatible core snapshot may accelerate core-state reconstruction, but never replaces raw custom-entry replay. The reader captures a durable high-water sequence H, replays through H, then resumes live events strictly after H, deduplicating by session/sequence; a second gap triggers another resync. Equivalence applies to the versioned durable-state reducer described above (acceptance-gated at M0 and M5), not arbitrary external side effects. Control/cancel signals ride a separate channel from bulk data, so liveness never depends on unbounded queues (the conscious inverse of Codex's unbounded event path).
- Durable state reconstruction reads the journal, not the live bus.
- Plugin observers are fire-and-forget with explicit error reporting. Mutating-hook failure semantics are **per class** (the authoritative table lives in the protocol spec; see "Permission and trust model"): permission asks fail-closed, advisory steer/policy hooks fail-open with recorded errors, observers never awaited. Registration is transactional: staged changes commit only after successful activation (pi's factory rollback, regression-tested), disposal runs in reverse order (DeepSeek effects), and malformed manifests produce provenance warnings, not crashes (Codex).

### Cancellation, crash, and resource control

- Every tool call and plugin invocation carries a cancellation token; timeout defaults per plugin class (zerostack's 10s-connect/20s-tool MCP defaults are a reference point, not a mandate).
- Cancellation is structured: stop admissions → signal work → drain started calls → synthesize results for unstarted calls → durable settle, with per-step commit ordering (DeepSeek's scheduler contract). Cross-process escalation ladder: cancel RPC → grace period per plugin class → SIGKILL of the descendant-aware process group (pi's bash tree-kill as cleanup reference) → **outcome-unknown** recorded as a representable result state. A transport failure never auto-replays a non-idempotent tool call (zerostack's reconnect-retry is the counterexample).
- Subprocess plugins: supervised process groups with descendant-aware kill (pi's bash tree-kill cleanup is the reference), hard kill on session end, restart/backoff policy, output caps **in bytes** (zerostack's uncapped pipe/hook drains are the counterexample).
- WASM plugins (phase 2, M3): fuel budgets and epoch deadline per invocation (wasmtime pinned `5cde1175`); host imports enforce their own byte/time limits because guest interruption does not cancel a blocked host call.
- Host-side: bounded queues everywhere — messages **and** bytes, with slow-consumer overflow/coalescing policy; transcript rendering over a viewport window, not full history; session files append-only with the bounded-reconstruction requirements from "Event delivery and persistence"; periodic RSS/FPS harness in CI-style smoke tests (measurement, not benchmark claims). Note the field counterexamples: Codex's unbounded event queues, zerostack's uncapped sinks/prompt truncation after `read_to_string` — neither is a copy target.
- Long-session memory discipline is a design invariant (bounded structures, explicit reclamation), verified by tests — not an assertion that "Rust fixes it".

### Compatibility strategy

- **Compatibility strategy** — one compatibility document and one conformance suite, parameterized per versioned contract (plugin protocol, manifest, provider, frontend) to control the version matrix. Plugin API version negotiated at handshake; core supports current and previous major. Semantic versioning on the plugin API crate; breaking changes require a migration note and a conformance-test update. Unknown fields and unknown methods are tolerated (never fatal) in v0 so minor releases cannot break existing plugins. The conformance suite — a published test harness that plugin authors run against their plugin — is the highest-leverage community-support practice inferred from the reviewed ecosystems' own test seams (pi's factory-rollback regression, DeepSeek's drain specs, Codex's startup-cancellation test).

## Alternatives considered and rejected (with reasons)

- **"WASM-only plugins from day one"** — strongest isolation story, but blocks the JS/Python community at launch and couples the whole API to a young toolchain; chosen as phase 2 instead.
- **"Native dylib plugins"** — ABI churn + host crash blast radius; Codex's `Arc<dyn ToolContributor>` registry shows the honest version of this is trusted composition, not isolation (research doc correction #6); not the default path.
- **"MCP as the only plugin API"** — MCP covers tools/resources/prompts, not provider/policy/session/frontend extension; using it as the sole contract would hard-code today's tool-schema assumptions into Wisp's ceiling.
- **"Renderer widgets exposed directly to plugins"** — couples plugin ABI to a UI library version; declarative contributions keep the render loop trusted. Pi's render(width) contract is a useful reference for the contribution surface.
- **"Cargo as the only distribution"** — crates.io is source-only and Rust-only; fine as a channel for Rust-executable plugins, inadequate as the whole story (see research doc distribution table).
- **"DeepSeek-style total service composition"** — the strongest plugin-first statement in the field (driver, registry, persistence, adapters as config rows), but it makes the loader/composition machinery itself a large trusted substrate and its dev-preview compatibility posture is not yet an ecosystem stability guarantee; Wisp adopts its contracts (replaceable driver trait, projection plugins) while keeping a smaller, explicitly versioned substrate.

## Open items (explicitly unresolved)

1. JSON-RPC plugin protocol schema details — shaped by the reviewed contracts (Codex client handshake, DeepSeek loader entries, pi ExtensionAPI); finalized after the Designer checkpoint.
2. The fullscreen renderer shipped, was retired in 2026-10, and returned
   on 2026-11-12 under `docs/design/tui-return-v0.md`: the renderer crate
   and CLI driver are workspace members again, the `crates/tui`
   renderer crate and the CLI driver are restored; the driver module is the
   only place in the CLI that names a terminal library, and the feature is
   default-on so a `--no-default-features` build still produces the
   std-only line binary. Its archived source and evidence stay recorded
   under `archive/tui/retirement-20261029/`; `FrontendKind::Tui` remains a
   frozen compatibility tag. The line CLI and headless/event readers remain
   supported surfaces, with details in `docs/design/plain-cli-v0.md`.
3. WASM phase-2 scope: WIT components vs Extism-style manifest plugins — decide at M3 entry with SDK evidence.
4. Registry/catalog: remote installation stays disabled; a future catalog may describe local materialization only, and any own registry remains deferred.
5. Subagent/parallel-agent design: plugin over a session-orchestration contract (pi-subagents demonstrates viability, pinned `07bd09e`); the v0 contract is implemented in [`subagents-v0.md`](subagents-v0.md).
6. Agent-driver replacement: trait exists at v1, compatibility guaranteed only for interposition hooks; full third-party driver replacement deferred until demand appears.

None of these are assumptions smuggled into the design; each has a default and a revisit trigger, to be finalized after the Designer checkpoint.
