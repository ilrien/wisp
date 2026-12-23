# Web depth v0 (R2)

Status: retired. The workbench was removed per
`docs/design/web-retirement.md`; this document remains as a historical
record of what was decided and when, not an active product contract.

> Later surface update (2026-10-29, partly superseded 2026-11-12): the
> fullscreen TUI was retired on that date and restored on 2026-11-12 under
> `docs/design/tui-return-v0.md`, so references below to a bare `wisp`
> opening a terminal surface now describe shipped behavior again. The web
> workbench stays retired and every web-specific decision below remains
> historical. See `docs/design/plain-cli-v0.md` for the line contract and
> `docs/design/tui-return-v0.md` for the fullscreen one.
>
> Historical record. This was the design as drafted for R2, amended in
> place through 2026-09-28. The shipped contract was
> [`workbench-contract-v1.md`](workbench-contract-v1.md) (itself now
> retired), which won everywhere the two disagree (the two disagreements
> are named in its §11).

## Goal

Deepen the localhost web workbench from a single-session debug
projection into a small multi-session mission control with read
parity for the views operators already have on the CLI: diff,
checkpoints, command catalog, and usage. No ABI change, no new
authority: the browser stays a projection over `ChatSession`, the
listener stays `127.0.0.1`-only, and every new route reads through
existing session seams.

## Non-goals

- PTY/command attachment: a new ambient-authority surface that
  needs its own threat design. Deferred with rationale, not
  forgotten.
- Real-time push: **amended 2026-09-28.** A turn may now be
  delivered as it happens, and nothing else changed. A client that
  asks for `text/event-stream` on `POST /api/v1/prompt` gets the
  turn streamed on that same connection; every other client — and
  every other route — still gets one complete `Content-Length`
  body with `Connection: close`, so polling stays the update model
  everywhere else and the journal and watermarks stay
  authoritative. What is *not* added: a separate event-stream
  route, a GET channel, chunked framing, or a websocket. The
  transport stays single-threaded and the workbench stays the only
  owner of its journal, which is why the stream rides the write
  that causes the turn instead of opening a second connection the
  busy policy would refuse. `docs/design/web-depth-v0.md` was
  drafted before any of this; the amendment is the contract, and
  every clause below is asserted by a test.
- Hot session add/remove: the served set is fixed at bind;
  restart rescans. No in-flight root juggling.
- Auth/multi-user: loopback-only, single operator, unchanged.

## Contract

`wisp web` is reachable by name and always was; bare `wisp` no longer
resolves here (it opens the terminal surface), which changes where an
operator has to type one word, not what this surface does.

1. **Session roots.** `wisp web <root>` keeps today's shape when
   `<root>/segments` exists: one session, id `chat`,
   byte-identical routes. Otherwise `<root>` is a sessions
   directory: each immediate child dir containing `segments/`
   becomes one session, id = child dir name. Ids must be
   1..=64 chars of `[A-Za-z0-9._+-]`; anything else is skipped
   with a stderr notice, never an error, never a guess. A
   missing, unreadable, or empty root still opens single `chat`
   mode (fresh workbench roots must work); only a non-empty
   directory with no servable session fails.
2. **One owner per session.** The daemon opens one `ChatSession`
   per root (shared live provider config) and serializes
   commands onto each behind its own lock. Sessions never share
   journal state; a poisoned lock reports `session-lock-failed`
   for that session only.
