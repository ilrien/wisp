# Hooks wiring v0 — declarative hook files in the session loop

Status: implemented contract (wiring slice over
[`hooks-v1.md`](hooks-v1.md) and [`hook-receipts-v0.md`](hook-receipts-v0.md)).
Hooks v1 pinned the declaration format and `HookChain::build_declared`;
those helpers were reachable only from library hosts, so a project that
wrote `.wisp-chat/hooks/audit.md` got no hooks in `wisp exec`, `wisp
chat`, `wisp serve`, or `wisp channels serve`. This contract wires the
declared hook files into the real session-open path and states exactly
what an operator sees.

## Claim

Every surface that opens a production `ChatSession` composes one hook
chain from both sources:

- user-config `hooks.<name>` subscriptions, in config file order;
- `.wisp-chat/hooks/*.md` declarations, in sorted path order.

`wisp exec`, `wisp chat` (plain and fullscreen), the `wisp worker`
child, `wisp serve` and `wisp channels serve` all reach that path:
`serve` and the channel host spawn `wisp exec --format final-json`
children per turn, so they inherit the same composition and preflight.
The read-only views (`wisp hooks list`, `wisp hooks receipts`) still
load no chain, start no plugin, and execute no hook.

The chain is built by `HookChain::build_composed` (additive over
`HookChain::build` and `HookChain::build_declared`):
user-config hooks first, then declarations. Class-based hook points keep
their v1 semantics: `hook/pre_tool`, `hook/post_tool`, and `hook/turn`
are not filtered by declaration event maps; event maps and channel
scopes are validated at open and apply when a host projects hookable
facts.

## Trust gate

Declarative hook files are project resources, so the existing project
trust rule applies:

- `trust = never`: declaration files are **not loaded** and no declaration
  is validated into the chain. The operator is told in one stderr line at
  open (`hooks: declared hook files skipped: project untrusted (/trust
  always to load them)`). The skip is never silent.
- `trust = always` or undecided/unchecked: declarations load, the same
  standing the existing project docs and resources use. An unreadable or
  malformed trust store resolves to undecided through the existing
  `project trust unchecked` notice; it never grants or denies silently.

User-config `hooks.<name>` subscriptions are unchanged: they are user
layer and are not gated by project trust.

## Duplicate rule

Hooks v1 composes both sources in that order and refuses a name declared
by both before any spawn, call, or turn.

- A name present in both user config (`hooks.<name>`) and a hook
  declaration file refuses session open with a message naming the hook and
  the declaration path:
  `hook "audit" is declared in both user config (hooks.audit) and
  <project>/.wisp-chat/hooks/audit.md`.
- `HookChain::build_composed` independently refuses the same overlap with
  `BuildError::DuplicateHook` before any call, so a library host cannot
  bypass the rule.
- Two declaration files claiming one `name` remain a discovery error
  naming both paths (hooks v1).
- A disabled declaration is listed and validated but never enters the
  chain; it still participates in the duplicate rule (it is a declaration
  of that name).

## Invalid declarations at session open

An invalid declaration refuses the session open before the first turn,
never a partial set:

- discovery/parse refusal (bad frontmatter, unknown event, refused
  `class: permission`, duplicate file names) refuses with
  `hook declarations refused: <path>: <reason>`, the same `DeclError`
  the `wisp hooks list` surface prints.
- a declaration that does not resolve against the active loadout's
  committed registry (unknown hook name, class mismatch) or a
  cross-source duplicate refuses through the existing hook preflight
  (`hook preflight refused: <reason>`), with no plugin spawn and no turn
  run.

## Receipts

The session receipt journal opens when any hook can dispatch: at least
one user-config subscription or at least one enabled declaration. Every
invocation of a declared hook writes the same `eve/hook-receipt-v0`
record as a config subscription, with the declaration's channel scope
word (`*`, `<adapter>`, or `<adapter>:<scope>`) and the existing
invocation order. `wisp hooks receipts <session-root> --session <id>`
replays declaration receipts exactly like config ones. The receipt
write-failure policy is unchanged (permission fails closed; advisory and
observer failures are bounded and surfaced).

## Operator notice

At open the operator sees one line, never per-turn noise:

- loaded: `hooks: declared hooks loaded: <name, name>` (enabled
  declarations in chain order; `none enabled (N declared)` when the set
  is all disabled);
- skipped by trust: the trust skip line above;
- refused: the named open error above, and the session does not open.

Per-invocation hook notes, deny reasons, and receipt failures keep the
existing hooks v1 / receipts v0 surfaces (one stderr line per note or
failure).

## `wisp hooks list` agreement

`wisp hooks list` remains the read-only inventory of the declaration
set: every valid declaration (enabled and disabled). The loaded chain
contains exactly the enabled declarations that list reports; the notice
line names the same enabled set. An invalid file exits `1` in `hooks
list` and refuses session open in the running surfaces.

## Honesty bounds (what is not claimed)

- **Ambient authority.** Hook handlers remain supervised plugin
  subprocesses running with the operator's OS authority. Wiring changes
  no sandboxing, confinement, or permission prompt; see
  `docs/design/safety-yolo-v0.md`.
- **No isolation or certification.** A declaration file is data; the
  markdown body is never executed, compiled, or evaluated.
- **No permission declarations.** Hooks v1 keeps `class: permission`
  refused in declaration files: a declared hook cannot fail-closed veto
  pre-dispatch. Fail-closed pre-dispatch admission stays on user-config
  `hooks.<name> = permission`; a declared advisory hook's pre-tool deny is
  fail-open and receipted, exactly as v1 specifies.
- **No fact-stream wiring in the CLI loop.** The session loop dispatches
  the existing class-based pre-tool/post-tool points. Journal, queue,
  schedule, goal, subagent, and channel fact streams remain vocabulary a
  host projects; this slice does not tail journals or emit channel facts
  into the CLI chain.
- **No mutation, network, or new write authority.** Hooks gain no arg or
  result rewrite, no provider replacement, no network operation, and no
  new journal beyond the existing retirement and receipt records.
- **No new command.** The command surface, `CommandId` set, argv,
  completion, and pinned command counts are unchanged.

## Where the proof lives

- `crates/hooks/src/lib.rs` — `HookChain::build_composed` (config order
  then declaration order, cross-source duplicate refusal).
- `crates/hooks/tests/hooks_v1.rs` — composed ordering and cross-source
  duplicate refusal.
- `crates/cli/src/session.rs` — session-open loading with the trust gate,
  duplicate refusal, preflight, receipt journal condition, and the
  one-line open notice; `ChatExecutor` rebuilds the composed chain at
  pre-tool/post-tool.
- `crates/cli/tests/hooks.rs` — shipped-binary coverage through `wisp
  exec`: a declared hook is invoked and receipted (advisory deny is
  fail-open, per v1), an invalid declaration refuses at open with no
  provider request, an untrusted project skips declarations with the
  notice, and a config+declaration duplicate refuses.

## Extension mounts

Extension bundles (`docs/design/extensions-v0.md`) contribute hook
declarations from `.wisp-chat/extensions/<name>/hooks/*.md`, named
`<name>__<hook>`. They compose after the project's declared hooks; a
prefixed name colliding with a project hook is a duplicate declaration
and refuses open, and `wisp hooks list` inventories the prefixed set.
