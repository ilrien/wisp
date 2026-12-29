# Channels v2 — Linear and Twilio SMS adapters over the v0 seam

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md) and
[`channels-v1.md`](channels-v1.md) with the fifth and sixth adapters in
`crates/channels`: a Linear webhook receiver (issue comment mentions) and
a Twilio SMS webhook receiver (owner SMS turns). The seam, the
conversation-key/session-id identity function, the receipt token shape,
and the `wisp-approve:<qid>` / `wisp-deny:<qid>` approval grammar are
unchanged; the host changes needed for these two adapters are recorded in
[`channels-host-v0.md`](channels-host-v0.md). Linear demonstrates an
HMAC-SHA256 signed GraphQL platform with an issue/team scope and a
comment-reply HITL path; Twilio demonstrates the only legacy HMAC-SHA1
signature in the batch (`X-Twilio-Signature`, SHA-1 added in-crate and
pinned to RFC 2202 / NIST vectors), a form-encoded inbound body, an
owner-phone gate, and a form-encoded outbound Messages API call.

## Honesty bounds

- **Ambient user authority.** A Linear comment or Twilio SMS becomes a
  turn in a local session, and that turn's tools run as the operator's
  own OS user with the operator's authority — the same boundary as
  `wisp exec` and the v0/v1 adapters. The adapters add a transport and an
  address map, no isolation, no per-user confinement, no tenancy, and no
  credential vault.
- **One operator per adapter.** Each adapter has the same owner gate as
  Discord, Slack, Telegram, and GitHub: an event whose author does not
  equal the configured owner variable (Linear user id; Twilio E.164
  phone number) is dropped before it becomes a turn or a decision. A
  multi-user deployment is a different service boundary
  (`docs/design/web-hosted-boundary-v0.md`) and is not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret
  value; a diagnostic never carries a presented secret, signature, or
  token. The Linear API key is sent only in the `Authorization` header;
  the Twilio auth token is used as the HMAC-SHA1 key and as the Basic
  auth password and appears only in the `Authorization` header. Neither
  is logged, and error strings returned to the host are scrubbed of both
  the Twilio auth token and account SID.
- **Loopback-only receivers.** Both receivers own a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to Linear or Twilio is the operator's tunnel or reverse proxy;
  v2 adds no TLS, no request logging, no rate limiting beyond the
  size/signature/replay/replay-cache bounds below, and no ingress
  allowlist by source address.
- **No live provider calls in tests.** Both adapters are exercised against
  a loopback HTTP receiver on `127.0.0.1` with fixed clocks and fixture
  sinks, and outbound sends go through the recording `HttpTransport`
  fixture or the host's real transport to a loopback receiver. Nothing in
  the gate suite reaches Linear, Twilio, or any other internet host. Live
  smoke stays opt-in (`WISP_LIVE_TEST`) and is not part of these gates.
- **Neither platform is a button platform.** Linear has no interactive
  components; its HITL path is a mentioned comment carrying the approval
  grammar. Twilio SMS has no components either; its HITL path is an SMS
  whose entire body is the approval grammar. No approval prompts or cards
  are posted to either platform.
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the conversation keys, receipts, approval grammar,
  and session ids here are wisp's. Linear Agent Sessions, native
  progress/questions, and eve's Linear SDK integration are not shipped.

## Shared seam extension

`channels::address::Adapter` gains two variants and keeps the same
mapping function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `linear` or `twilio` (in addition to `discord`, `slack`,
  `telegram`, and `github`).
- `<scope>` is `channel` for Linear issue conversations and `dm` for
  Twilio SMS conversations.
- `<id>` is the platform conversation id. The same identifier syntax
  applies (non-empty printable ASCII minus quote and backslash, at most
  128 bytes for the key); an id that fails the syntax or would make the
  key longer than 128 bytes refuses the event rather than being escaped.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt:

- Linear: `linear:<X-Linear-Delivery>` (the delivery UUID header; the
  body `webhookId` is not used because it identifies the webhook, not
  the delivery)
