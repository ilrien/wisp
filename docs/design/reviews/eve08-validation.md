# EVE-08 verification checklist

Candidate, not audit approval. No Git repository/commit exists.
Independent round-1 review returned BLOCK on one P1 (reopen_file namespace
durability, `eve08-journal-review.md`); it is fixed: `reopen_file` now syncs
the parent-directory entry before exposing the writer, with the real-file
lifecycle test updated and all gates rerun. No other review changes.

| Objective | Implementation and evidence |
|---|---|
| Authoritative typed journal with format version | journal.rs: magic/version/session header, bounded length frames, checked EventEnvelope decoding |
| Sequence and branch/parent fields | Dense session-wide sequence validation; decoder checks earlier parent, dense history proves existence; original branch/parent preserved |
| Original durable custom bytes | JournalRecord retains raw input, replay never re-encodes; tests include whitespace, unknown extension metadata, all payload byte values, provenance |
| Durable acknowledgement | Private-construction DurableReceipt after write_all, flush, sync_all; header/file/parent directory synced at creation |
| Fan-out ordering | append_and_publish commits first; live failure remains separate from durable receipt; failed I/O cannot fan out |
| Round-trip/reopen | Memory adapter and real temporary-file tests compare original bytes/order/branch/parent; append after replay |
| Rejected writes never acknowledged | Validation rejects without I/O; partial write, flush and sync failure tests return errors, preserve durable high-water, poison writer and leave spine untouched |
| Lifecycle limits | Strict malformed/torn/version/order reopen checks; complete unacknowledged tail reconciles by synced reopen high-water, not retry |

## Gates

Both `timeout --kill-after=5s 660s bash scripts/verify.sh` and the same
command with `bash -x` pass fmt, check, clippy, test, MSRV. Logs under
`eve08-evidence/` record exact commands and results: 69 workspace tests,
zero failures, including eight journal tests. One initial Clippy failure
(io_other_error in test fixture) was fixed using the MSRV-supported API.
The reviewer P1 (parent-directory sync on reopen_file) is repaired in
journal.rs; the real-file test documents the failed-creation stand-in.

`sha256.txt` is current-state provenance only, not historical proof. Verify
from repo root with `sha256sum -c docs/design/reviews/eve08-evidence/sha256.txt`.

## Scope boundaries

Exclusive writer ownership is a caller precondition; advisory locking and
torn-tail repair are EVE-09. Journal format is length-framed rather than JSONL
so original input whitespace is retained; partial-frame recovery replaces the
earlier architecture's partial-line wording. Per-record sync is group size 1.
Quota/rollover, relaxed durability, full branch policy and journal-to-live resync
remain later milestones. No deletion/repair/export of real history performed.
Custom payload schema is plugin-owned, provenance is required, envelope schema
is checked exactly; no plugin reducer compatibility is implied.
