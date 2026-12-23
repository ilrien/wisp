# Core snapshots v0 — disposable acceleration caches

Optional, capped, crash-safe snapshots of the core resume state. A snapshot
is a **disposable accelerator**: it may skip journal replay when valid, but
the authoritative journal always remains, and every defect falls back to
full replay. Snapshots never retire history (EVE-10 lossless policy) and
never summarize arbitrary facts.

## Layout

Snapshots live in a sibling directory of the segment set, under the same
session quota root so one ledger charges everything:

```
<root>/core.snapshots/snap-{covered:06}.snap   # one per publication
<root>/core.snapshots/snap-{covered:06}.tmp   # publication scratch
```

`covered` is the journal sequence covered, inclusive. Files are sparse in
`covered` (no density rule); load considers only the latest file — the
numerically highest stem, not the greatest name and not whichever entry the
directory returns first. The store zero-pads to six digits, so `snap-000009`
sorts before `snap-000010` as a string and after it as a number, and every
real publication is padded: the difference is invisible until a name the
store would never produce turns up. It is therefore measured
(`the_loader_selects_the_highest_covered_snapshot_numerically`), with
`covered` taken from what the selected file decodes to rather than from any
path the store reports. A stem that does not parse is never a candidate,
which *is* observable and is now asserted
(`a_malformed_stem_is_skipped_even_when_the_file_behind_it_decodes`: a
perfectly decodable body claiming `covered = 999` under a name the store
would never write loses to the real snapshot, and alone in a directory it
leaves nothing to load at all). Whether the comparison is strictly `>`
stays unobservable — two entries cannot share a stem — and so does the
difference between "skipped" and "ranked last", because the `covered`
cross-check refuses a selected file whose covered disagrees with its stem,
so both answer the same thing. At most
one `.snap` is retained after a successful publication, and that is measured
through the directory rather than through any store report
(`publication_sweeps_every_snapshot_name_and_only_the_newest_survives`).

The sweep and the loader deliberately do not use the same predicate, and
asserting that they differ is the point. `latest` parses each stem as a
number and skips anything unparseable; the sweep matches the name lexically
and removes every `snap-*.snap` except the one just written. A file the
loader would never consider is therefore still swept away — so a sweep that
quietly adopted the loader's stricter rule would begin leaving files behind
that this document says cannot survive. The sweep is equally bounded: a
`.tmp` is not a `.snap` and survives, which is what keeps a crash orphan
chargeable rather than quietly reclaimed, and a file the store has no
business touching is left alone. Crash orphans (a
`.tmp`, or two `.snap` files) stay charged until the next publication or
owner cleanup — temporary space stays charged, never silently freed.

The uncharging side of that is measured separately, because it is the side
that can leak. A publication reserves the new snapshot's cost and then
settles with whatever the sweep actually reclaimed, and that arithmetic has
one correct answer: after a superseding publication the ledger's snapshot
usage must equal the accounted cost of the single file left on disk
(`a_sweep_credits_back_exactly_the_bytes_it_reclaimed`). Report too little and
the session is charged for bytes it no longer holds, so budget drains with
nothing being written; report too much and the budget stops being a bound.

The sibling clause — that a sweep whose unlink *fails* leaves its bytes
charged — is **not** asserted, having been tried. A read-only directory blocks
the publication's own write as well, so the call fails before the sweep runs,
and a real file that cannot be unlinked needs an immutable attribute this
process cannot set.

## Encoding (hand-rolled, no new dependencies)

All integers little-endian. Lengths are `u16` except where noted; ids are
already capped at 128 bytes, reasons are not stored.

```
magic:      8 bytes  "EVESNAP1"
format:     u32      FORMAT_VERSION (= 1)
reducer:    u32      REDUCER_VERSION (= 1)
session:    u16 len + bytes
branch:     u16 len + bytes   (capturing context's branch)
covered:    u64      journal sequence covered, inclusive
payload:    u64 len + bytes   (resume state; len <= max_snapshot_bytes)
checksum:   u64      FNV-1a-64 over the payload bytes only
```

Payload (resume state):

```
calls:      u32 count, then per call:
              u16 len + call id bytes
              u16 len + intent branch bytes
              u8 outcome discriminant (0 Settled, 1 Failed, 2 Unknown)
durability: u8       (0 strict, 1 relaxed)
```

The `u32` count must agree with the entries that follow, and that agreement
is measured in both directions
(`a_call_count_that_disagrees_with_its_entries_is_refused`): a count below
the entry count and a count above it — including `u32::MAX` — are both
refused, while the true count with a repaired checksum still loads.

The agreement turns out to be defended in three independent places, and
only the third is load-bearing enough for a fixture to catch. Reading past
the end runs out of input; an empty id fails id validation; and surplus
bytes left by a short count trip the no-trailing-bytes rule. Relaxing
either of the first two changes nothing observable, so the fixture's value
is precisely that it pins the rule which is *not* redundant.

The checksum is a non-cryptographic integrity check (torn writes, bitrot):
it detects accidental corruption with overwhelming probability and costs no
dependency. It is not an adversary defense — the journal is authoritative,
and a checksum failure only discards a disposable cache.

