# Headless queue run (v0)

Status: implemented. `queue` owns the durable queue contract;
`cli` owns the argv surface and the per-item turn; the session
journal under the same root is the record of what each turn actually
did. The supervised parallel sibling is
[`subagent-fanout-v0.md`](subagent-fanout-v0.md); the goal ledger this
reuses its journal shape from is
[`goal-ledger-v0.md`](goal-ledger-v0.md).

## What a queue run is

A queue is an ordered file of work items. One run drives the file from
the binary with no human in the loop: it opens the session, turns each
item into **one headless turn in that session**, journals a start and
exactly one terminal per attempt, and closes with a run terminal. A run
that is killed and started again does not start the file over: it reads
its own journal, keeps the items that already have a terminal, and
continues at the first item that does not.

```
wisp queue run  <queue-file> [--session-root <dir>] [--name <queue>]
               [--events <path>] [--retry-unknown]
wisp queue status [session-root] [--name <queue>] [--json]
```

- `run` is the only verb that mutates. It refuses a queue it cannot
  parse before it opens the session or writes a byte, and it refuses a
  queue *file that changed* when a journal already exists — a resumed
  run must continue the same work, not a different list under the same
  name. `--retry-unknown` re-runs items whose last terminal is `Unknown`,
  uncertain effects included; without it a lost attempt with journaled
  side effects waits for a person instead of retrying.
- `status` reads `<root>/queues/<name>` lock-free, creates nothing, and
  answers from the journal. It is the query surface: item states,
  attempt counts, run terminals, the session cursor each outcome was
  stamped with, and the uncertain effects an unknown attempt carried.
- Exit `0` when every item completed, `1` when any item failed, ended
  unknown (an uncertain effect stands until it is retried or resolved),
  or the run stopped early, `2` for a refusal (usage, parse, digest,
  journal corruption).

## The queue file

One item per line, `<item-id><TAB><task>`:

```
# lines starting with '#' and blank lines are ignored
read-caps      what byte cap does the session journal enforce?
fix-caps       raise the journal cap in crates/corelib/src/segments.rs
```

- An id is 1..=32 bytes of `[A-Za-z0-9._-]` and is unique in the file.
  The id is the item's durable identity across runs; the ordinal is
  not, because a resumed run counts what is settled, not what it
  re-reads.
- A task is the rest of the line: 1..=8192 bytes of UTF-8 with no tab
  (a tab is the separator, so a second tab is a refusal, not a second
  field). A task may be `!`- or `/`-shaped text — the queue file is the
  operator's own, and the per-item turn treats every item as a task (see
  *What a turn is* below for the one shape it refuses).
- At most 64 items and 256 KiB per file. Both bounds are now measured
  from both ends, which no parse fixture did: the grammar cases (missing
  tab, empty id, bad character, tab inside a task, duplicate id) never
  came near either number, so a cap nobody crosses is not a cap. They are
  enforced by differently-shaped comparisons and the difference is
  load-bearing — the count is checked before the push, so exactly 64 is
  admitted and the 65th names its line; the task length is checked after
  the split, so exactly 8192 bytes is carried whole. The two bounds also
  interact: 64 maximal tasks are about 512 KiB, so at that size it is the
  *file* bound that refuses the file, not the count
  (`the_item_count_and_task_length_edges_are_exact_and_name_their_line`).
- **Every** violation refuses the whole file, with the line number. A
  queue that starts and then refuses at item 40 has already run work
  nobody asked it to run.

The file's bytes are digested (FNV-1a 64, printed as 16 hex digits) into
every `RunOpened` record. The digest is a change detector, not a
security digest: it exists so a resume can prove the settled items
belong to the same list, and a collision would mean two different
queues run under one name.

## The journal

Root `<session-root>/queues/<name>`; `--name` defaults to the file
stem. Records are `eve/queue-run-v0` custom envelopes
(`PluginId::new("queue")`) on a locked segment writer with an 8 MiB
budget — the same shape and the same bounded-record discipline the goal
ledger uses (`v=1` then hex `key=value` fields, so a task with spaces,
newlines, tabs, or NULs cannot re-parse as a different record).

| record | meaning |
| --- | --- |
| `RunOpened { run, digest, items, policy }` | a driver started against this queue file, with the approval policy in force |
| `ItemStarted { item, run, from }` | an attempt began; `from` is the session cursor before the turn |
| `ItemSettled { item, run, outcome, reason, bytes, to, rss_bytes, effects }` | the attempt's single terminal: `completed`, `failed`, or `unknown`; `to` is the session cursor after the turn; `rss_bytes` is the resident bytes of the tree that ran the attempt, and is **absent** when that tree could not be measured; `effects` names the tool calls journaled while the attempt ran whose effects are uncertain, and is **absent** when none were |
| `RunClosed { run, completed, failed, unknown, pending, stopped }` | the run finished, with its counts |

