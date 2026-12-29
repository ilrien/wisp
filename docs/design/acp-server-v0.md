# ACP stdio server v0 (`wisp acp`)

Status: implemented contract. `wisp acp [project-root] [--demo]` serves the
project agent to an Agent Client Protocol (ACP) client over stdio, so an
editor such as Zed can launch wisp as a local subprocess agent. It is the
publish-side parity with eve's `eve acp` surface
(https://eve.dev/docs/protocols/acp: "`eve acp` lets Agent Client Protocol
(ACP) clients, such as editors, run an eve application as a local subprocess.
eve serves stable ACP v1 over stdio"; Zed `agent_servers` custom agent
command; the workspace must be the application root and a different
`session/new.cwd` is rejected; client-provided MCP servers are refused;
stdout is reserved for newline-delimited JSON-RPC and diagnostics go to
stderr).

Spec citations used below: ACP overview
(https://agentclientprotocol.com/protocol/overview: JSON-RPC 2.0 methods and
notifications; initialize → session/new → session/prompt with
`session/update` notifications; `session/cancel`), transports
(https://agentclientprotocol.com/protocol/transports: stdio; messages are
newline-delimited JSON that MUST NOT contain embedded newlines; the agent
MUST NOT write anything to stdout that is not a valid ACP message; stderr is
for logging), initialization
(https://agentclientprotocol.com/protocol/initialization: `initialize`
carries `protocolVersion` (a single integer major version) and
`clientCapabilities`; the agent answers with its chosen version,
`agentCapabilities`, `agentInfo`, and `authMethods`; if the requested version
is unsupported the agent answers with the latest version it supports),
session setup (https://agentclientprotocol.com/protocol/session-setup:
`session/new` takes `cwd` (absolute) and `mcpServers` and answers
`{"sessionId": "..."}`; `session/load` requires the `loadSession`
capability), prompt turn
(https://agentclientprotocol.com/protocol/prompt-turn: `session/prompt`
takes `sessionId` and a `prompt` array of content blocks; `session/update`
notifications with `agent_message_chunk` carry streamed assistant text; the
prompt response ends with a `stopReason` of `end_turn`, `max_tokens`,
`max_turn_requests`, `refusal`, or `cancelled`; `session/cancel` is a
notification that interrupts the turn), and tool calls
(https://agentclientprotocol.com/protocol/tool-calls:
`session/request_permission` is an optional agent-to-client request).

ACP runs in the terminal, not on the session HTTP listener
(`docs/design/session-http-api-v0.md`). It owns no second record: an ACP
session is a durable wisp session root created by the same allocator
`wisp serve` uses, and every `session/update` chunk is projected from the
session journal.

## Command surface

```
wisp acp [project-root] [--demo]
```

- `project-root` defaults to `.` and is canonicalized at startup; it must be
  a readable directory. `wisp acp` exits `1` with a diagnostic on stderr when
  the root cannot be resolved or read.
- `--demo` passes `--demo` to every turn child, so the local echo provider
  answers and no model is called. Without it, turns run through the operator's
  configured provider exactly as `wisp exec` does.
- `-h`/`--help` prints the usage line and exits `0`; any other flag or a
  second positional exits `2` with the usage on stderr (the argv layer's
  standard refusal).
- No other flags exist. There is no `--url`, no `--port`, no header flag, no
  remote bridge (see Not shipped).

## stdio framing

- **stdout is ACP only.** Every line written to stdout is one JSON-RPC 2.0
  message — a response (`result` or `error`) or a `session/update`
  notification — encoded as compact UTF-8 JSON followed by `\n`, with no
  embedded newline. Nothing else (no banner, no prompt, no progress) is ever
  printed to stdout.
- **stderr is diagnostics.** Startup failures and unexpected errors go to
  stderr; normal operation prints nothing there.
