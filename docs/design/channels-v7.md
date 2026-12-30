# Channels v7 — Recall meeting adapter over the v0 seam

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md), [`channels-v1.md`](channels-v1.md),
[`channels-v2.md`](channels-v2.md), [`channels-v3.md`](channels-v3.md),
[`channels-v4.md`](channels-v4.md), [`channels-v5.md`](channels-v5.md), and
[`channels-v6.md`](channels-v6.md) with the eleventh adapter in
`crates/channels`: a **Recall.ai meeting webhook receiver and chat-message
sender**. It verifies Recall's documented workspace verification secret
(`webhook-id`, `webhook-timestamp`, `webhook-signature` — the Standard
Webhooks construction shared with `channels-v5.md`) over the raw body,
maps the owner's finalized `transcript.data` utterances and
`participant_events.chat_message` chat messages onto the shared
turn/decision contract with a meeting-scoped key, and posts plain-text
replies to the documented Send Chat Message endpoint. The seam, the
conversation-key/session-id identity function, the receipt token shape, and
the `wisp-approve:<qid>` / `wisp-deny:<qid>` approval grammar are unchanged.

## Sources and what was verified vs modelled

Read from the public documentation on 2026-12-31:

- eve.dev Recall channel guide — the `@eve/recall` channel, Recall running
  a bot in Zoom/Google Meet/Microsoft Teams, live transcript and chat
  delivered as webhooks, one session per bot meeting, each participant a
  principal, `POST /eve/v1/recall` for both real-time and bot status
  webhooks, `RECALL_API_KEY`, `RECALL_WORKSPACE_VERIFICATION_SECRET`
  (`whsec_...`), `RECALL_REGION`, `RECALL_WEBHOOK_URL`, `onMeetingEvent` /
  `shouldRespond` hooks, `recall:<botId>:<participantId>` principal
  identity, and the reply behaviour (post each reply to the meeting chat,
  split at the platform limit, no private messages):
  <https://eve.dev/docs/channels/recall>.
- Recall.ai webhook overview — the webhook types (Svix dashboard webhooks
  for bot status, recording status, transcript status, calendar; real-time
  webhook endpoints for transcription and participant events), per-bot
  `recording_config.realtime_endpoints`, retry schedules, and the 2xx
  success requirement:
  <https://docs.recall.ai/reference/webhooks-overview>.
- Recall.ai request verification — the workspace verification secret
  (`whsec_...`), the `webhook-id` / `webhook-timestamp` / `webhook-signature`
  headers for accounts created on or after 2025-12-15 (legacy accounts use
  the Svix endpoint signing secret with `svix-*` headers), the signed
  content `${msgId}.${msgTimestamp}.${payload}`, Base64-decoded secret key,
  HMAC-SHA256, Base64 digest, space-delimited `v1,<signature>` entries, and
  the optional URL query-token alternative:
  <https://docs.recall.ai/docs/authenticating-requests-from-recallai>.
- Recall.ai real-time webhook endpoints — the real-time event list
  (`transcript.data`, `transcript.partial_data`, `participant_events.*`),
  per-bot webhook configuration in `recording_config.realtime_endpoints`,
  the 60-attempt fixed 1-second retry policy, and immediate-2xx guidance:
  <https://docs.recall.ai/docs/real-time-webhook-endpoints>.
- Recall.ai real-time event payloads — the verified shapes for finalized
  `transcript.data` (`data.data.words[].text`,
  `data.data.participant{id,name,is_host,...}`, `data.transcript.id`,
  `data.bot.id`), partial `transcript.partial_data`, participant events
  (`participant_events.join|leave|update|speech_on|speech_off|...`), and
  `participant_events.chat_message` (`data.data.data.text`, `data.data.to`,
  `data.data.timestamp{absolute,relative}`, `data.participant_events.id`,
  `data.bot.id`):
  <https://docs.recall.ai/docs/real-time-event-payloads>.
- Recall.ai bot status webhooks — the Svix event schema
  (`{"event": "bot.joining_call" | "bot.in_call_recording" | "bot.done" |
  …, "data": {"data": {"code", "sub_code", "updated_at"}, "bot": {"id",
  "metadata"}}`) and the retry/timeout notes:
  <https://docs.recall.ai/docs/bot-status-change-events>.
- Recall.ai Send Chat Message reference — `POST
  https://{region}.recall.ai/api/v1/bot/{id}/send_chat_message/`, the
  `Authorization: <RECALLAI_API_KEY>` header, JSON body with optional `to`
  (default `everyone`) and required `message` of 1..4096 characters, and
  platform limits (Google Meet 4,000 characters; Zoom/Teams/Webex 4,096):
  <https://docs.recall.ai/reference/bot_send_chat_message_create> and
  <https://docs.recall.ai/docs/sending-chat-messages>.

