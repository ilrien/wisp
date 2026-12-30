# Wisp roadmap: from alpha to Codex/Pi parity and beyond

Current product direction is to keep the CLI and terminal surfaces first-class
while making a local browser companion the visual workspace for projects and
sessions. The active contract is
[`design/web-companion-v0.md`](design/web-companion-v0.md).

Standing rule: **take aggressively from the best, reimplement cleanly.**
Ideas, protocols, and UX patterns are fair game; verbatim code is not —
check licenses before porting, and keep every take behind Wisp's own
contracts and gates. When Codex, Pi, or anyone else ships something
better, the response is a roadmap row and a conformance test, not envy.

Status: alpha verified on `x86_64-unknown-linux-gnu` (see
`docs/release/alpha-readiness.md`). EVE-01–EVE-52 done: durable
journal core, subprocess plugin protocol + conformance, fixture
frontend parity, starter templates, community guide, observability,
bounded soak harness, local packaging + smoke, provider auth +
model catalog.

The [2026-11-28 readiness audit](audit-2026-11-28.md) and
[prioritized tasklist](reviews/readiness-tasklist.md) set the delivery
order for install, first run, and daily coding workflows.
The browser parity audit and implementation order live in
[`reviews/web-competitive-audit-2026-12-14.md`](reviews/web-competitive-audit-2026-12-14.md).

## Coding-harness vertical slice (shipped seam)

The first Pi-like coding slice is documented in
`docs/design/pi-coding-harness-v0.md`. The named `coding` loadout is a
compatibility profile over the existing ABI-v0 `dist/loadout/default.json`
bundle; it is strictly preflighted and transactionally activated, then
its active catalog feeds the provider schema adapter and the existing
`AgentLoop` approval/executor/journal/replay/usage path. One typed command
registry serves `wisp` argv and interactive slash commands. The human
interface has two primary surfaces: a bare `wisp` on a terminal starts the
**local browser companion** on a unique loopback URL, while `wisp tui` opens
the fullscreen terminal surface explicitly. Every other path — `wisp chat`, a
pipe, a redirect, a script — runs the line-oriented prompt loop, while
`wisp exec` is the pipe-safe one-shot path.

The fullscreen renderer and its CLI driver were retired on 2026-10-29 and
restored on 2026-11-12; source, tests, captures, and TUI-specific design
artifacts remain recorded under `archive/tui/retirement-20261029/` with
pre-cut provenance, and the restored surface is specified in
`docs/design/tui-return-v0.md`. The frozen `FrontendKind::Tui` v2 tag still
serves compatibility fixtures. The local browser companion now ships its
first shell, project/session discovery, journal replay and prompt submission
under `docs/design/web-companion-v0.md`. See
`docs/design/plain-cli-v0.md` for CLI behavior and
`docs/design/safety-yolo-v0.md` for the current approval posture.

The human surface is no longer the gap. The line CLI carries the field's
standard conveniences only as bytes — the fullscreen surface is where
transcript search, the visible mid-turn queue, the `@`-path picker, images
and a rebindable key set live. What is still behind the field is the
single-session ergonomics list in `docs/reviews/pi-gap-tasklist.md`, and
that is sequenced after the surface, one increment at a time.

The current slice journals provider responses, approved tool plans and
their results. It returns structured tool results in bounded follow-up
rounds. Subprocess tools run with ambient user authority. LSP/DAP
remains in the backlog, and hosted distribution remains outside the local
program; remote execution ships only as explicit operator-declared remote
agent calls over the session HTTP API (`design/remote-agents-v0.md`), not as
a hosted service. [Model follow-up contract](design/model-followup-v0.md)

1. **Model follow-up contract (implemented):** structured tool results
   return to the provider through the durable loop under ABI v0.
2. **Provider strategy:** retain one OpenAI-compatible contract while
   adding cached model switching, explicit timeout/budget policy, and
   recorded per-model evals.
3. **Resource trust and discovery:** extend the explicit project-trust
   seam to repo-local skills/templates/plugins, then add scoped recursive
   `AGENTS.md` discovery.
4. **UX depth:** the fullscreen renderer shipped live status, tool
   rows, approvals, completion, themes, and transcript presentation, was
   retired in 2026-10, and returned on 2026-11-12 under
   `docs/design/tui-return-v0.md`; its source and captures remain in
   `archive/tui/retirement-20261029/`. The line CLI stays a supported
   surface with its prompt/result and pipe-safe contracts unchanged
   (`docs/design/plain-cli-v0.md`). The local browser companion ships under
   `docs/design/web-companion-v0.md`; hosted web remains out of scope.
5. **Orchestration:** bounded background tasks, fresh-context review,
   and session-owned goal/checkpoint workflows over the existing journal.

## Where Wisp stands vs the field (honest, Sept 2026)

- **Codex (Rust) — the pace car.** Ahead on everything a daily
driver touches: multi-provider auth, model switching, streaming
render, slash commands, approvals UX, `exec` mode for CI, and
project docs. Wisp's answers: EVE-53–EVE-62 close the chat gap one
contract at a time — EVE-53's streaming target is the
headless/terminal projections (the "web" half of the original
"web/headless" phrasing is retired with the workbench in
`docs/design/web-retirement.md`); Wisp's edge to build is the durable
journal underneath (every turn replayable, every byte budgeted) —
Codex can't reconstruct what it didn't record.
- **Pi (this harness) — the orchestration bar.** Subagents,
skills, hooks, checkpoints, long-run supervision. Wisp's
plugin protocol + conformance rig is arguably *stricter* than
Pi's extension story; what's missing is the agent layer on top
(EVE-63–EVE-70). Take the patterns (bounded handoffs,
frontmatter skill manifests, fresh-context review),
reimplement the loaders.
- **DeepSeek / Grok harnesses — model shops.** They compete on
weights and price behind thin clients. Lesson, not threat:
providers are interchangeable commodities, so Wisp must make
swapping one a config change, not a migration (EVE-54 matrix
+ EVE-76 evals pin behavior per model).
- **Wisp's unfair advantages to press:** the journal (replay,
audit, resume for free), the conformance culture (fixture
frontends, negative gates), offline-first std-only builds.
Nobody else can `replay` a Tuesday. Double down there while
closing the chat gap.

## The capability comparison — where the gap is

[`docs/research/cli-capability-comparison.md`](../research/cli-capability-comparison.md)
compares Wisp against pi, Claude Code, Codex CLI, Aider, OpenCode and
Goose, from each project's own documentation. With the fullscreen surface
restored (`docs/design/tui-return-v0.md`), the gap moves from "there is no
fullscreen transcript UI" to "the restored surface does not yet draw every
shipped capability". Several are now built and in the graph:

- Ahead: the journal under everything (replay, resume, export, audit
  and the cost ledger read one record), one command registry for both
  command surfaces, a frozen plugin ABI with a conformance runner, an
  offline-first build with no distribution, and honesty about what the
  harness is not.
- Composer and transcript: both surfaces have word motion, undo, an
  external editor, and an `@` path picker. The fullscreen surface draws
  the queue and inline images on supporting terminals, and provides a
  transcript-search chord and a command palette. Fullscreen Ctrl+V
  stages clipboard PNGs on Linux through Wayland or X11.
- Deliberately not: hosted surfaces (web, desktop, IDE, cloud) and a
  long provider list. The offline-first thesis is the point.

Both surfaces support rebindable keys and mask login input. Session
branching records a journal boundary.

### The gap to Pi, measured against the version that runs