- **stdin is read line by line.** One JSON-RPC message per line; a trailing
  `\r` is tolerated. Blank lines are ignored. A non-empty line that is not
  JSON answers `-32700` with `id: null`. A line longer than 1 MiB answers
  `-32600` (`Request line exceeds the 1 MiB limit`) with `id: null` and is
  not parsed.
- A JSON object that is not a request (no string `method`) is absorbed when
  it is a client response (`result`/`error` present); the server sends no
  requests in v0, so any response is ignored. An object that is neither a
  request nor a usable response answers `-32600`.
- **Notifications never receive a response.** A method that expects a reply
  but arrives without an `id` is treated as a notification and ignored.
- On stdin EOF the process cancels any in-flight turn children (SIGINT, then
  kill after a bounded wait), waits up to 5 seconds for their threads, and
  exits `0`. No state is kept beyond the session journal on disk.

## JSON-RPC method subset

All request params must be a JSON object unless noted; errors use the
standard codes `-32700` Parse error, `-32600` Invalid Request, `-32601`
Method not found, `-32602` Invalid params, `-32603` Internal error.

### `initialize`

- `protocolVersion` (required integer): the client's latest major version.
  Wisp supports ACP v1 only. A request for `1` answers `1`; any other value
  also answers `1` (the latest version the agent supports), as the spec's
  version negotiation requires.
- `clientCapabilities` and `clientInfo` are accepted and ignored. Wisp never
  calls a client filesystem, terminal, elicitation, or permission method, so
  no client capability changes behaviour.
- Result:

```json
{
  "protocolVersion": 1,
  "agentCapabilities": {
    "loadSession": false,
    "promptCapabilities": {"image": false, "audio": false, "embeddedContext": false},
    "mcpCapabilities": {"http": false, "sse": false}
  },
  "agentInfo": {"name": "wisp", "title": "wisp acp", "version": "<wisp crate version>"},
  "authMethods": []
}
```

`loadSession` is `false`; `session/load` is not offered. The prompt
capability flags are `false` because only text blocks are accepted (below).
`authMethods` is empty: wisp uses the local operator's configured provider
credentials and needs no ACP authentication.

### `session/new`

- `cwd` (required absolute string): must canonicalize to the same directory
  passed as `project-root` at startup. A relative path, a missing directory,
  or a different directory answers `-32602` (`cwd must be the project root
  passed to wisp acp`). A client that opened another workspace cannot point
  the agent at it by mistake.
- `mcpServers` (required array by the spec): only an empty array is honored.
  A non-empty array answers `-32602` (`client-provided MCP servers are not
  supported`); a missing or `null` value is tolerated as empty. Wisp does not
  connect client-supplied MCP servers, matching eve's ACP adapter.
- A session is created with the session API's allocator: the first session
  in the project root is `.wisp-chat` (id `chat`), the next `.wisp-chat-1`
  (id `chat-1`), and so on. The wisp session id is returned verbatim:

```json
{"sessionId": "chat"}
```

- A root that is itself a direct journal (`segments/` directly under the
  project root) cannot add sibling sessions; that answers `-32603` (`This
  project root is a direct journal and cannot add a sibling session`).
- At most 64 ACP sessions are tracked per process; a further `session/new`
  answers `-32603` (`session limit reached`). Session ids are durable on
  disk in the journal, but they are not reloadable through ACP (below).

### `session/prompt`

- `sessionId` (required string): must name a session created by this
  process; otherwise `-32602` (`Unknown session: <id>`).
- `prompt` (required non-empty array of content blocks): each block must be
  `{"type": "text", "text": "<string>"}`. Any other content block type
  (image, audio, resource, resource_link) or a block without a text string
  answers `-32602` (`only text prompt content is supported`). Text blocks
  are joined with a newline.
- The joined prompt is validated exactly like a session API message: trimmed
  non-empty, at most 8192 UTF-8 bytes, no NUL byte, and not starting with
  `/` or `!` (wisp slash commands are not ACP messages). Violations answer
  `-32602` with the session API's wording.
