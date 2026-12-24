# The model's context v0 (G5)

## Goal

A worker that forgets its own decision is a worker that repeats it.
The model is given the **conversation so far**, not one line at a time:
the turns that came before this one, and then this turn's own question.

Before this, every turn's request carried exactly one message — the
operator's line, with the project docs Wisp injects above it and the
branch note the session carries. The model saw no earlier turn at all,
so "what did we decide last time?" was a question no model could
answer from the request it was given.

## What the request is

A message array, oldest first:

1. **The capability state** (only after a resume, session switch, fork,
   or successful compaction): a `system` message naming the current
   execution policy, the effective tool names offered this turn, and the
   active context sources — project instructions, memory fact count,
   selected agent, and loadout. Earlier assistant turns may claim tools
   or a policy that no longer holds; this state leads the request and
   says it is authoritative over those claims. A fresh session with no
   restored history carries no capability preamble.
2. **The agent brief** (when `/agents` selected one): the named agent's
   profile brief, after the capability state and before the account.
3. **The account** (only when a compaction has happened): the summary
   the model wrote of the history it no longer sees, as a `system`
   message. It stands in for the turns it covers — see "The account"
   below.
4. **The conversation.** The journal's own turns as real provider
   messages: the operator's lines as `user`, the model's answers as
   `assistant`. The turns are *exchanges* — a question and the answers
   that followed it — and an exchange is admitted whole or not at all.
5. **This turn's question.** The operator's line with the project docs
   and the branch note above it, exactly as it was: a turn's own
   request does not change shape because the model now remembers.

The follow-up chain carries the same conversation. A follow-up round is
a request about the same conversation, so the chain's history is the
conversation, then this turn's question, then the assistant turn with
its wire calls, then one tool message per settled result
(`docs/design/model-followup-v0.md`, "History assembly" — that clause
said "the prior conversation" before this change and did not mean it).

## The source: the journal

The conversation is read from the **journal**, not from the transcript:
the operator's notes, the supervisor's steered notes, and the model's
own answers, in journal order.

The journal is the durable record, so a session that restarts gives the
model the same conversation it had before — the conversation is what was
written down, not a memory of the process that happened to be running.

The transcript is the *operator's* view of the same facts, and it keeps
more: tool rows, notices, the compaction notice. Those are not
something anybody said to the model, and they are not sent.

**One read per turn.** The journal is read once, before this turn's
own note is journalled, and the bound is applied afterwards — the bound
is not known until the turn's own question is, because the question and
the tool schemas take their share of the model's window first.

## The account

The **account** is the compaction summary, and it is the model's own
words.

- The summary is written **by the model**, against a fixed template
  (`crates/cli/src/summary.rs`): the goal, the constraints and
  preferences, the progress, the key decisions, the next steps, and the
  critical context. A summary that names all six is one a model can act
  on.
- The summary **carries the earlier one forward**. Each compaction
  covers only the slice that fell out of the window this time, so
  without the earlier summary the account would describe one turn
  instead of the session. The loop recovers the journalled summary at
  attach, so a resumed session continues the account rather than
  restarting it.
- The turns the summary covers are **not sent again**. The summary is
  the model's account of them; sending both would say it twice.

The journal records what kind of summary it is, in the header's
`kind=` field:

- `kind=account` — the model's own words. The turns it covers are
  replaced by the account in the model's view.
- `kind=ledger` — a coverage record: how much was elided, not what was
  said. A **session with no model to ask** writes one, and a ledger
  never replaces anything — the turns it covers are still worth
  sending, because the ledger says nothing about them. A summary that
  predates the distinction is a ledger too: the word did not exist
  before accounts did.

A provider that *fails* is not a ledger's business. The policy fails
closed: the history stays intact, the coverage is not extended, and the
turns stay in the model's view.

## The bound

The per-model input ceiling (`turn::context_budget`) is the whole
budget for the request.

- **This turn's question, the capability state and agent brief when
  present, and the tool schemas take their share first.** They are what
  the turn is about, and the schemas are re-sent on every round of a
  chain.
