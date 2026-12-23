# 2026-10-18 four-scout survey — briefs and reports

Preserved evidence for the 2026-10-18 audit pass: four `scout`
subagents spawned in **one message**, in parallel, with named
directories under `/home/dev/Dev/wisp`, a ~30-40 tool-use
budget each, and a ~150-line report cap.

## Spawn (single message, parallel)

The parent sent four `subagent` tool calls in one assistant turn,
one per scout, all `async: true`, all agent `scout`, all targeting
`/home/dev/Dev/wisp`. The orchestrator's fan-out counter logged
`Run fan-out: 1/64 used, 63 remaining` for each of the four
launches. The parent then collected all four with `bg_wait`
before synthesising the findings.

## Scout briefs

Each brief below is the parent-issued task verbatim. They name a
tight scope, list specific directories under the cwd, set a tool
budget, and cap the report.

### Scout 1 — plugin/provider/MCP/skills/bash/git

> Read-only audit pass over the Wisp Rust workspace at
> /home/dev/Dev/wisp.
>
> SCOPE (TIGHT — DO NOT WALK OUTSIDE):
> - crates/wisp-plugin-api/src (transport, protocol, approval)
> - crates/wisp-plugin-sdk/src
> - crates/wisp-plugin-wasm/src
> - crates/wisp-provider/src (openai.rs, shapes.rs, lib.rs, cost.rs)
> - crates/wisp-provider-host/src
> - crates/wisp-mcp/src (lib.rs, http.rs, stdio.rs)
> - crates/wisp-skills/src
> - crates/wisp-templates (a few key files)
> - crates/wisp-bash/src and crates/wisp-git/src (at the plugin
>   contract seams)
>
> HUNT FOR (real problems only, not style):
> - Framing/contract drift: protocol docs vs decoder/encode behavior
> - Tool description/schema validation drift between producers
> - WASM guest safety: fuel/cancel trap classification, memory
>   limiter stale state across calls, caller cross-call contamination
> - Provider parser edge cases: SSE multi-line data, unannounced
>   block deltas, malformed JSON, model-list truncation
> - MCP HTTP transport: budget races, dial overspend, post()/get()
>   symmetry
> - Skills spawn: drain pipe mislabeling, dead grandchild drain
>   cost, child kill propagation
> - Bash/Git subprocesses: canonicalize-and-hold for workdir, no
>   secret-file interpolation, setrlimit vs spawn
> - Drift between docs/design/* and the actual implementation
>
> BUDGET: ~30-40 tool calls. Report cap ~150 lines.

### Scout 2 — core/FS/session-seams/loop/goals/tasks/observe

> SCOPE (TIGHT — DO NOT WALK OUTSIDE):
> - crates/wisp-core/src (segments, journal, resync, snapshots,
>   quota, session_state, spine, writer, lock, ids, errors, export,
>   copy_seam, envelope, versioning)
> - crates/wisp-fs/src
> - crates/wisp-cli/src/session.rs (only at the
>   durability/checkpoint/journal/replay/usage/list seams — NOT the
>   whole 998K-line file)
> - crates/wisp-loop/src
> - crates/wisp-goals/src and crates/wisp-tasks/src
> - crates/wisp-observe/src
>
> HUNT FOR (real problems only, not style):
> - Bugs in journal durability: missing fsync, missing O_EXCL on
>   temp files, check-then-act races
> - Cursor/sequence drift: cursors advancing ahead of durable
>   commit, or stuck behind it
> - Replay correctness: sequence 0 handling, recovery notices, gap
>   projection
> - Quota/accounting drift: double-charges, negative balances,
>   forged custom payloads
> - Lock/spawn races: locks shared across forks, descriptor
>   inheritance
> - Dead code paths that maintain state nobody reads
> - Drift between doc and code (cite docs file:line vs code
>   file:line)
> - Hardcoded values that the platform reports (e.g. page size)
>
> BUDGET: ~30-40 tool calls. Report cap ~150 lines.

### Scout 3 — CLI surface/install/frontend/config/conformance/community

> SCOPE (TIGHT — DO NOT WALK OUTSIDE):
> - crates/wisp-cli/src/main.rs (CLI dispatch, plain CLI retirement,
>   command registry)
> - crates/wisp-cli/src/command_registry.rs and command_contrib.rs
> - crates/wisp-cli/src/loadout.rs, plugin.rs, mcp.rs, fanout.rs,
>   fleet.rs, queue.rs, oauth.rs, share.rs, themes.rs, plain.rs,
>   goals.rs
> - crates/wisp-frontend/src (headless projection, handshake)
> - crates/wisp-install/src (staging, manifest verification, atomic
>   publish)
> - crates/wisp-config/src and crates/wisp-commands
> - crates/wisp-conformance/src
> - crates/wisp-community (tests/guide.rs)
>
> HUNT FOR (real problems only, not style):
> - CLI surface drift: `wisp` argv vs slash-command coverage; new
>   actions not in help
> - Loadout/registry drift between docs/design/plugin-loadout-v0.md
>   and dist/loadout/default.json and the live registry code
> - Plugin load/install/remove/approve-build: staged rename races,
>   hash-then-extract, mode clamps
> - Trust gate: silent degradation on store read errors
> - Frontend handshake: granted capability set (intersection vs
>   clone), recovery notices
> - Conformance: substring-based validation, "unknown_method"
>   passthrough, malformed duplicate JSON
> - Community guide: gate pins exact quoted contract lines vs prose
>   drift
> - Plain CLI retirement: bare `wisp`/`wisp chat` vs `wisp tui` notice
>   vs SIGINT handling
>
> BUDGET: ~30-40 tool calls. Report cap ~150 lines.

### Scout 4 — dist/docs/scripts/subagents/fanout/queue/soak/share/fleet/hooks

> SCOPE (TIGHT — DO NOT WALK OUTSIDE):
> - dist/ (loadout files, scripts, runners)
> - docs/ (especially docs/design/, docs/release/,
>   docs/community/, README.md, AGENTS.md, roadmap.md,
>   development.md)
> - scripts/ (verify.sh, test-gates.sh, check-crate-lints.sh,
>   check-ledger-attribution.sh)
> - crates/wisp-subagents/src and crates/wisp-fanout/src and
>   crates/wisp-queue/src
> - crates/wisp-eval, crates/wisp-soak, crates/wisp-share,
>   crates/wisp-fleet, crates/wisp-hooks, crates/wisp-test-support
> - crates/wisp-commands, crates/wisp-eval, crates/wisp-tasks
>
> HUNT FOR (real problems only, not style):
> - Documentation drift: docs say one thing, code does another
>   (cite both)
> - Gate/script drift: claim vs reality (which gates run, count of
>   negative cases, deadlines)
> - Runner matrix drift: who actually invokes what
> - Soak/release evidence: stale or contradictory claims in
>   docs/release/
> - AGENTS.md: claims that the gates don't enforce
> - dist/site.sh and dist/package.sh: which files are walked /
>   which providers are bundled
> - Loadout bundle claim vs JSON: are all named members actually
>   present
> - Bounded handoff byte/count caps: chars vs bytes, count vs docs
>
> BUDGET: ~30-40 tool calls. Report cap ~150 lines.

## Scout reports

The four scouts returned these findings (file:line citations in
each report):

| Scout | Findings | Fix commits |
| --- | --- | --- |
| 1 — plugin/provider/MCP/skills/bash/git | 3 (HIGH, MEDIUM, LOW) | dba9ba3, 2d904e2, 4ba6157 |
| 2 — core/FS/session-seams/loop/goals/tasks/observe | 5 (MEDIUM + 4 LOW) | 94a1cf3, 9116f6c, 1bbc143, d3bce45 (cmd_restore LOW documented as a record-only "false positive" for the SessionLock SIGKILL window and was not recorded as a FIX) |
| 3 — CLI surface/install/frontend/config/conformance/community | 1 (MEDIUM) | d557b2f |
| 4 — dist/docs/scripts/subagents/fanout/queue/soak/share/fleet/hooks | 4 (HIGH, HIGH, MEDIUM, MEDIUM) | 6a655b9, 81a2b80, 9cea1ce, 94eea12 |

The raw scout reports are persisted in the subagent artifact
directory at
`/home/dev/.pi/agent/sessions/--home-dev-wisp--/subagent-artifacts/outputs/{6931ec1a,7842dd2d,3cd65429,740e5a60}/context.md`.

## DECIDE statement

Zero `- [?]` DECIDE findings were found in this pass. No
`ask_user_question` was owed. The 2026-10-18 section in
`.pi-glla/audit-loop/findings.md` records this explicitly in the
section header.