A reader's answer is derived, never stored: an item's state is its last
terminal (`completed` / `failed` / `unknown`), an item with a start and
no terminal is `interrupted`, and an item with no start is `pending`. A
run with a `RunOpened` and no `RunClosed` is an **interrupted run** —
that is the kill, visible in the journal rather than inferred from a
process table.

Invariants a replay enforces, and corruption when broken. Every rule
here holds on **both** replay paths — the writer's and the lock-free
reader's — so a projection can never answer a question the writer
would have called corruption:

1. A terminal names the run that started its attempt.
2. Every attempt has exactly one terminal — a second terminal for the
   same `(item, run)` pair is corruption, and so is a terminal with no
   start (`corrupt_records_fail_the_replay`).
3. `RunOpened` digests never disagree inside one journal: two runs that
   opened against different bytes are not two runs of one queue, and
   the reader refuses rather than project a list nobody queued
   (`a_journal_that_mixes_two_queue_files_is_refused_by_both_paths`).
4. A `RunClosed` names a run that was opened, and each run closes once.

## The event stream

The journal above is durable, but a durable fact nobody can read while
it happens is a fact an operator learns about only at the end. A run
that is heading for a hundred items and a hundred turns needs to be
*watchable* while it runs — by something that is not a terminal, and
without polling a process table.

```
wisp queue run <queue-file> [--session-root <dir>] [--name <queue>]
               [--events <path>] [--retry-unknown]
```

`--events` writes **one JSON object per record, one line each**, as the
run journals it. `-` is stdout; any other path is a file the run
truncates and writes. With the stream on stdout the human report moves
to stderr, so a pipe into `jq` sees NDJSON and nothing else.

The stream is a **view of the journal, never a second truth**:

- Every line is `eve_queue::record_to_json` of a record the run
  committed. The durable record stays in the journal; the stream is what
  the journal holds, projected.
- The sink is called **after** the commit, so a consumer can never be
  told about a transition the journal does not hold. A run killed
  mid-stream leaves a journal a reader can replay.
- A run with no `--events` behaves exactly as before. The sink is
  optional, and a run without one writes nothing extra.

Each line carries the schema tag `eve/queue-events-v0` and an `event`
member naming the record's kind — `run-opened`, `item-started`,
`item-settled`, `run-closed` — with the same member names the status
projection already uses (`item`, `run`, `outcome`, `reason`, `bytes`,
`to`, `from`), so one consumer can read both. Identifiers are plain:
the journal stores them hex-encoded because its custom entries are
line-oriented, and a consumer of the stream is not the journal decoder.

```json
{"schema":"eve/queue-events-v0","event":"run-opened","run":"run-1","digest":"…","items":["one"],"policy":"allow"}
{"schema":"eve/queue-events-v0","event":"item-started","item":"one","run":"run-1","from":null}
{"schema":"eve/queue-events-v0","event":"item-settled","item":"one","run":"run-1","outcome":"completed","reason":"","bytes":7,"to":42,"rss_bytes":4194304}
{"schema":"eve/queue-events-v0","event":"run-closed","run":"run-1","completed":1,"failed":0,"unknown":0,"pending":0,"stopped":false}
```

### The worker's own memory

The bottleneck is **gigabytes per active agent**, not the interface, so a
settled item carries the resident bytes of the tree that ran it: the
agent process *and everything it spawned*, because the plugin
subprocesses are where the memory goes. The number is read once per
item, after the turn that item ran.

It is measured through `observe`, the crate that already attributes
a process tree, and it is **absent when the tree could not be
measured**. Absent is not zero: "not measured" and "uses no memory at
all" are different facts, and only the first one is true of a tree that
could not be walked. The member is omitted from the line rather than
written as `0`.

The `rss` field in the journal is **optional** in `v=1`, not a version
bump: a record written before the worker reported its memory decodes
as "not measured", so a journal an older Wisp wrote is still a journal
this one reads.

Which tree is "the worker" is a decision, not a side effect: the
default probe measures the process the queue runs in, and a host that
means something else — a pool that runs each item in its own process,
say — installs its own probe with `QueueRun::with_memory_probe`.

A refused run writes **no** stream at all: the file is opened after the
queue parsed and the journal opened, so a refusal leaves nothing behind.

What this is not: a protocol. The stream is one file of JSON lines, not
a socket, not a request/response surface, and not a wire contract
between processes that can be relied on to stay shaped. It is the
*observation* a supervisor needs — a run's transitions as they happen —
and the journal remains the record a reader can always re-derive.

