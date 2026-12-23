# EVE-10 Review — Lossless Segment Rollover and Bounded Replay

**Verdict: BLOCK** — one must-fix invariant violation (empty sealed segment bricks reopen). All other scoped checks pass or deviate only non-blockingly.

## Scope checks

- (1) `crates/corelib/src/segments.rs`: dense `seg-{index:06}.evej` chaining, start-at-1 (`list_segments`), gap refusal, pre-validation before file creation, `create_new` + header/parent-dir sync, lazy bounded replay with in-progress drain — correct by inspection.
- (2) `crates/corelib/src/journal.rs` + `writer.rs` continuation variants: `create_continuing_with_extension`, `reopen_continuing`, `recover_continuing`, `replay_continuing`, `reopen_file_continuing`, `SessionWriter::create_continuing` / `replay_continuing` all thread `prev_high`, refuse terminal predecessor, enforce intra-file density via unchanged `checked_event`/`next_record`. Start-at-1 forms delegate with `None` (`Journal::reopen`, `replay`, `recover`, `reopen_file`, `SessionWriter::create`) — single-file behavior preserved.
- (3) `crates/corelib/tests/segments.rs` (6 tests): byte-exact cross-segment replay vs single journal is proven; visible version failure is proven for `Envelope` + `FormatVersion`; incremental test proves prefix + reusability but does not instrument file opens, so lazy-open is implemented but not proven; gap, reopen-density, and no-empty-on-reject are proven.
- (4) `docs/design/segment-rollover-v0.md`: matches on layout, no-manifest dense order, seal-then-`create_new` frame-atomic rollover, incremental `SegmentSummary`, bounded one-frame replay, no-delete. Two deviations noted: floor wording and index-naming (see BLOCKERS / notes). No `read_to_string` / whole-file `read` / `collect`-all in segment code (verified by search); indexing and replay use bounded per-frame walks.

## BLOCKERS

### BLOCKER 1 (P0): Rollover on an empty head leaves an empty sealed segment that refuses reopen
- Location: `crates/corelib/src/segments.rs:180-196` (append budget check unconditionally calls `rollover()`), `crates/corelib/src/segments.rs:200-233` (rollover pushes new empty head, old head stays empty sealed), `crates/corelib/src/segments.rs:423-427` (open rejects empty non-head with `SequenceOrder`).
- Evidence: append computes `active_len + need > max` and rollovers even when `head.count == 0 / base_sequence == None`. The prior head then violates the opener's own invariant "only the head may be empty". Next `create_or_recover` fails, bricking an otherwise lossless set.
- Reachable: allowed `MIN_SEGMENT_BYTES = 64` (`segments.rs:35-36`) with any typical envelope (header ~39 bytes + ~150-byte frame > 64) rollovers on the very first append; likewise `max_segment_bytes = 300` with a large-but-legal envelope up to `MAX_ENVELOPE_BYTES` (1,048,576) does the same. Spec requires single oversized frames be "admitted whole into a fresh segment" and that an empty trailing segment be accepted as head — current code creates a *second* fresh segment and abandons the first as empty-sealed.
- Spec contradiction: `docs/design/segment-rollover-v0.md` ("crash after `create_new` but before first frame leaves an empty trailing segment ... it is not deleted" / "only head may be empty" implication) plus `segments.rs` invariant above.
- Smallest fix: in `SegmentSet::append`, skip rollover when the active head is still empty (`count == 0`), admitting the frame into the current head even if over budget; alternatively raise/validate `max_segment_bytes` against actual header + frame, but skipping rollover on empty head is minimal and preserves small-segment tests.

## Non-blocking notes (not blockers)
- Floor `MIN_SEGMENT_BYTES = 64` does not implement spec's "large enough for one maximal frame plus header" and does not prevent header+first-frame rollover; BLOCKER 1's fix subsumes the liveness risk. Spec floor sentence needs revision if small test segments (e.g. 300) remain legal.
- Version errors do not name the offending segment index (`segments.rs:397-407` returns `ForeignSession` / `FormatVersion(v)` / `Corrupt("segment writer metadata mismatch")` with no index; `segments.rs:379,383,413` propagate `JournalError` unwrapped), contrary to spec's "naming the offending segment index". Failures are still visible/typed, so not data-loss; recommend index context as follow-up, not merge-block.
- `rollover()` reuses `"segment gap refuses open"` for `path.exists()` (`segments.rs:208-211`); misleading message, correct `Corrupt` kind. Recommend distinct message.

**BLOCKERS: 1 (see above).**