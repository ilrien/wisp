# Channels v3 — Microsoft Teams webhook adapter over the v0 seam

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md), [`channels-v1.md`](channels-v1.md),
and [`channels-v2.md`](channels-v2.md) with the seventh adapter in
`crates/channels`: a Microsoft Teams webhook receiver (Bot Framework
activity JSON, Teams outgoing-webhook HMAC authentication) and a Bot
Framework connector reply sender. The seam, the conversation-key/session-id
identity function, the receipt token shape, and the `wisp-approve:<qid>` /
`wisp-deny:<qid>` approval grammar are unchanged; the host changes needed
for this adapter are recorded in
[`channels-host-v0.md`](channels-host-v0.md).

Microsoft Teams demonstrates a different inbound signature from the
earlier six: the `Authorization: HMAC <base64>` header over the raw body
keyed by the Base64-decoded security token an outgoing webhook is
registered with, an activity-shaped payload with a conversation type
(`personal` / `channel` / `groupChat`), a display-name `<at>…</at>`
mention grammar in channels, and an outbound Bot Framework connector
activity POST.

## Honesty bounds

- **Ambient user authority.** A Teams message becomes a turn in a local
  session, and that turn's tools run as the operator's own OS user with
  the operator's authority — the same boundary as `wisp exec` and the
  v0/v1/v2 adapters. The adapter adds a transport and an address map, no
  isolation, no per-user confinement, no tenancy, and no credential vault.
- **One operator per adapter.** The adapter has the same owner gate as the
  earlier six: an activity whose author does not equal the configured
  owner variable (`WISP_TEAMS_OWNER_ID`) is dropped before it becomes a
  turn or a decision. A multi-user or multi-tenant deployment is a
  different service boundary (`docs/design/web-hosted-boundary-v0.md`) and
  is not implemented; a single configured tenant's `/me`-scoped single
  operator is the whole trust model.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret
  value; a diagnostic never carries a presented secret, signature, or
  token. The security token is only the HMAC key; the Bot Framework token
  is sent only in the outbound `Authorization` header and is scrubbed from
  any transport error string returned to the host.
- **Loopback-only receiver.** The receiver owns a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to Teams is the operator's tunnel or reverse proxy; v3 adds no
  TLS, no request logging, no rate limiting beyond the size/signature/
  replay bounds below, and no ingress allowlist by source address.
- **No live provider calls in tests.** The adapter is exercised against a
  loopback HTTP receiver on `127.0.0.1` with fixed clocks and fixture
  sinks, and outbound sends go through the recording `HttpTransport`
  fixture or the host's real transport to a loopback receiver. Nothing in
  the gate suite reaches Teams, the Bot Framework, Microsoft identity, or
  any other internet host. Live smoke stays opt-in (`WISP_LIVE_TEST`) and
  is not part of these gates.
