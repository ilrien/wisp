# Session-orchestration extension contract v0 (EVE-37 / EVE-63)

This is the design baseline for the external `subagents` capability.
EVE-63 implements the bounded request/result handoff, separate child
journals, and fresh-context review slice in [`subagents-v0.md`](subagents-v0.md)
without changing core. The deeper supervision extensions below remain
explicit follow-up work: they are not silently claimed by the EVE-63
completion contract. Core stays unaware that subagents exist; the host owns
the runner, reviewer, approval policy, and process containment.

## Shape: parent owns everything, children own nothing shared

- A subagent is a supervised child session: the parent holds the
  child's handle; the child holds no handle on the parent, on
  siblings, or on any shared writer. Communication is message-passing
  through the parent only (task assignment down, results up). There
  is no child-to-child channel, no shared journal, no shared lock.
- Each child gets its own session id and branch. The EVE-63 slice keeps
  child sequence history in the child's own session dir and never merges it
  into the parent's journal. The parent journals one typed `Spawned` record
  and one terminal `ChildCompleted`/`Failed` record per child under
  `eve/subagent-handoff-v0`; provenance is the orchestration plugin, never
  the child.
- Result provenance: the parent records the child's terminal payload bytes
  verbatim plus the child's session id and measured counters. The
  `FreshReviewContext` can only be built from that bounded result, so a
  reviewer cannot obtain the parent transcript or child writer through the
  public contract. A future supervision extension will add final-sequence
  fields and brief hashes required by the full orchestration record.

## Follow-up supervision extensions: depth, concurrency, budget

The following controls extend this design past the EVE-63 bounded handoff
slice. Depth is shipped; concurrency and budget are the next extension.
Every one of them is parent-enforced, and the depth chain is enforced by a
stamped counter rather than by the absence of one:

- Depth: a child of depth `d` may spawn only while `d` is below
  `MAX_HANDOFF_DEPTH` (4, `crates/subagents/src/lib.rs`). Depth is
  stamped on the spawn record and on the `ChildStarted` record the
  parent writes into the child session's handoff journal before the
  child starts; every spawn record carries `depth + 1`, so a fan-out
  running at depth `d` stamps its children `d + 1`.
  **Shipped:** `Fanout::with_depth` re-exports the value the journal
  already carries, and `Fanout::run` refuses before the journal opens
  when `self.depth >= MAX_HANDOFF_DEPTH`, returning
  `FanoutError::Invalid` naming the cap
  (`a_fan_out_at_the_nesting_cap_is_refused_before_journaling`). The
  refusal is a session error line, not a journaled terminal: no spawn
  record, no session dir and no process come into existence, so there
  is nothing to journal a `refused-depth` record *for*. What the
  parent does hold is the durable `Spawned` record, which carries the
  same depth the child was stamped with — a child that lies about its
  depth is recorded against the real one — and the child reads that
  record rather than a variable in its own environment, so the cap
  is parent-enforced: a worker that can start any process can clear
  its own env but cannot rewrite the record its parent wrote.
  **Held by construction *and* by the cap:** a worker is a headless
  `wisp worker` process whose approval catalog is never staged and which
  refuses a brief that is a session command, so it cannot start a nested
  fan-out at all — and that absence is now backed by a stamped counter
  that refuses the spawn before it exists, rather than being the only
  thing holding the property.
- Concurrency: at most `max_children` live children per parent
  (default 4). Beyond the cap the parent queues (bounded queue,
  default 16) or refuses — never silently drops, never unbounded
  growth. Queue overflow refuses loudly with the brief hash so the
  parent can retry deliberately.
  **Shipped:** `fanout` bounds how many workers one fan-out may
  promise (`MAX_WORKERS`, 8) and how many calls may be in flight
  (`FanoutConfig::concurrency`, default 4). It refuses rather than
  queues, before any child exists.
- Budget: each child receives a byte/turn quota carved from the
  parent's quota (EVE-12 admission + quota ledger), never additive:
  spawning must reserve the child's full budget up front, and a spawn
  that would exceed the parent's remaining budget is refused. The
  child's spend is reported on termination and reconciled to the
  parent ledger; a child that dies unreconciled is charged in full
  (fail-closed accounting — death never mints budget).
  **Shipped:** each worker runs under a per-handoff
  `HandoffBudget` (input, output, turns, tools, events) the coordinator
  enforces, and a breach settles as `failed`. A fan-out with
  `FanoutConfig::parent_budget` carves those budgets out of the parent
  aggregate: the batch total reserves up front (an over-budget batch is
  refused before anything is journaled), each settle reconciles the
  worker's measured spend, and a worker that dies unreconciled is
  charged its full reservation. The remainder rides the report
  (`FanoutReport::parent_remaining`); the journal carries the same
  arithmetic's inputs (`Spawned` budgets, `ChildCompleted` actuals) so
  a host replays it after a crash
  (`parent_quota_drops_by_the_childs_measured_spend`,
  `parent_quota_refuses_a_batch_that_does_not_fit`,
  `parent_quota_charges_a_dead_worker_in_full`).

