#!/usr/bin/env bash
# Install the complete coding loadout from this checkout.
# Usage: bash dist/install-local.sh [--debug] <install-root>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
profile=release
if [[ "${1:-}" == "--debug" ]]; then
  profile=dev
  shift
fi
if [[ $# -ne 1 || -z "$1" ]]; then
  echo "usage: bash dist/install-local.sh [--debug] <install-root>" >&2
  exit 2
fi
mkdir -p -- "$1"
install_root="$(cd -- "$1" && pwd)"
cd "$ROOT"

# Install the required companion executables into the same bin directory.
for package in fs bash git cli; do
  cargo install --locked --offline --target-dir "$ROOT/target" \
    --path "crates/$package" --root "$install_root" --profile "$profile"
done
