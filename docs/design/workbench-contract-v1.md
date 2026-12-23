# Workbench contract v1

Status: retired 2026-Q?. The workbench was removed per
`docs/design/web-retirement.md`; this document remains as a historical
record of the contract the shipped workbench honoured. Every route, error
code, and status below was asserted by the test named beside it at the
time, and nothing below describes unimplemented
behaviour. It supersedes `web-depth-v0.md`, which is kept as the
historical record of the R2 design as drafted; where the two disagree,
this document wins, and the two disagreements found while writing it
are named in §10.

The workbench is a projection, not a runtime. `wisp-web` owns the
localhost HTTP/1.1 transport and nothing else — no loop, no journal,
no provider, no policy — and the CLI daemon behind `SessionService`
keeps the existing durable runtime as the single source of truth
(`crates/wisp-web/src/lib.rs:1-11`,
`crates/cli/src/web.rs:1-5`).

## 1. Transport

- Loopback only: the listener binds `127.0.0.1`, one connection at a
  time, in the calling thread. A second connection is not read until
  the first is answered. (`bind`, `serve`;
  `browser_request_line_serves_the_workbench_page`.)
- Every response ends the connection: `Connection: close` on complete
  bodies and on streams, which carry no `Content-Length` and end when
  the connection closes. Every response carries
  `X-Content-Type-Options: nosniff`. (`write_response`, `open`.)
- One stalled client cannot take the workbench: a 5-second read/write
  deadline covers each connection (`REQUEST_DEADLINE`;
  `stalled_connection_hits_the_deadline`).
- The request reader is bounded and fail-closed: the request line is
  capped at 64 KiB, at most 32 headers of at most 8192 bytes each, a
  repeated header is refused rather than last-wins, the body is
  exactly `Content-Length` bytes and at most 64 KiB, and only
  HTTP/1.0 and HTTP/1.1 are served. Every violation is a `400`
  text reply and the connection closes.
  (`request_shapes_fail_closed_instead_of_being_absorbed`,
  `an_unterminated_line_never_grows_past_the_cap`,
  `http_versions_are_checked_and_garbage_is_rejected`.)
- The three writes refuse cross-site callers before touching
  the service, streamed or plain: `POST /api/v1/prompt`, `/api/v1/approval`, and
  `/api/v1/cancel` answer `403` when `Host` is not loopback (a
  rebound DNS name) or when `Origin` (else `Referer`) names any
  other host (a blind write from a malicious site). Requests with
  neither header are non-browser clients and stay allowed; the
  page's own same-origin POSTs already carry a matching origin.
  No auth, no sessions, no tokens — the browser's headers are the
  check. (`cross_site_posts_are_refused_before_touching_the_service`,
  `a_cross_site_prompt_is_refused_over_the_socket`.)
- Statuses the routes emit all have their own reason phrase, so a
  503 answering "busy" never announces "Internal Server Error":
  200 OK, 202 Accepted, 400 Bad Request, 403 Forbidden, 404 Not Found, 409
  Conflict, 500 Internal Server Error, 503 Service Unavailable.
  (`reason_phrase`; `error_codes_map_to_their_status`.)

## 2. Routes

`GET /` serves the page (`200 text/html`).
`GET /api/v1/health` answers `200 {"ok":true}`.
(`browser_request_line_serves_the_workbench_page`,
`health_and_state_routes_are_json`.)

Every other route is addressed by `?session=` except the list, and a
missing one is `400 {"error":"missing session"}` before the service
is touched — the six reads, the worker projection, and cancel alike.
(`read_view_routes_reject_a_missing_session`.)

