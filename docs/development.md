# Development quality gates

## Reproduce locally

Prerequisites: Bash, GNU coreutils (`timeout`, or `gtimeout` on macOS), Rustup,
the toolchains/components in `rust-toolchain.toml`, Rust 1.95, and Python 3 for
the three gates that parse YAML and this ledger with it (`scripts/test-gates.sh`,
`scripts/check-ledger-attribution.sh`, and the `lints` gate's
`scripts/check-crate-lints.sh`). No provider credentials, running
services, or external accounts are needed for gates.
Provision toolchains explicitly before verification; the runner never installs them.
The Rustup launcher may provision a missing pinned toolchain, so use an already
provisioned machine for a strictly network-free run. Cargo gates use locked,
offline resolution (formatting does not resolve dependencies). External
dependencies are pinned by `Cargo.lock` and downloaded from crates.io before
the offline gates run:

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path crates/wasmguestfixture/Cargo.toml
```

Run those once per checkout (CI runs them before its gates; the registry cache
lives under `~/.cargo/registry`). Locked+offline gates — including the MSRV
check on the 1.95 floor — then resolve the same pinned crates on every
toolchain; missing caches fail rather than skip checks. Registry surgery
(add/update/precise) is ordinary Cargo: mutate with `cargo update -p <crate>
--precise <ver>` (or `cargo add`), run the fetches above, and commit the
resulting `Cargo.lock`; never commit a lockfile the registry cache cannot
satisfy under `--locked`. After any blanket `cargo update`, re-apply the
pinned versions below via `cargo update -p <crate> --precise <ver>`, then
re-fetch.
`install` pulls `sha2 =0.10.9`
(+ `block-buffer`, `crypto-common`, `digest`, `generic-array`,
`typenum`, `version_check`; `cfg-if`/`cpufeatures` already pinned)
for manifest SHA-256 checksums; MSRV-clean per the msrv gate.
The WASM guest fixture is workspace-excluded with its own lockfile at
`crates/wasmguestfixture/Cargo.lock`; root `cargo update` and
re-fetch commands do not cover it — fetch it explicitly with the
`--manifest-path` command above.

```sh
# The outer bound must exceed the sum of the per-gate budgets: `verify.sh`
# runs eight deadline-bounded commands at 600s each — the `check` gate also
# builds the test profile and the `clippy` gate also lints the build
# scripts — so the deadlines plus their 5s kill grace sum to 4840s, and a
# bound below that kills a run that is still progressing and then reports it
# as a failure. `bash scripts/verify.sh budget` prints the number, and
# `scripts/test-gates.sh` refuses any documented bound that is not above it.
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

Use `gtimeout` for the outer command on macOS. Scripts resolve their own workspace
root, independent of the caller's working directory.

The beta exit-gate acceptance matrix builds both packaged install layouts and
runs the Install, Daily use, Unattended use, and Supported surface probe
suites from those installed binaries with offline loopback providers only:

```sh
bash dist/acceptance.sh /tmp/wisp-acceptance
```