The ranking above is the September reading, and it is a comparison
against a **field**. Since then the gap to Pi itself has been measured
against the Pi the operator actually runs — **1.4.0**
(`pi --version`) — in
[`docs/reviews/pi-gap-tasklist.md`](../reviews/pi-gap-tasklist.md).
It carries seventeen ranked historical gaps. The header's retirement
note was superseded on 2026-11-12: the fullscreen surface returned under
`docs/design/tui-return-v0.md`, so the TUI rows below describe a surface
that ships again, not a retired one. Three findings change the
picture:

- **The gap to Pi is wider than the September record says.** Pi 1.4.0
  registers **90** rebindable key actions (47 `tui.*`, 43 `app.*`),
  not the 72 an earlier reading counted; and it ships transcript
  search (`ctrl+shift+f`), which the record never saw.
- **MCP is parity, not an advantage.** Pi 1.4.0 bundles MCP as a
  built-in extension, so Wisp's `mcps` matches it rather than
  beating it. The old "Pi has no MCP" reading is retracted.
- **A gap the field comparison missed: compaction.** Both compact, so
  the row looked like parity — but Wisp's compaction policy makes no
  model call and elides the covered history's payload, so the model is
  left knowing only how many bytes it can no longer read, while Pi's
  summary names the goal, the decisions and the next steps. It is the
  one gap here that can lose a session's meaning rather than its
  convenience.

### The adjustment: scale first

The ranking above answers "where is Wisp behind Pi in a coding session".
That is not the operator's workload. The real one is **a hundred
autonomous agents on one machine**, and the machine struggles at
thirty to fifty — the goal engine is already solved (that is Wisp), and
the bottleneck is the **gigabytes per active agent**, not the
interface.

Both conversations the operator pointed at agree on the shape of the
fix, and the tasklist has been re-ranked to match:

1. **The event stream** — the substrate. A hundred headless workers
   with no way to say what they are doing is a hundred processes to
   poll. Shipped for the queue: `wisp queue run --events <path>` writes
   one JSON object per record, one line each, as the run journals it.
   Shipped for a session: `wisp events --dir <session-root> --session
   <id> [--after <sequence>]` writes the session's own durable record
   in the same grammar, with `--after` as the resync point. Both are
   views of a journal, never a second truth
   (`docs/design/headless-queue-run-v0.md`,
   `docs/design/session-event-stream-v0.md`).
   The **live half** ships too: `wisp events --follow` keeps the stream
   open and prints what the session journals as it runs. It tails the
   journal — the only channel across the process boundary, and the
   truthful one — waits rather than failing on a torn head, and asks
   the journal's *shape* before every read, so an idle session costs a
   listing and a stat per segment rather than a replay of its whole
   history. That is what makes watching a hundred sessions affordable.
2. **Per-worker memory** — the diagnostic that says which runtime is
   actually costing the gigabytes. Shipped: a settled queue item
   carries the resident bytes of the tree that ran it, measured through
   `observe`, and the number is absent — never zero — when that
   tree could not be measured.
3. **One fleet viewport** — a row per worker with its state, and a key
   that promotes a worker that needs a human into an interactive
   session without leaving the table. Shipped: `wisp fleet status
   --table` renders one aligned row per worker with its state
   (`queued`, `cancelled`, `running`, `verifying`, `waiting-for-human`, `done`,
   `failed`), and `wisp fleet promote` opens the session that worker
   actually ran — its own root, its own journal. The table is **live**:
   every session is a row from the first moment, and `wisp fleet run`
   writes the rows file as the fleet moves, so a supervisor in another
   shell watches the fleet it has now and not only the workers that
   have finished. The viewport can be watched too:
   `wisp fleet status --table --follow` repaints the table in place as
   the fleet moves — and appends each changed table on a pipe, where an
   escape would break a contract — and it ends on the fleet's own
   `done` marker rather than waiting to be interrupted.
4. **A bounded fleet** — the pool width is the lever that turns "how
   many agents can I run" from a question about the machine's memory
   into a question about the operator's patience. Shipped:
   `--concurrency` is how many workers may run at once; the briefs
   queue and a worker takes the next one when it finishes, so the
   fleet's resident cost is the pool's and not the session count's.
   The fleet *uses* it now: `wisp fleet run --project <repo>` puts each
   session on its own worktree (branch `wisp/<session>`, beside the
   repository) with an executor rooted at that tree — `fs/*` calls
   dispatch to the file tools, everything else is unavailable — and
   each finished branch merges back under one fleet-wide merge lock.
   Ctrl+C cancels queued briefs and stops active loops at their
   cancellation checkpoints. The fleet joins all workers before
   writing the final snapshot and exiting with status 1.
   Without `--project` the pool's workers stay the scripted fixtures
   that never touch a repository.
5. **The visible mid-turn queue:** the archived TUI showed and edited a
   bounded queue while a turn ran (T14, recorded under
   `../archive/tui/retirement-20261029/docs/design/pi-terminal-parity.md`).
   The fullscreen surface draws that row again in a later increment of
   `docs/design/tui-return-v0.md` — the view model already carries
   `InputKey::RecallQueue` and the session already owns the bounded queue,
   so the row is a projection, not new queue machinery. Until then, input
   typed during a turn on the line surface becomes the next prompt after
   the current turn settles. External `wisp steer` remains a separate
   prompt inbox, not a substitute for a visible local queue.
6. **A supervisor that can speak** — the write side of the tower. The
   session's own queue lives in the session's memory, so a supervisor in
   another shell could watch a run but never say anything to it. Shipped:
   `wisp steer --dir <session-root> --session <id> <message>` writes into an
   addressed, append-only **inbox** in the session root
   (`<root>/steer.inbox`), and the running session reads it while the turn
   runs: a message that arrives mid-turn rides the follow-up chain's next
   model request, so the model sees it while the turn is still working. The
   journal is the **receipt** — the delivery is recorded with the message's
   token, so a session that restarts does not deliver the same message
   twice, and a message it never delivered is still owed. A steered message
   is a prompt, never a command. (`docs/design/steer-inbox-v0.md`.)
7. **One working tree per agent** — a hundred agents on one repository do not
   merely overwrite each other's files; they contend for the same index, the
   same `.git/index.lock` and the same branch, and the contention shows up as
   an agent's commit failing for a reason that has nothing to do with the
   agent's work. Shipped: `wisp worktree add|list|merge|remove` gives each
   agent its own working tree **beside** the repository (a directory inside it
   is untracked noise in its own status), on its own `wisp/<name>` branch, and
   merges the work back — refused before it starts over uncommitted changes,
   aborted and named when it conflicts, so the repository is left as it was
   found. `wisp fanout --worktrees` gives each of a fan-out's workers its own
   tree, named after the worker's own identity. (`docs/design/worktree-v0.md.`)
8. **A branch in the session itself** — a hundred agents do not only
   contend for one repository; they also need to *try a different approach*
   to the same task without destroying the first one. A snapshot is not that:
   a snapshot restores, a branch continues from. Shipped: a turn marker now
   carries a **parent pointer** — the journal sequence of the turn it
   descends from — so the turns of a session are a tree read out of the
   journal, with no second file to keep in step. `/tree` shows the turns,
   which one the session continues on and which are on a branch it left;
   `/fork <turn>` moves the session's tip and **rewrites nothing**, so the
   abandoned path keeps its own turns and the original path stays
   reachable. The branch that is left is summarised — what was asked on it
   and what came back — and the summary rides the next turn, so the model
   knows what the session walked away from. The summary is a ledger of the
   journal's own facts; Pi writes it with the model, and that is the next
   piece. (`docs/design/session-branch-v0.md`.)
