# All-files quota accounting v0 — EVE-11

Companion to `session-journal-v0.md` (EVE-08), `session-writer-v0.md` (EVE-09),
and `segment-rollover-v0.md` (EVE-10). This milestone puts a finite,
configurable session budget under every core-managed byte. Same lossless
policy: exhaustion stops admissions with a typed refusal, never deletes
history. No real session data is touched; tests use fixture roots only.

## Budget

One finite budget per session: `QuotaConfig { budget_bytes: u64 }` with a
recommended default of 1 GiB (an engineering choice, not a measured target;
see `wisp-architecture.md`). **Zero is a budget, not a mistake**: it is a
read-only session in which every admission is refused and every read still
answers. That matters most for a session that already has history — it is
not a budget one *ran out of*, but one it was opened with, and a session
that cannot be read at zero could not be exported after a quota was shrunk
to nothing. The whole rule is measured
(`a_zero_budget_is_a_read_only_session_not_a_broken_one`): two acknowledged
records, reopened at zero, still open, still report their high-water and
index, still replay in full, refuse every admission with the typed
`QuotaExceeded`, and still replay afterwards — starved, not poisoned, and
leaving no file behind. The budget is explicit host configuration on every
open: only the durability mode persists in header metadata, so reopening with
a different `QuotaConfig` enforces the new limit. A quota change is an
explicit owner action, never automatic.

## Categories and session-root scan

The accounted set is everything under the session root:

- segments (`seg-*.wispj`) and their sizes as sealed plus active head;
- recovery evidence sidecars (`*.recovery`) and lock files (`*.lock`);
- snapshots old and new (`snap-*`), snapshot scratch (`*.tmp`), and reserved
  snapshot output not yet written;
- rollover/snapshot temporary files and projection/index caches;
- the steer inbox (`steer.inbox`) and the command inbox (`command.inbox`), the
  channels a supervisor steers and drives a running session through:
  core-managed and durable, so they are accounted for like the
  rest of the root, and never a cache — a swept inbox is a lost instruction
  and a swept command inbox is a lost command;
- per-file metadata and allocation overhead (below);
- outstanding reservations for admitted-but-unsettled work.