**Verified** from those sources: the verification scheme and both header
sets, the real-time and Svix envelope shapes (`event`, `data.bot.id`,
`data.data.*`), the transcript `words[].text` and `participant.id` shape,
the chat-message `data.data.data.text`/`to` and timestamp shape, the bot
status payload shape, and the outbound Chat Send endpoint, its
`Authorization` header form, and its 4,096-character message bound.

**Modelled by wisp** (not a documented vendor field): Recall does not
publish a per-utterance or per-chat-message id in the webhook payload, so
the adapter derives a deterministic segment id for the receipt and dedupe
(`seg-<16 hex>` from bot id, transcript artifact id, participant id, first
word start timestamp, and text; `chat-<16 hex>` from bot id,
`participant_events.id`, participant id, timestamp, and text). The
conversation key, receipt grammar, approval grammar, and session ids are
wisp's. The owner gate narrows a meeting to one configured participant id;
eve's multi-principal meeting sessions are not modelled.

## Honesty bounds

- **Ambient user authority.** A meeting utterance or chat message becomes
  a turn in a local session, and that turn's tools run as the operator's
  own OS user with the operator's authority — the same boundary as
  `wisp exec` and the v0–v6 adapters. The adapter adds a transport and an
  address map, no isolation, no per-user confinement, no tenancy, and no
  credential vault.
- **One operator per meeting.** The owner gate compares the event's
  `participant.id` (integer or string form) against the configured owner
  variable (`WISP_RECALL_OWNER_ID`). Every other participant's speech and
  chat is dropped before it becomes a turn or a decision. Anyone who can
  reach the webhook URL and hold the workspace verification secret and
  matches that participant id is the single configured owner; a
  multi-user or multi-tenant deployment is a different service boundary
  (`docs/design/web-hosted-boundary-v0.md`) and is not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret value;
  a diagnostic never carries a presented secret, signature, or token. The
  Recall API key is sent only in the outbound `Authorization` header and
  is scrubbed from any transport error string returned to the host.
- **Loopback-only receiver.** The receiver owns a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Recall must
  reach the route over public HTTPS in production; exposing the endpoint
  to Recall is the operator's tunnel or reverse proxy. v7 adds no TLS, no
  request logging, no rate limiting beyond the size/signature/replay bounds
  below, and no ingress allowlist by source address.
- **No vendor SDK, no bot creation.** The adapter speaks the documented
  HTTP shapes with the crate's own JSON/HTTP plumbing. There is no Recall
  SDK dependency, no bot creation or joining call, no calendar or webhook
  registration call, no bot discovery call, and no live provider call in
  tests. Offline gates drive a loopback HTTP receiver on `127.0.0.1` with
  fixed clocks and fixture sinks; outbound sends go through the recording
  `HttpTransport` fixture or the host's real transport to a loopback
  receiver. Creating a bot with `recording_config.realtime_endpoints`
  pointing at this route is the operator's out-of-band setup step.
- **Text only, owner only.** The prompt is the owner's finalized transcript
  utterance (words joined by spaces) or the owner's meeting chat message,
  trimmed as plain text. There is no audio, video, screenshare, or
  recording mapping. Non-owner speakers, partial transcripts, bot status
  events, and participant join/leave/speech events are acknowledged `200`
  and dropped. The HITL path is the shared approval grammar on a chat
  message: an owner chat message whose trimmed text is exactly
  `wisp-approve:<qid>` or `wisp-deny:<qid>` becomes a `ChannelDecision`.
- **Not shipped in this slice.** Bot creation/joining and meeting
  scheduling, audio/video/recording artifacts, real-time mid-utterance
  partials, non-owner participants as principals (multi-principal meeting
  sessions), bot-name or echo filtering beyond the owner gate, private
  Zoom chat handling, outbound reply splitting across multiple messages,
  attachments, reactions, screen share, live smoke against a real Recall
  workspace, and hosted/ambient-trust deployment. The adapter is
  experimental parity with eve's experimental Recall channel.
- **One decision per request.** The receiver does not stream, edit, split,
  or react to messages; it acknowledges each request once and maps it to at
  most one turn or one decision.
- **Modelled segment ids.** See "Sources" above: Recall publishes no
  per-utterance or per-message id, so wisp derives the receipt and dedupe
  id from the payload's stable fields.

## Shared seam extension

