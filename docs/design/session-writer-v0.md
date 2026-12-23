# Session writer v0 — EVE-09

Companion to `docs/design/session-journal-v0.md` (EVE-08). This milestone adds
mutual exclusion, group-commit durability, explicit relaxed-mode metadata, and
torn-tail recovery. Same lossless policy: acknowledged history is preserved;
admission stops rather than silently sacrificing replay. No real session data
is touched; tests use fixture files only.

## Lock format and second-writer policy

The journal file and its lock are separate files: `<name>` (journal, any
extension chosen by the host) and `<name>.lock`. The lock file is a
**persistent companion inode**: created if absent, never unlinked, renamed or
replaced while any writer may exist
(`the_lock_file_is_the_same_inode_across_a_release_and_reacquire` — the same
inode before and after a release, the file outliving every writer, and the
stale record surviving as evidence; the classic unlink-and-recreate fix is
what that fixture exists to reject). Mutual exclusion is granted exclusively
by the kernel (`flock`-style exclusive advisory lock via `try_lock_exclusive`):
a second `acquire` fails with `LockError::Held` while any descriptor is held, exactly
like `O_EXCL` would — but without an unlink race. **"Any descriptor" means
any**: the kernel lock attaches to the *open file description*, so a forked
child that inherited the descriptor keeps the lock alive after the parent
drops its own, until it execs (the descriptor is `O_CLOEXEC`, so it does not
survive the exec). That is the guarantee working, not failing — it is why a
process that dies takes nothing with it but a still-living child keeps
holding the lock — and it is why a test harness in this repository retries a
bounded 5s after a release rather than assuming the next acquire wins
(`stale_identity_never_overrides_live_kernel_lock`, where a stale record is
evidence and never a takeover).

The owner record `{ pid: u32, boot_id: u64, heartbeat_nanos: u64, owner_hint:
u64, magic: "EVELOCK\x01" }` (36 bytes, little-endian fields, fixed 36-byte
length) is written AFTER acquisition and is DIAGNOSTIC ONLY: it can never
grant or deny ownership. Specifically there is no stale takeover: a dead PID,
a foreign boot identity, or an ancient heartbeat does NOT authorize removing
or overriding a held lock, because a PID probe cannot distinguish a live
holder from a recycled PID and /proc probing is unreliable under containers.
Stale detection remains valuable for operator diagnostics: `LockError::Held` carries
the on-disk record verbatim (typed `Held(Option<LockOwner>)`), so the host can
see the likely previous owner. Crash recovery needs no theft: when the owner
process dies, the kernel releases its descriptor and the next acquirer takes
the SAME inode's lock, reading the stale record into `replaced_owner` as
evidence (`process_exit_releases_lock_without_unlink_or_pid_guessing`).
A corrupt or partial record refuses acquisition with `LockError::Corrupt`,
and the bytes are preserved byte-for-byte, never auto-deleted. The error
carries a *bounded* excerpt — one record plus the one byte that proves the
record is longer than it should be, not the whole file — so a corrupt
record of any size costs the caller the same 37 bytes of evidence
(`corrupt_metadata_is_bounded_and_preserved`, which feeds a 1000-byte
file and requires the error back to be exactly that bound). The
variant names were wrong here for a while — this document said `LockHeld` and
`LockCorrupt`, which are not types, while the same paragraph cited
`Held(Option<LockOwner>)` correctly — and no test covered a corrupt record at
all, so nothing would have caught it.

The preservation is an ordering property, not a promise: `acquire` reads the
owner record with `?` *before* it writes its own. Swallow that read error, or
move the write ahead of it, and the evidence is silently replaced by a record
for a process that never ran. All of it is measured
(`a_corrupt_lock_record_refuses_acquisition_and_is_never_clobbered`; the four
corrupt shapes each leave the file byte-identical). A short record, a well-sized record with the wrong magic, the magic at the
wrong offset, and a 100 000-byte file are all refused, the last with only
`RECORD_LEN + 1` bytes carried into the error, so a hostile lock file is never
read whole. Two boundaries are as load-bearing: an *empty* lock file is a
first acquisition rather than damage, and a well-formed 36-byte record is
accepted with its previous owner kept as evidence, never as a takeover.