9. **A supervisor that can drive** — watching an agent and speaking to it
   are not the same as driving it. Shipped: `wisp cmd --dir <session-root>
   --session <id> <command>` sends the session's **own command language**
   into a session that is already running — `/tree`, `/fork 2`,
   `/checkpoint manual` — dispatched through the same handler a typed line
   goes through. The steer channel carries *prompts* and this one carries
   *commands*, and they are separate files under separate schemas on
   purpose: a prompt is data the model reads, a command is control the
   session executes, and one must not be able to smuggle the other. A
   command that needs a human — the registry's approval seam — or that
   cannot be taken back — the registry's destructive marker — is refused by
   name, because there is nobody at the other end of the inbox to answer
   the question or undo it. The journal is the receipt, so a command runs
   at most once across restarts. (`docs/design/command-inbox-v0.md`.)
10. **A model that remembers** — a worker that forgets its own decision is a
    worker that repeats it, and a request that carried one message could not
    remember anything. Shipped: a turn's request now carries the exchanges
    that came before it, as real provider messages — the operator's lines and
    the model's own answers, oldest first — bounded so the request still fits
    the model's window: this turn's question and the tool schemas take their
    share first, and what is left is what the earlier turns may have,
    admitted newest-exchange-first and whole, because half an exchange is a
    conversation that starts in the middle. The conversation is the
    **journal's**, so a resumed session gives the model its history too. And
    the **summary is the model's own account**: written against a fixed
    template, carried forward from the one before, and given to the model
    *instead of* the turns it covers — so what the model loses when the
    conversation no longer fits is what it can still read. The **budget**
    landed with it: the separate compaction budget is gone, and the session
    summarises when the conversation it measured does not fit the model's
    window. The bound names the range it could not hold, that range is what
    the summary covers, and the account is written *before* the turn — so
    there is no turn in which the model is given a gap and nothing in its
    place. A tool's output is not part of the conversation the model reads,
    so a tool-heavy worker no longer pays a summary call per turn.
    (`docs/design/model-context-v0.md`.)

The full re-ranking, with the conversations' own numbers, is in
[`docs/reviews/pi-gap-tasklist.md`](../reviews/pi-gap-tasklist.md)
under "The adjustment: scale first, not ergonomics".

## Eve.dev parity status (audit 2026-12-30, HEAD `1e68c938`)

Re-check of the 2026-12-27 eve.dev roadmap (`WISP-27`) area rows against the
tree. Status is `have` (contract shipped and wired), `partial` (a v0 slice
ships, named gaps remain), or `missing`. Every claim below cites a path in
this checkout; the evidence is the shipped contract and code, not a promise.

