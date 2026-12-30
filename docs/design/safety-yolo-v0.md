# Tool approval and project trust

The CLI starts new sessions with `Allow` (YOLO). Valid cataloged tools
run without confirmation in bare `wisp`, `wisp chat`, `wisp exec`, and
`wisp queue run`. Exact configured denials and execution scope still
apply. Under `Ask`, interactive surfaces show the tool and its arguments
before dispatch, and headless calls that require an answer fail.

## Tool approval

- `y` approves once. `n` records a refusal. Escape cancels the pending
  call on the fullscreen surface.
- `/policy allow` switches an existing session to unattended tools.
  `/policy ask` and `/policy deny` revoke remembered grants and save the
  selected rule. A session created by `/new` carries the current rule.
- There are no shipped exact-name denials. User and project
  `policy.deny_tools` entries union and use literal names, including
  literal `*` and `?`. They take precedence over policy and stored
  grants. Invalid policy config stops startup. The old
  `policy.destructive_ask` stays a deprecated migration no-op.
- Stored `ask` and `deny` retain their meaning. Legacy `allow` was
  written for both implicit and deliberate choices. A reopened session
  with that value asks and displays migration guidance. An explicit
  opt-in now stores `allow-explicit`. Legacy named grants were based
  on an affirmative answer and remain usable until revoked.
- Fleet's synthetic echo worker has its own destructive-tool gate.
  Explicit cultivation delegates writes inside the worker's worktree
  through its tree executor. The session policy described above applies
  to the CLI sessions and queue turns that use the shared tool catalog.
- **One authority model across discovery and dispatch (RD-27).** The
  project-trust decision gates every repo-local resource a session can
  discover or dispatch, not only foreign docs: instructions
  (`AGENTS.md`/`CLAUDE.md` foreign, `WISP.md` first-party), contributed
  commands under `.wisp-chat/commands`, agents under `.wisp-chat/agents`,
  memory under `.wisp-chat/memory`, and the operator-named external
  `WISP_CHAT_COMMANDS_DIR` / `WISP_CHAT_AGENTS_DIR` / `WISP_CHAT_MEMORY_DIR`
  override directories all follow the same standing, and `/trust always`
  brings every one back together on transition. Repo-local skills answer
  to it at the argv boundary too: `wisp skills list` and `wisp skills run`
  refuse for a root inside an untrusted project, while an explicit root
  outside the project is the operator's own choice and is not project
  content. Local plugins are the exception by design: their authority is
  the user-layer `plugins.dir` + `plugins.allow` allowlist, independent
  of project trust, and a project `.wisp/config` suggestion alone never
  grants or starts anything even under `/trust always`.
- **Every supported entry point checks policy before calling a tool.**
  The approval gate's check — catalog entry, exact hard denies from user
  and project `policy.deny_tools`, schema, then default — runs before
  dispatch wherever the operator's policy is in force: session and queue
  turns through the loop, `wisp exec` headless turns, `wisp skills run`
  before the skill script spawns, and `wisp mcp probe --call` before
  `tools/call` reaches the server. Fleet workers answer to the worker
  policy instead — the armed destructive gate pins every classified
  destructive name to Ask, the tree executor's `fs/*` methods are pinned
  to Allow so cultivation keeps writing, and an execution-shaped call
  asks nobody and is denied headless. Headless Ask-ruled calls deny
  loudly (`DeniedHeadless`), so a saved Ask policy fails a headless queue
  item, an exec turn, and a fleet worker whose call asks nobody — each
  reported waiting for a human rather than silently allowed.
- **Persisted grants carry their scope.** The durable session state
  records the canonical project path the session approvals were granted
  in (`grant_scope`); a reopened session restores grants only inside that
  project and otherwise refuses them with a notice. A legacy state
  without a grant scope falls back to its saved project provenance, and
  one with neither stays usable until revoked.

### Approval shapes and `ask_question` (v0)

User-layer config adds the eve-parity shape keys beside `policy.deny_tools`:

```text
policy.approval = never | always | once | auto | steered
policy.approval.<tool-name> = never | always | once | auto | steered
tools.builtins = ask_question
```

