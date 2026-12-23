# Beta runner matrix (EVE-71)

| Target | Runner | Validated | Status |
| --- | --- | --- | --- |
| x86_64-unknown-linux-gnu | `dist/runners/linux.sh` (debug + release package, smoke, install check) | this host 2026-09-20 | PASS — `LINUX RUNNER PASS` (debug + release smoke, install check) |
| aarch64-apple-darwin | `dist/runners/macos.sh` + `quality.yml:macos` (`macos-15`) | operator Mac (see `dist/runners/OPERATORS.md`) | steps exact, unvalidated here |
| x86_64-pc-windows-msvc | `dist/runners/windows.ps1` + `quality.yml:windows` (`windows-2025`) | operator Windows (see `dist/runners/OPERATORS.md`) | steps exact, unvalidated here |

Rules: only the build machine's target counts as validated;
adding a platform means running its runner on that hardware and
recording the result here. No cross-compilation claims without
execution. WASM bundle (`wisp-wasm-*.tar.gz`) is
platform-independent and smokes on POSIX runners via the preamble check
in `dist/smoke.sh`. The Windows runner never smokes: it builds, probes
`--version`, and checks the install channel only, and `dist/smoke.sh`
itself requires Bash plus GNU tooling, so there is no Windows smoke path
in the shipped scripts.