The lock file and its parent directory entry are synced before any journal
append is allowed.

Holding the lock does not depend on wall-clock renewal; `renew(heartbeat)`
updates the diagnostic field through the owned descriptor and fails closed
(poisoned) on storage error, without ever releasing the mutex. **What no
fixture can show:** the storage-error half. The owner record is written
straight to the owned descriptor with no injectable seam, so that failure
path is a code-level guarantee; what *is* observed is that a heartbeat
round-trips exactly and never releases the lock
(`second_writer_refused_and_heartbeat_round_trips_exactly`).
`Drop` closes
the owned descriptor (releasing the kernel lock); the file itself remains.

## Group commit and relaxed mode

`WriteMode::Strict` (default) fsyncs the journal on every append (group size
1, identical to EVE-08's per-record sync). `WriteMode::Relaxed` flushes each
append and fsyncs when a byte-threshold OR a record-count threshold is
reached, or on explicit `commit()`
(`byte_threshold_and_explicit_group_each_sync_once`). The acknowledgement type distinguishes
durability un-fakeably: `Ack::Durable` (private-construction receipt, strict
or group path), `Ack::FlushedNotDurable(record)` (flushed, may be lost in a
crash), and `Ack::GroupDurable(GroupReceipt)` (threshold sync committed this
record and every earlier flushed frame). `GroupReceipt` has private fields and
no public constructor, so a flushed record can never be re-wrapped into a
durable acknowledgement by application code
(`group_receipt_is_opaque_to_application_code`,
`flushed_record_cannot_fabricate_group_durable`). The mode is persisted as journal
metadata (below) so reopen reports the true durability boundary; reopen
reports the durable high-water and the written high-water separately
(`relaxed_thresholds_reopen_and_durable_high_water_are_distinct`).

Mode is recorded in an EXPLICIT length-delimited header metadata region
(journal framing version 2): after magic/version/session, a u16 BE metadata
length (capped at 4096 bytes) followed by exactly that many opaque bytes. The
writer layer owns 17 of them: one byte mode tag (0x00 strict, 0x01 relaxed)
plus the 8-byte big-endian byte threshold and 8-byte big-endian record
threshold (relaxed only). Parsing never infers metadata from frame bytes: v1
files consume no metadata and read as strict; v2 files reject oversized or
truncated regions and unknown tags as typed errors (`UnsupportedMode`,
`InvalidMetadata`)
(`literal_v1_fixture_and_v2_metadata_never_probe_frame_bytes`,
`every_partial_v2_header_is_rejected_and_unknown_metadata_is_typed`).
The 4096-byte cap is enforced at two independent sites — the create path
and the reopen path — and both edges of it are measured
(`metadata_region_cap_accepts_4096_bytes_and_refuses_4097`): a region of
exactly 4096 creates, round-trips byte for byte, and does not desync the
frame walk, while 4097 is refused at create *and* on reopen of a file whose
length field merely claims it. That reopen case asserts the refusal
*reason*, not just that it failed, because a file declaring 4097 while
holding 4096 would otherwise be caught by the short read that follows — a
different error which would leave the cap unenforced on the read path and
say nothing about what a hostile file can make the reader allocate. Mode
changes after reopen are
refused (`ModeMismatch`) in **both** directions, because switching
durability semantics mid-history without an explicit operator decision
would make acknowledgement meaning ambiguous.

The tightening direction is the one that matters and the one that had no
fixture. Re-reading relaxed history as strict does not misreport anything
already written — reopen syncs the physical prefix either way — it changes
every *later* receipt: a strict writer returns `Ack::Durable` per append
and discards the persisted thresholds, so acknowledgements issued after the
switch stop being comparable with the ones already handed to callers. A
check refusing only a loosening request would permit that and pass every
existing fixture, since they all go the other way. The refusal is also
required to be pure — the bytes on disk are unchanged, the lock is
released, and the journal still opens under its true mode
(`a_relaxed_journal_refuses_reopen_as_strict_and_the_refusal_is_pure`).

## Torn-tail recovery

Recovery is explicit (`Journal::recover`, file adapter only) and performed
under the session lock. Planning is read-only: only a truncated final frame
(clean EOF after a complete prefix; `Corrupt("truncated frame/header")` with a
validated complete prefix) qualifies. Invalid complete frames, malformed
lengths, partial headers and I/O errors abort recovery with the file
untouched. Before any truncation, a 32-byte intent record is appended and
fsynced to the sidecar `<path>.recovery` and the parent directory is synced:
magic `EVERCV01`, retained bytes (u64 BE), original bytes (u64 BE), last
complete sequence (u64 BE, 0 = header only). Only then is the journal
truncated to the last complete frame boundary and the truncation fsynced. A
partial (unaligned) intent record — a crash mid-write to the sidecar — blocks
automatic recovery AND subsequent opens (`Corrupt`); an operator reconciles.
That sentence used to cite `interruption_between_intent_and_truncation_retries_with_full_evidence`,
which proves the opposite case: it writes a *complete, aligned* record and
requires `recover` to succeed and retry the repair. The aligned case is the one
that must not block, or a legitimately interrupted repair would become
unrecoverable without an operator. The unaligned case — the actual crash
mid-write — had no fixture at all, and every evidence fixture that did exist
went through one call site while this section names three.

Sidecar evidence is validated structurally (magic, ordering, alignment, 64 KiB
cap) at open time even on clean journals: `reopen_file`, `recover`, and the
new-file `LockedSessionWriter::create_or_recover` branch refuse
an invalid sidecar rather than ignore it
(`facade_refuses_partial_or_invalid_recovery_evidence`,
`facade_create_refuses_orphan_sidecar_and_syncs_namespace`,
`an_unaligned_or_oversized_recovery_sidecar_refuses_every_open_path` — a half
record, a record plus a fragment, wrong magic, reversed ordering, and a sidecar
one byte over the cap, each refused through all three paths with the journal
left exactly as found, because a repair over unresolved evidence would destroy
the crash's own artifact).

Two boundaries matter as much as the refusals. An aligned, valid record must
*not* block, so that fixture uses one torn journal and varies only the sidecar's
alignment — which makes the refusals a judgement about the evidence rather than
about a broken journal. And the cap is `>`, not `>=`: exactly 64 KiB is
structurally valid.

Alignment is checked twice, at load and again against the sidecar's on-disk
length before a new intent is appended. That redundancy is why a single-site
regression is masked: removing either check alone changes nothing, and only
removing both lets an unaligned sidecar through. The tests pin the property,
not one line. A non-empty orphan sidecar with no
journal refuses creation (no phantom tails); a missing sidecar is clean history.

Repair evidence is never silently forgotten: the loaded sidecar history is
emitted by EVERY subsequent `replay` as typed `ReplayItem::RecoveredTail
{ dropped_bytes }` notices
(`interrupted_repair_remains_visible_in_every_subsequent_replay`),
positioned before the first post-repair record
(`recovered_tail_is_ordered_before_first_post_repair_record`)
(end-of-stream for an empty journal). Replay order is interleaved: prior
records, then each tail whose retained boundary has been passed, then
post-repair records. New-file creation shares the EVE-08 namespace rule:
the journal header is file-synced and its parent-directory entry is synced
before the writer is exposed, so the first durable acknowledgement names a
file the directory survives a crash to name. An interrupted repair — intent recorded
but truncation not (yet) done — is retried by the next `recover` call, which
appends a second complete intent record; interruption after truncation leaves
the notice permanently visible through replay via the sidecar. Truncation
preserves the last acknowledged durable prefix by construction: only bytes
after the final complete frame boundary are removed
(`every_torn_final_frame_preserves_acknowledged_prefix_and_records_recovery`,
`locked_facade_second_writer_preserves_acknowledged_prefix`,
`failed_group_sync_preserves_prior_acknowledged_prefix_and_poisoning`).
Torn data is never
replayed, never re-encoded, never silently ignored. Complete unacknowledged
frames that survived a failed sync are reconciled by reopen's
validate-and-sync, not silently retried
(`complete_unacknowledged_tail_is_reconciled_not_auto_retried`,
`create_refuses_existing_history_and_replay_io_failure_poisoning_is_explicit`).
