# Wisp alpha readiness report (EVE-51)

Local verification only. Nothing was published, pushed, or released;
artifacts stay on the build machine (`/tmp/eve51-dist` for this run,
reproducible via `dist/` scripts).

## Reproduction

```sh
bash dist/package.sh /tmp/eve51-dist   # native tarball + WASM bundle + SHA256SUMS
bash dist/smoke.sh /tmp/eve51-dist     # checksums, version probe, preamble, notices, install channel
bash scripts/verify.sh all             # fmt, check, clippy, test, msrv, lints
bash scripts/test-gates.sh             # 21 negative gate-fixture cases
```

All commands offline (`--locked`; the pinned crates are fetched from
crates.io once beforehand) except the pre-installed toolchains they invoke.

## Build under test

- Version `0.1.0`, profile `debug` (test default; `--release` is the human channel, same layout).
- Toolchain 1.97.1, declared MSRV 1.95 (`rust-version`, `Cargo.toml`).
- Lockfile v4, hash recorded in each bundle `manifest.json`.
- Notices cover the locked crates.io dependency closure (`THIRD-PARTY-NOTICES`, generated offline).

## Surface update (2026-10-29, superseded 2026-11-12)

This EVE-51 report predates the fullscreen-TUI retirement. When it was
written the supported human surface became the line-oriented
`wisp chat`/bare `wisp` loop, and `wisp tui` was unknown.

**Superseded on 2026-11-12:** the fullscreen surface returned under
`docs/design/tui-return-v0.md`. A bare `wisp` on a terminal opens it, `wisp
tui [session-root]` opens it by name, and `wisp chat`, pipes, redirects,
scripts and `wisp exec` keep the line loop described above. The known-limit
note below about needing a terminal on stdin applies to the restored
surface again, unchanged. See `docs/design/plain-cli-v0.md` for the line
contract and `docs/design/tui-return-v0.md` for the fullscreen one.

## Gate results (this run)

| Gate | Result |
|------|--------|
| `verify.sh fmt` | PASS |
| `verify.sh check` | PASS |
| `verify.sh clippy` (`-D warnings`) | PASS, no issues |
| `verify.sh test` (workspace, incl. behavioral, plugin conformance, persistence fault, frontend parity, resource gates) | PASS — 1783 passed, 155 suites |
| `verify.sh msrv` (declared MSRV 1.95) | PASS |
| `verify.sh lints` (workspace lint inheritance) | PASS |
| `test-gates.sh` negative fixtures | PASS — 21 cases |
| `dist/smoke.sh` on packaged bundles | PASS — checksums OK, `wisp 0.1.0` probe, WASM preamble OK, install channel OK |
| `cli/tests/package.rs` (in-suite packaging smoke) | PASS (within workspace test count) |

Fixes applied during verification (no thresholds weakened, no
gate skipped): `scripts/verify.sh` msrv read a hardcoded 1.75.0
that cannot parse the v4 lockfile — it now resolves the
workspace-declared `rust-version`; `scripts/test-gates.sh`
fixture gained `rust-version` so the copied script resolves the
same way, and the parser tolerates spaced/unspaced `=`.

## Supported platforms

| Target | Status |
|---|---|
| `x86_64-unknown-linux-gnu` | Validated (this report; NixOS kernel 7.0.9, rustc 1.97.1) |
| `aarch64-unknown-linux-gnu` | Not validated: no runner available |
| `x86_64-apple-darwin` / `aarch64-apple-darwin` | Not validated: no runner available |
| `x86_64-pc-windows-msvc` | Not validated: no runner available; scripts assume POSIX |

`package.sh` records the actual host triple and refuses to stamp
any other triple as validated.

## Known limits

- Soak evidence is the bounded short-run harness (`soak`,
  thresholds 10% RSS / 1% idle / flat FDs); the planned 8-hour
  scenarios have not run — no "bounded long-session" claim is made.
- `missing: fds` appears on hosts where foreign fd dirs are
  unreadable; metrics are reported missing, never fabricated.
- WASM host adoption would raise the MSRV floor for that crate
  (see `wasm-substrate-v0.md`); the alpha ships the current floor.
- Debug and release package/smoke channels are both exercised by the
  Linux runner; only the build-machine target is validated.
- At the time of this report, the fullscreen terminal surface needed a
  terminal on stdin and stdout. That is true of the restored surface too
  (`tui-return-v0.md`): the line CLI is the path that needs no terminal.

## Blocking issues

None. Every gate above passes on the validated target; the two
script-staleness failures found during this run were fixed in-tree
and re-verified green.
