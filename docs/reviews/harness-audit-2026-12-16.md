# Wisp coding harness audit · 16 December 2026

**Recommendation** — Keep the current visual direction. Prioritize truthful tool controls and recoverable runs before another theme pass. The clearest next milestone is one browser journey that changes a file, detects a failing check, lets the operator intervene, and resumes with verifiable results.

Scope covers the local Linux working tree based on `ec6b4a9b`, including uncommitted changes. Evidence comes from Chromium with isolated projects, loopback providers, Rust fixtures, terminal goldens and source review. These checks measure harness behavior. Model quality on open-ended coding tasks remains unmeasured.

## Follow-up implementation

The findings below describe the pre-fix checkout. The [web contract](../design/web-companion-v0.md) now records active and next-turn policy, run outcomes, working-directory visibility and polling behavior. The [web integration suite](../../crates/cli/tests/web.rs) holds provider responses across both Ask and Deny transitions, verifies file effects and saved policy, then checks partial output and replay after an idle poll.

The expanded [Chromium smoke](../../scripts/web-smoke.cjs) passed with a loopback provider. It checks that a focused approval survives polling, a held tool request leaves no marker after Deny, and the policy survives reload. A second project starts with two incorrect files and unrelated staged and unstaged work. The first turn edits one file and fails verification. The next turn corrects the other file and passes the check. The test checks both file contents and the Git index after each turn and resumes after reload.

The Linux check used current working copies of Git-listed build inputs in an isolated directory, including staged additions and unstaged changes to tracked files. The staged additions alone are not a standalone release. No commit or distribution was performed.

On the same host and fixture, the new empty-poll medians for 1, 50 and 200 sessions were 0.40, 0.39 and 0.36 ms. Full workspace reads still scaled with session count at 0.53, 9.43 and 35.97 ms. Shared-host timings vary. Use the trend to guide further work.

## Original release blockers

### 1. Deny can look active while a tool still runs

**Reproduced in Chromium.** In a temporary project, seed an existing chat with `/policy allow`. Adapt [runApprovalSmoke](../../scripts/web-smoke.cjs#L290) to hold the first loopback completion request on a promise. Send a prompt, wait for the request, select Tools → Deny tools and wait for `#policy[data-policy="deny"]`. Release a first response requesting `tool/shell` with `printf chrome_ok > probe.txt`. The file appeared. The badge described tools as disabled both before release and after completion. The tool had not been requested when Deny was selected.

[The browser](../../dist/web/app.js) immediately shows the saved value. [The server](../../crates/cli/src/web.rs) saves session state and records a desired policy for child exit. [The child](../../crates/cli/src/session.rs) applies its in-memory policy when restoring the session. The explicit pending-approval path for switching to YOLO does not propagate a tightening decision to the active child.

**Acceptance** — Distinguish active and next-turn policy in the API and UI. Only show Deny as active after enforcement is acknowledged. Until then show the current policy, the scheduled change and Stop. Test Allow → Deny and Allow → Ask with the response held, a second call in one turn, reload and next-turn persistence. Assert actual file effects and approval counts. Preserve the explicit one-call approval path.

### 2. The default surface exists only in the working tree

At inspection, `git ls-files --others --exclude-standard` listed 42 paths including both web Rust modules, all three [embedded assets](../../crates/cli/src/web.rs), browser smoke and local install scripts. A checkout of HEAD omits this experience. The known loadout and vendored LLVM inputs were tracked. This observation does not establish a sync incident.

**Acceptance** — Review and include intended source, assets, tests and documentation together. Verify the resulting revision in a fresh worktree with locked offline builds and browser smoke. The working tree gates alone cannot establish that result.

## Next engineering work

### 3. Carry the CLI outcome through to the browser

[The launcher](../../crates/cli/src/web.rs) asks for final JSON, discards both output streams and [classifies exit status](../../crates/cli/src/web.rs). Journaled provider failures already have [specific cards](../../dist/web/app.js). Partial output and early startup failures can lose their specific outcome. [The CLI fixture](../../crates/cli/tests/coding_session.rs#L43) distinguishes partial output and interruption even though both exit 1.

**Acceptance** — Consume a bounded, continuously drained result, retain a safe error category and event range, and reconcile with durable events. Exercise truncated output, locked session, missing provider, stop during a tool and restart. Keep partial text visible. Retry should restore a draft and show prior effects before resubmission.

### 4. Make the working project obvious at decision time

Desktop 1366×768 and mobile 390×844 both gave the composer a clear focal point. Mobile chat kept code, draft and send control visible. On mobile the closed rail hid the project identity. Desktop clipped the trust label in the profile footer. The approval card showed command and scope but omitted the working directory. The [terminal snapshot](../../crates/tuilib/tests/golden/startup-narrow.snap) provides a useful comparison with project and policy near the prompt.

**Acceptance** — Show project and effective policy beside the composer and the target directory in approval details. Keep one-time approval primary and visually separate persistent permission changes. Check two projects with identical names, long paths, pending approval, keyboard focus and mobile width. Prioritize these states over new artwork.

### 5. Reduce work per idle poll

Measured against the local debug demo server. Each row used one project and copies of a one-turn journal. Values are warm median milliseconds over 10 sequential loopback requests after two warmups, including JSON decoding. Shared-host observations are directional.

| Sessions | Empty events after cursor 999 | Workspace |
| ---: | ---: | ---: |
| 1 | 1.10 | 1.56 |
| 50 | 3.22 | 17.38 |
| 200 | 11.38 | 57.29 |

[Session selection](../../crates/cli/src/web.rs) rediscovers sibling journals. [Replay](../../crates/frontend/src/lib.rs#L375) walks history before filtering by cursor. [The browser](../../dist/web/app.js) schedules follow-up reads at 250 ms during runs and 2.2 s at idle.

**Acceptance** — Measure sibling count and history length independently. Track p50/p95 and records scanned. An unchanged selected session should require no unrelated journal reads. Preserve validation on directory changes, rollover, torn-tail recovery and branch creation.

## What would earn a top-tier rating

Keep the [existing coding journey](../../crates/cli/tests/coding_session.rs#L170), including real edits, verification, replay, recovery that preserves subsequent user changes, and interruption. Extend [the readiness plan](readiness-tasklist.md) with a shared scenario across exec, TUI and web.

1. Seed a two-file bug, a failing deterministic test and unrelated staged and unstaged edits. Use a scripted provider that checks the tool results it receives.
2. Require a diagnosis, targeted edit, failed verification, correction and passing rerun. Check file bytes, index, exit status and recorded evidence independently of the final text.
3. Repeat with denied permission, cancellation after the edit, provider truncation and restart. Verify zero duplicate effects, preserved drafts and accurate outstanding work.
4. Report completion, false success, unrelated edits, duplicate effects, time to first visible progress and recovery success by surface. Treat any false success or unauthorized write as a release blocker. Track model-dependent success separately from deterministic plumbing tests.
