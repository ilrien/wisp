# Model follow-up turns v0 (R1)

## Goal

Close the loop the current slice leaves open: after approved tool
plans execute, return structured results to the provider and resume
the same durable loop. No ABI v0 change: this is a conversation
driver over the existing adapter, journal, and approval seams.

## Non-goals

- Anthropic/Gemini tool calling stays out of scope in v0. Both
  shapes already reject advertised tools loudly
  (`shapes.rs:chat_body`); a follow-up carrying tool history to
  either shape fails the same loud way, never a silent text
  downgrade.
- No autonomous multi-step agents: follow-ups run to a bound and
  stop; orchestration (subagents, background tasks) is R3.

## Contract

1. **Trigger.** A live turn whose assembled tool plans all reach a
   terminal verdict (executed, refused, denied, or failed) queues
   one follow-up round. A turn with no tool calls, or with plans
   still awaiting approval, queues none.
2. **Result record.** Each settled plan yields exactly one
   `ToolResult { call_id, name, success, output }`, captured at
   dispatch time from the existing verdict (`calls`) plus the
   bounded output already held for display (`shell_output`).
   Output is capped at `MAX_TOOL_RESULT_BYTES` (8 KiB); over-cap
   output is truncated with a marker, never dropped silently.
   Refusals and denials yield `success: false` with the reason as
   output, so the model observes the verdict it caused.
   **The verdict must be this plan's.** The executor's `calls` list is
   consulted by name, and a success recorded under a *different* tool's
   name is refused rather than reported as this plan's result — otherwise
   a model is told a call it did not make succeeded, carrying output it
   never asked for. The guard was unexercised: every fixture that reached
   it passed a matching name, so it could have been dropped as
   "unreachable, then unreachable". It is pinned, together with the fact
   that it is *hardening*: `calls` is appended with the plan's own name, so
   a mismatch needs an executor that mis-records one
   (`a_verdict_recorded_under_another_name_is_not_this_plans_success`).
3. **History assembly.** The follow-up request is the prior
   conversation plus, in order: this turn's question, the assistant
   turn (text plus the wire tool calls it made), then one tool message
   per result. The prior conversation is the journal's own exchanges,
   bounded so the request still fits the model's window
   (`docs/design/model-context-v0.md`); before that change this clause
   said "the prior conversation" and meant only this turn's question.
   `ChatMessage` gains `tool_call_id: Option<String>` for tool
   role and `tool_calls: Vec<WireToolCall>` for assistant role;
   the OpenAI renderer emits `tool_call_id` and the assistant
   `tool_calls` array. Anthropic/Gemini renderers reject the new
   fields: they never see tool history — a follow-up carrying any
   to either shape fails loudly before any byte is sent (see non-goals).
4. **Bounds.** `MAX_FOLLOWUP_ROUNDS = 8` per submitted line; the
   per-model context budget (`turn::context_budget`) applies to
   the whole assembled history each round, and a round that
   exceeds it ends the chain with a visible error. Every round —
   round 0 (the submitted line) and each follow-up — journals its
   own `CallUsage` in the same loop run as its text, so a line's
   tokens and cost are the sum of its rounds' records and are never
   held back until the chain ends.
5. **Durability, and what a chain is not.** The assembled chain
   (tool-call correlation ids and the per-round assistant turns) is
   in memory: it is not journaled and not rebuilt on open, so a
   crash, `/cancel`, or `/restore` between rounds ends the line
   rather than resuming it. **The negative is pinned, not just the
   replay** (`a_reopened_session_does_not_resume_an_interrupted_chain`):
   a chain paused on an unanswer approval is dropped without an answer
   and the session reopened — no chain, no prompt comes back, and no
   second provider round is requested, because the mock is scripted
   with round 0 alone. That is the half a durability feature would
   silently break: journaling the chain would bring back a paused
   line with its prompt already settled, firing a side effect with
   nobody at the keyboard, while every replay assertion still held.
   What is durable is billing: every round
   already committed its text turn and its `CallUsage` before the
   next round started, so an interrupted line keeps the tokens it
   spent and never bills them twice. **Both halves are pinned across a
   kill**, not just within a live run
   (`reopening_a_session_never_bills_a_committed_turn_twice`): the
   frames committed before the drop are still exactly those frames
   after the reopen, in order and with an unchanged total, and turn
   numbering resumes *after* the committed history rather than
   restarting at 1. The transcript half of the same survival claim is
   `kill_and_reopen_restores_transcript`; the live-run count is
   `usage_events_journal_billed_facts`. Retries within a round reuse
   the existing `TurnEvent::Retry` repaint contract.
6. **Approvals.** Follow-up rounds never bypass approval: plans
   assembled by round N+1 queue behind the same Ask seam, and a
   pending approval pauses the chain until answered. The seam is the
   same `process_next_model_call` path round 0 uses, so the guarantee
   is structural rather than per-round bookkeeping — a follow-up plan
   for a tool that is *not* yet approved this session stops the chain
   and prompts again under an explicit Ask default. The unit fixture
   `a_followup_round_plan_asks_again_behind_the_seam` opens without
   any denied name so it can exercise the generic gate on
   `tool/shell` in round 0 and `tool/edit` in round 1; a name the
   operator denied is refused before Ask, and production Ask coverage
   uses tools that are not denied. A tool already granted for the session
   is admitted as `AllowedBySession` without re-prompting — that is the
   documented session-grant rule, not a bypass, so the claim is about
   the seam and not about re-asking for a grant the operator already
   gave.

## Wire shapes (OpenAI)

Assistant turn with calls (as sent):

```json
{"role":"assistant","content":"<text>",
 "tool_calls":[{"id":"<call_id>","type":"function",
  "function":{"name":"<name>","arguments":"<args>"}}]}
```

Result turn per settled plan:

```json
{"role":"tool","tool_call_id":"<call_id>",
 "content":"<output head>"}
```

`call_id` is the provider-issued wire id preserved from assembly
through dispatch; names and ids are re-validated at render time
(non-empty, bounded, no control bytes).

## Tests (mock-first, no live models)

- Scripted two-turn mock: turn 1 streams text + one tool call;
  the harness executes a canned tool; turn 2 receives history
  and answers text. Asserts the request bodies byte-for-byte
  (assistant `tool_calls` echo, result `tool_call_id` match).
- Refusal/denial results surface `success: false` with the reason.
- Round bound: a mock that always emits tool calls stops after
  `MAX_FOLLOWUP_ROUNDS` with a visible error and journaled
  partial history (`followup_round_bound_ends_chain_loudly`).
- Budget: history exceeding `context_budget` ends the chain loudly.
- The conversation reaches the model: the second request carries the
  first exchange, a reopened session's request carries it too, and a
  conversation that does not fit drops its oldest exchange whole
  (`the_model_is_given_the_conversation`,
  `a_resumed_session_still_gives_the_model_its_history`,
  `the_conversation_the_model_is_given_is_bounded`).
- Shape guard: follow-up history to Anthropic/Gemini shapes errors
  before any byte is sent.
- Journal replay: a crashed-then-reopened line replays without
  duplicating tool results or losing the usage it journaled
  (`reopening_a_session_never_bills_a_committed_turn_twice`).

## Rollout

1. `ChatMessage`/`ChatRole` extensions + OpenAI renderer (provider).
2. Result capture at dispatch + follow-up driver in `submit` (cli).
3. Mock-turn tests + replay test; `verify.sh` + `test-gates.sh` green.