`channels::address::Adapter` gains one variant and `Scope` gains one
variant while keeping the same mapping function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `recall` (in addition to `discord`, `slack`, `telegram`,
  `github`, `linear`, `twilio`, `teams`, `chatsdk`, `imessage`, and
  `board`).
- `<scope>` is `meeting`: a Recall conversation is one meeting, addressed
  by the **bot id** from `data.bot.id` (Recall runs one bot per meeting).
- `<id>` is the bot id. The same identifier syntax applies (non-empty
  printable ASCII minus quote and backslash, at most 128 bytes for the
  key); an id that fails the syntax or would make the key longer than 128
  bytes refuses the event rather than being escaped. The host's route
  inversion accepts `recall:meeting:<bot id>` as the outbound route id.

**Receipts.** Every inbound turn and decision carries an adapter-scoped
receipt: `recall:<segment id>`, where the segment id is the derived
`seg-<16 hex>` (final transcript segment) or `chat-<16 hex>` (chat
message) described above. The receipt is also the in-process dedupe key:
a redelivered segment or chat message answers `200` and is dropped.

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same `qid`
rules (1–64 bytes of printable ASCII, no whitespace or colon). A `qid` is
always the session's park id, never a platform token or message id. Only a
chat message can become a decision; a spoken transcript that happens to
carry the grammar is an ordinary prompt.

## Recall adapter

`channels::recall` is a loopback HTTP receiver plus an outbound JSON POST
sender behind the injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /recall/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
  Query parameters are ignored (the optional Recall query-token scheme is
  not used; the signed-header scheme is required).
- **Signature.** Every request must carry `webhook-signature` (or the
  legacy `svix-signature`), `webhook-id`/`svix-id`, and
  `webhook-timestamp`/`svix-timestamp`. The secret is the workspace
  verification secret in `WISP_RECALL_VERIFICATION_SECRET`, a `whsec_...`
  Base64 value. The expected signature is
  `Base64(HMAC-SHA256(Base64Decode(secret without whsec_), "{id}.{timestamp}.{raw body}"))`.
  The presented signature header is a space-delimited list of
  `version,signature` entries; any `v1,<base64>` entry matching the
  expected value (length-checked byte-wise accumulate-or,
  `sign::signatures_match`) passes. `sign::recall_signature` reproduces
  this construction and is pinned in crate tests. A missing or empty
  signature header is `401` (`missing_signature`); a missing or unusable id
  or timestamp header is `400` (`bad_payload`); a wrong signature, a
  malformed header entry, an empty configured secret, or a secret that is
  not usable Base64 is `401` (`bad_signature`). There is no unsigned
  fallback.
- **Replay window.** The signed `webhook-timestamp` must fall within
  **300 seconds** of the receiver's injected clock; outside the window is
  `401` (`stale_event`). There is no cross-restart receiver replay journal;
  the in-process dedupe and the host's `eve/channel-delivery-v0` journal
  still apply.
- **Envelope.** A signed body is one JSON object in the documented Recall
  webhook shape. Both real-time endpoint events and bot status events use
  the same top-level `event` / `data` wrapper; only two events become a
  turn or decision:

  ```json
  {
    "event": "transcript.data",
    "data": {
      "data": {
        "words": [
          { "text": "hello", "start_timestamp": { "relative": 12.5 },
            "end_timestamp": { "relative": 12.9 } }
        ],
        "language_code": "en",
        "participant": { "id": 42, "name": "Ada", "is_host": true }
      },
      "transcript": { "id": "transcript-1" },
      "recording": { "id": "recording-1" },
      "bot": { "id": "bot-1" }
    }
  }
  ```

  ```json
  {
    "event": "participant_events.chat_message",
    "data": {
      "data": {
        "participant": { "id": 42, "name": "Ada", "is_host": true },
        "timestamp": { "absolute": "2026-12-31T09:00:00Z", "relative": 30.0 },
        "data": { "text": "hello bot", "to": "everyone" }
      },
      "participant_events": { "id": "pe-1" },
      "bot": { "id": "bot-1" }
    }
  }
  ```

- **Size bounds.** Same loopback reader as v0–v6: 16 KiB head cap, 256 KiB
  body cap, `413 payload_too_large` for an oversized declared length,
  read/write timeout 5 seconds.

### Envelope mapping

A signed event becomes a `ChannelTurn` (or a `ChannelDecision` for the
approval grammar on a chat message) only when every gate holds:

