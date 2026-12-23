# The command inbox (v0)

`wisp cmd --dir <session-root> --session <id> <command>`: a supervisor's
channel for **control** into a session that is already running.

A supervisor could already watch a session (`wisp events --follow`) and
speak to it (`wisp steer`). What it could not do was **drive** it: there
was no way to say "show me the tree", "fork from turn 3" or "take a
checkpoint" to a session that was already running, from another shell.
That is what this is.

## Two channels, not one

The steer inbox carries **prompts** — words for the model. This one
carries **commands** — the session's own command language, dispatched
exactly as a typed line is.

They are **separate files under separate schemas** on purpose:

- The steer inbox is `<root>/steer.inbox`, schema `eve/steer-v0`.
- The command inbox is `<root>/command.inbox`, schema `eve/cmd-v0`.

One must not be able to smuggle the other. A prompt that became a
command would run with the model's say-so rather than the supervisor's;
a command that became a prompt would be read as text instead of run. A
prompt written into the command inbox is refused by name, and `wisp cmd`
refuses a prompt before it writes anything:

```
$ wisp cmd --dir /tmp/s --session s-1 stop that
a command starts with / or ! (a prompt belongs to `wisp steer`); usage: wisp cmd --dir <session-root> --session <id> [--wait [secs]] <command>
```

The wire form of one line is the inbox's own:

```text
eve/cmd-v0 <base64 command line> <token> <session>
```

The command line is base64 because it may contain anything at all; the
session id comes last because it is the one field that may contain a
space.

## What a command may be

A command is the session's own command language: `/tree`, `/fork 2`,
`/checkpoint manual`, `/usage`, `/diff` — or the `!` shell escape.
A slash command is resolved through the registry and dispatched
through the **same handler** a typed line goes through — the same
view, the same journal, the same rules. The `!` escape is the one
line outside the registry, and it runs through the **same gate** a
typed escape goes through: sandbox first, then the approval policy,
with the wall clock and the output capped.

Two classes of command are **refused by name**:

- A command whose registry entry is not `Builtin` trust. Those reach
  the durable approval seam, and there is nobody at the other end of
  the inbox to answer the question.
- A command the registry marks **destructive**. It changes state that
  cannot be taken back, and there is nobody there to undo it.

The `!` escape is neither refused nor special-cased: under an Ask
policy its approval prompt parks with nobody to answer it, exactly
as a typed escape parks when the operator walks away, and the reply
says what happened either way. A runaway escape cannot wedge the
session: the wall clock kills it past its cap, and partial output
journals with a timeout note. There is deliberately no mid-run
cancel for an escape in flight — the cap is the abort.

The refusal says which command and why, because a supervisor that
cannot see why its command was dropped will send it again:

```
command refused: restore asks a question and nobody is there to answer it
```

The registry is the only source of that decision. The command inbox
does not keep its own list of what is allowed — a second list would
drift, and a drifted rule is a rule that lies.

## Where a command runs

A command runs **between turns**, when the session reaches its next
turn boundary. The fullscreen surface polls its command inbox on an
idle tick again, per `docs/design/tui-return-v0.md`; the line CLI checks
the inbox at its command/turn boundary rather than promising an
independent idle UI tick.

A command does **not** run while a turn is in flight. A turn owns the
session's live state — a pending approval, a running call — and
control belongs on the other side of that.

## The journal is the receipt

The inbox says what was *asked for*; the journal says what was *run*.

Every command leaves a note, schema `eve/chat-cmd-v0`:

```text
eve/chat-cmd-v0\n<token>\n<outcome>\n<command line>
```

The outcome is `ran` or `refused`. The token is the receipt: a session
that restarts reads the journal and does not run the same command
twice, so a command is run **at most once** across restarts.

The note is journalled, not painted: the journal is the durable record
of what happened, and the transcript is the conversation. What the
command *did* is in the transcript, because the command's own handler
puts it there — `/tree` prints the tree, `/fork` prints what it forked
and what it abandoned.

## The session answers: replies

The journal says what ran, but a supervisor in another shell cannot
read the session's view. So every command the session takes also
leaves a **reply**: one line in `<root>/command.replies`, schema
`eve/cmd-reply-v0`, under the command's token:

```text
eve/cmd-reply-v0 <base64 text> <token> <session>
```

The text is the outcome line plus the report — what the command
painted (the view lines it added and the banner it set, if any):

```text
ran
<report lines...>
```

```text
refused
<reason...>
```

A report that would overflow the channel is truncated with a
`…[truncated]` marker; the outcome line is never cut. The reply is
the answer, not a second receipt: the journal stays the record of
what ran, and a supervisor that only needs to know *whether* a
command ran reads the journal, not this file.

`wisp cmd --wait [secs]` queues and then reads the reply back: it
prints the reply text and exits 0 when the outcome is `ran`, 1 when
the session refused or never answered. A bare `--wait` waits 30
seconds; `--wait 0` reads once. A wait that times out leaves the
command queued — the session still answers when it takes it.

## What this is not

- **Not an RPC protocol.** Pi's RPC is 33 commands over a JSON-lines
  protocol on a session's stdin. This is a file in the session root:
  offline, local, readable with `cat`, and with no wire format to keep
  in step with anything.
- **Not a second truth.** The command inbox is a queue; the journal is
  the record. The inbox can be swept; the journal cannot.
- **Not a way around the operator.** A command that needs a human is
  refused, and a command that cannot be taken back is refused. The
  session root is the trust boundary, exactly as it is for the steer
  inbox and the journal itself.
- **Not an unguarded remote shell.** The inbox carries the session's
  `!` escape, but only through the session's own gate — the sandbox,
  the approval policy, the output and wall-clock caps — with the run
  journalled and the reply carrying what it did. There is no plugin
  path, and no way to reach a slash command the registry does not
  carry.

## Proven

- `crates/corelib/src/inbox.rs` — `the_two_inboxes_do_not_read_each_other`:
  the steer reader steps over a command and the command reader steps
  over a prompt.
- `crates/cli/tests/cmd.rs` — the tool's own contract: one
  addressed command, two whole commands, a prompt refused before
  anything is written, and the two channels not reading each other.
- `crates/cli/src/session.rs` —
  `a_supervisors_command_reaches_the_running_session` (the command
  runs through the same handler, and the journal carries the receipt),
  `a_command_that_needs_a_human_is_refused` (refused by name, and
  receipted as refused), and
  `a_restart_does_not_run_the_same_command_again` (the journal's
  receipt is what stops a second run).
- `crates/cli/src/cmd.rs` — the grammar: the command is the rest of
  the line, a prompt is refused, and a session id that would not be
  usable is refused before a directory is touched.
- `crates/corelib/src/inbox.rs` — `replies_round_trip_under_their_own_schema`:
  the reply file's schema round-trips, and neither inbox reader takes
  a reply line.
- `crates/cli/src/session.rs` —
  `a_command_leaves_a_reply_the_supervisor_can_read` (ran and refused
  replies carry outcome plus report) and
  `a_supervisors_shell_escape_runs_and_replies` (the `!` escape runs
  the session gate and answers with its output).
- `crates/cli/tests/cmd.rs` — `wait_reads_the_reply_for_its_own_command`
  and `wait_without_an_answer_reports_the_miss`: `--wait` through the
  shipped binary.
