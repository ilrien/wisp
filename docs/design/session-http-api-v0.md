# Session HTTP API v0 (`wisp serve`)

Status: implemented contract. `wisp serve` is a **loopback-only, single-operator**
session server: the base channel parity surface — health, info, session create,
send, cancel, compact, clear, end, reset, stubs, and a resumable NDJSON event
stream — over the loopback host contract and the durable journal that
`docs/design/session-event-stream-v0.md` and `docs/design/frontend-host-v0.md`
already define.

The journal stays the truth. The server owns no second record: it projects the
session's journal (`eve/session-events-v0`), runs turns through the same
`wisp exec` runtime the CLI uses, and writes supervisor messages through the
existing steer inbox (`docs/design/steer-inbox-v0.md`).

## Honesty bounds

- **Loopback only.** The listener binds `127.0.0.1` and nothing else. There is
  no flag to bind another interface; a non-loopback or multi-user deployment is
  a separate service boundary (`docs/design/web-hosted-boundary-v0.md`) and is
  not implemented here.
- **Ambient user authority.** Turns and their tools run as the local OS user's
  subprocesses with that user's authority. The API adds authentication of the
  *caller* (a per-process bearer token); it is not a sandbox, not a hosted
  tenant boundary, and not a containment claim. Tool approvals follow the
  session's own policy; headless runs fail closed on an unanswered approval.
- **Process-local session state.** The active run table, queued follow-ups, the
  set of ended sessions, and installed tool stubs live in the serving
  process's memory. The journal is durable: restarting the server loses only
  which sessions were retired and which stubs were installed in the previous
  process (the journals remain whole and readable).
- **Tool stubs shadow tools, never the journal.** Stubs installed over the
  `stubs` route are handed to turn children through the `WISP_SESSION_STUBS`
  launch seam (`docs/design/behavioral-evals-v0.md`); an admitted call naming
  a stubbed tool returns the declared bytes verbatim without running the real
  tool, and the call journals and streams exactly like an ordinary successful
  tool call. Stubs are not sandboxing and add no containment claim.
- **The stream is wisp's journal projection, not eve's fact envelope.** Lines
  carry `"schema":"eve/session-events-v0"` (the existing frontend event
  projection, byte for byte). The stream version header is wisp's own
  `x-wisp-stream-version: 1`; it is deliberately not eve's `27`.
- **Approvals park on the session's outbox and are answered over HTTP or the
  CLI.** A turn child under an `ask` approval policy or calling the opt-in
  `tool/ask_question` publishes its parked request to the session's
  `ui.outbox` and waits on `ui.inbox` (bounded by `WISP_UI_ANSWER_WAIT_SECS`,
  300 seconds by default). `POST /eve/v1/session/:sessionId/answer` writes the
  same answer file the `wisp answer` CLI and the channel host write; with no
  answer the turn fails closed at the deadline, as `wisp exec` does. There is
  no questions listing route: `wisp ui` reads the outbox.
- **No registry, no remote, no publish.** Everything is a local listener over
  local files.

## The command

```
wisp serve [project-root] [--port <port>] [--demo] [--auth <shape>]
```

- `project-root` is a project directory holding sibling session roots named
  `.wisp-chat` and `.wisp-chat-<n>` (the layout `wisp web` and `/new` use).
  Default: `.`. The path is canonicalized; a missing or non-directory root
  exits 1.
- If `project-root` itself contains `segments/`, it is one direct-journal
  session root: that root is the only session; creating sibling sessions is
  refused (`409 session_create_unsupported`).
- `--port` defaults to `0` (an ephemeral loopback port). Only `--port` and
  `--demo` are flags; `--help` prints the usage line and exits 0.
- `--demo` runs turn children with `wisp exec --demo` (local echo, no
  provider, no network). Without it children resolve the operator's configured
  provider exactly as `wisp exec` does.
- On start it prints two lines to stdout:
  `Wisp serve listening at http://127.0.0.1:<port>/#<token>` and
  `Project root: <root>`. The token is 32 random bytes from `/dev/urandom`,
  base64-encoded, unique per process (the same loopback token contract as
  `wisp web`).