## Follow-up supervision extension: cancellation

- Cancelling a parent cancels all live children first (depth-first,
  bounded grace per child per the supervision shutdown contract),
  then the parent. A child cannot outlive its parent: orphaning is a
  contract violation, and the parent's cancellation path must reap
  before it reports cancelled.
  **Shipped, retired host:** one cancel raised the fan-out's stop
  signal (the retired workbench's Cancel button did; a headless/CLI
  cancel does now — see `docs/design/web-retirement.md`)
  (a fan-out owns its session lock, so the stop handle is raised before the
  route tries that lock), which drives `eve_supervise`'s own cancel ladder
  across every worker —
  close admissions, settle unstarted, signal in flight, drain to the
  grace, terminate the remainder — and every child is reaped before the
  fan-out returns. A worker killed past the drain is journaled with
  unknown effects, never a fabricated result.
- Cancelling one child never touches siblings or the parent. The
  child's terminal is `cancelled` with the cancelling sequence
  referenced, journaled in the parent as usual.
- Structured-cancellation semantics (EVE-17) apply at every level:
  an in-flight tool call in a cancelled child settles Unknown, and
  the Unknown — not a fabricated result — is what the parent
  receives. The parent must handle Unknown children as a normal
  outcome, not an error path.

## Follow-up supervision extension: approvals

- A child's tool calls pass through the same approval gate as any
  plugin (EVE-18), with the child's session id as the actor. Policy
  rules may additionally key on `depth` (e.g. deny network tools
  below depth 0) — but the mechanism is the existing gate, not a
  parallel permission system.
- Spawn itself is a gated tool call: the parent's policy decides
  whether this parent may spawn at all, with what depth, and which
  brief schemas. A child cannot grant itself spawn rights; the spawn
  tool is simply absent from every child's catalog.
  **Shipped by absence:** the fan-out is not a model-callable tool.
  `subagents`' `subagent/spawn` and `subagent/review` descriptors
  are refused by the approval catalog until a host stages that crate's
  manifest, and no shipped host stages it; a fan-out is started by the
  session command or by argv, not by a tool call.
- Denials journal nothing in the child (EVE-18) and surface to the
  parent as a `denied` terminal with the gate's reason — provenance
  preserved, no silent stall.

## Lifecycle sequences (normative)

Spawn: `policy-check(spawn) → reserve budget → assign session+branch
→ journal spawn record → start child → parent continues`.
Success: `child RunEnd → reconcile budget → journal terminal(ok,
payload hash, session, final seq) → release reservation`.
Failure: `child death/error → charge full budget → journal
terminal(failed/unknown, reason) → release reservation`.
Cancel-one: `cancel child → grace → kill/reap → journal
terminal(cancelled) → release reservation`.
Cancel-all: `cancel parent → cancel children depth-first → reap all
→ journal parent cancelled (children terminals first, in order)`.
Refuse: `over any limit → journal terminal(refused-<cause>, brief
hash) with no session created → parent continues`.
Every sequence ends with the reservation released and exactly one
terminal record: no child without a terminal, no terminal without a
prior spawn record, no reservation held past the terminal.

## What stays outside core

Everything except the primitives already implemented: journals,
branches, quota ledger, approval gate, supervision kill/reap, and the
cancellation Unknown-settlement pattern are core-owned and reused
unchanged. The orchestration plugin owns: the child-session
lifecycle, depth/concurrency bookkeeping, budget carving and
reconciliation, spawn-record/terminal-record schemas, brief hashing,
and result admission. If the future implementation finds itself
wanting a core edit (a new journal kind, a cross-session lock, a
parent pointer in the envelope), it stops and re-derives: the
contract's whole point is that coordination lives in the plugin.

## Fixture-based verification requirements (for the full supervision extension)

The full supervision implementation must ship fixtures proving each claim
below. What the extension *already* proves, through the supervised
process fan-out, is marked **shipped** below with the test that proves
it; what it does not prove is marked **future**, and no shipped
behaviour is claimed for it. EVE-63's own four fixture kinds live in
`crates/subagents/src/lib.rs`: the bounded stream
(`spawn_bounds_stream_and_journals_both_sides`), the fresh review
context (`review_is_fresh_and_journaled`), the durable record
(`wire_records_round_trip_without_free_text_delimiter_risk`), and the
failure record
(`output_bound_fails_closed_and_records_failure`,
`abandoning_a_begun_child_settles_it_failed_in_both_journals`). A
fan-out begins every child before it settles any
(`a_fan_out_begins_every_child_before_it_settles_any`), and a reader
can replay the handoff journal while it is still being written
(`a_reader_reads_a_journal_a_fan_out_is_still_writing`).

