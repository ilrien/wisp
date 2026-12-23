#!/usr/bin/env bash
# Per-plugin bundle packaging (direction plan, Unit 5): builds the wisp
# CLI if needed, then delegates to `wisp plugin package` (bridge
# manifest, optional cargo build, deterministic tarball, checksum
# sidecar). Offline apart from the local toolchain; never
# publishes/uploads.
# Usage: package-plugin.sh [--release] <project-dir> <out-dir> [--target <triple>]
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
ARGS=()
if [[ "${1:-}" == "--release" ]]; then
  ARGS+=(--release)
  shift
fi
[[ $# -ge 2 ]] || { echo "usage: package-plugin.sh [--release] <project-dir> <out-dir> [--target <triple>]" >&2; exit 2; }

echo "package-plugin.sh: building wisp-cli"
cargo build --locked --offline -p cli --manifest-path "$ROOT/Cargo.toml" >&2
WISP="$ROOT/target/debug/wisp"
[[ -x "$WISP" ]] || { echo "package-plugin.sh: no wisp binary at target/debug" >&2; exit 1; }

exec "$WISP" plugin package "${ARGS[@]}" "$@"
