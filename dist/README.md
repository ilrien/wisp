# Wisp local release packaging (EVE-43)

Build native + WASM artifacts on the local machine. Nothing here
touches the network (apart from the toolchain you already have and
the one-time fetch of the crates pinned by `Cargo.lock`) and nothing
publishes or uploads.

## Quick start

```sh
./dist/package.sh /tmp/wisp-dist        # debug profile (fast)
./dist/package.sh --release /tmp/wisp-dist
./dist/smoke.sh /tmp/wisp-dist
```

Packaging uses Python 3 to read Cargo build messages. Smoke uses
`tmux` to run both installed layouts through first connection, model
selection, and an approved edit at 44×16 and 80×24.

## Exit-gate acceptance matrix

`dist/acceptance.sh [--release] <work-dir>` is the operator-runnable
acceptance matrix for the four beta exit gates (`Install`, `Daily use`,
`Unattended use`, `Supported surface`). It builds the native archive
with `dist/package.sh`, extracts it, installs the source channel with
`dist/install-local.sh`, then runs the gate probes as suites from those
installed binaries using only offline loopback providers. It prints a
per-gate PASS/FAIL summary and writes `summary.md`, `results.tsv` and
per-suite logs under `<work-dir>/evidence`.

The same matrix is available as the manual `workflow_dispatch` action
`.github/workflows/acceptance.yml`. It needs the locked crates fetched
first, like the other gates, plus `tmux` and util-linux `script(1)`.
On Ubuntu 24.04 the workspace-sandbox probes also need unprivileged
user namespaces (`sudo sysctl -w
kernel.apparmor_restrict_unprivileged_userns=0`), the same preparation
the workspace gates use. Live and paid provider checks remain separate
and opt-in in `.github/workflows/live-provider.yml`; the acceptance
matrix refuses to run when `WISP_LIVE_TEST` is set.


Output:

- `wisp-<version>-<target>.tar.gz` — `bin/wisp` and its three companions
  (`wisp-fs`, `wisp-bash`, and `wisp-git`),
  `THIRD-PARTY-NOTICES`, `README`, `manifest.json`.
- `wisp-wasm-<version>.tar.gz` — `wisp-guest-fixture.wasm`,
  `plugin.wit`, notices, manifest. Platform-independent.
- `SHA256SUMS`, `THIRD-PARTY-NOTICES`.

The shipped binary is named `wisp` (built from the `cli`
crate). Its version probe is `wisp --version`.

## Reproducible builds

1. Pinned toolchain: `rust-toolchain.toml` (currently 1.97.1).
2. Locked dependencies: `Cargo.lock` pins the crates.io closure.
   Fetch it once per checkout with `cargo fetch --locked` and
   `cargo fetch --locked --manifest-path
   crates/wasmguestfixture/Cargo.toml`; builds run `cargo build
   --locked --offline`.
3. Deterministic tarballs: `--sort-name`, fixed owner/group,
   `--mtime` from `SOURCE_DATE_EPOCH` (default: `Cargo.lock`
   mtime).
4. Compare `manifest.json` (`cargo_lock_sha256`, toolchain,
   target) before trusting a rebuild.

## Install

Keep all four executables in the same directory. The coding loadout also
requires Git on `PATH` and `/bin/sh` for shell calls.

To install a verified native archive, extract it into a local directory,
put that directory's `bin` on `PATH`, and run `wisp plugin loadout` to
check the companion paths. Run bare `wisp` from your project to open the
terminal interface.

If Wisp cannot open a session, run `wisp doctor` from the project to check
the installation, config files, and writer locks offline.

To build and install the same executables directly from the checkout:

```sh
bash dist/install-local.sh "$HOME/.local/wisp"
export PATH="$HOME/.local/wisp/bin:$PATH"
wisp plugin loadout
```

The source installer uses Cargo with locked, offline resolution after
the pinned crates are fetched once per checkout. It defaults to the
release profile and accepts `--debug` for development.
The POSIX smoke test runs a loopback edit, shell verification, Git status,
and session resume from both installed layouts.

## Platforms

Only the build machine's target is validated (single-Linux-host
alpha). See `docs/design/release-artifacts-v0.md` for the
validation matrix and the rules for adding a platform.
