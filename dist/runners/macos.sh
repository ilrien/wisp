#!/usr/bin/env bash
# macOS (aarch64-apple-darwin) beta runner (EVE-71): operator steps.
# NOT validated here — this repo has no Mac hardware. An operator
# with a Mac runs exactly these commands and compares outputs.
#
# Prerequisites: Xcode CLT (`xcode-select --install`), rust 1.97.1
# (`rustup toolchain install 1.97.1`), this checkout.
#
# Expected: package and coding smoke pass on both install channels.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WORK="${1:?usage: runners/macos.sh <work-dir>}"
mkdir -p "$WORK"

# Capture first: piping into `grep -q` under `pipefail` makes
# rustc's SIGPIPE after the matching line fail a pipeline that matched.
host="$(rustc -vV)"
case "$host" in
  *"host: aarch64-apple-darwin"*) ;;
  *) echo "run this on an Apple-silicon Mac" >&2; exit 1 ;;
esac

"$ROOT/dist/package.sh" "$WORK/debug"
"$ROOT/dist/smoke.sh" "$WORK/debug"

echo "MACOS RUNNER PASS"
