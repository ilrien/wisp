# EVE-02 preservation and action-history evidence

The first detached audit independently passed all four Cargo gates and the
Rust 1.75 locked/offline check, but rejected the historical preservation evidence.
That objection was valid: a newly computed digest alone is not a historical baseline.

## Method and provenance

`history.json` extracts tool calls from the original parent session, including
original line numbers, call IDs, UTC timestamps, arguments, and result success.
Its source path and extraction-time SHA-256 are recorded for cross-checking.
The cutoff is 2026-09-17T18:06:26Z, immediately before EVE-02 activation.
Forty pre-cutoff document operations reconstruct nine existing documents:
full writes, successful exact replacements, and four explicitly recorded copies
from retained subagent artifacts. The copied source artifacts are preserved under
`sources/`; their original paths and SHA-256 values are in the history.
Failed edits are skipped; replacement matching and non-overlap are checked.
No recorded shell command is executed by the verifier.

Run from the repository root:

```sh
timeout 20 python3 docs/design/reviews/eve02-evidence/verify.py
```

Result: **PASS — all nine reconstructed pre-bootstrap documents are byte-identical
to the current documents**. No restoration was necessary. The EVE-02 review and
this evidence directory are additions, not changes to the prior research.

## Authorization record

`bootstrap_actions` contains all 54 parent tool calls after the cutoff through
the evidence extraction attempt, including full shell arguments. Inspection
found no Git identity/remote configuration or Git initialization commands.
Workspace creation uses ordinary shell file writes; the MSRV copy is under
`/tmp/wisp-msrv`. The rehearsal reviewer reports that it executed no shell or
Git commands. This is evidence of the recorded actions, not an assertion about
unrecorded external processes. No Git identity, remote, or repository was created.

## Corrections to the earlier claim

- Filesystem timestamps were displayed in local time (UTC+1), whereas session
  timestamps are UTC. The last EVE-01 copy was at **18:04:44Z / 19:04:44 local**;
  scaffold creation was at **18:08:55Z / 19:08:55 local**. The earlier mixed-time
  ordering argument is withdrawn in favor of the reconstruction above.
- The prior aggregate digest was only a current-state checksum, not historical
  proof. It also predates the added EVE-02 review/evidence files.
- The reviewer independently inspected sources but did not execute Cargo. The
  detached auditor did independently execute and pass the Cargo checks.

These records establish preservation through recorded operations and retained
source artifacts; they are not a signed filesystem snapshot or a Git diff.
