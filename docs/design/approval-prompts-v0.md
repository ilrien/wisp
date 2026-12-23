# Approval prompts (EVE-58)

A `!command` escape dispatches `tool/shell` through the same approval
gate as a plugin tool. Fresh sessions use `Allow`. Use
`/policy [allow|ask|deny]` to inspect or change the session default.

## The three rules

- **Allow**: dispatch at once. The grant records `AllowedByPolicy`;
  call frames plus bounded output journal; the view shows the
  output and a view-local `[approval tool/shell: …]` line naming
  the authority (`shell_output_truncates_at_cap` for the capped-output
  path, at a lowered cap).
- **Deny**: dispatch headless (no approver consulted). Nothing
  runs; the `DeniedByPolicy` row journals as its own
  approval-record turn, shown back verbatim so view and journal
  converge. The loop itself journals nothing on deny — a pinned
  core invariant, and the refusal is visible to the model with no
  approval row
  (`model_sandbox_refusal_is_visible_without_an_approval_record`) — so
  the session transcripts the decision
  exactly once at its own layer. A stored approval rule naming an
  unknown tool fails closed rather than being honoured
  (`unknown_stored_approval_rule_fails_closed`), and a kill while an
  Ask is pending settles the call instead of leaving it open
  (`killed_pending_approval_fails_closed`).
- **Ask**. The escape pauses for the frontend prompt
  (`y allow once / n deny: allow tool/shell <command>?`). The decision
  hint comes first and the prompt owns the keyboard. An affirmative
  answer dispatches the pending call and records `AllowedByAsk`.
  Changed arguments require a new answer
  (`ask_yes_approves_only_the_pending_call`). A negative answer records
  a refusal through the same gate,
  so the `DeniedByAsk` row exists before it journals; refusals
  never cache, so the next escape re-prompts
  (`ask_no_records_denial_and_reprompts`). `Esc` backs out:
  nothing runs, nothing journals, no audit row
  (`ask_esc_cancels_cleanly`). Other keys are
  swallowed while the modal owns the keyboard.

## Machinery

- The gate's `Approver` hook is a `OneShot`: exactly one seeded
  answer per prompt; a second `decide` — or any prompt the UI
  never showed — fails closed. Session peeks (`rule_for`,
  `session_approvals`) record nothing; only the dispatched
  `check` writes the audit row
  (`session_peeks_record_nothing_while_check_writes_exactly_one_row`).
  A peek that wrote a row would put a fabricated decision in an
  approval audit, and an audit containing decisions nobody made cannot
  answer the only question anyone asks of it — *did the user approve
  this?* A UI is exactly where a peek gets added, to show "this will
  prompt" before the user acts.

  Each dispatched `check` writes one row. A restored legacy tool
  grant records `AllowedBySession`. Use `/policy ask` to revoke
  those grants and require an answer for later calls.
- Args are exactly `{"command": "…"}` (hand-rolled codec: the CLI
  ships no JSON dependency, and the gate schema-validates before
  the executor decodes). Anything else fails closed.

  That last sentence is the *gate's* guarantee, not the codec's, and the
  distinction is worth keeping. `decode_command` is a substring matcher:
  it looks for `"command":"` anywhere in the payload rather than
  anchoring at the first key, and it checks that the character after the
  decoded value is `}` without checking that nothing follows that brace.
  So `{"x":1,"command":"echo hi"}` and even
  `{"command":"echo hi"} trailing` both decode, to `echo hi`
  (`shell_args_codec_accepts_only_the_command_object_and_not_its_neighbours`).
  A wrong shape — a missing key, a space after the colon, an
  unterminated string — is refused, and the gate rejects those before
  the codec runs, so the normal path is unaffected. But the codec is
  laxer than the sentence above implies, and a later refactor that has
  to preserve this should be inheriting a decision rather than an
  accident.
- The executor stashes rendered output for display; the echoed
  `$ command` line excerpts at 512 chars so a long typed line never
  inflates the call's charge. That bound is now pinned at both ends — a
  512-character command is echoed whole with no notice, 513 is cut to
  the head with the notice after it, and the uncut cases hold for
  one- and four-byte characters alike, because the budget is a
  *character* budget
  (`the_echoed_command_excerpt_is_bounded_in_characters_and_marks_only_a_real_cut`).
  **The bound is tighter than it looks and the coupling is explicit:** a
  four-byte character is the worst case, so the excerpt's byte cost is
  `512 * 4 = 2048`, which is exactly the `PERMISSION_DETAIL_MAX` slack in
  the admission arithmetic below. Raising the excerpt by one character
  would push the echoed line past the slack, and that fixture is now the
  thing that says so. The notice comparison beside the take uses byte
  lengths while the take is by character, and that is *correct* rather
  than accidental: the two agree in both directions, so "was anything cut"
  does not depend on the unit. Rewriting it to count characters changes
  nothing, which the same fixture records.
  **What actually bounds one call is the
  executor cap**, not the admission constant: a shell call admits with
  `max_output_bytes = 2 * SHELL_OUTPUT_MAX + 2048`, and the executor
  truncates at `SHELL_OUTPUT_MAX` *before* the charge, so the charged
  bytes never approach a single stream's worth. *This corrects an earlier
  draft*, which said the 512 excerpt exists "so granted output always
  fits the admission bound (both capped streams plus slack)" — that
  attribution is not demonstrable: nothing can distinguish `1 *` from
  `2 *` on the CLI path, because the cap already bounds the charge.
  What is demonstrable is the band between them, and it is pinned: a
  call whose output exceeds one cap is **executed and truncated**,
  never refused by its own admission bound
  (`a_shell_call_larger_than_one_output_cap_is_still_admitted`, at the
  shipped defaults — the existing truncation fixture lowers the cap to
  64 bytes, so no fixture covered the default band).
- Host-dispatched call ids are `call-{n}`, not `shell-{n}`. *(This
  corrects an earlier draft, which named a `shell-` prefix that exists
  nowhere in the tree — a reader grepping the journal for it would find
  nothing.)* The prefix was the smaller half of the error. Host ids share
  **one namespace with provider-supplied ids**: the generator skips any
  id the provider already holds, which is why the reserved set is a set
  rather than a count. A provider is free to name its tool call
  `call-1`, and a bare session counter would hand the same id to a
  different call — one journal frame's outcome filed against another's
  work. On reopen the counter is seeded past the journal's own maximum
  call sequence, so ids stay unique for the life of the session and
  stable in the journal. When a replay finds a torn tail the reserved set
  cannot be trusted, and model tool calls stay paused rather than risk an
  id collision.
