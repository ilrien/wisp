# Session event stream v0 (`wisp events`)

The journal is durable. What it was not — until now — is **readable
while it happens**, by something that is not a terminal.

A hundred headless workers is a hundred processes to watch. Polling
their process tables tells you they exist; it does not tell you what
they are *doing*, whether one is waiting for a human, or whether one is
about to fail. The fleet table the operator needs (one row per worker,
one state per row) is built on a stream, and this is that stream's
first surface: **a session's own durable record, projected as one JSON
object per event.**

The queue already had one (`docs/design/headless-queue-run-v0.md`,
"The event stream"). This is the session half: the same grammar, the
same discipline, over the journal the frontend contract already
sanctions.

## The command

```
wisp events --dir <session-root> --session <id> [--after <sequence>] [--follow] [--poll-ms <milliseconds>]
```

- `--dir` is a **session root** — the same root `--session-root` names
  elsewhere. The journal lives at `<root>/segments/`; the operator does
  not repeat the layout.
- `--session` is the id of the session to read. It is **required**: a
  session id is a fact, and reading the wrong session's journal
  silently is worse than one more argument.
- `--after` is the **resync point**: the stream holds the events
  *above* that sequence and nothing at or below it. A supervisor that
  has seen a prefix resumes from where it stopped.
- `--follow` is the **live half**: the command keeps reading and
  prints what the journal gains, instead of reading it once. It is the
  same projection of the same journal — a follower holds no truth of
  its own.
- `--poll-ms` is how often a follower looks, in milliseconds (default
  100, between 1 and 60000). It needs `--follow`; without a follower
  it would do nothing, so it is refused.

Exit 0 is a stream read, 1 is a read that failed, 2 is a refusal that
read nothing.

## The grammar

**One JSON object per event, one line each.** No array, no trailing
comma, no pretty printing: a line is a record, and a consumer that
reads lines never has to wait for the end of a stream to know what
happened.

```json
{"schema":"eve/session-events-v0","sequence":12,"kind":"message","call":null,"payload":"aGk="}
{"schema":"eve/session-events-v0","sequence":13,"kind":"call-admitted","call":"call-1","payload":"dG9vbD10b29sL3JlYWQ="}
```

| member | meaning |
|---|---|
| `schema` | always `eve/session-events-v0` — the tag travels in every line, so a consumer that meets a line it does not understand can say *what* it did not understand rather than guessing |
| `sequence` | the event's durable sequence; it orders the stream and it is what `--after` names |
| `kind` | the contract's kind tag: `message`, `call-admitted`, `call-settled`, `usage`, `custom`, `recovered-tail` |
| `call` | the call the event concerns, or `null` |
| `payload` | the record's bytes, base64 — the encoding the journal itself uses, so a consumer that can read one can read the other |

The payload is base64 and the kinds are the contract's own: this is a
**projection of `FrontendEvent`**, byte for byte, and the end-to-end
fixture asserts the CLI's stdout equals `event_to_json` of every event
the contract replays. The command adds nothing and drops nothing.

## Versioned session-phase facts

Run lifecycle transitions are ordinary loop-owned `custom` journal
records, not new frontend event kinds. The decoded payload is the schema
tag, a newline, and a versioned JSON body; for example:

```text
eve/session-phase-v0
{"v":1,"phase":"RUNNING"}
```

Version 1 phases are exactly `RUNNING`, `WAITING_FOR_HUMAN`, `DONE`,
and `FAILED`. A run commits `RUNNING` before doing work, commits
`WAITING_FOR_HUMAN` while the line CLI waits on an approval question,
then commits `RUNNING` after an answer and `DONE` or `FAILED` when the
run settles. Headless Ask remains fail-closed and terminates as
`FAILED`; it does not claim a human is waiting. `wisp run --headless`
uses the same `RUNNING` and terminal facts. Every phase has the normal
session-wide event sequence, so `--after` resumes between transitions
without a separate cursor or prose parser. The event reader remains
read-only; no remote approval-answer endpoint is introduced.

In `wisp events` output, this payload is base64 like every other event
payload. A consumer decodes the bytes above while keeping the outer
`sequence` as the ordering source; no event-kind or frontend-contract
version changes.

The identifier escaping and the base64 encoding are **one escaper and
one encoder**: `corelib::write_json_string` and `corelib::b64_encode`,
the same functions the journal's envelope codec uses. Two surfaces that
could disagree about how to spell a string are the bug this avoids.

## Spend attempt facts and exec receipts

Estimated-spend admission writes a loop-owned `custom` record. Its
decoded payload is `eve/spend-attempt-v0`, one LF, and either
`started` or `settled`. Wisp commits `started` before sending the
request. It commits `settled` after committing reported usage. A
started attempt without a settlement leaves the journal's spend
unknown for future capped requests. Uncapped requests leave that
state alone.

Supported strict paid admission writes `eve/paid-reservation-v0`, one
LF and a JSON object with either `kind: "reserved"` or
`kind: "settled"`. A reservation records the provider, model, wire
shape, complete tariff snapshot, request bounds and thinking level
before dispatch; its settlement records the reported token categories,
the snapshot-priced cost, the reserved ceiling, and whether the cost and
usage stayed within the bound. Replay prices nothing from the record; it
checks attempt matching, cleared state, and fail-closed overrun or
inconsistency flags. An outstanding or inconsistent paid history blocks
further capped requests. [Paid reservations](paid-reservations-v0.md)

Older journals can contain `eve/spend-reservation-v0`, with
`reserved:<micro-usd>` before the request and `settled` after usage
was committed. Replay treats the latest reservation as outstanding
until a later settlement fact appears. Current exec writes estimated
attempt records for `--stop-after-budget-usd` and paid-reservation
records for supported `--max-budget-usd` requests.

