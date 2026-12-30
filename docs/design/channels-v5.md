# Channels v5 — iMessage adapter over the v0 seam (Linq webhook)

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md), [`channels-v1.md`](channels-v1.md),
[`channels-v2.md`](channels-v2.md), [`channels-v3.md`](channels-v3.md), and
[`channels-v4.md`](channels-v4.md) with the ninth adapter in
`crates/channels`: an **iMessage webhook receiver** for one documented
iMessage API provider (Linq). It verifies the provider's Standard Webhooks
signature over the raw body, maps owner `message.received` webhooks onto the
shared turn/decision contract, and posts plain-text replies to the
provider's v3 chat message endpoint. The seam, the
conversation-key/session-id identity function, the receipt token shape, and
the `wisp-approve:<qid>` / `wisp-deny:<qid>` approval grammar are unchanged.

The provider contract this adapter models was read from Linq's public
documentation on 2026-12-30:

- Webhooks guide — headers, `whsec_` signing secret, Standard Webhooks
  signed content and verification steps, 5-minute replay rejection, retry
  behavior:
  <https://docs.linqapp.com/channel/imessage/guides/webhooks/>.
- Webhook event reference — the `message.received` envelope and the
  `2026-02-03` `MessageEventV2` payload (`id`, `chat.id`, `chat.is_group`,
  `direction`, `sender_handle`, `parts`):
  <https://docs.linqapp.com/channel/imessage/api/resources/webhooks/>.
- Sending Messages guide — `POST /v3/chats/{chatId}/messages`, bearer auth,
  body is a `message` object with a `parts` array, text `value` max 10,000
  characters:
  <https://docs.linqapp.com/channel/imessage/guides/messaging/sending-messages/>.
- Send Message API reference — endpoint path, `Authorization: Bearer`
  (`LINQ_API_KEY`), `chatId` path parameter, `TextPart` shape:
  <https://docs.linqapp.com/channel/imessage/api/resources/chats/subresources/messages/methods/send/>.

Linq also sends deprecated `X-Webhook-*` headers and a legacy
`X-Webhook-Signature` scheme. This adapter verifies **only** the recommended
Standard Webhooks headers documented in the guide above; the legacy headers
are not accepted as a fallback.

## Honesty bounds

- **Ambient user authority.** An iMessage message becomes a turn in a local
  session, and that turn's tools run as the operator's own OS user with the
  operator's authority — the same boundary as `wisp exec` and the v0–v4
  adapters. The adapter adds a transport and an address map, no isolation,
  no per-user confinement, no tenancy, and no credential vault.
- **One operator per adapter.** The owner gate compares the webhook's
  `data.sender_handle.handle` against the configured owner handle variable
  (`WISP_IMESSAGE_OWNER_HANDLE`). Any other sender — including another
  participant in a group chat the owner is in — is dropped before it
  becomes a turn or a decision. Anyone who can reach the webhook URL and
  hold the signing secret and matches that handle is the single configured
  owner; a multi-user or multi-tenant deployment is a different service
  boundary (`docs/design/web-hosted-boundary-v0.md`) and is not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret value;
  a diagnostic never carries a presented secret, signature, or token. The
  API token is sent only in the outbound `Authorization` header and is
  scrubbed from any transport error string returned to the host.
- **Loopback-only receiver.** The receiver owns a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to Linq on another host is the operator's tunnel or reverse
  proxy; v5 adds no TLS, no request logging, no rate limiting beyond the
  size/signature/replay bounds below, and no ingress allowlist by source
  address.
- **No vendor SDK, no hosted relay.** The adapter speaks the documented
  HTTP shapes above with the crate's own JSON/HTTP plumbing. There is no
  Linq SDK package dependency, no OAuth/sign-in flow, no webhook
  subscription provisioning call, and no live provider call in tests. The
  offline gate suite drives a loopback HTTP receiver on `127.0.0.1` with
  fixed clocks and fixture sinks; outbound sends go through the recording
  `HttpTransport` fixture or the host's real transport to a loopback
  receiver. Creating the Linq webhook subscription and phone line is the
  operator's out-of-band setup step.
- **Text only.** The prompt is the concatenation of the inbound `text`
  parts. Media, link, app-clip, sticker, and reaction parts are ignored and
  never downloaded, reposted, or stored. There is no attachment, button,
  card, or interactive component; the HITL path is the same approval
  grammar as the other adapters — an owner message whose trimmed text is
  exactly `wisp-approve:<qid>` or `wisp-deny:<qid>` becomes a
  `ChannelDecision`.
