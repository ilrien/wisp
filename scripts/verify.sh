#!/usr/bin/env bash
# Shared local/CI gates. No pipelines: preserve the failing command's status.
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
# The workspace suite includes process, MCP, and soak integration
# tests. Under shared-host load it can legitimately run for several
# minutes, so the default remains bounded but is not shorter than the
# documented full-gate envelope. Callers may lower it for focused runs.
seconds=${WISP_GATE_TIMEOUT_SECONDS:-600}
if [[ ! $seconds =~ ^[1-9][0-9]{0,2}$ ]] || (( seconds > 600 )); then
    echo 'WISP_GATE_TIMEOUT_SECONDS must be an integer from 1 to 600' >&2
    exit 2
fi
# How many deadline-bounded commands each gate runs. The `check` gate
# also builds the test profile and the `clippy` gate also lints the build
# scripts, so both run two bounded commands and not one.
#
# This table is the single source of truth for the outer bound a caller
# must use: the documented bounds were hand-copied numbers, and adding a
# second command to a gate twice pushed the real sum above the number the
# docs and CI still carried -- so a passing run was killed and reported as
# a failure. `bash scripts/verify.sh budget` prints the number, and
# `scripts/test-gates.sh` refuses any documented or CI bound that is not
# above it.
declare -A GATE_BOUNDED_COMMANDS=(
    [fmt]=1
    [check]=2
    [clippy]=2
    [test]=1
    [msrv]=1
    [lints]=1
)
# The kill grace every bounded command gets on top of its deadline.
KILL_GRACE_SECONDS=5
gate_budget_seconds() {
    local total=0 name commands
    for name in fmt check clippy test msrv lints; do
        commands=${GATE_BOUNDED_COMMANDS[$name]}
        total=$((total + commands))
    done
    echo $((total * (seconds + KILL_GRACE_SECONDS)))
}
if [[ ${1:-all} == budget ]]; then
    # The smallest outer bound that cannot kill a still-progressing run:
    # every bounded command's deadline plus its kill grace.
    gate_budget_seconds
    exit 0
fi
if command -v timeout >/dev/null 2>&1; then
    timer=timeout
elif command -v gtimeout >/dev/null 2>&1; then
    timer=gtimeout
else
    echo 'GNU timeout required (macOS: GNU coreutils gtimeout); refusing unbounded execution' >&2
    exit 2
fi
run() {
    local name=$1 status
    shift
    echo "GATE $name (deadline ${seconds}s + 5s kill grace)"
    if "$timer" --kill-after=5s "${seconds}s" "$@"; then
        echo "PASS $name"
    else
        status=$?
        echo "FAIL $name status=$status" >&2
        return "$status"
    fi
}
gate() {
    case "$1" in
        fmt) run fmt cargo fmt --check ;;
        # The check gate also builds the test profile (`--no-run`): compiling
        # the workspace test profile, including wasmtime and the AWS Wi-Fi
        # crypto crates, routinely consumes most of the test gate's 600s on
        # a cold tree, so the test gate's budget is spent only on running
        # ~100 binaries. A bare cold `cargo test --workspace` may still
        # exceed 600s on its own; only the gate sequence is budgeted
        # (see docs/development.md).
        check) run check cargo check --workspace --locked --offline && run check cargo test --workspace --no-run --locked --offline ;;
        # `--examples` matters: the deny-warnings bar must cover every shipped
        # target, and R4 put the eval corpus recorder there.
        # `--tests` is deliberately excluded: cargo's `[lints]` model has no
        # per-target filter, and clippy's restriction group brings a host of
        # default-warn lints the workspace neither sets nor can scope to a
        # target class. The workspace's own comment on
        # `[workspace.lints.clippy]` -- "test-only fixtures may use
        # unwrap/expect for concise assertions" -- is an intent the gate
        # does not enforce, because enforcing it for production code while
        # leaving tests exempt needs either a per-crate
        # `cfg_attr(test, allow(...))` for each restriction lint (invasive,
        # drifts across lints and crates) or a per-crate decision about
        # which lints apply to fixtures before the flag changes.
        # Measured at HEAD: corelib fails 87, install 31, supervise
        # 19, pluginapi 17, frontend 14, fanoutlib 0 errors
        # under `cargo clippy -p <crate> --tests -- -D warnings`. The gap
        # is repo-wide and pre-existing; widening the gate turns on every
        # crate's test lints at once and fails the build.
        clippy) run clippy cargo clippy --workspace --lib --bins --examples --locked --offline -- -D warnings && run clippy-build-scripts bash scripts/clippy-build-scripts.sh ;;
        # With the check gate pre-building the test profile, this is
        # execution only: cargo only re-checks freshness before running.
        # PTY integration cases share tmux and provider listener resources.
        # Run each test binary's cases serially so the suite remains
        # deterministic on constrained hosts; the package smoke test uses
        # its fast artifact-only mode here, while platform smoke keeps the
        # full PTY journeys.
        test) run test cargo test --workspace --locked --offline -- --test-threads=1 ;;
        # Lint coverage is a manifest invariant, not a code one: a crate that
        # restates `[lints]` instead of inheriting it can silently stop
        # receiving a workspace level. `crates/corelib` must restate (its
        # pty test needs `unsafe_code = allow`), so the invariant is checked
        # rather than enforced by convention.
        lints) run lints bash scripts/check-crate-lints.sh ;;
        msrv) msrv_toolchain="$(sed -n 's/^rust-version *= *"\([^"]*\)"/\1/p' Cargo.toml | head -1)"; run msrv cargo +"$msrv_toolchain" check --workspace --locked --offline ;;
        *) echo 'Usage: bash scripts/verify.sh [all|budget|fmt|check|clippy|test|msrv|lints]' >&2; return 2 ;;
    esac
}
if (( $# > 1 )); then
    echo 'Expected at most one gate selector' >&2
    exit 2
fi
if [[ ${1:-all} == all ]]; then
    for name in fmt check clippy test msrv lints; do gate "$name"; done
else
    gate "$1"
fi
