# Channels v4 — generic Chat SDK webhook adapter over the v0 seam

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md), [`channels-v1.md`](channels-v1.md),
[`channels-v2.md`](channels-v2.md), and [`channels-v3.md`](channels-v3.md)
with the eighth adapter in `crates/channels`: a **generic Chat SDK webhook
receiver** that a custom chat client can speak without any external vendor
account. It is a documented JSON envelope authenticated with a shared
secret over the raw body, and an outbound JSON POST to a configured reply
URL. The seam, the conversation-key/session-id identity function, the
receipt token shape, and the `wisp-approve:<qid>` / `wisp-deny:<qid>`
approval grammar are unchanged; the host changes needed for this adapter
are recorded in
[`channels-host-v0.md`](channels-host-v0.md).

The Chat SDK adapter is the catch-all: it exists so a custom chat client
(an internal web console, a bridge to a homegrown messenger, a test
harness) can speak the same typed channel seam as Discord, Slack,
Telegram, GitHub, Linear, Twilio, and Teams, with nothing but an HTTP
POST, an HMAC-SHA256 signature, and a JSON envelope. It is a wire contract
of wisp's own design, not a vendor adapter: there is no SDK, no vendor
API, no bot token, and no external account.

## Honesty bounds

- **Ambient user authority.** A Chat SDK message becomes a turn in a
  local session, and that turn's tools run as the operator's own OS user
  with the operator's authority — the same boundary as `wisp exec` and the
  v0–v3 adapters. The adapter adds a transport and an address map, no
  isolation, no per-user confinement, no tenancy, and no credential vault.
- **One operator per adapter.** The adapter has the same owner gate as the
  earlier seven: an envelope whose `author` does not equal the configured
  owner variable (`WISP_CHATSDK_OWNER_ID`) is dropped before it becomes a
  turn or a decision. Anyone who can reach the webhook URL and hold the
  shared secret is the single configured owner; a multi-user or
  multi-tenant deployment is a different service boundary
  (`docs/design/web-hosted-boundary-v0.md`) and is not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret
  value; a diagnostic never carries a presented secret, signature, or
  token. The reply token is sent only in the outbound `Authorization`
  header and is scrubbed from any transport error string returned to the
  host.
- **Loopback-only receiver.** The receiver owns a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to a chat client on another host is the operator's tunnel or
  reverse proxy; v4 adds no TLS, no request logging, no rate limiting
  beyond the size/signature/replay bounds below, and no ingress allowlist
  by source address.
- **No vendor SDK, no vendor account.** This adapter speaks only the
  envelope below. There is no Chat SDK package dependency, no vendor
  OAuth/sign-in flow, no bot registration, no hosted relay, and no live
  provider call in tests. The offline gate suite drives a loopback HTTP
  receiver on `127.0.0.1` with fixed clocks and fixture sinks; outbound
  sends go through the recording `HttpTransport` fixture or the host's
  real transport to a loopback receiver.
- **No attachments, no buttons beyond the approval grammar.** The
  envelope carries text only. There is no file, image, or media member;
  there is no button, card, or interactive component. The HITL path is the
  same approval grammar as the other adapters: an owner envelope whose
  text is exactly `wisp-approve:<qid>` or `wisp-deny:<qid>` (or a
  `"kind": "decision"` envelope carrying that same grammar) becomes a
  `ChannelDecision`. The adapter posts plain text replies only, so it
  never prints buttons it cannot receive.
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the conversation keys, receipts, approval grammar,
  and session ids here are wisp's.
- **One decision per request.** The receiver does not stream, edit, react
  to, or recall messages; it acknowledges each request once and maps it to
  at most one turn or one decision.

## Shared seam extension

`channels::address::Adapter` gains one variant and keeps the same
mapping function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `chatsdk` (in addition to `discord`, `slack`, `telegram`,
  `github`, `linear`, `twilio`, and `teams`).
- `<scope>` is `dm` or `channel`, from the envelope's optional `scope`.
- `<id>` is the envelope's `conversation` string. The same identifier
  syntax applies (non-empty printable ASCII minus quote and backslash, at
  most 128 bytes for the key); an id that fails the syntax or would make
  the key longer than 128 bytes refuses the event rather than being
  escaped.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt: `chatsdk:<id>` from the envelope's `id` member. A missing, empty,
or unusable id drops the event.

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same
`qid` rules (1–64 bytes of printable ASCII, no whitespace or colon). A
`qid` is always the session's park id, never a platform token or message
id.

## Chat SDK adapter

`channels::chatsdk` is a loopback HTTP receiver plus an outbound JSON POST
sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /chatsdk/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Signature.** Every request must carry an `X-Wisp-Signature` header of
  the exact form `sha256=<lowercase hex HMAC-SHA256>` over the raw request
  body, keyed by the shared secret in `WISP_CHATSDK_SECRET`. The canonical
  input is the exact raw request body bytes, before any JSON parse. The
  comparison is length-checked and byte-wise accumulate-or
  (`sign::signatures_match`), never an early-exit string compare.
  `sign::chatsdk_signature` reproduces this construction and is pinned in
  crate tests. A missing or empty header is `401` (`missing_signature`); a
  wrong signature, a malformed prefix, an empty configured secret, or a
  bad configured secret is `401` (`bad_signature`). There is no unsigned
  fallback.
