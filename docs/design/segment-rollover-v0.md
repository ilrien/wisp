# Lossless segment rollover v0 — EVE-10

Companion to `session-journal-v0.md` (EVE-08) and `session-writer-v0.md`
(EVE-09). This milestone adds size-triggered rollover without deleting
authoritative history, plus incremental indexes and bounded replay. Same
lossless policy: acknowledged facts are never retired, rewritten, or
re-encoded by rollover; saturation is reported, not solved by deletion.
Quota accounting over the retained segments is EVE-11. No real session data
is touched; tests use fixture directories only.

## Segment set layout

One segment set per session is a directory chosen by the host (e.g.
`<name>.segments/`). Inside it, sealed and active segments are files named
`seg-{index:06}.wispj` with dense `index` starting at 1 (`seg-000001.wispj`,
`seg-000002.wispj`, …). There is no manifest file: the dense numeric order IS
the manifest, so there is no second source of truth to reconcile after a
crash. Gaps in the numeric order refuse to open (missing history is a visible
error, never a silent skip) (`gap_refuses_open`). Lock (`*.lock`) and
recovery (`*.recovery`) sidecars live next to their segment, never inside
another segment's bytes.

**A stray file is refused, not ignored.** An earlier revision of this
document said unknown files were "ignored only if they do not match the
`seg-*.wispj` pattern". That was false, and the false part is the
consequential part: nothing silently skips an unrecognised name, because
the quota scan has to classify every byte in the session root before it
can bound the budget. It knows six classes — `seg-*`+`.wispj`,
`*.recovery`, `*.lock`, `snap-*`, `*.tmp` (and session-state scratch),
`*.cache` — and answers `Corrupt("foreign file in session root")` for
anything else. So `README` dropped beside the segments refuses the open
rather than being skipped.

Matching the pattern and being accounted for are different questions, and
the answer to each is measured
(`stray_files_are_accounted_or_refused_never_ignored`): every accounted
sidecar class leaves history untouched; `seg-abc.wispj` is classified as a
segment but rejected by the lister's digit rule, so it is accounted and
never indexed; `README` and `notes.txt` refuse; a plain subdirectory is
walked and costs nothing; and a *directory* named `seg-000009.wispj` is
recursed into before it is classified, so nothing accounts for it and the
lister sees a gap where the file would have been. Matching the pattern is
necessary but not sufficient to be seen.

Each segment is a complete self-validating journal file in the EVE-08/EVE-09
framing: magic `EVEJ`, u32 BE format version, u16 session header, optional v2
metadata region, then u32-BE-length-delimited original envelope bytes. Every
segment repeats the session ID, format version, and writer metadata, so any
segment opened alone still validates ownership and mode. All segments in a
set must carry the same session, the same format version, and byte-identical
v2 writer metadata; a mismatch fails the open visibly rather than replaying a
mixed history. The three errors are not interchangeable, and each is its own
branch: a session mismatch is `ForeignSession`, a version mismatch is
`FormatVersion`, and a metadata mismatch is
`Journal(Corrupt("segment writer metadata mismatch"))` — **not** the writer's
own `ModeMismatch`/`InvalidMetadata`, which compare a *requested* mode against
the persisted one and say nothing about a set that disagrees with itself
(`segments_disagreeing_on_writer_metadata_refuse_to_open`, which splices a
relaxed-mode segment into a strict-mode set, opens both source sets first so
each segment is provably well-formed on its own, and requires the mixed set to
refuse with the metadata error and to replay nothing).

Sequences are session-wide, so a continuation segment's first record does not
start at 1. The journal's density check is therefore base-relative: creation,
open, recovery planning, and replay all take the predecessor top as their
starting expectation (the start-at-1 forms delegate with no predecessor).
Intra-file density is still enforced from that base, and a terminal
predecessor refuses. Single-file behavior is unchanged.

No segment is ever deleted, truncated (except EVE-09 torn-tail repair of the
active tail), renamed, or rewritten by rollover. Sealed segments are
read-only by convention: once sealed, only `reopen`/`replay` touches them.

## Rollover boundary rule

Rollover is size-triggered and frame-atomic. The set is configured with
`max_segment_bytes: u64` (floor 64; creation rejects smaller values, naming
the config rather than surfacing later as a failed append). Before an append
that would make the active segment exceed `max_segment_bytes`, the writer
seals the active segment (flush + `sync_all` + parent-dir sync, exactly the EVE-08
namespace rule) and creates the next index with `create_new` (header file-sync
+ parent-dir sync before exposure, the EVE-09 facade rule). The pending frame
goes wholly into the new segment; frames are never split across segments
(`rollover_is_lossless_and_byte_exact_across_segments`, which replays a
multi-segment set and a single journal built from the same envelopes and
compares raw bytes plus sequences). An
empty head never triggers rollover — only the trailing segment may be empty,
so sealing an empty head would brick the set; an oversized first frame is
admitted whole into the current head
(`oversized_first_frame_is_admitted_without_sealing_an_empty_head`).
A refused append or rollover leaves no empty segment behind
(`rejected_inputs_leave_no_empty_segments`).