2a. **Busy is an answer, not a wait.** A submit holds its
   session's lock for the whole turn, so every route that needs
   that session used to block for the turn's length — and on the
   single transport thread that took the workbench with it, so a
   cancel or a poll could not even be accepted. Read routes
   (`/api/v1/sessions`, `/api/v1/session`, `/api/v1/events`,
   `/api/v1/diff`, `/api/v1/checkpoints`, `/api/v1/commands`,
   `/api/v1/usage`) and `/api/v1/cancel` take the lock with
   `try_lock` and answer `503 {"error":"session-busy",...}` when
   another owner is running the session. 503 rather than 409: the
   same request succeeds once the turn settles, so it is a
   transient server condition, not a conflicting request. One
   exception, re-decided 2026-09-28: `GET /api/v1/sessions` is **not**
   a per-session route. It reports a session a turn owns as
   `{"phase":"busy","status":"session busy","high_water":null}` and
   keeps serving every other session, because the tab bar is the one
   surface that must not lose sessions to a turn running in one of
   them. It says only that the session is busy — reading a phase would
   need the lock the turn holds. Every other read route, and the cancel
   route, still answer `session-busy`; an unknown session is still
   `not-found`, and busy never swallows a client mistake.
   The transport stays single-threaded: this changes what a route
   answers, not how many run. A busy answer is reachable only when
   something in this process already owns the session, which the
   serial transport prevents between its own requests; it is the
   policy for the concurrent transport and the in-process callers,
   pinned by test rather than left to chance.
2b. **Writes still queue.** `/api/v1/prompt` and
   `/api/v1/approval` keep the blocking lock: they *are* the turn,
   so a prompt behind a running turn is the documented behaviour
   (one turn at a time) and refusing it as busy would discard the
   operator's input. Cancel is the one write on the fast path,
   because blocking would only ever wait for the turn it was
   meant to stop; a busy answer says honestly that nothing was
   cancelled. Clause 2d re-opens what a *fast* cancel can actually
   reach, now that a turn can stream.
2c. **A turn may stream, on the connection that causes it.**
   `POST /api/v1/prompt` with `Accept: text/event-stream` answers
   `200 text/event-stream` and reports the turn as it happens;
   without that header it answers today's `202 application/json`
   receipt, byte for byte. The stream carries the session view's
   own projection, not a second journal read: the journal stays
   authoritative, and the terminal frame's `high_water` is what
   says what is durable. The response header is written with the
   *first* event, so a refusal that arrives before any event
   (unknown session, busy session, a pending approval) still gets
   its ordinary status code and JSON body.

   Framing is SSE on one connection: `event:` + `data:` per frame,
   blank line between frames, no `Content-Length` — the body ends
   when the connection closes. Five event names and nothing else:
   `line` (a whole line, or empty to start the line the deltas
   append to), `text` (the new text of the open line), `reset` (a
   provider retry cleared the line and is repainting it), `failed`
   (the turn failed after the response was open), `done` (the turn
   settled: `high_water`, `bytes`, `truncated`).

   A payload larger than the frame cap is delivered as consecutive
   frames of the *same* event whose `text` fields concatenate, and
   every piece but the last carries `"cont":true`. That is the whole
   reassembly rule, and it matters: the cut is made inside the text
   and never inside a JSON escape, so every piece is a complete JSON
   document, and a client can tell a continuation from a second line.
   Splitting the JSON document instead would make those two
   indistinguishable — a version of this did exactly that, and a
   browser silently dropped every line over the cap.

   Bounds, all enforced by the transport and not by the client:
   one frame is at most 64 KiB and a larger payload is split as
   above, never dropped; one response writes at most 2 MiB, past
   which the stream stops and the terminal frame says
   `"truncated":true`; each write carries the 5s connection deadline,
   and the response itself is open for at most 300s. Nothing keeps
   the connection warm while a provider is silent; a client that
   needs liveness polls `/api/v1/session`.

   A client that goes away mid-stream is a **cancel**: the
   transport reports the closed sink to the service, the service sets
   the running round's cancel, and the turn winds down on its own
   terms — the provider round ends, the journal keeps nothing from it,
   and the terminal frame is `failed` with `"code":"turn-cancelled"`
   (`409` when the same outcome is reported before a response is
   open). The text the operator had already seen stays in the view,
   because they did see it; the journal is the record of what
   completed, so `/diff` is where that difference is visible. A
   round that was cancelled is never reported as a provider failure,
   even when the cancel arrived on the very read that then failed:
   cancel wins all ties.