- **Envelope.** A signed body is one JSON object:

  ```json
  {
    "id": "msg-42",
    "conversation": "room-1",
    "scope": "channel",
    "author": "owner-1",
    "kind": "message",
    "text": "hello",
    "timestamp": "2023-11-14T22:13:20Z"
  }
  ```

  | Member | Required | Meaning |
  |---|---|---|
  | `id` | yes | message id; becomes the receipt `chatsdk:<id>` |
  | `conversation` | yes | conversation id; becomes the key id and the reply route |
  | `scope` | no | `dm` (the default when omitted) or `channel` |
  | `author` | yes | author id; must equal the configured owner id |
  | `kind` | no | `message` (the default when omitted) or `decision` |
  | `text` | yes | message text; the prompt or the approval grammar |
  | `timestamp` | yes | RFC 3339 UTC `YYYY-MM-DDTHH:MM:SSZ` (optional fractional seconds) |

  A signed body that is not a JSON object (or not JSON at all) is `400`
  (`bad_json`). A required string member that is missing or not a string
  is `400` (`bad_payload`) for `timestamp`, and a 200 drop for the
  mapping members (the event cannot become a turn or a decision).
- **Replay window.** The `timestamp` member is inside the signed body, so
  it is authentic. It must fall within **300 seconds** of the receiver's
  injected clock; outside the window is `401` (`stale_event`). A missing or
  unparseable `timestamp` is `400` (`bad_payload`). There is no
  cross-restart delivery journal at the receiver; the in-process receipt
  dedupe and the host's `eve/channel-delivery-v0` journal still apply.
- **Size bounds.** Same loopback reader as v0–v3: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Envelope mapping

A signed envelope becomes a `ChannelTurn` (or a `ChannelDecision` for the
approval grammar below) only when every gate holds:

| Gate | Drop condition |
|---|---|
| Message identity | `id` missing, empty, or unusable as a receipt (`chatsdk:<id>`) |
| Author is the owner | `author` missing or not equal to the configured owner id |
| Conversation | `conversation` missing or unusable as a key id |
| Scope | `scope` present and neither `dm` nor `channel` |
| Kind | `kind` present and neither `message` nor `decision` |
| Text is a prompt | `text` missing, carries a NUL byte, raw text over 8192 bytes, empty after trimming, or over 8192 bytes after trimming |
| Timestamp | missing or unparseable (`400 bad_payload`), or outside the 300 s window (`401 stale_event`) |

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner message, `scope` omitted or `dm` | `chatsdk:dm:<conversation>` | `<conversation>` | a direct conversation is addressed to the bot by construction |
| Owner message, `scope: "channel"` | `chatsdk:channel:<conversation>` | `<conversation>` | the conversation id scopes the shared room |

The prompt is the trimmed `text`. There is no mention grammar: the
envelope itself is the address, in every scope. The receipt is
`chatsdk:<id>`.

### Approval path

If `kind` is `message` (or omitted) and the trimmed `text` is exactly
`wisp-approve:<qid>` or `wisp-deny:<qid>` with a valid qid, every gate
above having passed (owner, conversation, scope, text, freshness, id),
the event becomes a `ChannelDecision` instead of a turn. If `kind` is
`decision`, the trimmed `text` must be that same grammar; a valid grammar
becomes a `ChannelDecision`, and anything else is acknowledged `200` and
dropped (never a prompt). Message text that is not the grammar is an
ordinary prompt (including malformed grammar such as
`wisp-approve:not a qid`).

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

The decision addresses the same conversation session, carries
`chatsdk:<id>` as its receipt, and has `answer: None`. The host still
refuses a `qid` that does not name a park in that session's outbox, so a
stale or forged message cannot consent to a later question.

### Inbound acknowledgement and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed dropped stranger / empty / NUL / oversized / unknown kind / unknown scope / non-grammar decision | `200 {"ok":true}`, dropped |
| Missing or empty `X-Wisp-Signature` header | `401 missing_signature` |
| Wrong signature, malformed prefix, empty or bad configured secret | `401 bad_signature` |
| Stale or future `timestamp` outside the 300 s window | `401 stale_event` |
| Malformed JSON / mapped message without a parseable `timestamp` | `400 bad_json` / `400 bad_payload` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`chatsdk turn dropped: …` / `chatsdk decision dropped: …`) and never
changes the response. No queue, retry, or spool.

### Outbound

`deliver` posts one JSON reply through the injected transport to the
configured reply URL (`WISP_CHATSDK_REPLY_URL`, an absolute `http://` or
`https://` URL with no whitespace, query, or fragment) with body:

```json
{ "conversation": "<route>", "text": "<reply text>" }
```