- Twilio: `twilio:<MessageSid>` (the inbound SMS `MessageSid` form
  parameter)

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same
`qid` rules (1–64 bytes of printable ASCII, no whitespace or colon). A
`qid` is always the session's park id, never a platform token, message
id, or delivery id.

**Mention stripping.** Linear reuses `channels::mention::strip_at_mention`
exactly as GitHub does: ASCII case-insensitive `@<username>` token
matching with a token boundary on both sides, replaced with a space,
trimmed, and reported whether removed. Linear bounds the raw comment body
at 8192 bytes, refuses NUL bytes, and requires a non-empty prompt after
stripping. Twilio SMS is a direct owner message: it does not require or
strip a mention; the trimmed body is the prompt, bounded at 8192 bytes
with NUL refused.

## Linear adapter

`channels::linear` is a loopback HTTP receiver plus an outbound GraphQL
`commentCreate` sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /linear/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Signature.** Every request must carry `Linear-Signature`, the
  hex-encoded HMAC-SHA256 of the raw request body keyed by the webhook
  signing secret, as documented at
  `https://linear.app/developers/webhooks` ("Securing Webhooks"). There
  is no `sha256=` prefix; the header is exactly 64 lowercase hex
  characters. The hash is computed over the exact raw body bytes before
  JSON parsing, and the comparison is length-checked and byte-wise
  accumulate-or (`sign::signatures_match`), never an early-exit string
  compare. A missing header is `401` (`missing_signature`); a wrong header
  or an empty configured secret is `401` (`bad_signature`). There is no
  unsigned fallback. `sign::linear_signature` is pinned in crate tests.
- **Event header.** `Linear-Event` is required on every delivery
  (`400 missing_event`). Linear documents entity types such as `Comment`
  and `Issue`. Any event whose header is not `Comment` is acknowledged
  `200` and ignored; a `Comment` delivery whose body `type` is not
  `"Comment"` is also ignored.
