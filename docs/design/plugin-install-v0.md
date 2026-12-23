# Local plugin installation lifecycle v0 (`install`)

## Scope

`install` owns the on-disk lifecycle of first/subprocess
plugins under one operator-chosen `<plugins_dir>`: install from
explicitly requested local paths, SHA-256 checksums,
enable/disable/remove, install locking, and atomic rollback. No
registry service, no network distribution, no remote git fetch, and
no version resolution: the operator materializes any checkout or
bundle before invoking the installer.

## Non-goals

- Distribution checksums and upgrade channels live at EVE-43/44;
  v0 checks tamper-evidence *of the copy* (source → staging →
  current), not provenance of the source itself.
- WASM guests (EVE-41/42) and declarative UI/commands (EVE-35/45).
- Touching `config` trust snapshots: install state
  (`installed` + `enabled`) is on-disk fact; config
  `plugins.allow` stays the operator-trust layer. Effective
  availability = installed + enabled + config-allowed. The installer
  never edits config. The host startup bridge and transactional
  ABI-v0 activation contract are specified in
  `docs/design/pi-command-platform-v0.md`.

## Layout (all under `<plugins_dir>`)

```text
<plugins_dir>/
  .install.lock            # exclusive install lock (fail-fast)
  <name>/                  # current install: wisp-plugin.json + files
  .staging/<name>.<pid>/   # in-progress copy + install.intent
  .staging/.cargobuild-<name>.<pid>/   # cargo build scratch
  .staging/.preextract-<name>.<pid>/   # prebuilt extraction scratch
  .staging/.tarball-<name>.<pid>       # staged tarball copy
  .staging/.owner-<scratch>            # that scratch's owner lock
  .backup/<name>/          # previous current, retained for rollback
  .pins/                   # version pins
  enabled                  # newline names, atomic replace, fsync
```

Only the installer writes here. Foreign files are ignored, never
scanned (the EVE-22 ledger lesson: refuse foreign files, don't
interpret them).

## Manifest (`wisp-plugin.json`, in source root and installed copy)

Parsed with the `provider` bounded JSON reader (no serde,
the fs/shell/git precedent). Shape:

```json
{
  "name": "my-tool",
  "version": "0.1.0",
  "entry": "bin/my-tool",
  "files": [{"path": "bin/my-tool", "sha256": "<hex>"}],
  "build": {"script": "make plugin", "approved": false}
}
```

- `name`: `PluginId` rules (shared validator).
- `entry`: relative path, `Component::Normal` segments only, no
  `..`, no absolute, must be in `files`.
- `files[].path`: same lexical rules; `sha256` is 64 lowercase
  hex of the source file bytes. Both sites are the *same* gate, and
  they are separate checks, so they are tested separately: a manifest
  naming `../outside/sentinel`, `a/../b`, `a//b`, `bin/`, `/abs`,
  `a/./b`, `..`, `.` or an empty path is refused with a typed
  `Manifest` reason (`bad file path`, or `bad "entry" path` for a
  traversing entry), a path of exactly `MAX_PATH_BYTES` installs and
  one byte more is refused, and the outside file a traversing path
  names is never touched
  (`manifest_entry_and_file_paths_are_lexical_normal_and_length_bounded`).
  The only earlier coverage was a five-line unit test on the *private*
  helper — which never reached a manifest, never touched the length
  bound, and missed exactly the empty-segment shapes (`//`, leading or
  trailing `/`) that `Path::components` silently normalizes away. The
  integration suite covered the *plugin name* only, so a gate that
  stopped being consulted for `files[].path` would have shipped green.
- `build` is optional. `approved:false` (or absent) means the
  script MUST NOT run. The installer never flips it; only an
  explicit `approve_build(name)` operator call does.

## Operations (all take `&mut Installer`; single-threaded, no races)

- `install_local(name, source_dir, opts)` — copy `files` from an
  absolute existing `source_dir` into staging, hashing each copy.
- Remote git installation is disabled. `install_git(...)` returns a
  visible `Manifest` error naming the plugin and directs the caller
  to `install_local` with an already-materialized checkout. The CLI
  exposes no `--git-commit` or `--git-bin` path.
- `approve_build(name)` — records operator approval for the
  installed manifest's build script; runs it via `wisp-bash`
  (`/bin/sh`, timeout, group kill) with output capped; failure
  is an error, never silent. Without approval the install
  completes but the plugin is inert until approval+build.
- `enable(name)` / `disable(name)` — edit `enabled` atomically
  (temp + rename + dir fsync). Enabling requires installed +
  (no unapproved build script). Idempotent: enabling an enabled
  plugin is `Ok(Already)`. The `wisp plugin enable` CLI additionally
  checks the user allowlist before changing state; the installer
  library does not rewrite or infer that permission.
- `remove(name)` — idempotent: absent plugin is
  `Ok(Removed{absent:true})`. Removes current + enabled entry;
  never touches `.backup` of another op. Removing an enabled
  plugin disables first, atomically.
- `status(name)` / `list()` — read-only views for hosts.

`opts`: `{ replace: bool }`. Name collision with different
content and `replace:false` → `Conflict` naming both versions.
`replace:true` is the explicit operator override.

## Atomicity: stage → verify → commit

1. **Stage**: create `.staging/<name>.<pid>/`, write
   `install.intent` (`{name, version}`) + fsync file and
   staging dir. Copy + hash every manifest file (streaming
   reads, 8 KiB chunks; files larger than `MAX_FILE_BYTES`
   (8 MiB) refused before copy). "Before copy" is the source-side
   check, and it is load-bearing rather than decorative: with it
   removed the oversize file is not merely refused later, it
   **installs**
   (`oversize_files_manifests_and_file_counts_are_refused_before_any_copy`,
   which also measures the accepted side of both byte caps — a file of
   exactly 8 MiB lands whole, and a manifest of exactly 64 KiB
   installs).