| Area | Status | Evidence in tree | What remains |
|---|---|---|---|
| Durable execution / sessions / steps / parked work | have (strong) | `crates/corelib/src/journal.rs`, `docs/design/session-journal-v0.md`, `docs/design/session-http-api-v0.md`, `docs/design/sleep-tool-v0.md` | step-granular checkpoint replay inside a turn, `modelCallsPerStep` batching, session idle expiry (`sessionTimeoutMs`), general workflow-tool waits (webhook, multi-wait) |
| Base channel (session HTTP API + NDJSON stream) | have (v0) | `wisp serve`, `docs/design/session-http-api-v0.md`, `crates/cli/src/serve.rs` | control surface beyond create/send/cancel/compact/clear/end/reset/answer/stubs/stream, eve's `x-eve-stream-version: 27` wire, remote-subagent proxy/connection-callback routes |
| Messaging adapters | partial | Discord, Slack, Telegram, GitHub, Linear, Twilio, Teams, the generic Chat SDK webhook adapter, the iMessage (Linq) webhook adapter, the Board (Vercel Board-shaped) webhook adapter, and the Recall.ai meeting webhook adapter; `docs/design/channels-v0..v7.md`, `channels-host-v0.md`, `crates/channels`, `crates/cli/src/channel_host.rs`; delivery receipts `eve/channel-delivery-v0` (`crates/cli/src/channel_delivery.rs`) | channel semantics (audience, spaces, `principal match\|retain`, sign-in credential posting), outbound delivery queue/backoff, outbound streaming, approval cards, slash commands, attachments, tapbacks and iMessage group management, Bot Framework JWT validation, Recall bot creation and multi-principal meetings |
| Publish-side channels (A2A, MCP server, ACP) | have (v0) | `docs/design/a2a-server-v0.md`, `mcp-server-v0.md`, `acp-server-v0.md`; `crates/cli/src/{a2a,mcp_server,acp}.rs` | A2A streaming/push/history/extended card; MCP `oauthResource()`/RFC 9728, forwarded principals, `traceparent`, resources/prompts, sessions/SSE; ACP `--url`/OIDC, session load/resume, `session/request_permission`, non-text content |
| Dynamic capabilities | partial (v0) | declarative rules under `.wisp-chat/dynamics/*.md` (`crates/cli/src/dynamics.rs`, `docs/design/dynamic-capabilities-v0.md`) resolved per turn at the model-call seam (`crates/cli/src/session.rs`): model override, advertised tool allow/deny, skill allowlist, instruction fragment; decisions journaled as `eve/dynamic-resolution-v0` (`crates/looplib/src/lib.rs`), fail-closed on target errors | authored `defineDynamic(fn)` functions, `ctx.memo`, network fetch inside a rule, per-tenant principals until route auth forwards one, subagent selection target |
| Skills | partial | `crates/skills`, `docs/design/skills-v0.md`, `docs/design/skills-interop-v0.md`; Agent Skills fixture and tolerance tests (`crates/skills/tests/agent_skills.rs`); catalog discovery `eve__search`/`eve__skill` (`crates/cli/src/catalog_tools.rs`, `docs/design/catalog-tools-v0.md`); MCP SEP-2640 client discovery and digest-verified file retrieval (`crates/mcps`, `wisp mcp probe`, `crates/mcps/tests/mcp.rs`); extension skills `<ext>-<skill>` (`docs/design/extensions-v0.md`) | custom-skills extension (versioned per-person/per-channel dynamic skills); mounting MCP-served skills into the session skill catalog and `eve__skill`; SEP-2640 against newer MCP protocol-version negotiation |
| Tools + approval gating | have (v0) | approval shapes/`ask_question` (`docs/design/tool-approval-shapes-v0.md`, `crates/cli/src/ask_question.rs`), result shaping (`tool-result-shaping-v0.md`, `crates/cli/src/tool_result.rs`), `web_fetch`/`web_search` (`web-tools-v0.md`, `crates/cli/src/ssrf.rs`), `catalog-tools-v0.md`, `sleep-tool-v0.md`, `crates/pluginapi/src/approval.rs` | root-copy `agent` tool (specialist delegation ships instead), `eve__subscribe`/`eve__subscription_stop`, `glob`/`grep` built-ins, read_file image/PDF cap parity unverified |
| Code mode | partial (v0) | Rust-native opt-in `tool/code` small-grammar script (`docs/design/code-mode-v0.md`, `crates/cli/src/code_mode.rs`, `crates/cli/src/session.rs`, `crates/looplib/src/lib.rs`): sequential steps through the one approval/admission/journal path, `$name` references, approval park+resume, `eve/code-start-v0` / `eve/code-terminal-v0` facts | bounded repeat/if control flow, parallel steps, durable resume of a mid-script approval wait, nested `ask_question`/`sleep` steps; owner decision taken 2026-12-30: Rust-native small grammar (no JS/WASM runtime) |
| Connections MCP/OpenAPI | partial | MCP client `crates/mcps` (`wisp mcp probe`); OpenAPI connections `docs/design/openapi-connections-v0.md`, `connection-auth-v0.md`, `crates/mcps`, `crates/cli/src/connections.rs`: env-header, basic-from-env, and OAuth2 client-credentials auth (cached token refreshed before expiry, never logged), `response.pick` body projection, `nextCursor` pass-through | interactive OAuth/sign-in and async-of-ctx tenant credentials, connection events, session mounting of SEP-2640 skills (client discovery/verified retrieval ships in `mcps`), YAML/Swagger 2.0, automatic `nextCursor` following |
| Sandbox | partial (opt-in) | ladder + Docker provider `docs/design/exec-sandbox-v0.md`, `docker-sandbox-v0.md`, `crates/cli/src/docker_sandbox.rs`: session-open `prepare` (local image check, journaled `prepared`), idle stop/resume (`WISP_SANDBOX_IDLE_SECS`, journaled `idle_stopped`/`resumed`), session-end delete incl. abnormal exits, `WISP_SANDBOX_NETWORK` deny-all-only parsing; journaled lifecycles `eve/sandbox-lifecycle-v0` | credential brokering (env injection/proxy), configurable network allow-lists, image build/pull and `eve build` prep, Vercel/just-bash/host providers (hosted is a standing non-goal); owner decision 2026-12-30: default stays uncontained, deny-all only when the opt-in flag is on |
| Memory | have (v0) | `docs/design/memory-v0.md`, `crates/memory`, `crates/cli/src/memory_slots.rs`; provenance receipts and OTel spans | function-valued tenant `scope(ctx)`, hosted providers, out-of-process custom providers |
| Subagents + remote agents | have (v0) | `docs/design/subagents-v0.md`, `subagent-specialists-v0.md`, `remote-agents-v0.md`; `crates/subagents`, `crates/cli/src/{agent_tool,remote_agents}.rs` | per-specialist sandbox/connections/hooks/extensions/channels, `taskId` resume, root-copy `agent` tool, remote OIDC/principal forwarding/tool passthrough |
| Schedules + dynamic schedules | have (v0) | `docs/design/schedules-v0.md`, `dynamic-schedules-v0.md`; `crates/schedules`, `crates/cli/src/{schedules_cli,schedule_tool}.rs` | hosted or distributed scheduling, per-caller principals |
| Hooks | have | `docs/design/hooks-v1.md`, `hooks-wiring-v0.md`, `hook-receipts-v0.md`; `crates/hooks`, `crates/cli/src/hooks_cli.rs` | authored-code hook context / server-side active-turn inspection |
| Durable state (`defineState`) | partial (v0) | declared per-session JSON slots under `.wisp-chat/state/*.md` (`docs/design/session-state-v0.md`, `crates/cli/src/state_slots.rs`): opt-in `tools.builtins = state` `tool/state` (`get`/`set`/shallow `update`/`view`), per-slot byte bounds, journaled `eve/state-set-v0` facts (`crates/looplib/src/lib.rs`) reconstructed last-fact-wins on reopen/restore | authored `defineState` functions/typed schema beyond JSON, cross-session or tenant slots, hook/channel `ctx` forwarding, runtime slot creation/deletion |
| Session context / session views | partial (v0) | `ExecutorCtx::session()` carries `SessionContext` (session id, branch id, turn) to loop-dispatched tool executors (`crates/looplib/src/lib.rs`); `tool/state` `view` is the documented read projection over the context and declared slots | hook-fact/channel-handler context forwarding, selector language, HTTP/CLI state views |
| Evals | have (three layers) | `docs/design/evals-v0.md`, `behavioral-evals-v0.md`, `replay-diff-evals-v0.md`; `wisp eval run\|behavior\|diff` | LLM judge, datasets, external reporters, `mockModel`, live per-model comparison (stays behind an opt-in live workflow) |
| Identity / OIDC / route auth | partial | provider auth and loopback per-process bearer token (`session-http-api-v0.md`); route auth verifier seam with `httpBasic`, EdDSA issuer JWT (pinned JWKS file or URL fetch), and fail-closed `placeholder` (`docs/design/route-auth-v0.md`, `crates/cli/src/route_auth.rs`) | `vercelOidc`, `localDev`, sign-in-with-Vercel, forwarded principals, hosted boundary (standing non-goal) |
| Deployment | partial | native self-host install/release lane, OTel trace export `docs/design/otel-instrumentation-v0.md` (`crates/observe`, `crates/cli/src/otel.rs`) | workflow worlds (SQLite/Postgres replicas, multi-deployment routing), upgrade-stranding recovery; hosted managed stays a standing non-goal |
| Frontend SDK / useEveAgent / framework integrations | partial | browser companion `docs/design/web-companion-v0.md`, host contract `frontend-host-v0.md`, `crates/frontend` | React/Vue/Svelte/Solid hook, Next/Nuxt/SvelteKit/Vite integrations, typed client SDK over `wisp serve` |
| TUI | have | `docs/design/tui-return-v0.md`, `crates/tuilib` | `/deploy`, `/traces`, `/loglevel`, `/login` server controls; remote TUI connect |
| Templates | have | plugin templates `templates/plugin-*` and agent-project templates `templates/agent-{minimal,coding}` plus the `templates/agent-skill` skill manifest (`templates/README.md`); offline gates `crates/templates`, `crates/cli/tests/agent_templates.rs` | `wisp init --template <name>` convenience flag (templates are copied by hand; no publication or remote gallery) |
| Official coding-agent skill / agents.md page | have (in-tree) | `templates/agent-skill/SKILL.md` (the `wisp` project-authoring skill, gate-parsed by `crates/templates/tests/agent_templates.rs`), README "Starter templates", template `AGENTS.md` guides | a hosted docs page (guidance stays in-tree; no docs site ships) |
| Benchmarks | missing | none (research comparison only) | published harness/authoring tables; live runs cannot go in offline gates |
| Multi-tenant patterns | missing | design only (`docs/design/web-hosted-boundary-v0.md` §3) | tenant memory scope fn, tenant outbound auth, tenant approvals adapter |
| Integrate: extensions + ACP + catalog | partial | extensions mount `docs/design/extensions-v0.md`, ACP `acp-server-v0.md`, signed local catalog share `crates/share` | npm/monorepo extension install, executable extension payloads, bundled stock extensions, embeddable `createAgent()`; registry stays a standing non-goal |
| Agent config / instructions / filesystem-first | partial | project docs, named-agent briefs, skills, extension `instructions.md` fragments | `defineAgent`/`agent.ts` config convention and whole-agent instruction modes |
| Responsible use | have | `docs/design/safety-yolo-v0.md`, README posture | none |

### Rows still open — what each would take

- **Code mode v0 follow-ups** — the owner decision is the Rust-native
  small-grammar `tool/code` (no JavaScript runtime, no WASM guest), and
  its v0 slice ships (`docs/design/code-mode-v0.md`). Bounded repeat/if,
  parallel steps, and durable resume of a mid-script approval wait remain.
- **Dynamic capabilities, durable state, session context** — the
  declarative dynamic-capability v0 slice ships
  (`docs/design/dynamic-capabilities-v0.md`: `.wisp-chat/dynamics/*.md`
  rules resolved per turn with a journaled decision), and the Rust-native
  durable-state/session-context v0 slice ships too
  (`docs/design/session-state-v0.md`: `.wisp-chat/state/*.md` slots with
  `tool/state` and `eve/state-set-v0` facts, plus `ExecutorCtx::session`).
  Authored-code contracts (`defineDynamic` functions, `defineState` code,
  `ctx.memo`) and hook/channel `ctx` forwarding remain open.
- **UCP profile** — optional commerce protocol (JWK keys, signed responses);
  an owner decision whether the product targets it at all.
- **Client SDK / `useEveAgent` hook / framework integrations** — no
  architectural fork needed: `wisp serve` already exposes the session HTTP
  API; this is client and adapter code plus offline loopback tests.