- **Delivery header.** A mapped `Comment` create must carry
  `Linear-Delivery` (Linear's delivery UUID); missing or empty is
  `400 missing_delivery`. Its value is the receipt's event id.
- **Replay window.** A mapped `Comment` create must carry an integer
  `webhookTimestamp` in the body — Linear documents it as the Unix
  timestamp in milliseconds when the webhook was sent. It is inside the
  signed body, so it is authentic. The timestamp must be within **60
  seconds** (60,000 ms) of the receiver's injected clock, matching
  Linear's documented recommendation (`Math.abs(Date.now() -
  webhookTimestamp) > 60 * 1000` rejects). Outside the window is `401`
  (`stale_event`); a mapped event with a missing or non-integer
  `webhookTimestamp` is `400` (`bad_payload`). The separate
  `Linear-Timestamp` header Linear sends is not covered by the signature
  and is not consulted. There is no cross-restart delivery journal; the
  in-process receipt dedupe of the host still applies.
- **Size bounds.** Same loopback reader as v1: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Event mapping

Only `Linear-Event: Comment`, body `type == "Comment"`, and
`action == "create"` are mapped; `update`, `remove`, and every other
entity type are acknowledged `200` and ignored. A mapped comment becomes
a `ChannelTurn` (or a `ChannelDecision` for the approval grammar below)
only when every gate holds:

| Gate | Drop condition |
|---|---|
| Mention is configured | bot username variable is empty (a mention cannot be recognized) |
| Action and type | `action != "create"` or `type != "Comment"` (acknowledged 200, ignored earlier) |
| Author is the owner | comment author id (`data.userId` or `data.user.id`) is missing, differs between the two forms, or does not equal the owner id |
| Actor is the owner | `actor` is present and non-null, and either its `id` does not equal the owner id or its `type` (when present) is not `user` (an Integration or OAuth-client actor is not the owner) |
| No bot/external author | `data.botActor` or `data.externalUser` is present and non-null, or the comment user's `name`/`displayName` equals the configured bot username (ASCII case-insensitive; self-filter) |
| Text is a prompt | no `body`, no `@<bot username>` mention, empty after stripping, NUL byte, or raw body over 8192 bytes |
| Issue identity | `data.issue.identifier` missing or not `<TEAM>-<positive number>`, team key not plain `[A-Za-z0-9_]{1,32}`, issue UUID missing/invalid (must be `data.issueId`, or `data.issue.id`, and agree when both are present), or `data.issue.team.key` disagrees with the identifier's team prefix |

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner comment mention on an issue | `linear:channel:<TEAM>/<issue-uuid>` | `<TEAM>/<issue-uuid>` | the mention is an explicit address, and the issue/team pair scopes the conversation |

The prompt is the comment body with `@<bot username>` removed and
trimmed. The receipt is `linear:<Linear-Delivery>`. Linear's current
`CommentWebhookPayload` carries `data.issue.identifier` and
`data.issue.team`; a payload that carries only `issueId` and no
identifier is dropped rather than guessed (recorded in the gaps). The
`<TEAM>/<issue-uuid>` id is both the conversation key's id and the reply
route: the team keeps sessions from different teams visually distinct,
and the UUID is the issue id the GraphQL `commentCreate` mutation takes.
A mention is always required, so the adapter's own outbound comments
(which carry no mention) do not loop back into a new turn, and the
self-filter drops an owner comment whose user name is the bot username.

### Approval path (comment reply, not buttons)

Linear webhooks carry no button component. If the stripped, trimmed
comment text is exactly `wisp-approve:<qid>` or `wisp-deny:<qid>` with a
valid qid, the same gates above having passed (owner, actor, mention,
freshness, delivery id, issue identity), the event becomes a
`ChannelDecision` instead of a turn:

```
@<bot username> wisp-approve:<qid>   -> ChannelDecision { allow: true }
@<bot username> wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

The decision addresses the same issue session, carries the delivery UUID
as its receipt, and has `answer: None`. The host still refuses a `qid`
that does not name a park in that session's outbox, so a stale or forged
comment cannot consent to a later question. Comment text that is not the
grammar is an ordinary prompt.

### Inbound answer, acknowledgement, and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed non-`Comment` event, non-`create` action, or dropped author/actor/bot/stranger/unmentioned comment | `200 {"ok":true}`, dropped |
| Missing signature header | `401 missing_signature` |
| Wrong signature header or empty configured secret | `401 bad_signature` |
| Stale or future `webhookTimestamp` outside the 60 s window | `401 stale_event` |
| Missing event header / missing delivery header / malformed JSON / mapped event without an integer `webhookTimestamp` | `400 missing_event` / `400 missing_delivery` / `400 bad_json` / `400 bad_payload` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`linear turn dropped: …` / `linear decision dropped: …`) and never
changes the response. No queue, retry, or spool.

### Outbound

`deliver` posts one GraphQL mutation through the injected transport to
`POST {api_base}/graphql` (default API base `https://api.linear.app`)
with JSON body:

```json
{
  "query": "mutation CommentCreate($input: CommentCreateInput!) { commentCreate(input: $input) { success comment { id } } }",
  "variables": { "input": { "issueId": "<issue-uuid>", "body": "<reply text>" } }
}
```

- `Authorization: <api key>` uses Linear's documented personal API key
  form: a bare header with **no** `Bearer` prefix. OAuth access tokens,
  app tokens, and sign-in flows are not supported; the configured env
  variable must hold a personal API key.
- The route `<TEAM>/<issue-uuid>` is validated before any send: a plain
  team key, exactly one `/`, and a UUID-shaped issue id; anything else is
  refused with a bounded error naming no issue. The mutation uses the
  UUID, not the human identifier.