`wisp web` (`docs/design/web-companion-v0.md`) is unchanged: it serves the
browser companion's `/api/v0/*` routes with its own token header and Origin
check. `wisp serve` serves only `/eve/v1/*`; the two surfaces share the
loopback host rules and the session runtime, not a route table.

## Loopback host contract and auth

Every accepted TCP connection is handled on its own worker thread (at most 64
concurrent connections; excess connections are closed), with a 5-second read
and write deadline.

1. **Request shape.** One HTTP/1.1 request per connection: request line
   `METHOD TARGET HTTP/1.1`, headers, optional body. Header bytes are capped at
   16 KiB (`413`), request bodies at 64 KiB (`413`). `Transfer-Encoding` and
   duplicate headers are refused (`400`). `Content-Length` is required to match
   the body actually sent; a missing `Content-Length` means an empty body.
2. **Host check.** The `Host` header must equal the listener's own
   `127.0.0.1:<port>` address, else `403 {"ok":false,"code":"forbidden",...}`.
   This refuses DNS-rebinding and cross-host browser requests even before auth.
3. **Bearer auth (fail-closed).** `GET /eve/v1/health` and the A2A Agent Card
   (`GET /.well-known/agent-card.json`) are the only unauthenticated routes
   (their bodies are liveness/a public card facts and nothing else). Every
   other path, known or unknown, requires
   `Authorization: Bearer <token>`; a missing, malformed, or wrong credential
   returns `401 {"ok":false,"code":"unauthorized","error":"Missing or invalid
   bearer token"}` with `WWW-Authenticate: Bearer` (the MCP path's `401`
   carries a JSON-RPC error body instead, `docs/design/mcp-server-v0.md`). The
   comparison is constant-time over the token bytes. The token is never echoed
   in a body, error, or event.
   **Route auth verifiers.** The optional `--auth <shape>` flag selects the
   verifier in front of route dispatch: default `bearer`, or `httpBasic`
   (env-named user/password), `issuer` (OIDC-style EdDSA JWT against a static
   JWKS or pinned file), and `placeholder` (fail-closed always-reject). The
   verifier seam, its fail-closed rules, and the not-shipped hosted boundary
   are in `docs/design/route-auth-v0.md`.
4. **Responses.** JSON responses carry `Content-Type: application/json`, an
   exact `Content-Length`, `Connection: close`, `Cache-Control: no-store`,
   `Referrer-Policy: no-referrer`, and `X-Content-Type-Options: nosniff`. The
   stream response is `Content-Type: application/x-ndjson`, has no
   `Content-Length`, and is delimited by connection close.

## Sessions and session IDs

A **session root** is a directory that owns one journal. The server resolves
sessions from disk on every request (there is no registry file):

- For a project directory: immediate child directories named `.wisp-chat` or
  starting with `.wisp-chat-`, excluding `.wisp-chat-board*` (board worker
  roots are not session-API sessions).
- For a direct-journal `project-root` (contains `segments/`): the root itself.
- A session root's **session ID** is the ID its journal records when it has
  records (`corelib::segments::live_session_in_dir`, falling back to the single
  journaled ID), and otherwise is derived from the root's directory name:
  strip a leading `.` when present, then a leading `wisp-` — `.wisp-chat`
  is `chat`, `.wisp-chat-3` is `chat-3`, and a direct-journal root named
  `proj` is `proj`. The server's first created session is
  `.wisp-chat` (`chat`), matching `wisp exec`'s default identity, and later
  ones are `.wisp-chat-1`, `.wisp-chat-2`, ... (`chat-1`, `chat-2`, ...).
- If two roots resolve to the same session ID (for example two sibling roots
  whose journals both say `chat`), that ID is **ambiguous**: every
  session-scoped route returns `409 {"ok":false,"code":"session_ambiguous"}`.
  Creating sessions through the API or `/new` gives unique IDs.
- The ID in the path is percent-decoded as one segment; an invalid escape or
  non-UTF-8 is `400`. An unknown ID is `404 {"ok":false,"code":"session_not_found"}`.

## Routes

