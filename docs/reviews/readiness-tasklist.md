# Wisp readiness tasklist · 2026-11-28

The [readiness audit](../audit-2026-11-28.md) establishes the evidence. This is
the delivery order for a polished local coding harness. The existing
[WISP roadmap](../roadmap.md) owns the serialized work and protocol contracts.
Use the IDs here to track readiness outcomes across those items.

## Exit gates

| Gate | Required end-to-end evidence |
| --- | --- |
| **Install** | Fresh Linux x86-64 artifact and profile in a scratch project. The documented install and bare `wisp` start work with all first-party coding tools. An offline loopback provider drives the edit/test/review/resume flow from both regular install channels. Capture the terminal and assert filesystem contents separately. |
| **Daily use** | Cover first setup, project trust, model selection, ranked command and file search, an approved edit, a failing then successful check, review, interruption, resume, and selective recovery. Exercise clean and dirty repositories and short and wide panes. Keep prompt text, focus, pending decisions and journal outcomes consistent through redraw and reopening. |
| **Unattended use** | A scripted caller can distinguish model success, demo mode, failed verification, missing credentials, refusal, interruption, and incomplete usage. Exit statuses, structured output, and journal boundaries agree. Fixtures exercise failure at provider, tool, storage and process boundaries. |
| **Supported surface** | Record native evidence for each advertised platform and provider flow. Keep the locked/offline gates and fixture runs reproducible. Keep paid, live-provider and quiet-host measurement separate from offline conformance. |

Run the probes as suites from the real binaries and packaged layout. Keep
lower-level goldens for rendering and failure isolation. An operator should
be able to run the acceptance matrix without manually checking individual
commands.

## Exit-gate declaration · 2026-12-27

The operator-runnable acceptance matrix (`dist/acceptance.sh`, dispatched
through `.github/workflows/acceptance.yml`) built both documented install
channels on `ubuntu-24.04` from commit `0429d873` — the native archive from
`dist/package.sh` and the local source install from `dist/install-local.sh`
— and ran the gate probes as suites from those installed binaries with
offline loopback providers. Acceptance run `52059636775` passed all 34
suites across the four gates (artifact `wisp-acceptance-52059636775-1`:
`summary.md`, `results.tsv`, and 37 per-suite/build logs with zero
`test result: FAILED`). On the same commit, verify run `52053993757` passed
fmt, check, clippy, the MSRV floor, the crate-lint manifest, and all 18
negative gate fixtures; tests run `52053993791` passed the workspace suite
with 225 `test result: ok` lines and zero `test result: FAILED`. The
native-platform run `52057678765` on `0429d873` passed all three host jobs
(Linux arm64, macOS arm64, Windows x64 — see the Supported surface row).
No paid or live provider ran; the matrix refuses `WISP_LIVE_TEST` and those
checks stay opt-in in `.github/workflows/live-provider.yml`.

An earlier declaration on the same day used `b19c68dc` (acceptance run
`52037011961`, verify `52036942791`, tests `52036942779`); those results
remain valid for that commit and are superseded by the `0429d873` runs
above.

