# Channels v1 — Telegram and GitHub mention adapters over the v0 seam

Status: implemented contract. This extends
[`channels-v0.md`](channels-v0.md) with the third and fourth adapters in
`crates/channels`: a Telegram webhook receiver and a GitHub mention webhook
receiver. The seam, the conversation-key/session-id identity function, the
receipt token shape, and the `wisp-approve:<qid>` / `wisp-deny:<qid>`
approval grammar are unchanged; the v0 host changes needed for these two
adapters are recorded in [`channels-host-v0.md`](channels-host-v0.md).
Linear and Twilio SMS extend the same seam in
[`channels-v2.md`](channels-v2.md). Telegram demonstrates a non-Slack JSON
platform with a shared-secret header, group mention gating, forum-topic
scoping, and inline-keyboard callback approvals; GitHub demonstrates an
HMAC-SHA256 signed platform with no buttons, a repository-issue scope, and
a comment-reply HITL path.

## Honesty bounds

- **Ambient user authority.** A Telegram message, GitHub comment, or
  owner callback becomes a turn in a local session, and that turn's tools
  run as the operator's own OS user with the operator's authority — the
  same boundary as `wisp exec` and the v0 adapters. The adapters add a
  transport and an address map, no isolation, no per-user confinement, no
  tenancy, and no credential vault.
- **One operator per adapter.** Each adapter has the same owner gate as
  Discord and Slack: an event whose author does not equal the configured
  owner variable is dropped before it becomes a turn or a decision. A
  multi-user deployment is a different service boundary
  (`docs/design/web-hosted-boundary-v0.md`) and is not implemented.
- **Secrets by environment variable name.** Configuration carries the
  *name* of the variable holding a secret or token, never the value.
  `wisp channels list` prints each variable as `set` or `unset` and
  nothing else. No adapter reads, logs, echoes, or journals a secret
  value; a diagnostic never carries a presented secret, signature, or
  token. The Telegram Bot API requires the bot token in the request URL
  path (`/bot<token>/sendMessage`); that URL is never logged, and the
  adapter scrubs the token from any transport error string it returns.
- **Loopback-only receivers.** Both receivers own a `TcpListener` bound to
  `127.0.0.1` with an ephemeral port (`--port 0` by default). Exposing the
  endpoint to Telegram or GitHub is the operator's tunnel or reverse
  proxy; v1 adds no TLS, no request logging, no rate limiting beyond the
  size/signature/secret/replay bounds below, and no ingress allowlist by
  source address.
- **No live provider calls in tests.** Both adapters are exercised against
  a loopback HTTP receiver on `127.0.0.1` with fixed clocks and fixture
  sinks, and outbound sends go through the recording `HttpTransport`
  fixture or the host's real transport to a loopback receiver. Nothing in
  the gate suite reaches Telegram, GitHub, or any other internet host.
  Live smoke stays opt-in and is not part of these gates.
- **GitHub is not a button platform.** v1 adds no outbound Telegram
  inline keyboards or GitHub check/status comments, and no GitHub
  webhook-delivery dedupe journal. The GitHub HITL path is a mention
  comment carrying the approval grammar (below), not a button.
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the conversation keys, receipts, approval grammar,
  and session ids here are wisp's.

## Shared seam extension

`channels::address::Adapter` gains two variants and keeps the same
mapping function:

```
conversation_key = "<channel>:<scope>:<id>"
session_id       = "<channel>-<scope>-<32 lowercase hex FNV-1a-128(key)>"
```

- `<channel>` is `telegram` or `github` (in addition to `discord` and
  `slack`).
- `<scope>` is `dm`, `channel`, or `thread` as in v0.
- `<id>` is the platform conversation id. The same identifier syntax
  applies (non-empty printable ASCII minus quote and backslash, at most
  128 bytes for the key); an id that fails the syntax or would make the
  key longer than 128 bytes refuses the event rather than being escaped.
  This means a very long `<owner>/<repo>#<number>` GitHub id can be
  refused by the key-length cap; that is recorded in the open gaps.
- A direct message, group/issue conversation, and thread of the same
  platform id are distinct keys and distinct sessions.

**Receipts.** Every inbound turn and decision carries an
adapter-scoped receipt:

