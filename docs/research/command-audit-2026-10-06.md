# Command audit — 2026-10-06

Scope: every CLI subcommand in the `wisp` usage surface plus the
slash-command system. Method: read the dispatch (`CommandRegistry::builtins`,
`resolve_argv`, the `match invocation.id` arms in `crates/cli/src/main.rs`)
and the handler arg-shapes; `wisp-commands` checked by dependency grep.
Depth is surface-level by design: arg shapes, exit codes, error guidance,
and wiring — not deep behavior. Rows marked OK carry a one-line basis;
FINDING rows carry severity and disposition. Fixes are follow-up list
items, explicitly out of the goal that produced this audit.

## Per-subcommand verdicts

| Subcommand | Verdict | Basis |
|---|---|---|
| `exec` | OK | Arity/shape validated, extras → `usage()` (exit 2); single positional is the prompt by documented design |
| `usage` | OK | Extra args → `usage()`; prints the argv surface |
| `fanout` | OK (surface-checked) | Delegates to `run_fanout`; stop-handle armed around submits |
| `worker` | OK | Strict identity check refuses foreign session roots |
| `login` | OK | Key vs `--oauth` paths split; extras → `usage()` |
| `auth` | OK | `check [provider]` shape-matched, else `usage()` |
| `models` | OK | `[provider] [--refresh]` shape-matched; registry path keeps stale cache on failure |
| `logout` | OK | Requires exactly one provider |
| `skills` | OK (surface-checked) | Delegates to `run_skills` |
| `plugin` | OK (surface-checked) | Delegates to `run_plugin`; lifecycle under lock with explicit build gate |
| `replay` | OK | Requires exactly dir + session id |
| `run` | OK | Requires `--headless` + dir |
| `list` | OK | Requires exactly the segments dir |
| `resume` | OK | Requires `--headless` + dir + session |
| `eval` | OK | Requires the `run` verb + fixtures dir |
| `goals` | OK (surface-checked) | Delegates to `goals::run` |
| `queue` | OK (surface-checked) | Delegates to `queue::run` |
| `web` | OK (surface-checked) | Port parsing fails to `usage()`; defaults root to `.wisp-chat` |
| `chat` | OK | Retired notice naming all three live surfaces, exit 2 |
| `help` | FINDING (LOW) | See F2 |
| `version` | OK | Prints `CARGO_PKG_VERSION` |
| session-only on argv | OK | `model`, `docs`, `policy`, … rejected with "use it from an interactive session", exit 2 |
| slash-command system | FINDING (MEDIUM) | See F1 |

Conventions holding across the surface: shape errors exit 2 via
`usage()`, runtime failures exit 1 with a next-step message, and the
`match` is exhaustive.

## Findings

- **F1 (MEDIUM): `wisp-commands` is unwired.** The slash-command asset
  system (`discover`/`resolve`/`Collision`, `crates/commands/src/lib.rs`)
  has zero dependents — nothing outside the crate references it (only its
  own manifest names it). Live session slash commands resolve through
  `CommandRegistry::resolve_session` instead. A second, dead command
  system invites fixing the wrong one. Disposition: follow-up list item —
  either wire it (user/project slash-command files) or delete the crate.
- **F2 (LOW): `wisp help` ignores its args and speaks session on argv.**
  `CommandId::Help` prints `registry.help()` verbatim — `/name args —
  summary [markers]` grouped by category — even for `wisp help plugin`,
  whose args are silently dropped. Argv users need `wisp <sub>…` usage, not
  slash help. Disposition: follow-up list item.
- **F3 (LOW): `usage()` is hand-maintained.** The argv usage block in
  `main.rs` duplicates the command list by hand; registry tests pin order,
  uniqueness, and surfaces but no test pins usage-text parity, so a new
  subcommand can land without usage ever mentioning it. Disposition:
  follow-up list item — generate usage from the registry or add a parity
  test.

## Shipped alongside (this goal, not findings)

Session-startup model selector (`c6fee25`): per-project last-model memory
beside the catalog cache, offered first with single-key confirm, fully
offline, silent unless there is a choice to confirm; `/model` switches
persist as the new default; a remembered model rescues a missing catalog
(unverified) instead of hard-failing.