| method | path | success | test |
| --- | --- | --- | --- |
| GET | `/api/v1/sessions` | `200 {"sessions":[{"id","high_water","phase","status"}]}`; a session a turn owns reads `{"phase":"busy","status":"session busy","high_water":null}` and the rest still serve | `a_busy_session_is_listed_as_busy_without_hiding_the_others`, `health_and_state_routes_are_json` |
| GET | `/api/v1/session` | `200 {"id","high_water","status","phase","pending_approval","transcript","transcript_truncated","tools"}`; the transcript is the last 2000 view lines with `transcript_truncated` saying so | `health_and_state_routes_are_json`, `the_session_route_serves_a_bounded_transcript_window` |
| GET | `/api/v1/events` | `200 {"events":[{"sequence","kind","call","payload"}],"truncated","high_water"}`; `after=` is a journal cursor, `after=0` replays from the beginning, any other unparsable cursor is `400 {"error":"invalid after cursor"}` | `request_shapes_fail_closed_instead_of_being_absorbed`, `replay_uses_the_post_fallback_session_root`, `replay_treats_reserved_zero_after_as_from_the_beginning`, `replay_treats_only_the_reserved_zero_as_a_client_error` |
| GET | `/api/v1/diff` | `200 {"view_lines","journal_turns","divergent"}` with at most the first two divergent pairs | `read_view_routes_render_byte_exact_json`, `diff_reports_convergence_and_undo_divergence` |
| GET | `/api/v1/checkpoints` | `200 {"checkpoints":[names]}` — names only, no bytes | `read_view_routes_render_byte_exact_json`, `checkpoints_list_names_after_slash_create` |
| GET | `/api/v1/commands` | `200 {"commands":[{"name","argument_hint","summary","category","surface","trust","destructive"}]}`; argv-only commands absent | `read_view_routes_render_byte_exact_json`, `commands_match_session_specs_without_argv_only` |
| GET | `/api/v1/workers` | `200 {"workers":[{"child_session","state","summary","reason","output_bytes"}]}`, one row per worker of the session's fan-out; a spawn with no terminal reads `running` | `the_workers_route_serves_one_row_per_worker`, `the_workers_route_refuses_what_it_cannot_answer`, `the_workers_route_projects_the_session_handoff_journal`, `the_workers_route_answers_busy_for_a_session_a_fan_out_owns` |
| GET | `/api/v1/usage` | `200 {"turns","prompt_tokens","completion_tokens","total_tokens","cost_usd_micro","unpriced_turns","attempts","latency_ms","pricing_version","skipped"}`; cost is null when no priced row exists, never zero-as-success; an unreadable journal is `history-unavailable`, never zeros | `read_view_routes_render_byte_exact_json`, `usage_sums_billed_turns_and_marks_unpriced` |
| POST | `/api/v1/prompt` | form `session`+`text`; `202 {"accepted":true,"message":"queued","high_water"}`; missing fields are 400s before the service; a foreign origin is 403 before the service | `prompt_reaches_service_and_receipt_is_accepted`, `prompt_and_approval_refuse_missing_fields_before_touching_the_service`, `submit_failed_maps_to_server_error`, `submit_reports_failure_and_clears_stale_banners`, `cross_site_posts_are_refused_before_touching_the_service`, `a_cross_site_prompt_is_refused_over_the_socket` |
| POST | `/api/v1/approval` | form `session`+`decision`; `202` receipt with `"answered"`; missing fields are 400s; a decision outside allow/deny/cancel is `invalid-request` emitting nothing; a foreign origin is 403 before the service | `prompt_and_approval_refuse_missing_fields_before_touching_the_service`, `an_unknown_decision_is_an_invalid_request`, `an_answer_does_not_report_an_earlier_refusal`, `cross_site_posts_are_refused_before_touching_the_service` |
| POST | `/api/v1/cancel` | `202` receipt; a foreign origin is 403 before the service; see §6 for what it can reach | `read_and_cancel_routes_answer_busy_instead_of_waiting`, `the_page_cancels_by_closing_the_stream_it_is_watching`, `a_cancel_reaches_a_running_fan_out_through_its_stop_handle`, `cross_site_posts_are_refused_before_touching_the_service` |