- **No Bot Framework JWT validation.** A bot-framework-style Teams
  message endpoint is authenticated by a short-lived bearer JWT signed by
  Microsoft's identity platform, verified against JWKS metadata fetched
  from the Bot Framework authentication endpoint (`login.microsoftonline.com`
  / Bot Framework JWKS), with issuer, audience (the bot's app id), and
  expiry checks. That validation needs a metadata key fetch and a live
  trust anchor and is **not shipped**. What ships is the Teams
  *outgoing-webhook* authentication: the `Authorization: HMAC <base64>`
  HMAC-SHA256 signature over the raw body keyed by the outbound webhook's
  Base64 security token. A deployment that points the Bot Framework
  channel at this receiver without an outgoing-webhook security token gets
  `401` on every request; JWT acceptance is not a fallback.
- **Neither a button platform nor a card poster here.** The receiver
  accepts the approval grammar as a reply message (see below). Adaptive
  Card `Action.Submit` invokes are acknowledged `200` and ignored: the
  adapter posts plain text replies, never Adaptive Cards, so it never
  prints buttons it cannot receive. A `message` activity carrying an
  Adaptive Card submit `value` is treated as an ordinary message whose
  `text` is the prompt (or dropped when empty); the `value` object is not
  read as consent.
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the conversation keys, receipts, approval grammar,
  and session ids here are wisp's. No Teams SDK, no Bot Framework sign-in
  or OAuth flow, no `signin` activities are shipped.

## Shared seam extension

`channels::address::Adapter` gains one variant and keeps the same
mapping function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `teams` (in addition to `discord`, `slack`, `telegram`,
  `github`, `linear`, and `twilio`).
- `<scope>` is `dm` for a Teams personal (1:1) conversation and `channel`
  for a Teams channel or group chat conversation.
- `<id>` is the Teams conversation id (`conversation.id`). The same
  identifier syntax applies (non-empty printable ASCII minus quote and
  backslash, at most 128 bytes for the key); an id that fails the syntax
  or would make the key longer than 128 bytes refuses the event rather
  than being escaped.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt: `teams:<activity id>` from the activity JSON's `id` member. A
missing, empty, or unusable activity id drops the event.

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same
`qid` rules (1–64 bytes of printable ASCII, no whitespace or colon). A
`qid` is always the session's park id, never a platform token, message
id, or activity id.

**Mention stripping.** Teams channel messages address the bot with a
display-name mention rendered as `<at>Bot Name</at>` (and some clients
send a plain `@Bot Name`). The adapter strips either token (ASCII
case-insensitive, removed with a space and trimmed, and reports whether
it was removed). Personal conversations are addressed to the bot by
construction and do not require a mention; a mention that is present is
still stripped. The raw text is bounded at 8192 bytes, NUL bytes are
refused, and the prompt after stripping must be non-empty.

## Teams adapter

`channels::teams` is a loopback HTTP receiver plus an outbound Bot
Framework connector sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /teams/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Signature.** Every request must carry an `Authorization` header whose
  scheme is `HMAC` (case-insensitive) followed by one space and a
  Base64-encoded HMAC-SHA256 digest of the raw request body. The MAC key
  is the Base64-**decoded** security token Teams issued when the outgoing
  webhook was registered
  (`WISP_TEAMS_SECRET`), not the Base64 text itself. The canonical input
  is the exact raw request body bytes, before any JSON parse. The
  comparison is length-checked and byte-wise accumulate-or over the
  presented Base64 string against the recomputed Base64 encoding
  (`sign::signatures_match`), never an early-exit string compare.
  `sign::teams_signature` reproduces this construction and is pinned in
  crate tests. A missing header is `401` (`missing_signature`); a wrong
  header, a malformed scheme, an empty configured secret, or a configured
  secret that is not valid Base64 is `401` (`bad_signature`). There is no
  unsigned fallback and no JWT path.
- **Activity type.** A signed body is one Bot Framework activity JSON
  object. Its `type` must be `"message"` to be mapped; any other type
  (`conversationUpdate`, `invoke`, `typing`, `messageReaction`, …) is
  acknowledged `200` and ignored.
- **Replay window.** A mapped message must carry a string `timestamp` in
  RFC 3339 UTC form (`YYYY-MM-DDTHH:MM:SSZ`, optional fractional seconds;
  parsed by `sign::parse_rfc3339_utc`). The timestamp is inside the signed
  body, so it is authentic. It must fall within **300 seconds** of the
  receiver's injected clock; outside the window is `401` (`stale_event`).
  A mapped message with a missing or unparseable `timestamp` is `400`
  (`bad_payload`). There is no cross-restart delivery journal; the
  in-process receipt dedupe of the host still applies.
- **Size bounds.** Same loopback reader as v0–v2: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Activity mapping

A signed `message` activity becomes a `ChannelTurn` (or a
`ChannelDecision` for the approval grammar below) only when every gate
holds:

| Gate | Drop condition |
|---|---|
| Activity identity | `id` missing, empty, or unusable as a receipt (`teams:<id>`) |
| Author is the owner | `from.aadObjectId` (when present and non-empty) else `from.id` is missing or does not equal the configured owner id |
| Not a self echo | `from.id` equals `recipient.id` (when both are present) |
| Conversation kind | `conversation.conversationType` is not `personal`, `channel`, or `groupChat`, or `conversation.id` is missing or unusable as a key id |
| Mention is configured | a channel/groupChat message when the bot name variable is empty (a mention cannot be recognized) |
| Text is a prompt | no `text`, NUL byte, raw text over 8192 bytes, empty after stripping and trimming, or over 8192 bytes after stripping |
| Addressed in a shared conversation | `conversationType` is `channel` or `groupChat` and the text carries no `<at>Bot Name</at>` or `@Bot Name` mention |

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner personal message | `teams:dm:<conversation id>` | `<conversation id>` | a 1:1 conversation is addressed to the bot by construction |
| Owner mention in a channel or group chat | `teams:channel:<conversation id>` | `<conversation id>` | the display-name mention is an explicit address, and the conversation id scopes it |

The prompt is the activity `text` with the bot mention removed and
trimmed. The receipt is `teams:<activity id>`. `tenant`, `team`,
`channel`, and `recipient` members are accepted but are not part of the
conversation id or the reply route; the conversation id alone scopes the
session, matching the one-operator trust model.

### Approval path (reply keyword, not Adaptive Cards)

Teams supports Adaptive Cards, but this adapter posts plain text replies
and does not print cards, so its HITL path is the same reply keyword as
Linear and Twilio. If the stripped, trimmed message text is exactly
`wisp-approve:<qid>` or `wisp-deny:<qid>` with a valid qid, every gate
above having passed (owner, self-echo, conversation, mention/scope,
freshness, activity id), the event becomes a `ChannelDecision` instead of
a turn:

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

In a shared channel the keyword still needs the bot mention to be
addressed (`<at>Wisp</at> wisp-approve:<qid>`); in a personal
conversation the bare keyword is enough. The decision addresses the same
conversation session, carries `teams:<activity id>` as its receipt, and
has `answer: None`. The host still refuses a `qid` that does not name a
park in that session's outbox, so a stale or forged message cannot
consent to a later question. Message text that is not the grammar is an
ordinary prompt (including malformed grammar such as
`wisp-approve:not a qid`).

### Inbound answer, acknowledgement, and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed non-`message` activity or dropped stranger/self/empty/unmentioned activity | `200 {"ok":true}`, dropped |
| Missing `Authorization` header | `401 missing_signature` |
| Wrong signature, malformed scheme, empty or non-Base64 configured secret | `401 bad_signature` |
| Stale or future `timestamp` outside the 300 s window | `401 stale_event` |
| Malformed JSON / mapped message without a parseable `timestamp` | `400 bad_json` / `400 bad_payload` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`teams turn dropped: …` / `teams decision dropped: …`) and never changes
the response. No queue, retry, or spool.

