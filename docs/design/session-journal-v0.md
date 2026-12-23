# Authoritative session journal v0 — EVE-08

The journal, not live delivery, establishes durable session facts. This module
is a synchronous storage primitive; host locking and torn-tail repair are
EVE-09, quota/segments/reservations are EVE-10–12. Until locking exists the
caller MUST provide exclusive writer ownership; this is not a multi-process
safe session manager.

## Format and preservation

One file per session: eight-byte magic/version `EVEJ 00 00 00 01`, followed by
a big-endian u16 session-ID byte length and its validated ASCII bytes. Each
record is a big-endian u32 byte length followed by exactly that many original
EventEnvelope JSON bytes. Envelope length is 1..=1048576. File format version
1 is separate from envelope schema 0.1; unknown versions fail explicitly.
There is no decode/re-encode on persistence or replay: whitespace, unknown
optional metadata, opaque custom payload bytes, plugin namespace, schema,
branch, parent and session-wide sequence survive byte-for-byte
(`real_file_round_trip_reopen_and_create_new_preserve_original_bytes`,
`original_custom_bytes_branch_parent_and_dense_order_survive_reopen`).
Custom entries
must carry plugin provenance; payload-specific versioning remains plugin-owned.

This length-delimited format deliberately accommodates JSON whitespace inside
an original envelope. The architecture's earlier partial-final-line recovery
wording will apply to partial-final-frame recovery in EVE-09. No repair,
truncation, migration or automatic history deletion occurs in EVE-08.

## Ordering and validation

Sequences are dense and session-wide across all branches, beginning at 1.
The caller supplies the expected next sequence; the journal checks it. A parent
must be an existing earlier session sequence (dense history makes that check
constant-space); branch IDs are preserved, not rewritten. Full branch-head or
active-branch reducer policy belongs to later session management. Root records
may omit parent; this primitive does not infer parent links.

Validation occurs before writing: size, envelope/schema, session, dense
sequence, parent, and custom plugin provenance. Failed validation leaves the
writer usable and sends no success receipt
(`validation_rejections_do_not_write_acknowledge_or_poison`, which drives
every one of those refusals and asserts no bytes were written, no
receipt issued, and the writer still unpoisoned). Exhausted sequence space
refuses.
Reopen streams bounded frames and validates the same invariants, without
loading the entire history or maintaining an unbounded branch index.

## Durable acknowledgement and fan-out

`append` writes a complete length/body pair, flushes and calls storage
`sync_all`; only then does it advance durable high-water and return a private-
construction receipt containing the original typed record
(`successful_sync_precedes_live_delivery_and_live_failure_keeps_receipt`).
Per-record sync is
v0's group-commit size of one. The file constructor syncs its header and parent
directory before returning; `reopen_file` re-syncs the directory entry before
exposing the writer, closing the failed-creation lifecycle where a valid file
exists without a durably established namespace entry
(`create_refuses_existing_history_and_replay_io_failure_poisoning_is_explicit`
proves the creation half — an existing history is refused and the bytes
untouched). **What no fixture can show:** the directory `fsync` itself. The
parent directory is opened and synced through the filesystem, not through the
injectable storage seam, so the reopen path is exercised but its namespace sync
is a code-level guarantee, not a test-observed one. The generic storage
trait is a trusted adapter: its sync implementation MUST honestly provide the
durable-prefix guarantee.

`append_and_publish` performs the same durable append, then calls the bounded
spine. Its result has two distinct parts: a durable receipt and a fallible live
publication result. A live delivery error (closed/wrong-session spine or counter
exhaustion) never becomes an append error: callers must NOT retry a committed
fact. A gap is recoverable from journal replay. Failed write/flush/sync never
invokes fan-out and never returns a receipt.

Any storage failure poisons the current writer
(`write_flush_sync_failures_never_ack_or_publish_and_poison_writer`).
Earlier acknowledged records
remain authoritative; this object will not overwrite/retry an uncertain tail
(`complete_unacknowledged_tail_is_reconciled_not_auto_retried`).
A failed sync can leave a complete but unacknowledged record on disk: absence
of an acknowledgement does not prove absence of a fact. Reopen validates the
whole physical prefix, syncs it before admitting new appends, and exposes its
high-water so the host reconciles uncertain outcomes rather than replaying
external effects. A truncated or malformed frame refuses reopen
(`malformed_versions_lengths_tails_and_order_refuse_reopen_without_repair`),
pending
EVE-09 recovery — which has since shipped in this same crate, and whose
fixtures now cover the repair itself: every torn final frame preserves the
acknowledged prefix
(`every_torn_final_frame_preserves_acknowledged_prefix_and_records_recovery`),
an interrupted repair stays visible in every later replay
(`interrupted_repair_remains_visible_in_every_subsequent_replay`), the
recovered tail is ordered before the first post-repair record
(`recovered_tail_is_ordered_before_first_post_repair_record`), a corrupt
complete frame or a failed intent creation is never truncated away
(`corrupt_complete_frames_and_failed_intent_creation_do_not_truncate`), and
an interruption between intent and truncation retries with full evidence
(`interruption_between_intent_and_truncation_retries_with_full_evidence`).
Storage I/O, corruption, incompatibility and validation errors
remain distinguishable. Filesystem sync assumptions apply; no hardware atomicity
or protection from malicious file modification is claimed.

## Replay and bounds

Replay visits one original record at a time in file order through the captured
high-water. Callback references are borrowed; consumers choosing to copy and
retain history own that memory. A bounded raw frame plus its decoded envelope
is held at once. Journal disk history is authoritative and not size-bounded by
this milestone; admission quota and rollover must precede unrestricted host
use. There is no background task, unbounded queue or implicit effect replay.

Tests use temporary fixture files only and explicit failure-injecting storage,
never real session data or sleeps, and they live in
`crates/corelib/tests/journal.rs` (format, validation, durability) and
`crates/corelib/tests/recovery.rs` (torn-tail repair). Acceptance covers raw
custom-byte reopen, branch/parent/order, malformed/versioned records,
rejected-write receipts, append/flush/sync failure poisoning, and
durable-before-live publication — each named beside the claim it carries
above.