Anything else is `404 {"error":"not found"}` without touching the
service — including the stale `/api/v1/replay` name, which was never
a route: the full journal-backed history is `GET /api/v1/events`.
(`unknown_paths_answer_404_without_touching_the_service`.)

## 3. Error codes

The body always carries the code; the status says how to treat it.
Every code below is asserted by `error_codes_map_to_their_status`
unless another test is named.

| code | status | meaning |
| --- | --- | --- |
| `not-found` | 404 | unknown session on any session-addressed method (`unknown_session_errors_on_every_view`) |
| `invalid-request` | 400 | bad decision, bad cursor past the route parser, unusable sequence (`an_unknown_decision_is_an_invalid_request`, `replay_treats_only_the_reserved_zero_as_a_client_error`) |
| `conflict` | 409 | reserved mapping; nothing emits it yet, so the mapping is pinned until the first emitter arrives |
| `session-busy` | 503 | a known session another owner is running; retry once the turn settles (`a_busy_route_answers_503_and_the_page_reports_it`, `a_busy_service_answers_503_over_the_socket`, `read_and_cancel_routes_answer_busy_instead_of_waiting`) |
| `turn-cancelled` | 409 | the operator stopped the turn — a conflict with the session's state, not a failure (`a_cancelled_turn_reports_its_own_code`, `a_closed_stream_cancels_the_turn_in_flight`, `a_cancelled_turn_leaves_the_next_one_able_to_run`) |
| `submit-failed` | 500 | the session attempted the submit and it failed: journal, provider, turn, or a second prompt while an approval is pending (`submit_failed_maps_to_server_error`, `submit_reports_failure_and_clears_stale_banners`, `web_submit_refuses_while_an_approval_is_pending`) |
| anything else (`history-unavailable`, `session-lock-failed`, `session-open-failed`, …) | 500 | server-side failures with no finer classification yet |

Inline 400s that never reach a code: `missing session`,
`missing text`, `missing decision`, `invalid after cursor`.
(`prompt_and_approval_refuse_missing_fields_before_touching_the_service`,
`read_view_routes_reject_a_missing_session`.)

## 4. Busy policy: an answer, never a wait

A submit holds its session's lock for the whole turn. Everything that
merely observes — `sessions` per slot, `session`, `events`, `diff`,
`checkpoints`, `commands`, `workers`, `usage`, and `cancel` — takes
the lock with `try_lock` and answers `503`
`{"error":"session-busy","message":"session <id> is running a turn"}`
rather than waiting. 503 rather than 409: the same request succeeds
once the turn settles, so it is transient, not conflicting.
(`read_and_cancel_routes_answer_busy_instead_of_waiting`,
`a_busy_service_answers_503_over_the_socket`.)

The two writes keep the blocking lock, because they *are* the turn:
a prompt behind a running turn queues — refusing it would discard the
operator's input — and an approval is never answered from behind,
because an Ask is what a turn returns, so the session is idle and
unlocked while one is pending. Cancel is the one write on the fast
path, because blocking would only wait for the turn it was meant to
stop. (`the_page_renders_and_answers_a_pending_approval`.)

Three cases stay distinct: an unknown session is `not-found` (busy is
only about a known session another owner runs), a poisoned lock is
`session-lock-failed` (no retry can fix it), and the list never fails
whole for one busy session — it reports that session's row as busy
and keeps serving the rest, because the tab bar must not lose
sessions to a turn. (`unknown_session_errors_on_every_view`,
`a_busy_session_is_listed_as_busy_without_hiding_the_others`.)

Reachability is stated, not implied: on the serial transport a busy
answer is reachable only when something in this process already owns
the session — a second connection cannot even be read while the
turn's own connection is open — so the policy is pinned for the
concurrent transport and the in-process callers rather than observed
over the socket mid-turn.

## 5. Streaming: the turn, on the connection that causes it