## The order is the contract

`QueueRun::run` is seven steps:

1. **Validate the queue.** Parse, bounds, uniqueness, digest. A refusal
   writes nothing and starts nothing.
2. **Open the journal** and replay it. A record that breaks an
   invariant is corruption, refused loudly: a journal that will not
   replay is unreadable, not empty.
3. **Guard the digest.** Every prior `RunOpened` must carry this
   file's digest. Otherwise refuse — resuming a changed list would run
   settled items' neighbours against new text and call it continuity.
4. **Close the attempts a kill left open.** For every item with a start
   and no terminal, journal `ItemSettled { outcome: unknown, reason:
   "run <r> ended without a terminal" }`. Nothing is re-run before its
   predecessor is accounted for, and no attempt is ever left open.
5. **Journal `RunOpened`** for this run (`run-<n>`, continuing across
   runs in the same journal, exactly as worker identity does).
6. **Run the outstanding items in file order.** Per item: check the
   stop signal, journal `ItemStarted`, run the turn, journal
   `ItemSettled`. A failed item does **not** abort the queue — the whole
   point of a queue is that item 7 still runs when item 3 was refused;
   the exit status is what reports the failures.
7. **Journal `RunClosed`** with the counts and whether the stop signal
   ended it early. An early stop leaves the rest `pending`, not
   `unknown`: nothing was attempted, and the journal must not claim an
   attempt that never began.

## Resuming is the same code path

There is no separate "resume" mode: every run reads its own journal and
runs what is outstanding. That is what makes the contract testable —
"continues rather than restarts" is the same assertion as "the second
run journals no start for an item that already has a terminal".

- An interrupted item is **re-run** in the new attempt, after step 4
  has journaled the interrupted attempt as `unknown` — unless the
  attempt left journaled tool side effects. Re-running is the useful
  default for a queue of *work items* whose effects are known-absent;
  the journal never claims the interrupted attempt succeeded, it claims
  exactly what it knows.
- The session is reopened through the same `ChatSession::open` the retired
  workbench used (see `docs/design/web-retirement.md`), so a resumed run
  continues the same durable transcript rather than starting a fresh one.
- The run identity is per run, not per queue, so a resumed run's records
  never overwrite the run that was killed.

## Worker loss and uncertain effects

A lost worker is not replayed blind. The host reports, per attempt, the
tool names the session journaled between the attempt's start cursor and
now (`ItemRunner::journaled_effects`); the queue stamps them on the
attempt's `Unknown` terminal as the `effects` member, names them in the
terminal's reason, and refuses to re-run that item automatically.

- **Before a journaled side effect** — no admitted side-effecting call
  in the window — the interrupted attempt settles `Unknown` with empty
  effects and the item is re-run in the new attempt, exactly as before.
- **After a journaled side effect** — the window holds an admitted call
  the shape rule classifies side-effecting (`fs/write`, `tool/shell`,
  `bash/run`, …) — the attempt settles `Unknown` carrying those tool
  names, the item waits for a person instead of retrying, the rest of
  the queue still runs, and the run exits nonzero until the item is
  retried or resolved. A read-only call by shape (`fs/read`,
  `git/status`, `tool/read`, …) is not an uncertain effect; the shape
  rule is the approval gate's own classification, never a sandbox claim.
- **A host that cannot read its own journal** reports the failure, and
  the queue treats it as uncertain exactly like a journaled side effect:
  the attempt settles `Unknown` with `journal-unreadable` and waits.
- **`--retry-unknown`** re-runs items whose last terminal is `Unknown`,
  uncertain effects included — the operator's explicit decision to redo
  the work, never the default. Without it a resumed run journals no
  start for the uncertain item (`starts` stays zero until it is picked
  up again), so "which items retry" is answered by the journal, not by
  timing.
- The `effects` member is optional in `v=1` exactly like `rss`: a record
  written before the field existed decodes as empty, and a present but
  malformed member is corruption rather than silence. The status
  surfaces it: the item line reads `unknown (uncertain effects: …)`, the
  JSON projection carries `effects`, and the run exits nonzero while an
  uncertain item stands.


## What a turn is

The per-item turn is the **existing headless turn**: `ChatSession::exec_turn`,
the same path `wisp exec` and `wisp worker` drive — no second agent
runtime, no second provider path, no parallel queue session. The
headless reference consumer (`wisp run --headless`, the M0 scripted
provider in `main.rs`) is *not* re-run per item: it is a fixture that
proves the null frontend, and driving a real queue through it would
journal scripted answers. What the queue reuses from that surface is
its discipline: after every item the run reads the session's durable
cursor back and stamps it into the item's records, so an outcome is
correlatable with the journal that produced it.

