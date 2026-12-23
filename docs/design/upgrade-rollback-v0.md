# Distribution upgrade and rollback (EVE-44)

Staged upgrades with atomic swap, version ordering and pinning,
explicit rollback, and a lifecycle-script policy — all local, no
registry, no publication. Built on the EVE-33 stage → verify →
commit core (`docs/design/plugin-install-v0.md`).

## Upgrade semantics

`upgrade_local / upgrade_prebuilt / upgrade_cargo` share one
gate, then funnel into the existing staged path with
`replace: true`:

1. The plugin must already be installed, else `UnknownPlugin`
   (upgrade is not install).
2. The new version must parse as `X.Y.Z` integers and compare
   greater than the current version, else `DowngradeDenied` (or
   `Manifest` for unorderable versions). Equal versions report
   `AlreadyCurrent`. Explicit downgrades pass
   `allow_downgrade: true` — the rollback path uses it, never the
   default.
3. A pin file (`.pins/<name>`, exact version string) refuses any
   other version with `PinViolation`. Pins are operator-written
   via `pin` / removed via `unpin`; every install and upgrade
   honors them (`pin_flow`).
4. The staged tree is verified (checksums re-hashed from staged
   bytes) and committed by atomic rename; the previous tree is
   **retained** in `.backup/` (installs drop it, upgrades keep
   it) so `rollback` has something to restore.

Outcome is `Upgraded { old_version, version }`. The gate itself is
`downgrade_policy` (ordering, equal versions, explicit
`allow_downgrade`), and a name that already exists without
`replace: true` is refused rather than silently replaced
(`conflict_requires_explicit_replace`).

## Rollback

`rollback(name)` needs a retained backup, else
`RollbackUnavailable`. Under the install lock it swaps the
current tree and the backup, fsyncs, and reports
`RolledBack { version }`. The `enabled` set is untouched by the
swap, and the backup manifest carries its own approval state —
so rolling back a build-script plugin restores the old
approved+ran record and `enable` works immediately. A second
rollback toggles back (documented, fixture-pinned); there is
exactly one generation of backup, never a history.

**A rollback is a one-shot token, and that has an operator-visible
consequence.** The tree a rollback toggled *away* from is unreachable
afterwards: there is exactly one generation of backup, and a second
upgrade's backup is the *immediately previous* tree. A retained backup
does NOT block the next install — the store keeps the newest parseable
backup beside a valid current so `rollback()` works in a later
process, and an upgrade supersedes that backup at the commit point
rather than being refused
(`a_rollback_arms_a_toggle_and_the_next_upgrade_supersedes_the_stale_backup`
— the upgrade succeeds, the reopen reports no sweep, and the later
rollback lands on 1.0.0 rather than the older 2.0.0 a stack would have
kept). The plain toggle path is
`rollback_flow`.

## Failure preservation

Every failure below leaves the previous installed tree,
its manifest, and its enabled state byte-identical:

- **Checksum mismatch** (staged re-hash or tarball hash):
  staging is removed, backup untouched
  (`checksum_mismatch_preserves_previous`).
- **Incompatible version** (unsupported `manifest_version`,
  unorderable version, downgrade): refused before staging
  (`incompatible_version_preserves_previous`, with the
  `manifest_version` matrix in `manifest_version_matrix`).
- **Interrupted upgrade** (`fail_after_files` hook standing in
  for a crash): intent-marked staging plus a parked backup are
  swept by the next `open` — backup restored, staging
  discarded, all reported in `RecoveryReport`
  (`interrupted_upgrade_preserves_previous`, and
  `recovery_sweep_reports_every_leftover` for what the sweep
  reports).
- **Uninstall**: removes the tree and scrubs the enabled entry;
  other plugins are untouched, and the same source reinstalls
  cleanly afterward (`idempotent_remove_disables_first` removes
  before uninstalling so a second remove is a no-op).

## Lifecycle-script policy

1. Lifecycle scripts (manifest `build.script`, cargo builds)
   run only through explicit operator calls: `approve_build`
   for declared scripts, `install_cargo / upgrade_cargo` for
   cargo builds (the call itself is the approval, recorded with
   the exact command hash).
2. Approval is per (version, script hash). Upgrades void it:
   the new manifest starts unapproved and `enable` refuses with
   `BuildPending` until re-approval
   (`build_script_needs_explicit_approval`,
   `a_noisy_build_never_becomes_approved`).
3. Rollback restores the old manifest verbatim, approval
   included — no re-approval after rolling back
   (`lifecycle_policy_across_upgrade_and_rollback`).
4. `remove` never executes anything. Nothing else in a plugin
   tree ever executes: postinstall decoys and dotfiles ride
   along as inert hashed data or not at all
   (`ambient_lifecycle_scripts_never_run`).

## Packaging workflows (all local)

- **Prebuilt** (`install_prebuilt / upgrade_prebuilt`): a local
  `.tar.gz` holding `wisp-plugin.json` plus files, gated by an
  expected sha256 of the tarball itself, extracted with an
  operator-supplied absolute `tar` binary. Entries
  are listed first and validated through the same relative-path
  gate; only manifest-named files are staged.
- **Cargo** (`install_cargo / upgrade_cargo`): a local cargo
  project dir with `wisp-plugin.json` (carrying a `"cargo":
  {"binary": "<name>"}` field) plus sources. The project is
  copied to scratch, built there with `cargo build --offline`
  (plus `--locked` when the project carries a lockfile) via an
  operator-supplied absolute cargo binary, and the built binary
  is staged at the manifest `entry` (`bin/<name>`). The exact
  build command is recorded approved+ran, so `enable` works
  immediately. No network: `--offline` always.
- **Script (JS/Python)**: plain files via `install_local` — no
  build step, no approval gate, `enable` immediate. Supported
  and fixture-proven (node + python3 entries); the manifest
  `entry` is data until a host executes it.

## Non-goals

Registries, publication, multi-generation history, and
cross-machine distribution. Unavailable platforms stay
explicit per the EVE-43 matrix.
