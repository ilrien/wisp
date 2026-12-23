# Wisp implementation backlog

> **Current implementation note:** this backlog is a historical planning
> record. The web workbench stays retired; the fullscreen TUI was retired
> on 2026-10-29 and restored on 2026-11-12 under
> `docs/design/tui-return-v0.md`. A bare `wisp` on a terminal (or `wisp tui`)
> opens the fullscreen surface; `wisp chat`, a pipe, a redirect, or a script
> runs the line CLI, and `wisp exec` is the one-shot headless path. Old
> terminal/web acceptance rows are not active gates. See
> `docs/design/plain-cli-v0.md` for the line contract,
> `docs/design/tui-return-v0.md` for the fullscreen one, and
> `docs/development.md` for current behavior and verification.

Status: execution roadmap for the 51 queued WISP items, 2026-09-17. This document is planning, not evidence that the implementation gates have passed. EVE-01 changes documentation only.

Sources: [architecture](wisp-architecture.md), [milestone plan](implementation-plan.md), [Designer dispositions](designer-review.md), and the queued EVE-01–EVE-51 objectives. The research/design goal was approved at **2026-09-17T17:30:43.319Z**, after two repair rounds: [archived verdict](../../.pi-glla/archive/20260917163205-2fpzgf.md#audit-history). Approval covers the research and design, not unbuilt software.

## Execution and authorization boundaries

- **Useful product before ecosystem breadth:** the first product finish line is the M2 local alpha at EVE-38, after M0 and M1 gates. Protocol stabilization/WASM, distribution and richer frontend contributions follow; they do not block the alpha.
- **Dependency rule:** in the table, each item depends on its named predecessor having satisfied its queued acceptance criteria. This deliberately conservative serial chain makes every earlier dependency transitive, including the M0/M1/M2 exit gates. “Owner” below means the responsible WISP work item, not an invented person or a new agent. Queue positions can change; these stable WISP identifiers do not. Reordering requires checking and updating prerequisites first.
- The queued objective text remains the per-item scope/acceptance contract; the table is its dependency and milestone index, not permission to discard its detailed checks. No new queue items are added here. Changes to a gate must preserve the approved invariants and be recorded before testing, not tuned after a failure.
- **EVE-01:** documentation only. **EVE-02 onward:** local implementation, controlled temporary-workspace fixtures, localhost mock providers/MCP servers, local packaging and explicitly planned resource runs. Bounded dependency/toolchain acquisition for development is distinct from running untrusted third-party harnesses or ambient package lifecycle scripts.
- **Separate authorization required:** publication or uploads, pushes/remote repository changes, registry/account creation, paid API calls, use of private credentials, destructive actions outside disposable fixtures, user-profile plugin installs, and export/deletion of real session history. Preparing a CI file or release bundle does not authorize remote execution or release publication. Never fabricate Git identity, change branches, or create remotes; EVE-01 found no Git repository.
- v1 subprocess approval policy is not a sandbox: plugins retain ambient user authority. WASM import enforcement comes at M3; a general OS-sandbox lane is not implemented by this queue. Do not imply otherwise in alpha trust copy.
- Grok identification is unresolved, nonblocking and not a new research task. Search/memory plugins, full driver replacement, recursive subagent execution, extra provider adapters and a hosted registry are not promised by this alpha. EVE-37 designs orchestration only. Architecture references to eventual bundled features are direction, not additional queue authorization.

## Portability: Linux-first, reversible

Initial development and local alpha validation target Linux on the available host. This is a reversible sequencing default, not a permanent API restriction or evidence of macOS/Windows support. Preserve OS-neutral public contracts; isolate platform implementations. Do not translate Linux-only test success into cross-platform support claims.

| Concern | Implementation owner | Verification/revisit owner | Required evidence before another OS is supported |
|---|---|---|---|
| Toolchain, target triples and dependency availability | EVE-02 | EVE-03, EVE-43, EVE-51 | Record exact tested host/target and MSRV; cross-check is not runtime validation |
| File locks, fsync/directory sync, atomic replacement and allocation accounting | EVE-09–EVE-13 | EVE-22, EVE-50, EVE-51 | Native filesystem crash/locking/quota tests; disclose unsupported guarantees |
| Process trees, shell argv and termination | EVE-16–EVE-17, EVE-24 | EVE-22, EVE-30, EVE-51 | Native descendant cleanup and cancel-ignored tests; no SIGKILL assumption in portable API |
| Paths, symlinks and filesystem case behavior | EVE-23, EVE-33 | EVE-30, EVE-38, EVE-44 | Temporary-directory path/conflict/install rollback tests on each claimed OS |
| CLI viewport, Unicode, resize and input (the "web" half retired with the workbench) | EVE-34 | EVE-38, EVE-46, EVE-51 | Projection tests plus fullscreen-frame goldens and both-surface input evidence per `docs/design/tui-return-v0.md`; workbench input evidence is historical per `docs/design/web-retirement.md` |
| WASM toolchain and host import support | EVE-40–EVE-42 | EVE-43, EVE-51 | Supported guest SDK/host-target matrix and native fixture conformance |
| Process-tree RSS/CPU/FD metrics | EVE-49 | EVE-50, EVE-51 | Attributable native measurements; unavailable metrics explicitly unverified |

EVE-03 establishes the tested/unsupported matrix; EVE-38 records alpha gaps; EVE-43 and EVE-51 revisit support from evidence. Lack of another OS runner is recorded rather than bypassed with fake passing checks.

## Dependency and milestone index

Every dependency is an WISP identifier. Milestone labels describe where the item's deliverable lands, not a claim of completion. EVE-51 is the final cross-milestone local readiness check.

| Item | Deliverable / scope | Depends on | Milestone | Exit evidence (in addition to queued criteria) |
|---|---|---|---|---|
| EVE-01 | Durable roadmap and reconciled research status | Approved research | Planning | All 51 items and all gates mapped |
| EVE-02 | Minimal Rust workspace and dependency graph | EVE-01 | M0 | fmt/check/clippy/test pass; no provider types in core |
| EVE-03 | Local quality commands and CI definition | EVE-02 | M0 | Positive/negative gate fixtures; platform matrix |
| EVE-04 | Typed identities, events, versions and errors | EVE-03 | M0 | Serialization and invalid-input tests |
| EVE-05 | Deterministic model/clock/I/O/process fixtures | EVE-04 | M0 | Controlled streams, cancellation and fault injection |
| EVE-06 | Plugin v0 framing and negotiation | EVE-05 | M0 | Byte caps, fragmentation, malformed/unknown method tests |
| EVE-07 | Bounded event fan-out and control channel | EVE-06 | M0 | Message/byte overflow, lag and responsiveness tests |
| EVE-08 | Authoritative journal and durable acknowledgements | EVE-07 | M0 | Byte-exact custom entries, sequence and branch replay |
| EVE-09 | Single writer, fsync and crash recovery | EVE-08 | M0 | Lock contention, torn tail and fsync faults |
| EVE-10 | Lossless segment rollover and incremental replay | EVE-09 | M0 | Cross-segment reconstruction without full-history reads |
| EVE-11 | All-files quota and restart accounting | EVE-10 | M0 | Allocated bytes plus reservations bounded by Q |
| EVE-12 | Admission and in-flight settlement reservations | EVE-11 | M0 | Reject before dispatch; preserve acknowledged prefix |
| EVE-13 | Optional capped core snapshots | EVE-12 | M0 | Publication fault/oversize/version fallback tests |
| EVE-14 | High-water frontend resync and deduplication | EVE-13 | M0 | Lagging and uninterrupted durable reducers agree |
| EVE-15 | Transactional activation and reverse disposal | EVE-14 | M0 | No ghost registrations after failed activation |
| EVE-16 | Bounded subprocess supervision | EVE-15 | M0 | Crash/hang/output-limit fixtures and provenance |
| EVE-17 | Structured cancellation and owned-descendant escalation | EVE-16 | M0 | Cancel-ignored termination and outcome-unknown records |
| EVE-18 | Public tool registry and approval policy | EVE-17 | M0 | Denial and unavailable approval prevent dispatch |
| EVE-19 | Fake-provider core agent loop | EVE-18 | M0 | Deterministic turn/tool/cancel/restart behaviors |
| EVE-20 | Library-independent frontend host contract | EVE-19 | M0 | Headless reference consumer and capabilities |
| EVE-21 | Fullscreen terminal interface (shipped, retired, restored) | EVE-20 | M0 (historical) | Source archived and restored per `tui-return-v0.md`; the frontend-v2 `tui` tag remains compatibility-only, and the line CLI contract is in `plain-cli-v0.md` |
| EVE-22 | M0 integrated exit gate | EVE-21 | M0 exit | All M0 (a–l) and quality gates pass |
| EVE-23 | Filesystem subprocess plugin | EVE-22 | M1 | Temporary-workspace edits, conflicts, paths and limits |
| EVE-24 | Shell subprocess plugin | EVE-23 | M1 | Harmless command, exit, saturation and cancellation tests |
| EVE-25 | Read-only Git subprocess plugin | EVE-24 | M1 | Temporary repository status/diff/conflict fixtures |
| EVE-26 | Provider contract and bundled mock-tested adapter | EVE-25 | M1 | Stream/usage/error/redaction tests, no paid calls |
| EVE-27 | External provider plugin | EVE-26 | M1 | Streaming/cancel/death/usage/backpressure conformance |
| EVE-28 | Policy interposition hooks | EVE-27 | M1 | Ordered permission/advisory/observer failure semantics |
| EVE-29 | Author-usable local conformance runner | EVE-28 | M1 | Good fixtures pass; broken fixtures fail usefully |
| EVE-30 | M1 coding-session integration gate | EVE-29 | M1 exit | Approved fixture edit/command/Git flow and parity |
| EVE-31 | Configuration precedence and secret handling | EVE-30 | M2 | Invalid/missing config and redaction fixtures |
| EVE-32 | MCP stdio/HTTP adapter | EVE-31 | M2 | Negotiation, permission, timeout and no replay on death |
| EVE-33 | Local/pinned-source plugin installation lifecycle | EVE-32 | M2 | Locking, checksum, approval and atomic rollback |
| EVE-34 | Markdown, viewport and input usability (CLI projection; the "web" half retired with the workbench) | EVE-33 | M2 | Long-transcript/Unicode/parity tests |
| EVE-35 | Declarative commands/prompts and session navigation | EVE-34 | M2 | Discovery/collision/resume and branch semantics |
| EVE-36 | Bounded model context and compaction hooks | EVE-35 | M2 | Context reduction preserves journal provenance |
| EVE-37 | Optional orchestration contract design only | EVE-36 | M2 | Ownership/budget/cancel design; no recursive runtime |
| EVE-38 | Useful local alpha integration gate | EVE-37 | M2 exit | Clean-profile mocked coding/MCP/resume workflows |
| EVE-39 | v0→v1 stabilization and migration matrix | EVE-38 | M3 entry | Both supported versions pass parameterized conformance |
| EVE-40 | WASM substrate decision and design checkpoint | EVE-39 | M3 | Component/Extism evidence and explicit import authority |
| EVE-41 | WASM host and minimal Rust guest | EVE-40 | M3 | Grant/fuel/epoch/store/conformance fixtures |
| EVE-42 | WASM host-call and resource failure verification | EVE-41 | M3 exit | Blocked-call cancellation and repeat reclamation |
| EVE-43 | Local release artifact pipelines | EVE-42 | M4 | Artifact/checksum/notices/supported-target smoke tests |
| EVE-44 | Distribution upgrade and rollback verification | EVE-43 | M4 exit | Channel/version/checksum/interruption tests |
| EVE-45 | Declarative UI contributions (RPC + headless contract; the "web" host half retired with the workbench) | EVE-44 | M5 | Ownership, quota, updates, disposal and mode fixtures |
| EVE-46 | Independent fixture frontend (headless/RPC) | EVE-45 | M5 | Public-only control/approval/cancel/resync conformance |
| EVE-47 | Rust/TS/Python plugin starter templates | EVE-46 | M5 | Clean-directory applicable conformance in all three |
| EVE-48 | Community, compatibility and catalog guides | EVE-47 | M5 exit | Implemented-contract examples; no hosted registry |
| EVE-49 | Process-tree and storage measurement harness | EVE-48 | M6 | Short attributable runs and missing-metric reporting |
| EVE-50 | Two bounded eight-hour resource scenarios | EVE-49 | M6 exit | Predeclared thresholds, quota/fault and state evidence |
| EVE-51 | Local packaged release-readiness verification | EVE-50 | M0–M6 closure | All gates rerun; tested-platform/known-limit report |

### Avoiding artificial dependency cycles

EVE-05 creates scripted fixture primitives; EVE-26 refines the real provider adapter, not the first fake interface needed by M0. EVE-14 builds reducer/resync primitives; EVE-20 integrates them into the public frontend host. EVE-12 tests admission reservations through a fake dispatcher before EVE-19 wires the production turn loop. EVE-15 tests resource ownership with fixture processes, then EVE-16 supplies production supervision. EVE-22 owns integration verification of these seams; later implementation must not leave placeholder safety behaviors in order to pass M0. EVE-43 prepares channel tooling and guides; EVE-47 turns those into complete author starter templates. The chain is serial for execution, not a requirement to import later crates into earlier ones.

## Acceptance ownership: M0

All code-changing items inherit bounded `cargo fmt --check`, `cargo check --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` from EVE-03 onward (EVE-02's own queued objective lists the same four commands for the initial workspace; EVE-03 productizes them for all later items). Add applicable feature/target matrices as they become real; failures are not waived just because a smoke path passes. EVE-22 is the integrator for **all** M0 requirements below, and EVE-51 rechecks them on packaged artifacts. These are future tests, not results of this roadmap item.

| Plan gate | Implementation/test owner | Required acceptance behavior |
|---|---|---|
| M0 (a) | EVE-05, EVE-19 | Scripted model drives deterministic multi-turn tool behavior |
| M0 (b) | EVE-04, EVE-08–EVE-10 | Crash/resume, torn tail, version and branch/parent fields preserve durable prefix |
| M0 (c) | EVE-06, EVE-16–EVE-17 | Handshake/invocation/cancel/crash plus cancel-ignored escalation and outcome-unknown |
| M0 (d) | EVE-20–EVE-21 | RPC and headless exercise the identical frontend contract (the retired web workbench did too before `docs/design/web-retirement.md`); the terminal gate is superseded |
| M0 (e) | EVE-06–EVE-07 | Bounded queues, lag markers, frame-size and output-byte caps |
| M0 (f) | EVE-09, EVE-15–EVE-17 | Startup cancellation drops stalled contributor and leaves writer reopenable |
| M0 (g) | EVE-09, EVE-17, EVE-19 | Shutdown drains durably in both persistence/loop mount orders |
| M0 (h) | EVE-15 | Failed factory/activation rolls back all staged contributions |
| M0 (i) | EVE-10, EVE-13–EVE-14, EVE-20 | High-water lag replay, sequence deduplication, repeated gaps, fresh custom projection and compatible/missing snapshot parity |
| M0 (j) | EVE-08, EVE-11–EVE-12 | Unique noncompactable custom state saturates Q; acknowledged bytes survive; rejected calls never dispatch |
| M0 (k) | EVE-11, EVE-13 | Snapshot oversize/write/fsync/rename/crash failure retains authoritative journal; temporary space stays charged |
| M0 (l) | EVE-09, EVE-11–EVE-12, EVE-17 | In-flight reserved settlement, stopped admissions, readable replay, real ENOSPC/fsync failure, no false acknowledgement or repeated external effects |
| Cross-cutting storage | EVE-10–EVE-13 | Lossless rollover; all files, overhead, reservations and crash leftovers accounted on restart; snapshot contents/caps explicitly versioned |
| Cross-cutting contracts | EVE-04, EVE-06, EVE-18, EVE-20 | Public type boundaries, explicit unknown-method errors, fail-closed approval and frontend capabilities |

## Acceptance ownership: M1–M6

| Milestone / exit owner | Requirements and responsible items |
|---|---|
| M1 / EVE-30 | Carry M0 checks onto new code (EVE-23–EVE-29); filesystem/shell/Git conformance (EVE-23–EVE-25, EVE-29); real permission denial/logging/session allowlists (EVE-18, EVE-23–EVE-24); external provider streaming, mid-stream cancellation, outcome-unknown, finish/usage and byte pressure (EVE-26–EVE-27); loop-policy interposition and per-hook failure table (EVE-28); common conformance harness for all first-party plugins (EVE-29) |
| M2 / EVE-38 | MCP tools/resources/prompts negotiation, timeout, crash, continued session and no non-idempotent replay (EVE-32); local manifest/checksum/enable/disable/remove, locking, install/uninstall idempotency, approval and rollback (EVE-33); config/keys with secret redaction (EVE-31); commands, markdown, scrollback and resume (EVE-34–EVE-35); bounded context with lossless history (EVE-36); scripted headless end-to-end clean-profile CI fixtures and headless projection parity (the "web" half retired with the workbench; EVE-38); optional orchestration design only (EVE-37) |
| M3 / EVE-42 | Freeze v1 only after subprocess evidence; v0/v1 current/previous matrix and migration notes (EVE-39); explicit WIT/components versus Extism decision and SDK feasibility (EVE-40); Rust guest and host conformance, fs/net grant denial, fuel/epoch limits, store reclaim (EVE-41); blocked-host-call cancellation, malformed guests and memory limits (EVE-42). TS componentization is conditional on EVE-40 evidence; a documented unsupported guest path is not a passing TS WASM claim. TS subprocess authoring remains available through EVE-47 |
| M4 / EVE-44 | Local native/WASM artifacts, checksums, license notices, Cargo host installation path and JS/Python packaging guides with pinned managed environments and build-script review (EVE-43); per-channel install/uninstall/upgrade, old/new version compatibility, checksum mismatch and interruption rollback in controlled environments (EVE-44). No publication is needed to pass local packaging gates |
| M5 / EVE-48 | Host-owned declarative UI schemas, typed updates, disposal and per-plugin byte/item validation (EVE-45); explicit RPC-dialog/headless-null mode tests (the retired workbench's dialog mode is historical; EVE-45–EVE-46); fixture third-party frontend passes control and lag/resync suite (EVE-46); Rust/TS/Python templates pass applicable conformance (EVE-47); local CI badge configuration/instructions and community/migration/catalog guides aligned to implemented behavior (EVE-48), without claiming an externally awarded badge |
| M6 / EVE-50 | Full owned process-tree RSS/thread/FD/CPU plus all allocated core-managed storage and reservations (EVE-49); two bounded 8h scenarios, single-plugin and multi-plugin/slow-observer (EVE-50); viewport-only memory behavior, lag/resync and M0 (j–l) fault cases rerun under load (EVE-50); declare thresholds before measurement: default RSS growth <10% after hour 1, idle CPU <1% single core, FDs flat, allocated bytes plus reservations ≤ configured Q (EVE-50). Record actual platform, sampling method, accepted/rejected operations, peak scratch space and snapshot sizes. Saturation stops work; do not mask failure by silently changing the workload or thresholds |
| Closure / EVE-51 | Re-run applicable M0–M6 checks against local bundles, preserve evidence of failed/unsupported targets, state known limits and fix blocking regressions before release-readiness claims. Remote publication remains separately authorized |

## M2 alpha product contract

**EVE-38 owns the first useful local alpha.** A clean temporary profile can configure the bundled adapter against a local mock endpoint, explicitly activate first-party plugins, start a local headless session (the "local web" option retired with the workbench), read a fixture project, make an approved exact edit, execute a harmless fixture command, inspect Git diff, call a negotiated MCP fixture tool and resume the session. Denial/cancellation/error states are visible, credentials are redacted, session facts survive restart, and headless projections agree with the terminal after lag (the "web" half retired with the workbench).

This is a usable integration milestone with an actual adapter, **validated with mocks**. It is not evidence of live-provider reliability or measured coding quality. Using a real account/API requires separate authorization. WASM, polished community widget schemas, external publication, a hosted registry and recursive subagents are not alpha prerequisites. Core storage/quota, bounded output and cancellation safety are prerequisites and cannot be deferred until M6.

## Roadmap verification checklist

- Exactly one table row for each EVE-01–EVE-51; each row names a milestone, predecessor and exit evidence.
- Every dependency is earlier in the chain (except the approved research prerequisite); no cycles or missing identifiers.
- M0 (a–l) each has an owner and EVE-22 integration responsibility; M1–M6 each has acceptance owners and an exit owner.
- Linux-first, portability revisit owners, M2 scope and authorization limits are explicit.
- Research-status headers link to the archived approval without implying implementation verification.
- EVE-01 creates no production code, workspace manifest, external resource or new queue entries.
