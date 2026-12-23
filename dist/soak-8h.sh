#!/usr/bin/env bash
# Eight-hour beta-exit soak (EVE-71): builds the soak loop plus the
# fixture-good sibling it locates via current_exe, then runs the
# wall-clock loop for 28800s. Local only; no network.
# Usage: soak-8h.sh <log-file>   (run under nohup; goal stays open
# until the tail shows SOAK PASS)
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The log file is caller-relative: resolve it against the
# caller's cwd BEFORE cd'ing to the repo root.
CALLER_PWD="$PWD"
LOG="${1:?usage: soak-8h.sh <log-file>}"
case "$LOG" in
  /*) ;;
  *) LOG="$CALLER_PWD/$LOG" ;;
esac
cd "$ROOT"
# `debug` is a reserved profile name on current cargo; `dev` is the
# same default development profile, which still emits into
# `target/debug/`.
PROFILE="${PROFILE:-dev}"
TARGET_DIR="$PROFILE"
[ "$PROFILE" = dev ] && TARGET_DIR=debug

cargo build --locked --offline --manifest-path "$ROOT/Cargo.toml" --profile "$PROFILE" -p soak --bin soak -p conformance --bins
SOAK="$ROOT/target/$TARGET_DIR/soak"
FIXTURE="$ROOT/target/$TARGET_DIR/fixture-good"
[ -x "$SOAK" ] || { echo "missing soak binary" >&2; exit 1; }
[ -f "$FIXTURE" ] || { echo "missing fixture-good binary" >&2; exit 1; }
exec "$SOAK" 28800 >>"$LOG" 2>&1