- A non-2xx status, a JSON GraphQL `errors` array that is non-empty, a
  `data.commentCreate.success` of `false`, and a transport failure are
  distinct errors. There is no retry, no attachment, no threaded reply
  (`parentId` is not sent: replies are new top-level issue comments), and
  no polling of the created comment. The API key appears only in the
  `Authorization` header and is never logged or echoed; a transport error
  returned to the host is scrubbed of the key.

## Twilio SMS adapter

`channels::twilio` is a loopback HTTP receiver plus an outbound Messages
API sender behind the same injected `HttpTransport`. The transport trait
gains `post_form` beside `post_json` so the form-encoded Twilio request
is carried by the host's real transport without a new crate.

### Inbound route and signature verification

- **Route.** `POST /twilio/webhook` (a request query string is accepted
  on the path; the configured webhook URL remains the signature base).
  Unknown paths answer `404` (`unknown_route`), other methods answer
  `405` (`method_not_allowed`).
- **Content type.** Twilio SMS webhooks are
  `application/x-www-form-urlencoded`. The media type (before any `;`
  parameters, case-insensitive) must match; a JSON or other body is `400`
  (`bad_content_type`). JSON webhooks with a `bodySHA256` query parameter
  are not supported (recorded in the gaps).
- **Form decoding.** The body is decoded as
  `application/x-www-form-urlencoded` (`+` is a space; `%XX` is decoded;
  UTF-8 required). Malformed percent escapes, non-UTF-8, or duplicate
  parameter names are `400` (`bad_form`). Every received parameter is
  kept for signature verification, not a hardcoded list — Twilio
  documents that parameter sets can grow without notice.
- **Signature.** Every request must carry `X-Twilio-Signature`, the
  Base64-encoded HMAC-SHA1 (keyed by the account auth token) of the
  canonical string:

  ```
  <configured webhook URL> + for each parameter sorted by name (Unix
  byte-wise case-sensitive), <name><value>
  ```

  This is Twilio's documented `X-Twilio-Signature` scheme for
  `application/x-www-form-urlencoded` webhooks. The configured URL is the
  exact URL Twilio is set to call (`WISP_TWILIO_WEBHOOK_URL`), including
  scheme, host, path, and any query string; it is never reconstructed
  from headers, so a proxy must preserve the public URL in configuration.
  `sign::twilio_signature` reproduces Twilio's documented example
  (`12345` / `https://example.com/myapp.php?foo=1&bar=2` →
  `L/OH5YylLD5NRKLltdqwSvS0BnU=`) in crate tests. The comparison is
  length-checked and byte-wise accumulate-or (`sign::signatures_match`).
  A missing header is `401` (`missing_signature`); a wrong signature or
  an empty configured auth token is `401` (`bad_signature`).
- **Shared keys not supported.** Twilio's newer shared-key signatures
  (`X-Twilio-Webhooks-Signature-Settings: key=…,algorithm=HMAC_SHA256`)
  are not implemented; only the account auth token HMAC-SHA1 scheme is.
  Twilio's documented requirement to ingest all three parameter types
  reduces here to form parameters plus the URL's own query string;
  `bodySHA256` JSON bodies are out of scope.
- **Replay protection.** Twilio's SMS webhook carries no event timestamp
  parameter and no request timestamp header, and its signature has no
  time component, so there is no time-based replay window to check. The
  receiver keeps a bounded in-process seen-`MessageSid` cache (1024
  entries, FIFO eviction): the first valid mapped event for a receipt is
  delivered, and a replay of the same signed request with the same
  `MessageSid` is acknowledged `200` and dropped before the sink. The host
  also deduplicates receipts in process and across restarts through its
  `eve/channel-delivery-v0` receipt journal (`channels-host-v0.md`),
  covering started and steered turns; a captured signed SMS with a new
  `MessageSid` replayed after a restart can still run again.
- **Size bounds.** Same loopback reader: 16 KiB head cap, 256 KiB body
  cap, `413 payload_too_large` for an oversized declared length, 5 second
  read/write timeout.

### Form mapping

