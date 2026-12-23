#!/usr/bin/env bash
# Lints workspace build scripts (custom-build targets), which the
# `--lib --bins` clippy gate does not select. Build scripts are
# production code, so they hold the same bar as libraries and
# binaries. Cargo offers no build-script-only target selector, and
# `--all-targets` would also lint integration tests (which may use
# `unwrap` by policy), so this runs a workspace check with
# RUSTC_WORKSPACE_WRAPPER routing every workspace-member
# compilation — libraries, binaries, and build scripts, but never
# vendored dependencies — through clippy-driver at `--deny
# warnings`. Cargo does not rebuild a build script merely because
# the rustc wrapper changed, and the preceding `--lib --bins` gate
# already compiled it with plain rustc, so each discovered script
# is touched first to force recompilation under the wrapper
# (mtime-only; contents are untouched). Exit status is cargo's own
# (101 on findings).
set -euo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.."
command -v clippy-driver >/dev/null 2>&1 || {
    echo 'clippy-driver required for the build-script lint' >&2
    exit 2
}
# A `find` that discovers nothing leaves the loop body unrun, so the
# script would still exec `cargo check` and exit green while proving
# nothing about build scripts. That is the fail-open already repaired
# once in this repo, for `dist/smoke.sh`'s notices coverage, where a
# zero-count comparison passed vacuously — and the consequences are
# the same shape here: the `--lib --bins` gate is what this script
# exists to supplement, so a silent zero means the one thing this gate
# adds goes unchecked. The count is asserted before the exec, so a
# renamed, moved, or pattern-broken `build.rs` is a failure.
build_scripts=()
while IFS= read -r build; do
    [ -n "$build" ] || continue
    build_scripts+=("$build")
done < <(find . -name build.rs -not -path './target/*' -not -path './vendor/*' -not -path './.git/*' | LC_ALL=C sort)
if [[ ${#build_scripts[@]} -eq 0 ]]; then
    echo 'clippy-build-scripts.sh: no build.rs discovered under the workspace; the build-script lint would prove nothing' >&2
    exit 2
fi
for build in "${build_scripts[@]}"; do
    echo "clippy build script: $build"
    touch -- "$build"
done
export RUSTC_WORKSPACE_WRAPPER="$PWD/scripts/clippy-deny-warnings.sh"
exec cargo check --workspace --lib --bins --locked --offline
