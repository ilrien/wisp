# Operator guide — beta smoke runners (EVE-71)

Local-only beta: each platform is validated by running its runner
on that hardware. Nothing here uploads, publishes, or needs the
network beyond the toolchain you already have.

## Linux x86_64 (validated here)

Prerequisites are Rust 1.97.1, Git, and this checkout.

```sh
bash dist/runners/linux.sh /tmp/wisp71-runner
# expected tail: LINUX RUNNER PASS
```

The runner builds debug and release packages and runs `dist/smoke.sh`
on each. The smoke tests a coding session from the extracted archive
and from a debug source install. See the matrix for recorded results.

## macOS aarch64 (validated on `macos-15` arm64 runner)

Recorded native evidence: run `52057678765` (commit `0429d873`, 2026-12-27) passed `dist/runners/macos.sh` with `MACOS RUNNER PASS` plus the targeted provider/credential tests; see `dist/runners/matrix.md` and `docs/design/native-platform-evidence-v0.md`. Local operator instructions follow.

Prerequisites: Xcode CLT (`xcode-select --install`), rust 1.97.1
(`rustup toolchain install 1.97.1`), GNU coreutils (`sha256sum`,
GNU `stat`, and GNU `tar`; install with Homebrew if needed — Homebrew
installs them as `gsha256sum`, `gstat` and `gtar`, and
`dist/gnu-tools.sh` resolves those names for the packaging scripts),
and this checkout on an Apple-silicon Mac.

```sh
bash dist/runners/macos.sh /tmp/wisp71-runner
# expected tail: MACOS RUNNER PASS
```

The runner checks the host triple (`aarch64-apple-darwin`), builds the
debug package, and runs the same coding smoke as Linux.
Release packaging on the Mac is optional — debug already proves
the channel; add `--release` via `dist/package.sh --release` if
you want parity with Linux.

Timeouts: wrap long steps like CI does — see the current bounds in
`.github/workflows/quality.yml` (at the time of writing:
`timeout --kill-after=5s 5100s bash scripts/verify.sh` for the workspace
gates and `timeout --kill-after=5s 4200s bash scripts/test-gates.sh` for
the gate fixtures, or `gtimeout` from GNU coreutils on macOS). Copy the
numbers from the workflow, not from memory: an operator wrapping the Linux runner's
package/smoke steps in a smaller bound gets a SIGKILL mid-run on a
cold target and reads it as a product failure.

## Windows x86_64 MSVC (validated on `windows-2025` runner for build/install/tests)

Recorded native evidence: run `52057678765` (commit `0429d873`, 2026-12-27) passed `dist/runners/windows.ps1` (`WINDOWS RUNNER PASS`) and the credential/trust/provider/auth/oauth suites. Terminal/PTY smoke remains unvalidated (scripts assume POSIX) and owner-only ACL storage is unverified and not claimed; see `dist/runners/matrix.md`. Local operator instructions follow.

Prerequisites: VS Build Tools (MSVC), rust 1.97.1, PowerShell,
this checkout on 64-bit Windows.

```powershell
.\dist\runners\windows.ps1 -WorkDir C:\Temp\wisp71-runner
# expected tail: WINDOWS RUNNER PASS
```

What it does: host check (`x86_64-pc-windows-msvc`), `cargo
build --locked --offline -p cli`, `wisp.exe --version`, then
the cargo-install channel check with a `Cargo.toml` version
match. GNU tar is NOT required — packaging on Windows uses
`Compress-Archive` equivalents; checksums via `Get-FileHash`.
See the script header for the exact commands.

## CI definitions (`.github/workflows/quality.yml`)

`quality.yml` is definition-only (`workflow_dispatch`, no push
triggers) and remote execution needs separate operator
authorization. It declares three jobs mirroring the local
runners:

- `linux` (`ubuntu-24.04`): `scripts/verify.sh` +
  `scripts/test-gates.sh`.
- `macos` (`macos-15`): package + smoke + install check, same
  steps as `dist/runners/macos.sh`.
- `windows` (`windows-2025`): build + version probe + install
  check, same steps as `dist/runners/windows.ps1`.

## Native platform evidence workflow

`.github/workflows/native-platform.yml` is a manual
`workflow_dispatch` companion that records package/install, smoke,
provider and credential evidence on Linux arm64
(`ubuntu-24.04-arm`), macOS arm64 (`macos-15`), and Windows x64
(`windows-2025`), including the targeted native provider and
credential test suites. It never runs on push or pull requests and
is not part of the locked/offline gates. Run `52057678765` (commit
`0429d873`) passed all three jobs; results and known gaps (Windows
terminal/PTY smoke and owner-only ACLs) are recorded in
`docs/design/native-platform-evidence-v0.md`.

## Recording a result

After running on real hardware, update `dist/runners/matrix.md`:
set Validated to the machine/date and Status to PASS (with the
tail line) or FAIL (with the log excerpt). Only the build
machine's target counts as validated — no cross-compilation
claims without execution.
