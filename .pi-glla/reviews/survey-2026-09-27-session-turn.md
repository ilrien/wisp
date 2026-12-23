# Code Context

Audit of feature 'R1 model follow-up turns' (commit 52b75122): `crates/wisp-cli/src/{session,turn}.rs`,
`crates/wisp-provider/src/*`, `crates/wisp-provider/tests/matrix.rs`, `crates/wisp-cli/tests/coding_session.rs`,
`docs/design/model-followup-v0.md`. Read-only; no cargo run. Doc claims were checked line by line against code.

## Files Retrieved
1. `docs/design/model-followup-v0.md` (1-98) — the contract under audit.
2. `crates/wisp-cli/src/session.rs` (782-810, 1210-1220, 1256-1280, 2349-2545, 2551-2632, 2790-2880, 3000-3300, 3828-3972, 7690-8011) — chain driver, dispatch, restore, tests.
3. `crates/wisp-cli/src/turn.rs` (216-300, 300-395, 44-74) — history budget, `run_turn`, `context_budget`.
4. `crates/wisp-provider/src/provider.rs` (41-95), `shapes.rs` (140-215, 486-620) — `WireToolCall`, render validation.
5. `crates/wisp-provider/tests/matrix.rs` (403-694), `crates/wisp-cli/src/web.rs` (222-250), `crates/wisp-cli/src/session.rs:1873-1896` (`exec_turn`).

## Findings

### [HIGH] [FIX] `submit_web` starts a new line while an approval is pending, splicing a second conversation's tool results into the paused chain's history
- Location: crates/wisp-cli/src/session.rs:1256-1272, 2774-2782, 3010-3012, 2500-2505, 3055-3067
- Evidence:
```rust
pub(crate) fn submit_web(&mut self, text: &str) -> Result<(), String> {
    let mut draw = |_: &ChatView| {};
    self.view.clear_banner();
    if text.starts_with('/') { self.run_slash(text); } else { self.submit(text, &mut draw); }
```
```rust
    chain.history.push(eve_provider::ChatMessage {
        role: eve_provider::ChatRole::Tool, content: result.output,
        tool_call_id: Some(result.call_id), tool_calls: Vec::new(),
    });
```
- Why it matters: `submit_web` has no `pending_tool` gate (the keyboard path does, at `handle_input:2277-2283`), so the shipped web workbench can POST a prompt while a model plan awaits approval. `seed_followup` then returns `false` ("never re-seeds"), the new line's plans are appended to the *paused* `pending_model_calls` (2500), and when the user answers, `dispatch_model_plan` pushes the new line's results into the **old** chain's history — with no assistant `tool_calls` turn that announced those ids. The next round sends `{"role":"tool","tool_call_id":X}` for a call the model never saw; a real OpenAI endpoint 400s and the chain dies. A `!cmd` POST in the same window additionally overwrites `pending_tool` (2774), silently dropping the model plan with nothing journaled. `seed_followup`'s own comment claims "history stays whole" (session.rs:2996-2999) — it does not.
- Suggested change: refuse `submit_web`/`run_slash` while `pending_tool.is_some()` (return a banner like the keyboard path), and never overwrite a live `pending_tool` in `submit_tool`; alternatively, bind a chain id to each plan so results can only join the chain that announced them.

