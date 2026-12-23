# Provider-over-subprocess conformance (v0)

## Claim

A provider implementation runs through the SAME external plugin
lifecycle as every tool plugin — supervised spawn, handshake,
framed `call`, `eve/cancel` notify, death reaping — and the SAME
public provider contract the loop polls (`looplib::Provider`).
No provider-specific branch exists in `core`,
`supervise`, or `pluginapi` (all three untouched; the
reviewer verifies by reading). `loop` grew one narrow branch
after this was written: a provider turn that FAILS is now its own
event, so a failed turn is journaled `Failed` instead of
`Completed` (see "Loop-level failure visibility" below).

## New crate: `providerhost`

Host-side driver + scripted fixture + conformance tests:

- `SubprocessProvider` (lib): implements `looplib::Provider`
  over `Supervisor::call` + `Supervisor::control_for` +
  `Registry::provider_owner` + `ChildControl::try_notify` only.
- `fixture-provider` (bin): scripted provider plugin speaking
  the wire contract below; argv-driven modes for death,
  oversize, and cancel behaviors (`<script> [die-after=N]
  [big]`; no env reads, parallel-safe).
- `tests/conformance.rs`: the published fixture groups as 20
  supervised-subprocess cases; `src/wire.rs` carries 7 parser unit
  tests pinning the adversarial shapes.

## Wire contract (public, versioned by method names)

- Registration: `ContributionKind::Provider` under a name
  (fixture: `scripted-provider`); the driver resolves the
  owner via `Registry::provider_owner` — unregistered names
  refuse before any spawn.
- `provider/request` with the neutral request → the plugin takes it
  or refuses it. This is the method that makes a **contributed**
  provider possible: the host says what the model is asked, and the
  plugin writes the request in its own shape and puts it on its own
  wire. Without it, a provider whose endpoint wants its own request
  shape would need a change to `crates/provider` — the request
  shape would travel with a release instead of with the plugin.

  The body is exact-keys and flat, each value base64:

  ```
  provider/request {"model":"<b64>","messages":"<b64>","tools":"<b64>"}
  ```

  The `messages` payload is one line per message —
  `<b64 role> <b64 content> <b64 tool_call_id>`, the last field `-`
  when the message answers no call. The `tools` payload is one line
  per tool — `<b64 name> <b64 description> <b64 schema>`. The wire
  carries bytes rather than structure, so a plugin reads a request
  without a JSON library.

  The reply is exact-keys: `{"accepted":1}` (the plugin took it) or
  `{"accepted":0}` (it will not). A refusal is a refusal, not a
  silence: the driver reports it, so the caller learns before the
  turn starts rather than after it produced nothing. A plugin that
  predates this method answers `-32601`, which is the same refusal
  seen from the other side — additive methods are safe for old
  plugins (see `docs/design/plugin-abi-stability-v0.md`).
- `provider/poll` with strict params `{"now_ms":<int>}` →
  exactly one event object (strict subset, no unknown fields,
  padded base64 with padding placement enforced):
  - `{"event":"text","data":"<base64>"}`
  - `{"event":"tool_call","id":s,"name":s,"args":"<base64>"}`
  - `{"event":"finish","reason":"stop|length|tool_calls|cancelled"}`
    (ends one TURN; the stream stays open)
  - `{"event":"usage","prompt":u,"completion":u,"total":u,"cache_read":u,"cache_write":u}`
  - `{"event":"idle"}` (nothing yet; poll again)
  - `{"event":"run_end"}` (ends the RUN; implies the turn's
    finish — the loop closes a dirty turn as completed)
- `provider/cancel` with `{}` → `{"cancelled":<saw-notify>}`
  (usually `true`; `false` when the notify raced the call —
  the tests pin the `true` arm); the next poll after a cancel
  returns `finish/cancelled`.
- Plugin errors are ordinary `CallFailure`s; transport faults
  are `SuperviseError`s. Both mean the same thing to the
  driver: no finish will ever arrive for this turn.

## Driver semantics

- `poll`: cancelled-latched, run-ended, or failed → `TurnEnd`
  (drained, no plugin call). A bare `finish` ends one turn but
  leaves the stream OPEN (the next poll reaches the plugin for
  the next turn's events). Else `provider/poll` round-trip:
  `text` (non-empty → `TextChunk`; empty data counts as idle)
  → `TextChunk`; `tool_call` →
  `ToolCall`; `finish` → latch reason, `TurnEnd`, outcome
  `Complete` (ANY reason: a provider-sent `cancelled` means the
  provider ended the turn itself — only the driver's own
  `cancel()` ever sets `Cancelled`); `usage` → accumulate,
  reset the idle budget, keep polling; `idle` → re-poll (more
  than `max_idle_polls` consecutive idles stalls: default
  1000, tests use 50), then latch `Stalled` → `TurnEnd` with
  outcome `Unknown` (liveness bound, never a hang);
  `run_end` → latch finished, outcome `Complete`, return the
  loop's `RunEnd`. Any failed poll (transport OR `CallFailure`
  OR oversize-output refusal) → latch error, `TurnFailed`, outcome
  `Unknown`: the turn failed, and the event says so.
