#!/usr/bin/env bash
# Linux x86_64 beta runner (EVE-71): full local matrix — debug and
# release packages, with coding smoke on both install channels.
# Actually executed on this host. Local only; no network, no upload.
# Usage: runners/linux.sh <work-dir>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
WORK="${1:?usage: runners/linux.sh <work-dir>}"
mkdir -p "$WORK"

echo "== debug package + smoke =="
"$ROOT/dist/package.sh" "$WORK/debug"
"$ROOT/dist/smoke.sh" "$WORK/debug"

echo "== release package + smoke =="
"$ROOT/dist/package.sh" --release "$WORK/release"
"$ROOT/dist/smoke.sh" "$WORK/release"

echo "LINUX RUNNER PASS"