Bounded I/O: the loader reads at most `max_snapshot_bytes +
MAX_SNAPSHOT_HEADER_BYTES` bytes; anything larger is oversize without further
reads. No `read_to_string`, no whole-file collect beyond that bound. The
constant was `HEADER_BOUND` here, which is not a name in the tree.

The cap itself is enforced on the payload, and the exact edge is measured
rather than assumed (`the_snapshot_load_bound_is_exactly_the_payload_length`).
A snapshot of `N` payload bytes loads at a cap of exactly `N` and is refused at
`N - 1`, so the bound accepts a payload of exactly the cap. The fixture
bisects for the smallest loading cap and then compares it against the payload
length the file itself declares, because a "some boundary exists" assertion
would pass just as happily if the comparison were flipped: the search would
simply find the next edge along. The read allowance and the cap are two
different numbers, and only the cap is observable with a well-formed file —
the allowance is headroom for a damaged one.

## Exact resume-state contents (v0)

The resume state is the materialized view of the journal at `covered`,
produced by the same deterministic scan an owner would run:

- `covered`: the highest journal sequence folded in.
- `calls`: every call id with a `CallAdmitted` intent in the reduced
  frames, sorted by call id, with the intent's branch and the outcome.
  An earlier revision said the outcome is the `CallSettled` discriminant
  "when a terminal record for the call sits at sequence ≤ `covered`, else
  `Unknown`". There is no such sequence comparison in the reducer:
  terminals are collected from every frame it is given, and `covered` is
  the highest sequence among them, so a terminal can never sit above
  `covered`. The rule is **absence**, not a bound — a call with no
  terminal in the reduced frames is `Unknown`, in flight at the snapshot.

  That distinction matters because the reducer is handed frames rather
  than a sequence number, so "at the snapshot" is decided entirely by
  which frames it received. It is therefore measured
  (`a_call_is_unknown_until_its_terminal_is_inside_the_reduced_prefix`): the
  same call is `Unknown` from a prefix that stops before its settlement and
  `Settled` once the settlement is included, and each of the three
  discriminants is checked on a call that really has it — the lifecycle has a
  settled call, a failed one, and an intent-only one, so a reducer that
  flattened the outcome to a single value would pass an assertion on the
  settled call alone.
- `durability`: a **caller-declared** policy (strict/relaxed), one byte.
  This is the one field not folded out of the frames: `reduce_resume_state`
  takes it as a parameter, and nothing derives it from the session it is
  reducing. In-tree, `strict` is the only value ever produced — the reducer
  is called only from tests, all of which pass `false`, and the sole
  production caller (`soak::scenario`) hand-builds its state with
  `relaxed: false`. A session running relaxed and publishing through a
  caller that passed `false` would produce a snapshot claiming `strict`, so
  this field carries a caller's claim rather than a measured fact.

  Both values round-trip through the file
  (`the_durability_byte_round_trips_both_policies`), including the case that
  matters most: a relaxed state republished over a strict one at the same
  `covered` still reads back as relaxed rather than reverting to a default.
  Losing the byte would make every snapshot in a relaxed session claim to be
  strict — the opposite error, and the one a host would trust. The
  decoder's tolerance of any non-zero byte rather than only `1` is **not**
  asserted: the byte sits inside the payload, so damaging it trips the
  checksum first, and reaching that branch needs a hand-recomputed
  checksum.

Only consumers implementing the same versioned deterministic reducer are
promised equivalent reconstructed state. External effects,
nondeterministic plugins, ephemeral live notifications, and raw custom
entries are not replayed and not summarized: custom entries are invisible
to the reducer and retained byte-exact in the journal.

"Invisible" pulls in two directions and only one of them is benign. A
custom entry is invisible to the *calls* map — it carries no call, so it
adds none. It is **not** invisible to *coverage*: it advances `covered`
like any other frame, because `covered` is the resume point and
under-reporting it would leave the host working from a sequence the
snapshot did not actually fold in. The round-trip fixture asserts
`covered == 7` over a whole lifecycle, which does not isolate this,
because other frames reach 7 on their own
(`a_custom_entry_is_invisible_to_calls_but_still_advances_coverage`
reduces a prefix that ends exactly on a custom entry at sequence 4 and
requires coverage 4, and the same prefix without it requires 3, so the
two cuts differ in precisely the way the reducer claims). Taking the
maximum rather than the last sequence is not asserted: journal replay
hands the reducer frames in order, so the two cannot be told apart from
a realistic input.

## Compatibility and fallback (all defects → journal replay)

Load validates in order and returns `Ok(None)` on the first defect; the
caller replays the journal:

1. File missing, unreadable, or larger than cap + header bound → None
   (oversize snapshots are skipped, never truncated into validity).
