# Beta runner matrix (EVE-71)

| Target | Runner | Validated | Status |
| --- | --- | --- | --- |
| x86_64-unknown-linux-gnu | `dist/runners/linux.sh` (debug + release package, smoke, install check) | this host 2026-09-20 | PASS — `LINUX RUNNER PASS` (debug + release smoke, install check) |
| aarch64-unknown-linux-gnu | `dist/package.sh` + `dist/smoke.sh` + targeted tests on `ubuntu-24.04-arm` (`native-platform.yml:linux-arm64`) | native runner 2026-12-27 (run 52057678765, commit 0429d873) | PASS — package, smoke, provider/credential tests; release manifest still stamps `validated: false` under the single validated target |
| aarch64-apple-darwin | `dist/runners/macos.sh` + `quality.yml:macos` (`macos-15`) | `macos-15` arm64 native runner 2026-12-27 (run 52057678765, commit 0429d873) | PASS — `MACOS RUNNER PASS` (package + smoke from both installed layouts incl. PTY approval/cancel, terminal coding/recovery/resume, provider recovery; provider/credential tests pass); release manifest still stamps `validated: false` under the single validated target; x86_64-apple-darwin has no native run |
| x86_64-pc-windows-msvc | `dist/runners/windows.ps1` + `quality.yml:windows` (`windows-2025`) | `windows-2025` native runner 2026-12-27 (run 52057678765, commit 0429d873) | native build/install and tests PASS (`WINDOWS RUNNER PASS`, credentials 21, trust 5, provider 126, auth 13, oauth 4); terminal/PTY smoke unvalidated — scripts assume POSIX; owner-only ACL unverified/not claimed |

Rules: no cross-compilation claims without execution;
adding a platform means running its runner on that hardware and
recording the result here, while `package.sh` keeps the single
validated-target manifest stance until scope is extended. See
[`docs/design/native-platform-evidence-v0.md`](../../docs/design/native-platform-evidence-v0.md)
for the run logs and gaps. WASM bundle (`wisp-wasm-*.tar.gz`) is
platform-independent and smokes on POSIX runners via the preamble check
in `dist/smoke.sh`. The Windows runner never smokes: it builds, probes
`--version`, and checks the install channel only, and `dist/smoke.sh`
itself requires Bash plus GNU tooling, so there is no Windows smoke path
in the shipped scripts.
