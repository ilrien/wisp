#!/usr/bin/env bash
# Dedupe helper for the audit pass: given keywords, show the ledger lines that
# already mention them, so a new finding is not a re-report of an old one.
# Usage: bash .pi-glla/audit-loop/dedupe.sh keyword [keyword ...]
set -uo pipefail
cd -- "$(dirname -- "${BASH_SOURCE[0]}")/../.."
ledger=.pi-glla/audit-loop/findings.md
if [[ $# -eq 0 ]]; then
  echo "usage: $0 keyword [keyword ...]" >&2
  exit 2
fi
pattern=$(printf '%s\n' "$@" | paste -sd'|' -)
grep -niE "$pattern" "$ledger" | cut -c1-400