- **Workflow worlds and hosted deployment** — standing non-goal; opening it
  needs an owner decision and the hosted-boundary contract implemented.
- **Multi-tenant patterns** — blocked on function-valued memory scope and
  route-auth verifiers; opening tenant hosting is an owner decision tied to
  the hosted boundary.
- **Route auth verifiers (follow-ups)** — the local shapes (`httpBasic`,
  EdDSA issuer JWT, placeholder fail-closed) ship in
  `docs/design/route-auth-v0.md`; `vercelOidc`, `localDev`, sign-in flows,
  and forwarded principals remain. No owner decision is needed unless
  hosted service is targeted.
- **Benchmarks** — published per-model tables would need paid live runs
  outside the offline gates; needs an opt-in workflow and owner sign-off on
  paid calls.
- **Channel semantics** — per-adapter slices on the same seam (the generic
  Chat SDK, iMessage/Linq, Board, and Recall adapters ship as
  `channels-v4.md`, `channels-v5.md`, `channels-v6.md`, and
  `channels-v7.md`); audience/space/principal rules depend on route-level
  identity for callers, and Recall bot creation and multi-principal meeting
  sessions remain open.

## Phase 1 — Providers are real (EVE-53–EVE-55, EVE-52 done)

- **EVE-52 (done): provider auth + model catalog.** Key storage
  with tight permissions, `wisp login/logout/models`, per-provider
  model list on the OpenAI HTTP/SSE bones. Keys never in logs.
- **EVE-53: real chat completions.** Streaming POST, SSE parsing
  into the headless projections (the "web side" of the original
  phrasing is retired with the workbench in
  `docs/design/web-retirement.md`; headless stays), retries with
  backoff, timeouts, per-model context budgets. Manual-key first,
  catalog-driven right after.
- **EVE-54: provider matrix.** OpenAI-compatible base + Anthropic,
  DeepSeek, xAI (Grok), Gemini mappings. Take: Codex's provider
  table approach — one auth shape, per-provider request shaping.
  **Shipped, past the table:** a provider that wants its own request
  shape is now a **plugin**, not a release — the session's turn path
  asks a `TurnSource` for a stream, so an endpoint pushes and a
  contributed provider is pulled
  (`docs/design/provider-subprocess-v0.md`). The matrix includes
  the keyless local llama.cpp endpoint. The OpenCode Go and MiniMax
  Token Plan adapters can borrow an explicitly selected OpenCode API
  key for the canonical endpoint. Resource-specific endpoints and
  vendor-specific auth follow the credential designs listed in the
  matrix. [Provider matrix](design/provider-matrix-v0.md)
