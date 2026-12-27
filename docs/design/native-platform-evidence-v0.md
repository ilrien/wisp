# Native platform evidence (RD-30)

This record captures native-host evidence from the manual
[`.github/workflows/native-platform.yml`](../../.github/workflows/native-platform.yml)
workflow. The workflow is `workflow_dispatch` only: it never runs on push,
pull requests, or inside the locked/offline workspace gates. Each job
provisions the pinned toolchain, fetches locked crates, and runs the host's
own packaging or runner commands; results below are from the run logs,
not from cross-compilation.

## Recorded runs (2026-12-27)

| Host / runner | Commit | Result | Package + install | Coding / terminal smoke | Provider + credential tests |
| --- | --- | --- | --- | --- | --- |
| Linux arm64 (`ubuntu-24.04-arm`) | 0429d873 (run 52057678765, job 160963169146) | PASS | `dist/package.sh` + `dist/smoke.sh`: target `aarch64-unknown-linux-gnu`, version 0.1.0, checksums, native + WASM archives, cargo-install channel, notices coverage (218 crates) | coding loopback journey, bare-wisp approval/cancel PTY check, terminal coding/recovery/resume, provider recovery/resume from both installed layouts, offline doctor, broken-companion diagnostics (`ALL SMOKE CHECKS PASSED`) | `config --test credentials` 22/22, `trust` 5/5, `provider` 126/126 (unit 28, cost 5, http 10, matrix 56, provider 27; doc-tests 0), `cli --test auth` 13/13, `oauth` 4/4 passed |
| macOS arm64 (`macos-15`, arm64 image) | 0429d873 (run 52057678765, job 160963169382) | PASS | `dist/runners/macos.sh`: target `aarch64-apple-darwin`, version 0.1.0; `dist/package.sh` + `dist/smoke.sh` checksum, native + WASM archives, cargo-install channel, and notices coverage (218 crates) steps pass | same smoke journeys from both installed layouts incl. PTY approval/cancel, terminal coding/recovery/resume, and provider recovery; offline doctor and broken-companion diagnostics; `ALL SMOKE CHECKS PASSED`, `MACOS RUNNER PASS` | same suites passed: `credentials` 22/22, `trust` 5/5, `provider` 126/126 (unit 28, cost 5, http 10, matrix 56, provider 27; doc-tests 0), `auth` 13/13, `oauth` 4/4 |
| Windows x64 (`windows-2025`, host `x86_64-pc-windows-msvc`) | 0429d873 (run 52057678765, job 160963169400) | PASS (native build/tests; terminal smoke gap) | `dist/runners/windows.ps1`: `cargo build -p cli`, `wisp.exe --version` (`wisp 0.1.0`), cargo-install version match (`WINDOWS RUNNER PASS`) | not run: no Windows PTY/tmux smoke path in `dist/smoke.sh` | `config --test credentials` 21/21 (Unix-only mode assertions cfg-gated out), `trust` 5/5, `provider` 126/126 (unit 28, cost 5, http 10, matrix 56, provider 27; doc-tests 0), `cli --test auth` 13/13, `oauth` 4/4 passed |

An earlier 2026-12-24 run on `025d1287` (run `51633207081`) recorded Linux
arm64 and Windows x64 passing, with macOS arm64 blocked on GitHub
`macos-15` runner availability. The 2026-12-27 rows above supersede those
results; the workflow logs, not this prose, remain the evidence source.

## Run history and blockers fixed (2026-12-27)

- Run `52041374337` on `19879dfb`: Linux arm64 and Windows x64 passed;
  macOS arm64 failed in the guest WASM build because rustup attempted
  on-demand `rust-src` component downloads mid-build (the `proc-macro2`
  build script triggered toolchain auto-install) and the concurrent
  download failed (`component download failed for rust-src`). Fixed in
  `b126f43f` by provisioning `rust-src` explicitly in the Linux arm64 and
  macOS arm64 toolchain setup.
- Run `52044704658` on `b126f43f`: macOS arm64 failed the first coding
  turn (`wisp exec: tool execution failed or was refused`). The runner
  temp root lives under `/var`, a symlink to `/private/var`; absolute paths
  through symlinked ancestors were rejected by the `fs` containment check.
  Fixed in `1db94bfb` (resolve symlinked ancestors before containment, with
  a regression test).
- Run `52048678803` on `1db94bfb`: macOS arm64 failed the `/recover`
  listing assertion (`call-edit-1  note.txt` missing) because the
  edit-recovery probe recorded the unresolved path through `/var`. Fixed in
  `c64c2de5` (normalize recovery paths through symlinked ancestors, with a
  Unix regression test).