and `Content-Type: application/json`. When `WISP_CHATSDK_REPLY_TOKEN` is
set and non-empty, the request carries `Authorization: Bearer <token>`;
when it is unset, no `Authorization` header is sent. The route is the
conversation id and is validated before any send with the same identifier
syntax as a key id (no whitespace, quote, backslash, slash, query, or
fragment delimiter); anything else is refused with a bounded error naming
no id. The reply text is bounded to 8192 bytes on a character boundary
with the host's `\n…[truncated]` marker. A non-2xx status and a transport
failure are distinct errors; there is no retry, no attachment, and no
reference to the inbound message. Error strings returned to the host are
scrubbed of the token.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| chatsdk | `WISP_CHATSDK_SECRET` | HMAC-SHA256 shared secret over the raw request body | yes |
| chatsdk | `WISP_CHATSDK_OWNER_ID` | owner author id compared to the envelope's `author` | yes |
| chatsdk | `WISP_CHATSDK_REPLY_URL` | absolute `http://` or `https://` URL outbound replies POST to | yes |
| chatsdk | `WISP_CHATSDK_REPLY_TOKEN` | optional bearer token on outbound replies (omitted when unset) | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The adapter accepts whatever
  non-empty secret/owner values are configured, matching Teams' non-empty
  preflight; each signed request is verified against the configured
  secret at request time.
- `wisp channels list` prints all eight adapters (discord, slack,
  telegram, github, linear, twilio, teams, chatsdk), each with the
  `describe` string and every variable marked `set` or `unset`; it never
  prints a value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams|chatsdk> --dir
  <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts
  `chatsdk`. `--port` applies to the seven webhook receivers (slack,
  telegram, github, linear, twilio, teams, chatsdk) and is a usage error
  for discord. `--api-base` does not apply to chatsdk: the reply URL is
  configured by `WISP_CHATSDK_REPLY_URL` and passing `--api-base` with
  `chatsdk` is a usage error. Startup prints
  `Chat SDK receiver listening at http://127.0.0.1:<port>/chatsdk/webhook`.
  The host sink, foreground loop, reply queue, and exit-code model are
  the ones in [`channels-host-v0.md`](channels-host-v0.md); the host's
  route inversion accepts `chatsdk:dm:<conversation id>` and
  `chatsdk:channel:<conversation id>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — `chatsdk_signature` matches
  `sha256=<lowercase hex HMAC-SHA256(secret, raw body)>` and differs from a
  signature over a modified body.
- `crates/channels/tests/chatsdk_receiver.rs` — loopback receiver: missing
  and wrong signatures, malformed prefix, bad JSON, missing/unparseable
  and stale timestamps, unknown route, wrong method, oversized body;
  dm/channel envelope mapping with receipt, conversation key, and trimmed
  prompt; unknown scope/kind drops, stranger, empty/NUL/oversized prompt
  drops; owner approval grammar decisions (keyword and `kind: decision`)
  and stranger/malformed decisions refused; ack-before-deliver with
  logged sink failure; config Debug never printing the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  the reply URL, `Authorization: Bearer` header when the token is set and
  no header when it is unset, the `{conversation, text}` JSON body,
  8192-byte truncation, invalid route, non-2xx/transport distinctions,
  and credential scrubbing; start refusals.
- `crates/channels/tests/identity.rs` — eight adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  the Chat SDK approval grammar reads the same grammar and drops
  strangers' decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for the Chat SDK
  keys, eight-adapter listing and env-name preflight, serve flag refusals,
  and an end-to-end `channels serve chatsdk --demo` run over the loopback
  reply receiver with SIGINT exit `0`.

## What this is not / open gaps

- **No vendor SDK or hosted relay.** The contract is wisp's JSON envelope;
  no vendor SDK, bot registration, webhook subscription API, or OAuth
  flow ships. A client either speaks the envelope directly or is not
  supported.
- **No attachments or media.** The envelope carries text only; there is
  no attachment member, upload, download, or media proxy.
- **No buttons, cards, or interactive components.** The HITL path is the
  approval grammar; there is no button payload beyond
  `wisp-approve:<qid>` / `wisp-deny:<qid>`.
- **No typed-answer questions.** A decision carries `answer: None`; free
  form parked-question answers are not delivered through this adapter.
- **No streaming, typing, edits, or progress updates.** One reply per
  settled turn; a send failure is logged and gone.
- **No cross-restart receiver replay journal.** Replay protection is the
  300 s envelope `timestamp` window plus the host's in-process receipt
  dedupe; admitted receipts also survive a host restart in the host's
  `eve/channel-delivery-v0` delivery journal (`channels-host-v0.md`), as in
  v0–v3.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  hosting.** The listener binds `127.0.0.1`; exposing it is the operator's
  tunnel or proxy, and the one owner gate plus the shared secret is the
  whole trust model. No hosted deployment boundary ships here.
- **No live smoke in gates.** No external chat service is exercised by the
  offline gate suite; everything runs against loopback fixtures.
