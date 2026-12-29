# A2A v1.0 server v0 (`wisp serve`)

Status: implemented contract. `wisp serve` publishes the project's agent as an
[Agent2Agent (A2A) Protocol v1.0.0](https://a2a-protocol.org/v1.0.0/specification)
server: an Agent Card at the spec-fixed well-known path and a JSON-RPC 2.0
endpoint whose contexts are the server's own durable wisp sessions. It is the
publish-side channel parity with eve's A2A channel
(https://eve.dev/docs/channels/a2a: Agent Card at
`/.well-known/agent-card.json`, JSON-RPC endpoint at `/eve/v1/a2a`, "each A2A
context is a durable session", "Task = one turn of that session").

Spec citations used below: §5.3 method mapping, §5.4 error code mappings, §5.5
JSON field naming (camelCase fields, SCREAMING_SNAKE_CASE enum values), §8.2
Agent Card discovery (`/.well-known/agent-card.json`), §9 JSON-RPC binding
(PascalCase methods, `a2a-version` service parameter as an HTTP header).

The A2A server is a second face on the same loopback listener, bearer token,
session runtime, and durable journal that `docs/design/session-http-api-v0.md`
defines. It owns no second record: a task is derived from the session's own
journal by turn ordinal, and the journal stays the truth.

## Honesty bounds

- **Loopback only.** The listener binds `127.0.0.1`; the Host header must equal
  the listener address. No TLS in-process (`supportedInterfaces` advertises
  `http://127.0.0.1:<port>`; the spec requires HTTPS for production HTTP
  transports, so this is a loopback development surface, not a hosted
  deployment).
- **Auth is the session API's bearer token.** `POST /eve/v1/a2a` requires
  `Authorization: Bearer <token>` with the per-process token `wisp serve`
  printed at startup; a missing or wrong token is HTTP `401` with
  `WWW-Authenticate: Bearer` (the wisp error shape). The Agent Card is public,
  like `/eve/v1/health`: it carries no token, no filesystem path, no session
  id, and no environment.
- **Single operator, no multi-tenant principals.** There is one bearer token
  and one local OS user. Eve's "a context belongs to the caller who started
  it" is here "every caller is the one operator holding the token": no
  per-caller principal identity, no per-caller session partition, no sign-in.
- **Ambient user authority.** Turns run as the local user's `wisp exec`
  subprocesses with that user's authority. A2A adds no sandbox and no
  containment claim; an unanswered tool approval fails closed as it does for
  the session API.
- **No push notifications / webhooks.** `capabilities.pushNotifications` is
  `false`; the four push-notification configuration methods answer
  `-32003 PushNotificationNotSupportedError` (§3.3.4).
- **No streaming.** `capabilities.streaming` is `false`;
  `SendStreamingMessage` and `SubscribeToTask` answer
  `-32004 UnsupportedOperationError` (§3.3.4). The session API's NDJSON stream
  (`/eve/v1/session/:sessionId/stream`) is wisp's journal projection, not A2A
  Server-Sent Events, and is not mapped.
- **No extended Agent Card.** `capabilities.extendedAgentCard` is `false`;
  `GetExtendedAgentCard` answers `-32004 UnsupportedOperationError`.
- **No task listing.** `ListTasks` answers `-32004 UnsupportedOperationError`.
- **No history.** `Task.history` is omitted; `historyLength` is accepted and
  ignored (the spec allows a lower server limit of zero). The reply is the
  task's artifact.
- **Text parts only.** Inbound message parts must be text (`{"text": "..."}`);
  any other part kind (raw file, URL, data) answers
  `-32005 ContentTypeNotSupportedError`. Output artifacts are text parts.
- **No continuation by `taskId`.** A message that names an existing task
  answers `-32004 UnsupportedOperationError`; to continue a context, send the
  message with only `contextId` and a new turn (a new task) starts once the
  context's current task is terminal. One task runs per context at a time,
  like eve.
- **No parked-question answering over A2A.** A turn that parks on an approval
  or question shows `TASK_STATE_INPUT_REQUIRED`; answering stays
  `wisp answer` in v0 (the session API also ships no answer route).
- **No message idempotency.** Each `SendMessage` is a new request; `messageId`
  is required and accepted but not deduplicated.
- **Cancellation is process-local knowledge.** `CancelTask` marks the task
  cancelled in the serving process, so `GetTask` reads
  `TASK_STATE_CANCELED`. The journal records the interrupted turn's phase as
  `FAILED` (the journal has no separate cancelled phase), so a later server
  process reads that task as `TASK_STATE_FAILED`.

## Routes

| Method | Path | Auth | Purpose |
|---|---|---|---|
| `GET` | `/.well-known/agent-card.json` | public | the Agent Card |
| `POST` | `/eve/v1/a2a` | bearer | the JSON-RPC 2.0 endpoint |

The loopback host rules are unchanged from `docs/design/session-http-api-v0.md`:
Host header check (`403`), 16 KiB header and 64 KiB body caps (`413`),
`Transfer-Encoding`/duplicate headers refused (`400`), 5-second deadlines, at
most 64 concurrent connections. A known path with the wrong method is `405`
with the wisp error shape before dispatch.

### `GET /.well-known/agent-card.json`

`200` with `Content-Type: application/json` and the same no-store/nosniff
headers as other JSON responses. The body is the v1.0 `AgentCard`:

```json
{
  "name": "my-project",
  "description": "Wisp session server for the my-project project: each A2A task runs one ordinary wisp turn in a durable session over loopback.",
  "supportedInterfaces": [
    {"url": "http://127.0.0.1:<port>/eve/v1/a2a", "protocolBinding": "JSONRPC", "protocolVersion": "1.0"}
  ],
  "version": "<wisp crate version>",
  "capabilities": {"streaming": false, "pushNotifications": false, "extendedAgentCard": false},
  "securitySchemes": {
    "bearer": {"httpAuthSecurityScheme": {"scheme": "Bearer", "description": "The per-process bearer token printed by wisp serve"}}
  },
  "securityRequirements": [{"bearer": []}],
  "defaultInputModes": ["text/plain"],
  "defaultOutputModes": ["text/plain"],
  "skills": [
    {"id": "session", "name": "my-project", "description": "Runs one ordinary wisp turn per task in a durable session on this loopback server.", "tags": ["wisp", "session"]}
  ]
}
```

- `name` is the canonical project root's directory base name.
- `supportedInterfaces[0].url` is the listener's own address, which is the only
  address the server accepts in the Host header.
- `version` is the running `wisp` crate version (`CARGO_PKG_VERSION`), reported
  as installed; it is not an eve version.
- `skills` are derived, never invented: one skill per worker brief discovered
  under the project's `.wisp-chat/agents/` directory (the same discovery
  `/agents` and remote agents use, `crates/cli/src/agents.rs`), with `id` and
  `name` the brief's file stem, `description` the first non-empty line of the
  brief's description (at most 200 bytes), and `tags: ["wisp", "agent"]`. When
  no brief is discovered the card carries the single `session` skill above
  whose `name` is the project name.

The card is built per request from the root directory name and the listener
address; nothing else from the process is read.

### `POST /eve/v1/a2a`

Requirements before the JSON-RPC layer:

1. `Authorization: Bearer <token>` (fail-closed `401` wisp error otherwise).
2. `Content-Type: application/json` (optional parameters such as
   `; charset=utf-8` tolerated). Any other content type answers the JSON-RPC
   error `-32600 InvalidRequestError`.
3. `a2a-version: 1.0` request header (the spec's `A2A-Version` service
   parameter). A missing or other value answers `-32009 VersionNotSupportedError`
   ("Only A2A version 1.0 is supported"), the same treatment eve documents for
   an A2A 0.3 request.

The body is one JSON-RPC 2.0 request object
(`{"jsonrpc":"2.0","id":<string|number|null>,"method":"...","params":{...}}`).
The response is `200` `application/json` with either
`{"jsonrpc":"2.0","id":<echoed id>,"result":<result>}` or
`{"jsonrpc":"2.0","id":<echoed id>,"error":{"code":<number>,"message":"<text>","data":[...]}}`.
JSON-RPC errors keep HTTP `200`; only transport-level failures (auth, Host,
method) use wisp's HTTP error shapes. A body that is not JSON answers `-32700`
with `id: null`; a JSON value that is not a valid request object answers
`-32600`; an unknown method answers `-32601`; malformed or missing params
answer `-32602`.

Error codes (spec §5.4 / §9.5): `-32001` `TASK_NOT_FOUND` (with a
`type.googleapis.com/google.rpc.ErrorInfo` data entry naming the task id),
`-32002` `TASK_NOT_CANCELABLE`, `-32003` `PUSH_NOTIFICATION_NOT_SUPPORTED`,
`-32004` `UNSUPPORTED_OPERATION`, `-32005` `CONTENT_TYPE_NOT_SUPPORTED`,
`-32009` `VERSION_NOT_SUPPORTED`, and the standard JSON-RPC codes above.
`SendStreamingMessage`, `SubscribeToTask`, `ListTasks`, and
`GetExtendedAgentCard` answer `-32004`; the push-notification configuration
methods answer `-32003`.

## Contexts, tasks, and the journal

- An A2A **context** is one wisp session: `contextId` is the session id the
  session API addresses (`chat`, `chat-1`, ...), resolved from disk on every
  request exactly as the session routes resolve it.
- An A2A **task** is one turn of that session (eve's mapping). A task id has
  the form `<contextId>:t<turn>`, where `<turn>` is the 1-based ordinal of the
  turn's journaled `eve/chat-user-v0` note. Task ids are derived, never stored:
  `GetTask`, `CancelTask`, and `SendMessage` resolve a task id by parsing it
  and re-reading the session's own journal (`frontend::HeadlessRunner` over
  `<session-root>/segments`). A task with no journal trace and no live run in
  this process is `-32001 TASK_NOT_FOUND`.

Task states are read from the session journal's own facts (§4.1.3):

| A2A state | Derived from |
|---|---|
| `TASK_STATE_SUBMITTED` | the session accepted the message and this process's live turn child has not journaled the turn's user note yet |
| `TASK_STATE_WORKING` | the journal has the turn's user note and its newest phase is `RUNNING` or absent |
| `TASK_STATE_INPUT_REQUIRED` | the journal's newest `eve/session-phase-v0` phase for the turn is `WAITING_FOR_HUMAN` |
| `TASK_STATE_COMPLETED` | the newest phase for the turn is `DONE` |
| `TASK_STATE_FAILED` | the newest phase for the turn is `FAILED` and this process did not cancel the task |
| `TASK_STATE_CANCELED` | `CancelTask` applied to the task in this serving process |
| `TASK_STATE_REJECTED` | not produced: a refused `SendMessage` is a JSON-RPC error, never a task |

Terminal states are `COMPLETED`, `FAILED`, `CANCELED`; `INPUT_REQUIRED` is
interrupted; `SUBMITTED` and `WORKING` are in progress.

## Methods

### `SendMessage`

`params`: `SendMessageRequest` — `message` (required object), `configuration`
(optional object), `metadata` and `tenant` (accepted and ignored).

- `message.messageId` required, non-empty, at most 128 bytes.
- `message.role` required and must be `ROLE_USER`.
- `message.parts` required, non-empty, every part a JSON object with a string
  `text` member (optional `mediaType`/`metadata` ignored). Parts are joined
  with `\n`. A part without `text` (or with any other content member) answers
  `-32005`.
- `message.contextId` and `message.taskId` route the message (below);
  `metadata`, `extensions`, `referenceTaskIds` are accepted and ignored.
- `configuration.returnImmediately` (bool, default `false`),
  `configuration.historyLength` and `configuration.acceptedOutputModes`
  accepted and ignored; `configuration.taskPushNotificationConfig` answers
  `-32003`.

The prompt text follows the session route's rules (`validate_message`): trimmed
non-empty, at most 8192 bytes, no NUL byte, and not starting with `/` or `!`
(slash lines and shell escapes are not prompts).

Routing:

1. **No `contextId`, no `taskId`.** A new session is allocated through the
   session API's own allocator (`.wisp-chat`, `.wisp-chat-1`, ...) and its id
   is the `contextId`; the first turn starts; the task is
   `<sessionId>:t1`. A direct-journal project root cannot add sibling
   sessions, so the single existing session is the context and the task takes
   the next turn ordinal.
2. **`contextId`, no `taskId`.** The context must be an existing session
   (unknown or ambiguous answers `-32602 InvalidParams`; this server never
   starts a new context in place of one it does not have). A session retired
   with `end`/`reset` in this process answers `-32602`. While the context's
   newest task is not terminal (a live turn, a queued turn, or a journal state
   of `SUBMITTED`/`WORKING`/`INPUT_REQUIRED`) the request answers `-32004
   UnsupportedOperationError` ("a context runs one task at a time"). Otherwise
   the next turn ordinal is the session's journaled turn count plus one and
   the turn starts through the same `spawn_turn` child shape as the session
   API's send (installed session stubs apply).
3. **`taskId` present.** A task id that does not resolve answers `-32001
   TASK_NOT_FOUND`; a `contextId` that conflicts with the task's context
   answers `-32602`; any existing task answers `-32004` (continuation by
   `taskId` is not shipped).

Starting a turn goes through the real session machinery: session creation and
journal resolution from disk, `spawn_turn` (`wisp exec --format final-json
--session-root <root> -- <prompt>` with `WISP_SESSION_ID` and the session's
stubs), and the server's run table.

Blocking: with `returnImmediately` false (default) the call waits up to **25
seconds** (a fixed bound, like eve's `maxBlockingMs` default) for the task to
reach a terminal or interrupted state, polling the run table and the journal
every 50 ms, and returns the task as it stands. If the bound passes first the
task is returned `WORKING`; the turn keeps running and `GetTask` follows it.
With `returnImmediately: true` the task is returned as soon as the turn has
started.

Result: `{"task": <Task>}` (the spec's `SendMessageResponse`).

### `GetTask`

`params`: `{"id":"<taskId>"}`; `historyLength` and `tenant` accepted and
ignored. Result: the `Task` object itself. An unknown or malformed task id
answers `-32001 TASK_NOT_FOUND` with an `ErrorInfo` data entry naming it.

### `CancelTask`

`params`: `{"id":"<taskId>"}`; `metadata` and `tenant` accepted and ignored.
An unknown task answers `-32001`; a terminal task answers `-32002
TASK_NOT_CANCELABLE`. Otherwise the route runs the same cancellation the
session API's cancel route runs: the live turn child is signalled (`SIGINT`,
killed on non-Unix), dropped queued messages are discarded, and the server
waits up to 10 seconds for the child to settle (hard kill after that). The
process records the task id as cancelled and returns the `Task` as it stands
(`TASK_STATE_CANCELED` when the child settled cancelled). The journal's own
record of the interrupted turn is its `FAILED` phase.

## Task object

```json
{
  "id": "chat:t1",
  "contextId": "chat",
  "status": {
    "state": "TASK_STATE_COMPLETED",
    "timestamp": "2026-12-29T11:00:00.123Z",
    "message": {
      "messageId": "chat:t1:status",
      "role": "ROLE_AGENT",
      "parts": [{"text": "the reply"}]
    }
  },
  "artifacts": [
    {
      "artifactId": "chat:t1:reply",
      "name": "reply",
      "parts": [{"text": "the reply"}]
    }
  ]
}
```

- `status.timestamp` is UTC ISO 8601 with millisecond precision (`Z`), taken
  when the response is built.
- `status.message` is an agent message: for `COMPLETED` the reply text; for
  `FAILED` "The wisp turn failed."; for `CANCELED` "The task was cancelled.";
  for `INPUT_REQUIRED` "The turn is waiting on a human answer; answer it with
  `wisp answer` in this project."; absent for `SUBMITTED` and `WORKING`.
- `artifacts` appears only for a `COMPLETED` task with a non-empty reply: one
  text artifact carrying the turn's assistant text, capped at 65536 bytes with
  a `\n…[truncated]` suffix. The reply is the turn's own journaled model text
  (message records without a call id between the turn's user note and the next
  turn).
- `history` is omitted (v0).

## Bounds

- 64 KiB request body, 16 KiB headers, 64 concurrent connections, 5-second
  request deadlines (the session API's existing limits).
- Prompt text 8192 bytes; reply artifact 65536 bytes; blocking
  `SendMessage` 25 seconds; `CancelTask` 10 seconds.
- One task per context at a time; one turn per task.
- Task resolution reads only the named session's journal, bounded by the
  journal's own segments.

## What this is not

- **Not a hosted service.** No TLS, no OIDC, no identity provider, no
  multi-tenant principals, no per-tenant sandbox
  (`docs/design/web-hosted-boundary-v0.md` is the unimplemented hosted
  boundary).
- **Not a second truth.** Task ids, states, replies, and cancellation all
  project the session journal and the running turn children; the journal
  remains authoritative.
- **Not a sandbox.** A2A adds no authority beyond the bearer token the
  session API already had, and turns keep the operator's ambient authority.
- **Not eve's v27 wire.** Route names follow the A2A v1.0 spec's JSON-RPC
  binding; frames, task state derivation, and session lifecycle are wisp's own
  journal and runtime.

## Proves it shipped

`crates/cli/tests/serve.rs` drives a real `wisp serve --demo` process over
`127.0.0.1` (offline):

- `a2a_agent_card_is_served_publicly_without_secrets` — the card is
  `GET /.well-known/agent-card.json`, `application/json`, carries the fixed
  A2A v1.0 fields (interfaces, capabilities, modes, skills), and includes no
  bearer token, no root path, and no session id; `POST` to it is `405`.
- `a2a_send_message_creates_a_session_context_and_completes_with_a_reply` —
  unauthenticated `POST /eve/v1/a2a` is `401`; `SendMessage` without a context
  creates a session (`contextId` = session id), returns a task, and a blocking
  send over the `--demo` runtime returns `TASK_STATE_COMPLETED` with the echo
  reply as the artifact.
- `a2a_follow_up_send_with_the_same_context_continues_the_same_session` — a
  second `SendMessage` with the same `contextId` starts task `t2` in the same
  session and the journal holds both turns.
- `a2a_get_task_reads_terminal_state_from_the_journal_and_unknown_ids_error` —
  `GetTask` returns the terminal `COMPLETED` task with artifact; an unknown
  task id answers JSON-RPC `-32001`; a missing `a2a-version` header answers
  `-32009`.
- `a2a_cancel_task_stops_an_in_flight_turn` — a slow mock-provider turn is
  cancelled with `CancelTask`, `GetTask` then reports `TASK_STATE_CANCELED`,
  and cancelling a terminal task answers `-32002`.
