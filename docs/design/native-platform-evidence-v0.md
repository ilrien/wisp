# Native platform evidence (RD-30)

This record captures native-host evidence from the manual
[`.github/workflows/native-platform.yml`](../../.github/workflows/native-platform.yml)
workflow. The workflow is `workflow_dispatch` only: it never runs on push,
pull requests, or inside the locked/offline workspace gates. Each job
provisions the pinned toolchain, fetches locked crates, and runs the host's
own packaging or runner commands; results below are from the run logs,
not from cross-compilation.

## Recorded runs (2026-12-24)

| Host / runner | Commit | Result | Package + install | Coding / terminal smoke | Provider + credential tests |
| --- | --- | --- | --- | --- | --- |
| Linux arm64 (`ubuntu-24.04-arm`) | 025d1287 (run 51633207081, job 159597407271) | PASS | `dist/package.sh` + `dist/smoke.sh`: checksums, native + WASM archives, cargo-install channel, notices coverage | coding loopback journey, bare-wisp approval/cancel PTY check, provider recovery/resume (including rate-limited draft recovery) from both installed layouts, offline doctor, broken-companion diagnostics | `config --test credentials --test trust`, `provider`, `cli --test auth --test oauth` passed |
| Windows x64 (`windows-2025`) | 025d1287 (run 51633207081, job 159597407412) | PASS (native build/tests; terminal smoke gap) | `dist/runners/windows.ps1`: `cargo build -p cli`, `wisp.exe --version`, cargo-install version match (`WINDOWS RUNNER PASS`) | not run: no Windows PTY/tmux smoke path in `dist/smoke.sh` | `config --test credentials` 21/21, `trust` 5/5, `provider` 122/122 (`credentials` 24, `cost` 5, `http` 10, `matrix` 56, `provider` 27), `cli --test auth` 13/13, `cli --test oauth` 4/4 passed. The earlier run on d2955935 failed only on the Unix-only `write_creds` helper in `oauth.rs`; that test helper was made portable in 025d1287 and this run passed |
| macOS arm64 (`macos-15`) | c335ceb5 (run 51628194569, job 159580662401), d2955935 (run 51631539372, job 159591806942), 025d1287 (run 51633207081, job 159597406829) | BLOCKED ON RUNNER | not reached | not reached | not reached; these jobs stayed queued with no runner assigned and were cancelled or still pending at the time of this record. An earlier attempt on 66bcfa81 (run 51619702222) reached the runner and failed immediately on BSD `stat` shadowing GNU `stat`, fixed in `dist/gnu-tools.sh`; no post-fix macOS run has been assigned a runner to date |

A later run on final head supersedes the rows above when it passes; the
workflow logs (not this prose) remain the evidence source.

## What each platform actually proves

- **Linux arm64** is the first non-x86 native host with full packaged
  evidence: `uname -m` is `aarch64`, `dist/package.sh` produced the native
  `aarch64-unknown-linux-gnu` archive and WASM bundle, and `dist/smoke.sh`
  ran the loopback coding journey, approval/cancel PTY journey, provider
  recovery/resume and offline doctor from both the extracted archive and
  the cargo-install layout. The provider/credential test step also runs on
  that runner. This satisfies the Linux ARM64 evidence requirement before
  adding an ARM64 support claim.
- **Windows x64** proves the CLI builds, runs `--version`, and installs
  through `cargo install`; the credential, trust, and provider test suites
  that do not require a terminal pass natively. It does not prove
  fullscreen TUI behavior, PTY/terminal restoration, or cancellation
  through the terminal, because the shipped smoke scripts require Bash,
  GNU tooling and tmux. Windows PTY support remains an explicit gap, not a
  claimed feature. The native test step passes on Windows 2025 including
  the credential, trust, provider, auth, and oauth suites.
- **macOS arm64** has the packaging/smoke runner script and the same
  provider/credential test steps defined, with Unix owner-only file gates
  modeled after Linux, but native evidence is blocked on GitHub assigning
  a `macos-15` runner to manual jobs during this session (the jobs queue
  with no runner and time out or remain queued). The earlier `stat`
  shadowing failure was reproduced natively and fixed by making
  `dist/gnu-tools.sh` prefer `gstat`/`gtar`/`gsha256sum` on Darwin; a
  successful post-fix macOS run still has to be recorded.

## Owner-only storage behavior

- **Linux / macOS (Unix):** `credentials.env` is created `0600` at open
  time and re-checked on every load; group/world-accessible files,
  non-regular entries (directories, symlinks, sockets) and oversize files
  are refused. `config --test credentials` asserts the `0600` mode and
  refusal paths; it passed on the Linux arm64 native run and in the
  offline gates.
- **Windows:** there are no POSIX mode bits to enforce. The store still
  writes atomically and refuses malformed/oversize/non-regular paths, but
  the `0600` gate is not enforced on Windows (`check_permissions` is a
  no-op off Unix); Windows ACL-based owner-only storage is unverified
  and not claimed. The Windows native run's credential tests pass with
  Unix-only mode assertions cfg-gated out.

## Terminal and cancellation evidence

- Linux arm64 package smoke runs the PTY approval/cancel fixture
  (`bare_wisp_asks_again_for_a_changed_shell_command`) and the provider
  recovery fixture (`bare_wisp_recovers_from_provider_failures_without_losing_the_draft`)
  through tmux using the installed binaries.
- Windows has no tmux/Bash smoke in this repository's shipped scripts;
  terminal and PTY cancellation are not claimed for Windows. Headless
  cancellation and journal finalization are covered by offline tests on
  Linux, not by this native workflow.
- macOS is defined to run the same `dist/runners/macos.sh` smoke (tmux
  and GNU tools installed by the workflow) and the same targeted provider
  tests; pending runner availability.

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
