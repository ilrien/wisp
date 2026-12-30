# Exec mode and tool sandbox (EVE-62)

## `wisp exec`

`wisp exec [session-root] [--sandbox off|workspace|read-only|docker]
[--sandbox-image <image>] [--] <prompt...>` runs one headless turn: no TUI, the reply
prints on stdout, and the exit code says what happened.

- Exit 0: the turn completed (reply on stdout)
  (`exec_turn_prints_reply_and_exits_zero`).
- Exit 1: the turn was refused or failed (reason on stderr) —
  unknown slashes (`exec_unknown_slash_exits_one`), mention refusals,
  sandbox denials, provider failures, or a stuck Ask approval (no
  keyboard exists to answer it, so pending approval fails the run
  instead of hanging CI). The approval case had no fixture at all: the
  exec runs above use the echo fallback, which dispatches no tool plans
  and so can never raise an approval. A CI run that hit one would
  otherwise block on a keyboard that is not there, so the refusal is
  driven through a mock provider instead, and it is asserted in shape
  rather than by text alone — the error names both ways out
  (`/policy allow`, `--sandbox read-only`) **and the pending approval is
  still there afterwards**, because it was paused rather than consumed.
  Clearing the pending tool to make the run return would satisfy the
  message check and silently discard the approval
  (`a_headless_turn_with_an_approval_pending_fails_instead_of_waiting`). A failed call does not poison the next turn
  (`exec_turn_rejects_a_failed_call_before_a_later_success`).
- Exit 2: CLI usage (no prompt, unknown flag, bad sandbox name)
  (`exec_without_prompt_exits_two`); each test gets its own session
  root, so the runs are independent (`exec_roots_are_unique_per_test`).
  Only "no prompt" had a fixture, so the other two reasons — the ones
  cheapest to get wrong silently — are now driven too: a bad sandbox
  name is refused rather than **defaulted to `off`**, which would hand an
  operator an unsandboxed turn while the command line they typed said
  otherwise, and the refusal names the legal levels
  (`a_bad_sandbox_name_or_unknown_flag_is_usage_not_a_guess`, which also
  checks that a refused usage line writes no session root). The `workspace`
  path below has no automated coverage **by design** and that is not
  contradicted here: these fixtures need argv parsing only, not namespace
  privileges.

