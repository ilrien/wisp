# Local release artifact pipelines (EVE-43)

Local-only packaging supplies a native coding loadout and a WASM component bundle,
with checksums, dependency/license notices, and reproducible
instructions. **No publishing, no uploads** — artifacts stay on the
build machine. `cargo install` remains a supported channel.

## Channels

1. **Native tarball** (`dist/package.sh`): `cargo build --locked
   --offline` of the four first-party executables, packed as
   `wisp-<version>-<target>.tar.gz` with `wisp`, `wisp-fs`, `wisp-bash`,
   and `wisp-git` under `bin/`,
   `THIRD-PARTY-NOTICES`, `README`, and a `manifest.json`
   recording version, target triple, toolchain, and source state.
2. **WASM bundle** (same script): the componentized guest fixture
   (`wisp-guest-fixture.wasm`, built by `pluginwasm`'s build
   script) plus `plugin.wit`, packed as
   `wisp-wasm-<version>.tar.gz`. The component is
   platform-independent; one bundle serves all targets.
3. **Source install** uses `bash dist/install-local.sh <install-root>`
   to run locked, offline Cargo installs of the four packages into one
   `bin` directory. The coding loadout uses host Git and `/bin/sh`.

## Integrity

- Every bundle ships a `SHA256SUMS` file; `dist/smoke.sh`
  re-verifies with `sha256sum -c` before running anything.
- `manifest.json` pins what the checksums cannot: package
  version, `rustc` host triple, toolchain channel, and the
  `Cargo.lock` hash. Rebuilds compare manifests first.

## Notices

License metadata lives in the workspace (`publish = false`, and every
member inherits `license = "MIT"` from the root manifest, a
fact the license gate refuses to let a member drop), so `dist/notices.sh` generates
`THIRD-PARTY-NOTICES` from the cached crates.io `.crate` archives
pinned by `Cargo.lock` plus the guest fixture lockfile (`name`,
`version`, `license`) — fully offline once fetched, deterministic
(sorted, pinned to the lockfile closure). Wisp's own crates are
listed separately as workspace sources. Any pinned crate missing
its archive or `license` field fails the script loudly instead of
shipping a silent gap.

## Reproducibility

- Pinned toolchain (`rust-toolchain.toml`, currently 1.97.1),
  crates pinned by `Cargo.lock` and fetched from crates.io once
  (`cargo fetch --locked` plus the guest fixture lockfile), then
  `--locked --offline` builds.
- Tarballs are deterministic: `tar --sort-name
  --mtime="@$SOURCE_DATE_EPOCH"` (default epoch = `Cargo.lock`
  mtime), fixed owner/group. `dist/README.md` holds the
  step-by-step instructions.
- Debug profile is the test default (fast); `--release` is the
  human channel. Both profiles produce the same layout.

## Platform validation matrix

Single-Linux-host alpha stance: `package.sh` keeps a single
`VALIDATED_TARGET` (`x86_64-unknown-linux-gnu`) and stamps
`validated: true` only on that triple. Native-host runs from the
manual [native platform evidence](native-platform-evidence-v0.md)
workflow are recorded below and do not change the manifest stamp.

| Target | Status |
|---|---|
| `x86_64-unknown-linux-gnu` | Smoke-tested (`cli/tests/package.rs` + `dist/smoke.sh`) |
| `aarch64-unknown-linux-gnu` | Native package + smoke (incl. PTY approval/cancel, terminal coding/recovery/resume, provider recovery) + provider/credential/auth/oauth tests passed on `ubuntu-24.04-arm` (run 52057678765, commit 0429d873, job 160963169146); manifest still stamps `validated: false` under the single-target stance |
| `x86_64-apple-darwin` / `aarch64-apple-darwin` | Native runner script and targeted tests passed on `macos-15` arm64 (run 52057678765, commit 0429d873, job 160963169382): `MACOS RUNNER PASS`, package + smoke from both installed layouts and provider/credential/auth/oauth tests; `x86_64-apple-darwin` has no native run; manifest still stamps `validated: false`; not validated as a release target |
| `x86_64-pc-windows-msvc` | Native evidence on `windows-2025` (run 52057678765, commit 0429d873, job 160963169400): build, `--version`, cargo-install check, and credential/trust/provider/auth/oauth tests passed (credentials 21/21 with Unix-mode assertions cfg-gated, trust 5/5, provider 126/126, auth 13/13, oauth 4/4); no terminal/PTY smoke path because scripts assume POSIX (`tar`, `sha256sum`), and owner-only ACL is unverified and not claimed; not validated |

`package.sh` records the actual host triple in `manifest.json`
and refuses to stamp any other triple as validated. Native evidence
records what each host actually ran; adding a validated release target
means extending the validated-target scope after the same smoke runs
and passes there.

**What the gate proves, and what it cannot.** The smoke reads the
manifest back out of the shipped tarball (the staging copy is removed
by the script's EXIT trap, so the tarball is the artifact an operator
receives) and requires the stamped `target` to be the host triple this
run actually saw — a manifest naming a different triple fails the gate
(`packaged_artifacts_smoke`, whose manifest reader is `Manifest::parse`). The `validated` flag is checked for
*agreement* with that triple, not for being computed: this gate only
runs on the one host where the two are indistinguishable, so a
hardcoded `true` would look identical to a computed one here. Proving
the computation needs a `rustc` shim on `PATH` reporting a foreign
triple, which costs a full package build inside the workspace's
heaviest fixture; it is the named next step, not a claim this gate
makes.

## Smoke contract (`dist/smoke.sh` + `cli/tests/package.rs`)

1. `SHA256SUMS -c` passes for both bundles.
2. Extracted `bin/wisp --version` prints the packaged version.
3. The bundled `.wasm` starts with the component preamble
   (`\0asm` + component version bytes).
4. `THIRD-PARTY-NOTICES` is non-empty and covers the locked
   registry closure count.
5. `bash dist/install-local.sh --debug <tmp>` succeeds and the
   installed `wisp --version` matches.
   The same loopback coding test runs from each installed layout,
   verifies an edit through the shell and Git, and checks journal resume.
6. The fixture uses only loopback. Scripts never fetch, upload, or publish.
7. The package reads the selected output directory from Cargo's
   build-script event. A fixture plants a stale component elsewhere and
   verifies that the archive contains the selected component and leaves
   the stale file in place.

The two fixtures in `crates/cli/tests/package.rs` serialize against
each other on one lock because both drive `dist/package.sh` against the
shared `target/` tree. **The smoke re-enters cargo**: `package.sh` runs
`cargo build --locked --offline`, so it contends for the same target
lock the suite that invoked it is holding. It is therefore the heaviest
gate in the workspace, and a transient failure here is an environment
symptom until proven otherwise — not a contract breach, and not a reason
to relax what it checks
(`packaged_artifacts_smoke`).

## Non-goals

Registry publication, installers, auto-update, code signing,
and multi-platform CI. Those need runners and signing
infrastructure this goal explicitly does not build.