- Telegram turn: `telegram:<update_id>` (the Update's unique integer id)
- Telegram decision: `telegram:<callback_query.id>` (the callback query's
  own id, so a retried callback update is idempotent in the host)
- GitHub: `github:<X-GitHub-Delivery>` (the delivery GUID header)

The approval grammar is the shared one:
`wisp-approve:<qid>` → `ChannelDecision { allow: true }`,
`wisp-deny:<qid>` → `ChannelDecision { allow: false }`, with the same
`qid` rules (1–64 bytes of printable ASCII, no whitespace or colon). A
`qid` is always the session's park id, never a platform token, message
id, or callback id.

**Mention stripping.** `channels::mention::strip_at_mention` is shared by
both adapters: it removes every `@<username>` token from a prompt using
ASCII case-insensitive matching and a token boundary on both sides (so
`a@bot.example` and `@bot_extra` do not match `@bot`), replaces each
mention with a space, trims, and reports whether a mention was removed.
The adapters bound the raw text at 8192 bytes, refuse NUL bytes, and
require a non-empty prompt after stripping.

## Telegram adapter

`channels::telegram` is a loopback HTTP receiver plus an outbound
`sendMessage` sender behind the existing injected `HttpTransport`.

### Inbound route and secret verification

- **Route.** `POST /telegram/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Secret header.** Every request must carry
  `X-Telegram-Bot-Api-Secret-Token` matching the configured secret
  exactly. The header is the value passed as `secret_token` to Telegram's
  `setWebhook` (Telegram documents 1–256 characters of `A-Z a-z 0-9 _ -`
  and sends it unchanged in every webhook request). Comparison is
  length-checked and byte-wise accumulate-or (`sign::signatures_match`),
  not an early-exit string compare. A missing header is `401`
  (`missing_secret`); a wrong header is `401` (`bad_secret`). An unset
  secret refuses to start the adapter, and an empty configured secret
  refuses every request — there is no unverified fallback.
- **No signature.** Telegram webhooks carry no HMAC and no request
  timestamp header. The shared secret header is the whole inbound guard;
  message authenticity beyond it is Telegram's transport.
- **Replay window.** A `message` update's `message.date` (Unix seconds)
  must be within 300 seconds of the receiver's injected clock; older or
  skewed events answer `401` (`stale_event`). `callback_query` carries no
  event timestamp (its `message.date` is the date of the prompt message,
  not the click), so callback decisions have no HTTP replay window; the
  owner gate, the shared approval grammar, the host's outbox park check
  for the `qid`, and the callback-id receipt are the bounds. A mapped
  `message` update without a usable `date` is `400` (`bad_payload`).
- **Size bounds.** Request heads are capped at 16 KiB and bodies at
  256 KiB; an oversized declared `Content-Length` is `413`
  (`payload_too_large`) before any JSON parse.

### Update mapping

A webhook body is one Telegram `Update` JSON object. Exactly one of its
optional fields is expected; an update with neither a mapped `message`
nor a `callback_query` (edited messages, channel posts, service updates,
and other update kinds) is acknowledged `200` and ignored. A mapped event
becomes a `ChannelTurn` only when every gate holds; the first failure
drops it silently (`200`):

| Gate | Drop condition |
|---|---|
| Update id | `update_id` missing or not an integer |
| Sender is not a bot | `message.from.is_bot == true` |
| Sender is the owner | `message.from.id != <owner env value>` |
| Chat type | `chat.type` is not `private`, `group`, or `supergroup` |
| Text is a prompt | no `text`, empty after stripping, NUL byte, or raw text over 8192 bytes |
| Group mention | in `group`/`supergroup`, no `@<bot username>` mention (and an unset bot username makes group mentions undetectable) |

| Conversation | Address | Scope / route | Why it is a turn |
|---|---|---|---|
| Private chat, no forum topic | `telegram:dm:<chat id>` | `dm`, route `<chat id>` | a DM is addressed to the bot by construction |
| Group or supergroup, no forum topic | `telegram:channel:<chat id>` | `channel`, route `<chat id>` | an explicit `@<bot username>` mention is an address |
| Forum topic (`is_topic_message == true` and positive `message_thread_id`) | `telegram:thread:<chat id>.<message_thread_id>` | `thread`, route `<chat id>:<message_thread_id>` | the topic continues a thread conversation |

In a private chat a mention is not required and is still stripped if
present. In a group or supergroup the mention is required and stripped;
a `message_thread_id` without `is_topic_message` is left in the base
chat scope (Telegram can carry a thread id on a reply in an ordinary
group, which is not a forum topic). The prompt is the stripped text,
trimmed. `message.date` must be fresh as above. The receipt is
`telegram:<update_id>`.

### Approval callbacks

An inline-keyboard button press arrives as `callback_query`. It becomes a
`ChannelDecision` when all of these hold:

- `callback_query.from.is_bot` is not true and `from.id` equals the
  configured owner id;
- `callback_query.data` is exactly `wisp-approve:<qid>` or
  `wisp-deny:<qid>` with a valid qid (the shared
  `address::decision_from_custom_id` grammar);
- `callback_query.message` is present with a `chat` (an inline-mode
  `inline_message_id`-only query has no conversation to address and is
  dropped);
- the conversation key derives from `callback_query.message.chat` with
  the same private/group/topic rules (a button on a forum-topic prompt
  addresses the topic's thread session).

The decision's session id is that conversation's derived session id, its
`qid` is the grammar's park id, and its receipt is
`telegram:<callback_query.id>`. A stranger's callback, a foreign data
value, or a malformed qid becomes no decision and is acknowledged `200`.
The adapter does not call `answerCallbackQuery` in v1 and the host does
not post approval keyboards; a button can only settle a park the session
already published to its outbox.

### Inbound answer, acknowledgement, and failures

| Request/event | Answer |
|---|---|
| Valid update with a mapped turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid update with no mapped turn/decision, or a dropped author/stranger/bot | `200 {"ok":true}`, dropped |
| Missing secret header | `401 missing_secret` |
| Wrong secret header or empty configured secret | `401 bad_secret` |
| Stale `message.date` or missing/unusable `date` on a `message` | `401 stale_event` / `400 bad_payload` |
| Malformed JSON | `400 bad_json` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

The receiver writes the `200` answer before calling the sink. A sink
failure is logged through the adapter's log seam (`telegram turn dropped:
…` / `telegram decision dropped: …`) and does not change the already-sent
response, so Telegram's retry loop is not triggered for a turn the host
already attempted. There is no queue or spool.

### Outbound

`deliver` sends one `POST {api_base}/bot{token}/sendMessage` JSON request
through the injected transport. The default API base is
`https://api.telegram.org`; `--api-base` points it at a proxy or loopback
fixture. The route is `<chat id>` or `<chat id>:<message_thread_id>`:

```json
{ "chat_id": "-1001234567890", "text": "reply text", "message_thread_id": 77 }
```

- `chat_id` is sent as a JSON string (Telegram accepts Integer or String);
  the chat id is validated as a route identifier before any send.
- A thread route adds `message_thread_id` as a positive integer; a
  non-numeric or non-positive thread marker is refused before any send.
- `text` is bounded to 4096 UTF-16 code units with the host's
  `\n…[truncated]` marker, because the Bot API rejects longer messages.
- Success requires a 2xx status and, when the response parses as JSON, not
  `{"ok":false}`; an `ok:false` answer reports its `description` member.
  A non-2xx status and a transport failure are distinct errors. There is
  no retry and no `parse_mode` (the reply is plain text).
- The bot token is part of the URL path because the Bot API requires it;
  the adapter never logs the URL and scrubs the token from any transport
  error returned to the host.

## GitHub mention adapter

`channels::github` is a loopback HTTP receiver plus an outbound issue
comment sender behind the same injected `HttpTransport`.

### Inbound route and signature verification

- **Route.** `POST /github/webhook`. Unknown paths answer `404`
  (`unknown_route`), other methods answer `405` (`method_not_allowed`).
- **Signature.** Every request must carry `X-Hub-Signature-256` in
  GitHub's documented format `sha256=<lowercase hex HMAC-SHA256 of the raw
  request body>` keyed by the configured webhook secret. The hash is
  computed over the exact raw body bytes before JSON parsing, and the
  comparison is length-checked and byte-wise accumulate-or
  (`sign::signatures_match`). The legacy SHA-1 `X-Hub-Signature` header is
  never consulted; a SHA-1 signed platform is out of scope. A missing
  header is `401` (`missing_signature`); a wrong header is `401`
  (`bad_signature`). An unset or empty configured secret refuses every
  request; there is no unsigned fallback. `sign::github_signature`
  reproduces GitHub's documented test vector (`secret` "It's a Secret to
  Everybody", payload "Hello, World!") in the crate tests.
- **Event header.** `X-GitHub-Event` is required (`400 missing_event`).
  `ping` is answered `200` after signature verification. Any event other
  than `issue_comment` and `pull_request_review_comment` is acknowledged
  `200` and ignored.
- **Delivery header.** A handled `issue_comment` or
  `pull_request_review_comment` delivery must carry `X-GitHub-Delivery`
  (the delivery GUID); missing is `400 missing_delivery`. Its value is
  the receipt's event id. GitHub has no delivery timestamp header; the
  event-time replay check below uses the comment's own `created_at`.
- **Replay window.** A mapped event's `comment.created_at` (GitHub sends
  RFC 3339 UTC `YYYY-MM-DDTHH:MM:SSZ`, optionally with fractional seconds;
  offsets other than `Z` are not accepted) must be within 300 seconds of
  the receiver's injected clock. Outside the window is `401`
  (`stale_event`). A handled event without a parseable `created_at` is
  acknowledged `200` and dropped (no delivery). There is no cross-restart
  receiver delivery journal; a redelivery with a new GUID and a fresh
  timestamp can run again. A delivery with the same receipt is
  deduplicated across host restarts by the host's durable receipt journal
  (`channels-host-v0.md`, § Durable delivery journal).
- **Size bounds.** Same loopback reader as Telegram/Slack: 16 KiB head
  cap, 256 KiB body cap, `413 payload_too_large` for an oversized
  declared length, read/write timeout 5 seconds.

### Event mapping

Only `action == "created"` is mapped; `edited` and `deleted` deliveries
for the two handled events are acknowledged `200` and ignored. A mapped
comment becomes a `ChannelTurn` (or a `ChannelDecision` for the approval
grammar below) only when every gate holds:

| Gate | Drop condition |
|---|---|
| Mention is configured | `bot login` variable is empty (a mention cannot be recognized) |
| Action | `action != "created"` |
| Author is the owner | `comment.user.login != <owner env value>`, or `sender.login` present and different |
| Author is not a bot or self | `comment.user.type == "Bot"`, `sender.type == "Bot"`, or login equals the configured bot login (ASCII case-insensitive) |
| Text is a prompt | no `body`, no `@<bot login>` mention, empty after stripping, NUL byte, or raw body over 8192 bytes |
| Repository/issue | `repository.full_name` or issue/PR number missing or invalid, or the key id fails the address syntax/length cap |

| Event (`X-GitHub-Event`) | Issue number field | Conversation address |
|---|---|---|
| `issue_comment` | `issue.number` | `github:channel:<owner>/<repo>#<number>` |
| `pull_request_review_comment` | `pull_request.number` | `github:channel:<owner>/<repo>#<number>` |

The prompt is the comment body with `@<bot login>` removed and trimmed.
The receipt is `github:<X-GitHub-Delivery>`. The reply route for the host
is `<owner>/<repo>#<number>` (the id half of the key). The bot's own
comments are filtered by the Bot type and bot-login gates, and a comment
without an explicit mention is never a turn, so a reply posted by the
adapter cannot loop back into a new turn.

### Approval path (comment reply, not buttons)

GitHub webhooks carry no button component. If the stripped, trimmed
comment text is exactly `wisp-approve:<qid>` or `wisp-deny:<qid>` with a
valid qid, the same gates above having passed (owner, mention, freshness,
delivery id), the event becomes a `ChannelDecision` instead of a turn:

```
@<bot login> wisp-approve:<qid>   -> ChannelDecision { allow: true }
@<bot login> wisp-deny:<qid>      -> ChannelDecision { allow: false }
```

The decision addresses the same repository/issue session, carries the
delivery GUID as its receipt, and has `answer: None`. The host still
refuses a `qid` that does not name a park in that session's outbox, so a
stale or forged comment cannot consent to a later question. Comment text
that is not the grammar is an ordinary prompt.

### Inbound answer, acknowledgement, and failures

| Request/event | Answer |
|---|---|
| Valid signed turn or decision | `200 {"ok":true}`, then deliver to the sink |
| Valid signed `ping`, unhandled event, non-created action, or dropped author/bot/self/stranger/unmentioned comment | `200 {"ok":true}`, dropped |
| Missing signature header | `401 missing_signature` |
| Wrong signature header or empty configured secret | `401 bad_signature` |
| Stale `comment.created_at` | `401 stale_event` |
| Missing event header / missing delivery header / malformed JSON | `400 missing_event` / `400 missing_delivery` / `400 bad_json` |
| Declared body over 256 KiB | `413 payload_too_large` |
| Unknown path / wrong method | `404 unknown_route` / `405 method_not_allowed` |

`200` is written before the sink is called; a sink failure is logged
(`github turn dropped: …` / `github decision dropped: …`) and never
changes the response. No queue, retry, or spool.

### Outbound

`deliver` posts one issue comment through the injected transport to
`POST {api_base}/repos/{owner}/{repo}/issues/{issue_number}/comments`
(default API base `https://api.github.com`), with JSON body
`{"body":"<reply text>"}` and headers:

- `Authorization: Bearer <token>` (static token from the configured env
  variable; no GitHub App JWT/installation exchange in v1)
- `Accept: application/vnd.github+json`
- `X-GitHub-Api-Version: 2026-03-10`
- `User-Agent: wisp-channels`

The route `<owner>/<repo>#<number>` is validated before any send: exactly
one `/` with plain account/repository name characters and a positive
decimal issue number; anything else is refused with a bounded error
naming no issue. GitHub answers `201 Created` on success, so any 2xx
status is accepted; a non-2xx status and a transport failure are distinct
errors. There is no retry, no file attachment, and no inline review-thread
reply: a reply to a `pull_request_review_comment` posts to the pull
request's issue-comment conversation (`/issues/<number>/comments`), not
as a reply inside the diff review thread. The token appears only in the
`Authorization` header and is never logged or echoed.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable (default name) | Role | Required by `serve`? |
|---|---|---|---|
| telegram | `WISP_TELEGRAM_SECRET_TOKEN` | `X-Telegram-Bot-Api-Secret-Token` expected value | yes |
| telegram | `WISP_TELEGRAM_BOT_TOKEN` | `sendMessage` bot token | yes |
| telegram | `WISP_TELEGRAM_OWNER_ID` | owner numeric user id | yes |
| telegram | `WISP_TELEGRAM_BOT_USERNAME` | bot `@username` for group mention gating/stripping | no |
| github | `WISP_GITHUB_WEBHOOK_SECRET` | `X-Hub-Signature-256` HMAC secret | yes |
| github | `WISP_GITHUB_TOKEN` | issue-comment API token | yes |
| github | `WISP_GITHUB_OWNER_ID` | owner login | yes |
| github | `WISP_GITHUB_BOT_LOGIN` | bot login for `@<login>` mention recognition/self-filter | no |

- A missing or empty required variable refuses `wisp channels serve`
  with exit `2` and a message naming the variable(s) only, before any
  listener or directory is created.
- The optional bot username/login is read the same way. With an unset
  Telegram bot username, private-chat turns still work but group messages
  have no detectable mention and are dropped. With an unset GitHub bot
  login, no comment has a detectable mention and every comment is dropped.
  Neither absence is a failure to start.
- `wisp channels list` prints all seven adapters (discord, slack,
  telegram, github, linear, twilio, teams), each with the `describe`
  string and every variable marked `set` or `unset`; it never prints a
  value and starts no listener. (`channels-v2.md` adds linear and twilio,
  and `channels-v3.md` adds teams, to the v1 four.)
- `wisp channels serve
  <discord|slack|telegram|github|linear|twilio|teams> --dir
  <channels-dir> [--api-base <url>] [--port <port>] [--demo]` accepts the
  two new names in addition to the v0/v2 names. `--port` applies to the
  webhook receivers (slack, telegram, github, linear, twilio, teams) and is a
  usage error for discord. `--api-base` defaults to
  `https://api.telegram.org` for telegram and `https://api.github.com`
  for github. Startup prints
  `Telegram receiver listening at http://127.0.0.1:<port>/telegram/webhook`
  and `GitHub receiver listening at http://127.0.0.1:<port>/github/webhook`.
  The host sink, foreground loop, reply queue, and exit-code model are the
  ones in [`channels-host-v0.md`](channels-host-v0.md); the host's route
  inversion accepts `telegram:dm|channel:<id>`,
  `telegram:thread:<chat id>.<thread id>`,
  `github:channel:<owner>/<repo>#<number>`, and the v2 keys in addition to
  the v0 keys.

## Proves it shipped

- `crates/channels/src/sign.rs` unit tests — the GitHub `sha256=` scheme
  reproduces GitHub's documented test vector; RFC 3339 UTC timestamp
  parsing (`Z`, fractional seconds, leap day, invalid ranges, epoch);
  existing SHA-256/HMAC/replay tests stay green.
- `crates/channels/src/mention.rs` unit tests — mention token boundaries,
  case-insensitive stripping, email non-matches, empty and mention-only
  prompts.
- `crates/channels/tests/telegram_receiver.rs` — loopback receiver:
  missing/wrong secret and secret-free diagnostics; private-chat turn,
  group mention requirement and stripping, forum-topic thread key/route,
  stale `message.date`, malformed/oversized/unknown-route refusals,
  bot/stranger/unmapped drops, callback_query approval decisions and
  owner gate, ack-before-deliver with logged sink failure, and config
  Debug never printing the secret.
- `crates/channels/tests/github_receiver.rs` — loopback receiver:
  signed `ping`, missing/wrong/bad signature, `issue_comment` and
  `pull_request_review_comment` mentions mapped to the repository-issue
  session with receipt and route, bot/self/stranger/unmentioned/edited
  drops, stale `created_at`, malformed/oversized/unknown-route refusals,
  comment-reply approval decisions, ack-before-deliver with logged sink
  failure, and config Debug never printing the secret.
- `crates/channels/tests/outbound.rs` — recording fixture sender asserts
  Telegram's `/bot<token>/sendMessage` URL, chat id, thread id, and text
  truncation, and GitHub's `/repos/<owner>/<repo>/issues/<number>/comments`
  URL, `Authorization`/`Accept`/`X-GitHub-Api-Version`/`User-Agent`
  headers and `body`; non-2xx, JSON refusal, transport failure, invalid
  routes, and `start` refusals without owner/secret/sink.
- `crates/channels/tests/identity.rs` — all adapters derive the same
  key/session-id/receipt shape for structurally corresponding events, and
  Telegram callbacks and GitHub comment replies read the same approval
  grammar and drop strangers' decisions like Discord/Slack.
- `crates/cli/src/channel_host.rs`, `channel_cli.rs`, and
  `crates/cli/tests/channels.rs` — host route inversion for the new keys,
  host turn/reply routing for Telegram and GitHub sessions, six-adapter
  listing and env-name preflight, serve flag refusals, and end-to-end
  `channels serve telegram|github --demo` runs over loopback mock APIs
  through the real outbound transport with SIGINT exit `0`.

## What this is not / open gaps

- **No attachments, media, or files.** An attachment-only Telegram
  message has no text and is dropped; GitHub review comments with
  suggestions/diffs are treated as their `body` text only.
- **No outbound buttons or cards.** Telegram inline keyboards are not
  posted; the adapter only parses `callback_query` presses on keyboards
  the operator's session may have offered. There is no
  `answerCallbackQuery`, `editMessageText`, or approval-card poster, and
  GitHub has no buttons at all.
- **No slash commands.** Telegram `/command@bot` text is not a command
  registry; without a recognized `@bot` mention in a group it is dropped,
  and a prompt starting with `/` or `!` is refused by the host.
- **No GitHub App or OAuth flow.** The adapter uses the configured static
  token for outbound comments; there is no GitHub App JWT/installation
  token exchange, no sign-in credential posting rules, and no repository
  checkout in a sandbox.
- **No inline review-thread replies.** Responses to
  `pull_request_review_comment` post as pull-request issue comments.
- **No Telegram forum-topic creation or message editing.** Only inbound
  `message` and `callback_query` updates are mapped; edits, deletes,
  reactions, polls, and channel posts are ignored.
- **No delivery queue, retry, backoff, or stream.** One reply per settled
  turn; a send failure is logged and gone. Inbound receipts are durable in
  the host's `eve/channel-delivery-v0` journal across restarts
  (`channels-host-v0.md`), at-most-once within its cap and budget window;
  there is no outbound queue or spool and no cross-restart exactly-once
  past that window.
- **No ingress TLS, source-IP allowlist, rate limiting, or multi-tenant
  hosting.** The listeners bind `127.0.0.1`; exposing them is the
  operator's tunnel/proxy, and the one owner gate is the whole trust
  model. No hosted deployment boundary ships here.
- **No live smoke in gates.** Telegram/GitHub credentials and tunnels
  are not exercised by the offline gate suite; `WISP_LIVE_TEST` remains
  the opt-in boundary for any live round trip.
- **Remaining batch adapters.** Microsoft Teams and the Chat-SDK seam
  remain future work; Linear and Twilio SMS shipped in
  [`channels-v2.md`](channels-v2.md), and v1 adds only the two adapters
  above.