- **What is left is what the earlier turns may have.** The history is
  admitted **newest exchange first, whole**: an exchange that does not
  fit is dropped, and so is everything older. The conversation the model
  sees ends at its most recent turn rather than in the middle of an old
  one — half an exchange is a conversation that starts in the middle,
  and a model told the answer without the question answers a question
  it was never asked.
- **A conversation that fits in nothing is empty.** The model is given
  this turn's question alone, which is what it was given before.
- **The account is the floor.** It is admitted before any turn, and it
  is not truncated to fit: a summary that says less than it means is
  not an account, so an account that does not fit takes the
  conversation with it.

The measure is the wire's: the escaped length of every text that goes
out, plus the tool schemas (`turn::history_bytes`, `turn::tools_bytes`).
It is the same measure the request is refused with, so the room left
for the history is the room the provider actually has.

The selection is core's (`corelib::context::ContextBudget::select`),
so the rule for what fits is one rule: the newest fitting suffix, and
an exchange is admitted or it is not. The walk **stops** at the first
event that does not fit — it does not pack an older, smaller event
behind a newer big one, because a hole in the view is a turn the model
never saw (`docs/design/context-budget-v0.md`).

## What the bound did not fit is what the summary covers

The bound does two things: it decides what the model is given, and it
**names what it could not hold**. The dropped exchanges are the oldest
ones, and their journal range is the range the session hands to the
compactor — the summary that stands for those turns is written about
*those turns*, not about a byte count.

The account is written **before the turn**, not after it. The model
that is about to lose a turn gets the account of that turn in the same
request, so there is no turn in which the model is given a gap and
nothing in its place. A successful compaction also makes the capability
state due for that same request, so the room is priced again with it
included. A compaction that fails leaves the turns where they were and
does not mark a new capability state: the prior context stays in the
request, the journal keeps them, and the next turn tries again.

The compaction is therefore **range-driven**: the host measures the
conversation the model reads and names the range; the loop owns the
durable write and the provenance (`docs/design/context-budget-v0.md`).
There is no separate compaction budget left — a second measure of the
same thing would be a second truth about the model's context, and the
two would drift.

## Tests

- `the_model_is_given_the_conversation` — the second request carries
  the first question and the first answer.
- `a_resumed_session_still_gives_the_model_its_history` — the reopened
  session's request carries the earlier exchange.
- `resumed_request_carries_current_capability_state_and_sources`,
  `in_process_resume_request_carries_capability_state_and_history`,
  `fork_request_carries_capability_state_agent_scope_and_branch_summary`,
  `compacted_request_carries_capability_state_and_account_within_bounds`,
  and `failed_compaction_leaves_prior_context_usable_on_the_next_request`
  — resume, session switch, fork, and compaction lead with the current
  policy, effective tools (including an agent's narrowed scope), and
  active sources; tool calls stay paired and within the model window.
  `crates/cli/tests/coding_session.rs`:
  `resumed_exec_request_reflects_current_policy_and_active_sources`
  proves the production binary drops denied shell tools from the first
  request and offers them again in the resumed request's schemas and
  capability state.
- `the_conversation_the_model_is_given_is_bounded` — a conversation that
  does not fit drops its oldest exchange whole, and the request still
  fits the model's window.
- `the_compaction_summary_is_written_by_the_model_and_reaches_it` —
  the summary is written by the model against the template, and the
  next turn is given it instead of the turn it covers.
- `crates/loop/tests/compact.rs`:
  `the_previous_summary_is_handed_to_the_policy` and
  `a_resumed_policy_is_handed_the_journalled_summary` — the account
  carries forward, across a compaction and across a restart;
  `a_named_range_is_covered_by_one_summary` and
  `only_what_was_said_is_covered` — the named range is covered, and
  only what somebody said is in it.
- `crates/cli/src/history.rs`: the summary header that does not
  parse is not a coverage claim, a summary without a kind is a
  ledger, and the bound names the range it dropped.

## What this does not change

- The journal. Nothing here writes to it beyond the summary the
  compaction already wrote: the conversation the model is given is read
  from what was already written down.
- The line surface's bytes. `wisp chat`'s piped output is a contract and
  this change does not touch it.
- The account's authority. A ledger still replaces nothing, and a
  summary that predates the `kind=` word is still a ledger.
