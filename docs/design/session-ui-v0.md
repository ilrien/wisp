# Session UI v0 — the supervisor's hands on a parked session

An approval that parks in a session nobody is watching is a session
wedged: the question sits on a screen nobody reads, and the run
behind it waits. Pi answers this over RPC — `extension_ui_request`
with `select` / `confirm` / `input` / `notify` and the rest, asked
by the session and answered by the operator's client. Wisp answers
it with files, in the inbox family's own shape: the session
publishes its parked questions to a UI outbox, and a supervisor in
another shell reads them (`wisp ui`) and answers them (`wisp answer`).

## What the session publishes

Every park publishes before the answer is sought — the tool-approval
park, the `ask_question` park, and the `/import` park all flow through
the one wait, so all publish. `/notify <text>` publishes a one-way
notice on demand. Each publication is one line in `<root>/ui.outbox`,
schema `eve/ui-v0`, under a request id:

```text
eve/ui-v0 <base64 text> <qid> <session>
```

The text is a method line plus its body:

```text
confirm
<the ask text, exactly as the prompt shows it>
```

```text
question
<the question, exactly as the prompt shows it>
- <label> — <description>   (one line per offered choice, when any)
```

```text
notify
<the notice>
```

`question` is the opt-in `tool/ask_question` built-in's park: the
model asks one question, optionally with two or three choices, and
the session waits for free-form answer text (or a label/number that
names a choice). `select` is still reserved in the schema with no
producer; `confirm` keeps yes/no answers, and `question` carries the
question plus choices in one text body.

## How the answer lands

The supervisor answers by request id:

```
$ wisp ui --dir /tmp/s --session s-1
q-1718-42-0 confirm
run `cargo test`? [y/n]
$ wisp answer --dir /tmp/s --session s-1 q-1718-42-0 y
answered: yes for question q-1718-42-0 of session s-1 in /tmp/s/ui.inbox
$ wisp answer --dir /tmp/s --session s-1 --text feature q-1718-43-0
answered: "feature" for question q-1718-43-0 of session s-1 in /tmp/s/ui.inbox
```

The answer is one line in `<root>/ui.inbox`, schema
`eve/ui-answer-v0`, whose token is the question id. For a `confirm`
park only `y` and `n` (in the stdin answer's own words) are accepted;
for a `question` park `--text <answer>` writes one non-empty answer of
at most 4096 bytes (control characters other than newline and tab are
refused). The refusal happens before a directory is touched. The
session normalizes a question answer against the offered choices: an
exact or case-insensitive label, or a 1-based option number, resolves
to the canonical label; any other text is returned as typed.

Whoever holds stdin answers. A session parked at a terminal, or fed
by a live pipe, blocks on its stdin exactly as before — the operator
there answers y/n to an approval, or types the answer to a question
prompt, and the supervisor's file is never consulted. The answer file
is read only when stdin holds nothing (EOF): then, and only when
`WISP_UI_ANSWER_WAIT_SECS` names a wait, the session polls for the
line with its question's id instead of refusing outright. Absent,
unparsable, or zero, EOF refuses fast — the old behavior, so headless
runs never hang on a wait nobody asked for. A consent answer still
skips words that are not yes/no; a question answer accepts the first
non-empty text line.

The first well-formed answer for the id wins; a malformed one is
stepped over like a mistyped terminal line, so a supervisor that
fat-fingered an answer can append a corrected one. The deadline
refuses out loud: a wait that never ends would wedge the session it
was meant to unblock. Matching is by question id, not by file
offset, so a restart never replays an old answer into a new park —
each park mints a fresh id.

## What this is not

- **Not a second approval.** The grant still runs through the
  session's own gate — sandbox, policy, caps — with the call
  journalled as usual. The answer file says yes or no; the session
  decides what yes means.
- **Not a remote stdin.** The supervisor cannot type arbitrary lines
  into the session's prompt — only settle a parked yes/no or answer a
  parked question by id. The question answer is delivered to the model
  as the tool result, never executed as a command. Prompts go through
  `wisp steer`, commands through `wisp cmd`.
- **Not a mid-run cancel.** The wait settles a park before the run
  resumes; it cannot interrupt a call in flight. A runaway call is
  bounded by its own caps, as before.

## Proven

- `crates/corelib/src/inbox.rs` — `ui_requests_round_trip_under_their_own_schema`
  and `ui_answers_round_trip_under_their_own_schema`: both files
  round-trip, and no other reader takes either line.
- `crates/cli/src/session.rs` —
  `a_parked_approval_publishes_its_question_to_the_outbox`,
  `slash_notify_publishes_a_notice_to_the_outbox`,
  `ask_question_parks_publishes_and_returns_the_answer_to_the_model`,
  `ask_question_is_confirmed_before_the_question_parks_under_ask`,
  `ask_question_returns_unavailable_headless_and_interrupted_on_dismiss`,
  and `ask_question_answer_file_settles_an_exec_wait_park`.
- `crates/cli/src/plain.rs` —
  `closed_stdin_with_a_wait_reads_the_supervisors_answer`,
  `the_wait_picks_up_a_late_answer_and_refuses_at_the_deadline`,
  `question_prompts_take_text_and_closed_stdin_waits_on_the_answer_file`,
  and `a_supervised_park_is_answered_from_the_outbox_and_resumes`
  (park → publish → answer → grant → applied, through the loop).
- `crates/cli/tests/answer.rs` — `wisp answer` (including `--text`)
  and `wisp ui` through the shipped binary.
- `crates/cli/tests/optional_builtins.rs` —
  `optional_ask_question_is_opt_in_and_returns_unavailable_headless`
  and
  `optional_ask_question_wait_path_and_configured_shapes_answer_through_the_binary`.