- One turn at a time per session: a second `session/prompt` for a session
  whose turn is still running answers `-32602` (`The session already has a
  running turn`). Different sessions run concurrently on independent turn
  children.
- The turn is one ordinary wisp exec turn: the server spawns the same child
  shape `wisp serve` uses (`wisp exec --format final-json --session-root
  <session-root> [--demo] -- <prompt>`, with `WISP_SESSION_ID` set to the
  session id) in the project root. The child runs with ambient user
  authority; ACP adds no sandbox.
- **Streamed output.** While the turn runs, the server polls the session
  journal and projects each new journaled assistant `message` event (kind
  `message` with no tool call) to one `session/update` notification:

```json
{"jsonrpc": "2.0", "method": "session/update", "params": {
  "sessionId": "chat",
  "update": {
    "sessionUpdate": "agent_message_chunk",
    "messageId": "wisp-chat-s12",
    "content": {"type": "text", "text": "..."}
  }
}}
```

  `messageId` is opaque and derived from the session id and the journal
  sequence of the source event. Each chunk is bounded to 64 KiB. Journal
  events other than assistant text (user notes, tool calls, phase markers,
  hook receipts) produce no ACP update in v0; there are no `tool_call`,
  `tool_call_update`, `plan`, `agent_thought_chunk`, or `usage_update`
  notifications. The session journal remains the unedited record.
- **Response.** Once the turn child exits and the journal has been drained,
  the request answers `{"stopReason": "..."}`:

| wisp turn outcome | ACP `stopReason` |
|---|---|
| `completed` or `partial` | `end_turn` |
| cancelled by `session/cancel` (or outcome `cancelled`) | `cancelled` |
| `failed` (including a turn child that produced no final result) | `refusal` |

  `max_tokens` and `max_turn_requests` are never produced: wisp's turn
  budget ends the turn normally or as a failure, and ACP has no separate
  stop reason for those.
- If the turn cannot be started (for example the exec binary cannot be
  spawned) the request answers `-32603`.

### `session/cancel`

- Notification with params `{"sessionId": "<id>"}`. If a turn is running for
  that session, the server sets the turn's cancel flag and signals the turn
  child (SIGINT on Unix; the poll loop kills it if it does not exit within
  10 seconds). The in-flight `session/prompt` request then answers
  `{"stopReason": "cancelled"}`. Journaled output that the child wrote before
  it stopped is still projected before the response.
- A cancel for an idle or unknown session is ignored (no response). If a
  client sends `session/cancel` as a request with an `id`, the server applies
  the same cancellation and answers `{}`.

### Other client methods

`session/load`, `session/list`, `session/resume`, `session/close`,
`session/delete`, `authenticate`, `logout`, `auth/status`, `session/set_mode`,
`session/set_config_option`, and every other unlisted method answer `-32601`
(`Method not found: <method>`). ACP client responses to server requests are
absorbed; wisp sends no server-to-client requests in v0.

## session/request_permission and approvals

`session/request_permission` is **not shipped**. Wisp never sends a
server-to-client permission request, so an editor shows no ACP approval
dialog. Tool calls run under the session's existing wisp approval policy
(`Allow`/`Ask`/`Deny`, project trust, persisted grants): a turn that is
allowed runs and reports its text chunks; a turn that parks on a wisp
question or approval ends the exec child with the journal recording
`WaitingForHuman` (no ACP permission request exists to answer), and the
parked question is answered out-of-band with the existing wisp tools
(`wisp answer` / `wisp ui`). The next `session/prompt` continues the same
session. There is no ACP permission mapping, no one-time allow/reject
decision sent to the client, and no `session/request_permission` response
handling.

## Session mapping and durable record

- An ACP `sessionId` is the wisp session id (`chat`, `chat-1`, ...), and its
  session root is the `.wisp-chat` / `.wisp-chat-N` directory that the
  session API also serves. There is no second registry file; the server keeps
  the process-local map from session id to root only for the lifetime of the
  connection.
