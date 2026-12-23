# EVE-15 validation — transactional plugin registration

## Spec

`docs/design/transactional-registration-v0.md`: staged (validated,
inert) vs committed state, in-order activation with reverse-order
rollback, commit only after all activations succeed collision-free,
unregister removes contributions before disposing, every error carries
the plugin id first, hook classes as provenance data, and the
fake-handle process model (real supervision is EVE-16; no real
processes here).

## Implementation

- `crates/pluginapi/src/registry.rs` (new): `ContributionKind`
  (Tool/Provider/Hook class), `PluginManifest`, `Disposable` seam
  (`describe` + consuming `dispose`), `Activator`, `StagedPlugin`,
  `Registry::stage/activate/unregister` with tool/provider/hook owner
  indexes, and `RegistryError` with seven provenanced variants.
- `crates/pluginapi/Cargo.toml`: path dependency on `wisp-core`
  for canonical `PluginId` (lockfile regenerated, `--locked` clean).
- `crates/pluginapi/src/lib.rs`: `pub mod registry`.

## Transaction matrix (each proven by a disposer-log regression)

- Happy path: commit resolves all three owner indexes; unregister
  disposes strictly reverse (h1, pr1, t1) and resolves nothing.
- Partial activation: second activator fails → typed error naming
  plugin + contribution + reason; staged resource disposed, third
  activator never ran, no ghosts, earlier plugin intact.
- Disposal failure: contributions still removed (no ghosts), every
  disposer ran exactly once in reverse, one error aggregates the failed
  resource provenance; second unregister is `UnknownPlugin`.
- Name collision: staged resources disposed reverse, owner keeps the
  name, failed plugin unregistered.
- Re-registration (round-2 reviewer find): activating an
  already-registered id is refused with provenanced `AlreadyRegistered`
  (staged resources disposed reverse, prior entry untouched);
  unregister-then-register works.
- Shape refusal: duplicates, malformed names, and arity mismatch all
  refuse before any activator runs (ran-flag proves it).
- Child handles: started fakes killed in reverse order (102, 101) on
  failed activation — none leak, none resolve.

135 workspace tests pass (128 pre-existing + 7 new registry), 0 fail.
Evidence: `docs/design/reviews/eve15-evidence/{gates.log,gates-traced.log,sha256.txt}`.