| Method | Path | Auth | Purpose |
|---|---|---|---|
| `GET` | `/eve/v1/health` | public | liveness |
| `GET` | `/eve/v1/info` | bearer | runtime info |
| `POST` | `/eve/v1/session` | bearer | create a session, optionally with its first message |
| `POST` | `/eve/v1/session/:sessionId` | bearer | send a follow-up message (`turnPolicy`) |
| `POST` | `/eve/v1/session/:sessionId/cancel` | bearer | stop the in-flight turn |
| `POST` | `/eve/v1/session/:sessionId/compact` | bearer | run `/compact` |
| `POST` | `/eve/v1/session/:sessionId/clear` | bearer | run `/clear` |
| `POST` | `/eve/v1/session/:sessionId/end` | bearer | retire the session |
| `POST` | `/eve/v1/session/:sessionId/reset` | bearer | alias for `end` |
| `POST` | `/eve/v1/session/:sessionId/answer` | bearer | answer a parked `confirm` or `ask_question` |
| `GET` | `/eve/v1/session/:sessionId/stubs` | bearer | read installed tool stubs |
| `POST` | `/eve/v1/session/:sessionId/stubs` | bearer | install or replace the session's tool stubs |
| `GET` | `/eve/v1/session/:sessionId/stream` | bearer | NDJSON journal projection, resumable |
| `GET` | `/.well-known/agent-card.json` | public | A2A v1.0 Agent Card (`docs/design/a2a-server-v0.md`) |
| `POST` | `/eve/v1/a2a` | bearer | A2A v1.0 JSON-RPC endpoint (`docs/design/a2a-server-v0.md`) |
| `POST` | `/eve/v1/mcp` | bearer | MCP Streamable HTTP JSON-RPC endpoint (`docs/design/mcp-server-v0.md`) |

The two A2A routes are served on the same listener and share the Host check
and bearer token; their success bodies and JSON-RPC error objects follow the
A2A contract (`docs/design/a2a-server-v0.md`) rather than the wisp error
shape, and a JSON-RPC error keeps HTTP `200`. The MCP route follows the MCP
contract (`docs/design/mcp-server-v0.md`): its unauthenticated `401` carries a
JSON-RPC error body (`-32001`, `id: null`) with `WWW-Authenticate: Bearer`
instead of the wisp error shape, `GET`/`DELETE` on the path answer
`405 method_not_allowed` (no SSE stream, stateless server), and JSON-RPC
errors keep HTTP `200`.

A known path with the wrong method is `405 method_not_allowed`; an unknown
path is `404 unknown_route` (after auth). Errors are always
`{"ok":false,"code":"<code>","error":"<text>"}` with a stable code:
`invalid_request` (400), `unauthorized` (401), `forbidden` (403),
`session_not_found` / `question_not_found` / `unknown_route` (404),
`method_not_allowed` (405),
`session_not_active` / `session_ambiguous` / `session_create_unsupported` /
`session_busy` / `queue_full` (409), `payload_too_large` (413),
`internal_error` / `inbox_error` / `stream_unavailable` / `control_failed`
(500), `journal_recovering` (503), `control_timeout` (504).

### `GET /eve/v1/health`

Public, no token:

```json
{"ok":true,"status":"ready"}
```

Nothing about the project root, token, demo mode, or sessions is exposed
without the bearer token.

### `GET /eve/v1/info`

```json
{"ok":true,"infoVersion":1,"agent":"wisp","version":"0.x.y","demo":false,
 "root":"/abs/project","streamVersion":1}
```

`infoVersion` is `1` for this shape; additive members keep the version.
`root` is the canonicalized project root. Unlike eve's `/info`, this reports
runtime facts only — it does not echo authored instructions or file contents.

### `POST /eve/v1/session`

Body: empty, `{}`, or `{"message":"..."}`. Unknown fields are refused with the
accepted-field list. The only accepted field is `message` (optional).

- Bodyless create allocates the next free session root
  (`.wisp-chat`, `.wisp-chat-1`, ...) and returns `202`:
  `{"ok":true,"sessionId":"chat"}`. The stream stays empty until the first
  message; the session is addressable immediately.
- With `message`: creates the session and starts its first turn in one
  request, returning `202`:
  `{"ok":true,"sessionId":"chat","delivery":"started"}`.
- Direct-journal projects refuse creation with `409
  session_create_unsupported`. Allocation is bounded at 1000 sibling names.
- A rejected request creates no root and starts no turn.

### `POST /eve/v1/session/:sessionId` (send)