`POST /api/v1/prompt` (and `/api/v1/approval`) with
`Accept: text/event-stream` answers `200 text/event-stream` and
reports the turn as it happens; without the header the same route
answers its byte-for-byte `202` receipt. There is no second route,
no GET channel, no chunked framing, no websocket.
(`a_prompt_asked_for_as_a_stream_answers_frames`,
`a_prompt_without_the_stream_accept_still_gets_its_receipt`,
`an_approval_answer_asked_for_as_a_stream_answers_frames`,
`the_page_streams_a_turn_without_a_manual_refresh`.)

The header goes out with the *first* event, not before: a refusal
before anything is emitted (unknown session, busy session, pending
approval, missing fields) still gets its ordinary status code and
JSON body. A failure after the stream opens is a `failed` frame,
never a `done`. (`a_refusal_before_the_first_frame_keeps_its_status_code`,
`a_failure_after_the_stream_opens_is_a_failed_frame`.)

Five event names and nothing else, each frame `event: <name>` +
`data: <json>` with a blank line between frames:

- `line {"role","text"}` — a whole line appended after the line in
  progress (system output, tool status, a shell result).
- `text {"role","text"}` — the new text of the line being written;
  only the delta travels, because re-sending the whole line per
  fragment would be quadratic.
- `reset {"role","text"}` — a retry cleared the line and is
  repainting it; the client drops what it buffered for that line.
- `failed {"code","message"}` — the turn failed after the response
  opened; the code is what a client branches on.
- `done {"high_water","bytes","truncated"}` — the turn settled;
  `high_water` is the journal's durable mark and the journal stays
  authoritative over the view's projection.

A payload past the 64 KiB frame cap is delivered as consecutive
frames of the *same* event whose `text` fields concatenate, every
piece but the last carrying `"cont":true`. The cut is inside the
text, on a character boundary, never inside a JSON escape, so each
piece is a complete JSON document and a continuation is never
confused with a second line.
(`an_oversized_payload_is_delivered_in_reassemblable_pieces`.)

Bounds, enforced by the transport: one frame at most 64 KiB, one
response at most 2 MiB past which the stream stops and `done` says
`"truncated":true` (the terminal is never swallowed by the budget
— a cut stream that says nothing is indistinguishable from a
finished one), 5 seconds per connection deadline, 300 seconds per
response. Nothing keeps the connection warm while a provider is
silent; a client that needs liveness polls `/api/v1/session`.
(`a_stream_is_bounded_by_its_frame_and_total_caps`.)

A client that goes away mid-stream cancels the turn: the transport
reports the closed sink, the service stops the running round, the
provider round ends, the journal keeps nothing from it, and the
next turn starts with a fresh flag. Cancel wins all ties — a
cancelled round is never reported as a provider failure, even when
the cancel arrived on the read that then failed. The text already
seen stays in the view (it was seen); the journal records what
completed, so `/api/v1/diff` is where that difference shows.
(`a_closed_stream_cancels_the_turn_in_flight`,
`a_slash_line_after_a_cancelled_turn_is_not_refused_by_it`,
`a_cancelled_turn_leaves_the_next_one_able_to_run`,
`the_page_cancels_by_closing_the_stream_it_is_watching`.)

## 6. Cancel: two honest answers

- A turn in flight is cancelled on the path that never waits — the
  one it is on: the client closes its stream. The page aborts its
  controller, polls `/api/v1/session` up to 40 times at 250 ms, and
  shows how the session settled (`status=cancelled`), or admits the
  session is still busy if the bound runs out.
  (`the_page_cancels_by_closing_the_stream_it_is_watching`.)
- An idle session is cancelled at the route: holding the lock proves
  no turn is running, so the receipt says `202`
  `{"accepted":true,"message":"no turn was running",…}` — never a
  receipt claiming a cancel that touched no round. The flags are
  still set, so a dispatch already queued against the session stops
  with them. (`read_and_cancel_routes_answer_busy_instead_of_waiting`.)
