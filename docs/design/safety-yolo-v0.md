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

## Project trust and execution boundary

- **Project trust (`ask`/`always`/`never`).** The first open of a project is
  undecided: foreign docs (`AGENTS.md`, `CLAUDE.md`) still load, and the
  session says so with a `/trust` hint. `/trust always` records comfort,
  `/trust never` drops foreign docs immediately and keeps them out of
  refreshes, and `/trust forget` restores the undecided load. Decisions
  persist per canonical project path in `$HOME/.config/wisp/trust`
  (`WISP_TRUST_FILE` override), a decisions-only file created 0600 and
  written atomically; they contain no credentials.
- **Sandbox modes:** `--sandbox off|workspace|read-only` retain their
  fail-closed scoping for supported tools. `workspace` and `read-only`
  still refuse out-of-root writes and mutating calls regardless of the deny
  list; the flag scopes *where* a permitted call may act. It does not
  sandbox subprocess plugins.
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
