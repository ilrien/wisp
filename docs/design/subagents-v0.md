# Subagents and fresh-context review (v0)

Status: implemented in `subagents` for EVE-63. This is a host-side
session-orchestration contract, not a process sandbox or a provider adapter.
The host supplies the child runtime and reviewer; the coordinator supplies
fresh context, bounds, and durable lifecycle records.

## Begin, settle, abandon

`spawn` is the single-child case and stays exactly that: one `Spawned`
fact, one terminal. It is now written as two steps the host can also take
separately, which is what a parent running several children at once needs:

- `begin(child_dir, request)` validates the request, journals `Spawned`,
  opens the child journal, and journals `ChildStarted`. It runs no child.
  The returned `ChildTicket` can only be finished by `settle` (a terminal)
  or `abandon` (a failure terminal), so a begun handoff is never left open.
- `settle(ticket, runtime)` pulls the runtime's events, enforces every
  bound, and journals the terminal in both journals.
- `abandon(ticket, error)` writes the failure terminal for a child whose
  runtime never started.

The parent that fans children out records every spawn before it runs any
of them; see [`subagent-fanout-v0.md`](subagent-fanout-v0.md).

## Contract

A parent opens a `HandoffJournal` and wraps it in a
`HandoffCoordinator`. `spawn(child_dir, request, spawner)` performs these
steps in order:

1. Validate that the child has a different session identity, that task plus
   explicit context fit the request budget, and that the review prompt fits
   its cap.
2. Commit a `Spawned` record to the parent journal before invoking a child.
3. Open a separate child journal and commit `ChildStarted`, including the
   parent identity. A child never receives the parent's journal or transcript
   through the API.
4. Pass only `FreshContext { task, context }` and the immutable
   `HandoffBudget` to `ChildSpawner`.
5. Pull child events one at a time. The coordinator, not the runner, counts
   output bytes, completed turns, tool calls, and stream events. Crossing any
   bound records `Failed` in both journals and returns an error.
6. On `Complete`, commit the bounded output, summary, and measured counters as
   `ChildCompleted` in both journals.

The supported bounds are:

- combined task/context input: 64 KiB hard cap;
- output plus terminal summary: 96 KiB hard cap, configurable lower per
  handoff;
- completed turns, tool-call events, and stream events: explicit per-handoff
  counters; and
- review summary: explicit per-handoff byte bound (with a 96 KiB hard cap);
- review **prompt**: 16 KiB hard cap (`MAX_REVIEW_PROMPT_BYTES`), checked in
  both directions — when a request arrives and again before a completed
  result is reviewed — and each check refuses *before* anything is written,
  so an oversize prompt leaves no `Spawned` or `ReviewStarted` record and
  never reaches a reviewer. That the child's own `HandoffBudget` does not
  cover this is the point: the prompt is host-supplied text on the path
  that decides whether a child's work is accepted, and the child never
  sees it. Both directions previously had no fixture at all — the only
  `review_prompt` in the suite was 26 bytes long, so deleting either check
  left every test green
  (`an_oversized_review_prompt_is_refused_before_any_journal_write`, which
  pins both ends of the bound on both paths, since a cap tested only from
  above does not know which number it is testing).

"Configurable lower" is the operative half of that list: a host may lower
any bound, and no host may raise one past its cap. `HandoffBudget::validate`
refuses a configured bound above `MAX_INPUT_BYTES`, `MAX_OUTPUT_BYTES`,
`MAX_REVIEW_BYTES`, `MAX_TURNS`, `MAX_TOOL_CALLS` or `MAX_EVENTS`, and refuses a **zero** input or event bound — a zero
budget must not read as unlimited, the same hazard as a zero deadline
reading as "no deadline" in the shell runner. Every one of those checks sits
before any journal is written
(`a_configured_bound_cannot_exceed_its_hard_cap_or_mean_unlimited`, which
pins each cap at exactly its value and at one over, so a guard loosened by a
single byte is caught rather than an absurd budget standing in for the
boundary). No fixture reached that function before: every bound test tunes a
*usage* instead — four output bytes against a three-byte cap, a review
summary of eight bytes against a cap of two — so a host asking for a 1 GiB
review bound would have been granted it.

