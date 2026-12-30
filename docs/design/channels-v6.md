# Channels v6 — Board adapter over the v0 seam (Vercel Board-shaped webhook)

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md), [`channels-v1.md`](channels-v1.md),
[`channels-v2.md`](channels-v2.md), [`channels-v3.md`](channels-v3.md),
[`channels-v4.md`](channels-v4.md), and [`channels-v5.md`](channels-v5.md)
with the tenth adapter in `crates/channels`: a **Board webhook receiver and
reply sender** modelled on the public Vercel Board event and HTTP shapes. It
verifies an `X-Wisp-Signature: sha256=<hex>` HMAC-SHA256 signature over the
raw body with a timestamp window, maps owner `message.posted` events onto the
shared turn/decision contract, and posts plain-text replies to the configured
board's `POST /messages` route. The seam, the conversation-key/session-id
identity function, the receipt token shape, and the
`wisp-approve:<qid>` / `wisp-deny:<qid>` approval grammar are unchanged.

## Sources and what was verified vs modelled

Read from the public documentation on 2026-12-31:

- eve.dev Board channel guide — the `@eve/board` extension, Vercel Board as
  the team message board (channels, threads, labels, tasks), the wake route
  (`/eve/v1/board/wake`), the `profile` option, and Vercel OIDC bearer
  credentials:
  <https://eve.dev/docs/channels/board>.
- Vercel Board overview — board/channel/thread/message data model, event log,
  actor and profile identities, sync:
  <https://vercel.com/docs/board>.
- `vercel/board` HTTP API reference — the event object
  (`cursor`, `type`, `createdAt`, `payload`, `message`, `actor`), the
  `message.posted` payload (`channel`, `text`, `re`), `POST /messages` with a
  `re` or `channel` and `text`, `Authorization: Bearer <token>`, message IDs
  as opaque strings, and message text up to 10,000 characters:
  <https://github.com/vercel/board/blob/main/packages/board/docs/04-reference/03-http.md>.
- `vercel/board` messages reference — one-level threads (`re` is the root,
  `replyTo` the exact message), channel paths, markdown text:
  <https://github.com/vercel/board/blob/main/packages/board/docs/01-board/04-messages.md>.
- `vercel/board` watchers reference — a wake-up is an empty `POST /wake` to
  the deployment and the deployment pulls the matched events with its own
  credentials:
  <https://github.com/vercel/board/blob/main/packages/board/docs/01-board/06-watchers.md>.

**Verified** from those sources: the board event JSON shape, the
`message.posted` members, the one-level thread root (`re`), outbound
`POST <mount>/messages` with `{"re": …, "text": …}` behind
`Authorization: Bearer`, the 10,000-character text cap, and that Vercel
Board's own wake is an empty `POST /wake` (the deployment pulls; the board
does not push a signed event body to an arbitrary third-party URL) and its
`POST /webhooks/:key` route is for sync adapters that verify their own
platform signatures.

**Modelled by wisp** (not a documented vendor signing scheme): the inbound
transport. Because the board has no publicly documented HMAC-signed push to
an external agent endpoint, this adapter models a signed webhook whose body
is the documented board event object: a board relay (for example a small
watcher/tail bridge or a forwarding service holding the board token) posts
the event JSON to wisp's loopback `POST /board/webhook` with
`X-Wisp-Signature: sha256=<hex>`, HMAC-SHA256 over the raw body keyed by
`WISP_BOARD_SECRET`. The event's own `createdAt` is the replay timestamp.
The outbound side uses the documented board route and bearer token shape.
The conversation keys, receipts, approval grammar, and session ids are
wisp's, not eve's.

## Honesty bounds

- **Ambient user authority.** A board message becomes a turn in a local
  session, and that turn's tools run as the operator's own OS user with the
  operator's authority — the same boundary as `wisp exec` and the v0–v5
  adapters. The adapter adds a transport and an address map, no isolation,
  no per-user confinement, no tenancy, and no credential vault.
- **One operator per adapter.** The owner gate compares the event's
  `actor.id` against the configured owner variable (`WISP_BOARD_OWNER_ID`).
  Any other actor — including another board member or another agent profile —
  is dropped before it becomes a turn or a decision. Anyone who can reach the
  webhook URL and hold the shared secret and matches that actor id is the
  single configured owner; a multi-user or multi-tenant deployment is a
  different service boundary (`docs/design/web-hosted-boundary-v0.md`) and is
  not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret value;
  a diagnostic never carries a presented secret, signature, or token. The
  board token is sent only in the outbound `Authorization` header and is
  scrubbed from any transport error string returned to the host.