A signed form becomes a `ChannelTurn` (or a `ChannelDecision` for the
approval keyword below) only when every gate holds:

| Gate | Drop condition |
|---|---|
| SMS identity | `MessageSid` missing or unusable as a receipt (`twilio:<MessageSid>`) |
| Sender is the owner | `From` missing, not E.164, or not equal to the configured owner phone |
| Recipient is a number | `To` missing or not E.164 |
| Text is a prompt | `Body` missing, empty/whitespace-only after trimming, NUL byte, or raw body over 8192 bytes |
| Replay | the same `MessageSid` receipt was already delivered within the in-process 1024-entry cache |

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner SMS to a Twilio number | `twilio:dm:<from>.<to>` | `<from>.<to>` | an SMS is a direct conversation; the from/to pair scopes it |

`<from>` and `<to>` are the E.164 numbers Twilio sent (`From` is the
owner, `To` is the Twilio number that received the message). Both are
validated as `+` followed by 7–15 digits with a non-zero leading digit.
The prompt is the trimmed `Body`. `MessagingServiceSid` is accepted
(optional, and included in the signature base like every other received
parameter) but is not part of the conversation id or the reply route.
The receipt is `twilio:<MessageSid>`. Status-callback-shaped requests
without `Body`/`From`/`To`/`MessageSid` are signed valid requests that
drop with `200`.

### Approval path (SMS reply keyword)

An SMS has no buttons. If the trimmed message body is exactly
`wisp-approve:<qid>` or `wisp-deny:<qid>` with a valid qid, the owner and
from/to gates having passed, the event becomes a `ChannelDecision`
instead of a turn:

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

The decision addresses the same DM session, carries
`twilio:<MessageSid>` as its receipt, and has `answer: None`. The host
still refuses a `qid` not parked in that session's outbox. Message text
that is not the grammar is an ordinary prompt (including malformed
grammar such as `wisp-approve:not a qid`).

### Inbound answer, acknowledgement, and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed duplicate `MessageSid` or dropped non-owner/unusable SMS | `200 {"ok":true}`, dropped |
| Missing signature header | `401 missing_signature` |
| Wrong signature header or empty configured auth token | `401 bad_signature` |
| Wrong content type | `400 bad_content_type` |
| Malformed form body, duplicate parameters, non-UTF-8 | `400 bad_form` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`twilio turn dropped: …` / `twilio decision dropped: …`) and never
changes the response. No queue, retry, or spool.

### Outbound

`deliver` posts one form-encoded request through `HttpTransport::post_form`
to
`POST {api_base}/2010-04-01/Accounts/{AccountSid}/Messages.json`
(default API base `https://api.twilio.com`), with form body
`To=<owner from>&From=<twilio to>&Body=<reply text>` (percent-encoded;
`+` is `%2B`, spaces are `+`) and headers:

- `Authorization: Basic base64(<AccountSid>:<AuthToken>)` (Twilio's
  documented HTTP Basic auth for the Messages API; the account SID and
  auth token come from their env variables)
