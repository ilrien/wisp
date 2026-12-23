# Cargo plugins: manifest bridge + store CLI (v0)

## Scope

A cargo project declares its plugin identity in
`[package.metadata.wisp]`; Wisp derives a hashed `wisp-plugin.json`
from it, then installs through the unchanged `install` flows
(local or cargo-built). No registry, no resolution, no network:
every source stays operator-named and explicit.

## Metadata schema

```toml
[package.metadata.wisp]
entry = "run.sh"          # file flow: must be listed in `files`
binary = "my-plugin"      # cargo flow: built, never listed
files = ["run.sh", "README.md"]
```

`name`/`version` default to the `[package]` values. `entry`
defaults to `bin/<binary>` in cargo flow and is required otherwise.
`files` defaults to `[entry]` (file flow) or `["Cargo.toml"]`
(cargo flow). Only a strict TOML subset is recognized (strings,
string arrays, `#` comments, dotted sections); anything else is
refused, never guessed.

Derivation (`install::materialize_cargo_manifest`):

- Missing manifest → derive and write beside `Cargo.toml`.
- `Cargo.toml` newer than the manifest → the derivation is stale,
  regenerate (version bumps flow into `update`).
- Manifest newer → hand-maintained; used as-is, never overwritten.
- **No `[package.metadata.wisp]` section is not automatically
  hand-maintained.** It is only used as-is when an `wisp-plugin.json`
  already sits beside `Cargo.toml`; with nothing to derive from and
  no manifest present, the call fails
  (`Cargo.toml has no [package.metadata.wisp]`) rather than inventing
  an identity. Pinned by
  `missing_metadata_section_is_only_used_as_is_when_a_manifest_exists`.

## Store CLI

```sh
wisp plugin add <source> --name <n> [plugins-dir] [--replace]
wisp plugin add --cargo <project-dir> --name <n> [plugins-dir] [--replace] [--cargo-bin <path>]
wisp plugin add --bundle <file> --sha256 <hex> --name <n> [plugins-dir] [--replace]
wisp plugin list [plugins-dir]
wisp plugin update <name> <source> [plugins-dir]
wisp plugin update <name> --cargo <project-dir> [plugins-dir] [--cargo-bin <path>]
wisp plugin remove <name> [plugins-dir]
wisp plugin approve-build <name> [plugins-dir]
wisp plugin enable|disable <name> [plugins-dir]
```

The store defaults to `./.wisp-plugins` (explicit, session-local;
no HOME writes without a path). A bare `cargo` name resolves
through PATH explicitly at the CLI; the installer only accepts an
absolute binary. Fresh installs are disabled until `enable`.
Remote git installation is intentionally absent: materialize the
checkout locally, then use the ordinary local-source flow.

## Non-goals

- Hosted indexes, version resolution, lockfile-mediated upgrades.
- Building non-Rust projects (the `build` manifest section covers
  approved script builds; see `plugin-install-v0`).
- Touching `config` trust snapshots: install state stays
  on-disk fact, `plugins.allow` stays the operator-trust layer.