2d. **Cancel, re-opened (2026-09-28).** The 2026-09-27 decision put
   cancel on the fast path with every other read route, so
   `POST /api/v1/cancel` answers `session-busy` while a turn owns
   the session. That half stands and is now reachable: while a turn
   streams, a cancel request on a second connection *can* be read,
   and it answers busy rather than waiting. It is also, on its own,
   useless for the case the operator cares about, because the
   transport serves one connection at a time and the request cannot
   reach the turn it was meant to stop. So a running turn is
   cancelled on the path that never waits — the one it is on — by
   the client closing it (clause 2c), and the route is the cancel
   for an idle session. Two honest answers, not one hedge:
   - a turn in flight: the client aborts its stream, the daemon
     stops the round, and the page waits (bounded, 40 tries at
     250ms) for the session to settle and then shows how it
     settled — `status=cancelled`, not a busy notice;
   - an idle session: the route sets the cancel flags and answers
     `202 {"message":"no turn was running", …}`, because holding
     the session lock proves no turn is running. A receipt claiming
     a cancel that touched no round was the old behaviour.

   A cancel belongs to the turn it stopped, not to the session: both
   the provider flag and the loop's cancel latch are cleared at the
   start of every turn. They used to be latches with no expiry, so a
   session cancelled once refused every later turn — the provider read
   failed before the first request and the loop reported
   `Cancelled` at its first checkpoint. A turn that is running
   reports a cancelled round; the turn after it runs normally.
2e. **An Ask is answered in the browser, and the answer
   streams.** `POST /api/v1/approval` with
   `Accept: text/event-stream` answers the pending approval and then
   reports whatever that answer unblocked, on the same terms as clause
   2c: `text`/`line` frames as the call settles and the chain continues,
   a terminal `done`, and a closed stream stopping the chain (2d).
   Answering is a streamed write because it is a long one — the answer
   settles the call and continues the follow-up chain it unblocked, so a
   receipt alone would leave the page silent for the length of that
   chain. Without the header the route still answers its `202` receipt.

   The **lock policy**, decided here rather than assumed: an Ask is what
   a turn *returns*, so while one is pending the session is idle and
   unlocked — an approval is never waiting behind the call it is asking
   about, and the answer's blocking acquire cannot wait. Answering then
   owns the session for as long as the chain it unblocked runs: during
   that window the read routes answer `session-busy` (2a) and a second
   connection is not read (the transport is serial), which is why the
   answer is the streamed write that 2d can stop. A second *prompt*
   submitted while an approval is pending is refused by name
   (`submit-failed`, "an approval is pending"), because a second line
   would join a chain whose call history the journal has not settled.
   An unknown session is `not-found`, a decision outside
   allow/deny/cancel is `invalid-request`, and a missing `decision` is a
   `400` before any frame is written.

   The page renders the approval `/api/v1/session` already reports
   (`pending_approval`) as a card with Allow, Deny and Discard, and a
   busy session shows no card, because a turn that owns the session has
   no approval to answer. One Allow is the existing
   `session_approved` policy: it pins that tool for the rest of the
   session, so a later call of the same tool does not ask again. A
   refused answer brings the card back, and the banner a refusal leaves
   is that refusal's — an answer reports only its own outcome, so a
   prompt refused earlier cannot make a granted call look failed.

2f. **Views are rendered, not dumped.** Each of the four read
   views renders as a structured pane with its own states, and the
   session pane and the event feed render the same way. Every value
   the daemon sends — a diff line, a file's contents, a command
   summary — reaches the DOM as **text**: the panes are built with
   `textContent` and never with markup, because a model reply is
   exactly the kind of string a paste-into-`innerHTML` page would
   execute. Each pane says why it is empty rather than showing `[]`,
   names a refusal (`not-found — unknown session`) rather than
   printing the error body, says `unpriced` rather than `$0.000000`
   when a model has no priced row, and says **truncated** where the
   route says it: a windowed transcript names `/api/v1/events` as
   the whole journal, and a bounded event feed says to re-read with
   a later cursor. Nothing prints a raw JSON body into a pane.