Body: `{"message":"...","turnPolicy":"steer"|"queue"}`. `message` is required;
`turnPolicy` is optional and defaults to `"steer"`. Unknown fields (including
`answers`, which is refused here) are refused `400 invalid_request` naming
the unknown fields and the accepted fields `message, turnPolicy`; a parked
question is settled on the answer route below.

`message` is a trimmed, non-empty string of at most 8192 bytes with no NUL
byte. A message whose trimmed form starts with `/` or `!` is refused
(`400 invalid_request`): slash lines and shell escapes are not prompts; the
controls below are the command surface.

- **No turn is running for the session**: starts a new turn; `202`
  `{"ok":true,"sessionId":"<id>","delivery":"started"}`.
- **A turn is running and `turnPolicy` is `"queue"`**: the message waits in
  the server's in-memory queue for that session (at most 32 queued messages;
  beyond that `409 queue_full`); `202`
  `{"ok":true,"sessionId":"<id>","delivery":"queued","queued":<count>}`. When
  the active turn settles, the server starts the next queued message as a new
  turn, in order.
- **A turn is running and `turnPolicy` is `"steer"`**: the message is appended
  to the session's steer inbox (`<root>/steer.inbox`, schema
  `eve/steer-v0`, addressed to this session) exactly as `wisp steer` writes
  it; `202` `{"ok":true,"sessionId":"<id>","delivery":"steered"}`. Writing the
  inbox proves the message was *said*; the running session carries it into
  the turn it is working on (or the next turn) and the journal's
  `eve/chat-steer-v0` note is the delivery receipt. The `--demo` echo runtime
  does not poll the inbox, so in demo mode a steer sent during the brief echo
  turn is not delivered; use `"queue"` there for deterministic follow-ups.

A session retired with `end`/`reset` answers `409 session_not_active`; an
unknown ID answers `404 session_not_found`; a control in progress answers
`409 session_busy`.

### `POST /eve/v1/session/:sessionId/cancel`

Body: empty or `{}` (no fields accepted). Cancels the session's active turn:
the server sends the run child `SIGINT` (`kill` on non-Unix), drops the
session's queued messages, and waits up to 10 seconds for the child to exit
(escalating to a hard kill after that). Cancellation is a *request*: the
outcome reports what the run settled as.

- Active turn: `200`
  `{"ok":true,"sessionId":"<id>","applied":true,"outcome":"cancelled","queuedDropped":0}`
  where `outcome` is the settled final result (`cancelled`, `completed`,
  `partial`, `failed`, or `unknown` if no final result was readable).
- No active turn: `200`
  `{"ok":true,"sessionId":"<id>","applied":false,"outcome":null,"queuedDropped":<n>}`
  (an idle session is a no-op; any stray queued messages are dropped and
  counted).
- `409 session_not_active` on an ended session; `409 session_busy` while a
  compact/clear control is in progress.

### `POST /eve/v1/session/:sessionId/compact`

Body: empty or `{}`. Runs the session's own `/compact` command in a
short-lived `wisp exec` child (bounded at 120 seconds): the compaction path
writes its `eve/loop-compact-v0` record (a model-written account when a
provider is available; a coverage ledger when not) and the journal keeps every
original frame. The route is synchronous: it returns once the child settled.

- Refused `409 session_busy` while a turn is running or queued for the session
  (v0 does not wait behind a running turn; cancel or wait first).
- Completed: `200`
  `{"ok":true,"sessionId":"<id>","control":"compact","outcome":"completed","reply":"compacted: 1 summar(ies) journaled"}`
  (`reply` is the command's bounded system reply, at most 4096 bytes with a
  `\n…[truncated]` marker, or `null`).
- Anything else: `500 {"ok":false,"code":"control_failed","error":"compact did
  not complete (outcome: <outcome>)"}`, or `504 control_timeout` when the
  child exceeded the deadline (it is killed).

### `POST /eve/v1/session/:sessionId/clear`

Body: empty or `{}`. Cancels an active turn (as `cancel` does) and drops the
session's queued messages, then runs the session's own `/clear` command in a
short-lived `wisp exec` child, returning the same shape as `compact` with
`"control":"clear"` and a reply such as `"cleared model history; the journal
is intact"`.

