# MCP server publishing v0 (`wisp serve`)

Status: implemented contract. `wisp serve` publishes the project agent as a
[Model Context Protocol](https://modelcontextprotocol.io) server over the
Streamable HTTP transport: one JSON-RPC 2.0 endpoint at `POST /eve/v1/mcp`
whose four tools (`agent_start`, `agent_get`, `agent_update`, `agent_cancel`)
start, follow, continue, and cancel ordinary wisp turns in durable sessions.
It is the publish-side channel parity with eve's MCP channel
(https://eve.dev/docs/channels/mcp: a Streamable HTTP endpoint at
`/eve/v1/mcp`, "four tools: `agent_start`, `agent_get`, `agent_update`, and
`agent_cancel`", `agent_start` "creates one eve session and returns once eve
has saved the request", a `status` of `working` / `input_required` /
`completed` / `failed` / `cancelled`).

Spec citations used below: MCP specification, Streamable HTTP transport
(https://modelcontextprotocol.io/specification/2025-06-18/basic/transports:
single MCP endpoint path, POST of one JSON-RPC message, `application/json` or
`text/event-stream` reply, HTTP `202 Accepted` for notifications, HTTP `405`
on GET when the server offers no SSE stream, `Mcp-Session-Id` session
management, `MCP-Protocol-Version` header), lifecycle
(https://modelcontextprotocol.io/specification/2025-06-18/basic/lifecycle:
`initialize` is the first request, client requests a `protocolVersion` and the
server answers the same version when it supports it or another it supports,
`notifications/initialized`, server capability objects including `tools`),
and tools (https://modelcontextprotocol.io/specification/2025-06-18/server/tools:
`tools/list` returning `name` / `description` / `inputSchema`, `tools/call`
over `{name, arguments}` returning `content` text blocks, `structuredContent`
beside the serialized JSON text, `isError` for tool execution errors, and
JSON-RPC `-32602` for an unknown tool).

The MCP server is a third face on the same loopback listener, bearer token,
session runtime, and durable journal that `docs/design/session-http-api-v0.md`
and `docs/design/a2a-server-v0.md` define. It owns no second record: an
invocation is an A2A-style task id `<sessionId>:t<turn>` derived from the
session's own journal, and the journal stays the truth.

## Honesty bounds

- **Loopback only.** The listener binds `127.0.0.1` and requires the Host
  header to equal the listener address. No TLS in-process. The spec's DNS
  rebinding guidance is met by that Host check; there is no hosted deployment.
- **Auth is the session API's bearer token, checked on every request.** A
  missing or wrong token is HTTP `401` with `WWW-Authenticate: Bearer` and a
  JSON-RPC error body (`-32001 Unauthorized`, `id: null`). No token is echoed
  in any result or error.
- **Single operator, no forwarded principals.** There is one bearer token and
  one local OS user. No per-caller invocation ownership (eve's "an invocation
  belongs to the caller who started it" has no analogue without principals),
  no `trustedForwarders`, no forwarded-principal header handling, and no
  OAuth protected-resource metadata (`oauthResource()`, RFC 9728 discovery,
  and a `resource_metadata` Bearer challenge are not shipped). These wait on
  the Phase 4 route auth work.
- **No W3C `traceparent` propagation.** Requests carrying `traceparent` are
  accepted; the value is not forwarded into turns.
- **Stateless: no `Mcp-Session-Id`.** The server issues no session id and
  keeps no per-connection state; an inbound `Mcp-Session-Id` header is
  accepted and ignored. Every POST is self-contained, so invocations survive
  server restarts (the journal is the record).
- **No streaming notifications.** Responses are a single
  `application/json` JSON-RPC message. `GET /eve/v1/mcp` answers `405`
  (the spec's "no SSE stream at this endpoint" answer); `DELETE` answers
  `405` (stateless server refuses client termination). Server-initiated
  notifications, requests, progress, logging, and resumability are not
  shipped. `Accept` is not enforced.
- **Tools only.** `initialize` advertises `capabilities.tools` only. No
  `resources`, `prompts`, `logging`, `completions`, or
  `notifications/tools/list_changed` (`tools/list` returns all four tools, no
  pagination cursor). The project's `.wisp-chat/agents/*.md` worker briefs are
  **not** published through MCP in v0; the A2A Agent Card lists them, the MCP
  server does not.
- **Ambient user authority.** Turns run as the local user's `wisp exec`
  subprocesses with that user's authority; MCP adds no sandbox and no
  containment claim. An unanswered approval fails closed, as for the session
  API.
- **No parked-question answering over MCP.** A turn that parks on an approval
  or question reports `status: "input_required"`; answering stays `wisp answer`
  in v0. `agent_update` sends a follow-up message, not interaction answers.
- **Cancellation is process-local knowledge.** `agent_cancel` signals only an
  in-flight turn child owned by this serving process, exactly as the session
  API and A2A `CancelTask` do. The journal records the interrupted turn as
  `FAILED`; `cancelled` is this process's knowledge and a later server
  process reads that turn as `failed`.
- **Bounds are wisp's, not eve's.** Request body 64 KiB (eve: 1 MiB), prompt
  8192 bytes (eve: 64 KiB), reply 65536 bytes.

## Routes

| Method | Path | Auth | Purpose |
|---|---|---|---|
| `POST` | `/eve/v1/mcp` | bearer | Streamable HTTP MCP endpoint (JSON-RPC 2.0) |
| `GET` | `/eve/v1/mcp` | bearer | `405 method_not_allowed` (no SSE stream) |
| `DELETE` | `/eve/v1/mcp` | bearer | `405 method_not_allowed` (stateless server) |

The loopback host rules are unchanged from `docs/design/session-http-api-v0.md`:
Host header check (`403`), 16 KiB header and 64 KiB body caps (`413`),
`Transfer-Encoding`/duplicate headers refused (`400`), 5-second deadlines, at
most 64 concurrent connections. Transport-level failures other than auth use
wisp's HTTP error shape (`{"ok":false,"code":...,"error":...}`); the
unauthenticated `401` on this path carries a JSON-RPC error body instead (see
Auth).

### `POST /eve/v1/mcp`

Requirements before the JSON-RPC layer:

1. `Authorization: Bearer <token>`; otherwise `401` with
   `WWW-Authenticate: Bearer` and body
   `{"jsonrpc":"2.0","id":null,"error":{"code":-32001,"message":"Unauthorized: missing or invalid bearer token"}}`.
2. `Content-Type: application/json` (optional parameters such as
   `; charset=utf-8` tolerated). Any other content type answers JSON-RPC
   `-32600 InvalidRequest` with `id: null` at HTTP `200`.

The body is one JSON-RPC 2.0 message:

- **Notification** (no `id` member, e.g. `notifications/initialized`,
  `notifications/cancelled`, or any other notification): HTTP `202 Accepted`,
  empty body, no result. Accepted regardless of method name.
- **Response** (no `method` member, `result` or `error` present): HTTP `202
  Accepted`, empty body (the server sends no requests, so this only absorbs a
  client's stray response).
- **Request** (`id` string/number/null, `jsonrpc: "2.0"`, string `method`):
  HTTP `200` `application/json` with either
  `{"jsonrpc":"2.0","id":<echoed>,"result":<result>}` or
  `{"jsonrpc":"2.0","id":<echoed>,"error":{"code":<number>,"message":"<text>"}}`.

JSON-RPC errors keep HTTP `200` (except the transport-level auth `401`). A
body that is not JSON answers `-32700` with `id: null`; a JSON value that is
not a valid request object, or a wrong `jsonrpc` version, answers `-32600`;
an unknown method answers `-32601`; malformed or missing params answer
`-32602`; an internal failure answers `-32603`. The server is stateless and
does not require an `initialize` request before `tools/list` or `tools/call`
(a client that follows the lifecycle still works).

The `MCP-Protocol-Version` header is accepted and ignored; the negotiated
version is the one the `initialize` response names.

## Initialize handshake

`initialize` params: `protocolVersion` (required string), `capabilities` and
`clientInfo` (accepted and ignored).

Supported protocol versions: `2025-11-25`, `2025-06-18`, `2025-03-26`. If the
client's `protocolVersion` is one of them the response echoes it (so the
shipped `wisp mcp probe` client, which speaks `2025-03-26`, negotiates
cleanly); any other value answers the server's newest supported version
(`2025-11-25`), per the lifecycle's version negotiation. A missing or
non-string `protocolVersion` answers `-32602`.

Result:

```json
{
  "protocolVersion": "2025-03-26",
  "capabilities": {"tools": {}},
  "serverInfo": {"name": "wisp", "title": "wisp serve", "version": "<wisp crate version>"},
  "instructions": "wisp publishes four tools over this endpoint: agent_start starts one ordinary wisp turn in a durable session and returns an invocationId; agent_get reads its status and, when completed, its final reply; agent_update sends a follow-up message into the same session; agent_cancel asks the in-flight turn to stop."
}
```

`serverInfo.version` is the running `wisp` crate version (`CARGO_PKG_VERSION`),
reported as installed; it is not an eve version. `ping` answers `{}`.

## Invocations: the journal mapping

An MCP **invocation** is an A2A-style task: one turn of a durable wisp
session, with id `<sessionId>:t<turn>` where `<turn>` is the 1-based ordinal
of the turn's journaled `eve/chat-user-v0` note (the same id, parser, and
snapshot reader as `docs/design/a2a-server-v0.md`: `sessionId` is the session
id the session API addresses, resolved from disk on every call). Invocation
ids are derived, never stored. An invocation with no journal trace and no
live run in this process is `not_found`; a malformed id is `not_found` too.

An invocation's `status` maps the journal's own facts:

| MCP `status` | Derived from |
|---|---|
| `working` | the session accepted the message and this process's live turn child has not journaled the turn's user note yet, or the journal has the turn's user note and its newest phase is `RUNNING` or absent |
| `input_required` | the journal's newest `eve/session-phase-v0` phase for the turn is `WAITING_FOR_HUMAN` |
| `completed` | the newest phase for the turn is `DONE` |
| `failed` | the newest phase for the turn is `FAILED` and this process did not cancel the invocation |
| `cancelled` | `agent_cancel` applied to the invocation in this serving process |

`authorization_required` (eve's sign-in status) is not produced: there is no
per-caller auth. Terminal statuses are `completed`, `failed`, `cancelled`;
`input_required` is interrupted; `working` is in progress.

## Tools

`tools/list` returns exactly these four tools (names and schemas pinned;
argument members not named here are ignored):

```json
{"tools":[
  {"name":"agent_start","description":"Start one ordinary wisp turn with a prompt in a new durable session (or the single direct-journal session) and return its invocation id immediately.","inputSchema":{"type":"object","properties":{"message":{"type":"string","description":"The prompt to run: trimmed non-empty, at most 8192 UTF-8 bytes, no NUL byte, not starting with '/' or '!'."}},"required":["message"]}},
  {"name":"agent_get","description":"Read an invocation's current status and, when completed, its final reply.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"An invocation id of the form <sessionId>:t<turn>."}},"required":["invocationId"]}},
  {"name":"agent_update","description":"Send a follow-up message into the invocation's session as the next turn and return the new invocation id immediately.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"The invocation whose session receives the follow-up."},"message":{"type":"string","description":"The prompt to run: trimmed non-empty, at most 8192 UTF-8 bytes, no NUL byte, not starting with '/' or '!'."}},"required":["invocationId","message"]}},
  {"name":"agent_cancel","description":"Ask the invocation's in-flight turn to stop.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"An invocation id of the form <sessionId>:t<turn>."}},"required":["invocationId"]}}
]}
```

`tools/call` params are `{"name": "<tool>", "arguments": {...}}`
(`arguments` may be omitted only when no argument is required; it is required
here). An unknown tool name answers JSON-RPC `-32602` (`Unknown tool: <name>`),
and so does a missing/wrong-typed/non-string required argument.

Successful and rejected calls both answer a tool result:

```json
{
  "content": [{"type": "text", "text": "<the serialized structuredContent JSON>"}],
  "structuredContent": { ... },
  "isError": false
}
```

A rejected call (valid-shaped arguments, refusing state) sets `isError: true`
and carries `structuredContent.error` with a stable `code`, a short `message`,
and `retryable` (eve's code table):

| `code` | Meaning | `retryable` |
|---|---|---|
| `invalid_input` | The arguments were rejected, e.g. the prompt fails the session's message rules (`validate_message`), exceeds the 8192-byte cap, or starts with `/` or `!`. | `false` |
| `not_found` | The invocation does not exist in the journal. | `false` |
| `conflict` | The session is not in the expected state: a turn is already running, the session's latest turn is not finished, or the session is retired in this process. | `true` |
| `internal` | wisp failed to read the journal or start a turn; details are not exposed. | `false` |

The invocation object (`structuredContent` of a successful call):

```json
{
  "invocationId": "chat:t1",
  "sessionId": "chat",
  "status": "working",
  "pollAfterMs": 250,
  "statusMessage": "<optional>",
  "result": "<optional, final reply text>",
  "error": {"code": "turn_failed", "message": "The wisp turn failed.", "retryable": false}
}
```

- `invocationId` and `sessionId` are always present.
- `status` is one of the five values above.
- `result` appears only for `completed`: the turn's assistant text, capped at
  65536 bytes with a `\n…[truncated]` suffix. An empty reply omits `result`.
- `error` appears only for `failed` (one stable code, `turn_failed`).
- `statusMessage` appears for `input_required` ("The turn is waiting on a
  human answer; answer it with `wisp answer` in this project.") and
  `cancelled` ("The task was cancelled.").
- `pollAfterMs` (250) appears for `working`; callers should wait at least
  that long between `agent_get` calls.

### `agent_start`

Validates `message` (`validate_message`: trimmed non-empty, at most 8192
bytes, no NUL byte, not starting with `/` or `!`) and starts one turn through
the session API's own machinery:

1. A project directory allocates a new session through the session API's
   allocator (`.wisp-chat`, `.wisp-chat-1`, ...) and its id is the
   `sessionId`; the turn is `t1`.
2. A direct-journal project root cannot add sibling sessions, so its single
   session is the session and the turn takes the next turn ordinal; a live
   turn or an unfinished latest turn answers `conflict`.
3. The turn starts through the same `spawn_turn` child shape as the session
   API's send (installed session stubs apply), and the call returns at once
   with the invocation's current status (`working`, or `completed` if the
   turn already settled). `agent_start` is not idempotent: a lost response
   means a second call starts a second session.

### `agent_get`

Resolves `invocationId` from its journal and returns the invocation object.
Unknown or malformed ids answer `isError: true`, `code: "not_found"`.

### `agent_update`

Requires a valid `invocationId` naming an existing invocation (else
`not_found`) and a valid `message`. The session must be active in this process
(not retired with `end`/`reset`) and idle: a live turn or an unfinished latest
turn answers `conflict` (retry after the current turn finishes). Otherwise the
turn ordinal is the session's journaled turn count plus one and the next turn
starts through `spawn_turn`; the call returns at once with the new
invocation's current status and its new `invocationId`. A cancelled turn is
journaled `FAILED` and therefore counts as finished, so a follow-up after
cancel starts the next turn. There is no continuation of an old turn and no
`responses` / interaction answering in v0.

### `agent_cancel`

Requires a valid, existing `invocationId` (else `not_found`). A terminal
invocation answers `isError: true`, `code: "conflict"`, `retryable: false`.
Otherwise the call runs the session API's cancellation (the live turn child
is signalled `SIGINT`, killed on non-Unix; queued messages are dropped; the
server waits up to 10 seconds for the child to settle, hard kill after that),
records the invocation as cancelled in this process, and returns the
invocation object as it stands (`cancelled` when the child settled cancelled).
Cancellation can race completion; callers poll `agent_get` until the status is
`cancelled`, `completed`, or `failed`.

## Bounds

- 64 KiB request body, 16 KiB headers, 64 concurrent connections, 5-second
  request deadlines (the session API's existing limits).
- One turn per session at a time; one invocation per turn; prompt 8192 bytes;
  reply 65536 bytes; invocation id at most 160 bytes; turn ordinal at most
  100000.
- `agent_start` and `agent_update` return immediately; there is no blocking
  variant and no 25-second wait like A2A `SendMessage`. `agent_get` reads the
  journal on every call.

## What this is not

- **Not a hosted service.** No TLS, no OIDC, no identity provider, no
  multi-tenant principals, no per-tenant sandbox
  (`docs/design/web-hosted-boundary-v0.md` is the unimplemented hosted
  boundary).
- **Not a second truth.** Invocation ids, statuses, replies, and cancellation
  project the session journal and the running turn children; the journal
  remains authoritative.
- **Not a sandbox.** MCP adds no authority beyond the bearer token the session
  API already had, and turns keep the operator's ambient authority.
- **Not eve's wire.** Route path and tool names follow eve's MCP channel; the
  tool arguments (`agent_update` takes `{invocationId, message}`, not
  `{invocationId, responses}`), status derivation, and session lifecycle are
  wisp's own journal and runtime. `authorization_required`, `expiresAt`, and
  `resources` / `prompts` publishing are not shipped.

## Proves it shipped

`crates/cli/tests/serve.rs` drives a real `wisp serve --demo` process over
`127.0.0.1` (offline):

- `mcp_initialize_handshake_negotiates_protocol_and_advertises_tools` —
  `initialize` echoes a supported `protocolVersion` (and answers the newest
  supported version otherwise), advertises `capabilities.tools` only, names
  the wisp version, and includes the `agent_*` instructions; a notification
  (`notifications/initialized`) answers `202` with an empty body; `ping`
  answers `{}`; a missing `protocolVersion` answers `-32602`.
- `mcp_tools_list_returns_the_four_agent_tools_with_schemas` — `tools/list`
  returns exactly `agent_start`, `agent_get`, `agent_update`, `agent_cancel`
  with their input schemas and required fields.
- `mcp_agent_start_creates_a_session_and_a_task_and_agent_get_reports_the_result` —
  `agent_start` creates `.wisp-chat`, returns invocation id `chat:t1` and a
  status, and `agent_get` polls to `completed` with the demo echo reply.
- `mcp_agent_update_continues_the_same_session` — `agent_update` on `chat:t1`
  returns `chat:t2`, the journal holds both turns, and no sibling session
  is created.
- `mcp_agent_cancel_stops_a_slow_turn` — a slow mock-provider turn is
  cancelled with `agent_cancel`, `agent_get` then reports `cancelled`,
  cancelling it again is a `conflict` tool error, and a follow-up update starts
  `chat:t2` and completes.
- `mcp_error_shapes_follow_jsonrpc_and_tool_errors` — unauthenticated `POST`
  is `401` with `WWW-Authenticate: Bearer` and a JSON-RPC error body; malformed
  JSON is `-32700`; a non-JSON content type is `-32600`; an unknown method is
  `-32601`; an unknown tool and a missing required argument are `-32602`;
  an unknown invocation id is an `isError` `not_found` tool result; a prompt
  starting with `/` is `invalid_input`; `GET` on the path is `405`.