2g. **Assistant output is markdown, rendered by the page itself.**
   A reply is parsed into the elements it wrote -- ATX headings
   (mapped to `h3`..`h6`, because the page owns `h1`/`h2` and a reply
   must not outrank the page around it), consecutive-item `ul`/`ol`
   lists nested up to `MD.depth`, fenced code with its language as a
   `lang-*` class, and inline `code` with `**strong**`/`*em*` inside a
   paragraph. The renderer is a hand-rolled function in the served
   page: **no CDN, no network, no vendored bundle** -- there is
   nothing to keep in step with the page and nothing that can reach
   off it, and the test refuses the page outright if a `<script
   src>`, `<link>`, `@import`, `import(` or a URL appears in it. The
   supported subset is exactly that list: links, tables, raw HTML and
   a marker with no partner (`2 * 3`, `snake_case_name`) stay the
   characters they were written as, and markup inside a code span or a
   fence is never re-parsed.

   Every number in `MD` bounds the **work** one message may cost, and
   each bound degrades to text that says which bound it hit rather
   than truncating silently or growing without limit: `message`
   65536 UTF-8 bytes (not parsed at all), `line` 8192 bytes (that one
   line shown as text, the rest of the reply still rendered),
   `blocks` 500 (a stop marker), `inlines` 2000 (the characters it
   stopped parsing stay characters), `depth` 4 list levels. A
   degraded line is clipped to 2000 characters for layout and says how
   much of it is not on screen. An unclosed fence runs to the end of
   the message, which `message` has already bounded.
   `assistant_markdown_renders_bounded_elements` drives the served
   page under `node` and asserts the elements, their order, the
   verbatim fence, each bound, the malformed cases and the no-CDN
   rule; its cap assertions are red under a raised bound and its
   element assertions are red with the renderer neutered.

3. **Read views.** Four new `SessionService` methods with one
   route each, all `GET`, all `?session=` addressed, all bounded
   JSON, all explicit errors on unknown sessions:
   - `/api/v1/diff` — view-vs-journal divergence over assistant
     text, in order: counts plus at most the first two divergent
     pairs (same projection as `/diff`, as data).
   - `/api/v1/checkpoints` — named journal snapshots: names
     only (no bytes over the wire; restore stays a slash
     command through `/api/v1/prompt`).
   - `/api/v1/commands` — the session-visible palette catalog:
     canonical name, argument hint, summary, category,
     surface, trust and destructive markers (same metadata as
     `/help`, as data; argv-only commands absent).
   - `/api/v1/usage` — accumulated billed usage for the
     session: billed turns, prompt/completion/total tokens,
     summed micro-USD cost over priced rows plus an unpriced
     turn count (null cost only when no priced row exists),
     summed attempts and latency, max pricing version, and
     skipped corrupt records. Sums the journaled `Usage`
     frames (same reader as `wisp usage`); an unreadable
     journal reports `history-unavailable`, never
     zeros-as-success.
4. **Writes mostly unchanged, and every change named.** Prompt
   submit and approval answer keep their routes and receipts
   byte-for-byte; cancel does not, and the two differences are
   both in clause 2a and 2d rather than implied: a busy session
   answers cancel `session-busy` instead of its receipt (2a), and
   an idle session's receipt says `no turn was running` instead of
   `cancelled`, because holding the session lock proves no turn was
   running (2d). A cancelled turn is reported with its own
   `turn-cancelled` code rather than as a `submit-failed` (2d).
   Checkpoint create/restore already work by submitting slash
   lines through `/api/v1/prompt`; no new write routes in v0.
5. **Index page, tabbed.** The served page stays a tiny debug
   projection — no framework, no new assets — and is **tabbed per
   session** (2026-09-28). It discovers every session from
   `/api/v1/sessions` and renders one tab each, with the session on
   screen marked and a busy one marked busy. State, turn, view output
   and the approval card are kept **per session**, and every session
   read and every streamed frame is dropped unless it belongs to the
   tab on screen: a response that resolves after a switch, or a turn
   still streaming into the tab the operator left, must not paint the
   session no longer being watched. Writes (a submit, a cancel, an
   approval answer) act on the tab they were started from and record
   their outcome there; only the rendering follows the active tab. The
   turn keeps running in the background; its own tab shows the result
   when they return to it. Switching tabs is a read, not a write. The
   active tab is marked in the bar and not only in the DOM, Refresh
   re-reads the session list so a session created after load gets its
   tab, and a tab's lifecycle notes are capped rather than accumulated
   for the life of the page.