There is no implicit wall-clock or process containment claim. A host that
uses a blocking runtime must add its own cancellation/deadline mechanism and
place it in the same sandbox/trust class as other tool execution.

## Fresh review

`review(result, reviewer)` commits `ReviewStarted`, then constructs a new
`FreshReviewContext` containing only the child identity, task, bounded output,
child summary, and explicit review prompt. The context has no parent journal,
parent transcript, or mutable coordinator handle. The host should construct a
new reviewer instance for each call. A successful decision is committed as
`ReviewCompleted`; reviewer failure is committed as `Failed(stage=review)`.

Review is advisory until its durable `ReviewCompleted` record is present. A
crash before that record leaves the earlier child result intact and a replay
can show that review is incomplete.

From an Wisp session, `/fanout review <worker> <criteria...>` reviews a
completed worker from that session's handoff journal. The request to
the active provider contains the worker ID, original task, bounded
output and summary, and the supplied criteria. The reviewer receives no
parent transcript, worker-private context, project resources, or tools.
It makes one request and expects a JSON decision with an `approved`
boolean and a nonempty `summary` string. Both a positive and a negative
decision are advisory. Reported tokens enter the session usage journal
before the terminal review record. Spend-limited exec refuses review.

`/fanout status` reads the worker result and its latest review from the
handoff journal, including after reopening the session. Escape cancels
an active review. An explicit retry settles a previous interrupted
review as failed before starting another attempt. Review failure leaves
the completed worker result available.

## Durable wire form

All lifecycle facts are `EventKind::Custom` envelopes with plugin
`subagents` and schema `eve/subagent-handoff-v0`. The body is a versioned,
space-delimited field record; identifiers and byte fields are hex encoded so
spaces, newlines, NUL bytes, and delimiter characters cannot alter parsing
(`wire_records_round_trip_without_free_text_delimiter_risk`). Records are
committed individually and replayed in sequence order. Unknown or malformed
records from this plugin fail review rather than being silently skipped
(`a_malformed_handoff_record_fails_the_replay_instead_of_being_skipped`) —
another plugin's facts in the same journal are still ignored, because only
ours are ours to read. `read_records(dir, session)` is the same decode over
`corelib::segments::replay_session_dir`: it is the lock-free read a host
uses to project a journal (the outcome projection; the retired
workbench's worker view did before — see
`docs/design/web-retirement.md`) without taking the
writer's session lock, so a reader is never told "busy" by the one journal
it exists to report on.

The crate also exposes registry metadata for host approval catalogs:
`subagent/spawn` and `subagent/review`
(`manifest_exposes_both_host_operations`). These descriptors do not create a
runner; execution remains parent-owned and therefore testable with a fresh
runtime/reviewer implementation. A shipped fan-out parent does not stage
that manifest, so neither descriptor is model-callable in a session that
has not staged it
(`the_descriptors_are_refused_until_a_host_stages_the_manifest`).

## Where the proof lives

Every clause above is carried by a fixture in
`crates/subagents/src/lib.rs`:

- begin/settle/abandon: a begun child is finished exactly once, and a
  failure terminal lands in both journals
  (`abandoning_a_begun_child_settles_it_failed_in_both_journals`);
  settling twice is idempotent and a double terminal is refused
  (`abandon_unknown_is_idempotent_but_refuses_terminal`).
- contract step 1: a child identity that collides with its parent, and
  input over the budget, are refused before any journal is touched
  (`request_rejects_parent_identity_and_oversized_input_before_journal`).
- contract steps 2-6: the spawn fact and both terminals are journaled on
  the two sides (`spawn_bounds_stream_and_journals_both_sides`).
- contract step 5: the coordinator counts the stream itself, and no
  attempt completes with a counter left over
  (`every_child_counter_is_enforced_before_completion`); crossing a bound
  records a failure in both journals
  (`output_bound_fails_closed_and_records_failure`).
- fresh review: the reviewer sees the child identity, task, bounded
  output, and summary — no parent journal, transcript, or coordinator
  handle (`review_is_fresh_and_journaled`); a review over its bound is
  journaled as a failed review, not a truncated one
  (`review_bound_records_a_failed_review`).
