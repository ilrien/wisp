# Remote agents v0

Phase 2 parity slice: eve's remote agents (`defineRemoteAgent`), shipped
contract-first for Wisp's existing `.wisp-chat/agents/` declarations, catalog,
approval gate, and std+rustls HTTP client. The remote endpoint Wisp speaks to
is another `wisp serve` process: the contract pins Wisp's own session HTTP API
v0 (`docs/design/session-http-api-v0.md`), not eve's v27 event envelope.

Cited eve docs (main-branch docs; read 2026-12-29):

- `https://eve.dev/docs/guides/remote-agents` — `defineRemoteAgent` in
  `agent/subagents/`, file-path-as-tool-name, `url` and `description`
  required, optional outbound `auth` (`vercelOidc()`), `forwardPrincipal`,
  `headers`, `path` (default `/eve/v1/session`), and `tool`
  (`true | false | "deferred"`); calling with `message` and optional
  `taskId`; runtime URLs; dynamic definitions; trace propagation.
- `https://eve.dev/docs/guides/remote-agents#outbound-auth` — outbound auth
  proves the calling deployment; cross-project calls need the receiver's eve
  channel subject allowlist (and Trusted Sources when deployment protection is
  on).
- `https://eve.dev/docs/guides/remote-agents#forwarding-the-caller-identity`
  — `forwardPrincipal: true` sends `session.auth.current` /
  `session.auth.initiator` metadata only, with receiver opt-in via
  `trustedForwarders`; refused deployments or identities get `403`.
- `docs/design/session-http-api-v0.md` — the local `wisp serve` wire this
  client speaks: bearer auth, `POST /eve/v1/session` with `message`, and
  `GET /eve/v1/session/:id/stream` NDJSON (`eve/session-events-v0`) with the
  journal's turn and session-phase facts.

Wisp reimplements the behaviour in Rust; only the semantics are cited here.
Eve documents its `main` branch and can include unreleased changes;
version-matched docs live at `node_modules/eve/docs/` in an installed eve
project.

## What eve does (the target semantics)

- A remote agent is a separately deployed eve agent called as a tool. It is
  declared in a file under `agent/subagents/`; the file path names the tool,
  and the declaration carries a required `url` (base URL of the remote
  deployment) and a required `description` (what the parent model reads to
  decide when to delegate). Declarations may carry outbound auth, optional
  `path` (default `/eve/v1/session`), headers, principal forwarding, and
  whether the remote is an ordinary tool, hidden from workflow-only use, or
  deferred behind `eve__search`.
- The model calls a remote agent like a local subagent, with a `message` and
  an optional `taskId`. The message must carry the full task and context,
  because the remote agent never sees the parent conversation.
- Outbound auth proves the calling deployment. Eve's shipped example is
  `vercelOidc()`, optionally constrained by the receiver's `vercelSubject`
  allowlist; `forwardPrincipal` additionally asserts caller identity metadata
  and requires receiver opt-in.
- Each remote call runs in its own remote session and under the remote host's
  own authority and policies. The parent gets a result, not the remote's
  internal tool calls.

## Wisp's declaration form

Remote agents extend the existing named-agent asset convention: one markdown
file under `<project>/.wisp-chat/agents/<name>.md` (or
`WISP_CHAT_AGENTS_DIR` when set), discovered with the local agents. A remote
declaration is header-only and has **no local brief**:

```markdown
# weather
> @remote: {"url":"https://weather-agent.example.com","description":"Answers weather, temperature, forecast, wind, rain, and snow questions.","auth_env":"WEATHER_AGENT_TOKEN","timeout_ms":30000}
```

The declaration rules are strict:

- The first line is `# <name>` and must equal the file stem. The name is the
  shared agent name rule (`[a-z0-9-_]{1,32}`, case-insensitive lookup like
  local agents), must not be `eve`, and must not contain `__`. The model
  tool name is `<name>__remote`.
- Exactly one `> @remote: <JSON object>` header line is allowed, on a single
  line. Blank lines are ignored. A trailing `---` header separator is allowed
  only when everything after it is whitespace.
- Any other header line (including a plain `> description` line or
  `@tools`) is refused as a local-brief/remote conflict, and any
  non-whitespace body after `---` is refused as a local brief. A remote agent
  has no brief and no local `@tools` allowlist; selecting it with
  `/agents <name>` is refused because it is not a session brief — the model
  reaches it through its catalog tool.
- The JSON object is strict: duplicate and unknown fields are refused.