## Wire shapes

```json
GET /api/v1/diff?session=alpha
{"view_lines":3,"journal_turns":3,"divergent":[]}
{"view_lines":3,"journal_turns":2,"divergent":[{"index":2,
 "view":"new text","journal":""}]}
```

```json
GET /api/v1/checkpoints?session=alpha
{"checkpoints":["safe","pre-refactor"]}
```

```json
GET /api/v1/commands?session=alpha
{"commands":[{"name":"diff","argument_hint":"","summary":"…",
 "category":"navigation","surface":"session","trust":"builtin",
 "destructive":false}]}
```

```json
GET /api/v1/usage?session=alpha
{"turns":2,"prompt_tokens":11,"completion_tokens":7,
 "total_tokens":18,"cost_usd_micro":3,"unpriced_turns":1,
 "attempts":2,"latency_ms":40,"pricing_version":1,"skipped":0}
```

Unknown session on any route: `404
{"error":"not-found","message":"unknown session"}` through the
shared `ServiceError` mapping, exactly like the existing routes.

A turn, streamed (`Accept: text/event-stream`):

```
HTTP/1.1 200 OK
Content-Type: text/event-stream
Cache-Control: no-store
Connection: close

event: line
data: {"role":"user","text":"inspect the gate"}

event: line
data: {"role":"assistant","text":""}

event: text
data: {"role":"assistant","text":"the outer deadline "}

event: text
data: {"role":"assistant","text":"exceeds the step sum"}

event: done
data: {"high_water":42,"bytes":612,"truncated":false}
```

A payload over the 64 KiB frame cap, as the page receives it — the
`text` pieces concatenate, and the last one carries no `cont`:

```
event: line
data: {"role":"assistant","text":"<first 64 KiB>","cont":true}

event: line
data: {"role":"assistant","text":"<the rest>"}
```

A route that needs a session another owner is running: `503
Service Unavailable {"error":"session-busy","message":"session
chat is running a turn"}`.

## Tests (no browser, no network beyond loopback)

- Sessions-dir discovery: mixed children (two valid sessions,
  one bare dir, one invalid id) serve exactly the two valid
  ids; single-root mode keeps id `chat`.
- Unknown session on every new route errors; unknown ids never
  touch the journal.
- Diff parity: a session whose view and journal agree reports
  no divergence; after `/undo`, the divergent pair matches the
  CLI `/diff` text.
- Checkpoints round-trip: `/checkpoint` via prompt, then the
  route lists it.
- Commands parity: route output equals the registry's
  session-visible specs (names, hints, markers); argv-only
  commands absent.
- Usage accumulation: two billed turns sum prompt/completion/
  attempts; unpriced model yields null cost, not zero.
- Transport: new routes escape JSON, and the request reader is
  bounded and fail-closed — an oversized request line, a header block
  past the cap, a repeated header, and a non-numeric cursor are all
  refused (socket-level, same harness as the other routes).
- Index page fetches the session list (string-contains the new
  fetch paths).
- Streamed turn (contract 2c): a prompt asked for as a stream
  answers SSE frames with no `Content-Length` and a terminal
  frame carrying the durable mark; the same prompt without the
  header still gets the `202` receipt; a refusal before the first
  event keeps its status code (a busy service answers `503`, never
  a stream); a failure after the stream opens is a `failed` frame
  and never a `done`; the bounds bite — an oversized payload is
  delivered as bounded pieces that reassemble to the exact
  original text (with a backslash, a quote, a control character and
  a multi-byte character at the cut), and a turn that never ends is
  cut at the total cap with `"truncated":true` (socket-level,
  red-green on both bounds). The adapter test drives a real turn
  through a real provider and rebuilds the client's line list from
  the frames, so the frames are shown to carry the turn's own
  lines exactly once, and the page test pins the negotiation, the
  reader, the `cont` join, and every event name.