`/clear` writes one custom journal record tagged `eve/session-clear-v0` (no
payload) and commits it. The conversation builder
(`crates/cli/src/history.rs`) drops every message and compaction summary at or
before the newest clear marker, so the next model request carries no earlier
turns or summaries: the session ID, system prompt, tools, policy, goals, and
the entire journal are unchanged. Replay, `wisp events`, and the transcript
still contain everything; clear changes what the model reads next, in place.

### `POST /eve/v1/session/:sessionId/end` and `/reset`

Body: empty or `{}`; `reset` is an alias for `end`. Ending stops an active
turn (signal and wait as `cancel` does), drops queued messages, and retires
the session for this server process:

```json
{"ok":true,"sessionId":"<id>","ended":true,"outcome":"cancelled","queuedDropped":0}
```

`outcome` is `null` when no turn was running. After end:

- send, cancel, compact, clear, end, and reset return `409 session_not_active`;
- stubs still answers (read-only);
- the stream's bounded read (`follow=false`) still serves the recorded
  history; a live follow serves the recorded history and then ends with the
  control line `{"$wisp":"stream.ended"}` (below).

Retirement is process-local: the journal is never deleted or rewritten, and a
restarted server can address the session again.

### `GET` and `POST /eve/v1/session/:sessionId/stubs`

`GET` is read-only and answers the session's installed stubs (an empty array
for a fresh session, and still readable after `end`/`reset`):

```json
{"ok":true,"sessionId":"<id>","stubs":[],"failures":[]}
```

`POST` installs (replaces wholesale) the session's tool stubs. Body:
`{"stubs":[{"tool":"fs/read","output":"STUBBED FILE CONTENT\n"}]}`; an empty
`stubs` array clears the set. `stubs` is required and must be an array; each
entry accepts exactly `tool` (a string of 1..=128 bytes from
`[A-Za-z0-9._/-]`) and `output` (a string of at most 16384 bytes); at most 32
stubs and at most 32768 output bytes total per session; duplicate tool names
are refused. Unknown top-level fields (accepted: `stubs`) and unknown stub
fields (accepted: `tool`, `output`) are refused `400 invalid_request`, as are
a missing or non-array `stubs`, a missing `tool`/`output`, wrong field types,
and bound violations. The response is `200` with the same shape as `GET`,
carrying the stored stubs.

Installing requires an active, idle session: an unknown id is `404
session_not_found`, a retired session is `409 session_not_active`, and a
session with a running or queued turn is `409 session_busy`. Stubs apply to
every subsequent turn child the server spawns for that session (including
queued follow-ups), passed as the JSON array in `WISP_SESSION_STUBS`; the turn
child's executor returns a stubbed tool's output verbatim before any dispatch
arm, so the real tool never runs, and the stream shows an ordinary
`call-admitted` / tool-output `message` / `call-settled` sequence. `failures`
is reserved for stub-failure rules, which v0 does not ship, and is always an
empty array. The behavioral eval runner in `docs/design/behavioral-evals-v0.md`
is the first client of this route.

### `POST /eve/v1/session/:sessionId/answer`

Body: `{"qid":"<park id>","answer":"<word or text>"}`; both fields are required
strings, and unknown fields are refused `400 invalid_request` naming the
accepted fields `qid, answer`.

`qid` is the parked request id the session published to `<root>/ui.outbox`:
1..=64 bytes of printable ASCII with no whitespace or colon. An ill-formed id
is `400 invalid_request`. The answer is written to `<root>/ui.inbox` — the
same file and `eve/ui-answer-v0` line `wisp answer` writes, never a second
path — addressed to this session and this qid.

- The session must have a parked request for the qid in its own outbox
  (`confirm` or `question`): an unknown qid, a qid another session owns, a
  `notify` notice, or a qid whose turn has already settled (no running turn in
  this server process) is `404 question_not_found` and writes nothing.
- The answer must fit the park. A `confirm` prompt takes a consent word
  (`y`, `yes`, `n`, or `no`, case-insensitive; written as `y` or `n`); an
  `ask_question` prompt takes non-empty text, at most 4096 bytes, without
  control characters other than newline and tab (written trimmed). A wrong
  shape or word is `400 invalid_request`.
- First answer wins. If an answer for the same session and qid is already in
  `ui.inbox`, the call writes nothing and still answers `200` with
  `"recorded":false`; a repeat after the turn settled is the same idempotent
  no-op. Otherwise the call appends one line and answers `200`:

