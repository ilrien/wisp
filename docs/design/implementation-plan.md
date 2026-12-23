# Wisp implementation plan

> **Current implementation note:** this plan is historical. The local web
> workbench stays retired; the fullscreen TUI was retired on 2026-10-29 and
> restored on 2026-11-12 under `docs/design/tui-return-v0.md`. The human
> frontend now has two surfaces: a bare `wisp` on a terminal (or `wisp tui`)
> opens the fullscreen one, and `wisp chat`, a pipe, a redirect, or a script
> runs the line CLI, with `wisp exec` for one-shot headless use and a
> read-only event-log seam. TUI and web/RPC milestone language below is not
> an active gate. See `docs/design/plain-cli-v0.md` for the line contract,
> `docs/design/tui-return-v0.md` for the fullscreen one, and
> `docs/development.md` for active verification gates.

Status: research and design complete; primary-source reviews integrated (pinned revisions); Designer checkpoint complete (proceed-with-changes, no P0 blockers) with all findings applied; contract-rehearsal findings addressed by the author, not independently re-approved; audit rounds 1–2 prompted the explicit lag→resync gate and lossless all-files quota/admission policy with storage failure gates. The research/design package was approved in audit round 3 on 2026-09-17 at 17:30:43 UTC ([archived record](../../.pi-glla/archive/20260917163205-2fpzgf.md#audit-history)); all implementation gates remain future work. Task dependencies and gate owners: [implementation-backlog.md](implementation-backlog.md). Architecture rationale: [`wisp-architecture.md`](wisp-architecture.md). Evidence standard: [`../research/harnesses.md`](../research/harnesses.md).

Non-goals for the whole plan: no runtime before M0 gates pass; no WASM before the JSON-RPC contract is stable; no public registry until M4; no claims about performance without the measurement harness from M6.

## Milestone M0 — kernel skeleton (proves the seams)

Deliverable: minimal workspace, no features, all contracts exercised by tests.

- `core`: event spine (typed events, per-session journal, bounded fan-out with lag markers), session store (append-only JSONL + resume), agent loop with fake provider, tool registry + permission gate (allow/ask/deny, decisions logged). The journal machinery includes size-triggered segment rollover without automatic history deletion, optional capped core-state snapshots, and the all-files quota/admission reservations specified in the architecture. These safety semantics ship at M0; M6 measures them under sustained load.
- `pluginapi` (subprocess JSON-RPC v0): handshake + version negotiation, tool discovery schema (Wisp's own, MCP-mapped only in the adapter), invocation with cancellation, error taxonomy; **v0 bakes in max frame size, per-call output byte caps, slow-consumer policy, unknown-field/unknown-method tolerance, and a cancellation-escalation ladder (cancel → grace T per class → SIGKILL process group → outcome-unknown)**.
- **Terminal surface milestone (historical, retired):** the former ratatui
  interface shipped, then was removed from the active workspace in
  2026-10. Its source and evidence are archived under
  `archive/tui/retirement-20261029/`; the frozen frontend-v2 `tui` tag
  remains only for compatibility fixtures.
- `cli`: binary wiring; `--headless` mode is the same core with a null frontend.

**Acceptance gates:** `cargo fmt --check`; `cargo clippy -- -D warnings`; `cargo test` includes (a) agent-loop behavioral test with scripted fake provider, (b) session crash/resume test **plus torn-tail recovery and journal-format-version/branch-field tests**, (c) plugin handshake + invocation + cancellation + crash-of-plugin tests using a fixture plugin, **plus a cancel-ignored fixture plugin exercising the full escalation ladder to SIGKILL with outcome-unknown recorded**, (d) projection parity through the shared neutral view: the web/RPC view, the headless reducer, and the terminal surface must each carry the same facts in the same order, asserted across all three rather than assumed for any one of them, (e) bounded-queue/lag-marker **and byte-cap/frame-size** unit tests, (f) startup-cancellation test: a contributor that stalls at startup is dropped and the persistence writer remains reopenable (Codex's `startup_cancellation` seam at `fcf05456`), (g) **shutdown-drain durability in both persistence/loop mount orders** (DeepSeek's tested contract), (h) **transactional registration rollback** (pi #8423 pattern) for a failing plugin factory/activation, (i) **frontend lag→journal-resync reconstruction gate**: a consumer that misses a window of live events (drop-oldest overflow) resyncs via the journal-replay primitive and its reconstructed state exactly matches an uninterrupted consumer — no lost fact, no duplicate application; capture high-water H, replay retained journal through H, resume live events after H and deduplicate by session/sequence. Compare the same versioned durable-state reducer, including raw custom-entry replay for a fresh projection; also test a compatible core snapshot and fallback after snapshot removal/version mismatch.

**Storage safety gates (M0, repeated at M6):** (j) inject unique, noncompactable custom entries until the configured quota rejects the next append: every acknowledged entry remains byte-exact and ordered on reopen, no authoritative segment is retired, no rejected invocation is dispatched, and accounted allocated bytes plus outstanding reservations never exceed Q; (k) inject snapshot oversize, write/fsync/rename failure and a crash during publication: optional snapshot creation fails safely, temporary allocations remain charged until removed, and the prior durable journal still reconstructs acknowledged state; (l) fill quota while calls are in flight: their bounded settlements fit reserved capacity, new admissions stop, and read-only replay still works; inject actual journal ENOSPC/fsync failure separately to verify no false acknowledgement and outcome-unknown recovery from durable intents without tool replay. Account for segments, old/new snapshots, temporary files, indexes, core-managed projection caches, metadata/allocation overhead and settlement reservations, not just journal bytes. Include restart accounting and crash-leftover temporary files. These are future implementation tests, not tests executed in this documentation goal.

## M1 — First-party plugins over the public API

Deliverable: `wisp-fs`, `wisp-bash`, `wisp-git` ship as subprocess plugins consuming `pluginapi` v0 (built by the repo's own build, loaded like any third-party plugin). Permission gate wired to real tool calls. One bundled provider (e.g., OpenAI-compatible) plus **provider-over-subprocess conformance: streaming chunk semantics, mid-stream cancellation, transport-death → outcome-unknown (zerostack's reconnect-replay counterexample), usage/finish events, backpressure byte caps — gated here, before M3 freezes any WASM ABI** (no reviewed project ships a provider cross-process; this seam is Wisp's validated novelty, exercised first).

**Acceptance gates:** all M0 gates on the new code; plugin conformance suite (published test harness) passes against all three first-party plugins; permission-gate behavioral tests incl. denial logging and session allowlists; the external provider plugin passes the same conformance suite; loop-policy interposition test modeled on DeepSeek's `dsh-loop-continue` pattern (turn-boundary hook steers without replacing the driver, pinned `a4c7a47`).

## M2 — MCP adapter + usability

Deliverable: `mcps` client plugin (stdio + streamable HTTP); config file with provider keys; slash commands; markdown rendering; CLI/web viewport and scrollback behavior; local plugin installation from an already-materialized path or bundle (manifest validation, checksum, enable/disable/remove — no registry yet).

**Acceptance gates:** MCP fixture server tests (tools/resources/prompts negotiation, timeout, server crash → tool marked failed, session continues; no auto-replay of non-idempotent calls on transport failure — zerostack counterexample); install/uninstall idempotency and rollback tests (DeepSeek plugin-manager patterns: manifest/lockfile rollback, build-script approval gate, profile lock); headless mode runs scripted sessions end-to-end in CI.

## M3 — WASM plugin class (phase 2)

Deliverable: `pluginwasm` host (wasmtime) implementing the **v1 plugin protocol — the stabilized successor of v0, reached through an explicit v0→v1 stabilization gate at M3 entry: conformance-discovered contract changes fold into v1, the conformance suite passes against both versions, and v0 support under the current−1 policy is verified before WASM ships**; componentized guest SDK (Rust first, then TS via jco per ecosystem maturity); capability manifest (fs/net grants), per-invocation fuel budget + epoch deadline (wasmtime examples pinned `5cde1175`); host imports enforce byte/time limits; blocked-host-call cancellation semantics documented and tested.

**Acceptance gates:** conformance suite passes against a WASM fixture plugin; capability-violation tests (fs outside grant, net without grant); fuel-exhaustion and epoch-interrupt tests; leak/reclaim test for stores.

## M4 — Distribution channels

Deliverable: prebuilt release artifacts (native executables + `.wasm`) with checksums; `cargo install wisp` path for the host; npm/PyPI packaging guides for plugin authors (managed env/dep resolution, pinned versions, no ambient lifecycle scripts without review); curated local catalog file — own registry explicitly deferred.

**Acceptance gates:** install/uninstall/upgrade behavioral tests per channel in CI containers; checksum mismatch test; version-negotiation test (old plugin + new host, current−1 policy).

## M5 — Frontend contract + ecosystem enablement

Deliverable: versioned declarative UI contribution API (panels, status items, widgets) + frontend-replacement contract; capability negotiation per surface mode (web/RPC dialogs / headless-null — pi's mode-dependent UI loss at `a8b3dd1` is the gap to close explicitly); plugin template repos for Rust/TS/Python; conformance-suite CI badge for authors.

**Acceptance gates:** web/RPC contribution tests; a fixture third-party frontend passes the contract suite, including the lag→resync reconstruction check from M0 gate (i); mode-negotiation tests (web/RPC gets dialogs, headless gets explicit no-UI, no silent undefined); template plugins pass conformance in all three languages.

## M6 — Long-session resource verification

Deliverable: scripted 8h soak harness measuring the full process tree — RSS, thread count, FD count, idle CPU%, total core-managed allocated storage (journal segments, snapshots including old/new copies, temporary files, indexes, projection caches and metadata), reservations, journal rollover and quota rejections — against **numeric thresholds stated before the run** (defaults: RSS growth < 10% after hour 1 steady-state; idle CPU < 1% single core; FDs flat; threshold values recorded in the M6 report before measurement, so the gate cannot be tuned post hoc); viewport-only rendering proof (memory does not scale with transcript length); lag-marker behavior under slow observers. **Two soak scenarios:** single-plugin baseline and multi-plugin + slow-observer (to exercise lag/resync paths) — no "bounded long-session" claim without both. Findings recorded in the research doc's measurement section (replacing project-claim comparisons with our own numbers).

**Acceptance gates:** soak CI job with explicit thresholds and regression tracking; no unbounded-growth assertions violated; idle CPU within stated budget; **all-files quota gate**: repeat M0 storage safety gates (j–l) under both soak scenarios, including unique noncompactable custom state, snapshot-write failure and quota exhaustion. Verify peak allocated bytes plus reservations ≤ the configured Q, including temporary files; preserve every acknowledged durable entry and verify equivalent lag→resync state. Reaching the quota must stop admissions rather than delete history; continued throughput is not a requirement after saturation. Report both accepted and rejected operations, snapshot sizes and peak scratch-space accounting so rejection cannot masquerade as unlimited capacity.

## Risks

| Risk | Mitigation |
|---|---|
| JSON-RPC contract v0 turns out too tool-shaped (provider/policy don't fit) | Provider-over-subprocess is exercised and gated at M1 (streaming, mid-stream cancel, outcome-unknown, usage events, byte caps) precisely to discover this before M3 freezes the WASM ABI |
| Wasmtime/component tooling churn | Pin wasmtime; gate WASM release on componentization stability; keep JSON-RPC path first-class |
| Plugin API v0 poisoning (too early, hard to migrate) | Conformance suite + current−1 policy from day one; breaking changes require migration notes; pi's transactional registration rollback (regression-tested) is the lifecycle reference |
| Former TUI renderer burden (historical) | Retired; current line CLI and headless event readers avoid a shipped renderer |
| Session-file growth / search cost (zerostack parses all session files; pi adds tree branches) | Lossless segments + optional capped snapshot caches; all-files quota and admission/settlement reservations at M0, measured at M6; saturation stops new work instead of dropping acknowledged facts; no claim of unlimited progress within finite storage |
| Community reach stalls | MCP adapter at M2 + templates/conformance at M5; cargo as *one* channel, not the identity |
| Driver-replacement scope creep | v1 promises interposition hooks, provider/tool replacement, and persistence *projections* (journal format invariants stay core); full driver replacement stays experimental until demand appears |

## Unresolved decisions (defaults chosen, revisit triggers stated)

1. Former TUI renderer choice: historical only; current frontend work targets the line CLI and headless event readers.
2. WASM phase-2 shape: WIT components (default) vs Extism manifest plugins — decide at M3 entry with SDK evidence.
3. Registry: none (default) until M4 evidence shows catalog demand.
4. Subagents: plugin over session-orchestration contract (default) — the bounded handoff/fresh-review slice is implemented by `subagents` (EVE-63), and a session can now fan bounded worker agents out through the existing supervision layer (`fanout`, see `docs/design/subagent-fanout-v0.md`): concurrency caps, cancellation, and one terminal record per promised child ship; depth stamping and the full supervision fixture set remain follow-up work (parent-ledger budget carving ships: see `docs/design/subagent-fanout-v0.md`).