2. Bad magic, `format != SNAPSHOT_FORMAT_VERSION`,
   `reducer != SNAPSHOT_REDUCER_VERSION` → None (incompatible snapshots are
   ignored, never migrated). Both comparisons are exact equality, and the
   direction that matters is the *newer* value: a snapshot written by a newer
   build carries a layout this one does not know, so reading it is how a
   resume state gets decoded under the wrong encoding. It is therefore
   measured, on both words and in both directions
   (`a_snapshot_from_another_version_falls_back_rather_than_being_read`) —
   a bumped version is a file from the future, not a corrupt one, and the
   existing fixture only scrambled the reducer byte into an obviously-wrong
   value, which no accept-future loosening would have let through.
3. Session or branch mismatch → None (a snapshot never crosses sessions).
   The session half had no fixture at all — every existing one used the
   session the snapshot was published under — and the `covered` cross-check
   below had none either, because the loader-selection fixture
   *deliberately re-encodes* its decoys so each file's internal `covered`
   agrees with its filename. So a snapshot copied or renamed after
   publication decoded cleanly, and the host resumed from a covered
   sequence that file was never published for
   (`a_snapshot_that_no_longer_matches_its_name_or_session_is_refused`:
   a copy under a higher name is refused outright, the original still
   loads once the copy is removed, and the same bytes read as another
   session are refused too — so each refusal is about its own file or
   argument, not about the store).
4. Payload length past the cap, trailing bytes, `covered` mismatch, or
   checksum failure → None. Trailing bytes carry their own rule and their
   own fixture, because nothing else would notice them
   (`a_snapshot_with_trailing_bytes_is_refused`): the extra bytes sit past
   every field the decoder reads and past the checksum's coverage, so a
   snapshot that had something *concatenated* onto it — a second write
   after a first, a filesystem appending slack — would otherwise load as a
   valid resume state. A single trailing byte is enough to refuse, and
   there is no tolerance for a short one: a "padded writer" allowance of
   even eight bytes is a regression, not a convenience. Corrupted
   snapshots are discarded as caches;
   the file is left for owner inspection, not deleted, not repaired
   (`a_rejected_snapshot_is_left_exactly_as_it_was_found`: a corrupt, a
   truncated, and an oversize cache are each rejected *and left byte-for-
   byte as found*, so a "reclaim the bad cache" cleanup or a "repair"
   that re-checksums would be caught). Every defect falls back to the
   journal (`corrupted_snapshot_falls_back_to_replay`,
   `incompatible_snapshot_falls_back_to_replay`, and an empty history
   reducing to nothing
   (`empty_history_reduces_to_nothing_and_loads_nothing`)).

Publish refuses before I/O when the payload exceeds
`max_snapshot_bytes`: it returns `SkippedOversize` (an expected outcome,
not an error) and writes nothing
(`oversize_payload_skips_before_any_io`).

## Publication (all-or-nothing, quota-charged)

`publish(state, ledger)` with the session's shared ledger:

1. Encode the payload; oversize → `Ok(SkippedOversize)` before any I/O.
2. `ledger.reserve(accounted_len(tmp_bytes))`; refusal → `QuotaExceeded`,
   nothing written (same typed refusal as admissions).
3. `create_new` the `.tmp` scratch, write, `sync_all`.
4. Verify by reading back: the written bytes equal what was encoded (which
   subsumes the embedded checksum, since the checksum travels inside
   those bytes). Mismatch →
   discard scratch, release, `Err` (failed publication keeps the prior
   snapshot and the journal intact
   (`failed_publication_keeps_prior_snapshot_and_journal`)). **What no
   fixture can show:** the barrier itself. The scratch is written
   through a plain file handle with no injectable storage seam, so a torn
   write cannot be induced from a test — and the consequence it protects
   is covered from the other side, by the load fixture above refusing a
   corrupt file. Deleting this read-back today leaves every snapshot
   fixture green.
5. Atomic rename `.tmp` → `.snap`, directory fsync.
6. Delete superseded older `.snap` files; `ledger.settle` (one refresh
   captures the new file as disk truth and the deleted olds as gone,
   converting the reservation to usage). Olds were never reserved, so
   they need no release — they simply vanish from the next refresh.

Any failure after step 2 removes the scratch when safe, releases the
reservation, and returns `Err`: the prior snapshot (if any) still loads,
and the journal is untouched throughout — snapshot code never writes the
journal. A failed publication therefore always falls back to the prior
snapshot or full replay
(`failed_publication_keeps_prior_snapshot_and_journal`). A published
snapshot reduces the same journal to the same resume state
(`publish_load_roundtrip_matches_journal`), and only a terminal record
may set a terminal outcome
(`terminal_outcome_rejects_non_terminal_frames`).

## Quota interaction

Old, new, and temp allocations are all charged against the session budget
through the shared ledger: the `.tmp` scratch (snapshots bucket while
pending), the new `.snap` (settle converts the reservation to disk
truth), superseded olds (released on delete), and crash leftovers
(counted by the restart scan) — all of it one budget
(`old_new_temp_allocations_charge_one_budget`). Publication at saturation
is refused
before I/O; already-published snapshots keep accelerating reads.

## Versioning

- `FORMAT_VERSION` bump: framing change; old files fail the magic/version
  check and fall back to replay (never migrated in place).
- `REDUCER_VERSION` bump: resume-state semantics change; old files are
  incompatible by construction and fall back to replay.