- `cancel`: latch cancelled; best-effort `try_notify`
  (`eve/cancel`); best-effort short-deadline `provider/cancel`.
  Outcome `Cancelled`. Later polls drain `TurnEnd`. The notify
  and the call share the stdin pipe, so FIFO order proves the
  plugin saw the notify first (asserted via a follow-up
  `provider/cancel` ack).
- Accessors: `usage()` (accumulated counters, missing = 0),
  `last_finish()`, `take_error()` (latched transport/plugin
  failure, human string, no secrets — poll params carry none),
  `turn_outcome()` (`Pending`/`Complete`/`Cancelled`/`Unknown`,
  per-turn: a finished turn with an open stream resets to
  `Pending` on the next turn's first poll, so a later turn's
  failure is never masked by an earlier `Complete`).
- `finish/cancelled` from a NON-cancelled driver is a clean
  `Complete` (the provider ended the turn itself); `Cancelled`
  comes exclusively from the driver's own `cancel()`.
- `poll_event(now_ms)`: **one** round trip, without the driver's own
  idle budget. `Ok(Some(event))` is an answer, `Ok(None)` is "the
  plugin had nothing to say" (an idle plugin, or a usage frame — a
  fact about the turn, not an event in it). The caller that drives the
  turn itself holds its own patience and its own heartbeat. The
  `Provider` implementation keeps the budget for the loop, which has
  nobody else to ask.
- `for_plugin(supervisor, plugin, config)`: binds to a plugin that is
  already known, without the registry. The registry answers "which
  plugin provides this name"; a caller that already answered that
  must not answer it again on every turn.

## Loop-level failure visibility

The `Provider` trait now carries an error signal: a driver
failure is `ProviderEvent::TurnFailed(reason)`, not a `TurnEnd`
that looks clean. The loop stays provider-agnostic — the branch is
one arm over an event every provider already produces — and a
failed provider turn plugged into `AgentLoop` is journaled
`Failed`, not `Completed`.
`provider_death_through_loop_journals_failed_and_stops` pins this
behavior.

Hosts still consult the driver's `turn_outcome()`/`take_error()`
side-channel for the reason: the journal records that the turn
failed, and the driver carries why.

## The six fixture groups