| Field | Type | Required | Default | Rule |
| --- | --- | --- | --- | --- |
| `url` | string | yes | n/a | Base URL of the remote `wisp serve`. Uses the OpenAPI connection URL rule: `https://` anywhere, or loopback `http://` only (`localhost`, `127.0.0.0/8`, `::1`); at most 2048 bytes; ASCII; no query, fragment, userinfo, or control bytes. |
| `description` | string | yes | n/a | Model-facing tool description. Trimmed non-empty, at most 1024 bytes, no control characters. |
| `auth_env` | string | no | none | Environment variable name (`[A-Za-z_][A-Za-z0-9_]*`, 1..=64 bytes) read at call time for `Authorization: Bearer <value>`. Never the credential value itself. |
| `timeout_ms` | integer | no | 30000 | One deadline for the whole call, 100..=300000 ms. |
| `path` | string | no | `/eve/v1/session` | Session-create route appended to `url`; starts with `/`, no trailing `/`, no empty, `.`, or `..` segments, at most 512 visible ASCII bytes, no `?`, `#`, or backslash. |

Discovery and validation follow the OpenAPI-connections pattern:

- A project with trust `never` does not read `.wisp-chat/agents` and loads no
  remote agents. Trusting it later loads them, and changing trust recalculates
  the catalog and reopens the loop when tool names change.
- Files without an `@remote` directive are local agents exactly as before.
- `/agents` lists a valid remote declaration marked `[remote]` and refuses
  selecting it as a session brief; an invalid remote declaration stays listed
  with its validation reason, never exposes a tool, and yields one notice at
  session open/refresh. Valid declarations yield a loaded notice; valid
  siblings still load when one declaration is invalid.
- A tool name colliding with an existing catalog tool (for example an OpenAPI
  connection, MCP tool, or loadout tool named `<name>__remote`) or with an
  earlier remote tool is refused with a notice; that remote agent is skipped.
- At most 32 remote agents load per project; more are refused with a notice.

## How the model reaches a remote agent

Every valid remote declaration stages one catalog tool named
`<name>__remote` (owned by plugin id `remote-agent`), with a single required
string parameter `message`:

- The description is the declared `description`.
- Arguments are strict JSON with only `message`: trimmed non-empty, at most
  8192 bytes, no NUL byte, and not starting with `/` or `!` (the session
  HTTP API refuses those as prompts). Unknown fields, missing fields, and
  invalid message shapes fail the tool call before any socket is opened.
- The tool goes through the ordinary catalog and authority path: provider
  schemas skip hard-denied names, `/agents` `@tools`, session policy
  `Allow`/`Ask`/`Deny`, `policy.deny_tools` (exact names), approval shapes
  (exact tool name/namespace), and destructive-class gating all apply. The
  `remote` verb is classified **Network** in `destructive_class`, so a
  destructive gate pins remote calls to Ask like `fetch`/`post`.
- Tool stubs shadow the call before dispatch, exactly like any other tool. A
  local approval only authorizes *making* the call. It is not approval of the
  remote session's internal tools, and it cannot confine the remote host.
- The tool result is the remote final assistant text (UTF-8 bytes), bounded at
  256 KiB. Tool-result shaping (`offloadContent`) applies to it like any
  other result.
- On any protocol, network, timeout, auth, or remote-failure error, the call
  fails with a bounded tool error naming the agent and the mapped reason; it
  never panics, never retries, and never falls back to another endpoint.

## Wire protocol (session HTTP API v0)

Wisp speaks one pinned flow to the remote `wisp serve` (the contract in
`docs/design/session-http-api-v0.md`):