- **One authority model.** Shapes compose inside the same
  `ApprovalGate::check` as catalog/schema validation, exact hard denies,
  agent allowlists, the base `Allow`/`Ask`/`Deny` rule, the armed
  destructive gate, session grants, and the approver. A shape can add a
  gate but never remove one; hard denies and schema still run first. The
  keys are user-layer only — a project-layer suggestion is ignored with
  one notice. No new CLI command is added.
- **`always()`** asks on every call and is never remembered. **`once()`**
  asks until a person approves, then remembers the approval for that
  tool's final name for the rest of the session; a denial revokes it. A
  plain `Ask`/`always()` source dominates `once()` memory and asks every
  call. **`never()`** adds no gate and is the omitted default.
- **`auto()`** sends the exact call to a host-injected decision-model
  seam, `AutoClassifier`: `Clear` adds nothing, `Caution` or any
  classifier error/oversize input asks. Wisp ships no decision model and
  makes no network call in its gates; with no classifier installed
  `auto()` asks (headless: denies). The verdict is an opinion, not a
  guarantee.
- **`steered()`** asks only after a `steer.inbox` message from another
  surface joined the running turn. Only the local interactive caller can
  approve while steered; an answer through the supervisor file,
  `wisp answer`, the web wait, or the channel decision surface is
  refused with `DeniedBySteered`, and a surface with no caller denies
  without parking. An accepted caller approval or the caller's own
  message clears the steer list. This is surface provenance, not
  authenticated identity.
- **`ask_question`** is an opt-in optional built-in outside the default
  loadout: when enabled in the user config the host offers
  `tool/ask_question` (question plus optional two or three
  label/description choices). It passes the same catalog, hard-deny,
  approval, journal, and executor gate as every host tool. It parks as
  `question` on `ui.outbox`; interactive prompts, bounded stdin waits,
  `ui.inbox` text answers (`wisp answer --text`), and a `question` park
  on the channel decision surface settle it. A surface with no caller
  and no wait returns `{"status":"unavailable"}` immediately; dismissal
  or cancellation returns `{"interrupted":true}`. There is no durable
  park resume across process death and no web approval UI for questions.
- **`schedule`** is an opt-in optional built-in outside the default
  loadout: when user-layer `tools.builtins = schedule` is set the host
  offers `tool/schedule` to create, list, show, update, enable, disable,
  and remove dynamic creator-owned schedules in the project's
  `eve/schedule-dynamic-v0` journal. It passes the same catalog,
  exact hard-deny, approval shape/base policy, hook, executor, and journal
  path as every host tool, records the project owner as creator, refuses
  when project trust is `never` or unreadable, and is foreground-only
  through `wisp schedules run` (no hosted scheduler, distributed lock,
  cross-project sharing, or per-caller principals). See
  [dynamic schedules](dynamic-schedules-v0.md).
- **Built-in web tools** (`web_fetch`, `web_search`) are opt-in optional
  built-ins outside the default loadout: both require user-layer
  `tools.builtins` (`web_fetch,web_search`), project-layer values are
  ignored, and both pass the same catalog, exact hard-deny, approval
  shape/base policy, hook, executor, and journal path as every host tool.
  `tool/web_fetch` is an in-process text-only HTTP client whose SSRF
  guard refuses non-public addresses before any socket opens on every
  redirect hop, and whose optional `web.url_policy = seen-only` admits
  only canonical URLs seen in direct user messages or successful
  `web_search` results. `tool/web_search` sends the query to the
  operator-configured `web.search_endpoint` (no bundled vendor or default
  endpoint) with an optional bearer token from the named environment
  variable. These guards and policies cover those tools' own requests
  only and are defense-in-depth, not a sandbox: shell, loadout plugins,
  and MCP servers keep the user's ambient authority and can still reach
  any address the OS allows. No live or paid search/fetch calls run in
  the gates.

