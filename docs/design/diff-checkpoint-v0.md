# Diff view and checkpoint/restore (EVE-59)

## Proposed edits render as diffs

`/edit <path> :: <old> :: <new>` (`\n` decodes to newline)
proposes a file edit. The session previews first — reads the
file, requires the anchor exactly once — and refuses before
anything journals when the anchor is missing, ambiguous, the
path is a directory, unreadable, binary, or oversized (1 MiB),
or old equals new (`edit_bad_anchors_refuse_before_journal`; the
applied path and its diff are `edit_applies_unique_anchor_and_diffs`).

**That citation overstated its fixture.** `edit_bad_anchors_refuse_
before_journal` drives exactly two of the seven refusals — a missing
anchor and an ambiguous one. Directory, unreadable, binary, oversized and
`old == new` had no fixture at all, which is worse than a gap: the list
pointed at evidence for claims it did not contain. All of them, and the
*order* they fire in, are measured now
(`a_preview_refusal_states_which_check_fired_and_in_what_order`):

- each refusal names which check fired, writes nothing, and shows no
  prompt — there was nothing to approve;
- the size check precedes the binary check, so a file that is both
  reports "too large"; reversing the two tells the operator something
  different about the file they were editing;
- the `old == new` arm fires **before the file is opened**, so an
  identical edit proposed against a path that does not exist reports the
  identical text rather than a missing file — that reason is the only
  clue the file was never read;
- and a file of exactly 1 MiB with a unique anchor is *previewed*, so the
  documented bound has an accepted side. The preview renders through
`render_unified_diff` (single hunk, `---`/`+++`/`@@` headers,
3 lines of context, 200-line cap with marker) and becomes the
Ask prompt detail (excerpted at 2048 chars).

The **radius** was asserted nowhere. The sibling fixture pins the header
shape and the 200-line bound, but it changes line 3 of a five-line file,
where any radius from 2 upward shows the same single line plus the rest —
so nothing noticed the constant moving, or that `@@`'s counts, which are
derived from it, moved with it. Three lines either side is what makes the
hunk readable rather than a whole-file wall, so it is now pinned from
both sides: a change in the middle of a twelve-line file shows exactly
three above and three below and reports `@@ -4,7 +4,7 @@`; a change on
line two shows the one line above it that exists and three below; a change
on the last line is the mirror image
(`the_hunk_carries_exactly_three_lines_of_context`).

**A one-sided hunk was never rendered either.** Every fixture changes a
line's *content*, so both sides of the hunk always carry a line — but an
`/edit` that appends or removes a line produces a hunk with an empty
side, and that is exactly the shape whose two `@@` counts differ, which
is what `/diff` reports when it names both sides. Appending a line makes
the common prefix the whole old file, so a guard that tested only the old
side would report "(no changes)" for a file that did change; sizing both
counts from the old side would be invisible on every content change and
wrong on exactly these. All of it is pinned, insertion and deletion and
the counts both ways
(`a_one_sided_hunk_reports_its_two_counts_and_is_not_no_change`). The proposal then
dispatches as a real `tool/edit` call through the same gate as
`tool/shell`: the grant journals the full diff (capped at
8 KiB) as the call output; a TOCTOU drift between preview and
dispatch fails the call with the cause in the settle frame.

The drift half needed its own fixture, and the hazard is not
hypothetical: the granted call applies with `replacen(old, new, 1)`,
which edits the **first** match, so a file that drifted into carrying
the anchor twice would be silently edited at the wrong occurrence and
the diff the operator approved would no longer describe the file. The
re-read's exactly-once check is what prevents it
(`an_edit_drifted_between_preview_and_grant_is_refused_with_its_cause`
— the preview really rendered the diff that was shown, the file then
drifts into ambiguity, the grant fails with the tool named, the prompt
is not re-armed, and the drifted content is byte-identical afterwards).
The existing fixtures bracket this without covering it:
`edit_bad_anchors_refuse_before_journal` covers a bad anchor *before*
anything is proposed, and `edit_ask_prompts_with_diff` covers the clean
grant. What the new fixture proves about the *cause* is that it is
visible and names the tool; the settle frame itself is journaled by the
executor path, which the refusal message defers to rather than repeating
in the view.
Denied edits journal the approval record like any denial.