A single bare token is always the prompt; naming a root needs a
prompt too. The turn journals exactly like its interactive twin — the
same three facts (user, provider message, `eve/loop-turn-v0` turn
marker), byte for byte, not merely something that reads plausibly
(`an_exec_turn_journals_exactly_like_an_interactive_one`, which compares
the two journals against each other rather than pinning today's shape).
So `wisp usage` and `/resume` see exec turns: usage opens the exec
session root unchanged, and the session is listed and replayable from
the same ledger (`an_exec_turn_is_visible_to_usage_and_resume`). The
echo fallback bills nothing, so usage reports zeros for an exec-only
session — what is pinned is that it can read the root at all, since a
root with no journal is refused outright. Without a logged-in provider
the echo fallback answers (exit 0) — CI over real models needs
`wisp login` first.

## Sandbox ladder

One `Sandbox { level, root }` is shared by the session and tool
executor; the root is the canonical project directory captured at
open.

| Level | Shell | Edit | Reads/chat |
|---|---|---|---|
| `off` (default) | normal process CWD, no checks | no checks | unaffected |
| `workspace` | host shell uses a Linux private namespace: minimal tmpfs root, read-only system binds, project mounted **read-only** at `/workspace`; loadout subprocesses remain ambient and are not contained | canonical host-edit target must stay under root; symlink escapes and hardlink aliases refuse; scoped loadout filesystem calls retain their plugin-root check | unaffected |
| `docker` (opt-in) | host shell runs inside a per-session Docker container (`--network none`, project bind-mounted at `/workspace`, minimal env, no host credentials); see [docker-sandbox-v0.md](docker-sandbox-v0.md). Loadout subprocesses remain ambient | host resolver, same checks as `workspace` | unaffected |
| `read-only` | host shell and mutating loadout calls are refused before dispatch | host and loadout edits/writes are refused before preview/dispatch | unaffected |

`read-only` is a pre-dispatch refusal on both surfaces, and a refusal
is visible without an approval record — the model is told, and nothing
is billed for a call that never ran
(`sandbox_read_only_refuses_tools`,
`read_only_refuses_mutating_loadout_tools_before_dispatch`,
`model_sandbox_refusal_is_visible_without_an_approval_record`).

The `workspace` mount is enforced inside the namespace script, and it
fails closed: the read-only remount is written
`mount -o remount,bind,ro … || fail "workspace read-only remount
failed"`, and `fail` prints `WISP_SANDBOX: …` and exits **125** before
the command runs at all. A chroot that never reached its setup check
exits 125 the same way.

125 alone is ambiguous — it is also git's "cannot exec" code, and a
user command may legitimately exit 125 — so a setup failure is
disambiguated by a handshake rather than by the status. The two markers
are not interchangeable, and this paragraph previously read as if they
were: the script writes its **start** marker before the first mount, so
every `fail` from a mount step still leaves it behind, and the host
reads *that* one (`workspace_sandbox_verdict`'s `started`) to report
`namespace setup did not start` — a verdict that ignores the exit code
entirely, because a script that died before it could stamp anything has
no meaningful code to report. The **ready** marker is the one created
inside the jail by the chroot, and the script checks it itself before
exiting 125; the host never reads it. What the host pairs with 125 is
the `WISP_SANDBOX:` stamp on stderr: marker present + 125 + stamp is a
setup failure, marker present + 125 with no stamp is the user's own
command choosing that code, and any other code is a command talking
(`a_sandbox_setup_failure_is_not_a_command_that_chose_125`, which pins
all four combinations and fails if either half of the handshake is
dropped).

**The mount itself has no hermetic coverage.** Exercising it needs
namespace privileges a test host may not have, so a gate built on it
would be environment-dependent and flaky — worse than no gate. The 125
handshake above *is* pinned without any privilege, and the
`workspace` tests that do exist (`sandbox_workspace_confines_edits`,
`sandbox_workspace_edit_links_refuse_end_to_end`) cover the *host edit
resolver*, which is the `/edit` path, not the shell's mount. The mount,
the remount and the namespace's own come-up stay verified by
construction and by reading, and that is the honest state of them.

`workspace` is enforceable for the host shell, not a claim of
subprocess isolation. The active loadout's `bash/run` child retains
ambient user authority even in this mode; use an external container
when that boundary matters. `read-only` is a separate fail-closed
refusal and does reject those mutating loadout calls before they run.
`workspace` is enforceable, not a CWD hint. On Linux `unshare`
creates a user+mount namespace, a private tmpfs root is populated
only with read-only runtime directories needed by `/bin/sh`, and
the project is the only host directory mounted at `/workspace`,
and that bind is read-only for shell commands. Therefore absolute
paths, `cd ..`, symlinks, and hardlink aliases cannot modify host
files: they reach only read-only runtime binds or the namespace's
disposable tmpfs root. Persistent project writes use `tool/edit`,
which performs the actual-target checks below.
Namespace setup is fail-closed: if `unshare`, mounts, or `chroot`
are unavailable, the tool returns a sandbox error and does not run.
Non-Linux builds reject `workspace` rather than silently degrading
it to a CWD change: the non-Linux branch of the shell spawn returns
"sandbox workspace is unavailable on this platform" before any process
exists, so the ladder fails closed rather than pretending.

Edit checks use `canonicalize` on the root and existing target,
then require a component-safe root prefix (`sandbox_workspace_confines_edits`).
Existing target metadata
rejects directories and files with multiple links (`nlink > 1`),
so a symlink escape or hardlink alias cannot redirect the write
(`sandbox_workspace_edit_links_refuse_end_to_end`, which plants both a
symlink and a hardlink alias and requires the edit to refuse).
Preview and executor dispatch both re-resolve the target; preview
runs only after the first check, and the executor checks again
before applying.

Enforcement is two-deep: the session refuses before approval (no
prompt, no audit row — fail-before-billing, and a goal/tool mutation
cannot be reached through the executor at all
(`a_model_cannot_reach_a_goal_mutation_through_the_executor`)), and the
executor re-checks at dispatch. This is a deliberate defense against
stale approval state and ordinary TOCTOU movement; a future kernel API
can tighten the final write primitive without changing the ladder.

Recommended CI: `wisp exec <root> --sandbox workspace -- <prompt>`.

## Scope fixture table (RD-27)

`crates/cli/tests/sandbox_scope.rs` drives the supported sandbox path
boundaries through `wisp exec` at the CLI boundary, one row per shape:

| Shape | `workspace` verdict |
|---|---|
| inside relative (`inside.txt`) | applies |
| inside absolute | applies |
| normalized `sub/../inside.txt` | applies (stays inside) |
| `../outside` escape | refused, word `escapes`, target untouched |
| absolute outside | refused, word `escapes`, target untouched |
| symlink escape inside the root | refused, word `escapes`, target untouched |
| hardlink alias inside the root | refused, word `hardlink`, outside file untouched |
| directory target | refused, word `is a directory` |
| `read-only` edit / shell | refused before dispatch (`edits disabled`, `shell escapes disabled`) |
| `off` outside edit | applies (no checks) |
| workspace shell writing `/workspace/inside.txt` | read-only project bind keeps the file unchanged |

The host edit resolver (`resolve_workspace_edit`) owns the path rows;
the namespace rows stay verified by the existing `exec_workspace_*`
fixtures plus the bind row above, which needs no privilege beyond what
those already require.

## Opt-in Docker sandbox provider (`docker`)

`--sandbox docker` is a separate, opt-in provider: `tool/shell` and `!`
escapes run inside a per-session Docker container created with
`--network none` (deny-all network), the project bind-mounted at
`/workspace`, and a minimal environment (`HOME=/tmp` plus a fixed
`PATH`; no host env or host credentials). The image comes from
`--sandbox-image <image>` or `WISP_SANDBOX_IMAGE`; there is no default
image and no pull/build. Without an image, or if create/start/inspect
fails, the shell call fails closed with a `sandbox docker:` error and
never falls back to the host shell. Edits stay on the host resolver
with the same path checks as `workspace`; loadout subprocesses remain
ambient and are not contained. Container lifecycle facts
(`eve/sandbox-lifecycle-v0`: `prepared`, `created`, `exec`, `settled`,
`idle_stopped`, `resumed`, `stopped`) are journaled in order. A
session-open prepare step confirms the image is already local (never
pulling or building), after an idle window (`WISP_SANDBOX_IDLE_SECS`,
default 900) the container is stopped and the next shell call resumes
it, and the container is deleted at session end including abnormal
exits. `WISP_SANDBOX_NETWORK` accepts only `none` (deny-all) and
refuses anything else. The default level stays `off`, the
not-a-sandbox wording above is unchanged, and no credential brokering,
network allow-lists, Vercel/just-bash/host providers, or `eve build`
prep ship. The contract is [docker-sandbox-v0.md](docker-sandbox-v0.md).

The provider's gate coverage uses a scripted driver, so no test needs a
Docker daemon; the real-daemon path is an `#[ignore]`d env-guarded
smoke test and is not part of the default gate.