It prints a per-gate PASS/FAIL summary and leaves logs under
`/tmp/wisp-acceptance/evidence`. The manual `workflow_dispatch` workflow
`.github/workflows/acceptance.yml` runs the same matrix; see
[local packaging](../dist/README.md#exit-gate-acceptance-matrix). Live and
paid provider checks remain separate in `.github/workflows/live-provider.yml`.

## Installed binary

Run `cargo r --locked --offline` from the checkout to start Wisp's local browser companion. It prints a unique loopback URL with a private token and opens it via
`xdg-open` on Linux or `open` on macOS in an interactive terminal.
Use `EVE_NO_OPEN=1 cargo r --locked --offline` to print the link only. Use `cargo r --locked --offline -- tui` when you explicitly want the terminal surface. When
the coding loadout starts from this checkout's `target/debug` or
`target/release`, Wisp builds missing `wisp-fs`, `wisp-bash`, and `wisp-git`
companions with locked, offline Cargo in the matching profile. Existing
companions are reused. After editing their sources, rebuild them with
`cargo build --locked --offline -p wisp-fs -p wisp-bash -p wisp-git`.
Packaged installs and custom target directories need the companions
beside the executable before launch.

`~/.local/bin/wisp` is a symlink to `target/debug/wisp`, so source
changes reach the shell only after a rebuild — a stale binary shows
stale behavior with no error. Rebuild after every source change:

```sh
cargo build -p cli --locked --offline   # refreshes target/debug/wisp in place
```

`verify.sh` defaults to all
six gates in order: `fmt`, `check`, `clippy`, `test`, `msrv`, `lints`; a single selector is
also accepted. It prints each result and exits on the first failure with that
command's status, without piping output through commands that mask failures.
All Cargo invocations have a 600-second default deadline plus 5-second
forced-kill grace. The workspace suite includes process, MCP, and soak
integration tests and can legitimately run for several minutes under
shared-host load; focused runs may override the deadline.

For the standard gate sequence (`verify.sh` with no selector), the
`check` gate already builds the test profile (`cargo test --workspace
--no-run`), so the `test` gate's 600-second budget is execution-only and
a cold fresh checkout passes the same `test` gate once `check` has run.
A bare manual cold `cargo test --workspace` first compiles the test
profile for heavy dependencies (wasmtime, aws-lc-sys, aws-lc-rs), which
can exceed the deadline on its own and exit 124 with no test failure —
observed on 2026-09-25 in a clean worktree, where the same gate passed
once the target was warm; that 124 from a bare manual cold run is a
cold-compile timeout, not a test result, so do not investigate it as a
failure.
`EVE_GATE_TIMEOUT_SECONDS=1..600` overrides the per-gate deadline, never
disables it; adjust the outer deadline accordingly. GNU timeout terminates
the ordinary process
group (including the parked negative-test child), not just the Cargo parent.
Detached/session-escaping processes are not supported fixtures or a sandbox claim.
An ordinary deadline exits 124; forced-kill escalation can exit 137. Invalid input
or absent timeout tooling fails closed. MSRV checks compilation, not full tests.

## Lint and panic policy

- Production code (`src`, bins) never calls `.unwrap()`: fallible paths
  use `.expect("reason")` with a message naming the invariant, or return
  a typed error; `.unwrap()` appears only in tests. Shared lints come
  from `[lints] workspace = true` in every crate (`unsafe_code =
  "forbid"`, `missing_debug_implementations = "warn"`, and
  `clippy::unwrap_used = "deny"`). The standard clippy gate checks
  workspace libraries and binaries with `-D warnings`, plus every
  workspace build script via `scripts/clippy-build-scripts.sh`
  (custom-build targets are production code); integration
  tests remain ordinary Rust tests and may use concise `unwrap`/`expect`
  assertions. `tests/fixtures/quality/clippy.rs` is the standing proof
  the gate catches `clippy::unwrap_used` in a crate that opts in, and
  `tests/fixtures/quality/clippy-build.rs` is the same proof for
  build scripts.
- MSRV floor is 1.95 (`rust-version.workspace`), checked by the
  `verify.sh` msrv gate on that MSRV toolchain — `cargo +1.95`, not the
  1.97.1 pin, so the floor is enforced independently of the pin: no
  post-1.95 language or library features, no new dependencies without
  pinning them in `Cargo.lock` and fetching them for the offline gates.

## Retired and restored fullscreen surface

The local browser companion is an active product direction documented in
`docs/design/web-companion-v0.md`. The older workbench removal records in
`docs/design/web-retirement.md` and `docs/design/web-depth-v0.md` are
historical and must not be used as a reason to reject the new local web
surface. Hosted web operation remains out of scope until it has separate
auth, authority and plugin-trust contracts.

The fullscreen renderer was retired on 2026-10-29 and restored on
2026-11-12 under `docs/design/tui-return-v0.md`. Its earlier source, CLI
driver, TUI tests and goldens, capture scripts, and screenshots remain
recorded under `archive/tui/retirement-20261029/`, whose `PROVENANCE.md`
names the exact pre-cut revision; no tag was created and the anchor does
not move. The archive is historical reference and the restore-source
tree, not a build target. The restored goldens were regenerated after
the renderer's user-role color change; the archived captures remain the
pre-change record.

`crates/tui` is a workspace member again and `cli` depends on it
behind the default-on `tui` feature, so `cargo build -p cli
--no-default-features --offline` still yields a binary whose dependency
graph contains no terminal crate. The restored lock's dependency graph
is pinned in `Cargo.lock` and fetched from crates.io for the offline
build. Terminals
live in `crates/cli/src/tui.rs` and nowhere else in the CLI; the
restored boundary gate fails on any terminal-crate use outside that module.

The line-oriented prompt/result CLI remains a supported surface for
`wisp chat`, pipes, redirects, scripts and `wisp exec`; the surface return
leaves its prompt/result bytes unchanged — one settled result per
submitted line, no escape sequence ever. The startup posture row's
wording follows the deny-list decision in `docs/design/safety-yolo-v0.md`,
not the surface return. `FrontendKind::Tui` remains the frozen v2 compatibility tag it
always was. The archive and surface assertions live in
`crates/community/tests/claim_loop.rs`, while the command registry and
default-surface tests pin both openers.

## Fixture conventions

- Crate unit tests live in `src` under `#[cfg(test)]`; integration tests live in
  `crates/<crate>/tests/`. Shared inert input data belongs in `tests/fixtures/<area>/`.
- Root fixture `.rs` files are **data**, not workspace members or test targets.
  `scripts/test-gates.sh` copies negative sources into an isolated temporary Cargo
  package. It never edits production sources, never changes workspace membership,
  and removes only its own temporary directory using an EXIT trap.
- The standalone gate harness first proves a clean package passes, then expects
  specific exit statuses and diagnostic markers for format, compile, lint, test,
  timeout, invalid-deadline, and fail-fast cases. Unrelated failures are failures
  of the harness, not accepted evidence. It is not invoked by any Rust test, so
  there is no recursive test-runner chain.
- Tests must be offline and deterministic: no live model, credentials, user files,
  wall-clock dependence, or arbitrary sleeps. Use explicit seeds, injected clocks,
  small byte-exact inputs, and isolated temporary storage. The deliberate timeout
  fixture parks indefinitely solely to verify the external deadline mechanism.
- Name success/error/cancellation cases, document each fixture's expected result,
  and assert stable semantic markers, not whole compiler diagnostics or timestamps.
  Never update expected output just to hide a regression. Keep input sizes capped;
  hostile-input fixtures must be inert. Large data should be generated deterministically.
- No private session content, production tokens, or third-party copyrighted code in
  fixtures. Domain fake models, clocks, and storage fault seams belong to EVE-05;
  this goal defines conventions and gate fixtures, not those runtime implementations.

## Surface documentation gate

`crates/community/tests/claim_loop.rs` checks the observable surface
contract on both sides: source and capture artifacts remain archived with
pre-cut provenance, the renderer is present again as a workspace member
gated behind the `tui` feature, current-facing docs describe both surfaces
and the line loop's byte contract, `wisp tui` resolves as an argv command
and stays absent from the session slash inventory, and the frozen
`FrontendKind::Tui` v2 tag is still represented byte-for-byte.

## CI and platform coverage

`.github/workflows/quality.yml` is a GitHub Actions **definition only**. It offers
manual `workflow_dispatch` only, no push/PR trigger, publication, or secrets. It
uses a commit-pinned checkout with read-only permissions and no persisted Git
credentials, provisions the declared toolchains, and calls the same two scripts.
No account, remote, push, installation into user profiles, or remote workflow run
was created/performed for this goal. A manual trigger in the YAML is not permission
to execute it: obtain separate operator authorization first.

| Platform | Evidence / status | Remaining work |
|---|---|---|
| Linux x86_64 GNU host | Local gate execution target | Record actual results in the EVE-03 review evidence |
| GitHub ubuntu-24.04 runner | Definition provided, remote execution untested | Authorized first remote run |
| macOS Intel/Apple Silicon | Untested; Bash + GNU coreutils runner designed to work | Native build/test/timeout verification |
| Windows native | Untested; shell runner not supported natively | Native bounded-process runner and CI design |
| WSL Linux | Untested; not proof of native Windows support | Run Linux gates inside WSL |
| Linux ARM64 / musl | Untested | Toolchain availability and native/cross-target checks |

Linux-first is sequencing, not a portability guarantee. Do not claim a platform
passes based on compiling another target or on a CI matrix that was never run.