- **Not shipped in this slice.** Tapbacks/reactions, attachments/media,
  typing indicators, read receipts, message edits/deletes, polls,
  location sharing, contact cards, group creation/management/renaming,
  delivery-status events, and sending effects or decorations. Events other
  than `message.received` (including `message.sent`, `message.delivered`,
  `message.read`, reaction and typing events) are acknowledged `200` and
  dropped.
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the conversation keys, receipts, approval grammar,
  and session ids here are wisp's.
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

- `<channel>` is `imessage` (in addition to `discord`, `slack`,
  `telegram`, `github`, `linear`, `twilio`, `teams`, and `chatsdk`).
- `<scope>` is `dm` or `channel`, from the webhook's `data.chat.is_group`
  boolean (`true` is `channel`; `false` or absent is `dm`).
- `<id>` is the webhook's `data.chat.id` string (a chat id, UUID in the
  documented `2026-02-03` payload). The same identifier syntax applies
  (non-empty printable ASCII minus quote and backslash, at most 128 bytes
  for the key); an id that fails the syntax or would make the key longer
  than 128 bytes refuses the event rather than being escaped.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt: `imessage:<id>` from the webhook's `data.id` message id. A
missing, empty, or unusable id drops the event.

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same
`qid` rules (1–64 bytes of printable ASCII, no whitespace or colon). A
`qid` is always the session's park id, never a platform token or message
id.

## iMessage adapter