Two shapes are refused before a turn:

- a task that is a *session command* (a leading `/` or `!`), because
  `exec_turn` forks on those and an item would run `/fanout` or a shell
  escape in the queue's own session. Both halves are pinned now, and the
  whitespace with them
  (`a_bang_or_padded_command_shaped_task_fails_without_aborting_the_queue`).
  Two precisions the sentence above glosses: `exec_turn` forks **only** on
  `/`, so the `/` arm is the dangerous one and the `!` arm keeps a
  shell-escape-shaped string out of that session's turn stream rather than
  preventing a fork; and the rule trims leading whitespace first, so
  `"  /fanout 1 hi"` is refused too — stricter than the fork it defends,
  which is deliberate belt. A *tab* cannot appear in a task at all: the
  queue file is tab-separated, so a tab there is a refusal of the whole
  file (exit 2, nothing run), not an item failure.
- a turn that needs an approval. Headless has no approver, so a pending
  `Ask` fails the item (`exec_turn` already refuses it) instead of
  hanging a run nobody is watching. Under the default `allow` policy a
  tool runs with the operator's own authority — that is the shipped
  safety posture, not a queue-specific sandbox, and nothing here
  narrows it.

## Bound and honest claims

- **Not a sandbox.** A queue turn is a session turn: tools run with the
  user's authority, environment, and working directory. The bounds here
  cover items, bytes, attempts, and the journal — never child
  allocation or privilege.
- **Sequential and single-writer.** A queue run holds the session for
  its whole run, so a second run against the same session is refused by
  the session kernel lock. Parallel independent work is the fan-out's
  job ([`subagent-fanout-v0.md`](subagent-fanout-v0.md)), not this
  one's; a queue is ordered work, and ordering is the contract.
- **No per-item deadline.** A turn has no per-item timer. `SIGINT`
  raises the shared stop latch the active session already observes, so
  an in-flight provider stream or tool cancels through the common
  outcome path; a killed process still leaves its open attempt to be
  settled `unknown` by the next run.
- **A stop signal settles, it does not abandon.** On `SIGINT` the run
  cancels the active turn, journals the in-flight attempt as `unknown`
  with the turn's reason, closes with `stopped`, leaves the rest of
  the queue `pending`, releases the session, and exits 1; a later run
  picks up the pending items without restarting the settled attempt.
- **The reader reads the journal, never the report.** `wisp queue
  status` replays `<root>/queues/<name>` lock-free, so it is answered
  while a run is still writing, and it creates nothing to answer.
- **Not a goal ledger.** A queue file is the operator's own input and is
  not journaled; the ledger records *that* an item ran and how it ended,
  not the item text beyond the bounds above. Session goals stay
  [`goal-ledger-v0.md`](goal-ledger-v0.md); the two are independent, and
  a queue run does not open a goal.
- **No fleet, no scheduler, no watch.** One run, one queue, one process.
  Watching a queue, several queues, and cross-queue budgets are the
  follow-up extensions in
  [`orchestration-v0.md`](orchestration-v0.md).

## Where the proof lives

