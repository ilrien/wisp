#!/usr/bin/env bash
# The improvement loop's next open claim.
#
# One turn of the loop takes exactly one entry from the queue in
# `docs/design/tui-claim-loop.md`, so this prints the first entry still
# open and how many are left. It reads the spec and nothing else: the
# queue is the work list, and `crates/community/tests/claim_loop.rs`
# is what holds that list honest — every entry still points at the words
# it is about, and a closed entry either names a test that exists or
# records the correction that took its claim out of the doc.
#
# Usage: bash scripts/tui-claim-queue.sh [spec-path]
# Exit:  0 a claim was printed; 1 the spec is missing or the queue is empty.

set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
spec="${1:-$root/docs/design/tui-claim-loop.md}"

if [[ ! -f "$spec" ]]; then
  echo "tui-claim-queue: no loop spec at $spec" >&2
  exit 1
fi

open_count="$(grep -c '^- \[ \] ' "$spec")"
done_count="$(grep -c '^- \[x\] ' "$spec")"

if [[ "$open_count" -eq 0 ]]; then
  echo "tui-claim-queue: the queue is empty — $done_count claim(s) asserted"
  exit 1
fi

line="$(grep -n '^- \[ \] ' "$spec" | head -1 | cut -d: -f1)"
echo "next claim ($open_count open, $done_count asserted), from ${spec#"$root"/}:"
# The entry runs until the next line that is not one of its continuation
# lines, so a wrapped entry is printed whole rather than one row of it.
sed -n "${line},\$p" "$spec" |
  awk 'NR == 1 { print; next } /^  [^ ]/ { print; next } { exit }'