`wisp exec --format json` uses the same event encoding for its
receipt. It emits records after the invocation's first cursor
through its final committed sequence, both captured while the
invocation holds the journal writer. A later writer cannot extend
the receipt by appending before replay begins.

## The stream is a view of the journal, never a second truth

Every line is a record the session's journal actually holds. The
journal stays the durable record; the stream is what it holds,
projected. A consumer that loses the stream loses nothing: it reads
the journal again and gets the same events.

The contract's replay is **bounded** (`MAX_REPLAY_EVENTS = 4096`), so
the command **pages**: it reads a page, writes it, and asks for the
next one after the last sequence it wrote. A consumer that reads the
whole stream sees every event, in order, without the command ever
holding the whole session in memory. A page that makes no forward
progress stops the paging rather than spinning.

`--after` is the same mechanism from the other end: it names the
sequence a consumer already holds, and the stream starts there.

## The live half: `--follow`

The catch-up half reads what the journal holds *now*. The live half
keeps reading, so a supervisor watches a session **as it runs** instead
of polling it from outside. It is the same projection of the same
journal: the follower holds no truth of its own, and every line it
prints is a record the journal holds.

Four rules make it a follower and not a poll loop.

**A torn head is not a failure.** The writer's last frame may still be
moving under its writer, so a reader retries after the writer repairs
it rather than declaring the prefix dead
(`corelib::segments::replay_session_dir`). The follower waits, says
on stderr that the head is torn, and reads again once the journal is
whole. The cursor never moves backwards, so nothing is lost and nothing
is printed twice.

**Nothing new means no read.** Before every read the follower asks the
journal's **shape** — each segment's length and modification time
(`corelib::segments::segment_set_shape`). A directory listing and a
stat per segment is not a replay of the session's whole history, so an
idle session costs a supervisor almost nothing: a hundred watched
sessions cost a hundred listings, not a hundred replays. The shape is
read *before* the journal, so a writer that appends while the read
runs leaves the shape changed and the next poll reads again rather than
trusting a shape that is already stale.

**A root that has not started yet is waited for.** A supervisor may
attach before the session it watches exists. `tail -f` waits for a
file to appear; so does the follower, and it says on stderr which root
it is waiting for.

**The interrupt is the stop condition.** There is no special
`session-ended` kind: journal kinds remain `message`, `call-admitted`,
`call-settled`, `usage`, and `custom`. The `DONE` and `FAILED`
session-phase facts describe a run's outcome, not the lifetime of the
reader process, so Ctrl-C still ends a follow. The follower exits 0 with
everything it has read, and the interrupt is noticed within 25 ms even
when the poll interval is a minute.

The follower is **read-only**, exactly like the catch-up half: it takes
no session lock, writes no segment, and creates no directory.

## Reading creates nothing

`wisp events` opens the journal read-only. It takes no session lock,
writes no segment, and creates no directory — a root that never ran is
an **empty stream**, not an error and not a new journal.

Three outcomes, three different answers:

| the root | what `wisp events` says |
|---|---|
| no `segments/` yet | exit 0, an empty stream, and a note on stderr naming the root that is empty |
| `segments/` present, the session absent | exit 1 — the journal holds a **different** session, which is a mistake worth hearing about |
| `segments/` present, unreadable or corrupt | exit 1 |

The empty case is a note on stderr, not silence: a supervisor that
polls a hundred roots learns which one has not started, and a
misspelled path is visible rather than swallowed. The stdout stream
stays pure NDJSON in every case.

## What this is not

- **Not a protocol.** It is a file of JSON lines, not a socket, not a
  request/response surface, not a wire contract between processes that
  can be relied on to stay shaped. The schema tag names the projection,
  not a promise about a future one.
- **Not a live feed of the spine.** `--follow` is live the way `tail -f`
  is live: it tails the journal the session already writes. The spine is
  in-process, so a separate `wisp events` could not join it — the
  journal file is the only channel across the process boundary, and it
  is the truthful one: the follower prints the durable record, never a
  frame the writer has not committed.
- **Not a second truth.** The journal is the record. This is the
  observation of it.

## Proves it shipped

- `a_headless_run_reads_back_as_one_json_object_per_line` — the
  stream is the contract's projection, byte for byte, and one line per
  journalled record.
- `the_stream_holds_only_what_comes_after_the_sequence_it_is_given` —
  `--after` is the resync point; a cursor past the end is an empty
  stream; a cursor of zero is refused.
- `a_root_that_never_ran_is_an_empty_stream_and_stays_empty` — the
  empty case exits 0, says nothing on stdout, names the root on
  stderr, and leaves the root untouched.
- `a_refused_read_reads_nothing` — a missing or unusable session id is
  a refusal, and a refusal writes no stream.
- `a_follower_prints_what_the_session_journals_while_it_watches` — the
  live half prints the journal as the session writes it, in order, and
  the interrupt ends it with exit 0.
- `a_follower_waits_for_a_root_that_has_not_started` — a follower
  attached before the session exists waits for it and says so.
- `a_follower_waits_for_a_torn_head_and_reads_the_repaired_journal` —
  a torn head is not a failure: the follower waits for the writer's
  repair and then reads the journal, notice and all.
- `a_follower_resumes_from_the_sequence_it_is_given` — `--after` is
  the resync point for the live half too.
- `a_follower_creates_nothing_and_says_nothing` — watching a root
  writes nothing into it.
- `the_shape_of_a_segment_set_changes_when_the_writer_appends` — the
  change detector the follower asks before it reads.