- `crates/queue/tests/queue.rs` — the contract: items run in order
  and each attempt gets one terminal
  (`items_run_in_order_and_each_attempt_gets_one_terminal`); a failed
  item does not abort the queue
  (`a_failed_item_does_not_abort_the_queue`); a refused queue writes
  nothing (`a_refused_queue_writes_no_journal`) and every parse
  refusal names its line (`queue_file_refusals_name_the_line`, with the
  grammar's comments, blanks, and CRLF proven
  `comments_blank_lines_and_crlf_are_not_items`); a changed file is
  refused (`a_changed_file_is_refused_rather_than_resumed`); a kill
  between items leaves the first attempts settled and the next run
  starts at the unsettled item, with the interrupted attempt settled
  `unknown` first (`a_kill_between_items_is_continued_not_restarted`),
  a second resume does nothing at all
  (`a_second_resume_is_idempotent`), and run identities continue across
  runs (`run_identities_continue_across_runs`); a stop signal closes
  the run early with the rest still pending
  (`a_stopped_run_closes_early_and_leaves_the_rest_pending`);
  a stop raised during an item settles that attempt `unknown`
  (`a_stop_raised_during_an_item_settles_it_unknown_and_closes_stopped`);
  a corrupt record fails the replay
  (`corrupt_records_fail_the_replay`) and a mixed journal fails both
  paths (`a_journal_that_mixes_two_queue_files_is_refused_by_both_paths`);
  each attempt carries the session's durable cursor
  (`the_journal_records_the_session_cursor_per_attempt`) and terminal
  text is bounded at write time, with the full length still carried
  (`long_terminal_text_is_bounded_at_write_time`); the event
  projection names every record kind and stays one object per line
  (`the_projection_names_every_record_kind`,
  `every_projected_line_is_one_object_and_names_its_schema`), and the
  live sink sees exactly the records the journal holds
  (`the_sink_sees_every_committed_record_and_nothing_else`) while a
  run without one behaves as before
  (`a_run_without_a_sink_behaves_exactly_as_before`); the worker's own
  memory rides the settled record
  (`a_settled_item_carries_the_workers_tree_resident_bytes`), the number
  in the journal is `observe`'s own number for that tree
  (`the_recorded_memory_is_eve_observe_s_own_number_for_the_same_tree`),
  the default probe measures the tree the run happens in
  (`the_default_probe_measures_the_tree_the_run_happens_in`), and a
  worker whose tree cannot be measured reports the field **absent**
  rather than zero
  (`a_worker_with_no_tree_reports_the_field_absent_rather_than_zero`);
  an interrupted attempt whose journaled side effect already landed
  settles `unknown` carrying the effect and waits for `--retry-unknown`
  (`an_interrupted_attempt_with_journaled_effects_is_surfaced_and_waits_for_retry`),
  an unreadable effect journal is uncertain, not retried
  (`an_unreadable_effect_journal_is_uncertain_not_retried`), and a stop
  during an admitted call surfaces the journaled effect
  (`a_stop_during_an_admitted_call_surfaces_the_journaled_effect`).
- `crates/cli/tests/queue.rs` — the shipped binary end to end with
  `SIGINT` cancelling an in-flight loopback stream, settling the item
  `unknown`, closing `stopped`, and a later run completing the pending
  item against a second provider response
  (`sigint_settles_the_inflight_item_unknown_then_a_later_run_resumes_pending_items`),
  a worker lost after a journaled side effect surfaces the effect and
  waits for `--retry-unknown`
  (`worker_loss_after_a_journaled_side_effect_surfaces_the_effect_and_waits_for_retry`), plus
  the local echo provider: three queued items produce three journaled
  `completed` outcomes readable by `wisp queue status`
  (`three_items_run_headless_and_each_outcome_is_journaled`), a
  `SIGKILL` mid-queue followed by a second `wisp queue run` continues
  rather than restarting
  (`a_killed_run_is_continued_not_restarted`), a queue file edited
  between runs is refused (`an_edited_queue_file_is_refused`), a
  session-command item fails without taking the queue down
  (`a_session_command_item_fails_without_aborting_the_queue`, which
  drove only the `/` half — a `!` task had never been in a queue file at
  all), and a malformed file refuses before anything runs
  (`a_malformed_queue_file_refuses_before_anything_runs`); the event
  stream is one JSON object per line and agrees with the journal
  record for record
  (`a_run_writes_its_events_as_one_json_object_per_line`), the stream
  on stdout keeps the human report on stderr
  (`the_stream_on_stdout_leaves_the_report_on_stderr`), and a refused
  run leaves no stream behind (`a_refused_run_writes_no_stream_at_all`),
  and the stream carries the worker's own tree memory
  (`a_run_streams_the_workers_own_tree_memory`).
- `crates/cli/src/queue.rs` — argv parsing that fails closed before
  any filesystem work, the per-item turn host, and the stream's flag
  grammar (`run_takes_an_events_path_and_status_does_not`).
- `crates/queue/src/lib.rs` — unit fixtures for the record codec
  over every record shape including a hostile one
  (`the_record_codec_round_trips_every_shape`), the digest
  (`the_digest_is_stable_and_hex`, `digests_change_with_the_bytes`),
  char-boundary truncation
  (`summaries_truncate_at_a_char_boundary`), the run policy codec
  (`run_policies_round_trip`), identity shapes
  (`item_and_run_identities_reject_bad_shapes`), and an empty journal
  reading empty without creating anything
  (`a_journal_with_no_records_reads_empty`); a record written before the
  worker reported its memory still decodes
  (`a_record_without_the_memory_member_decodes_as_not_measured`), and a
  record without effects decodes empty while garbage effects are
  corruption
  (`a_record_without_effects_decodes_as_empty_and_garbage_effects_is_corruption`).
- `crates/observe/tests/measure.rs` — the rule the measurement rests
  on: a tree that cannot be walked reports no resident bytes rather than
  a fabricated zero
  (`a_tree_that_cannot_be_measured_reports_no_resident_bytes`).