```json
{"ok":true,"sessionId":"<id>","qid":"<qid>","recorded":true}
```

- A retired session is `409 session_not_active`, a control in progress is
  `409 session_busy`, an unknown session id is `404 session_not_found`, and
  an inbox write failure is `500 inbox_error`.

`recorded` is the queue's receipt, not the grant: the parked turn child reads
the line on its next poll; the journal and stream show the settled tool call.

Not shipped: a questions listing route (read `<root>/ui.outbox` with
`wisp ui`; the stream carries journal events, not outbox lines), answering
through A2A, MCP, or ACP, dismissing a park, and any approval beyond the
session's own policy.

## Event stream

`GET /eve/v1/session/:sessionId/stream?after=<sequence>&follow=<true|false>`

- `after` (optional): a non-negative integer cursor. Omitted or `0` starts at
  the beginning; `after=N` delivers only events with `sequence > N` — the same
  resync point `wisp events --after` names. A non-numeric value is `400`.
- `follow` (optional): `true`/`1` or omitted is a **live follow**;
  `false`/`0` is a **bounded read** that ends at the recorded tail observed
  when it opens. Any other value is `400`.
- Unknown query parameters are `400 invalid_request`.

The response is `200` with:

```
Content-Type: application/x-ndjson
Connection: close
Cache-Control: no-store
Referrer-Policy: no-referrer
X-Content-Type-Options: nosniff
x-wisp-stream-version: 1
x-wisp-session-id: <id>
x-wisp-stream-high-water: <last recorded sequence at open, 0 if none>
```

and no `Content-Length`. The body is newline-delimited JSON, one line per
record:

- **Event lines** are `frontend::events_json::event_to_json` of each journal
  event, in sequence order: `{"schema":"eve/session-events-v0","sequence":N,
  "kind":"...","call":...,"payload":"<base64>"}`. They are the journal's own
  records; nothing is added except the transport control line below and
  nothing is dropped. A host-synthesized `recovered-tail` notice (sequence
  `0`, not a journal fact) may appear when the journal recorded repaired
  damage; it never moves the cursor.
- **Control lines** carry `"$wisp"` and no `schema`. A live follow of a
  session retired with `end`/`reset` writes the recorded events, then
  `{"$wisp":"stream.ended"}`, then closes. Consumers should ignore lines
  without `schema == "eve/session-events-v0"`.