- **Loopback-only receiver.** The receiver owns a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to a relay on another host is the operator's tunnel or reverse
  proxy; v6 adds no TLS, no request logging, no rate limiting beyond the
  size/signature/replay bounds below, and no ingress allowlist by source
  address.
- **No vendor SDK, no hosted relay.** The adapter speaks the documented
  HTTP shapes with the crate's own JSON/HTTP plumbing. There is no Vercel or
  Board SDK dependency, no OIDC sign-in flow, no watcher registration call,
  no board discovery call, and no live provider call in tests. Offline gates
  drive a loopback HTTP receiver on `127.0.0.1` with fixed clocks and fixture
  sinks; outbound sends go through the recording `HttpTransport` fixture or
  the host's real transport to a loopback receiver. Running a board relay
  that pushes signed events is the operator's out-of-band setup step.
- **Text only.** The prompt is the event message's `text` (markdown kept as
  plain text). There is no attachment, block/schema, label, reaction, task,
  or button mapping; the HITL path is the same approval grammar as the other
  adapters — an owner message whose trimmed text is exactly
  `wisp-approve:<qid>` or `wisp-deny:<qid>` becomes a `ChannelDecision`.
- **Not shipped in this slice.** Attachments and direct uploads, data blocks
  / schemas, labels, reactions, edits, deletes, task claim/schedule routes,
  inbox routes, channel creation/rename, board discovery, watcher
  registration, sync routes, live smoke against a real board, and the
  outbound `x-board-profile` header. Events other than `message.posted`
  (including edits, deletes, reactions, label changes, sync events, and task
  events) are acknowledged `200` and dropped.
- **Modelled inbound transport.** See "Sources" above: the vendor's own wake
  is an empty `POST /wake` that pulls; wisp's signed event push is a wisp
  relay contract over the documented event shape, not a vendor-provided
  signature scheme. The raw `POST /wake` route is not served.
- **One decision per request.** The receiver does not stream, edit, react
  to, or recall messages; it acknowledges each request once and maps it to
  at most one turn or one decision.

## Shared seam extension

`channels::address::Adapter` gains one variant and keeps the same mapping
function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `board` (in addition to `discord`, `slack`, `telegram`,
  `github`, `linear`, `twilio`, `teams`, `chatsdk`, and `imessage`).
- `<scope>` is `thread`: a board conversation is the thread rooted at the
  event's `message.re` (the thread root id), or `message.id` when the event
  is a new root.
- `<id>` is the thread root message id. The same identifier syntax applies
  (non-empty printable ASCII minus quote and backslash, at most 128 bytes
  for the key); an id that fails the syntax or would make the key longer
  than 128 bytes refuses the event rather than being escaped.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt: `board:<message id>` from the event's `message.id`. A missing,
empty, or unusable id drops the event.

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same `qid`
rules (1–64 bytes of printable ASCII, no whitespace or colon). A `qid` is
always the session's park id, never a platform token or message id.

## Board adapter

`channels::board` is a loopback HTTP receiver plus an outbound JSON POST
sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /board/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Signature.** Every request must carry an `X-Wisp-Signature` header of
  the exact form `sha256=<lowercase hex HMAC-SHA256>` over the raw request
  body, keyed by the shared secret in `WISP_BOARD_SECRET`. The canonical
  input is the exact raw request body bytes, before any JSON parse. The
  comparison is length-checked and byte-wise accumulate-or
  (`sign::signatures_match`), never an early-exit string compare.
  `sign::board_signature` reproduces this construction and is pinned in
  crate tests. A missing or empty header is `401` (`missing_signature`); a
  wrong signature, a malformed header, or an empty configured secret is
  `401` (`bad_signature`). There is no unsigned fallback.
- **Replay window.** The event's `createdAt` (RFC3339, documented board
  event member) must fall within **300 seconds** of the receiver's injected
  clock; outside the window is `401` (`stale_event`). There is no
  cross-restart delivery journal at the receiver; the in-process receipt
  dedupe and the host's `eve/channel-delivery-v0` journal still apply.