- `Content-Type: application/x-www-form-urlencoded` (set by the
  transport's `post_form`, not an adapter-supplied header)

The route `<from>.<to>` is validated before any send: exactly one `.`
and both sides E.164 (the owner recipient and the Twilio sender), and the
configured account SID must be `AC` followed by 32 hex digits. Anything
else is refused with a bounded error naming no number. `Body` is bounded
to 1600 characters with the host's `\n…[truncated]` marker, because the
Messages API documents a 1600-character body cap; the prompt the host
received was already bounded at 8192 bytes. Twilio answers `201 Created`
on success, so any 2xx status is accepted; a non-2xx status and a
transport failure are distinct errors. There is no retry, no MMS/media,
no status-callback tracking, and no Messaging Service selection on send:
the reply's `From` is the inbound message's `To` number, which Twilio
accepts as a specific sender belonging to the account. Error strings
returned to the host are scrubbed of the auth token and account SID.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| linear | `WISP_LINEAR_WEBHOOK_SECRET` | `Linear-Signature` HMAC-SHA256 secret | yes |
| linear | `WISP_LINEAR_API_KEY` | GraphQL `Authorization: <key>` personal API key | yes |
| linear | `WISP_LINEAR_OWNER_ID` | owner Linear user id | yes |
| linear | `WISP_LINEAR_BOT_USERNAME` | bot username for `@<username>` mention gating/stripping and self-filter | no |
| twilio | `WISP_TWILIO_AUTH_TOKEN` | `X-Twilio-Signature` HMAC-SHA1 key and Basic auth password | yes |
| twilio | `WISP_TWILIO_ACCOUNT_SID` | Messages API account SID (URL path and Basic auth user) | yes |
| twilio | `WISP_TWILIO_OWNER_PHONE` | owner E.164 `From` phone number | yes |
| twilio | `WISP_TWILIO_WEBHOOK_URL` | exact Twilio-configured webhook URL used as the signature base | yes |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The Twilio adapter additionally
  refuses to start if the owner phone is not E.164, the account SID is
  not an `AC` SID, or the webhook URL is not an absolute `http://` /
  `https://` URL; the Linear adapter refuses a malformed configured
  secret/owner/bot username only through the same non-empty preflight
  (invalid values simply drop every event).
- The optional Linear bot username is read the same way. With it unset,
  no comment has a detectable mention and every comment is dropped; its
  absence is not a failure to start.
- `wisp channels list` prints all seven adapters (discord, slack,
  telegram, github, linear, twilio, teams), each with the `describe`
  string and every variable marked `set` or `unset`; it never prints a
  value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams> --dir <channels-dir>
  [--api-base <url>] [--port <port>] [--demo]` accepts the two new names.
  `--port` applies to the six webhook receivers (slack, telegram,
  github, linear, twilio, teams) and is a usage error for discord. `--api-base`
  defaults to `https://api.linear.app` for linear and
  `https://api.twilio.com` for twilio. Startup prints
  `Linear receiver listening at http://127.0.0.1:<port>/linear/webhook`
  and
  `Twilio receiver listening at http://127.0.0.1:<port>/twilio/webhook`.
  The host sink, foreground loop, reply queue, and exit-code model are
  the ones in [`channels-host-v0.md`](channels-host-v0.md); the host's
  route inversion accepts `linear:channel:<TEAM>/<issue-uuid>` and
  `twilio:dm:<from>.<to>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — SHA-1 against NIST vectors
  (empty, `abc`, the 448-bit two-block message, padding boundaries),
  HMAC-SHA1 against all seven RFC 2202 cases, Base64 vectors, the Twilio
  `X-Twilio-Signature` documented example, and `linear_signature` equal
  to lowercase hex HMAC-SHA256 of the raw body.
- `crates/channels/src/http.rs` unit tests — form encoding/decoding
  round-trips (`+` spaces, `%XX`, UTF-8, malformed escapes) beside the
  existing URL/response/header contracts.
- `crates/channels/tests/linear_receiver.rs` — loopback receiver: missing
  and wrong signatures, bad JSON, missing event/delivery headers,
  unknown route, wrong method, oversized body; issue comment mention
  mapped to the `<TEAM>/<uuid>` session with receipt and prompt
  stripping; non-`Comment` events and non-`create` actions ignored;
  owner/actor/bot/self/stranger/unmentioned drops; missing identifier or
  UUID drops; stale and missing `webhookTimestamp`; comment-reply
  approval decisions; ack-before-deliver with logged sink failure; config
  Debug never printing the secret.
- `crates/channels/tests/twilio_receiver.rs` — loopback receiver: form
  content-type and signature gating (missing, wrong, extra-parameter
  sensitivity), bad form and duplicate parameters, unknown route, wrong
  method, oversized body; owner SMS from/to mapping with trimmed prompt,
  receipt, and conversation key; `MessagingServiceSid` accepted;
  stranger/invalid-number/empty-body/NUL/oversized drops; replayed
  signed `MessageSid` dropped once; SMS approval keyword decisions;
  ack-before-deliver with logged sink failure; config Debug never
  printing the auth token.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  Linear's `/graphql` URL, bare `Authorization` key header, mutation
  query, `variables.input.issueId`/`body`, GraphQL error and
  `success:false` refusals, and invalid routes; Twilio's
  `/2010-04-01/Accounts/<sid>/Messages.json` URL, Basic auth header,
  form content type and `To`/`From`/`Body` encoding, 1600-character
  truncation, invalid routes, non-2xx/transport distinctions, and
  credential scrubbing; start refusals for both adapters.
- `crates/channels/tests/identity.rs` — seven adapters derive the same
  key/session-id/receipt shape for structurally corresponding events,
  and Linear comment mentions and Twilio SMS approval keywords read the
  same grammar and drop strangers' decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, `channel_http.rs`,
  and `crates/cli/tests/channels.rs` — host route inversion for the new
  keys, seven-adapter listing and env-name preflight, serve flag refusals,
  `post_form` through the real transport to a loopback receiver, and
  end-to-end `channels serve linear|twilio --demo` runs over loopback
  mock APIs with SIGINT exit `0`.

## What this is not / open gaps

- **No Linear Agent Sessions or GraphQL reads.** No progress updates,
  native questions/responses, issue fetching, or user lookup. A payload
  that lacks `data.issue.identifier` (older/simplified deliveries) is
  dropped; the adapter never calls the Linear API to fill it in.
- **No Linear edits, deletes, reactions, or threads.** Only
  `Comment` `create` is mapped; `parentId` is ignored and replies are
  top-level comments. Issue create/update, labels, projects, cycles, and
  OAuth/App sign-in flows are not handled.
- **No Linear attachments/media.** Comment bodies are treated as text
  only; quoted text and diff-like markup are not interpreted.
- **No Twilio MMS, media, voice, or status callbacks.** Media-only SMS
  with an empty `Body` is dropped; `MediaUrl`, `NumMedia`, call webhooks,
  and delivery-status callbacks are not mapped or tracked.
- **No Twilio JSON `bodySHA256` webhooks, shared-key
  `X-Twilio-Webhooks-Signature-Settings`, or Messaging Service send.**
  Only account-auth-token HMAC-SHA1 over form parameters is verified;
  replies send `From` as the inbound `To` number with `To` as the owner
  number. WhatsApp/channel addresses, alphanumeric senders, short codes,
  and non-E.164 identities are refused by the E.164 gate.
- **No time-based Twilio replay window.** The SMS webhook has no
  timestamp; the receiver's replay suppression is the bounded in-process
  `MessageSid` cache, not a cross-restart journal. Receipts the host has
  admitted are deduplicated across host restarts by its
  `eve/channel-delivery-v0` delivery journal (`channels-host-v0.md`).
- **No delivery queue, retry, backoff, or stream.** One reply per settled
  turn; a send failure is logged and gone. Inbound receipts survive a host
  restart in the host's `eve/channel-delivery-v0` journal
  (`channels-host-v0.md`), at-most-once within its cap and budget window;
  there is no outbound queue or spool and no cross-restart replay journal
  in the receiver.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  hosting.** The listeners bind `127.0.0.1`; exposing them is the
  operator's tunnel/proxy, and the one owner gate is the whole trust
  model. No hosted deployment boundary ships here.
- **No live smoke in gates.** Linear/Twilio credentials, webhooks, and
  tunnels are not exercised by the offline gate suite; `WISP_LIVE_TEST`
  remains the opt-in boundary for any live round trip.
- **Remaining batch adapters.** Microsoft Teams shipped in
  [`channels-v3.md`](channels-v3.md); the Chat-SDK seam remains future
  work. v2 adds only Linear and Twilio SMS.