| Gate | Status | Evidence on `0429d873` | Remaining gap |
| --- | --- | --- | --- |
| **Install** | **Closed** | Both layouts ship `wisp`, `wisp-fs`, `wisp-bash`, and `wisp-git`, report `wisp 0.1.0`, resolve the `core`/`fs`/`bash`/`git`/`provider`/`skills` loadout with no `MISSING` member, pass `wisp doctor --format json`, and the native manifest stamps `x86_64-unknown-linux-gnu` as `validated: true` (`install-probes`). `install-smoke` verifies checksums, notices coverage, the WASM preamble, both channels, and the loopback edit, verification, review, recovery, interruption, resume, and provider-failure journeys from both layouts with terminal captures and separate file/Git-index assertions. Bare `wisp` on a PTY opens the local browser companion with a private loopback URL, matching the current documented default (`install-bare-wisp-native/source`, 16 tests each); the 20-test browser-companion `web` suite also passes from both installed binaries (`install-web-native/source`), including loopback prompts with `tool/edit`, shell approvals, reload, and restart persistence. The fullscreen terminal journeys explicitly launch `wisp tui`. | None. |
| **Daily use** | **Closed** | Both layouts pass the 27-test installed-binary `pty_surface` suite (`daily-pty-native/source`), covering first setup and masked login, model picker and provider recovery, ranked command/file completion and search, approved edit, failed check then recovery and successful check, review, interruption, resume, selective recovery, and reopening at 44×16 and 80×24; it asserts pane captures, file contents, Git index bytes, and journal stages. `authority_matrix` and `policy_trust_matrix` pass from both layouts (project trust, policy persistence, approval replay), `changes` passes (dirty-tree review, staged/unstaged/conflicted views, repository search), the clean-repository probe verifies clean `changes`/`review`/`staged` output, `frontend` and `tuilib` cover ranked search and render goldens, and `resize-matrix.sh` walks 12 named sizes in a real `wisp tui` pane (3 refused by tmux's floor) and exits 0 cleanly. The `TMUX_BIN` ordering bug that stopped `resize-matrix.sh` under `set -u` was fixed in this change. | None. |
| **Unattended use** | **Closed** | The unattended suites pass from both installed layouts. `exec` (32 tests) covers text, NDJSON, and final-json contracts, with exit statuses and journal boundaries distinguishing model success, demo mode, failed shell verification, missing credentials, refusal, and SIGINT interruption. `provider_failures` covers 429 retry/exhaustion, 401 rejection, model switch, OAuth refresh failure, and custom-endpoint failures; `queue` and `fleet` cover cancellation and resume; `events`, `state`, `report`, and `usage` agree on journal boundaries and incomplete-usage reporting; `coding_session` (14 tests) covers edit/verify/replay/resume, review path selection, configured deny, partial/interrupted provider runs, SIGINT cleanup, and selective recovery. | None. |
| **Supported surface** | **Closed** | Acceptance run `52059636775` passed the Supported surface suites on `0429d873` from both installed layouts: the host probe records Linux x86_64, target `x86_64-unknown-linux-gnu`, the validated manifest, and offline-only execution; offline `provider` tests (126), `config` credentials and trust tests (27), and `auth` plus `oauth` tests (17) pass. Native-platform run `52057678765` passed all three host jobs: Linux arm64 (`ubuntu-24.04-arm`, job `160963169146`) package + smoke (`ALL SMOKE CHECKS PASSED`: checksums, native and WASM archives, notices, cargo-install channel, loopback coding, PTY approval/cancel, terminal coding/recovery/resume, provider recovery, offline doctor, broken-companion diagnostics from both installed layouts) plus credentials 22/22, trust 5/5, provider 126/126, auth 13/13, oauth 4/4; macOS arm64 (`macos-15` arm64, job `160963169382`) `MACOS RUNNER PASS` with the same smoke and test suites (22/5/126/13/4); Windows x64 (`windows-2025`, job `160963169400`) `WINDOWS RUNNER PASS` (build, `--version`, cargo-install check) plus credentials 21/21 (Unix-mode assertions cfg-gated), trust 5/5, provider 126/126, auth 13/13, oauth 4/4. | None blocking. Tracked, unclaimed gaps: Windows x64 has no terminal/PTY smoke path (scripts assume POSIX) and no owner-only ACL enforcement (`check_permissions` is a no-op off Unix); paid/live provider flows remain opt-in in `.github/workflows/live-provider.yml` and unverified here; quiet-host measurement remains separate. macOS runner queue cancellations (~15 minutes) and one intermittent loopback-transport flake were observed and recorded in the native evidence doc. |

Native evidence on `0429d873` required four small fixes on the way to the pass: rust-src provisioning in the native workflow (`b126f43f`), symlinked-ancestor resolution for absolute paths in `fs` (`1db94bfb`), the same normalization in the edit-recovery probe (`c64c2de5`), and a portable TLS wrong-name fixture in the provider matrix test (`0429d873`). Run history and observed runner-queue / loopback flake notes are recorded in `docs/design/native-platform-evidence-v0.md`.

## Installed CLI audit · 2026-11-29

The stock Linux x86-64 development install can open a coding session,
edit files, run checks, and replay the results. Both local install layouts
passed the packaged loopback journey. The gaps below are where that
working loop falls short as a daily driver. Probes used disposable
projects and profiles, including a dirty Git tree, private terminal panes
at 44×16 and 80×24, and a loopback provider. The scope was the installed
worktree binary. Live provider behavior, native non-Linux installs, and
large-repository responsiveness still need separate evidence.

The Linux coding journey is working. The daily-driver and unattended
gates are still open. The terminal fixture proves that the operator can
complete the workflow at two pane sizes. It leaves mixed-success parallel
tool output, scroll anchoring, resize during a modal, and monochrome
state cues to separate acceptance cases. Those are the remaining visual
checks for the compact, keyboard-driven workflow used as the design
reference. Fresh sessions use Allow, and the exec help now describes that
default and the `/policy ask` override.

| Order | Gap | Evidence and completion bar |
| --- | --- | --- |
| 1 | **Finish review and recovery (RD-19–RD-21).** | `wisp review [path]` now prints the selected unstaged diff, `/changes` opens the fullscreen diff viewer without duplicating the patch in the transcript, `/edit` writes a bounded recovery receipt, and `/recover` previews or reverses it after reopening. `/undo` reports that it changes transcript view state while `/recover` changes files. The executable loopback fixture now runs a failing check, requests a fresh tool-free diff review, verifies the finding by path and line, rejects a finding outside the patch, reopens, and passes the check after selective recovery. It compares the Git index byte-for-byte and checks the unrelated file contents. Working-tree review now labels paths with verified session edit receipts (`[agent-edit] <call-id>`), and the process fixtures cover literal path selection for status, staged, unstaged, the `wisp changes`/`wisp review` argv forms, and choosing among multiple recorded recovery edits; shell side effects and unrecorded edits remain outside attribution and recovery by design. [Edit and recovery contract](../design/plain-cli-v0.md#selective-file-recovery) · [Existing worker handoff review](../design/subagent-fanout-v0.md) · [Codex review](https://learn.chatgpt.com/docs/developer-commands?surface=cli#codex-review) · [Claude Code rewind](https://code.claude.com/docs/en/checkpointing) |
| 2 | **Make resumed context and current capabilities legible (RD-14, RD-22, RD-23).** | A loopback provider records two turns in the same root. After removing a shell denial, the resumed request offers `bash/run` and `tool/shell` again in its schemas and opens with a current Wisp capability system message naming the effective policy, tool list, and active context sources; the fresh first request carries neither the denied tools nor a capability preamble. The picker supplies ID, name, a current marker, activity age, saved project folder and Git branch from `session.cache`, and the last recorded run phase read from the newest matching segment backwards, so long histories and older sessions beyond the former picker replay budget still report outcomes. Provider fixture checks cover resume, in-process session switch, fork, successful compaction, failed compaction with prior context intact, tool-call pairing, and the model byte bound; `/docs`, `/memory`, `/agents`, `/loadout`, and per-turn attachment lines report the remaining active sources. [Resume picker](../../crates/cli/src/session.rs#L16438) · [Loopback fixture](../../crates/cli/tests/coding_session.rs#L1420) · [OpenCode session navigation](https://opencode.ai/docs/cli/tui/) |
| 3 | **Give scripts a final result contract (RD-09, RD-25, RD-26).** | Fresh-profile `wisp exec --format json hello` exited 1 with two journal events. A shell command that exited 7 also returned 1, with call output and settlement events. A locked session returned 1 with empty stdout. Invalid argv returned 2 with empty stdout. Demo mode succeeded with a journal receipt. `--format final-json` now emits one `eve/final-result-v0` object with outcome, session ID, event range, a demo flag, and either the reply or an error. It emits a failure object for session-root creation and provider-discovery errors. It includes physical provider and model when resolved, plus a session-scoped run ID derived from the event range. The executable fixtures cover a provider output limit, SIGINT during a provider stream, and SIGINT during a shell that ignores ordinary termination signals. Both interruption cases verify that the next run can reopen the journal. Caller-supplied schema validation (`--output-schema`, bounded subset refused at load), incomplete usage reporting (`reported: false` records surfaced by usage, state, report, and the receipt), and equivalent cancellation across plugin, queue, and fleet paths ship with executable fixtures: a queue stop during an item settles it Unknown and a later run resumes pending items, an active fleet loop cancels, and a stopped plugin call notifies `eve/cancel` before its child is killed so the uncooperative tool group dies with the call. [Exec receipt implementation](../../crates/cli/src/main.rs#L2712) · [Codex CLI output options](https://learn.chatgpt.com/docs/developer-commands?surface=cli#codex-exec) |
| 4 | **Make file discovery work at repository scale (RD-12, RD-31, RD-34).** | In a private PTY, `@search-hit` offered both a tracked source file and a generated file verified by `git check-ignore`. The mention picker now consults Git ignore rules before offering project files. `/find --files` reports paths and lines from tracked and non-ignored untracked files. Seven Linux x86-64 debug CLI runs on a temporary 6,000-file Git fixture with about 8 MB of text took 141–160 ms including startup, with a median of 145 ms. In a 44×16 tmux pane on a separate 6,000-file fixture, five submit-to-visible-result measurements took 135–138 ms, with a median of 137 ms. The default coding session now offers `tool/search`. The loopback fixture verifies paths and lines in the model’s correlated result and excludes ignored, binary, and secret-shaped files. A 44×16 PTY fixture cancels an in-flight search with Escape and completes the next query. With cancellation enabled, seven debug CLI runs on a separate 6,000-file, roughly 8 MB Git fixture took 141–210 ms including startup, with a median of 161 ms while the workspace gate was running. The mention pickers now check Git ignore rules once per batch of up to 256 candidates (`git check-ignore --no-index -z --stdin`) instead of spawning one process per file, and the coding-loadout preflight checks the shipped `wisp-fs`/`wisp-bash`/`wisp-git` binaries instead of rebuilding companions on each source-tree start. On a quiet 4-CPU Linux x86-64 GitHub runner (load average 0.48 before, 0.44 after; 6,000-file, 8.0 MiB Git fixture), seven debug `/find --files` runs took 167.3–268.4 ms including startup, with a median of 170.0 ms and 19,744 KiB peak child RSS; five 44×16 submit-to-visible-result runs took 191.6–193.9 ms, with a median of 192.5 ms; the `@src/` picker over 5,980 files opened in 19.5–19.9 ms, median 19.7 ms; cold launch, keystroke-to-frame, and 25-turn resumed-session medians were 38.4 ms, 4.6 ms, and 54.6 ms. A deterministic 44×16 PTY fixture pins one `git check-ignore` call per picker refresh; the [file-discovery-perf workflow](../../.github/workflows/file-discovery-perf.yml) enforces the recorded medians from [responsiveness budgets](../design/responsiveness-budget-v0.md). [Default loadout](../../dist/loadout/default.json) · [OpenCode file context](https://opencode.ai/docs/cli/tui/#context) |
| 5 | **Close provider recovery and interaction coverage (RD-04, RD-15–RD-18, RD-30, RD-32).** | The packaged journey proves keyless loopback setup, a real edit, a failed check, recovery, and resume. The recovery fixture exercises expired OAuth renewal at startup, masked key replacement after HTTP 401, a removed model, and a dropped catalog connection. It verifies the effective model and draft on the next request, resizes the picker and masked prompt from 44×16 to 80×24, and checks terminal restoration. The recovery fixture also covers a rate-limited reply that recovers on a recalled draft. Offline loopback tests in `provider_failures.rs` cover transient 429 retry then success, persistent 429 failure with provider/model preserved in final-json and redacted journal detail, cross-run model switch, rejected HTTP 401 key without retry, offline OAuth refresh failure leaving credentials bytes unchanged, and bad or unreachable custom endpoints. The [provider support matrix](../design/provider-support-matrix-v0.md) records shapes, known providers, credential precedence, failure semantics, and opt-in live/paid checks (ignored loopback tests plus manual `live-provider.yml`, never in locked/offline gates). [Native platform evidence](../design/native-platform-evidence-v0.md) records run 52057678765 (commit 0429d873): Linux arm64 package/smoke/provider/credential PASS, macOS arm64 `MACOS RUNNER PASS` with the same tests PASS, and Windows x64 native build/install and credential/trust/provider/auth/oauth test PASS with terminal/PTY and owner-only ACL gaps tracked. [Installed terminal fixture](../../crates/cli/tests/pty_surface.rs) · [Provider failure fixture](../../crates/cli/tests/provider_failures.rs) · [OpenCode provider setup](https://opencode.ai/docs/cli/providers/) |

The dirty-tree journey now has executable loopback coverage. The
terminal and unattended acceptance gates also need provider recovery,
resume context checks, and cancellation coverage from installed binaries.

## Work in progress

- **RD-01 and RD-02.** The native archive and POSIX source installer now
  stage all four executables. The distribution smoke exercises the same
  loopback edit, shell check, Git status, and resume fixture from both
  installed layouts. It verifies diagnostics when a companion is missing
  or cannot handshake. The smoke also opens bare `wisp` in a terminal
  from each layout to approve one command and refuse a changed command.
  A clean source archive from an isolated Git index built and packaged
  both artifacts offline. Both installed layouts passed smoke on Linux
  x86-64. The package gate also passed the terminal coding journey
  at 44×16 and 80×24 in both layouts.
  [Local install and smoke](../../dist/README.md)
- **RD-03.** `wisp doctor` checks config, credentials, tool paths, writer
  locks, and terminal availability before session startup. It reports
  multiple failures at once and supports a versioned JSON report with
  blocking status. [Offline diagnostics](../design/plain-cli-v0.md#offline-startup-diagnostics)
- **RD-04, RD-05, and RD-09.** On provider discovery failure, bare
  `wisp` opens a picker. On an empty profile, bare `wisp` shows a
  connection hint. Both paths keep the draft until a model is selected. Exec requires a provider for model prompts, supports explicit
  demo receipts, and accepts unambiguous prompts and a named session root.
  The installed Linux binaries were tested from an empty profile at
  44×16 and 80×24. They retained the draft across cancellation, corrected
  an invalid URL in place, fetched the keyless model catalog, applied the
  first model edit after approval, and displayed the provider reply.
  Masked and OAuth first-use acceptance and the interactive fallback
  migration are covered: the masked deepseek key stays behind bullets and
  the oauth device-flow grant chats with `Bearer tok-oauth-first`, both at
  44×16 and 80×24, and the plain loop now refuses an ordinary prompt
  without a provider while slash and shell commands keep working. The
  wider argv matrix is pinned for verbless commands and exec flags
  (exit 2, command-named refusal, usage lines, nothing minted);
  provider-positional commands treat a dash as their provider instead.
  [Exec fixtures](../../crates/cli/tests/exec.rs)
- **RD-06 and RD-07.** Fresh sessions use Allow. Saved Ask policies
  request approval for each call and fail headless when a call needs
  an answer. `/policy ask` and `/policy deny` revoke remembered grants.
  Legacy Allow values migrate to Ask and observed per-tool grants still
  restore. Process-level trust decisions (always, never, forget, reopen)
  gate foreign docs across refreshes, policy rules persist per session
  root, a saved Ask policy fails a headless queue item that needs an
  answer, and approvals journal as replay facts. The fleet cultivation
  worker-policy denial at the CLI boundary is closed: a cultivating
  worker answers to the armed destructive gate with the tree executor's
  `fs/*` methods pinned to Allow, so an execution-shaped call denies
  headless and the CLI row reads `waiting-for-human`
  (`a_cultivating_worker_denies_an_execution_shaped_call_headless`,
  `fleet_cultivation_denies_an_execution_shaped_call_at_the_cli_boundary`).
  [Tool approval contract](../design/safety-yolo-v0.md)
- **RD-27.** One authority model across discovery and dispatch: the
  project-trust table covers instructions, contributed commands,
  agents, memory, and the external `WISP_CHAT_*_DIR` override
  directories over fresh, trusted, forgotten, and reopened projects at
  the CLI boundary, repo-local skills answer to trust at the argv
  boundary with an outside-root carve-out, plugins keep the
  user-allowlist authority independent of project trust, every entry
  point checks policy before calling a tool (session, queue, exec,
  fleet echo and cultivation, skills run, mcp probe `--call`), and
  persisted grants carry their canonical project scope with legacy
  provenance fallback. Scope fixtures document the sandbox path
  boundaries row by row.
  [Authority matrix](../../crates/cli/tests/authority_matrix.rs) ·
  [Sandbox scope table](../design/exec-sandbox-v0.md#scope-fixture-table-rd-27)
- **RD-09.** Help and completion teach bare `wisp`. The old terminal
  spelling still resolves for scripts that use it.
  [Registry checks](../../crates/cli/tests/command_registry.rs)
- **RD-08.** A strict ceiling only admits the bounded canonical
  Anthropic API-key route described by RD-28 and refuses other provider
  requests before dispatch. The estimated threshold remains available,
  with its between-request scope stated in exec help and diagnostics.
  Legacy outstanding reservations still block capped runs on replay.
  [Spend controls](../design/plain-cli-v0.md#headless-spend-controls)
- **RD-28.** Paid reservations are constrained per physical route:
  strict admission reserves only the canonical Anthropic API-key route
  with a positive fresh tariff snapshot, text/tools/thinking and the
  fixed 4096-token output bound, refusing images, other shapes, plans,
  credentials, endpoint overrides, and stale or unknown tariffs.
  Admission records the tariff snapshot and request ceiling in
  `eve/paid-reservation-v0`; settlement prices from that snapshot and
  marks over-ceiling usage fail-closed. Fixtures cover provider
  overhead, images and tools, cache rates, thinking, plan identity,
  route changes, snapshot stability under overlay repricing, and crash
  windows. Controlled reconciliation profiles are synthetic offline
  evidence; no live paid invoice or provider contract was verified, so
  the claimed ceiling remains conditional on the documented billing
  model and is not an invoice guarantee.
  [Paid reservations](../design/paid-reservations-v0.md) ·
  [Spend admission](../../crates/cli/src/spend.rs) ·
  [Exec fixtures](../../crates/cli/tests/exec.rs)
- **RD-33.** The effective loadout is explicit and locally composable.
  `wisp plugin loadout` names each selected member's source, trust,
  capabilities, and compatibility, explains excluded trust/selection
  reasons, and reports conflicts in deterministic sorted order with
  sorted owners; `/loadout` carries the same member explanations into
  the session. A local profile file selects bundled members and
  allowlisted local plugins, `preview` shows the composition and member
  diff without writing or spawning, and `activate` validates conflicts,
  trust, binaries, and static ABI-v0 facts before committing the bytes
  through an exclusive `0600` temp file, sync, and atomic rename. A
  refused update leaves the active profile and catalog unchanged, and
  the journal format is untouched so earlier journals still replay.
  [Loadout contract](../design/plugin-loadout-v0.md#effective-loadout-and-local-profiles-as-shipped) ·
  [Local plugin fixture](../../crates/cli/tests/local_plugins.rs)
- **RD-35.** Local-plugin failures name the member and lifecycle stage
  (`local plugin "<member>" stage=<stage>: <reason>`) across store verbs
  (`discovery`, `install`, `approval`, `enable`, `disable`, `update`,
  `rollback`, `removal`), crash recovery, composition preflight
  (`[stage=discovery]` on `problems`/`conflicts`), transactional
  activation, supervised calls, and restarts (`activation`, `handshake`,
  `call`, `restart`). `SuperviseError::stage()` and `variant()` pin the
  stopping phase and failure kind, and `Display` appends the newest 512
  bytes of the bounded stderr ring as a flattened `(stderr tail: …)`
  excerpt; failed supervised calls journal the same member/stage
  diagnostic as their settle reason within the existing 200-byte cap, and
  a contributed provider's transport failure names the member and call
  stage in its bounded head. Fixture plugins cover install, approval,
  contribution discovery, crash with journaled settle and follow-up,
  restart after update, update, rollback/recovery, removal, failed
  handshake (exit, protocol rejection, 5 s deadline); unit tests pin
  supervision stages, the restart budget, production bounds, and provider
  transport heads. Supervision bounds are unchanged (5 s handshake,
  30 s loadout call, 1 s shutdown grace, 64 KiB stderr ring,
  `max_restarts: 0` transactional startup), subprocess plugins still run
  with ambient user authority, and every source stays local.
  [Lifecycle diagnostics](../design/plugin-loadout-v0.md#lifecycle-diagnostics-as-shipped) ·
  [Local plugin fixtures](../../crates/cli/tests/local_plugins.rs) ·
  [Supervision contract](../design/subprocess-supervision-v0.md)
- **RD-36.** Defaults are usable without configuration and reported where
  they take effect. `wisp plugin loadout` and session `/loadout` name
  each local profile's selected members, excluded members, source, and
  each linked crate's role (journal/turn loop/context budget/approval
  primitives for `corelib`, adapter/catalog/wire shapes for `provider`,
  local `SKILL.md` catalog and script runner for `skills`), and the
  status strip, `/doctor`, `/session`, and capability state carry the
  active profile label instead of the bundle alias. `/init` writes an
  `AGENTS.md` stub and `.wisp-chat/agents/reviewer.md` with exclusive
  create, keeps existing files byte-identical, and reloads project
  resources so `/agents` sees the reviewer in the same session.
  `/remember`, `/memory`, and `/memory forget` name the resolved facts
  log; forgetting tombstones the fact so later turns stop receiving it
  while earlier add records remain. The default `.wisp-chat` session
  root coexists with `agents/`, `memory/`, and `skills/` project
  resources: both the quota and observe session-root walks skip those
  three top-level directories only when the root is named `.wisp-chat`,
  while any other root name and any other foreign file still refuse. A
  fresh project's `wisp skills list`
  with no explicit root prints the default-root hint and exits 0 without
  creating `.wisp-chat/skills`, while an explicit missing root still
  refuses. A two-worker isolated review fan-out drives the shipped
  binary: each worker moves into `<repo>-worktrees/<worker-id>` on
  branch `wisp/<worker-id>`, writes and commits its own file, inherits
  the active profile's tools and committed project docs, and does not
  see the parent transcript, selected agent, or untracked parent memory;
  the handoff records bounded results, `/fanout review` sends only
  recorded evidence to a tool-free fresh provider request, `wisp worktree
  merge` fast-forwards one worker branch into a clean main tree, and
  SIGINT during a review cancels it into `Failed(stage=review)` while
  keeping the completed worker result readable.
  [Usable defaults](../design/plain-cli-v0.md#usable-defaults) ·
  [Loadout contract](../design/plugin-loadout-v0.md#effective-loadout-and-local-profiles-as-shipped) ·
  [Worker inheritance](../design/subagent-fanout-v0.md#what-a-worker-inherits-as-shipped) ·
  [Usable-defaults fixture](../../crates/cli/tests/usable_defaults.rs) ·
  [Skills fixture](../../crates/cli/tests/skills.rs)
- **RD-37.** Five session seams now live in focused modules with
  executable unit tests while journal and CLI bytes stay unchanged:
  `provider_selection` (discovery, OAuth refresh, saved-default
  tie-break, ambiguity and partial-failure refusals), `authority`
  (project-trust resolution, configured exact denies, offered-schema
  filtering, one-shot approver, posture words, sandbox verdict),
  `context` (doc and memory prefixes with their caps, turn context
  composition, capability preamble and prepend order), `projection`
  (journal-to-view rebuild, replay stats and usage, echo-envelope
  stripping), and `headless` (`ExecOutcome` resolution, output-schema
  validation, `eve/final-result-v0` rendering, run usage summary).
  Existing binary-level fixtures keep pinning end-to-end journal and
  CLI compatibility; ambient-authority wording is unchanged.
  [Session seams](../design/plain-cli-v0.md#session-seams-rd-37) ·
  [Provider selection seam](../../crates/cli/src/provider_selection.rs) ·
  [Authority seam](../../crates/cli/src/authority.rs) ·
  [Context seam](../../crates/cli/src/context.rs) ·
  [Projection seam](../../crates/cli/src/projection.rs) ·
  [Headless seam](../../crates/cli/src/headless.rs)
- **RD-38.** Optional built-ins are validated through the same coding
  workflow with one bounded capability: `tools.builtins = diagnostics`
  (user layer only; a project value is ignored with a notice; an invalid
  user value disables with a notice) adds the in-process, read-only
  `tool/diagnostics` host tool with `status`, `outline`, `find`, and
  `check` actions. The per-call bounded index (2048 files, 16 MiB,
  256 KiB/file, 6 KiB result; skips VCS/chat/build dirs, symlinks, and
  secret-shaped names) rebuilds from disk on initialization and restart
  with no persistent cache, reports ambient user authority honestly (not
  a sandbox, compiler, LSP/DAP client), and adds one compact schema entry
  only when enabled. The shipped-binary fixture drives the mock coding
  workflow over a real Git project: navigation and structural findings,
  restart reflecting edits and fixed findings, unchanged default loadout,
  context-cost delta bounds, path-escape/secret/symlink refusals,
  project-layer refusal, `policy.deny_tools` schema withholding, headless
  `/policy ask` refusal, and unsupported-project/invalid-setting fallback.
  LSP/DAP tools and extra provider integrations stay deferred (EVE-86).
  [Optional built-ins](../design/plain-cli-v0.md#optional-built-ins-rd-38) ·
  [Config contract](../design/config-secrets-v0.md#settings) ·
  [Optional-builtin fixture](../../crates/cli/tests/optional_builtins.rs)
- **RD-10, RD-11, and RD-12.** Narrow panes retain the connection and send hints
  when completions open. Model shorthand ranks base IDs ahead of tied
  variants, and a single adjacent-letter swap can recover an otherwise
  empty result. Command queries rank partial aliases and recover common
  adjacent-letter swaps. File mentions and path completion rank leaf
  names within the typed directory and clamp the visible list after
  sorting. The command palette gives setup and daily actions priority.
  Narrow pickers show details for the highlighted item. Empty results
  identify the search source, and free-form arguments leave the
  completion area clear. The model and file fixtures drive selection
  through real terminal input. [Picker cases](../../crates/frontend/tests/palette.rs)
- **RD-19.** `/changes` shows working-tree status and
  paginates staged or unstaged patches. A literal path narrows the
  review. Process fixtures cover renames, conflicts, binary changes,
  and truncation, check that review preserves the index and files, and
  cover status, staged, unstaged, and argv path selection. In a session,
  working-tree review labels paths with verified recovery receipts
  (`[agent-edit] <call-id>`) and states whether the recorded lines still
  match the current file; unrecorded edits stay unlabelled. The terminal
  journey reaches the last patch row in a dirty repo.
  [Working-tree review](../design/plain-cli-v0.md#working-tree-review)
- **RD-20.** Verified first-party text edit receipts support preview
  and selective recovery. Process fixtures refuse an overlapping edit
  and an unanswered headless approval, choose among multiple recorded
  edits by call id (including multi-line edits and files), and preserve
  the index, untracked files, other edits, and later lines outside the
  recorded context.
  [Selective file recovery](../design/plain-cli-v0.md#selective-file-recovery)
- **RD-21.** Provider-requested `bash/run` retains a failed check
  in the journal and reports failure to the model and process.
  `!command` records a failed exit or timeout with its output and
  reports the failure in fullscreen, the line interface, and text or
  JSON exec. The terminal fixture also cancels a running shell command
  and approves a subsequent command in the same session. The executable coding fixture sends the selected patch to a tool-free
  reviewer and checks the journaled finding against the changed file.
  The packaged smoke passed this flow through the native archive and
  source-install layouts, including model review at 44×16 and 80×24.
  [Loopback coding fixture](../../crates/cli/tests/coding_session.rs)
  [Shell escape behavior](../design/plain-cli-v0.md#supported-interaction)
- **RD-14, RD-22, and RD-23.** The `/resume` picker carries saved
  project and branch provenance and reads outcomes from the newest
  matching segment backwards, so long and older sessions keep their last
  recorded phase and age. The next provider request after resume, session
  switch, fork, or successful compaction leads with the current policy,
  effective tools, and active sources; a failed compaction leaves the
  prior context usable. [Resume picker](../../crates/cli/src/session.rs#L16438)
  [Loopback fixture](../../crates/cli/tests/coding_session.rs#L1420)
  [Context contract](../design/model-context-v0.md#what-the-request-is)
- **RD-22 and RD-24.** The terminal fixture drives bare `wisp` from
  a blank profile through model selection, approval, edit, failed
  verification, patch and model review, reopen, recovery, and a passing check.
  It interrupts a streamed reply and verifies the next process sends
  committed history. The reopened session shows the recorded failed
  call count and the history shortcut. The fixture checks process
  status, journal order, terminal restoration, and preserved work.
  [Terminal acceptance fixture](../../crates/cli/tests/pty_surface.rs)
- **RD-26.** Shell cancellation and fatal plugin exit now synchronize
  with child startup. The shell fixture checks that cancellation before
  startup prevents side effects. [Shell regressions](../../crates/bash/tests/sh.rs)

## P0 · Local install, first result, and execution decisions

| ID | Task | Depends on | Acceptance |
| --- | --- | --- | --- |
| RD-01 | Package the complete default coding loadout in each documented install channel. | R1 | Archive and source install resolve `wisp-fs`, `wisp-bash`, and `wisp-git` with no checkout, tool build directory, or prior Wisp installation visible. Declare and test any host Git requirement. Launch opens the coding catalog. |
| RD-02 | Upgrade distribution smoke and validate export inputs. | RD-01 | Package from tracked source in a clean checkout. The extracted package runs a loopback prompt, file change, test command, and Git status. Removing or mismatching a companion produces a targeted preflight error and a nonzero exit. Keep notice and WASM checks. |
| RD-03 | Add an offline preflight entry independent of session construction. | RD-01 | An argv diagnostic reports paths and fixes for missing tools, Git, invalid config, credentials, a locked state root, or unusable terminal. Case or JSON output is scriptable and fixtures verify redaction and exit status. |
| RD-04 | Ship an obvious provider setup path in bare `wisp`. | R2 | Start with zero credentials in a 44×16 and an 80×24 pane. The first action leads to provider selection, masked/keyless or OAuth setup as supported, model selection, and a real loopback reply. Several configured providers with no default lead to selection in the app. Back/cancel retains the draft. No networking is required to open or inspect the app. |
| RD-05 | Make live, disconnected, and demo states explicit. | R2 | On a blank profile a scripted coding prompt without a provider returns a distinct failure. Explicit demo mode has a labeled result in text and structured formats. Document and test migration for scripts relying on echo mode. Revoke or expire a selected credential mid-session and verify the recovery state. |
| RD-06 | Decide and implement first-run approval defaults per surface. | R4 | Record the decision in the authority contract. A clean profile identifies its trust and approval posture. Allow runs tools unattended, and Ask and Deny are selectable. Existing deliberate per-session settings are covered by migration fixtures. |
| RD-07 | Bound what an approval grants and display the effective rule. | RD-06 | Fixtures exercise one call, a durable grant, denied calls, changed arguments, a reopened session, and revocation. Command preview, stored policy, and journal agree about tool identity, scope, and decision source. |
| RD-08 | Correct claims for paid strict admission and keep it fail-closed. | R3 | Unsupported billing categories, endpoint/credential changes, unknown or stale tariff, and uncertain request bounds cannot use a paid hard cap. The estimated stop flow identifies its semantics in help, events and terminal output. Fixtures refuse canonical paid and advertised zero-price routes under strict caps and cover legacy outstanding reservations. |
| RD-09 | Establish a versioned argv and outcome contract for common commands. | RD-05 | A table tests shortcuts, aliases, malformed flags, nonterminal routing, and one-word, multiword, stdin and hyphen-prefixed prompts. Resolve the optional `exec` root ambiguity with a named form and a compatibility decision. Command-specific errors show the pertinent usage. Bare `wisp` is the documented fullscreen entry and the help/catalog contract accounts for legacy names. |

## P1 · The daily-driver workflows

| ID | Task | Depends on | Acceptance |
| --- | --- | --- | --- |
| RD-10 | Make startup, composer, status and menu share a responsive layout. | RD-04 | Golden and PTY cases at 44×16, 80×24, and 120×36 keep the first action, active provider/model, and input visible. Startup and recurring session chrome use context-specific hints. Open menus reserve space for the draft and pertinent transcript. |
| RD-11 | Organize command discovery around user actions. | RD-09, RD-10 | An empty query surfaces setup, model, resume, review and help actions by state. Aliases reach the same action ID. Categories and row descriptions fit or expose selected-row details. Test empty results, multiple pages, resize, exact command arguments, and Escape back to the draft. |
| RD-12 | Tune picker relevance with a shared ranked corpus. | RD-11 | Curated command, model and path tables cover mixed separators/case, word order across fields, duplicates across providers, aliases, `minimax3`, common transpositions, exact lookup and zero results. Pin relevant top-three rankings and exact-hit precedence. Cases include later contiguous matches and guarded typo fallback. Real PTY selection dispatches the visible ID. |
| RD-13 | Unify picker interaction and stale-result handling. | RD-12 | Arrows, Page Up/Down, Enter, Tab and Escape have documented behavior in each picker. Catalog refresh, filtering and resize cannot move Enter to an unexpected item. Tests exercise stale selection, key repeats, cancellation and draft restoration for command, model, provider, theme and file pickers. |
| RD-14 | Make tool-heavy turns legible from start to finish. | RD-10 | One fixture emits streaming answer, multiple parallel calls, noisy output, a failed check and a successful follow-up. Assert compact settled rows, a readable failed result, contextual expand/collapse, scroll anchoring while new output arrives and a return-to-live affordance. Capture short and wide terminal views. |
| RD-15 | Finish the composer and modal boundary. | RD-10 | PTY fixtures cover Unicode graphemes and cell width, multiline paste/undo, editor cancellation, resize, and interrupted permission/login/picker prompts. Only the active input owner acts. Terminal echo, cursor, paste and alternate-screen modes restore on exit and recoverable errors. |
| RD-16 | Make essential states readable without color. | RD-10, RD-14 | Role, selection, approval, failure, active phase and truncation remain distinguishable in monochrome. Test limited-color terminals, unsupported image/clipboard protocols, Unicode and plain fallback, and discoverability of navigation shortcuts. |
| RD-17 | Build a guided provider recovery flow. | RD-04, RD-05 | Mock expired OAuth, invalid API key, offline refresh, rate limit, removed model, and custom endpoint errors. Show last usable catalog and freshness. A failed change retains the last valid selection or clearly marks the disconnected state. Log and render no key material. |
| RD-18 | Harden local credential source resolution. | RD-17 | Document precedence for user env, file, OAuth and opt-in bridge. Validate and size-bound the opened file. Tests cover non-regular entries, source changes, corrupt data, credential expiry, redacted errors, and canonical routing of borrowed keys. |
| RD-19 | Add a first-class working-tree review view and command. | RD-14 | Show base, staged, unstaged, untracked, binary and renamed paths where applicable. Paginate diffs, find paths, label agent-owned edits distinctly where recorded, and keep view/journal diagnostics reachable under their own action. Test conflicts, non-Git projects and large patches. |
| RD-20 | Separate journal restore from selective file recovery in the experience. | RD-07, RD-19 | Revert a recorded agent edit without dropping staged changes, untracked files or later user edits. On overlap, present a preview and refuse automatic recovery. Checkpoint and restore labels distinguish journal state from working-tree impact, including shell side effects. |
| RD-21 | Deliver an agent review-and-verification loop. | RD-19 | Run a known check, retain command/output/status, then review the selected change set in fresh context. A seeded defect produces a finding with location. A command failure remains visible after resume. Reuse worktree conflict and dirty-state fixtures for the isolated review path. |
| RD-22 | Make resume and branch selection ordinary navigation. | RD-14 | A pickable session list shows project, branch, age and previous terminal outcome. Reopening after crash shows interrupted streams, pending decisions, uncertain tool work and queued items with repair actions. Writer conflicts produce a useful error without replaying a mutation. |
| RD-23 | Surface context provenance and compact predictably. | RD-22 | Report active instruction, memory, attachment, agent and loadout sources. The provider fixture checks the next request after compaction, fork, or project change for required context, correct tool call pairing and applicable byte/token bounds. Canceled compaction leaves the prior context usable. |
| RD-24 | Run the installed PTY and loopback journey in the gate. | RD-02, RD-12, RD-14, RD-20, RD-22 | A new profile can launch, connect, search, edit, inspect a failed check, correct it, interrupt, resume and review/recover in a dirty repo. Exercise real frames, terminal outcomes and journal order. Keep a line/headless counterpart and an artifact capture on failure. |

## P1 · Reliable headless execution

| ID | Task | Depends on | Acceptance |
| --- | --- | --- | --- |
| RD-25 | Expose a typed final result alongside journal receipts. | RD-05, RD-09 | Versioned fields identify session, run, provider/model, terminal outcome and event range. Optional schema input validates the final result before successful exit. Fixtures pin stdout/stderr, invalid result, partial output and backwards compatibility of the existing receipt format. |
| RD-26 | Standardize cancel, timeout and shutdown. | RD-25 | Provider stream, child tool, plugin, queue, and fleet handle interruption using common outcome semantics. Test late events, an uncooperative fixture process and journal finalization on supported hosts. A second run can acquire the old session after cleanup. |
| RD-27 | Verify one authority model across discovery and dispatch. | RD-06, RD-07 | Table-driven fresh/trusted/forgotten/reopened project tests cover instructions, skills, templates, plugins, agents, memory, and external resources. Every supported entry point checks policy before calling a tool, and persisted grants carry their scope. Scope fixtures document the boundaries of supported sandbox paths. |
| RD-28 | Prove or constrain paid reservations per physical route. | RD-08, RD-25 | Admission and settlement share a recorded tariff snapshot and supported request shape. Fixtures cover provider overhead, images/tools, cache rates, thinking, plan identity, route changes and crash windows. Validate a claimed paid ceiling against the documented provider billing model and controlled reconciliation evidence. |
| RD-29 | Define queue and fleet recovery semantics for actual tools. | RD-26, RD-27 | Fault fixtures inject worker loss before and after a journaled side effect, verify which items retry, surface uncertain effects and bound concurrency. Promotion preserves the worker result and destination worktree changes. Repeat cancellation and recovery under the same supervisor contract as exec. |

## P2 · Ship confidence and intentional composition

| ID | Task | Depends on | Acceptance |
| --- | --- | --- | --- |
| RD-30 | Validate native platform and terminal support. | RD-24, RD-26 | Record package, install, coding, cancellation, owner-only storage behavior and terminal evidence on every advertised host. Track Windows terminal/smoke gaps explicitly. Add Linux ARM64 evidence before adding support claims. |
| RD-31 | Establish quiet-host responsiveness and durability budgets. | RD-24, RD-29 | Measure cold launch, keystroke-to-frame lag, large-project search, full transcript redraw/replay and bounded tool/fleet load. Record dataset, target, percentiles and resource metrics. Set thresholds from reproducible baselines and keep a smaller deterministic regression run in CI. |
| RD-32 | Turn provider conformance into a support matrix. | RD-17, RD-18, RD-25 | Mark tested wire shape, auth, model discovery, streaming, tools, image, cancellation and usage per supported provider. Failures preserve the selected state and report which capability is unavailable. Keep opt-in live checks out of locked/offline verification. |
| RD-33 | Expose the effective loadout and make local composition predictable. | RD-03, RD-27 | The CLI explains the source, trust, capabilities, and compatibility of each enabled member. Conflicts are deterministic. Local profiles can select composition, preview changes and activate atomically. An invalid update preserves the active catalog and a previous journal still replays. Keep ABI v0 conformance green. |
| RD-34 | Finish first-party project search and file navigation. | RD-12, RD-27, RD-33 | Bounded search works on an ordinary Git project, respects ignores and configured exclusions, returns paths/line numbers, and remains cancelable on large or binary-heavy trees. Test picker selection and agent use through the active loadout. |
| RD-35 | Make local plugins diagnosable through the lifecycle. | RD-26, RD-33 | Fixture plugins cover install, approval, contribution discovery, crash, restart, update, rollback, removal and failed handshake. Report the member and lifecycle stage. Preserve supervision bounds, ambient-authority wording and local distribution. |
| RD-36 | Give agents, skills, memory and orchestration usable defaults. | RD-23, RD-29, RD-33 | Show what each local profile contributes, how memory is sourced and removed, and what a worker inherits. Demonstrate a small isolated review fan-out with result handoff, work ownership, capability boundaries and cancellation. |
| RD-37 | Extract tested session seams incrementally. | RD-24, RD-25 | Move provider selection, authority, context building, terminal projection and headless outcomes behind focused interfaces as their acceptance cases land. Each step preserves journal and CLI compatibility. |
| RD-38 | Validate optional built-ins through the same coding workflow. | RD-30 through RD-36 | Start with a bounded diagnostics/code-navigation capability when it removes measured friction. Prove initialization, restart, context cost, local authority and graceful fallback with a real project. Sequence DAP and additional provider integrations after a separate workflow case. |

## Release sequencing

1. Close P0 and run the installed first-edit journey early. RD-01 through
   RD-05 determine whether a newcomer can get to real work. RD-06 through
   RD-09 determine what authority and outcome the app communicates.
2. Build the daily-driver and headless P1 work around that journey. Approve
   a beta-readiness claim only after both the terminal and unattended gates.
3. Expand platform and provider support, composition, and built-ins as
   their P2 evidence lands. Keep the frozen protocol v0, local distribution,
   and locked/offline build inputs throughout.