- A fan-out is the one long operation the route can still reach: the
  cancel raises the run's stop handle *before* trying the lock (which
  the fan-out owns for its whole run), every worker is signalled,
  then killed after the grace, then settled — and the receipt says
  `"fan-out stopping: workers are signalled, then reaped and settled"`
  when the session is busy, or `"no turn was running; a fan-out stop
  was requested"` when it is idle.
  (`a_cancel_reaches_a_running_fan_out_through_its_stop_handle`,
  `the_workers_route_answers_busy_for_a_session_a_fan_out_owns`.)
- A cancel belongs to the turn it stopped: both the provider flag
  and the loop latch clear at the start of every turn, so a session
  cancelled once still runs its next turn.
  (`a_cancelled_turn_leaves_the_next_one_able_to_run`.)

## 7. Approvals: answered in the browser, streamed like a turn

`POST /api/v1/approval` with `Accept: text/event-stream` answers the
pending approval and reports whatever that answer unblocked, on the
same terms as §5 — `text`/`line` frames as the call settles and the
chain continues, a terminal `done`, and a closed stream stopping the
chain. Without the header the route answers its `202` receipt.
(`an_approval_answer_asked_for_as_a_stream_answers_frames`,
`the_page_renders_and_answers_a_pending_approval`.)

Answering owns the session for as long as the chain it unblocked
runs: during that window the reads answer `session-busy`, which is
why the answer is the streamed write §6 can stop. A second prompt
while an approval is pending is refused by name (`submit-failed`,
"an approval is pending; answer it before submitting another
line"), because a second line would join a chain whose call history
the journal has not settled.
(`web_submit_refuses_while_an_approval_is_pending`.)

The page renders the `pending_approval` the state route already
reports as a card with Allow, Deny and Discard, and shows no card
for a busy session, which has no approval to answer. One Allow pins
that tool for the rest of the session through the loop's session
grants, so a later call of the same tool does not ask again; a
refused answer brings the card back, and the banner a refusal
leaves is that refusal's — an answer reports only its own outcome.
(`the_page_renders_and_answers_a_pending_approval`,
`an_answer_does_not_report_an_earlier_refusal`.)

## 8. The page: tabbed, per-session, text-only

- One tab per discovered session, the on-screen one marked and a
  busy one marked `· busy`; Refresh re-reads the list so a session
  created after load gets its tab. Switching tabs is a read.
  (`workbench_page_discovers_sessions_and_views`,
  `the_served_page_script_runs`,
  `the_page_is_tabbed_and_never_paints_another_session`.)
- State, turn, views, approval card, notes, and the streamed frames
  are kept per session, and a read or a stream that resolves after a
  switch is dropped unless it belongs to the tab on screen: a turn
  still streaming into the tab left behind must not paint the
  session now watched. Writes act on the tab they started from and
  record their outcome there.
  (`the_page_is_tabbed_and_never_paints_another_session`.)
- A tab's lifecycle notes are capped at the last 8, not accumulated
  for the life of the page. (`the_served_page_script_runs`.)
- Each of the four read views renders a structured pane with its own
  empty, refusal, and truncation states: names, divergent lines,
  summaries, rows, and event payloads reach the DOM as text
  (`textContent`, never
  markup — a model reply is exactly the string a paste-into-innerHTML
  page would execute), a refusal is named (`not-found — unknown
  session`), an unpriced model says `unpriced`, a windowed transcript
  names `/api/v1/events` as the whole journal, a truncated feed says
  to re-read with a later cursor, and a long event payload is
  clipped at 200 characters with `… (clipped, N bytes)` where N is
  the whole payload in UTF-8 bytes.
  (`the_views_render_readable_panes`.)
- Assistant output is markdown rendered by the page itself — ATX
  headings mapped to `h3`..`h6` (the page owns `h1`/`h2`), nested
  `ul`/`ol` to depth 4, fenced code with its language as a `lang-*`
  class, inline `code` with `**strong**`/`*em*`; links, tables, raw
  HTML, and partnerless markers stay characters, and markup inside
  code spans and fences is never re-parsed. Bounds per message:
  65536 UTF-8 bytes (not parsed at all), 8192-byte lines (that line
  shown as text, the rest rendered), 500 blocks (a stop marker),
  2000 inlines (the unparsed rest stays characters); a degraded line
  clips to 2000 characters and says how much is hidden. No CDN, no
  network, no vendored bundle — the test refuses the page outright
  on any `<script src>`, `<link>`, `@import`, `import(`, or URL.
  (`assistant_markdown_renders_bounded_elements`.)
- The served script *runs* in CI: the node harness executes it with
  DOM and `fetch` stubs, drives discovery, a tab click, and the note
  cap, and asserts the bar, the marks, the switch, and the cap — and
  the harness itself is proven to bite by refusing a script with one
  free identifier. Both require `node` on `PATH` and fail without
  it. (`the_served_page_script_runs`,
  `the_page_harness_fails_on_a_broken_script`.)

## 9. Discovery: the served set is fixed at bind

`wisp web <root>` keeps one session (`chat`) when `<root>/segments`
exists. Otherwise `<root>` is a sessions directory and each
immediate child holding `segments/` becomes one session named for
the child. Ids are 1..=64 chars of `[A-Za-z0-9._+-]`; anything else
is skipped with a stderr notice, never an error, never a guess — as
are symlinked children (a link would serve a journal outside the
root), unreadable entries, and children whose journals will not open
(a bad child cannot take down the sessions that opened fine). A
missing, unreadable, or empty root still opens single `chat` mode;
only a non-empty directory with no servable session fails
(`session-open-failed`). Restart rescans; there is no in-flight
add or remove. (`sessions_directory_discovers_valid_ids_only`,
`single_root_keeps_chat_and_empty_dir_fails`,
`discovery_skips_a_child_whose_journal_is_locked_elsewhere`,
`discovery_refuses_a_symlinked_child_rather_than_serving_it`.)

## 10. Non-goals, restated

- No second runtime: the browser stays a projection over
  `ChatSession`; the journal and watermarks stay authoritative.
- No push channel: polling stays the update model everywhere except
  the streamed write itself — no separate event-stream route, no GET
  channel, no chunked framing, no websocket.
- No concurrent transport: one connection at a time; the busy
  policy (§4) is what answers instead of waiting.
- No PTY or command attachment: a new ambient-authority surface
  that needs its own threat design.
- No hot session add/remove, no auth, no multi-user: loopback,
  single operator, fixed set at bind. "No auth" does not mean
  open writes: the three POST routes refuse cross-site callers by
  origin (§1), so only the served page and local non-browser
  clients can change state.
- No checkpoint bytes over the wire and no new write routes:
  restore stays a slash line through `/api/v1/prompt`.
- No sandbox: worker and turn processes run with the operator's
  authority; the bounds here cover pipes, frames, bytes, and
  lifetimes.

## 11. Where the v0 record drifts

Two claims did not survive the check against the code, and this
document does not repeat them:

- Two Rust doc comments named a `/api/v1/replay` route
  (`SessionState.transcript`, `MAX_TRANSCRIPT_LINES`): no such
  route was ever served — the full history has always been
  `GET /api/v1/events`. The comments now name that route.
- The v0 approval clause names a `session_approved` policy. No such
  symbol exists; one Allow pins its tool through the agent loop's
  session grants (`session_approvals` / `restore_session_approvals`),
  which is what §7 claims.

Everything else in the v0 clauses re-verified against the code as
of this writing and is restated above with its test; the v0 file
itself is untouched (see the header note).

## 12. Proof map

- `crates/wisp-web/src/lib.rs` — transport, framing, negotiation,
  error mapping, page, and the socket-level tests.
- `crates/cli/src/web.rs` — discovery, projections, lock
  discipline, cancel, and the adapter tests.
- `crates/cli/src/session.rs` —
  `web_submit_refuses_while_an_approval_is_pending`: the
  second-prompt refusal the route reports.

