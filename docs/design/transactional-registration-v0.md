# Transactional registration v0 — stage, activate, dispose

Plugin registration is transactional: tool/provider/hook contributions
are **staged** (validated, no side effects), then **activated** in order,
and **committed** only after every activation succeeds. Owned resources
dispose in reverse registration order. A failed activation or a failed
disposal never leaves ghost tools, subscriptions, or undisposed
resources, and every failure carries plugin provenance.

Real subprocess supervision (pipes, deadlines, killing) is EVE-16. Here
a "child process" is an owned handle behind the `Disposable` seam; the
registry guarantees each disposer runs exactly once in reverse order and
reports failures with provenance. Tests use fake handles (including a
fake child whose dispose marks it killed) — no real processes.

## Staged vs committed

- `stage(manifest)` validates shape only: contribution names are 1–128
  bytes of printable ASCII minus quote/backslash (the protocol's method
  discipline), unique within the manifest. That is the *identifier*
  syntax itself — the same `MAX_ID_LEN` rule `PluginId::new` and the UI
  schema enforce — not a second copy of the literal, so a contribution
  name cannot drift from the ids the registry is keyed by. It runs no
  activators, touches
  no global state, and allocates nothing observable. Invalid manifests
  are typed errors with the plugin id, never panics
  (`manifest_shape_refused_before_any_activation` — refused before *any*
  activator runs). The name rule is pinned at both ends and over every
  byte: the accepted set is exactly `0x20`–`0x7e` minus `"` and `\`, a
  128-byte name stages, activates and is really owned by the plugin, and
  129 is refused (`contribution_name_charset_and_length_bound_are_the_documented_rule`).
- `activate(staged, activators)` runs one activator per contribution, in
  manifest order. Each activator either yields an owned resource or fails
  with a reason string. Re-activating an already-registered plugin id is
  refused (`AlreadyRegistered`) — unregister before re-registering — so
  the prior entry's resources and index rows can never be orphaned.
- Commit happens only after all activators succeed **and** no staged
  name collides with an already-committed contribution
  (`name_collision_disposes_staged_and_keeps_owner` — the staged
  resources are disposed and the sitting owner kept). Commit publishes
  tools, providers, and hook subscriptions atomically (one map batch —
  no half-visible plugin).

## Activation failure: rollback

When activator `k` fails, resources `k-1..=0` dispose in reverse order,
each exactly once, and activation returns `ActivationFailed` with the
plugin id, the failing contribution name, and the reason. Activators
after `k` never run. The registry is unchanged: lookups for the failed
plugin's names resolve to nothing (no ghosts), and earlier plugins are
untouched (`partial_activation_rolls_back_without_ghosts`; with real
spawned children, `failed_activation_kills_started_children_reverse`).
The successful path commits every kind and unregisters in reverse
(`activate_commits_and_unregister_disposes_reverse`).

## Disposal: reverse order, ghosts removed first

`unregister(plugin)` removes the plugin's tools, providers, and hook
subscriptions from every index **before** disposing resources, so even a
failing disposer cannot leave a callable ghost. Every index, not just
the tool one: a ghost provider is a model the host would still call, and
a ghost hook would still run on every event
(`a_failing_disposer_leaves_no_provider_or_hook_ghost` — a disposer that
fails, with all three contribution kinds registered, and every one of
them resolving to nothing afterwards; the tool-only half is
`disposal_failure_removes_ghosts_and_reports_provenance`). Resources
then dispose
in reverse registration order, each exactly once, even when one fails:
failures are collected and returned as `DisposalFailed` with the plugin
id and every failed resource's description. A failed disposal still
consumes the handles (Rust ownership — nothing leaks in memory); the
provenance tells the owner (EVE-16 supervision) what needs escalation.
Unregistering an unknown plugin is `UnknownPlugin`, not a silent no-op.

## Provenance

Every error carries the plugin id. Activation failures add the
contribution name and reason; disposal failures add each failed
resource's `describe()` string; collisions name the staged plugin, the
taken name, and its current owner. `Display` renders the plugin id
first, so logs attribute without parsing.

## Hook classes

Contributions declare `Tool`, `Provider`, or `Hook(class)` with
`Permission` / `Advisory` / `Observer` classes carried as data for
provenance and future per-class failure semantics. v0 treats all hooks
as subscriptions for staging/disposal purposes; per-class dispatch
failure semantics stay in the protocol spec.