1. Depth refusal: spawn at the cap is refused before the journal opens, with
   no session dir created and no process spawned. **Shipped** — a cap is
   stamped (`MAX_HANDOFF_DEPTH`, 4) on every spawn record and re-read by
   every worker from the journal rather than from its environment, and
   `Fanout::run` returns `FanoutError::Invalid` naming the cap
   (`a_fan_out_at_the_nesting_cap_is_refused_before_journaling`). The
   refusal is not itself journaled as work, so no `refused-depth` record
   exists and none is planned — what a reader needs to see is the parent's
   `Spawned` record, which carries the depth the child was stamped with.
   A child refuses a brief that is a session command
   (`a_worker_refuses_a_brief_that_is_a_session_command`), which is what
   also holds the property by construction.
2. Concurrency cap: `max_children + 1` concurrent spawns queue or
   refuse per config; overflow refuses loudly with the brief hash.
   **Partly shipped** — the fan-out refuses rather than queues, before
   any child exists: a relative worker program
   (`a_relative_worker_program_is_refused_before_any_child_exists`),
   a refused plan (`a_plan_refuses_before_any_child_exists`), and a
   worker count over `MAX_WORKERS`
   (`a_fan_out_needs_a_count_and_a_brief`). The brief hash and the
   queueing branch are **future**.
3. Budget carving: spawn reserves up front; over-budget spawn
   refuses; dead-child spend charges in full against the parent ledger
   (ledger balances asserted). **Partly shipped** — the per-handoff
   budget is enforced before an attempt can complete
   (`every_child_counter_is_enforced_before_completion`) and an
   over-budget answer settles rather than truncating
   (`output_bound_fails_closed_and_records_failure`). Carving a child's
   budget out of a parent quota, and reconciling the child's spend back
   to it, is **future**.
4. Cancel-all reaps all: parent cancel with N live children leaves
   zero child processes (process-table assertion) and N `cancelled`
   terminals before the parent's own. **Shipped** — a raised stop
   signal settles every worker it started
   (`a_raised_stop_signal_settles_every_worker_it_started`) and a
   finished fan-out leaves no worker process behind
   (`a_completed_fan_out_leaves_no_worker_process_behind`).
5. Unknown propagation: a child cancelled mid-call delivers Unknown to
   the parent, never a fabricated result. **Shipped** — a worker
   killed mid-call settles with its effects unknown rather than open
   (`a_killed_worker_is_settled_failed_rather_than_left_open`), and a
   worker past the call deadline is killed and settled
   (`a_worker_that_never_answers_is_killed_at_the_deadline_and_settled`).
6. No escalation: a child catalog without the spawn tool cannot spawn
   (attempt fails at the gate); depth-keyed policy denies a configured
   tool below its allowed depth. **Partly shipped** — no escalation is
   proved by absence, because a worker refuses a session-command brief
   (`a_worker_refuses_a_brief_that_is_a_session_command`).
   Depth-keyed policy is **future**: no depth is stamped anywhere.
7. Provenance replay: every terminal names session + final sequence; a
   result payload without a producing session is rejected by the
   admission helper. **Partly shipped** — a child identity that
   collides with its parent is refused before any journal is touched
   (`request_rejects_parent_identity_and_oversized_input_before_journal`),
   and every worker's terminal names that worker's own session
   (`one_session_runs_a_fan_out_and_journals_every_worker`). A reader
   never guesses a worker's fate from a missing terminal: a spawn with
   none reads as running
   (`a_worker_spawned_without_a_terminal_reads_as_running`). The final
   sequence in the terminal and the admission helper that refuses a
   payload without a producing session are **future**.
8. Orphan impossibility: killing the parent handle (drop) with live
   children reaps them (Drop contract like supervision shutdown —
   best-effort kill, journaled where a writer still exists). **Shipped**
   — a worker that never starts still ends with a terminal in both
   journals (`a_program_that_cannot_start_settles_every_worker_it_was_promised`)
   and no worker process outlives the run
   (`a_completed_fan_out_leaves_no_worker_process_behind`).

Non-goals for v0: cross-child messaging, child-to-parent streaming
(results only, at termination), migration of a child between
parents, and any autonomous respawn (restarts are a parent decision
with journal semantics, never a supervision reflex).
