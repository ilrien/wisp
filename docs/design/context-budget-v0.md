# Bounded context and compaction hooks v0 (EVE-36)

The journal only grows: compaction appends a summary entry and narrows
future views; it never deletes, rewrites, or seals past records
(`compaction_appends_only_never_rewrites`). Any test that confuses
the two — asserting the journal shrank, or replaying fewer
authoritative facts after compaction — fails the item
(`assert_dense_chain` and the record-count assertions in every fixture
here check exactly that).

**What the bounded view actually bounds — corrected against the code.**
An earlier draft of this document opened "Model context is a bounded
view over history, never history itself", which describes an intent
the shipped loop did not implement. In `loop` the
`ContextBudget` was consumed in exactly one place: `maybe_compact`,
*after* the turn commits, to decide whether `dropped > 0` means
compaction is due. The selected window was not fed to the provider —
nothing between `budget.select(&events)` and the compactor's
candidates read `window.included` except the dropped-prefix walk that
builds the hook's `detail`. So the bound governed *when the session
summarizes*, not the bytes handed to a model; the turn's own
`max_turn_bytes` and the admission bound were the byte caps actually in
force on a turn.

**That has changed twice, and this section has to say so.** The window
is now fed to the provider: the model's conversation is the journal's
turns with the covered prefix replaced by the summary that stands for
it (`docs/design/model-context-v0.md`). And the loop no longer selects
a view at all: the **host** measures the conversation the model reads
and names the range the model is losing, and the loop covers exactly
that range. What the compaction covers and what the model is given are
the same range, so the summary is not a receipt — it is what the model
reads instead of the history it summarises, and it is the model's own
words.

**The two bounds are now one.** The *model's* window is
`turn::context_budget`, the per-model input ceiling: it covers this
turn's question, the tool schemas and the conversation's earlier turns,
admitted as a bounded suffix of whole exchanges. The *compaction*
budget used to be `COMPACT_BUDGET_BYTES`, a fixed byte count over the
journal rather than the model's real window, so it compacted far too
eagerly for a million-token model and not at all for a small one
(`docs/reviews/pi-gap-tasklist.md`). It is gone: the session summarises
when the conversation it measured does not fit the model's window, and
the range it names is the range that did not fit. A tool-heavy worker
no longer pays a summary call per turn, because a tool's output is not
part of the conversation the model reads and is not counted in it.

## Budgeting (core-owned, `corelib::context`)

`ContextBudget { max_bytes: u64 }` (zero refuses everything except the
root marker — a degenerate config, still total). Given oldest-first
`ContextEvent { sequence, branch, bytes, protected }` slices, core
selects the view:

- Walk from the most recent event backward, admitting each event whose
  byte sum still fits. The walk **stops at the first event that does
  not fit**: the admitted set is the newest fitting suffix, and the
  older events are older still. It does not keep packing behind the
  gap, and the reason is the same reason the conversation is admitted
  whole — a hole in the view is a turn the model never saw, and a
  summary covering the hole would claim a turn it never summarised.
  *(This corrects an earlier draft, which said the view "is the
  admitted suffix" and cited `selects_most_recent_fitting_suffix`;
  that describes the common case where the newest events fit, not the
  one where the newest event is too big. With a budget of 50 over
  `[10, 100]` the walk now admits nothing and drops both — a suffix,
  possibly empty.)*

  **The walk policy was an open decision and is now decided.** The
  decision was recorded here because the consequence was real, not
  because it was a wording fix: "the point of a context window is that
  recent context wins, and the shape above inverts that exactly when
  it matters most — a big recent tool output followed by small older
  text drops the tool output and keeps the old text". The suffix walk
  is what ships, and `core`'s tests pin it
  (`the_walk_stops_at_the_first_event_that_does_not_fit` and
  `a_protected_entry_is_admitted_behind_a_stopped_walk` in
  `crates/corelib/src/context.rs`, and
  `the_admitted_ordinary_events_are_the_newest_fitting_suffix` in
  `crates/corelib/tests/context_window.rs`).