The one carve-out is the default project layout: when the quota root
itself is named `.wisp-chat` (the default session root shares that
directory with the project's own resources), the walk leaves the
top-level `agents/`, `memory/`, and `skills/` directories to their own
stores — `MAX_AGENT_BRIEF_BYTES`, the memory log caps, and the skill
install caps — instead of refusing their files as foreign. Every other
root name still treats those names as foreign, and foreign files
outside the three directories still refuse the open. The observe
storage walk mirrors the same carve-out
(`default_wisp_chat_project_resources_share_the_root_without_refusing_the_scan`,
`session_storage_skips_project_resources_inside_the_default_wisp_chat_root`).

The classifier is an **ordered** chain and the first matching arm wins, so
two of these names are decided by ordering rather than by their suffix.
`snap-000009.tmp` matches both the `snap-` prefix and the `.tmp` suffix,
and the `snap-` arm comes first, so snapshot scratch charges to
**snapshots**, not `temp`; only a `.tmp` that does not begin with `snap-`
reaches the `temp` arm at all. That is defensible — publication reserves
against the snapshot category, so its scratch is snapshot space — but it
is invisible from the name, and reordering the arms would move files
between buckets with no other visible effect. Each class is therefore
pinned by name against a scan of an empty root, which is the only way a
mis-charge shows: every total stays plausible while a caller reading
`usage().snapshots` to decide whether a publication fits reads the wrong
number (`the_session_root_scan_charges_each_file_class_to_its_own_category`).

Opening a session scans the whole root and classifies every file. Two
independent walks do that classification — the quota ledger's own scan and
the observe crate's `snapshot_storage` — and the soak gate reports the
observe number while the gate charges the ledger. Their agreement was
enforced only by a `debug_assert_eq!` inside `snapshot_storage`, which is
compiled out of a release build, so the build a soak actually runs in
checked nothing. They are now compared category by category on a real
session layout, because a total can match while two categories swap
(`the_observe_walk_and_the_quota_ledger_agree_category_by_category`).

The reports those numbers reach are redacted, with one gap recorded here
rather than assumed closed. The session root renders as `<session>` and
the storage report carries counts only, so no path appears. Process names
are documented as "basename of the executable (never a full path)", but
`read_name` copies `/proc/<pid>/comm` through verbatim — no basename step,
no truncation. `comm` is the kernel's 16-byte task name rather than a
path, so this is a narrow exposure rather than a leak of session
contents; still, a process that execs with a path-shaped `argv[0]` has
everything up to the cap carried into the report that a beta exit rests
on. The behaviour is pinned as it is
(`a_process_name_from_proc_is_carried_through_without_path_filtering`), so
adding the promised basename step surfaces as a failing fixture rather
than as a silent improvement.

The process metrics behind those rows come from `/proc/<pid>/stat`, whose
`comm` field is parenthesised and may itself contain spaces or parens — the
kernel sets it from `argv[0]`, and nothing prevents a `)` inside. The parser
splits around the **last** paren for that reason, and every field after
`comm` shifts by one if it splits at the wrong one: a thread count reads as
cpu time and an fd count reads as rss, silently, in the numbers a soak gate
reads. Both existing tree fixtures spawn real processes whose `comm` is an
ordinary word, so the rule was never needed and never exercised; it is now
driven from a synthetic `stat`
(`a_stat_whose_comm_contains_a_paren_still_parses_the_fields_after_it`).

The CPU delta behind the idle figure has the same shape of gap. `cpu_delta`
attributes only pids present in **both** snapshots, so a process that
exits inside the window is not reported and one that starts inside it is
not either — no zero sample, no error. Both omissions are quiet, and both
make a busy run look idle, which is the number the gate reads. Neither was
exercised: one fixture kills its child before scanning, and the idle-window
fixture holds a `sleep` alive across both snapshots, so every pid appears
in both and the two edge branches never run. Both are now driven from a
synthetic proc tree where a child exits and another starts inside the
window (`cpu_delta_attributes_only_pids_present_in_both_snapshots`).

"Never fabricated as zero" has a harder half than the empty-tree case the
fixtures cover. A process that is genuinely in the tree with a readable
`stat` and an unreadable `fd` directory — what a process that exits between
the listing and the `fd` read looks like — records the absence per process
and keeps the rest of the sample. The report can therefore carry a row with
no fd count while other rows carry numbers, and only the `missing` line
distinguishes "we could not count this" from "this process used no
descriptors". The all-missing fixture cannot reach that shape; it is now
driven directly (`a_process_whose_fd_dir_is_unreadable_is_reported_not_counted_zero`).

A note on the fds count itself: it includes the descriptor the reader holds
open while walking `/proc/<pid>/fd`, so every process is biased by one. That
is harmless for the soak gate, which compares two snapshots and cancels a
constant offset in the delta, and it is left alone deliberately. The scan
**recurses** into subdirectories, and both of its edges are refusals rather
than clamps (`the_session_root_scan_refuses_what_it_cannot_account_for`):

- A **symlink anywhere the walk visits refuses the open** as a foreign
  file. A symlink is a name whose bytes live somewhere the scan cannot
  see, so classifying it would charge the session for content it does
  not own — and a symlink named like a segment is the worst case, because
  the classifier would charge it to `segments` as though it were real.
  The three skipped `.wisp-chat` project resource directories are
  checked for symlinks on their own entry before being left to their
  loaders.
- The walk **refuses past a fixed depth**, so a runaway directory tree is a
  denial of service rather than a larger bill: the session cannot be opened
  at all until the tree is tidied. The depth is private, so the fixture finds
  the boundary by searching rather than copying the constant.

A nested file is charged to its own class, which is the other half: the walk
recursing is what makes the category list above a statement about the whole
root rather than just its top level. Crash
leftovers (`*.tmp`, orphan sidecars, empty trailing segments) are counted,
never ignored: restart accounting equals pre-crash accounting plus any
torn-tail truncation delta
(`restart_accounting_includes_crash_leftovers`, with a session-state
scratch file counted as temp rather than as a stranger
(`session_state_scratch_is_counted_as_temp_not_foreign`)). A file
matching no known category refuses the
open visibly (`Corrupt("foreign file in session root")`) — the root is
core-managed, and silent strangers would break the budget promise
(`foreign_file_refuses_open`).

## Overhead rule

Accounting must be deterministic without `stat` block-size dependence, so
overhead is a fixed rule, not a filesystem measurement: every accounted file
contributes `len.next_multiple_of(4096)` for allocation plus 256 bytes of
dirent/inode metadata. Tests compute expectations exactly from lengths
(`overhead_rule_is_deterministic`, plus growth across a block boundary
never exceeding the budget
(`growth_across_block_boundary_never_exceeds_budget`) and the ledger's
reserve/release being exact to the byte
(`ledger_reserve_release_is_exact`)).

## Reservation protocol

No side-effecting admission happens without a prior reservation:

1. Before dispatch, reserve the worst case: frame bytes plus a fresh segment
   header when rollover will trigger, plus overhead for any new file
   (`output_triggered_rollover_stays_within_earmark`,
   `rollover_needing_a_new_file_is_refused_without_side_effects`).
2. If `accounted_total + reservation > budget`, reject with
   `storage_quota_exceeded` before any admission I/O; the failed admission leaves no
   files, no empty segments, and no reservations behind
   (`rejects_allocations_before_budget_exceeded`,
   `exhaustion_rejects_dispatch_before_any_effect`). (Lock acquisition
   and root-directory creation precede quota on open for safety; their bytes
   are counted in the opening scan.)
3. On settle, replace the reservation with actuals and release the
   difference; on admission failure, release the whole reservation
   (`admitted_call_settles_within_reservation`, `abort_releases_everything_and_state_machine_holds`,
   `fail_call_validates_reason_before_releasing`).

Outstanding reservations count toward the budget until settled or released,
so concurrent admissions cannot overshoot through interleaving. Settling
re-reads disk truth, and it releases **only its own** reservation: another
admission's live reservation keeps counting across the settle, so the
bytes A frees do not silently become B's overshoot. A refusal carries the
availability that was actually left, not the whole budget, and a refused
admission is not remembered as one — it is admitted as soon as the budget
frees (`an_outstanding_reservation_survives_another_admissions_settle`,
which holds two live reservations and requires the third to be refused
against 500 of 5000 before *and* after the first settles).

## Exhaustion behavior

A budget-exhausted session stops new turns, settles already-admitted work
within its reservations, and exposes the session read-only for replay/export.
`append` (and segment rollover that would need a new file) returns the typed
refusal; `replay`, `summaries`, and `high_water` keep working — **including
for a session that already had durable history when it ran out**: the budget
is an admission rule, never a read rule, so an owner can always export what
was written (`an_exhausted_session_still_replays_the_history_it_had`, which
exhausts a session that has two acknowledged records and then requires all
three reads to still answer). Regaining
capacity requires explicit owner-authorized deletion/export or a quota change;
external exports and ambient-authority plugin writes are outside the
core-managed budget.