**The floor is not "a header plus a minimal frame."** An earlier revision
said 64 was room for a header plus a minimal frame. It is not, and the
number is a conservative floor rather than a derived one: the smallest
envelope that can exist is 95 bytes, already past it, and the quota's own
per-segment header allowance is 256. A set configured at 64 therefore
degenerates to one frame per segment, and it is the oversized-first-frame
rule above that keeps such a set usable at all. Both edges of the floor
are measured, since every other fixture configures 300
(`the_segment_size_floor_is_sixty_four_and_is_below_one_frame`): 0, 1, and
63 refuse; 64 and 65 are accepted; and at the floor three minimal frames
seal three segments and still replay dense.

Sequences stay dense and session-wide across the boundary: the first sequence
of segment N+1 is exactly one past the last sequence of segment N. The first
segment starts at 1. Rollover never resets, skips, or reuses a sequence. A
crash between seal and create leaves a sealed prefix plus no next segment;
recovery reopens the sealed prefix and creates the next segment on the next
append (`reopen_continues_dense_history_across_rollover`). A crash after
`create_new` but before the first frame leaves an empty
trailing segment (header only); open accepts it as the active head and the
next append continues there — it is not deleted
(`an_empty_trailing_segment_is_kept_and_the_next_append_continues_in_it`,
which builds that exact artifact from `create_new` plus a strict-mode
header and requires the segment to survive the open, be indexed as an
empty head, and receive the next append at a dense sequence).

## Incremental index (no whole-history reads)

Opening a set builds an in-memory index `Vec<SegmentSummary>` with one entry
per segment: `{ index, base_sequence: Option<Sequence>, count: u64,
bytes: u64 }`. The builder scans each segment by reading its header plus
per-frame u32 lengths only (bounded 1..=1_048_576 reads, exactly the journal
framing walk), never `read_to_string` and never retaining whole envelopes.
Both edges of that bound are measured
(`a_frame_exactly_at_the_cap_is_decoded_and_one_byte_over_is_refused`): a
frame declaring one byte over the cap is refused as `RecordSize` before
anything is decoded, and a frame declaring exactly the cap is *read* and
fails at the decode instead. That second half is the one worth having —
every earlier fixture declared only 0 or one byte over, so a cap written
`>=` rather than `>` would refuse a maximum-legal frame and pass anyway.
Both fixtures write the bytes their length declares, because a buffer sized
to the declared length *including* its 4-byte prefix leaves the reader four
bytes short, and a short frame is a torn tail, which is repaired rather than
refused.

The bound is an error contract, not a memory-safety property: the length is
checked before the buffer is sized, but a regression there returns the same
`RecordSize` and is only visible as an allocator abort on a smaller host.
The cap is enforced at two sites independently, so removing either one alone
still refuses an oversize frame.
An empty trailing segment contributes `base_sequence: None, count: 0`. The
builder validates dense cross-segment sequences from the frame walk itself;
it does not trust filenames for anything but order.

`read_to_string`, `read`-to-end of a whole segment, and any API that
materializes the full history are forbidden in segment code. The replay path
holds at most one bounded raw frame plus its decoded envelope at a time.

## Bounded replay