### Outbound

`deliver` posts one Bot Framework connector activity through the injected
transport to
`POST {api_base}/v3/conversations/{conversation id}/activities`
(default API base `https://smba.trafficmanager.net/teams`) with JSON
body:

```json
{ "type": "message", "text": "<reply text>" }
```

and header `Authorization: Bearer <token>` (the token from
`WISP_TEAMS_TOKEN`; the Bot Framework connector's bearer token, not the
outgoing-webhook security token). The route is the conversation id and is
validated before any send with the same identifier syntax as a key id;
anything else is refused with a bounded error naming no id. The reply text
is bounded to 8192 bytes on a character boundary with the host's
`\n…[truncated]` marker. A non-2xx status and a transport failure are
distinct errors; there is no retry, no attachment, no Adaptive Card, and
no reference to the inbound activity (`replyToId` is not sent). Error
strings returned to the host are scrubbed of the token.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| teams | `WISP_TEAMS_SECRET` | Base64 outgoing-webhook security token used as the HMAC-SHA256 key | yes |
| teams | `WISP_TEAMS_TOKEN` | Bot Framework connector bearer token for outbound activities | yes |
| teams | `WISP_TEAMS_OWNER_ID` | owner Entra object id (`from.aadObjectId`) or Teams user id (`from.id`) | yes |
| teams | `WISP_TEAMS_BOT_NAME` | bot display name for `<at>…</at>` / `@…` mention gating and stripping and self-filter | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The Teams adapter accepts whatever
  non-empty secret/owner values are configured (a non-Base64 secret
  simply drops every signed request with `401 bad_signature`), matching
  Linear's non-empty preflight.
- The optional bot display name is read the same way. With it unset,
  personal-chat turns still work but every channel or group-chat message
  is dropped because no mention can be recognized; its absence is not a
  failure to start.