The full contract, eve citations, and the explicit not-shipped list are
in [`tool-approval-shapes-v0.md`](tool-approval-shapes-v0.md); the web
tool contract is in [`web-tools-v0.md`](web-tools-v0.md). The
subprocess-plugin ambient-authority model is unchanged: approval is
consent, not containment.

## Project trust and execution boundary

- **Project trust (`ask`/`always`/`never`).** The first open of a project is
  undecided: foreign docs (`AGENTS.md`, `CLAUDE.md`) still load, and the
  session says so with a `/trust` hint. `/trust always` records comfort,
  `/trust never` drops foreign docs immediately and keeps them out of
  refreshes, and `/trust forget` restores the undecided load. Decisions
  persist per canonical project path in `$HOME/.config/wisp/trust`
  (`WISP_TRUST_FILE` override), a decisions-only file created 0600 and
  written atomically; they contain no credentials.
- **Sandbox modes:** `--sandbox off|workspace|read-only|docker` retain
  their fail-closed scoping for supported tools. `workspace` and
  `read-only` still refuse out-of-root writes and mutating calls
  regardless of the deny list; the flag scopes *where* a permitted call
  may act. The opt-in `docker` provider runs host shell calls in a
  per-session container with `--network none` and no host credentials
  (`docs/design/docker-sandbox-v0.md`); the default level stays `off`.
  No mode sandboxes subprocess plugins.
- **No containment claim:** subprocess plugins run with ambient user
  authority and are not sandboxed. Conformance is a wire audit, not a
  security audit. Project trust is a prompt-injection speed bump, not
  isolation; run untrusted repositories and plugins in a container or VM.

## What the operator can still rely on

- **Schema-invalid and unknown calls refuse** — that is a catalog rule, not
  a deny list, and it is unaffected.
- **`--sandbox read-only` refuses a mutating call** by shape, whatever the
  policy default says.
- **A denied name is denied** for the exact-name set the operator wrote,
  and a config the host cannot parse stops startup rather than quietly
  dropping the restriction.
- **The posture line is truthful** — it names the current default and the
  current deny list, including "none".

## Regression coverage

CLI fixtures cover default Allow, saved Ask and Deny, legacy policy
migration, and revocation. The terminal fixture runs a shell escape
without input, then selects Ask and approves one call and refuses a second
with changed arguments. Installed headless sessions run a model edit with
the default rule. An explicit Ask fixture verifies headless refusal, and a
saved Ask policy fails a headless queue item whose call needs an answer.

The `read-only` sandbox still refuses a mutating call by shape — that
is the one boundary a `/policy allow` never reached and still does not.
The `workspace` sandbox's own containment is now covered by
`exec_workspace_contains_a_running_shell`: while the shell was a
built-in hard deny it never reached the executor, so the namespace's
containment had no fixture of its own. It has one now, and the
exact-name denial keeps its own fixtures —
`exec_workspace_cannot_relax_the_exact_shell_denial`,
`exec_workspace_denies_shell_independent_of_arguments`, and
`exec_default_sandbox_blocks_invoked_shell_by_exact_name` — with the
operator's `policy.deny_tools` supplying the name each time.

The RD-27 authority model is covered by the process-level matrix
`crates/cli/tests/authority_matrix.rs` — one table over fresh, trusted,
forgotten, and reopened projects for instructions, contributed commands,
agents, memory, and the external override directories, plus the plugin
allowlist table and the entry-point policy rows — and by
`persisted_grant_scope_restores_only_in_the_same_project` (unit) and
`persisted_grant_scope_governs_reopen_across_projects` (process) for
scoped grants. The argv entry points carry their own fixtures:
`untrusted_project_refuses_repo_local_skills_argv` and
`configured_deny_refuses_skills_run_before_the_script` in
`crates/cli/tests/skills.rs`, `mcp_probe_call_refuses_a_configured_deny_before_the_server`
in `crates/cli/tests/mcp.rs`, `a_saved_deny_policy_refuses_a_model_tool_call_headless`,
and the fleet rows `a_cultivating_worker_denies_an_execution_shaped_call_headless`
plus `fleet_cultivation_denies_an_execution_shaped_call_at_the_cli_boundary`.
