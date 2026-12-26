# Subagent fan-out from a session (v0)

Status: partially retired 2026-Q?. The workbench surface it described was
removed per `docs/design/web-retirement.md`; the fan-out mechanism survives.
`fanout` owns the orchestration; `cli` owns the session and argv
surfaces; the outcome is carried by the CLI/terminal projection (the retired
`wisp-web` route rendered it before). The
bounded request/result handoff it builds on is
[`subagents-v0.md`](subagents-v0.md); the process boundary it starts
workers under is [`subprocess-supervision-v0.md`](subprocess-supervision-v0.md).

## What a fan-out is

A session hands N bounded briefs to N supervised worker processes, runs
them concurrently, and journals one spawn fact and **exactly one terminal
record per worker**. A worker that answered, a worker that was killed, a
worker that refused, and a worker whose process never started all end the
same way in the ledger: a terminal.

- `/fanout <workers> <task words...>` runs one from an interactive
  session; `wisp fanout <session-root> <workers> <task words...>` runs the
  same fan-out from a shell and prints one line per worker.
- The durable record lives in the session's own handoff journal at
  `<session-root>/handoffs` (parent facts) with one child journal per
  worker at `<session-root>/handoffs/children/<worker>`, in the
  `eve/subagent-handoff-v0` schema `subagents` already owns. The
  outcome was read back over the retired workbench's `GET /api/v1/workers`
  route (see `docs/design/web-retirement.md`), through
  `subagents::read_records` -- a lock-free replay, so a reader never
  waits on (or collides with) the writer's session lock. The CLI/terminal
  projection carries it now.
- Every worker runs as its own `wisp` process in `wisp worker` mode, in its
  own session root at `<session-root>/workers/<worker>`, with its own
  journal, its own kernel lock, and no handle on the parent or its
  siblings. Communication is message-passing through the parent: the
  brief goes down, one bounded answer comes back, and nothing else.
- A worker name is 1..=32 bytes of `[A-Za-z0-9._-]` and unique within the
  request. Both ends of that bound are measured, which the earlier plan
  fixtures did not do — they crossed the charset arm (`"../escape"`) and
  the duplicate arm, so no fixture had ever submitted a 32- or 33-byte
  name
  (`a_worker_name_of_the_maximum_length_is_accepted_and_one_byte_more_is_refused`,
  which also pins the empty end, since a nameless worker would mint
  `worker--1` — a legal session id, and therefore not caught downstream).
  **The bound is arithmetic before it is policy:** a name is interpolated
  into both `worker-<name>-<n>` and `wisp-worker-<name>-<n>`, which are ids
  capped at 128 bytes. The cap has to stay well below that, or raising it
  would not enlarge what a worker may be called — it would move the
  failure from a clear name refusal to an identity that cannot be built.
  That headroom is asserted as a number, since it is the one place both
  constants are visible together.
- Worker identity is session-scoped, not run-scoped:
  `worker-<name>-<n>` with `n` continuing across fan-outs in the same
  root, so a second `/fanout` never lands its terminal on the first run's
  worker
  (`a_second_fan_out_in_the_same_root_never_reuses_a_worker_identity`).
  **What "in the same root" needs to mean to a test harness:** the
  handoff journal's lock attaches to the *open file description*, and a
  forked sibling that inherits the descriptor keeps it held until it
  execs (the descriptor is `O_CLOEXEC`, so the window closes there). A
  second fan-out immediately after the first can therefore see
  `Lock(Held(pid_of_a_sibling_child))` — a *transient* hold, not a real
  owner — so the fixture retries a bounded 5s and lets a genuinely live
  holder still fail loudly
  (`retry_while_held`, which matches the typed lock error rather than a
  substring, and which the identity assertions above still catch: with
  numbering regressed to restart at 1, the fixture goes red at the
  assertion, not at the retry).