`channels::imessage` is a loopback HTTP receiver plus an outbound JSON POST
sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /imessage/webhook`. Linq webhook subscriptions append a
  version query string (`?version=2026-02-03`); the receiver matches the
  path and ignores the query string, so the documented versioned
  subscription URL works unchanged. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Payload version.** The receiver models the `2026-02-03`
  `MessageEventV2` shape. The operator must configure the subscription URL
  with `?version=2026-02-03`; a `2025-01-01` payload carries no `data.chat`
  object and is acknowledged `200` and dropped.
- **Signature.** Every request must carry the Standard Webhooks headers
  documented by Linq:

  | Header | Meaning |
  |---|---|
  | `webhook-id` | unique event id; part of the signed content |
  | `webhook-timestamp` | Unix seconds when the webhook was sent |
  | `webhook-signature` | one or more space-separated `v1,<base64>` signatures |

  The signed content is the exact bytes
  `"{webhook-id}.{webhook-timestamp}.{raw body}"` — the body bytes before
  any JSON parse. The key is the configured signing secret
  (`WISP_IMESSAGE_WEBHOOK_SECRET`) with its `whsec_` prefix stripped and
  the remainder Base64-decoded. The expected value is
  `Base64(HMAC-SHA256(key, signed content))`. A header with multiple
  signatures is accepted when any `v1,` entry matches; entries with any
  other version prefix are ignored. Comparison is length-checked and
  byte-wise accumulate-or (`sign::signatures_match`), never an early-exit
  string compare. `sign::imessage_signature` reproduces this construction
  and is pinned in crate tests.

  A missing or empty `webhook-signature` header is `401`
  (`missing_signature`). A missing, empty, or nonsensical `webhook-id`
  (anything but printable ASCII without whitespace, at most 128 bytes) or
  a missing or non-numeric `webhook-timestamp` is `400` (`bad_payload`).
  A wrong signature, a malformed header list, an empty configured secret,
  or a configured secret that is not valid `whsec_` Base64 is `401`
  (`bad_signature`). There is no unsigned fallback.
- **Replay window.** The `webhook-timestamp` value must fall within **300
  seconds** of the receiver's injected clock (Linq's guide: reject
  webhooks more than 5 minutes old); outside the window is `401`
  (`stale_event`). There is no cross-restart delivery journal at the
  receiver; the in-process receipt dedupe and the host's
  `eve/channel-delivery-v0` journal still apply.
- **Envelope.** A signed body is one JSON object in the documented
  `2026-02-03` shape:

  ```json
  {
    "api_version": "v2",
    "created_at": "2026-05-21T15:30:00-06:00",
    "event_id": "9dabceb9-9194-4dc6-beda-892573f377b4",
    "event_type": "message.received",
    "data": {
      "id": "27799380-7d2f-4f0a-9a10-3c7f1b3c9a20",
      "direction": "inbound",
      "chat": {
        "id": "32432477-2d2f-4f0a-9a10-3c7f1b3c9a20",
        "is_group": false,
        "owner_handle": {"id": "124", "handle": "+15559876543", "is_me": true}
      },
      "sender_handle": {"id": "123", "handle": "+15551234567", "is_me": false},
      "parts": [{"type": "text", "value": "hello"}],
      "sent_at": "2026-05-21T15:30:00-06:00"
    }
  }
  ```

  | Member | Required | Meaning |
  |---|---|---|
  | `event_type` | yes | only `message.received` becomes a turn or decision |
  | `data.id` | yes | message id; becomes the receipt `imessage:<id>` |
  | `data.direction` | yes | must be `inbound`; `outbound` echoes are dropped |
  | `data.chat.id` | yes | chat id; becomes the key id and the reply route |
  | `data.chat.is_group` | no | boolean; `true` is `channel` scope, `false`/absent is `dm` |
  | `data.sender_handle.handle` | yes | sender handle (phone or email); must equal the configured owner handle |
  | `data.parts` | yes | array of message parts; only `{"type":"text","value":"…"}` parts contribute |

  A signed body that is not a JSON object (or not JSON at all) is `400`
  (`bad_json`). Mapping failures below are acknowledged `200` and dropped.
- **Size bounds.** Same loopback reader as v0–v4: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Envelope mapping

A signed `message.received` envelope becomes a `ChannelTurn` (or a
`ChannelDecision` for the approval grammar below) only when every gate
holds:

| Gate | Drop condition |
|---|---|
| Event kind | `event_type` missing or not `message.received` |
| Direction | `data.direction` missing or not `inbound` |
| Message identity | `data.id` missing, empty, or unusable as a receipt (`imessage:<id>`) |
| Author is the owner | `data.sender_handle.handle` missing or not equal to the configured owner handle |
| Conversation | `data.chat.id` missing or unusable as a key id |
| Scope | `data.chat.is_group` present and not a boolean |
| Text is a prompt | no `text` part, a NUL byte, raw text over 8192 bytes, empty after trimming, or over 8192 bytes after trimming |

Text parts are joined in order with a single `\n` between them; any part
whose `type` is not `text`, or whose `value` is not a string, is ignored.
A message with no usable text part (media-only, zero-retention) drops. The
prompt is the trimmed joined text.

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner inbound message, `chat.is_group` false/absent | `imessage:dm:<chat id>` | `<chat id>` | a direct chat is addressed to the bot by construction |
| Owner inbound message, `chat.is_group` true | `imessage:channel:<chat id>` | `<chat id>` | the chat id scopes the group conversation |

There is no mention grammar: the owner gate already narrows the event to
the configured owner, and a message in a group is a turn when the owner
sent it. The receipt is `imessage:<data.id>`.

### Approval path

If the trimmed text is exactly `wisp-approve:<qid>` or
`wisp-deny:<qid>` with a valid qid, every gate above having passed (owner,
conversation, scope, text, freshness, id), the event becomes a
`ChannelDecision` instead of a turn.

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

Message text that is not the grammar is an ordinary prompt (including
malformed grammar such as `wisp-approve:not a qid`). The decision
addresses the same conversation session, carries `imessage:<id>` as its
receipt, and has `answer: None`. The host still refuses a `qid` that does
not name a park in that session's outbox, so a stale or forged message
cannot consent to a later question.

### Inbound acknowledgement and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed dropped event / stranger / empty / NUL / oversized / non-text-only / non-`message.received` / outbound | `200 {"ok":true}`, dropped |
| Missing or empty `webhook-signature` header | `401 missing_signature` |
| Wrong signature, malformed prefixes, empty or bad configured secret | `401 bad_signature` |
| Stale or future `webhook-timestamp` outside the 300 s window | `401 stale_event` |
| Malformed JSON / missing or invalid `webhook-id` or `webhook-timestamp` | `400 bad_json` / `400 bad_payload` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`imessage turn dropped: …` / `imessage decision dropped: …`) and never
changes the response. No queue, retry, or spool.

### Outbound

`deliver` posts one JSON reply through the injected transport to the
provider's send-to-existing-chat endpoint:

```
POST {base}/v3/chats/{chat id}/messages
Authorization: Bearer <WISP_IMESSAGE_API_KEY>
Content-Type: application/json

{"message":{"parts":[{"type":"text","value":"<reply text>"}]}}
```

- `base` is `WISP_IMESSAGE_API_BASE` when set and non-empty, otherwise the
  documented default `https://api.linqapp.com/api/partner`; the host's
  `--api-base` flag overrides both for fixtures and proxies. The value must
  be an absolute `http://` or `https://` URL with no whitespace, query, or
  fragment.
- The route is the inbound `data.chat.id` and is validated before any send
  with the same identifier syntax as a key id (no whitespace, quote,
  backslash, slash, query, or fragment delimiter); anything else is refused
  with a bounded error naming no id.
- The reply text is bounded to 8192 bytes on a character boundary with the
  host's `\n…[truncated]` marker (inside the provider's 10,000-character
  text-part limit). A non-2xx status and a transport failure are distinct
  errors; there is no retry, no attachment, and no reference to the inbound
  message. Error strings returned to the host are scrubbed of the token.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| imessage | `WISP_IMESSAGE_WEBHOOK_SECRET` | Standard Webhooks signing secret (`whsec_` + Base64) | yes |
