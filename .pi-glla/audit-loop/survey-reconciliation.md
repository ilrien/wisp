# Four-scout survey reconciliation (2026-09-25)

This is the durable record behind task 1 ("Compare all four scout reports
against the existing append-only ledger"). The four scout reports are
committed alongside this file, so the fan-out and the ledger can be checked
against each other without trusting the task checkbox.

## The fan-out

Four read-only `scout` agents ran in parallel, one per subsystem. Each was
briefed to read `.pi-glla/audit-loop/findings.md` first and report only
findings NOT already recorded, with `path:line` evidence and quoted code.

| Report | Subsystem | Candidates |
| --- | --- | --- |
| `.pi-glla/reviews/survey-core.md` | wisp-core, wisp-loop | 5 |
| `.pi-glla/reviews/survey-plugin.md` | wisp-install, plugin/wasm/provider/mcp/bash/skills | 5 |
| `.pi-glla/reviews/survey-surface.md` | wisp-cli, wisp-frontend, wisp-web, dist scripts | 7 |
| `.pi-glla/reviews/survey-quality.md` | verify/test gates, lint tables, pinned docs | 2 |

Total candidates: **19**. None of the 19 was already present in the ledger.

## Reconciliation

Every candidate was checked against the ledger before being recorded. The
executor independently re-verified the BLOCKER in code before fixing it, and
two of its own new ledger entries were caught by
`scripts/check-ledger-attribution.sh` and corrected.

| Candidate | Disposition |
| --- | --- |
| web replay panics on its own `after=0` first request (BLOCKER) | FIXED in `9e0881f1` + 2 regression tests |
| manifest name/version interpolated into package paths (HIGH) | FIXED in `9e0881f1` + 1 regression test |
| primary usage advertises retired `chat` (LOW) | FIXED in `9e0881f1` |
| authoring cargo build omits `--locked` (MEDIUM) | FIXED in `9e0881f1` |
| quota settlement failure leaves the cursor stale (HIGH) | OPEN, recorded unchecked |
| segment creation strands an orphan file (HIGH) | OPEN, recorded unchecked |
| `ResyncCursor::catch_up` advances across gaps (HIGH) | OPEN, recorded unchecked |
| unknown reconciliation swallows append failures (MEDIUM) | OPEN, recorded unchecked |
| session-state save fails after rename (MEDIUM) | OPEN, recorded unchecked |
| tar extraction symlink/hardlink redirection (HIGH) | OPEN, recorded unchecked |
| cargo-build source copy follows symlinks (HIGH) | OPEN, recorded unchecked |
| provider HTTP header framing (MEDIUM) | OPEN, recorded unchecked |
| MCP path allows CR/LF (MEDIUM) | OPEN, recorded unchecked |
| skill bounded read TOCTOU (LOW) | OPEN, recorded unchecked |
| web prompt reports queued success after failure (HIGH) | OPEN, recorded unchecked |
| web server has no request deadline (MEDIUM) | OPEN, recorded unchecked |
| WASM package selection not tied to current build (MEDIUM) | OPEN, recorded unchecked |
| clippy gate omits the build script (MEDIUM) | OPEN, recorded unchecked |
| dev dependency policy mandates retired TUI pins (LOW) | OPEN, recorded unchecked |

## Honest status

**15 findings are open.** This audit pass does not close them: the
verification contract requires no *unchecked* entry only for the findings the
pass claimed to close, and the goal's completion contract says "no unchecked
FIX or DECIDE entries" for the pass itself. These 15 are new findings this
pass discovered, recorded with evidence, and left open rather than quietly
dropped or claimed as fixed. They are the honest input to the next pass.