| Gate | Drop condition |
|---|---|
| Event kind | `event` missing or not `transcript.data` or `participant_events.chat_message` (including `transcript.partial_data`, `participant_events.join/leave/speech_*`, and every `bot.*` status event) |
| Bot identity | `data.bot.id` missing, empty, or unusable as a key id (`recall:meeting:<bot id>`) |
| Participant identity | `data.data.participant.id` missing, neither an integer nor a string, or not equal to the configured owner id |
| Message identity | `data.data.words` missing/not an array (transcript) or `data.data.data.text` missing (chat), or the derived receipt is unusable |
| Chat route | for `participant_events.chat_message`, `to` present and not `"everyone"` (a private chat message is dropped) |
| Prompt shape | text contains a NUL byte, is empty after trimming, exceeds 8192 bytes before or after trimming |
| Duplicate | the derived receipt id was already seen by the in-process dedupe (bounded 1024-entry FIFO) |

The prompt is the trimmed text: for `transcript.data`, the `words[].text`
values joined by single spaces; for `participant_events.chat_message`, the
chat `text` as sent. Speaker names are not included and are not
authorization; the owner gate already narrowed the event.

| Event | Conversation address | Route | Why it is a turn |
|---|---|---|---|
| Owner `transcript.data` (finalized utterance) | `recall:meeting:<bot id>` | `<bot id>` | one meeting shares one session; a finalized utterance is a prompt |
| Owner `participant_events.chat_message` to `everyone` | `recall:meeting:<bot id>` | `<bot id>` | the owner's chat message is a prompt |

The receipt is `recall:seg-<16 hex>` or `recall:chat-<16 hex>` derived from
the payload fields named in "Sources".

### Approval path

If the trimmed text of an owner chat message is exactly
`wisp-approve:<qid>` or `wisp-deny:<qid>` with a valid qid, every gate
above having passed (owner, conversation, text, freshness, non-duplicate),
the event becomes a `ChannelDecision` instead of a turn.

```
wisp-approve:<qid>   -> ChannelDecision { allow: true }
wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

Message text that is not the grammar is an ordinary prompt (including
malformed grammar such as `wisp-approve:not a qid`). The decision
addresses the same meeting session, carries the `recall:chat-…` receipt,
and has `answer: None`. The host still refuses a `qid` that does not name
a park in that session's outbox, so a stale or forged message cannot
consent to a later question.

### Inbound acknowledgement and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed dropped event / stranger / partial transcript / status / join/leave / private chat / empty / NUL / oversized / duplicate | `200 {"ok":true}`, dropped |
| Missing or empty signature header | `401 missing_signature` |
| Wrong signature, malformed header entry, empty or unusable configured secret | `401 bad_signature` |
| Missing or unusable `webhook-id`, `webhook-timestamp`, or signature scheme | `400 bad_payload` |
| Stale or future `webhook-timestamp` outside the 300 s window | `401 stale_event` |
| Malformed JSON / not an object | `400 bad_json` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`recall turn dropped: …` / `recall decision dropped: …`) and never
changes the response. Recall retries non-2xx up to 60 attempts at a fixed
1-second interval for real-time events and for a longer window for Svix
events; the loopback receiver answers `200` for anything that is signed
and mapped or intentionally dropped, so only transport/signature failures
are retried.

### Outbound

`deliver` posts one JSON reply through the injected transport to the
documented Send Chat Message endpoint:

```
POST {base}/bot/{bot id}/send_chat_message/
Authorization: <WISP_RECALL_API_KEY>
Content-Type: application/json

{"message":"<reply text>"}
```

- `base` is `WISP_RECALL_API_BASE` when set and non-empty, otherwise the
  documented US default `https://us-east-1.recall.ai/api/v1`; the host's
  `--api-base` flag overrides both for fixtures and proxies. The value must
  be an absolute `http://` or `https://` URL with no whitespace, query, or
  fragment.
- The `Authorization` header is the Recall API key value as documented
  (`Authorization: $RECALLAI_API_KEY`; no `Bearer` prefix).
- The route is the bot id and is validated before any send with the same
  identifier syntax as a key id (no whitespace, quote, backslash, slash,
  query, or fragment delimiter); anything else is refused with a bounded
  error naming no id.
- The reply text is bounded to 4096 bytes on a character boundary with the
  host's `\n…[truncated]` marker (Recall's documented 4,096-character
  message bound). A non-2xx status and a transport failure are distinct
  errors; there is no retry, no splitting into multiple messages, and no
  attachment. Error strings returned to the host are scrubbed of the key.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| recall | `WISP_RECALL_VERIFICATION_SECRET` | workspace verification secret (`whsec_...`) for the webhook signature | yes |