- Cancel (contract 2d): a stream whose client disappears mid-turn
  cancels that turn — the emitter is told the sink closed, the
  adapter sets the running round's cancel, the round ends as
  `turn-cancelled` rather than a provider failure, and the journal
  keeps nothing from it; the very next turn runs normally (both
  against a stalled provider, with the cancel proven to arrive
  before the socket's own idle deadline). An idle session's cancel
  answers `no turn was running`, and a session a turn owns still
  answers `session-busy`. The page aborts its stream and polls for
  the settled state (string-asserted with the rest of the page). A
  `/`-prefixed line after a stop is served and lands on disk, not
  refused by the latch the stop left set — a slash line never
  reaches `submit`, so it has to clear the cancels where it starts.
- Approvals (contract 2e): an Ask is answered from the browser and the
  settled call runs — the test writes a file, lets the page allow the
  edit, and reads the file back, because an approval that reported
  success without running anything is the failure this contract is
  about. The answer settles inside a budget with no turn running (the
  lock policy above), its frames carry what the settlement painted, and
  the same POST without the stream header still gets its `202` receipt;
  a missing decision is refused with a `400` before any frame.
- Tabs: the bar lists every discovered session and marks the one on
  screen and any that is busy; per-session state, turn, views and
  approvals are kept apart; a read or a stream that resolves after a
  switch is dropped, and a busy session does not remove the other tabs
  (`a_busy_session_is_listed_as_busy_without_hiding_the_others`).
- The page script **runs** in CI, not just in review. A string
  assertion cannot see a `ReferenceError`, and one shipped that way: a
  note cap read a `const` from the wrong scope, every page call threw,
  and the whole suite stayed green. `the_served_page_script_runs`
  executes the served script under `node` with a DOM and `fetch` stub,
  drives discovery, a tab click and the note cap, and asserts the tab
  bar, the active mark, the busy mark, the switch and the cap; the page
  is dead on arrival if it throws. `the_page_harness_fails_on_a_broken_
  script` runs the same harness over a copy with one free identifier and
  requires it to be refused, so the check itself is proven to bite.
  Both require `node` on `PATH` and fail without it — a check that
  quietly stops checking is how that defect survived.
- Rendered views: each of the four views renders readable content
  or its own empty state, a refusal is named rather than dumped, an
  unpriced model says `unpriced`, and a truncated transcript or event
  feed says so. A hostile value — a diff line carrying
  `<img src=x onerror=…>` — is shown as those characters and never
  becomes an element, and a three-line assistant reply keeps its
  lines (`the_views_render_readable_panes`, run through the node
  harness, which also asserts no pane leads with `{` and that the
  pane's text rows are pre-wrapped). A long event payload is
  clipped at 200 characters and marks its own cut as
  `… (clipped, N bytes)`, with N the whole payload in UTF-8 bytes —
  the unit the feed's own `bytes` field counts in, not a JavaScript
  string length, which is UTF-16 and would halve the number for
  non-ASCII. The tab bar is built as nodes
  with the click attached as a property, so the page contains no
  markup concatenation at all.
- The busy mark is **observed** where it can be and **declared
  unobservable** where it cannot. The page harness feeds the renderer
  the exact row `json_sessions` emits for a busy session and asserts the
  tab is marked `· busy`, and the service test proves the daemon emits
  that row for a session a turn owns while the others keep being served.
  What cannot be observed is the row *arriving over HTTP during a
  turn*: the transport serves one connection at a time, so a list
  request issued mid-turn waits for the turn to end (measured: 1.71 s,
  returning the session already committed). That is a property of this
  transport, not a gap in the page, and the contract does not claim
  otherwise.
- Busy policy: while a turn owns a session, every read route and
  cancel answer `session-busy` inside a budget instead of
  waiting, the same routes serve again once the turn ends, an
  unknown session is still `not-found`, and the wire carries
  `503 Service Unavailable` with its own reason phrase (adapter
  test plus a socket-level test over a busy service). The write
  half is stated in contract 2b rather than timed in a test: a
  blocking acquire cannot be observed in-process, because
  `ChatSession` is not `Send`, so no test thread can hold the
  session it waits on.

## Rollout

1. `SessionService` + JSON + routes + page (`wisp-web`).
2. Multi-root service + view projections (`cli` web adapter).
3. Conformance tests; `verify.sh` + `test-gates.sh` green.