1. **Create a session with the first message.**
   `POST <url><path>` with JSON body `{"message":"<trimmed message>"}`.
   Headers: `Accept: application/json`, `Accept-Encoding: identity`, and
   `Authorization: Bearer <env value>` when `auth_env` is declared.
   Redirects are not followed. A non-2xx response is an error (see mapping).
   A 2xx response must be a JSON object carrying `sessionId`, a non-empty
   session identifier using the corelib session-ID syntax (printable ASCII,
   at most 128 bytes, no `"`, `\`, or control characters). The response body
   is capped at 32 KiB. Wisp never calls the `send` route and never reuses a
   session across calls or restarts.
2. **Follow the NDJSON event stream to the terminal phase.**
   `GET <url><path>/<percent-encoded sessionId>/stream?follow=true` with
   `Accept: application/x-ndjson` and the same auth header when configured.
   The client reads line by line until the terminal event, then closes the
   connection. `after` is omitted (live follow replays from the beginning).
   - Blank lines are ignored. Lines with no `"schema":"eve/session-events-v0"`
     (the server's `{"$wisp":"..."}` transport control lines) are ignored.
   - A malformed JSON line is an error. An event line must carry an integer
     `sequence`, string `kind`, `call` null or string, and a base64-string
     `payload`; a malformed event line is an error.
   - **Assistant text:** `kind:"message"` with `call:null` carries assistant
     text chunks. Consecutive such events concatenate into one assistant line;
     any other event ends the current line. The final assistant text is the
     last non-blank assistant line (matching the transcript's settled-reply
     rule), or the last assistant line if none was non-blank.
   - **Terminal event:** `kind:"custom"` whose decoded payload starts with
     `eve/session-phase-v0\n` and parses as phase `DONE` or `FAILED`
     (`RUNNING` and `WAITING_FOR_HUMAN` are not terminal). `DONE` succeeds
     when an assistant line exists; `FAILED` is an error. The stream closing
     before a terminal phase is an error. The client stops at the first
     terminal phase and ignores anything after it.

The protocol deliberately excludes `POST /eve/v1/session/:id` (follow-up
send), `taskId`, `cancel`, `compact`, `clear`, `end`/`reset`, and
`stubs` in v0. A call is one fresh remote session; there is no resume of a
remote conversation across calls or restarts. The remote session is not ended
by the caller after the call; its journal and lifecycle belong to the remote
host.

## Auth

- `auth_env` names an environment variable; the credential value is read from
  the environment at call time and sent only as `Authorization: Bearer`.
- The value is never written to config, declarations, notices, Debug output,
  request captures, or success/error messages. Missing, empty, non-UTF-8, or
  header-unsafe values fail before any socket opens; the error names the
  environment variable, never the value.
- For defense in depth, any occurrence of the read token value in a remote
  error reason or non-2xx body included in an error message is replaced with
  `[redacted]`.
- No OIDC/`vercelOidc` issuer discovery, JWT minting, token refresh, or
  principal forwarding ships in v0. `vercelOidc()` outbound auth verifiers and
  their route-auth reuse are Phase 4 work. Static custom `headers` are not
  supported either; the env-named bearer token is the only auth input.

## Timeouts and size caps

One deadline of `timeout_ms` (default 30 s, 100 ms..=5 min) covers DNS
resolution, TCP connect, TLS handshake, the create request/response, and the
entire stream read. There is no retry and no redirect.

| Bound | Value |
| --- | --- |
| Declaration asset file | 64 KiB (`commands::MAX_ASSET_BYTES`) |
| `description` | 1024 bytes |
| `url` | 2048 bytes |
| `message` | 8192 bytes (trimmed) |
| create response body | 32 KiB |
| one NDJSON stream line | 512 KiB |
| total stream body | 2 MiB |
| final assistant reply | 256 KiB |
| non-2xx error body head kept in the error | 512 bytes |
| HTTP response headers | 16 KiB (shared web_http cap) |

Exceeding a cap fails the call with an error naming the bound; truncated remote
text is never silently returned.

## Error mapping

Every runtime error is prefixed `remote agent <name>: `.

| Condition | Result |
| --- | --- |
| Invalid declaration (missing `url`/`description`, bad scheme, non-loopback `http`, bad field types/unknown fields, bad env name, timeout out of range, bad path, local brief body/extra header, duplicate `@remote`, bad name/reserved name) | Agent stays listed with validation reason; one notice; no tool staged. |
| Invalid tool arguments / message over 8192 bytes / path-unsafe prompt | Tool error before any socket. |
| `auth_env` unset, empty, non-UTF-8, or header-unsafe | Tool error naming only the env variable; no socket opened. |
| Resolution, connect, TLS, or I/O failure | `unreachable: <bounded reason>`. |
| Deadline exceeded (any phase) | `timed out after <timeout_ms>ms`. |
| 3xx response | `HTTP <status> <reason> redirect; redirects are not followed`. |
| Non-2xx response | `HTTP <status> <reason>: <bounded body head>`, with token redaction. |
| Create response not JSON / missing or invalid `sessionId` | `invalid session create response: <reason>`. |
| Malformed NDJSON line or malformed session event | `malformed NDJSON line` / `malformed stream event: <reason>`. |
| Stream line over 512 KiB | `stream line exceeds 524288 bytes`. |
| Stream body over 2 MiB | `stream exceeds 2097152 bytes`. |
| Stream closes before terminal phase | `stream ended without a terminal phase`. |
| Remote terminal phase is `FAILED` | `remote turn failed`. |
| Remote phase `DONE` with no assistant text | `remote turn completed without assistant text`. |
| Assistant reply over 256 KiB | `reply exceeds 262144 bytes`. |

Declarations and runtime state are held in session memory only; remote agent
configuration writes no files, starts no subprocess, and opens no socket until
a model call is admitted and dispatched.

## Honest limits

- **Remote authority is the remote host's.** The remote `wisp serve` runs under
  its own operating-system user, working directory, environment, policies,
  tools, and approvals. A local approval gate authorizes only the outbound
  call. There is no tool allowlist or approval passthrough: local
  `deny_tools`/policy can block dispatching the remote tool, but once
  dispatched, the remote session's tools and side effects are under the remote
  host's ambient authority. A remote prompt that needs a human approval will
  fail closed where the remote host runs headless; the local caller cannot
  answer it.
- **No local UI streaming.** Remote NDJSON events are consumed internally
  until the terminal phase; the local transcript sees one `<name>__remote` tool
  call and its final result, not remote progress, tool rows, or approvals.
- **No OIDC / `vercelOidc` verifier yet.** Only an env-named static bearer
  token is supported. There is no issuer discovery, subject allowlist,
  `forwardPrincipal`, `trustedForwarders`, or Phase 4 route-auth reuse.
- **No remote resume.** Every call creates a fresh remote session with the
  first message; `taskId` follow-ups, reusing a session across calls,
  canceling/ending the remote session, and sessions surviving local restarts
  are not supported.
- **Not eve's wire protocol.** The declaration semantics follow
  `defineRemoteAgent`, but the client speaks Wisp's session HTTP API v0
  (`/eve/v1/session` create + `eve/session-events-v0` NDJSON + session-phase
  facts), not eve's v27 stream envelope or OIDC channel protocol. A stock eve
  Vercel deployment is not a valid v0 endpoint.
- **Operator-configured endpoints are trusted.** As with OpenAPI connections,
  the remote URL is chosen by the project's declaration and is not passed
  through the public-only web-tool SSRF address guard; only the scheme rule
  above applies (HTTPS, or HTTP for loopback). Remote requests use the
  workspace's std+rustls/webpki-roots stack, follow no redirects, use no proxy
  settings or ambient cookies, and are not sandboxed.
- **No structured output, dynamic definitions, deferred/hidden modes, call
  tracing, or runtime URL env resolution.** `url` is a static declaration
  string; `outputSchema`, `defineDynamic`, `tool: false`/`"deferred"`, and
  OTel trace propagation are not shipped. The tool is always an ordinary
  catalog tool.
- **No per-remote concurrency/cancellation control inside the HTTP stream.**
  The call is bounded by its deadline and stream caps; a local turn cancel
  stops waiting only as the ordinary tool execution path permits.

## Where the proof lives

Unit tests in `crates/cli/src/agents.rs` and
`crates/cli/src/remote_agents.rs` drive the real parser, catalog builder,
approval gate, and HTTP client against loopback fixtures:

- declaration parsing: valid fields and defaults, `path`, and refusals for
  missing `url`/`description`, bad schemes and non-loopback `http`,
  unknown/duplicate fields, bad env names, timeout bounds, bad path, bad
  name/reserved name, duplicate/extra headers, local brief body conflicts,
  header/stem mismatch, and invalid declarations staying visible with a
  validation error;
- catalog exposure and authority gate: `<name>__remote` descriptor and schema,
  trust `never` loading nothing, collision notices, `deny_tools` hard deny,
  destructive-class `Network` gating (Ask), approval shapes Ask, and
  headless refusal;
- client against a loopback HTTP fixture: successful create + NDJSON stream
  to `DONE` extracting the last assistant line, multi-line/round selection,
  `FAILED` phase, stream ending without terminal, non-2xx mapping, timeout,
  oversized line, oversized stream, oversized reply, malformed line/event,
  redirect refusal, and create response validation;
- auth: env read at call time, changes between calls, unset/missing/bad-value
  refusals before any socket, auth header observed by the fixture, token absent
  from notices/Debug/errors, and token redaction from echoed error bodies;
- `crates/cli/tests/serve.rs` drives a real `wisp serve --demo` loopback
  instance end to end through `wisp exec` and a loopback mock provider that
  emits a `weather__remote` tool call: the remote tool creates a real remote
  session, follows its NDJSON stream, and returns the demo echo as the tool
  result the parent model receives.

The regression gates (`bash scripts/verify.sh` and
`bash scripts/test-gates.sh`) stay the acceptance proof.

## Extension agents

Extension bundles (`docs/design/extensions-v0.md`) contribute agent
briefs and `> @remote:` declarations from
`.wisp-chat/extensions/<name>/agents/`, named `<name>__<agent>`; they
join `/agents` and the remote-agent runtime under the same trust,
approval, and validation rules, and a collision with a project agent
name refuses the mount.