- `protected` entries (turn markers, compaction summaries, and the
  session root) are always admitted even when the budget is blown —
  protection is about navigability, not size: an oversized input is
  still journaled whole, and the view degrades to protected-only
  rather than lying about coverage
  (`protected_entries_always_admit_even_past_budget`; the newest
  fitting suffix is `selects_most_recent_fitting_suffix`, and a zero
  budget admits only protected entries
  (`zero_budget_admits_only_protected`)).

  Whatever selection policy is chosen, the reported counts must partition
  the input: every event is included or dropped, never both and never
  neither, across a spread of budgets
  (`every_event_is_either_included_or_dropped_and_never_both`,
  `the_partition_holds_across_a_spread_of_budgets`). This is the
  "degrades rather than lying about coverage" claim stated as
  arithmetic, and it is deliberately independent of which events are
  picked. An event counted on both sides inflates a host's totals; one
  counted on neither understates what was discarded — and since
  `dropped_events > 0` is the *only* signal that compaction is due, an
  undercount is a silent failure to summarize. The protected case is
  the sharp one: a protected entry is admitted even when the budget is
  blown, so its bytes sit inside the budget while its size exceeds it,
  and counting it as dropped would put one event on both sides.
- The result is `ContextWindow { included, dropped }` where `dropped`
  counts events (and bytes) excluded from the view. `dropped > 0` is
  the exact signal that compaction is due — never a guess, never a
  heuristic about content.

Selection is pure: no I/O, no locks, no policy. Hosts feed it replayed
facts; core returns which facts fit.

**Where it is used now.** The loop does not select: the host names the
range. The conversation's own bound does
(`crates/cli/src/history.rs`), with one `ContextEvent` per
exchange so that an exchange is admitted whole.

## Compaction summaries (journaled provenance)

A compaction summary is a `Custom` entry like any other, with schema
`eve/loop-compact-v0` and plugin `loop`:

```
eve/loop-compact-v0\nfirst=<seq> last=<seq> branch=<id> bytes=<n> kind=<k>\n<summary>
```

- `first..=last` is the covered sequence range (contiguous,
  session-wide); `bytes` is the covered byte total being summarized.

  **The contiguity holds, and it holds for a different reason than it
  used to.** The compaction walk used to take every journal sequence
  *not* included in the view and write `first`/`last` as the minimum
  and maximum of that set, so a hole in the view produced a header
  describing a range the summary never covered — over
  `[1:5, 2:100, 3:5, 4:100]` with a 50-byte budget the view kept
  `[1, 3]`, the candidates were `[2, 4]`, and the header claimed
  `first=2 last=4`, covering sequence 3, which was in the view and was
  never summarized. That mattered because the "no summary already
  covers this range" check reads the header: a sequence the header
  claims but never summarized would be treated as already covered, so
  its facts could be dropped without ever passing through a summary.

  Two things changed together, as this document asked for. The
  selection walk now stops at the first event that does not fit (see
  "Budgeting" above), so a hole cannot be admitted; and the loop no
  longer selects at all — the host names the range, and the loop covers
  the said turns inside it. The header is written from the events the
  policy was actually given, so it names what the summary stands for
  (`the_summary_range_names_exactly_what_it_covered`).
- `kind=` says what the summary is: `account` is the model's own words
  and replaces the turns it covers; `ledger` is a coverage record and
  replaces nothing. A header with no `kind=` is a ledger: the word did
  not exist before accounts did.
- The summary body is host-produced text, bounded like any admission
  (`max_output_bytes`); oversize summaries fail closed — the hook
  error path, not a truncated provenance claim.
