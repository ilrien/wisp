# EVE-10 validation

## Objective mapping

- Lossless rollover, authoritative history retained: `SegmentSet` seals the
  active head (commit + file sync + parent-dir sync) and creates the next
  dense index before an over-budget append; frames are never split and no
  segment is ever deleted, truncated, renamed, or rewritten
  (`crates/corelib/src/segments.rs`: `append`, `rollover`).
- Incremental indexes, no whole-history reads: `SegmentSummary` carries only
  index/base/count/bytes, built by bounded per-frame walks; `read_to_string`
  and whole-file reads appear nowhere in segment code.
- Byte-exact replay across boundaries: `rollover_is_lossless_and_byte_exact_across_segments`
  replays 12 records over 6+ segments and asserts equality with both the
  admission-order bytes and a single-journal replay.
- Incompatible versions fail visibly: future-schema envelope rejected with
  `Envelope(IncompatibleSchema)` before any file creation;
  hand-patched format version 99 fails open with `FormatVersion(99)`
  (`incompatible_versions_fail_visibly`).
- Incremental consumption: `replay` takes a `bool` visitor, opens segment
  files lazily, and opens no further files after the consumer stops; early
  stop yields exactly the consumed prefix and the reader stays usable
  (`incremental_replay_stops_between_segments_and_stays_usable`).

## Base-relative journal core

Per-file dense-from-1 checks cannot hold continuations, so creation, open,
recovery planning, and replay take the predecessor top as their starting
expectation (`create_continuing_with_extension`, `reopen_continuing`,
`recover_continuing`, `reopen_file_continuing`, `plan_recovery_continuing`,
`replay_continuing`, `SessionWriter::{create_continuing, replay_continuing}`).
The start-at-1 forms delegate with no predecessor; single-file behavior is
unchanged (all 89 pre-existing tests pass unmodified).

## Gates

`bash scripts/verify.sh`: PASS fmt, check, clippy, test, msrv.
96 workspace tests pass (89 pre-existing + 7 new segment regressions), 0 fail.
Evidence: `docs/design/reviews/eve10-evidence/{gates.log,gates-traced.log,sha256.txt}`.

## Review rounds

- Round 1 (`eve10-review.md`): BLOCK — rollover on an empty head left an
  empty sealed segment the opener refuses, bricking reopen.
- Fix: `append` skips budget rollover when the head is empty (oversized first
  frames admitted whole); distinct `"segment file already exists"` message;
spec + `MIN_SEGMENT_BYTES` docs updated; new regression
  `oversized_first_frame_is_admitted_without_sealing_an_empty_head`.
- Round 2 (`eve10-review-round2.md`): OK, no blockers. Gates rerun 5/5 PASS
  after the fix (96 workspace tests: 89 pre-existing + 7 segment).
  Deferred non-blocker: version errors do not name the offending segment
  index (typed and visible; follow-up, no new error taxonomy in this
  milestone).