Replay is an incremental pull iterator over the indexed set in
(index, file-offset) order, yielding the same `ReplayItem::Record` /
`RecoveredTail` stream as a single journal, with per-segment recovery tails
emitted at their segment boundary position (a torn tail can only exist in the
active head under the single-writer lock, but history loaded from any
segment's sidecar is still surfaced rather than dropped). Consumers may stop
early: iteration opens segment files lazily in order and opens no further
segment files after the consumer returns `false` (the in-progress segment
drains without invoking the visitor)
(`incremental_replay_stops_between_segments_and_stays_usable` — the early
stop yields exactly the consumed prefix and leaves the reader usable). There is no `collect`-all API on the segment reader;
callers that need owned history perform their own explicitly bounded
collection.

`replay_session_dir` is the read path the frontend, CLI, loop, eval,
subagent, and queue all read sessions through, and it promises to take
no session lock, reconcile nothing, and leave the directory alone. That
promise had no fixture, and "leave the directory alone" is the kind of
claim that is easy to state and easy to break, so it is measured
(`replay_session_dir_never_writes_the_session_it_reads`). The proof is
the filesystem's rather than the test's: a read-only descriptor cannot
write, so a replay that succeeds against a `0444` segment inside a `0555`
directory is one that never asked. It then checks the rest against a
writable directory, where a repair would succeed and so be visible: a
torn head is reported and left in place for the writer to reconcile, the
records before the tear are still yielded, and recovery evidence is
emitted as `RecoveredTail` without being rewritten. No lock, sidecar, or
temp file appears in the directory afterwards.

Records from another session fail loudly here rather than leaking across,
and that has a fixture of its own
(`replay_session_dir_withholds_a_foreign_record_before_failing_loudly`).
The guarantee is not that the call fails — the check is deferred to the end
of the segment, so the earlier records of that segment have already been
yielded by the time it does. It is that the foreign record itself is never
handed over: `foreign` is set before the visit is dispatched, and the visit
is guarded by `!foreign`. Dispatch first and check second, and every one of
the dozen callers would already have committed a stranger's event by the
time the error arrived.

The fixture makes that ordering the only thing under test. The foreign
segment is *dense* rather than merely foreign — a real segment is lifted
out of a second session's set and grafted over the host's tail, with the
base sequence read from the writer instead of assumed — so the sequence
check cannot fire first and mask what is being measured. Reading the set as
either session refuses, from opposite ends.

`replay_session_dir` also promises to take no session lock and keep no
quota ledger, and the lock half is a concurrency claim that had no fixture —
it is the one a reader actually depends on, because a reader that took the
lock would block behind any live writer and six call sites could be stalled
by a session being written to. The fixture inverts the usual direction:
rather than proving the lock is exclusive, it holds the set lock from a
separate writer handle and then reads. If the read path wanted that lock it
would fail with `Lock(Held)`; the history comes back whole, and the live
writer still appends densely afterwards, which it could not do if the reader
had taken and released the lock. The no-ledger half is checked by comparing
every file under the session root, the quota root included, before and after
a read (`replay_session_dir_reads_while_a_writer_holds_the_set_lock`).

The same early-stop rule holds for `replay_session_dir`, which is the
entry point the frontend, CLI, loop, eval, subagent, and queue use, and it
had no fixture at all — every other test of that function drove the visitor
to completion. Returning `false` is a resource bound there, not a
convenience: the frontend returns it at `MAX_REPLAY_EVENTS` and flags the
result truncated. Two properties are load-bearing
(`replay_session_dir_stops_early_without_opening_later_segments`). The
segment in progress drains without invoking the visitor, so a consumer
stopping mid-segment is not handed the rest of it. And no further segment
file is opened after the stop — which the fixture attacks by replacing
every segment past the second with garbage, so a walk that kept going
would surface the damage rather than merely waste time. Stopping early has
to mean the tail was never touched.

"An empty (not yet written) directory replays as empty history" names one
case, and it is the one that works. The neighbouring case is not named and
does not behave the same way: a directory that was never created is not
empty, and the segment listing reads it before anything else, so the read
fails. `SessionInfo` in `frontend` maps a journal I/O error to
`HostError::StorageUnavailable`, so asking for the high-water of a session
that has not been written yet reports the storage as unavailable rather than
the session as empty — and six other callers read sessions the same way.
Both are pinned rather than left to whichever happens to be true today
(`an_empty_segment_directory_replays_as_empty_history_and_a_missing_one_errors`):
an existing directory with no segments, or with only a non-segment file, is
empty history and never calls the visitor, while a directory that was never
created is a visible I/O error. Callers rely on that split today, so
changing it is a deliberate act with a test that says so.

**What no fixture can show:** the flush and sync half. The kernel permits
`fsync` on a read-only descriptor, so routing this path through the
syncing reopen changes nothing observable and the assertion would be
false confidence. Three of the four halves are pinned — no write open, no
repair, no evidence rewrite — and the fourth is a code-level guarantee.

Cross-segment reconstruction is byte-exact: concatenating the per-segment
record byte streams in index order equals the single-journal byte stream for
the same admission order. The regression suite asserts this by replaying a
multi-segment set and a single journal built from the same envelopes and
comparing raw bytes plus sequences.

## Version gate

Incompatible record versions fail visibly at open and during replay, never by
skipping (`incompatible_versions_fail_visibly`). Unknown journal format
versions refuse with `FormatVersion`;
envelope decode/schema failures refuse with the existing `Envelope` /
`MissingPlugin` typed errors, naming the offending segment index. A set whose
segments disagree on format version or writer metadata refuses to open even
if each segment is individually well-formed. There is no migration, upgrade,
or downgrade in this milestone; a version bump is a new error, not a silent
reinterpretation.