The session command `/fanout status` lists recorded workers and their
latest review. `/fanout review <worker> <criteria...>` sends one
tool-free request based on a completed handoff. See the [fresh review
contract](subagents-v0.md#fresh-review).

## The order is the contract

`Fanout::run` is five steps, and the order is what makes the ledger
trustworthy:

1. **Validate.** One to `MAX_WORKERS` (8) workers, unique validated
   names, an absolute program path. A refusal happens before any child
   exists and writes nothing.
2. **Journal every spawn.** One `Spawned` fact plus a child journal per
   worker, *before* any worker runs. A parent that dies here leaves N open
   spawns a reader can see -- never a worker whose promise was never
   recorded. A refusal part way through the batch settles the workers it
   did promise rather than leaving them open.
3. **Start the children.** One `supervise::Supervisor` per worker
   (one child each, wrapped in a `CancelSession` for the work ledger), so
   workers genuinely run in parallel instead of serializing on one
   supervisor mutex. A refusal here settles *that* worker as failed and
   leaves its siblings running.
4. **Dispatch.** The admitted `subagent/run` units run on at most
   `concurrency` plain threads, each under the call deadline. The
   supervision layer records exactly one outcome per unit.
5. **Settle and reap.** Every ticket is finished exactly once, then every
   worker child is closed, given its grace, killed if needed, and reaped.
   `Fleet::drop` does this even on the error paths.

## What a worker is

Any program that completes the `eve_plugin_api` handshake and answers one
`subagent/run` call with a bounded reply. The brief is
`context_len task_len\n<context><task>`: two decimal lengths and then
exactly those bytes, so a task whose own text looks like a header cannot
re-parse as a different brief. A brief is additionally capped at the
protocol's own frame size (`MAX_FRAME_BYTES`, 1 MiB), so it can never
outgrow the frame it travels in, and **that refusal is decided before the
header is read** — an oversize frame is `TooLarge` carrying its size, not
`Malformed` after a scan of untrusted bytes. The distinction is the only
reason the two variants exist, and it had no fixture at all:
`BriefError::TooLarge` was named nowhere but its own definition,
construction, and `Display`
(`an_oversized_brief_is_too_large_not_malformed`, which also pins the
accepted side — a frame of exactly the cap is not a size refusal, and a
decodable header buys an oversize frame no exemption). The shipped worker
is `wisp worker --session-root <dir> --session <id>`, which:

- refuses a session root that is not named for the identity the parent
  assigned, because the parent's journaled promise and the worker's own
  journal have to name the same worker;
- runs exactly one bounded turn in that session, with the fresh context
  ahead of the task and nothing else from the parent;
- refuses an answer that does not fit one call rather than letting the
  host truncate it; and
- honors `eve/cancel` *between* calls. A call already running cannot be
  preempted, so the parent's cancel ladder kills the process after its
  grace and the parent journals that worker's effects as unknown.

`WISP_WORKER_PROGRAM` points the fan-out at a different worker
implementation. It is a path, never a search.

## What a worker inherits (as shipped)

The shipped `wisp worker` is a subprocess with the user's ambient
authority, so "inherits" means process inheritance plus its brief, not
a copied transcript:

- **Fresh request data.** The worker gets only its brief — the parent's
  bounded `context` ahead of the `task`, in one `subagent/run` call.
  The parent transcript, the parent's selected `/agents` brief, and
  parent session memory are not forwarded.
- **Inherited process context.** The worker keeps the parent's
  environment (including config, trust, credentials, and the active
  local profile selection such as `WISP_PROFILE_FILE`), provider
  selection, and loadout composition, so its selected loadout members
  and contributed tools follow the same active profile as the parent.
  Its system prompt still loads project docs from its own working
  directory.
- **Own session root.** Each worker journals under
  `<parent-root>/workers/<worker-id>`; its child handoff journal lives
  under `<parent-root>/handoffs/children/<worker-id>` and carries the
  parent-written `ChildStarted` depth stamp.
- **Working directory.** Without `--worktrees`, every worker shares the
  parent's working directory and therefore the same project files,
  `.wisp-chat` memory, and agents. With `--worktrees`, the worker moves
  into `<repo>-worktrees/<worker-id>` on branch `wisp/<worker-id>`
  before its session opens. That tree is a clean checkout of committed
  files: committed `AGENTS.md` is visible, while ignored/untracked
  `.wisp-chat` memory and agents are not copied into it unless the
  inherited `WISP_CHAT_MEMORY_DIR` or `WISP_CHAT_AGENTS_DIR` points
  elsewhere. Worktree isolation removes repository contention, not
  authority.

## Reviewing a completed worker

`/fanout review <worker> <criteria...>` reads a completed handoff and
sends one fresh, tool-free provider request: a system instruction plus
a user message carrying only the worker id, recorded task, output,
summary, and criteria as JSON evidence. The reviewer returns one JSON
object with `approved` (boolean) and a nonempty `summary`; nothing from
the parent transcript, project docs, selected agent, or parent memory
rides that request. The handoff journal records `ReviewStarted` and
either `ReviewCompleted` or `Failed(stage=review)`, keeping the
worker's `ChildCompleted` result intact. In `wisp exec`, SIGINT while
the review request is in flight cancels the provider stream, journals
`Failed(stage=review)` with a cancelled reason, exits nonzero, and
leaves the completed worker result readable and the review retryable.

## Outcomes a reader can see

| journaled state | meaning |
| --- | --- |
| `Spawned`, no terminal | the worker is running, or the fan-out died mid-run |
| `ChildCompleted` | the worker answered inside its output bound |
| `Failed(stage=child)` | killed, timed out, refused, oversized, or never started |

A worker killed past the cancel drain is journaled as `Failed` whose reason
says its effects are unknown; the session's own report calls that `unknown`,
because that is the truth about the worker. A worker whose terminal the
journal *refuses to write* is reported as `unsettled`, never as `failed`:
the journal still shows it running, and the report must not claim a
durable fact the disk refused.

The outcome projection reports a worker with a spawn and no terminal as
`running` (the retired workbench rendered it that way; the CLI/terminal
projection carries it now), because that is exactly what it is; it never
guesses that a dead fan-out's worker is still working.

## Bound and honest claims

- **Not a sandbox.** A worker is a subprocess with the user's authority,
  environment, and working directory. Bounds here cover pipes, calls,
  bytes, and lifetimes -- never child allocation or privilege.
- **A brief is a task, not a session line.** A worker refuses a brief whose
  task starts with `/` or `!`: `exec_turn` forks on those, so accepting one
  would let a brief run a command in the worker's session -- including
  `/fanout`, which would nest a fan-out inside a worker with no depth cap.
  This is how a worker is prevented from spawning, without a cap that a
  future command could route around.
- **Per-worker brief templating.** What each worker gets is its own
  durable identity, its own session root, and its own fresh context,
  plus three per-worker substitutions in the brief: `{{index}}`
  (1-based), `{{count}}`, and `{{name}}` (see `specs()` in
  `crates/cli/src/fanout.rs`; unknown placeholders stay verbatim).
- **Cancellation is bounded, not instant.** A worker mid-call is signalled,
  then killed after the grace, and its effects are journaled as unknown --
  never a fabricated success. Cancellation is the trigger (the retired
  workbench's Cancel button raised it; the session `Esc` key and the
  `/cancel` slash command raise it now, and the headless `wisp fanout`
  CLI installs a SIGINT handler that does the same): a fan-out owns
  its session for the whole run, so the route raises the run's stop
  handle before it tries the session lock. (Ctrl-C in an interactive
  session still always quits, the same way it does in every other
  state — it is the operator's emergency stop and the surface
  must never trap it.)
- **Stamped depth, carved budgets, no streaming.** A worker cannot
  spawn (it refuses session-command briefs, and its approval catalog is not
  staged). The depth the parent stamps on a child is in the `Spawned`
  record in the parent's journal and the `ChildStarted` record the
  parent writes into the child session's handoff journal before the
  child starts; the child reads it from there, not from a variable in
  its own environment, so the cap is parent-enforced. A child's spend
  is carved from the parent quota when the fan-out configures one
  (`FanoutConfig::parent_budget`: reserve up front, reconcile actuals
  at settle, charge the dead in full — see
  [`orchestration-v0.md`](orchestration-v0.md)); and results arrive at
  termination only. Streaming remains the follow-up extension in
  [`orchestration-v0.md`](orchestration-v0.md).
- **The projection reads the journal, never the report.** The projection
  (formerly the workbench's worker view; see
  `docs/design/web-retirement.md`) is a lock-free replay of the session's
handoff journal, so it is answered
  while a fan-out is still writing terminals and it creates nothing to do
  it. What it shows is always what was journaled, which is why a worker
  with a spawn and no terminal reads as `running` rather than as work in
  progress.

## Where the proof lives

Every claim below names the fixture that carries it.

- `crates/fanout/tests/fanout.rs` — one session runs a fan-out of real
  worker processes and every worker is journaled
  (`one_session_runs_a_fan_out_and_journals_every_worker`); a worker killed
  mid-call settles failed rather than left open
  (`a_killed_worker_is_settled_failed_rather_than_left_open`); a worker
  past the call deadline is killed and settled
  (`a_worker_that_never_answers_is_killed_at_the_deadline_and_settled`); a
  worker that never starts is still settled
  (`a_program_that_cannot_start_settles_every_worker_it_was_promised`); a
  raised stop signal settles every worker it started
  (`a_raised_stop_signal_settles_every_worker_it_started`); a finished
  fan-out leaves no worker process behind
  (`a_completed_fan_out_leaves_no_worker_process_behind`).
- The same file also carries the durability claims made above: a second
  fan-out never reuses a worker identity
  (`a_second_fan_out_in_the_same_root_never_reuses_a_worker_identity`), a
  spawn with no terminal reads as running rather than as work in progress
  (`a_worker_spawned_without_a_terminal_reads_as_running`), a reader is
  answered while the journal is still being written
  (`a_reader_reads_a_journal_a_fan_out_is_still_writing`), a root that
  never ran a fan-out projects as empty and creates nothing
  (`a_root_that_never_ran_a_fan_out_projects_as_empty_and_creates_nothing`),
  a relative worker program is refused before any child exists
  (`a_relative_worker_program_is_refused_before_any_child_exists`), and an
  answer over the cap kills the worker rather than being truncated
  (`a_worker_that_answers_too_much_is_killed_and_its_answer_is_not_truncated`).
- `crates/cli/tests/fanout.rs` — the shipped `wisp fanout`, `wisp exec`
  `/fanout`, and `wisp worker` binaries, end to end, with the local echo
  provider: two real workers complete inside a real session
  (`one_session_runs_a_fan_out_and_every_worker_is_journaled`,
  `a_session_runs_a_fan_out_with_real_workers_and_journals_each_one`); a
  brief that is a session command is refused
  (`a_worker_refuses_a_brief_that_is_a_session_command`); a malformed
  brief is refused and a bounded one answered
  (`a_worker_answers_one_bounded_brief_and_refuses_a_malformed_one`); a
  worker refuses a session root that is not named for its identity
  (`a_worker_refuses_a_root_that_is_not_named_for_its_identity`); a worker
  that cannot start is settled failed, not left open
  (`a_worker_that_cannot_start_is_settled_failed_not_left_open`); and a
  worker missing an argument refuses to start at all
  (`a_worker_needs_both_arguments`).
- `crates/cli/src/session.rs` — `/fanout` from a live session: a
  terminal for every worker
  (`a_session_fan_out_journals_a_terminal_for_every_worker`), and a
  refused request that starts nothing
  (`a_session_fan_out_refuses_a_bad_request_before_any_worker`).
- `crates/cli/tests/usable_defaults.rs` — usable defaults and the
  isolated review fan-out through the shipped binary:
  `isolated_review_fan_out_inherits_the_profile_and_hands_off_bounded_results`
  runs two `--worktrees` workers that write and commit in their own trees,
  asserts the tool-free review request carries only recorded evidence,
  merges one worker branch into a clean main tree, and checks the fresh
  brief/inheritance boundary; `worker_brief_carries_fresh_context_ahead_of_task_and_inherits_the_active_profile`
  pins fresh context before task under an active profile's tool
  selection; and
  `cancelling_a_review_keeps_the_worker_result_and_journals_the_failed_review`
  sends SIGINT during a stalled review request and verifies the worker
  stays `completed` while the review settles `Failed(stage=review)`.
- The retired workbench's `workers` route contract and page renderer
  (`crates/wisp-web/src/lib.rs`, removed per
  `docs/design/web-retirement.md`) — historical; the fan-out mechanism
  proof lives in `crates/cli/src/session.rs`.