- **EVE-55: cost/latency ledger.** Per-call usage, cache counts and
  latency are journaled. `wisp usage`, session `/usage` and the footer
  share context inputs. Strict headless admission reserves a bounded
  canonical Anthropic API-key route with a recorded tariff snapshot and
  refuses routes it cannot bound. The estimated threshold checks spend
  between requests and records each attempt and settlement. [Headless controls](design/plain-cli-v0.md#headless-spend-controls) · [Paid reservations](design/paid-reservations-v0.md)

## Phase 2 — Chat parity with Codex (EVE-56–EVE-62)

- Slash commands (`/model`, `/compact`, `/resume`, `/diff`,
  `/undo`), `@`-file mentions, `!` shell escapes.
- Streaming markdown cells, diff view for edits, approval prompts
  wired to the existing Allow/Ask/Deny policy (the policy exists —
  take Codex's *presentation*, keep Wisp's *semantics*).
- Model switcher fed by the EVE-52 catalog, project docs
  (`AGENTS.md`-style context files), checkpoint/restore of session
  state, non-interactive `exec` mode for CI (take: `codex exec`).
- Containment is opt-in and contains only the host shell: `workspace`
  uses a Linux namespace jail, and `docker` runs shell calls in a
  per-session container with `--network none`, the project at
  `/workspace`, and no host credentials. Loadout subprocess tools keep
  ambient authority and are not sandboxed. [Docker sandbox](design/docker-sandbox-v0.md)

## Phase 3 — Orchestration depth vs Pi (EVE-63–EVE-70)

- A named session agent can carry an exact tool allowlist. It narrows
  tool offers and dispatch through the normal approval gate. A
  restricted turn's marker points to a durable copy of the allowlist.
  [Named-agent contract](design/plain-cli-v0.md#project-memory-and-named-agents)
- `/fanout review` opens a fresh, tool-free provider context for a
  completed worker. The parent handoff journal records the verdict
  and `/fanout status` reads it alongside the worker's own outcome.
  [Fresh review contract](design/subagents-v0.md#fresh-review)

- Subagents with bounded handoffs and fresh-context review, and the
  session-driven fan-out on top of them (see
  `docs/design/subagent-fanout-v0.md`): `fanout` starts one
  supervised worker process per brief through the existing supervision
  layer, journals one spawn fact and exactly one terminal per worker in
  the session's own handoff journal, and the CLI/terminal surface
  carries each outcome (the retired workbench's
  `GET /api/v1/workers` route is documented in
  `docs/design/web-retirement.md`). A killed worker settles as
  `failed`; it is never left open. Depth stamping and per-worker brief
  templating have shipped, and so has parent-ledger budget carving:
  a fan-out with `FanoutConfig::parent_budget` reserves each child's
  full budget up front, refuses an over-budget batch before anything is
  journaled, reconciles measured spend at settle, and charges a dead
  worker in full (see `docs/design/orchestration-v0.md`).
- Headless queue runs over ordered work (see
  `docs/design/headless-queue-run-v0.md`): `wisp queue run` drives a
  queue file through the existing headless turn — one turn per item in
  the session's own transcript — journals one start and exactly one
  terminal per attempt in the session's queue journal, and a resumed
  run continues at the first unsettled item instead of restarting. An
  interrupted attempt is settled `unknown` before its retry; a changed
  queue file is refused rather than resumed.
- Cron schedules (see `docs/design/schedules-v0.md`): `wisp schedules
  list|check|run|status` over `.wisp-chat/schedules/*.md` frontmatter
  (five-field cron, timezone-free UTC minute semantics), one fire = one
  headless turn, `eve/schedule-fire-v0` durable fire facts with defer-once
  overlap and restart recovery, ManualClock fixtures offline. Dynamic
  creator-owned schedules (`docs/design/dynamic-schedules-v0.md`) ship on
  the same runner: runtime-created via `wisp schedules
  add|update|enable|disable|remove` and opt-in `tool/schedule`, bounded
  validated JSON payload, recorded project-owner creator, per-fire creator
  trust check recorded as a fact, one-time entries terminalise after
  their settled fire. Foreground only; no hosted scheduler, distributed
  locks, cross-project sharing, or per-caller principals (multi-tenant
  principal checks are Phase 4).
- Messaging channels (see `docs/design/channels-v0.md`,
  `docs/design/channels-v1.md`, `docs/design/channels-v2.md`,
  `docs/design/channels-v3.md`, `docs/design/channels-v4.md`,
  `docs/design/channels-v5.md`, `docs/design/channels-v6.md`,
  `docs/design/channels-v7.md`, and `docs/design/channels-host-v0.md`):
  Discord gateway, Slack loopback receiver, Telegram webhook receiver,
  GitHub mention webhook receiver, Linear comment webhook receiver, Twilio
  SMS webhook receiver, Microsoft Teams webhook receiver, generic Chat SDK
  webhook receiver, the iMessage (Linq) webhook receiver, the Board
  (Vercel Board-shaped) webhook receiver, and the Recall.ai meeting webhook
  receiver adapters behind
  one `looplib::channel` seam. `wisp channels list` reports env-name
  configuration; `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall>
  --dir <channels-dir>` starts one adapter foreground with the host `SessionSink`
  (idle starts a headless turn child, busy appends to `steer.inbox`,
  approval decisions settle the parked qid through `ui.inbox`) and the real
  outbound HTTP transport (std TCP plus rustls, 10-second deadline, no
  retry; JSON or form-encoded POST) posting settled replies. Telegram,
  GitHub, Linear, Twilio, Teams, and Chat SDK are loopback-only receivers
  with secret-token/HMAC verification and the same owner gate: GitHub/Linear
  use HMAC-SHA256 and a mention comment with the approval grammar, Twilio
  uses HMAC-SHA1 over the URL plus sorted form parameters, an owner-phone
  gate, and an SMS approval keyword, Teams uses the outgoing-webhook
  `Authorization: HMAC <base64>` HMAC-SHA256 header over the raw body plus
  an `<at>…</at>` mention and reply-keyword approval, posting Bot Framework
  connector activities, and the generic Chat SDK receiver verifies
  `X-Wisp-Signature: sha256=<hex>` HMAC-SHA256 over the raw body of a
  documented JSON envelope (conversation id, message id, author, text,
  optional `dm`/`channel` scope and `message`/`decision` kind, 300 s
  timestamp), applying the shared approval grammar and posting
  `{conversation, text}` JSON to the configured reply URL with an optional
  bearer token; it is the catch-all for a custom chat client with no vendor
  account or SDK, and the iMessage receiver verifies Linq's Standard
  Webhooks `webhook-id`/`webhook-timestamp`/`webhook-signature: v1,<base64>`
  headers over the raw body with a 300 s window, maps owner-handle-gated
  `2026-02-03` `message.received` events (dm/group chat scope) with the
  shared approval grammar, and posts `{"message":{"parts":[{"type":"text",
  "value":…}]}}` to `/v3/chats/{chatId}/messages` with a bearer token.
  Tapbacks, attachments, typing indicators, edits, and group management are
  not shipped. The Board adapter models the documented Vercel Board event
  shape (`message.posted`, `message.id`/`re`/`text`, `createdAt`,
  `actor.id`) as a signed `X-Wisp-Signature: sha256=<hex>` HMAC-SHA256
  webhook with a 300 s window (the vendor wake is an empty `POST /wake`
  pull, so the push transport is modelled), maps owner-actor-gated events
  onto `board:thread:<root id>` with the shared approval grammar, and posts
  `{"re":…,"text":…}` to `POST <base>/messages` with a bearer token;
  attachments, labels, reactions, task routes, and profiles are not shipped.
  The Recall adapter verifies the workspace verification secret
  (`webhook-id`/`webhook-timestamp`/`webhook-signature` or legacy `svix-*`
  headers over `id.timestamp.raw body`, a `whsec_` Base64 secret, 300 s
  window), maps the owner participant's finalized `transcript.data`
  utterances and `participant_events.chat_message` messages onto
  `recall:meeting:<bot id>` with derived `recall:seg-…` / `recall:chat-…`
  receipts (Recall publishes no per-segment id), drops partial transcripts,
  status events, strangers, private chats, and duplicate segments, applies
  the shared approval grammar on chat messages, and posts
  `{"message":…}` to `POST <base>/bot/<bot id>/send_chat_message/` with the
  Recall API key; bot creation/joining, multi-principal meeting sessions,
  audio/video/recordings, and reply splitting are not shipped.
  Inbound delivery receipts are journaled durably
  (`eve/channel-delivery-v0` in `<session-root>/channel-deliveries/`,
  write-ahead before the turn is visible) so started and steered receipts
  are at-most-once across a host restart within the journal's record cap
  and budget. Foreground only; ambient operator authority; no outbound
  delivery queue, spool, or backoff, no outbound streaming,
  approval-card posting, slash commands, attachments, vendor Chat SDK
  package, Bot Framework JWT validation, or multi-tenant hosting yet.
- Extensions mount v0 (`docs/design/extensions-v0.md`, Phase 3 parity
  slice): a project-local bundle `.wisp-chat/extensions/<name>/` with a
  required `extension.md` manifest mounts its `hooks/`, `skills/`,
  `agents/`, `schedules/`, `connections/`, and `instructions.md` into the
  session asset set under a namespace prefix (`<name>__<asset>`; skills
  use `<name>-<skill>` because skill names allow only single hyphens).
  Mounting is refusal-first: a prefixed name colliding with a project
  asset, an invalid manifest, or an invalid mounted asset is a named open
  error; the project trust gate skips every extension with one notice
  when `never`. `wisp extension list|init` is the read-only inventory and
  scaffold surface. Not shipped: npm/monorepo install, registry or
  marketplace, executable tools/channels in bundles, or bundled stock
  extensions (no eve-code/eve-git equivalent is installed); extension
  assets retain ambient authority and normal approval paths.
- Session HTTP API answer route (`docs/design/session-http-api-v0.md`,
  hardening slice): `wisp serve` turn children park `ask` approvals and
  opt-in `tool/ask_question` prompts on the session's `ui.outbox` and wait on
  `ui.inbox` (bounded by `WISP_UI_ANSWER_WAIT_SECS`, default 300 s), and
  `POST /eve/v1/session/:sessionId/answer` settles a parked `confirm` or
  `question` by qid — the same answer file the `wisp answer` CLI and the
  channel host write, first answer wins, idempotent repeat. Unknown, foreign,
  notice, and settled qids answer `404 question_not_found`; malformed bodies
  `400 invalid_request`; unauthenticated `401`. Not shipped: a questions
  listing route (read `ui.outbox` with `wisp ui`), answering over A2A/MCP/ACP,
  dismissal, or any approval beyond the session's own policy.
- Publish-side A2A server v0 (`docs/design/a2a-server-v0.md`, Phase 3
  parity slice): `wisp serve` publishes the project agent as an A2A v1.0
  server — the public Agent Card at the spec-fixed
  `/.well-known/agent-card.json` (project name, listener URL, wisp version,
  streaming/pushNotifications/extendedAgentCard false, skills from
  `.wisp-chat/agents/*.md` or the project skill) and a bearer-authenticated
  JSON-RPC 2.0 endpoint at `POST /eve/v1/a2a` (`SendMessage`, `GetTask`,
  `CancelTask`). An A2A context is a durable wisp session id and a task is
  one turn read back from the session journal (`<sessionId>:t<turn>`);
  `CancelTask` reuses the session cancel path. Loopback only with ambient
  authority; not shipped: streaming/SSE, push notifications, history,
  `ListTasks`, extended Agent Card, taskId continuation, parked question
  answers over A2A, message idempotency, TLS, or multi-tenant principals.
- Publish-side MCP server v0 (`docs/design/mcp-server-v0.md`, Phase 3 parity
  slice): `wisp serve` publishes the project agent as an MCP server over the
  Streamable HTTP transport at `POST /eve/v1/mcp` (bearer auth, JSON-RPC 2.0,
  stateless with no `Mcp-Session-Id`). `initialize` negotiates the protocol
  version and advertises `tools` only; `tools/list` returns the four eve
  channel tools — `agent_start` (new session, next turn, returns an
  invocation id immediately), `agent_get` (status and final reply from the
  journal), `agent_update` (follow-up message as the same session's next
  turn), `agent_cancel` (reuses the session cancel path) — and `tools/call`
  answers `structuredContent` plus text with eve's `invalid_input` /
  `not_found` / `conflict` / `internal` tool error codes. An invocation is an
  A2A-style task `<sessionId>:t<turn>` derived from the session journal.
  Loopback only with ambient authority; not shipped: `oauthResource()` /
  RFC 9728 metadata, forwarded principals, W3C `traceparent`, `resources` /
  `prompts` publishing (skills stay unpublished over MCP), SSE streaming
  notifications, `Mcp-Session-Id` sessions, or multi-tenant principals.
- Publish-side ACP stdio server v0 (`docs/design/acp-server-v0.md`, Phase 3
  parity slice): `wisp acp [project-root] [--demo]` serves the project agent
  to an Agent Client Protocol client (editors such as Zed) over stdio as
  newline-delimited JSON-RPC 2.0. Implemented: `initialize` (protocol version
  1 negotiation, baseline capabilities), `session/new` (the serve session
  allocator; foreign `cwd` and client MCP servers refused), `session/prompt`
  (one ordinary exec turn, text blocks only, journaled assistant message
  events projected as `session/update` `agent_message_chunk` notifications,
  `end_turn` / `cancelled` / `refusal` stop reasons), `session/cancel`
  (SIGINT to the turn child, prompt settles cancelled), and request-line
  bounds; unknown methods answer `-32601`. Not shipped: `--url` remote
  bridge/OIDC, ACP auth, ACP v2, client filesystem/terminal/elicitation
  methods, client-provided MCP servers, non-text prompt content, session
  load/listing/resumption across process restarts, `session/request_permission`
  (approvals stay under the wisp policy and parked-question path), tool-call/
  plan/thought/usage updates, and hosted transports; turns run with ambient
  user authority.
- Skills system (EVE-64 implemented in `skills`: directory-scoped
  capabilities, bounded frontmatter manifests, local atomic install,
  and approval-catalog projection). Agent Skills standard interop and
  MCP SEP-2640 client discovery are in `docs/design/skills-interop-v0.md`.
- EVE-65 implemented in `hooks` and `tasks`: session lifecycle
  hooks and a bounded, session-owned background task manager (see
  `docs/design/hooks-tasks-v0.md`). The shipped CLI dispatches hooks:
  user-config `hooks.<name>` subscriptions preflight at loop open and
  answer every tool call pre-dispatch (deny fails the call with the
  hook's verdict text in the settle); `tasks` stays library-only.
  The MCP client now ships (`mcps`, `wisp mcp probe`).
- OpenAPI connections v0 (`docs/design/openapi-connections-v0.md`, Phase 2
  parity slice): project declarations under
  `.wisp-chat/connections/<name>.json` load local or
  HTTPS/loopback-HTTP-fetched OpenAPI 3.0.x/3.1.x JSON specs and expose
  `<connection>__<operation>` tools through the catalog, approval gate
  (including destructive-action Ask), and executor over the shared bounded
  std+rustls client. `auth.env` is read at call time and never logged, and
  config never holds a credential value. Connection auth depth
  (`docs/design/connection-auth-v0.md`) adds basic auth from env names and
  OAuth2 client credentials with a cached token refreshed before expiry, a
  bounded `response.pick` body projection, and `nextCursor` pass-through.
  Not shipped: YAML/Swagger 2.0, interactive OAuth or per-caller/tenant
  credentials, connection events, automatic pagination, redirects,
  streaming, and cookie parameters; operator-configured endpoints skip the
  public-only SSRF guard and keep the session's ambient user authority.
- Declared subagent specialists + delegation tool
  (`docs/design/subagent-specialists-v0.md`, P2.12 parity slice): an
  agent asset can declare `> @specialist: {...}` with a required
  one-line `description`, optional `<provider>/<model>`, exact `tools`
  allowlist, `skills` allowlist, and instructions body; duplicate
  names, unknown fields, bad models, and conflicting headers stay
  listed with a reason and are never callable. The optional built-in
  `tools.builtins = agent` exposes `tool/agent` through the ordinary
  catalog, approval, hook, and journal path; a call delegates one task
  to a specialist through the existing journaled handoff coordinator
  and supervised fan-out path (`wisp worker --agent <name>`), spawning
  a fresh child session whose advertised tools are exactly its own
  allowlist and whose parent journal has one spawn request and exactly
  one terminal. Not shipped: per-specialist sandbox, connections,
  hooks, extensions, channels, `taskId` resume, deferred/`tool: false`
  visibility, or a root-copy `agent` tool. Delegation is not an
  approval boundary: the child runs under the operator's ambient
  authority and its own policy path.
- Remote agents v0 (`docs/design/remote-agents-v0.md`, Phase 2 parity
  slice): header-only `.wisp-chat/agents/<name>.md` declarations carry one
  `> @remote: {...}` JSON object (`url` and `description` required, optional
  env-named `auth_env`, `timeout_ms`, `path`) and no local brief; invalid or
  conflicting declarations stay listed with a reason. Each valid declaration
  exposes a `<name>__remote` catalog tool under the ordinary catalog and
  approval gate (the `remote` verb classifies as Network). The bounded
  std+rustls client creates a session through `wisp serve`'s session HTTP API
  v0 and follows its NDJSON event stream to the terminal session phase,
  returning the final assistant text; `auth_env` is read at call time and
  never logged, and line/body/reply/timeout caps apply. Not shipped:
  OIDC/`vercelOidc`, principal forwarding, static headers, `taskId`/remote
  resume, progress streaming to the local UI, or tool/approval passthrough —
  the remote host keeps its own ambient authority, and the wire is Wisp's
  session API, not eve's v27 protocol.
- Hooks v1 (`docs/design/hooks-v1.md`): declarative event-map hooks
  under `.wisp-chat/hooks/*.md` with `*` wildcard over the closed
  hookable-fact vocabulary, channel-scoped binding, and an
  advisory-only retirement verdict with a journaled cause
  (`eve/hook-retire-v0`) plus in-flight task cancellation;
  `wisp hooks list [project-dir] [--json]` discovers and validates the
  files. Declarative wiring v0 (`docs/design/hooks-wiring-v0.md`) loads
  the enabled declarations into the running session path (`wisp exec`,
  `wisp chat`, `wisp serve`, `wisp channels serve`) beside user-config
  `hooks.<name>` subscriptions through `HookChain::build_composed`:
  project trust `never` skips declared hooks with a notice, an invalid
  declaration or a config+declaration duplicate refuses at open, and
  declared invocations write hook receipts. No authored-code context
  inspection, and no isolation claim (subprocess hooks keep the
  operator's ambient authority).
- Session persistence + resume across restarts (EVE-67 transcript
  rebuild on reopen), session-owned goal ledger with journal import
  (R3 in `goals`: open/report/complete/block over
  `eve/goal-ledger-v0`, `/goal` in the CLI — what Pi's GLLA does for
  long runs, on the journal substrate), and durable named checkpoints
  (`<root>/checkpoints/`, so `/restore` survives restarts).
- Hook receipts v0 (`docs/design/hook-receipts-v0.md`): one durable
  `eve/hook-receipt-v0` custom frame per hook invocation in the
  session's locked `hook-receipts/` journal — hook, hookable fact, kind,
  declared channel scope, closed outcome (`allow`/`deny`/`retire`/
  `observe-noop`/`error`), bounded verdict text, dispatch order, and
  dense session sequence. Bounds: 1024-byte payload, 4096 receipts per
  session, 1 MiB segments; a permission receipt write failure fails
  closed, advisory/observer failures are recorded and surfaced. Read
  back read-only with `wisp hooks receipts <session-root> --session
  <id> [--json]`. An audit record only — no verdict change, no new
  authority, no isolation claim.

## Phase 4 — Ecosystem (EVE-71–EVE-76)

- Plugin SDK polish per language, WASM tools stable, signed
  catalog sharing between operators (still no central registry).
- Headless fleet mode: many sessions, one observer.
- Evals: recorded-fixture regression per provider/model so a
  model swap can't silently regress behavior (EVE-70 loop replay
  plus the R4 committed `*.eval` corpus, corpus gate, and
  `wisp eval run` operator surface). Behavioral evals v0
  (`docs/design/behavioral-evals-v0.md`) add the judge-free loopback
  layer on top: `wisp eval behavior <cases-dir> --url <url>` drives a real
  `wisp serve` session over its HTTP API with fixed-history cases,
  optional process-local tool stubs, and exact byte checks over the NDJSON
  stream (`--json`, `--junit`, exit `0`/`1`/`2`). No LLM judge, datasets,
  external reporters, mock model, or live paid calls ship in v0; per-model
  behavioral comparison stays behind a separate live workflow.
  Replay-diff evals (`docs/design/replay-diff-evals-v0.md`) are the
  third layer: `wisp eval diff <segments-dir> <session-id> [--turn n]
  [--json]` replays a real recorded session turn through the current loop
  (recorded provider stream and recorded tool results, never a live
  model, never re-executing a tool) and diffs the fixture layer's
  normalized projection against the journal, exiting `0` identical, `1`
  divergence at a named frame/sequence, `2` unreadable or incompatible
  journal. It is auditable history, not model re-inference, and the
  recorded schema/normalization version is pinned in the report.

## Phase 5 — Beta exit (EVE-77–EVE-80)

- Cross-platform runners (aarch64 Linux, macOS, Windows) with the
  same smoke contract; the 8-hour soak for real; docs site;
  `cargo install --path crates/cli` from a local checkout as
  the headline channel (no crates.io publication — see
  `docs/design/beta-exit-v0.md`).

## Phase 6 — Plugin program follow-ups (EVE-81+)

Decided in the plugin-loadout program (`docs/design/plugin-loadout-v0.md`,
Units 1–11 shipped): the v0 ABI is frozen with SDK-first authoring, the
default loadout is core + fs/bash/git/provider/skills behind the
public ABI, fresh sessions allow tools by default, with exact hard denials and
project trust, and the
core is hardened (workspace lints, O_EXCL placement, bounded reads,
0600-atomic secret stores, 1.95 MSRV). Left for owners:

- **EVE-81: Wisp license (done).** The tracked `LICENSE` is
  MIT; the workspace manifest declares `MIT`, every
  member crate inherits it, and `license_gate` refuses any crate
  without (or contradicting) the declaration. Four stale
  MIT/Apache scaffold lines were unified to the workspace license.
- **EVE-82: WASM authoring tier.** SDK-shaped guest authoring over
  the proven v0 semantics (fuel/memory/allowlist caps exist in
  `pluginwasm`; the minutes-to-working story does not). This is
  future work, not an available plugin-authoring workflow today.
- **EVE-83: trust for repo-local skills, templates, and community
  plugins.** The project trust decision already gates foreign docs and
  contributed commands. The current worktree also gates project memory
  and named agent briefs. Repo-local skills, templates and community
  plugins need the same resource review. The installed-plugin
  allowlist controls whether a local subprocess copy may start.
- **EVE-84: recursive discovery.** `AGENTS.md` per subdirectory and
  glob includes, arriving with sandbox scoping (deferred by
  `docs/design/project-docs-v0.md`).
- **EVE-85: destructive classification beyond shell (done).**
  Shape classification is available through `destructive_class` in
  `pluginapi`. It informs the prompt badge and read-only tool
  scoping. The loop's shape-based Ask gate is optional. The production
  CLI starts at Allow for eligible tools, with exact configured
  hard denials and explicit `/policy ask`. Phase 2 parity adds the
  declarative eve shapes (`never`/`always`/`once`/`auto`/`steered`) from
  user-layer `policy.approval` config, the `AutoClassifier` seam, the
  `steered()` caller-only join rule, and the opt-in `ask_question`
  built-in with text answers on `ui.inbox` / `wisp answer --text` /
  the channel decision seam; see
  [approval shapes](design/tool-approval-shapes-v0.md).
  [Shipping approval policy](design/safety-yolo-v0.md)
- **Durable timer wait v0 (done, Phase 2 parity slice).** Opt-in
  `tools.builtins = sleep` exposes `tool/sleep`, a bounded wait whose
  park is journaled as an `eve/sleep-park-v0` custom fact with its
  wall-clock deadline and settles through the ordinary gate/journal with
  an elapsed tool result. On reopen an unexpired park keeps waiting and
  an expired one settles immediately, deduped by the journaled call
  frames. Honest limits: the wait holds the foreground session process
  (no background scheduler, detached park, webhook wait, or cron), one
  park at a time, `Ask` policy confirms before parking, and
  `tool/ask_question` / approval prompts keep their process-local wait.
  [Sleep tool contract](design/sleep-tool-v0.md)
- **Built-in web tools v0 (done, Phase 2 parity slice).** Opt-in
  `tool/web_fetch` (in-process text-only HTTP client with per-hop SSRF
  address guard, redirect/body caps, and optional seen-only URL policy)
  and `tool/web_search` (operator-configured HTTP search endpoint with
  optional bearer token from a named environment variable), both under
  user-layer `tools.builtins = web_fetch,web_search`. Ships no bundled
  search vendor, default endpoint, remote fetch backend, or live paid
  calls in gates; the guards cover those tools' own requests only and add
  no sandbox claim. [Web tools contract](design/web-tools-v0.md)
- **EVE-86: LSP/DAP tools.** Backlog item only — needs design +
  conformance before any implementation. RD-38 shipped a separate,
  opt-in, bounded in-process diagnostics/code-navigation built-in
  (`tools.builtins = diagnostics`) that is explicitly not compiler or
  language-server parity and adds no LSP/DAP protocol client; LSP/DAP
  support remains future work.
- **OTel instrumentation v0 (done, Phase 4.1 parity slice).** Opt-in
  OTLP/HTTP JSON trace export from the hooks-v1 lifecycle facts; off by
  default unless the operator sets `OTEL_EXPORTER_OTLP_TRACES_ENDPOINT`
  or `OTEL_EXPORTER_OTLP_ENDPOINT`, bounded batching, and export
  failures never fail a turn. Not shipped: OTel SDK/collector, OTLP
  gRPC or protobuf bodies, logs/metrics pipelines, per-audience
  input/output capture, and a local trace UI.
  [OTel contract](design/otel-instrumentation-v0.md)
- **Route auth verifiers v0 (done, Phase 4.2 parity slice).** `wisp serve`
  accepts `--auth <shape>`: default loopback `bearer` is unchanged;
  `httpBasic` compares env-named user/password in constant time; `issuer`
  verifies OIDC-style EdDSA (Ed25519) JWTs against a static JWKS file or
  bounded startup fetch, enforcing issuer, audience, expiry, and an
  `EdDSA`-only algorithm allow-list; `placeholder` always rejects `401`.
  Fail-closed before route dispatch; secrets are env-named and never
  echoed. Not shipped: hosted listener/routing, session cookies, OAuth
  flows, CSRF middleware, key rotation automation, forwarded principals.
  [Route auth contract](design/route-auth-v0.md)
- Guardrail (standing): any hosted marketplace, registry/index/upload,
  or network-distribution work stays out of scope and needs separate
  authorization plus a provenance, revocation, licensing, and offline
  design. The shipped local plugin catalog is not a marketplace.

## Non-goals (standing)

No hosted marketplace or registry, no network distribution, no security
certification claims, no silent auto-update, and no analytics/telemetry
without explicit opt-in. Subprocess plugins retain ambient user
authority and are not sandboxed: the opt-in `docker` sandbox provider
contains the host shell only and ships no credential brokering.