| recall | `WISP_RECALL_OWNER_ID` | owner participant id compared to `data.data.participant.id` | yes |
| recall | `WISP_RECALL_API_KEY` | API key sent in the outbound `Authorization` header | yes |
| recall | `WISP_RECALL_API_BASE` | optional outbound API base (default `https://us-east-1.recall.ai/api/v1`) | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created. The adapter's `start` gate also refuses
  an empty or unusable verification secret, a missing API key, and a
  malformed API base URL, naming the variable only.
- `wisp channels list` prints all eleven adapters (discord, slack,
  telegram, github, linear, twilio, teams, chatsdk, imessage, board,
  recall), each with the `describe` string and every variable marked `set`
  or `unset`; it never prints a value and starts no listener.
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall>
  --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts
  `recall`. `--port` applies to the ten webhook receivers (slack, telegram,
  github, linear, twilio, teams, chatsdk, imessage, board, recall) and is
  a usage error for discord. `--api-base` overrides the outbound origin for
  `recall` as it does for the other REST adapters. Startup prints `Recall
  receiver listening at http://127.0.0.1:<port>/recall/webhook`. The host
  sink, foreground loop, reply queue, and exit-code model are the ones in
  [`channels-host-v0.md`](channels-host-v0.md); the host's route inversion
  accepts `recall:meeting:<bot id>` in addition to the earlier keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — `recall_signature` matches
  the documented `Base64(HMAC-SHA256(key, "{id}.{timestamp}.{body}"))`
  construction, differs for a modified body/key/id/timestamp, and refuses
  non-Base64 or empty secrets.
- `crates/channels/tests/recall_receiver.rs` — loopback receiver:
  missing/wrong/malformed signatures, legacy `svix-*` headers, empty and
  unusable configured secrets, bad JSON, not an object, missing/unusable
  webhook id/timestamp, stale timestamp, unknown route, wrong method,
  oversized body; finalized transcript and chat mapping with derived
  receipt, meeting key, and trimmed prompt; non-final `transcript.partial_data`,
  stranger participant, bot status, join/leave, private chat, empty/NUL/
  oversized drops; duplicate segment dedupe; owner approval grammar
  decisions and stranger/malformed decisions refused; ack-before-deliver
  with logged sink failure; config Debug never printing the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  the `{base}/bot/{id}/send_chat_message/` URL, `Authorization` header
  (raw key, no `Bearer`), the `{"message":…}` body, 4096-byte truncation,
  invalid route, non-2xx / transport distinctions, credential scrubbing,
  and start refusals.
- `crates/channels/tests/identity.rs` — eleven adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  the recall approval grammar reads the same grammar and drops strangers'
  decisions.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for
  `recall:meeting:` keys, eleven-adapter listing and env-name preflight,
  serve flag refusals, and an end-to-end `channels serve recall --demo`
  run over a loopback API receiver with SIGINT exit `0`.

## What this is not / open gaps

- **Experimental, modelled segment ids.** As stated above, Recall does not
  publish per-utterance or per-message ids; wisp derives them. A payload
  whose fields differ between retries would not dedupe at the receiver,
  though the host's durable receipt journal still keys on the receipt.
- **No bot lifecycle.** Creating, joining, scheduling, or ending Recall
  bots is not shipped; `wisp channels serve recall` only receives webhooks
  for bots created elsewhere (for example in the Recall dashboard or API).
- **No multi-principal meetings.** Only the configured owner participant
  becomes a turn. Other speakers and chat authors are dropped rather than
  admitted as separate principals; eve's `recall:<botId>:<participantId>`
  principal and `onMeetingEvent` / `shouldRespond` hooks are not
  implemented.
- **No audio, video, screenshare, or recordings.** Raw audio/video
  real-time events and recording/transcript artifacts are dropped.
- **No partial transcripts.** `transcript.partial_data` is acknowledged
  and dropped; only finalized `transcript.data` segments become prompts.
- **No bot-status mapping.** `bot.*` status events are acknowledged and
  dropped; they neither start nor end a session.
- **No private-chat or self-echo handling beyond the owner gate.** A chat
  message whose `to` is not `everyone` is dropped; the owner gate drops
  bot echoes because the bot is not the owner participant.
- **No reply splitting or streaming.** One reply per settled turn clipped
  to 4096 bytes; a send failure is logged and gone.
- **No typed-answer questions.** A decision carries `answer: None`; free
  form parked-question answers are not delivered through this adapter.
- **No live smoke.** No gate opens a connection to Recall.ai; the offline
  tests use loopback receivers and the recording transport.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  isolation.** Same standing boundary as v0–v6.
