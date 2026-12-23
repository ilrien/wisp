# EVE-03 local validation

Host: `x86_64-unknown-linux-gnu`, rustc 1.97.1; MSRV Cargo/Rust 1.75.0.

## Delivered files

- `scripts/verify.sh`: bounded, fail-fast local/CI gates; locked/offline Cargo resolution.
- `scripts/test-gates.sh`: standalone disposable-workspace regression harness.
- `tests/fixtures/quality/{fmt,check,clippy,test,timeout}.rs`: inert negative inputs.
- `.github/workflows/quality.yml`: manual-only CI definition, no remote execution.
- `docs/development.md`: prerequisites, fixture conventions, bounds and platform status.
- `README.md`: entry points linked to the development guide.

No existing crate sources or workspace manifests were modified for EVE-03.
No Git repository, identity, remote, external account, or remote workflow was created.
This file is local execution evidence, not a commit/diff or remote CI result.

## Results

| Command | Observed result |
|---|---|
| `timeout --kill-after=5s 660s bash scripts/verify.sh` | Exit 0: fmt, check, Clippy, tests, MSRV pass; 5 workspace tests, 0 failed |
| `timeout --kill-after=5s 660s bash scripts/test-gates.sh` | Exit 0: clean fixture passes all gates; all 7 negative cases rejected as expected |
| `timeout 10 bash -n scripts/verify.sh scripts/test-gates.sh` | Exit 0: shell syntax valid |
| Local PyYAML parse of `.github/workflows/quality.yml` | Parses; one `linux` job (not an Actions schema/execution test) |

Negative cases: format exits 1; compile, Clippy, and test failures exit 101 with
expected diagnostics; precompiled parked test times out with 124; invalid deadline
exits 2; `all` stops at compile failure with 101 without running later gates.
Each case uses a disposable package outside the workspace. The first trial found
that latest Cargo generates lockfile v4, unreadable by Cargo 1.75; the harness now
generates its lockfile with Cargo 1.75.0. The full successful run followed that fix.

Only local Linux x86_64 execution is verified. Remote Ubuntu CI, macOS, Windows,
WSL, ARM64 and musl remain untested as detailed in `docs/development.md`.
Actionlint and ShellCheck were not installed; no tools were installed for this goal.
The fresh content-only reviewer is a separate check and does not substitute for
these executed gates or imply a remote workflow was run.