**The 8 KiB cap is a byte cap, so the cut is taken on a character
boundary.** Two sites cap a diff (`apply_edit`, which journals it, and
`preview_edit`, which feeds the Ask prompt), and both now take the
largest complete prefix via `utf8_prefix` rather than `String::truncate`.
That is not a refinement: `truncate` **panics** when the index is not on
a character boundary, and a file whose diff crosses byte 8192 inside a
multibyte character — a long run of `é` in an edited file does it on the
first try — took the session down on ordinary content. The sibling
display cap in the same file had already been fixed for this, with a
comment naming the hazard, a screen away from the site that needed it
(`a_capped_diff_is_cut_on_a_character_boundary`, which drives both sites
and fails *by panicking* if either reverts).

Two consequences worth stating rather than hiding, both now measured
by `excerpt_detail`'s own fixture
(`an_approval_excerpt_only_says_it_was_cut_when_it_was`):

- The cap is a **character** cap, and the guard beside it used to measure
  bytes. They disagreed exactly where it shows: a diff of 1250 two-byte
  characters is 2500 bytes, so the guard decided to cut, the cut removed
  nothing, and the prompt was annotated `…2048 chars shown`. An operator
  was told their edit had been truncated when it had not, on the one
  surface they read before granting. The guard now counts characters,
  so the annotation appears exactly when something was removed.
- The prompt excerpt is too short to reach the diff's own 8 KiB
  notice: that notice sits about 4096 characters in, the excerpt is
  2048, so a reviewer reading the prompt of a very large edit cannot
  see that the diff was cut. The journaled diff carries it; the prompt
  does not. That gap is now *asserted* rather than described, so a
  future change that fixes it has to move the assertion on purpose
  (`a_wide_multibyte_edit_is_admitted_capped_and_annotated`).

**An earlier draft of this section claimed a risk that turned out not to
exist, and the correction is worth keeping.** It said a 2048-**character**
cap can cost up to 8192 bytes — four times the `PERMISSION_DETAIL_MAX`
slack — and implied that a legitimate wide edit could be refused by a
bound it was never sized for. Driving the worst case end to end (a wide
diff of two-byte characters, granted through `/policy allow`) shows the
edit is **admitted and applied**: the two capped streams in
`max_output_bytes` absorb the difference, and the arithmetic is only
tight on the shell path, where the echoed command is bounded in bytes
*because* its output is ASCII. That fixture also pins what is genuinely
not testable: while `PERMISSION_DETAIL_MAX` and the literal it replaced
are equal, no test can tell the constant from the copy, so writing the
bound as `2 * SHELL_OUTPUT_MAX + PERMISSION_DETAIL_MAX` is documentation
of intent rather than a measured guarantee.

The renderer is exact for one-region replacements (the edit
case) and degrades to one wide hunk for far-apart changes —
documented, not hidden. No newline-at-EOF tracking in v0
(line-based).

## Checkpoint/restore

`/checkpoint <name>` snapshots every segment file's bytes
(sorted, in-memory; `*.lock` sidecars and subdirectories are
not journal state — mirroring the writer's own filter).
Both sides of that filter are pinned, because the failure they
prevent is silent: capture skips strays
(`a_checkpoint_never_captures_or_rewrites_lock_sidecars` plants a lock
sidecar and a subdirectory inside the journal dir and requires neither
to reach the snapshot, with the real journal still captured so the
pass is not vacuous) and restore leaves a live sidecar byte-identical
rather than overwriting it with a stale copy.
`/restore <name>` writes the snapshot back (removing anything
newer), reopens the loop through the one construction path,
and rebuilds the view from the journal. Turn numbering,
compaction coverage, and quotas recompute from the restored
bytes; the restored segments are byte-identical to the
snapshot (gated by test, `checkpoint_restores_byte_exact_state`, and
across a reopen in `checkpoints_survive_reopen_and_restore`). Session
approvals reset — a restored past never inherits the future's grants
(`restore_checkpoint_resets_persisted_grants`, with
`session_grant_survives_reopen` proving the reset is the restore's
doing and not a general loss). Unknown names refuse
with the state untouched, and an overwrite keeps the previous
snapshot until the swap lands
(`checkpoint_overwrite_keeps_the_previous_snapshot_until_the_swap`); a
torn snapshot is skipped with a notice rather than restored blind
(`torn_checkpoint_is_skipped_with_a_notice`).

Boundaries, stated plainly: edited *files* stay edited
(filesystem state is outside session state); a failed reopen
leaves the session parked on an error (loud, not silent); the
old loop must drop before the reopen because the session lock
refuses same-process double-opens by design (restore parks a
throwaway loop on a temp dir to release the lock first).