| imessage | `WISP_IMESSAGE_OWNER_HANDLE` | owner handle compared to `data.sender_handle.handle` | yes |
| imessage | `WISP_IMESSAGE_API_KEY` | bearer token on outbound send requests | yes |
| imessage | `WISP_IMESSAGE_API_BASE` | optional outbound API origin (default `https://api.linqapp.com/api/partner`) | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The adapter's `start` gate also
  refuses a `WISP_IMESSAGE_WEBHOOK_SECRET` that is not valid `whsec_`
  Base64 (or empty), a missing API token, and a malformed API base URL,
  naming the variable only.
- `wisp channels list` prints all nine adapters (discord, slack, telegram,
  github, linear, twilio, teams, chatsdk, imessage), each with the
  `describe` string and every variable marked `set` or `unset`; it never
  prints a value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage> --dir
  <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts
  `imessage`. `--port` applies to the eight webhook receivers (slack,
  telegram, github, linear, twilio, teams, chatsdk, imessage) and is a
  usage error for discord. `--api-base` overrides the outbound origin for
  `imessage` as it does for the other REST adapters. Startup prints
  `iMessage receiver listening at http://127.0.0.1:<port>/imessage/webhook`.
  The host sink, foreground loop, reply queue, and exit-code model are
  the ones in [`channels-host-v0.md`](channels-host-v0.md); the host's
  route inversion accepts `imessage:dm:<chat id>` and
  `imessage:channel:<chat id>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — `imessage_signature` matches
  `Base64(HMAC-SHA256(Base64-decode(secret minus whsec_), id.timestamp.body))`,
  differs for a modified body/header/key, and rejects a malformed secret.
- `crates/channels/tests/imessage_receiver.rs` — loopback receiver:
  missing/wrong/malformed signatures, bad configured secret, bad JSON,
  missing/invalid headers, stale timestamp, unknown route, wrong method,
  oversized body, query-string subscription URL; DM and group mapping with
  receipt, conversation key, and trimmed prompt; non-`message.received`,
  outbound, stranger, empty/NUL/oversized/media-only drops; owner approval
  grammar decisions and stranger/malformed decisions refused;
  ack-before-deliver with logged sink failure; config Debug never printing
  the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  the `{base}/v3/chats/{id}/messages` URL, `Authorization: Bearer` header,
  the `{"message":{"parts":[{"type":"text","value":…}]}}` body, 8192-byte
  truncation, invalid route, non-2xx/transport distinctions, credential
  scrubbing, and start refusals.
- `crates/channels/tests/identity.rs` — nine adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  the iMessage approval grammar reads the same grammar and drops
  strangers' decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for the iMessage
  keys, nine-adapter listing and env-name preflight, serve flag refusals,
  and an end-to-end `channels serve imessage --demo` run over a loopback
  API receiver with SIGINT exit `0`.

## What this is not / open gaps

- **One provider shape.** The adapter models Linq's documented webhook
  and v3 send endpoint. A different iMessage API provider (Photon, a
  self-hosted bridge) is not supported without a new adapter contract.
- **No legacy header verification.** Only the Standard Webhooks headers
  are verified; the deprecated `X-Webhook-*` header scheme is refused when
  the Standard Webhooks headers are absent.
- **No attachments or media.** Media, link, app-clip, and sticker parts
  are ignored; there is no upload, download, or media proxy.
- **No tapbacks, reactions, typing, read receipts, edits, or recall.** Only
  `message.received` becomes a turn or decision; every other webhook event
  is acknowledged and dropped.
- **No group management.** Group chats are addressed by their chat id and
  their scope; creating, renaming, adding, or removing participants is not
  exposed.
- **No typed-answer questions.** A decision carries `answer: None`; free
  form parked-question answers are not delivered through this adapter.
- **No streaming or progress updates.** One reply per settled turn; a send
  failure is logged and gone.
- **No cross-restart receiver replay journal.** Replay protection is the
  300 s `webhook-timestamp` window plus the host's in-process receipt
  dedupe; admitted receipts also survive a host restart in the host's
  `eve/channel-delivery-v0` delivery journal (`channels-host-v0.md`), as in
  v0–v4.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  hosting.** The listener binds `127.0.0.1`; exposing it is the operator's
  tunnel or proxy, and the one owner gate plus the signing secret is the
  whole trust model. No hosted deployment boundary ships here.
- **No live smoke in gates.** No external messaging service is exercised
  by the offline gate suite; everything runs against loopback fixtures.