1. `streams_scripted_turn` + `provider_drives_agent_loop_unchanged`:
   text×2 + tool_call + usage + finish/stop + run_end → exact
   `ProviderEvent` sequence, usage counters, `Complete`, then
   one `AgentLoop` smoke turn proving the driver plugs into
   the loop unchanged (the loop test keeps its session root in
   a separate scratch dir: the quota ledger scans the segments
   dir's parent, so script files must never sit beside it).
2. `mid_stream_cancel`: 2 texts, `cancel()`, drain →
   `Cancelled`; plugin observed BOTH `eve/cancel` notify AND
   `provider/cancel` (asserted via a follow-up poll through
   the supervisor); no further events leak.
3. `transport_death_ends_turn_unknown`: `die-after-2` →
   two texts, third poll fails, `TurnEnd`, error latched,
   outcome `Unknown`, supervisor reports the child dead
   (pinned: `ExitedDuringCall`). Plus
   `second_turn_failure_reports_unknown`: a clean first turn
   resets the outcome, so a second-turn death reports
   `Unknown` — never masked by the earlier `Complete`.
4. `exhaustion_without_finish_is_unknown`: script ends with
   no finish → idle budget (50) burns without sleeps →
   `TurnEnd`, `Stalled` latched, outcome `Unknown`.
5. `finish_and_usage_reported`: finish/length + two usage
   frames accumulate exactly; `last_finish()` is `Length`.
   Plus `usage_frames_do_not_burn_idle_budget` (60 usage
   frames under a budget of 50 never stall) and
   `provider_sent_finish_cancelled_is_complete`
   (provider-sent `cancelled` with no driver `cancel()` is a
   clean `Complete`).
6. `backpressure_bounds_host_memory`: 200-event script,
   5 polls → only 5 consumed, plugin alive, rest intact
   (host holds ≤ 1 event; pull, never push). Plus
   `oversize_event_refuses_without_phantom_finish`: a
   128 KiB text event (frame-legal, over the 64 KiB call
   budget) → `CallOutputLimit` latched, outcome `Unknown`,
   the over-budget child reaped while the supervisor stays
   healthy. Plus `provider_death_through_loop_...` (see the
   v0 limitation above).
7. `a_contributed_provider_writes_the_request_in_its_own_shape`:
   the host hands over a request (a model, two turns, a tool),
   and the fixture writes it in **its own** shape — `fixture-v1`,
   with `turns` where the host has `messages` — and puts it on the
   endpoint it was given. The test reads the bytes off that socket:
   the request that went out is the provider's shape and carries
   what the model is asked. Plus
   `a_refused_request_is_refused_not_swallowed`: a fixture with no
   endpoint has nowhere to put the request, refuses it, and the
   driver reports the refusal instead of swallowing it. Plus
   `a_driver_bound_to_a_known_plugin_needs_no_registry`: a driver
   bound to a known plugin drives it without the registry that
   resolved the name, and `one_poll_reports_an_idle_turn_without_ending_it`:
   one round trip is one answer, and an idle answer ends no turn.

The CLI's own tests carry the other half:

- `crates/cli/src/plugin_provider.rs::the_turn_path_drives_a_contributed_provider`:
  a real plugin is spawned, the request reaches it, it writes the
  request in **its own** shape (`fixture-v1`, `turns`) and puts it on
  its own endpoint — and the turn that comes back (the plugin's text
  and the plugin's whole tool call) is the turn an endpoint would
  have produced.
- `crates/cli/src/session.rs::a_contributed_provider_is_picked_by_name`:
  the operator names a plugin that contributes a provider, and the
  session's turns go to that plugin — with no credential involved.

## The session drives it

The wire is pull-based: the host asks the plugin for one event at a
time. The session's turn path is push-based: it wants a stream it can
hand to the surface as the events arrive. The bridge is one seam, in
`crates/cli/src/turn.rs`:

```rust
pub trait TurnSource {
    fn stream(
        &mut self,
        request: &ChatRequest,
        cancel: &CancelFlag,
        on_event: &mut dyn FnMut(ProviderEvent),
    ) -> Result<FinishReason, ProviderError>;
}
```

An endpoint implements it by pushing; a contributed provider
implements it by pulling. The turn above the seam — the request, the
assembly of text and tool calls, the retry, the cancel — is the same
turn either way, so a provider whose endpoint wants its own shape is
a different source and not a different turn.

`crates/cli/src/plugin_provider.rs` holds the plugin half:

- the request crosses as the **neutral** request (`model`, `messages`,
  `tools`) — what the model is asked, not how it is written down;
- the plugin's whole tool call crosses as **one delta**, because the
  plugin's call is whole where the endpoint's is a fragment; the turn
  path assembles both the same way;
- an **idle** plugin is a heartbeat, not an ending: the surface
  repaints and the keyboard is read, so the operator's stop key is
  never held behind the plugin. The session's poll deadline is 250 ms
  and its patience is the endpoint's 30 seconds;
- a **refusal** is a refusal (`ProviderError::Refused`), not a
  transport fault: a plugin that will not take the request is not
  asked again.

The operator picks a contributed provider by name — `/model
<provider> <id>` — with no credential: a contributed provider is not an
endpoint, so it has none to store. The name is resolved against the
loadout's registry (both the declared spelling and the normalized one
reach the same plugin), and the plugin is driven through the same
supervisor the tools run under.

The compaction summary follows the same rule: it is written by the
model that reads it back, so a contributed provider writes it too.

## Non-goals

- No OpenAI bridge in v0 (blocking-stream→poll needs an
  in-plugin pump thread; M1). The scripted fixture IS the
  provider implementation under test.
- No `https`, no retries, no multi-turn provider memory:
  each `SubprocessProvider` serves one turn sequence; the
  host constructs a fresh driver per run.
- ~~A contributed provider has no **catalog**~~ — landed 2026-11-02
  (M3): a provider contribution may declare a static `models` array
  in its manifest ABI block, and `wisp models <provider>`, the model
  picker, and `/model` validation read it without spawning the
  plugin. Absent still means the model id is the plugin's business
  (`/model <provider> <id>` names it, the provider's own name is the
  default). A live `provider/models` query stays a possible post-v0
  extension — additive, so the ABI rules already allow it — for a
  plugin whose models change faster than its manifest.
- The **provider protocol** stays frozen: the bridge changed the
  *host's* use of it (a new `poll_event`, a new `for_plugin`), not
  the wire. An old plugin still answers the same methods.