- Only what was **said** is covered: the operator's lines, a
  supervisor's steered lines, and the model's own answers. A call's
  output, a plugin's custom entry and the loop's own markers are not
  said, so no summary stands for them
  (`only_what_was_said_is_covered`). Foreign custom entries always
  survive outside summaries
  (`foreign_custom_compaction_header_cannot_forge_coverage` — a custom
  entry wearing the compaction schema header is still not eligible,
  so a plugin cannot forge coverage over another plugin's facts).

## The hook (explicit, fallible, host-owned)

```rust
trait CompactPolicy {
    fn kind(&self) -> SummaryKind;
    fn detail_cap(&self) -> Option<u64>;
    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        detail: &[u8],
        previous: &[u8],
    ) -> Result<Vec<u8>, String>;
}
```

- The **host names the range** (`AgentLoop::compact_range`), because the
  host measured the conversation the model reads and knows which turns
  did not fit the model's window. The loop owns the durable write and
  the provenance. There is no budget inside the loop: a second measure
  of the model's context would be a second truth, and the two would
  drift.
- `detail_cap` is how much history the policy may read. `None` means it
  reads none of it — a ledger records the coverage and nothing about
  what was said — and the whole range is covered. `Some(bytes)` is the
  most it may read, and **only what it read is covered**: a summary
  that stands for a turn it never saw would be a provenance claim
  without evidence (`only_what_the_policy_read_is_covered`).
- `previous` is the summary that already stands for the history before
  this one, so the account describes the session rather than the slice
  that fell out this time
  (`the_previous_summary_is_handed_to_the_policy`).
- Hook failure (error return) is ordinary: the history stays journaled,
  the coverage is not extended, and the failure is counted in the pass's
  report. No retry storm, no blocked loop, no missing history — the
  turns stay in the conversation and the next pass covers them
  (`a_failed_compaction_leaves_the_history_intact`: three turns, a
  failing hook, `done == 0`, no summary journaled, and the dense chain
  and record count unchanged).
- Resume rebuilds nothing: the next `open` replays, the covered range
  and the newest account are recovered from the journal, and an
  already-journaled summary suppresses re-coverage of its range
  (provenance survives restart)
  (`a_covered_range_is_never_covered_twice`). An oversize summary
  fails closed rather than journaling truncated provenance
  (`an_oversize_summary_fails_closed`), and an oversized input still
  journals whole (`a_named_range_is_covered_by_one_summary`).

## Branch context

The range is named in session-wide sequence order across branches
(branches are labels with ancestry, EVE-35): a fork sees the shared
prefix and the already-provenanced range, and covers only its own new
tail, and a summary covering `first..=last` covers both branches' facts
in that range
(`branch_context_shares_covered_prefix`). The summary header records
the branch
the loop was bound to when compacting — advisory, not a boundary.

## Gates (no network, no paid calls)

`crates/loop/tests/compact.rs`, all against the real loop and a
scripted provider: the named-range path
(`a_named_range_is_covered_by_one_summary`), the branch-context
path (`branch_context_shares_covered_prefix`), the failed-compaction
path (`a_failed_compaction_leaves_the_history_intact`), the resume
path (`a_covered_range_is_never_covered_twice`), the
oversize-summary refusal (`an_oversize_summary_fails_closed`), the
forged-coverage refusal
(`foreign_custom_compaction_header_cannot_forge_coverage`), what is
covered (`only_what_was_said_is_covered`,
`only_what_the_policy_read_is_covered`,
`the_summary_range_names_exactly_what_it_covered`), the on-demand
entry point (`a_range_compaction_covers_what_it_was_given_once`), and
the zero-turn bound (`zero_turn_bound_never_polls_provider`).
Journal-intact proofs ride along in every case: `assert_dense_chain`
requires the sequence chain to stay dense and the record counts are
asserted exactly, so history is provably the same size before and
after every compaction path. The core selection itself is unit-tested
in `crates/corelib/src/context.rs` (`selects_most_recent_fitting_suffix`,
`protected_entries_always_admit_even_past_budget`,
`zero_budget_admits_only_protected`,
`the_walk_stops_at_the_first_event_that_does_not_fit`), and the
workspace-wide EVE-03
gates and repeated default-parallel runs cover the rest.