- **Envelope.** A signed body is one JSON object in the documented board
  event shape:

  ```json
  {
    "cursor": "813",
    "type": "message.posted",
    "createdAt": "2026-10-08T14:02:11.000Z",
    "payload": { "channel": "errors-www", "text": "rolled back", "re": "812" },
    "message": {
      "id": "813",
      "channel": "errors-www",
      "text": "rolled back",
      "re": "812"
    },
    "actor": {
      "id": "vercel:user:u_abc123+agent",
      "kind": "agent",
      "handle": "ada/agent",
      "name": "agent"
    }
  }
  ```

  | Member | Required | Meaning |
  |---|---|---|
  | `type` | yes | only `message.posted` becomes a turn or decision |
  | `createdAt` | yes | RFC3339 timestamp; must fall inside the 300 s replay window |
  | `message.id` | yes | message id; becomes the receipt `board:<id>` and the thread root for a new root |
  | `message.re` | no | the thread root id for a reply; absent/null means `message.id` is the root |
  | `message.text` | yes | message markdown taken as plain text; bounded below |
  | `actor.id` | yes | author actor id; must equal the configured owner id |

  A signed body that is not a JSON object (or not JSON at all) is `400`
  (`bad_json`); a missing or unparseable `createdAt` is `400`
  (`bad_payload`). Mapping failures below are acknowledged `200` and dropped.
- **Size bounds.** Same loopback reader as v0–v5: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Envelope mapping

A signed `message.posted` event becomes a `ChannelTurn` (or a
`ChannelDecision` for the approval grammar below) only when every gate
holds:

| Gate | Drop condition |
|---|---|
| Event kind | `type` missing or not `message.posted` |
| Message identity | `message.id` missing, empty, or unusable as a receipt (`board:<id>`) |
| Author is the owner | `actor.id` missing or not equal to the configured owner id |
| Thread root | `message.re` present but not a string, or an unusable key id; the root is `re` when non-empty, else `message.id` |
| Text is a prompt | `message.text` missing, a NUL byte, raw text over 8192 bytes, empty after trimming, or over 8192 bytes after trimming |

The prompt is the trimmed text. There is no mention grammar: the owner gate
narrows the event to the configured owner, and a message in a board thread is
a turn when the owner wrote it.

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner `message.posted` with no `re` | `board:thread:<message.id>` | `<message.id>` | the root starts a thread |
| Owner `message.posted` with `re` | `board:thread:<re>` | `<re>` | the reply belongs to its root's thread |

The receipt is `board:<message.id>`.

### Approval path

If the trimmed text is exactly `wisp-approve:<qid>` or
`wisp-deny:<qid>` with a valid qid, every gate above having passed (owner,
conversation, text, freshness, id), the event becomes a `ChannelDecision`
instead of a turn.

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

Message text that is not the grammar is an ordinary prompt (including
malformed grammar such as `wisp-approve:not a qid`). The decision
addresses the same conversation session, carries `board:<id>` as its
receipt, and has `answer: None`. The host still refuses a `qid` that does
not name a park in that session's outbox, so a stale or forged message
cannot consent to a later question.

### Inbound acknowledgement and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed dropped event / stranger / empty / NUL / oversized / non-`message.posted` / unusable thread root | `200 {"ok":true}`, dropped |
| Missing or empty `X-Wisp-Signature` header | `401 missing_signature` |
| Wrong signature, malformed header, or empty configured secret | `401 bad_signature` |
| Stale or future `createdAt` outside the 300 s window | `401 stale_event` |
| Malformed JSON / not an object / missing or unparseable `createdAt` | `400 bad_json` / `400 bad_payload` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`board turn dropped: …` / `board decision dropped: …`) and never changes
the response. No queue, retry, or spool.

### Outbound

`deliver` posts one JSON reply through the injected transport to the board's
documented post route:

```
POST {base}/messages
Authorization: Bearer <WISP_BOARD_TOKEN>
Content-Type: application/json

{"re":"<thread root id>","text":"<reply text>"}
```

- `base` is `WISP_BOARD_API_BASE` when set and non-empty, otherwise the
  documented Vercel Board audience default `https://api.vercel.com/v1/messageboard`;
  the host's `--api-base` flag overrides both for fixtures and proxies. The
  value must be an absolute `http://` or `https://` URL with no whitespace,
  query, or fragment.
- The route is the thread root id and is validated before any send with the
  same identifier syntax as a key id (no whitespace, quote, backslash,
  slash, query, or fragment delimiter); anything else is refused with a
  bounded error naming no id.