- Run `52052249488` on `c64c2de5`: macOS arm64 passed the full package and
  smoke (`MACOS RUNNER PASS`), then failed one provider matrix test that
  bound `127.0.0.2` (`mock binds loopback: Os { code: 49, kind:
  AddrNotAvailable }`). Fixed in `0429d873` by exercising trusted-certificate
  wrong-name refusal with a self-signed `localhost`-only SAN fixture that
  binds only loopback; the provider matrix passes on all three hosts.
- Runner availability: macOS `macos-15` jobs in runs `52046965547`,
  `52050567848`, and `52053992700` sat queued for roughly 15 minutes with no
  runner assigned and were cancelled. Other macOS jobs in this session
  (including `52057678765`) were assigned within minutes and ran.
- Intermittent macOS flake: run `52055618102` on `0429d873` failed the
  coding-fixture review step once with `provider transport: Connection reset
  by peer (os error 54)`; the same commit passed the full smoke and all
  tests in run `52057678765`. Not root-caused; treated as a loopback
  transport flake, not a deterministic failure.

## What each platform actually proves

- **Linux arm64** has full packaged evidence on the current head:
  `uname -m` is `aarch64`, `dist/package.sh` produced the native
  `aarch64-unknown-linux-gnu` archive and WASM bundle, and `dist/smoke.sh`
  ran the loopback coding journey, approval/cancel PTY journey, terminal
  coding/recovery/resume, provider recovery/resume and offline doctor from
  both the extracted archive and the cargo-install layout. The
  provider/credential test step also runs on that runner. This satisfies
  the Linux ARM64 evidence requirement before adding an ARM64 support claim.
- **Windows x64** proves the CLI builds, runs `--version`, and installs
  through `cargo install`; the credential, trust, provider, auth, and oauth
  suites pass natively. It does not prove fullscreen TUI behavior,
  PTY/terminal restoration, or cancellation through the terminal, because
  the shipped smoke scripts require Bash, GNU tooling and tmux. Windows PTY
  support remains an explicit gap, not a claimed feature, and Windows
  owner-only ACL storage is unverified and not claimed.
- **macOS arm64** proves the full package/smoke path and targeted test
  suites on GitHub's `macos-15` arm64 image (`dist/runners/macos.sh` with
  GNU coreutils, GNU tar and tmux installed by the workflow and resolved by
  `dist/gnu-tools.sh`): native `aarch64-apple-darwin` archive and WASM
  bundle, both installed layouts through the coding and terminal smoke
  journeys, and provider/credential/auth/oauth tests. `x86_64-apple-darwin`
  has no native run; macOS remains outside the single validated release
  target stamped by `package.sh`.

## Owner-only storage behavior

- **Linux / macOS (Unix):** `credentials.env` is created `0600` at open
  time and re-checked on every load; group/world-accessible files,
  non-regular entries (directories, symlinks, sockets) and oversize files
  are refused. `config --test credentials` asserts the `0600` mode and
  refusal paths; it passed 22/22 on both Linux arm64 and macOS arm64 in
  run `52057678765`, and in the offline gates.
- **Windows:** there are no POSIX mode bits to enforce. The store still
  writes atomically and refuses malformed/oversize/non-regular paths, but
  the `0600` gate is not enforced on Windows (`check_permissions` is a
  no-op off Unix); Windows ACL-based owner-only storage is unverified
  and not claimed. The Windows native run's credential tests pass 21/21
  with Unix-only mode assertions cfg-gated out.

## Terminal and cancellation evidence

- Linux arm64 and macOS arm64 package smoke run the PTY fixtures
  `bare_wisp_asks_again_for_a_changed_shell_command` (approval/cancel),
  `bare_wisp_connects_a_fresh_profile_and_approves_a_model_edit`
  (terminal coding, recovery, resume) and
  `bare_wisp_recovers_from_provider_failures_without_losing_the_draft`
  (provider recovery) through tmux using the installed binaries, alongside
  the loopback coding journey, offline doctor and broken-companion checks.
- Windows has no tmux/Bash smoke in this repository's shipped scripts;
  terminal and PTY cancellation are not claimed for Windows. Headless
  cancellation and journal finalization are covered by offline tests on
  Linux, not by this native workflow.
- Paid/live provider flows remain opt-in in
  `.github/workflows/live-provider.yml` and are not exercised here;
  quiet-host responsiveness measurement remains a separate track.

## Reproduce

```sh
gh workflow run native-platform.yml --repo ilrien/wisp --ref main
gh run view --repo ilrien/wisp --job <linux-arm64-job-id> --log
```

Local operators can run the same scripts directly on the matching host:
`dist/package.sh` + `dist/smoke.sh` on Linux, `dist/runners/macos.sh` on
Apple silicon macOS, and `dist/runners/windows.ps1` on x64 Windows.

See also: [provider support matrix](provider-support-matrix-v0.md),
[release artifacts](release-artifacts-v0.md), and
[runner matrix](../../dist/runners/matrix.md).