2. **Verify**: re-hash staged files against the manifest;
   any mismatch → abort (staging removed), `ChecksumMismatch`
   naming the path (`checksum_mismatch_aborts_and_keeps_old_tree`).
3. **Commit**: first the retained backup is superseded (exactly
   one generation survives), immediately before
   `rename <name> → .backup/<name>` — after pin/idempotence/
   conflict checks and staged verification have all passed, so a
   refused or failed install never destroys rollback material
   (`refused_installs_keep_the_retained_backup_for_rollback`).
   Then `rename staging → <name>`, fsync parent, drop the backup
   unless this call keeps it (upgrades do). **There is no commit
   marker.**
   *This corrects an earlier draft of this document*, which described
   writing one and said a failure "leaves `.backup/<name>` + no commit
   marker": the implementation has no such marker, and recovery keys
   on whether the current tree parses, not on a marker file.

**Crash recovery** (`Installer::open` runs it): staging dirs
with an intent but no commit marker are discarded; a `.backup` is
renamed back over current **only when the current tree is missing or
unparseable** — if the current tree parses, a parseable backup is
**retained** as the newest rollback material and survives `open`,
so `rollback()` works in later processes; a backup whose manifest
does not even parse beside a valid current is dropped as junk.
Every
recovery is reported (`Recovered{discarded, restored}`), never
silent. **Which tree an interrupted install resolves to depends on
which of the two commit windows the crash fell in**, and both are
pinned (`a_crash_in_each_commit_window_resolves_the_way_its_state_implies`):
before the staging rename lands, the previous working tree is
restored; after it lands, the new tree — fully verified, and renamed
into place — survives; the parked old tree is preserved (one
generation) for a later rollback. *This corrects
an earlier draft*, which said an interrupted installation "always
resolves to the previous working tree or a clean absent": that holds
for the first window only, and rolling back a landed install in the
second would discard a verified tree. The interrupted-install path
itself is `interrupted_install_resolves_to_old_tree` (a failure hook
after N files, then reopen with the old version intact and staging
gone), and the sweep's own reporting is
`recovery_sweep_reports_every_leftover`.

**Locking**: `.install.lock` via `try_lock_exclusive` (the
kernel-mutex doctrine). Contention fails fast with
`Locked{holder}` (PID/boot diagnostics only) — no waiting, no
deadlines (`lock_contention_fails_fast`). The lock is held for
stage+verify+commit only;
`status`/`list` never lock.

## Build scripts: approval is the boundary, never sandbox

- Manifest-declared `build.script` runs ONLY after explicit
  `approve_build(name)`; install/enable/remove never execute
  anything. No ambient lifecycle scripts exist: files named
  `postinstall`, hooks, or dot-scripts are inert data (copied
  + hashed like any file, never scanned for executability).
- Execution reuses `wisp-bash::run_command` (absolute
  `/bin/sh -c`, `DEFAULT_TIMEOUT`, group kill, capped output).
  The script runs with cwd = installed dir, inherited env.
- `enable` refuses `BuildPending` (script declared, no
  approval yet) with an actionable error; after approval +
  successful build the manifest on disk records
  `build.approved=true` + `build.ran=true` (atomic rewrite +
  fsync) so the state survives reopen.

## Errors (`InstallError`)

`Io`, `Locked{holder}`, `Conflict{name, detail}`,
`ChecksumMismatch{name, path}`, `Manifest{name, reason}`,
`UnknownPlugin{name}`, `BuildPending{name}`, `BuildDenied{name}`
(script changed after approval → approval voided, re-approval required),
`BuildFailed{name, head}`, `TooLarge{name, path}`,
`StagingBusy{name}` (a staging directory for this pid is still
in use, or a backup exists whose current tree `Installer::open`
has not restored: installing never starts over recovery
material; a retained backup beside a valid current is superseded,
never refused), `PinViolation{name, want, got}`, `DowngradeDenied{name, current, new}`,
`RollbackUnavailable{name}`, `Archive{name, reason}`, `Cargo{name, head}`.
Every variant names the plugin and the decisive fact; command output
is retained only as token-cleaned heads.

## Limits

`MAX_FILE_BYTES = 8 MiB`, `MAX_FILES = 1024`,
`MAX_MANIFEST_BYTES = 64 KiB`, `MAX_PATH_BYTES = 1024`.
Build output capped by `wisp-bash` (`MAX_OUTPUT_BYTES`).

**`MAX_FILES` is not the bound an author actually meets.** A 64-hex
`sha256` per entry puts a manifest naming 1024 files past
`MAX_MANIFEST_BYTES`, so from a source manifest the byte cap always
refuses first and the count check is unreachable: a manifest that fits
64 KiB names fewer files than 1024
(`oversize_files_manifests_and_file_counts_are_refused_before_any_copy`
measures that reachable count instead of asserting the theoretical
1024, and confirms the extra file is refused by the *byte* cap).

## Tests (local fixtures only, no network)

- interrupted install (failure hook → reopen → old tree intact)
- name/version conflict (`replace:false` errors, `:true` swaps)
- idempotent remove (absent → `Ok`, enabled → disabled+gone)
- build approval (no marker after install/enable-refused;
  approve → marker; tampered script after approval →
  `BuildDenied`)
- no ambient scripts (decoy `postinstall.sh` copied, never run)
- remote git installation is visibly refused without spawning git
- lock contention (second `Installer` on same dir → `Locked`)
- recovery sweep (orphan staging discarded, backup restored,
  reported)
