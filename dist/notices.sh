#!/usr/bin/env bash
# THIRD-PARTY-NOTICES generator (EVE-43): offline, deterministic.
# Reads name/version/license from vendor/*/Cargo.toml plus the
# workspace's own crates. Fails loudly on any crate missing a
# license field instead of shipping a silent gap.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:?usage: notices.sh <output-file>}"

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

{
  echo "Wisp third-party notices."
  echo "Generated offline from vendor/ (pinned vendored-sources closure)."
  echo ""
  printf '%-40s %-14s %s\n' "CRATE" "VERSION" "LICENSE"
  for manifest in "$ROOT"/vendor/*/Cargo.toml; do
    name="$(sed -n 's/^name = "\(.*\)"/\1/p' "$manifest" | head -1)"
    version="$(sed -n 's/^version = "\(.*\)"/\1/p' "$manifest" | head -1)"
    license="$(sed -n 's/^license = "\(.*\)"/\1/p' "$manifest" | head -1)"
    if [[ -z "${license:-}" ]]; then
      echo "notices.sh: $manifest has no license field" >&2
      exit 1
    fi
    printf '%-40s %-14s %s\n' "$name" "$version" "$license"
  done | LC_ALL=C sort -u
  echo ""
  echo "Workspace crates (wisp-*, local sources, same tree):"
  for manifest in "$ROOT"/crates/*/Cargo.toml; do
    crate="$(basename "$(dirname "$manifest")")"
    echo "  $crate (path: crates/$crate)"
  done | LC_ALL=C sort -u
} > "$tmp"

mv "$tmp" "$OUT"
count="$(grep -c . "$OUT")"
echo "notices.sh: wrote $OUT ($count lines)"