Bounded read (`follow=false`): replays events `after < sequence <=
x-wisp-stream-high-water` in pages (the contract's bounded replay), writes
them, and closes. It works on ended sessions and on sessions with no journal
yet (empty body, high-water `0`). A torn head is retried for up to 5 seconds
before the headers; if it has not repaired, the route answers
`503 journal_recovering`.

Live follow (`follow=true`): writes the recorded events, then polls the
journal (50 ms cadence, gated on the segment-set shape so an idle session costs
stats rather than a replay) and writes each new event as it is committed. A
torn tail (`RecoveryPending`) waits and retries without failing or moving the
cursor backwards. A session with no `segments/` yet waits for it to appear. A
client disconnect ends the handler silently. The stream is read-only: it takes
no lock, writes no segment, creates no directory.

## Runtime model

A turn runs as a child process: `wisp exec --format final-json --session-root
<root> -- <prompt>` with the server's working directory as the child's
working directory, `--demo` when the server was started with it, and
`WISP_SESSION_ID=<sessionId>` in the environment, plus
`WISP_WEB_UI_APPROVAL=1` and `WISP_UI_ANSWER_WAIT_SECS` (the server's own value
when set, 300 by default) so an `ask` approval or `tool/ask_question` call
parks on the session's `ui.outbox` and waits to be settled by the answer
route or `wisp answer`. The `compact` and `clear`
controls run their slash line in the same child shape without `--demo`
(`wisp exec --demo` accepts prompts only); with no provider available the
control child writes a coverage ledger or the clear marker without a model
call. Each child has one active
run per session at a time; the monitor thread polls children every 50 ms and
starts the next queued message when a run settles.

`WISP_SESSION_ID` is the internal launch seam: `ChatSession::open` reads it
only when set, and only for a root whose journal does not already name a
session ID (`open_loop_direct` still prefers the existing journal). Without
it, a sibling root's first turn would journal under the default `chat` and
collide with the first session; with it, a session created as `.wisp-chat-3`
journals and reports as `chat-3`, and `wisp events --dir <root> --session
<id>`, `wisp steer`, and `wisp cmd` address the same identity.

The server's run table is process-local: a restarted server starts with no
active runs, no queued messages, and no retired sessions. Stopping the server
does not cancel an in-flight child; the child may finish its turn and journal
its events (its final output has nowhere to go). `compact` and `clear` are
exclusive per session (`session_busy` for concurrent sends/controls).

Because a turn child is the same `wisp exec` the CLI runs, it inherits the
operator's environment (credentials, `WISP_*` configuration), working
directory, and tool authority, and it applies the same loadout preflight and
session policy. The server adds a bearer-checked HTTP facade and a projection;
it adds no new authority.

## What this is not

- **Not a hosted service.** No TLS, cookies, origin-bound CSRF, identity
  provider, tenancy, or per-tenant sandbox. See
  `docs/design/web-hosted-boundary-v0.md`.
- **Not a delivery log.** There are no `deliveryId`s or delivery events in the
  journal; `delivery` in a send response names what the server did with the
  request (`started`, `queued`, `steered`), and the journal is the record of
  what ran.
- **Not eve's v27 protocol.** Route names and the `/eve/v1` prefix follow the
  base-channel parity target; framing, event names, and session lifecycle are
  wisp's own journal and runtime.
- **Not a second truth.** Stream lines, control replies, and queue state are
  all views of the journal and the running children; the journal remains
  authoritative.

## Proves it shipped

`crates/cli/tests/serve.rs` drives a real `wisp serve` process over
`127.0.0.1` ephemeral ports (loopback mock provider, offline):

- `session_lifecycle_over_loopback_http_create_stream_resume_compact_clear_end_reset`
  — health, auth rejection (missing/wrong bearer, wrong Host), info, create
  bodyless and with message, bounded stream, cursor resume (`after`), send,
  unknown-field/empty/slash-message validation, unknown session, stubs,
  compact, clear, end, reset (alias and `session_not_active`), bounded read of
  an ended session, live follow's `stream.ended` control line, and an ended
  session refusing sends and controls.
- `cancel_interrupts_a_slow_turn_and_frees_the_session` — an active slow turn
  is cancelled over HTTP (`applied:true`, `outcome:"cancelled"`), the session
  is usable afterward, and an idle cancel is a no-op.
- `turn_policy_queue_runs_after_the_active_turn_and_steer_writes_the_inbox` —
  queued follow-ups run in order after the active turn; the default steer
  policy writes the session's `steer.inbox` addressed to the session and the
  running turn delivers it (journal `eve/chat-steer-v0` note).
- `compact_and_clear_change_the_next_provider_request` — a real loopback
  provider sees prior turns, then a compaction summary standing in for them,
  then no earlier history at all after `clear`; the journal keeps every frame.
- `answer_route_settles_a_parked_confirm_and_the_turn_completes` — a turn
  under `policy.approval.tool/shell = always` parks on `ui.outbox`; the answer
  route writes `ui.inbox`, the turn completes, the provider sees the tool
  result, and a repeat answer is an idempotent `recorded:false`.
- `answer_route_settles_a_parked_ask_question_with_answer_text` — an enabled
  `tool/ask_question` park is answered with free text over HTTP; the model
  reads the answer and the turn completes.
- `answer_route_refuses_unknown_stale_foreign_and_malformed_requests` —
  unauthenticated `401`, `GET` `405 method_not_allowed`, malformed bodies
  `400 invalid_request` naming the missing or unknown fields, unknown/foreign
  qids and idle stale qids `404 question_not_found`, and a refused answer
  writes nothing.
- `wisp_serve_help_and_usage_advertise_the_local_session_api` — `wisp serve
  --help` prints its usage line and creates nothing; the full usage lists it.

`crates/cli/src/command_registry.rs` pins `serve` as an argv-only command with
its recorded decision; `crates/cli/src/argv_spec.rs` lists its flags for shell
completion; `crates/cli/src/session.rs` registers `/clear` as a session
command; `docs/design/slash-commands-v0.md` and `README.md` describe both.