- `wisp channels list` prints all seven adapters (discord, slack,
  telegram, github, linear, twilio, teams), each with the `describe`
  string and every variable marked `set` or `unset`; it never prints a
  value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams> --dir
  <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts
  `teams`. `--port` applies to the six webhook receivers (slack, telegram,
  github, linear, twilio, teams) and is a usage error for discord.
  `--api-base` defaults to `https://smba.trafficmanager.net/teams` for
  teams. Startup prints
  `Teams receiver listening at http://127.0.0.1:<port>/teams/webhook`.
  The host sink, foreground loop, reply queue, and exit-code model are
  the ones in [`channels-host-v0.md`](channels-host-v0.md); the host's
  route inversion accepts `teams:dm:<conversation id>` and
  `teams:channel:<conversation id>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — Base64 decode vectors
  (RFC 4648, padding, malformed forms) and `teams_signature` matching the
  `HMAC <base64(HMAC-SHA256(base64_decode(token), body))>` construction
  over the raw body.
- `crates/channels/tests/teams_receiver.rs` — loopback receiver: missing
  and wrong signatures, malformed scheme, non-Base64 configured secret,
  bad JSON, missing activity id, missing/unparseable and stale timestamps,
  unknown route, wrong method, oversized body; personal and channel
  activity mapping with mention stripping, receipt, and conversation
  key; mention required in channels and `<at>…</at>`/`@…` forms; stranger,
  self-echo, non-owner `from.id`, empty/NUL/oversized prompt, and
  non-`message` activity drops; owner reply-keyword approval decisions
  and stranger decisions refused; ack-before-deliver with logged sink
  failure; config Debug never printing the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  the Bot Framework connector
  `POST /v3/conversations/<id>/activities` URL, `Authorization: Bearer`
  header, JSON activity body, 8192-byte truncation, invalid route,
  non-2xx/transport distinctions, and credential scrubbing; start
  refusals.
- `crates/channels/tests/identity.rs` — seven adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  the Teams approval keyword reads the same grammar and drops strangers'
  decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for the Teams
  keys, seven-adapter listing and env-name preflight, serve flag
  refusals, and an end-to-end `channels serve teams --demo` run over the
  loopback mock connector with SIGINT exit `0`.

## What this is not / open gaps

- **No Bot Framework JWT validation or metadata key fetch.** Only the
  outgoing-webhook HMAC-SHA256 header is verified. A Bot Framework
  channel registration, an Azure Bot resource, an app id/password, and
  Microsoft identity JWKS verification are out of scope; a receiver
  exposed directly to the Bot Framework without an outgoing-webhook
  security token refuses every request.
- **No Adaptive Cards or buttons.** No card JSON is posted and no
  `Action.Submit` invoke is parsed as a decision; HITL is the reply
  keyword. `signin` activities, OAuth cards, and card refreshes are not
  handled.
- **No proactive or threaded context.** Every reply is a new activity in
  the conversation with no `replyToId`, no message update/edit, no
  reaction, no attachment, and no mention of the original author.
- **No teams/channel directory, tenant allowlist, or multi-tenant
  host.** The owner gate compares one configured id; `tenant`, `team`,
  and `channel` members are not validated or scoped, and there is no
  per-tenant key or route.
- **No attachments or media.** Activity attachments and `textFormat:
  markdown` are not interpreted beyond the raw `text` string; media-only
  messages with an empty `text` are dropped.
- **No streaming, typing, or progress updates.** One reply per settled
  turn; a send failure is logged and gone.
- **No cross-restart receiver replay journal.** Replay protection is the
  300 s activity `timestamp` window plus the host's in-process receipt
  dedupe; admitted receipts also survive a host restart in the host's
  `eve/channel-delivery-v0` delivery journal (`channels-host-v0.md`), as in
  v0/v1/v2.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  hosting.** The listener binds `127.0.0.1`; exposing it is the operator's
  tunnel/proxy, and the one owner gate is the whole trust model. No
  hosted deployment boundary ships here.
- **No live smoke in gates.** Teams credentials, outgoing webhooks,
  connectors, and tunnels are not exercised by the offline gate suite;
  `WISP_LIVE_TEST` remains the opt-in boundary for any live round trip.