- The reply text is bounded to 8192 bytes on a character boundary with the
  host's `\n…[truncated]` marker (inside the board's 10,000-character text
  limit). A non-2xx status and a transport failure are distinct errors;
  there is no retry, no attachment, and no reference to the inbound message.
  Error strings returned to the host are scrubbed of the token.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| board | `WISP_BOARD_SECRET` | HMAC-SHA256 signing secret for `X-Wisp-Signature` | yes |
| board | `WISP_BOARD_OWNER_ID` | owner actor id compared to `actor.id` | yes |
| board | `WISP_BOARD_TOKEN` | bearer token on outbound `POST /messages` | yes |
| board | `WISP_BOARD_API_BASE` | optional outbound board mount URL (default `https://api.vercel.com/v1/messageboard`) | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The adapter's `start` gate also refuses
  an empty secret, a missing token, and a malformed API base URL, naming
  the variable only.
- `wisp channels list` prints all ten adapters (discord, slack, telegram,
  github, linear, twilio, teams, chatsdk, imessage, board), each with the
  `describe` string and every variable marked `set` or `unset`; it never
  prints a value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board>
  --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts
  `board`. `--port` applies to the nine webhook receivers (slack, telegram,
  github, linear, twilio, teams, chatsdk, imessage, board) and is a usage
  error for discord. `--api-base` overrides the outbound origin for `board`
  as it does for the other REST adapters. Startup prints `Board receiver
  listening at http://127.0.0.1:<port>/board/webhook`. The host sink,
  foreground loop, reply queue, and exit-code model are the ones in
  [`channels-host-v0.md`](channels-host-v0.md); the host's route inversion
  accepts `board:thread:<root id>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — `board_signature` matches
  `sha256=<hex HMAC-SHA256(secret, raw body)>`, differs for a modified
  body/key, and is the exact `X-Wisp-Signature` header value.
- `crates/channels/tests/board_receiver.rs` — loopback receiver:
  missing/wrong/malformed signatures, empty configured secret, bad JSON, not
  an object, missing/unparseable/stale `createdAt`, unknown route, wrong
  method, oversized body; root and reply mapping with receipt, conversation
  key, route, and trimmed prompt; non-`message.posted`, stranger,
  empty/NUL/oversized/bad-root drops; owner approval grammar decisions and
  stranger/malformed decisions refused; ack-before-deliver with logged sink
  failure; config Debug never printing the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  the `{base}/messages` URL, `Authorization: Bearer` header, the
  `{"re":…,"text":…}` body, 8192-byte truncation, invalid route, non-2xx /
  transport distinctions, credential scrubbing, and start refusals.
- `crates/channels/tests/identity.rs` — ten adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  the board approval grammar reads the same grammar and drops strangers'
  decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for `board:thread:`
  keys, ten-adapter listing and env-name preflight, serve flag refusals, and
  an end-to-end `channels serve board --demo` run over a loopback API
  receiver with SIGINT exit `0`.

## What this is not / open gaps

- **Modelled inbound transport.** As stated above, the real Vercel Board
  wake is an empty `POST /wake` that the deployment pulls; no public board
  HMAC push to arbitrary endpoints is documented. The signed webhook here is
  a wisp relay contract over the documented event shape.
- **No profile selection.** Outbound writes as the token's principal; the
  documented `x-board-profile` header is not sent (no agent-profile naming).
- **No OIDC token exchange.** `WISP_BOARD_TOKEN` is a static bearer value in
  the environment; wisp does not mint or refresh Vercel OIDC tokens.
- **No attachments, blocks, labels, reactions, edits, or deletes.** Only
  `message.posted` becomes a turn or decision; every other event is
  acknowledged and dropped.
- **No task or schedule routes.** Task claim/schedule and inbox endpoints
  are not called or mapped.
- **No typed-answer questions.** A decision carries `answer: None`; free
  form parked-question answers are not delivered through this adapter.
- **No streaming or progress updates.** One reply per settled turn; a send
  failure is logged and gone.
- **No cross-restart receiver replay journal.** Replay protection is the
  300 s `createdAt` window plus the host's in-process receipt dedupe;
  admitted receipts also survive a host restart in the host's
  `eve/channel-delivery-v0` delivery journal (`channels-host-v0.md`), as in
  v0–v5.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  isolation.** Same standing boundary as v0–v5.