- Each `session/prompt` is one ordinary turn in that session, journaled
  exactly as an interactive or exec turn is. `wisp replay`, `wisp events`,
  `wisp report`, and `wisp resume` read the same record.
- The ACP connection is not persisted across process restarts: a new
  `wisp acp` process starts with no sessions and clients create new ones.
  Session loading, listing, resuming, and ACP ids that survive restarts are
  not shipped (the spec's optional session capabilities), even though the
  journal itself remains on disk.

## Bounds

- One request line: 1 MiB (not parsed past the cap).
- Prompt text: 8192 UTF-8 bytes after joining blocks (the session API's
  message limit), no NUL, not starting with `/` or `!`.
- Update chunk: 64 KiB (truncated at a UTF-8 boundary if a journaled event is
  larger).
- Sessions tracked per process: 64. One running turn per session; up to 64
  turn children concurrently.
- Cancellation wait: 10 seconds before the worker kills a stubborn child;
  shutdown wait: 5 seconds.
- Journal poll interval: 25 ms; turn output is journaled before it is
  projected (the journal remains the source of truth).

## Not shipped (honest bounds)

- **No remote bridge.** There is no `--url`, no connection to a deployed
  agent, no OIDC token exchange, no `--scope`, no `-H` header, no ACP HTTP or
  WebSocket transport. `wisp acp` always runs local turns in the project
  root.
- **No ACP authentication.** `authMethods` is empty; `authenticate` and
  `logout` are unknown methods. Provider credentials stay the operator's
  local configuration.
- **No ACP v2.** Only major version 1 is spoken.
- **No client filesystem, terminal, or elicitation capabilities.** Wisp
  never calls `fs/read_text_file`, `fs/write_text_file`, `terminal/*`,
  `elicitation/create`, or any other client method; the editor's filesystem
  and terminal are not used, and no client capability is required.
- **No client-provided MCP servers.** A non-empty `session/mcpServers`
  (client MCP list) is refused with `-32602`.
- **No non-text prompt content.** Images, audio, embedded resources, and
  file/resource links are refused; only text blocks are accepted.
- **No session persistence across ACP connections.** No `loadSession`, no
  `session/load`/`list`/`resume`/`close`/`delete`, no replaying history to a
  new client, and no ACP session id surviving process restart.
- **No `session/request_permission`.** Approvals are not routed through ACP;
  see above.
- **No streaming of tool calls, plans, thoughts, modes, config options, or
  usage.** Only assistant text chunks and the final `stopReason` are emitted.
  No `session/config_option_update`, `available_commands_update`,
  `current_mode_update`, or model selection surface.
- **No multi-tenant principals or per-caller auth.** One local OS user and
  ambient user authority; turns are the same `wisp exec` children, with no
  sandbox or containment claim beyond the selected sandbox flags of the
  configured wisp profile.
- **No hosted or loopback HTTP endpoint.** stdout/stdin only for this
  process; the session HTTP API remains the separate `wisp serve` surface.
- **No cancellation across processes.** `session/cancel` acts on the turn
  child owned by this process only; a turn left behind by a crashed client
  is settled by the journal, not by ACP.

## Proof

`crates/cli/tests/acp.rs` drives a real `wisp acp` process with a scripted
client piping JSON-RPC lines and asserts: `initialize` echoes protocol
version 1 and advertises the baseline capabilities; `session/new` returns a
session id and refuses foreign `cwd` and client MCP servers; `session/prompt`
streams `agent_message_chunk` notifications from the journal and ends with
`stopReason: "end_turn"`; `session/cancel` interrupts a slow mock-provider
turn and answers `stopReason: "cancelled"`; an unknown method answers
`-32601`; a malformed line answers a parse error (`-32700`); and a second
session in the same process runs its own independent turn.
