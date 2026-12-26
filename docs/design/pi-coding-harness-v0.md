# Pi-like coding harness v0

## Scope and architecture

Wisp's first coding-harness slice joins existing seams instead of
introducing a second agent runtime:

```text
argv / interactive command registry
              │
              ▼
       ChatSession / exec_turn
              │  OpenAI-compatible SSE + indexed tool deltas
              ▼
  complete ToolCallPlan + text/usage
              │
              ▼
 AgentLoop → approval policy → journal/replay → usage
              │
              ▼
 Registry → ToolCatalog → Supervisor → ToolExecutor
```

The durable `AgentLoop` remains authoritative for turn admission, tool
approval, journaling, replay, and usage. Bare `wisp` and `wisp chat` use
the line adapter through `ChatSession`; headless `wisp exec` uses the same
execution path for one-shot turns. The former web/RPC workbench is retired.

## The `coding` loadout

`coding` is a named compatibility profile over the existing ABI-v0
bundle at `dist/loadout/default.json`; it is not a second manifest and
does not change the frozen protocol. Startup preflights the complete
bundle before spawning anything:

- bundle name and ABI are exact (`default`, `v0`);
- all six expected members are present exactly once, with pinned
  versions and matching linked crate names;
- library members are linked first-party crates and have no subprocess
  descriptors;
- subprocess descriptors match their ABI manifests;
- placeholders and plain executable names are validated before lookup;
- sibling binaries are absolute and executable, while git is resolved
  from `WISP_GIT_BINARY` or `PATH`.

The executable half of that was enforced but never asserted. The preflight
refuses a path-shaped name such as `../wisp-fs` before any lookup, and that
was covered; the executable bit itself was not, in any fixture anywhere. It
is a quiet failure rather than a loud one — relax the check and a
non-executable file beside the binary passes preflight, the plugin is
registered, and the failure surfaces much later as a supervisor spawn error
with nothing tying it back to the manifest that should never have been
accepted. The two conditions are also independent rather than one check
twice: a directory can carry the executable bit, and a file can lack it, so
both are pinned separately
(`a_sibling_binary_must_be_a_file_with_the_executable_bit`).

Activation is transactional. A registry or supervisor failure removes
already committed plugin IDs in reverse order and shuts down children.
The active catalog is merged with the host shell/edit catalog and is
then used by both the provider schema adapter and the durable executor.
A loadout is authorization, not containment: subprocess tools run with
ambient user authority and are not sandboxed.

## Commands and terminal shell

The historical taxonomy and help metadata are recorded in
`docs/design/pi-command-platform-v0.md`; the active line prompt/exec
contract is `docs/design/plain-cli-v0.md`. One typed registry resolves
`wisp` argv and interactive slash input while established leaf parsers
keep ownership of argument tails. The line and headless surfaces share
that registry; neither becomes a second dispatcher or I/O path.

`/loadout`, `/tools`, and `/status` sit alongside the established model,
policy, trust, edit, checkpoint, restore, compact, diff, undo, resume, and
help commands. Optional local plugins are inert until explicit lifecycle,
user-allowlist, and startup preconditions pass; enable/disable changes take
effect in the next session because hot reload is not part of v0.

## Provider and tool protocol

The OpenAI-compatible adapter streams text, usage, and tool-call deltas.
Tool deltas are assembled per provider attempt in an indexed map. A
successful attempt is published only when the finish reason is
`tool_calls`, indexes are contiguous, IDs and names are valid, arguments
are bounded JSON objects, and IDs are unique. Partial state is discarded
on every retry. Model-originated calls retain provider call IDs and enter
the same approval gate, supervisor, executor, journal, replay, and usage
paths as user-initiated calls. The production CLI default allows valid
catalog calls except the exact names user/project `policy.deny_tools`
denies; those entries add exact denials and never grant. Wisp ships no
deny list of its own, so `tool/shell` and `bash/run` are ordinary
catalog entries. No destructive-name classification or
shell-argument pattern filter changes that default. Model-authored
`tool/edit` calls follow the same default and are allowed unless an
explicit `Ask`, `Deny`, or exact denial applies. A direct `!command`
is also a `tool/shell` call and takes the same path as a model call to
that name, including in `wisp exec`; an Ask-ruled call prints and waits
in the line CLI, while headless `exec` fails closed rather than
hanging.

The host catalog also contributes `tool/search`, a read-only literal
search of Git project files. It uses the same search as
`/find --files`, with results capped to fit a model tool response.
It is available through the coding session's normal tool policy and
journal.

One optional host built-in sits outside the six-member `coding` bundle:
setting `tools.builtins = diagnostics` in the user layer adds the
in-process, read-only `tool/diagnostics` entry (bounded outline, token
find, and structural/JSON/conflict-marker checks — explicitly not a
compiler or language server) to the same tool policy and journal path.
It is disabled by default, ignored from the project layer, and does not
change the frozen protocol; see
[optional built-ins](plain-cli-v0.md#optional-built-ins-rd-38).

A deliberately unresolved follow-up model turn is outside this first
slice: provider response text and usage are journaled before dispatch,
and each admitted call is represented by the existing durable call
frames. A complete plan still waiting in memory when the process exits
is not recovered in v0; future work can add a pending-plan/follow-up
contract without changing the existing loop or journal ABI.

## Safety boundary

The mutable CLI approval default is Allow, independent of project
trust. The host ships no deny list of its own; the exact denied names
come only through `policy.deny_tools`, and a configuration or per-tool
Allow cannot release a name the operator denied. The setting
matches tool names only and never inspects command arguments. Project
trust remains an explicit seam for repository-local docs/assets, while
command trust/destructive markers remain discoverability metadata.
Subprocess plugins retain ambient user authority and are not sandboxed.
Users should run untrusted plugins or repositories in a separate
container, VM, or equivalent environment.

## Verification and rollout

Offline gates use deterministic loopback OpenAI-compatible fixtures. A
credential-gated, ignored live smoke performs exactly one real request
when explicitly enabled; ordinary CI and credential-free gates never
need network access. The phased roadmap in `docs/roadmap.md` tracks
follow-up model turns, richer provider strategy, recursive project
resources, and broader orchestration while LSP/DAP, remote execution,
hosted distribution, and multi-user fleet operation remain out of scope.