### [HIGH] [FIX] The follow-up chain is memory-only: no crash resume, and the whole line's `CallUsage` is lost unless the chain reaches `end_chain`
- Location: crates/wisp-cli/src/session.rs:1384, 1511, 2467-2479, 3109-3113; docs/design/model-followup-v0.md:47-51, 92
- Evidence:
```rust
    if !chain_started { queued.push(ProviderEvent::Usage(record)); }
```
```rust
    fn end_chain(&mut self) {
        let Some(chain) = self.followup.take() else { return; };
```
- Why it matters: contract 5 claims "Every round journals its own turn (TextChunk/ToolCall/Usage/TurnEnd) … a crash between rounds resumes from journaled history, never from in-memory state." Neither half holds: rounds journal only `TextChunk/TurnEnd/RunEnd` (`session.rs:3232-3237`), the accumulated usage is journaled *only* inside `end_chain`, and `FollowupChain` is never persisted or rebuilt (`followup: None` at 1511 is the only reset; `cmd_resume`/`cmd_restore` never touch it). So a crash, process exit, `/cancel`, or `/restore` between rounds silently drops every token spent on that line (round 0's usage is deliberately deferred at 2477) and the conversation never continues. The test named for the claim (`followup_chain_replays_without_duplicating_results`, 7954-7977) drops the session and reopens it — it asserts a text line replays once, never a crash, a resume, or the usage record.
- Suggested change: journal each round's usage incrementally (or persist the chain to session state) and either implement journal-based chain resume or amend contract 5 to state that a chain is in-memory only and that its usage is billed only on a clean chain end.

### [MEDIUM] [FIX] `/restore` replaces the journal but leaves the live chain and un-dispatched model plans attached to the rolled-back conversation
- Location: crates/wisp-cli/src/session.rs:3960-3966, 1384, 2496-2505, 3295-3300
- Evidence:
```rust
        self.pending_tool = None;
        self.view.clear_permission();
        self.shell_output.borrow_mut().clear();
        self.cmd_resume();
```
- Why it matters: restore resets approvals but not `followup` or `pending_model_calls`. Reachable through the web surface (`submit_web("/restore …")` bypasses the pending-approval gate), after which the next `submit` appends new plans behind the stale ones and `process_next_model_call` (2504) dispatches the **pre-restore** plan against the restored journal; its result is then pushed into a chain whose history describes a conversation that no longer exists. `maybe_follow_up` meanwhile returns early forever while that queue is non-empty, so the restored session's follow-ups are wedged.
- Suggested change: in `cmd_restore` (and `cmd_resume`), end or discard the chain and clear `pending_model_calls`, journaling the discarded line's accumulated usage before the swap.

### [MEDIUM] [FIX] A granted call with empty executor output is told to the model as "executor refused", and `ToolResult.success`/`.name` never leave the process
- Location: crates/wisp-cli/src/session.rs:3083-3102, 3055-3067, 800-804; docs/design/model-followup-v0.md:30-33, 84
- Evidence:
```rust
        let (success, text) = match (verdict, record) {
            (Some((seen, true)), _) if seen == name && !output.is_empty() => (true, String::from_utf8_lossy(&output).into_owned()),
            (_, Some(record)) if !record.decision.is_grant() => (false, format!("denied {name} ...")),
            _ => (false, format!("{name} failed: executor refused (cause in the journaled settle frame)")),
```
- Why it matters: the executor records `(name, true)` for a grant that returns empty stdout (`session.rs:380-381`), which falls into the third arm — the model is told a successful `fs/write`/`bash/run` failed and will typically retry a side-effecting action. Meanwhile `ToolResult.success` and `ToolResult.name` are write-only (`push_tool_result` uses only `output` and `call_id`), so the documented "`success: false` … so the model observes the verdict" is not implemented on the wire at all; the two existing tests only assert on the prose reason.
- Suggested change: treat a grant with empty output as success (use the `verdict` alone) and either render an explicit success/failure prefix in the tool message or drop the `success`/`name` fields and amend the doc contract.

### [MEDIUM] [FIX] `history_bytes` undercounts the rendered body, so the "refuses over-budget chains before any socket opens" guard can pass an over-budget request
- Location: crates/wisp-cli/src/turn.rs:243-260, 266-282; docs/design/model-followup-v0.md:42-45
- Evidence:
```rust
/// Wire bytes the budget counts for one follow-up history: … The rendered JSON envelope adds only
/// fixed framing, so this count refuses over-budget chains before any socket opens.
pub fn history_bytes(messages: &[ChatMessage]) -> usize {
```
- Why it matters: the count sums raw `content`/`id`/`name`/`arguments` bytes only. `openai_body` renders them through `json::esc` (`crates/wisp-provider/src/json.rs:420-440`), which expands `"`/`\`/newline 2x and any control byte to 6 bytes, and the `tools` array (the whole loadout schema set) is re-sent every round and counted nowhere. A 256 KiB counted history of shell output full of quotes/newlines renders to ~1.5 MiB, so the check passes and the provider rejects the request with a 400 instead of the intended local, pre-socket failure the doc promises.
- Suggested change: count `json::esc(...)` lengths (and the tool-schema bytes) rather than raw `String::len`, or state the budget as an approximation in the doc and the rustdoc.

### [MEDIUM] [FIX] A chain round has no cancellation path, so one submitted line can block the single-threaded workbench for ~16 minutes
- Location: crates/wisp-cli/src/turn.rs:312, crates/wisp-cli/src/session.rs:3152-3300, crates/wisp-cli/src/web.rs:222-236
- Evidence:
```rust
        let result = adapter.stream(request, &CancelFlag::new(), &mut |chunk| match chunk {
```
- Why it matters: each round constructs a fresh `CancelFlag` that nothing can set, so neither `agent_loop_cancel()` (the web `/cancel` route) nor Ctrl-C interrupts an in-flight follow-up; `maybe_follow_up` then loops up to `MAX_FOLLOWUP_ROUNDS` (8) times, each with up to `MAX_ATTEMPTS` (3) attempts of 10 s connect + 30 s idle. Because `submit_web` holds the per-session lock and the web server serves requests one at a time, a single prompt submission can stall every workbench request for the duration of the whole chain.
- Suggested change: thread the session's cancel flag (and a per-chain wall-clock deadline) into `stream_turn_with_history`/`run_turn`, and abort the chain when it trips.

### [LOW] [FIX] A mid-chain `/model` switch streams to the new model but prices and journals the line under the pre-switch model
- Location: crates/wisp-cli/src/session.rs:3176-3180, 3226, 3116-3126
- Evidence:
```rust
            let live = self.live.as_ref().expect("provider checked");
            let outcome = super::turn::stream_turn_with_history(&live.adapter, &live.model, history, super::turn::context_budget(&live.model), …
```
- Why it matters: the request uses `live.model` while the accumulation and the final `CallUsage.model` use `chain.model` (`round_cost_micro(&chain.provider, &model, …)` at 3226, `model: chain.model` at 3118). The struct comment asserts "one line never switches providers/models" (`session.rs:2836-2841`) but nothing enforces it, and `/model` is reachable while a chain is paused through the same ungated `submit_web` path as finding 1 — so usage is billed at the wrong model's rate.
- Suggested change: pin the chain to the adapter/model it seeded with (refuse or end the chain on `/model`), or use `live.model` for pricing and record the model actually used.

### [LOW] [FIX] No invariant or test pins that a `tool` message's `tool_call_id` belongs to the assistant turn it follows
- Location: crates/wisp-provider/src/shapes.rs:552-580, crates/wisp-provider/tests/matrix.rs:531-694
- Evidence:
```rust
            ChatRole::Tool => {
                let Some(call_id) = message.tool_call_id.as_deref() else { return Err(ProviderError::Protocol("openai tool message lacks tool_call_id".to_string())); };
                check_wire_id(call_id)?;
```
- Why it matters: the renderer's placement checks are per-message, so the exact history corruption in finding 1 renders successfully and is only rejected by the remote provider. `matrix.rs` pins byte-exact rendering and per-field validation but never asserts correlation with the preceding assistant `tool_calls`, which is why the gap has no failing test.
- Suggested change: have `openai_body` verify each `tool` message's id appears in the most recent assistant `tool_calls`, and add a matrix test for the orphan-id case.

## Architecture
- `submit` (`session.rs:2349`) streams round 0 through `turn::stream_turn_with_tools`, journals `TextChunk[/Usage]/TurnEnd/RunEnd`, and — when the turn yielded plans — `seed_followup` (3002) opens an in-memory `FollowupChain` holding `[User(context), Assistant(text, wire calls)]` and round-0 billing, and *defers* the `Usage` event to chain end.
- Plans dispatch through `process_next_model_call` (2551) → `dispatch_model_plan` (3074) → `dispatch_tool_with_id`, which pushes one `Tool` message per settled plan into the chain (2565 refusal path, 3096 grant/deny path).
- `maybe_follow_up` (3152) loops: bound check (3160) → `stream_turn_with_history` (budget check at `turn.rs:274` before any socket) → usage/round accumulation → per-round journal run → `register_model_call_ids` → assistant turn appended to history → plans queued and dispatched; a text-only round or any error path calls `end_chain` (3109), which journals the single accumulated `CallUsage`.
- Shapes: `openai_body` renders `tool_call_id`/`tool_calls` after per-message placement and id/name/argument re-validation (`shapes.rs:514-620`); `anthropic`/`gemini` call `reject_tool_history` first (144, 200), so tool history is refused before `connect` (`openai.rs:271-272`).

## Start Here
`crates/wisp-cli/src/session.rs:3152` (`maybe_follow_up`) with `submit_web` (1256) alongside it — every finding above is either the missing gate that lets a second line in, or a state/validation gap on the chain the loop drives.

## BLOCKERS
(none) — `vendor/`, `dist/site/`, and the live/TLS paths of `crates/wisp-provider/tests/http.rs` were not exercised; no cargo build/test/clippy was run per instructions, so compile-level claims rest on reading only.

---
**Output:**
Findings above; see the acceptance report.
