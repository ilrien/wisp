# Channels host v0 — SessionSink, outbound sender, and `wisp channels serve`

Status: implemented contract. This is the host half of
[`channels-v0.md`](channels-v0.md),
[`channels-v1.md`](channels-v1.md),
[`channels-v2.md`](channels-v2.md), [`channels-v3.md`](channels-v3.md),
[`channels-v4.md`](channels-v4.md), and [`channels-v5.md`](channels-v5.md):
`crates/cli` implements the
`looplib::channel::SessionSink` the adapters deliver into, compiles the
real outbound `HttpTransport`, and starts one adapter foreground with
`wisp channels serve`. The adapter crate still holds no `corelib`
dependency and decides no session policy.

## Honesty bounds

- **Ambient user authority.** A channel turn becomes a `wisp exec` turn
  in a local session, and that turn's tools run as the operator's own OS
  user with the operator's authority. The host adds no sandbox, no
  per-conversation confinement, no tenancy, and no credential vault.
- **One operator per adapter.** The adapter's owner gate is the whole
  trust model. Anyone else's message, command, or component is dropped
  before the host sees it.
- **Secrets by environment variable name.** The host reads only the
  documented variable names, checks that a required one is set and
  non-empty, and never prints, logs, or journals a value. No flag carries
  a token or secret.
- **Foreground process, no daemon.** `wisp channels serve` runs in the
  foreground and stops on SIGINT. There is no supervisor, auto-restart,
  lock file, or background service.
- **No delivery queue, no retry, no streaming.** A reply is sent once
  when a turn settles. The host keeps a single in-process FIFO of
  settled replies for the foreground loop; an outbound failure is logged
  and never retried or spooled. A long turn is silent on the platform
  until it settles.
- **No multi-tenant hosting.** One owner, one adapter process. The Slack,
  Telegram, GitHub, Linear, Twilio, Teams, Chat SDK, iMessage, and Board receivers
  remain loopback-only;
  exposing one is the operator's tunnel or proxy, and the host adds no TLS,
  request logging, or rate limiting.
- **No live network in tests.** Host tests inject a scripted turn runner
  and loopback HTTP receivers only. No gate opens an internet socket.

## The command

```
wisp channels serve <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]
```

- `discord`, `slack`, `telegram`, `github`, `linear`, `twilio`, `teams`,
  `chatsdk`, `imessage`, `board`, or `recall` selects the adapter. It is required; another word is a usage
  error (exit `2`).
- `--dir <channels-dir>` is required. It is the **channel sessions
  directory**: each conversation's session root is
  `<channels-dir>/<session_id>/` (created on the first turn), where
  `<session_id>` is the adapter-derived identity from
  [`channels-v0.md`](channels-v0.md). The host refuses any session id
  that is not a single safe path component
  (`[A-Za-z0-9_-]{1,128}` and a valid `SessionId`), so the derived
  `discord-dm-<digest>`-shaped ids are accepted and nothing can escape
  the directory. The session root's layout is the ordinary session-root
  layout: `<root>/segments/`, `<root>/steer.inbox`, `<root>/ui.outbox`,
  `<root>/ui.inbox`. `wisp steer`, `wisp answer`, `wisp ui`, and
  `wisp events` address the same root and session id.
- `--api-base <url>` overrides the outbound REST origin for Discord
  (`https://discord.com` default), Slack (`https://slack.com` default),
  Telegram (`https://api.telegram.org` default), GitHub
  (`https://api.github.com` default), Linear (`https://api.linear.app`
  default), Twilio (`https://api.twilio.com` default), Teams
  (`https://smba.trafficmanager.net/teams` default), iMessage
  (`https://api.linqapp.com/api/partner` default), or Recall
  (`https://us-east-1.recall.ai/api/v1` default). It exists for
  proxies and loopback fixtures; the URL must be absolute `http://` or
  `https://`. It does not apply to `chatsdk`, whose reply URL is the
  configured `WISP_CHATSDK_REPLY_URL`; passing `--api-base` with `chatsdk`
  is a usage error.
- `--port <port>` bounds the webhook receiver port for Slack, Telegram,
  GitHub, Linear, Twilio, Teams, Chat SDK, iMessage, Board, or Recall (`0`, the default, asks for an
  ephemeral loopback port). Passing `--port` with `discord` is a usage
  error.
- `--demo` runs turn children with `wisp exec --demo` (local echo, no
  provider, no network). Without it children resolve the operator's
  configured provider exactly as `wisp exec` does.
- `--help` / `-h` prints the usage line and exits `0`. Any other shape is
  a usage error and exits `2`.

### Trust gate and exit codes

Required adapter variables are checked before a listener, gateway, or
session directory is touched:

| Adapter | Required variables | Optional |
|---|---|---|
| discord | `WISP_DISCORD_OWNER_ID`, `WISP_DISCORD_TOKEN` | `WISP_DISCORD_BOT_ID` |
| slack | `WISP_SLACK_OWNER_ID`, `WISP_SLACK_SIGNING_SECRET`, `WISP_SLACK_BOT_TOKEN` | `WISP_SLACK_BOT_ID` |
| telegram | `WISP_TELEGRAM_OWNER_ID`, `WISP_TELEGRAM_SECRET_TOKEN`, `WISP_TELEGRAM_BOT_TOKEN` | `WISP_TELEGRAM_BOT_USERNAME` |
| github | `WISP_GITHUB_OWNER_ID`, `WISP_GITHUB_WEBHOOK_SECRET`, `WISP_GITHUB_TOKEN` | `WISP_GITHUB_BOT_LOGIN` |
| linear | `WISP_LINEAR_OWNER_ID`, `WISP_LINEAR_WEBHOOK_SECRET`, `WISP_LINEAR_API_KEY` | `WISP_LINEAR_BOT_USERNAME` |
| twilio | `WISP_TWILIO_OWNER_PHONE`, `WISP_TWILIO_AUTH_TOKEN`, `WISP_TWILIO_ACCOUNT_SID`, `WISP_TWILIO_WEBHOOK_URL` | — |
| teams | `WISP_TEAMS_OWNER_ID`, `WISP_TEAMS_SECRET`, `WISP_TEAMS_TOKEN` | `WISP_TEAMS_BOT_NAME` |
| imessage | `WISP_IMESSAGE_OWNER_HANDLE`, `WISP_IMESSAGE_WEBHOOK_SECRET`, `WISP_IMESSAGE_API_KEY` | `WISP_IMESSAGE_API_BASE` |
| recall | `WISP_RECALL_OWNER_ID`, `WISP_RECALL_VERIFICATION_SECRET`, `WISP_RECALL_API_KEY` | `WISP_RECALL_API_BASE` |

- A missing or empty required variable refuses with exit `2` and a
  message naming the variable(s) only — never a value. The adapter's own
  `start` gate still runs; this preflight exists so a missing
  configuration fails before any network or disk side effect.
- Runtime failures (cannot locate `wisp`, cannot create a directory,
  listener bind failure, adapter start error) exit `1` with the reason.
- SIGINT ends the foreground loop cleanly with exit `0`.

On start the host prints one line to stdout and flushes it:

- Slack: `Slack receiver listening at http://127.0.0.1:<port>/slack/events`
  with the actual bound port (useful when `--port 0` chose an ephemeral
  port).
- Telegram: `Telegram receiver listening at http://127.0.0.1:<port>/telegram/webhook`.
- GitHub: `GitHub receiver listening at http://127.0.0.1:<port>/github/webhook`.
- Linear: `Linear receiver listening at http://127.0.0.1:<port>/linear/webhook`.
- Twilio: `Twilio receiver listening at http://127.0.0.1:<port>/twilio/webhook`.
- Teams: `Teams receiver listening at http://127.0.0.1:<port>/teams/webhook`.
- iMessage: `iMessage receiver listening at http://127.0.0.1:<port>/imessage/webhook`.
- Recall: `Recall receiver listening at http://127.0.0.1:<port>/recall/webhook`.
- Discord: `Wisp channels serve: discord gateway adapter running`.

Adapter diagnostics go to stderr prefixed `channels: `; a log line never
carries a token, secret, or environment value.

## Runtime model

A turn is a headless child process, the same shape `wisp serve` uses:

```
wisp exec --format final-json --session-root <root> [--demo] -- <prompt>
```

The child inherits the operator's environment and working directory,
plus:

- `WISP_SESSION_ID=<session_id>` so the child journals under the
  conversation's derived session id instead of the default `chat`;
- `WISP_WEB_UI_APPROVAL=1`, so an approval park publishes its question
  to `<root>/ui.outbox` and waits on `<root>/ui.inbox` instead of failing
  headless immediately. `WISP_UI_ANSWER_WAIT_SECS` is inherited from the
  operator's environment (the exec contract's default is 300 seconds).

The host's run table is process-local: one active turn child per
session, and different conversations (different session roots) run
concurrently. The child's stdout is the bounded `eve/final-result-v0`
object (2 MiB read cap), stderr is discarded, and stdin is null.

### `SessionSink::deliver`

`ChannelHost` implements `looplib::channel::SessionSink`. Delivery first
validates the turn without touching disk beyond the journal check:

- the session id is a single safe path component;
- the prompt is trimmed non-empty, at most 8192 bytes, contains no NUL,
  and does not start with `/` or `!` — a channel message is a prompt,
  not a session command or shell escape (the same rule the steer inbox
  and `wisp serve` enforce);
- the receipt is a non-empty token with no whitespace;
- the conversation key parses as `<adapter>:<scope>:<id>` with a known
  scope and a route that can be derived.

A refused turn returns `Err(reason)`. The adapter logs it and continues;
nothing was written or started.

**Receipt accounting.** A redelivered platform event (same receipt) is
not applied twice:

1. In-process, the host remembers each receipt's `DeliveryState` per
   session. A duplicate returns that state without touching the inbox or
   starting a turn.
2. Journal-checkable: the host journals a durable **channel delivery
   record** in the session's dedicated delivery journal (§ Durable
   delivery journal) before the turn becomes visible. A started turn gets
   one `started` record before `wisp exec` spawns; a steered turn gets one
   `steered` record before its `steer.inbox` line. On the first delivery
   for a session in a host process, the host replays that journal
   lock-free and caches each receipt's recorded `DeliveryState`; a
   duplicate returns the recorded state without spawning or appending
   again, including after a host restart.
3. Belt-and-braces for steered turns: a steer inbox token is the platform
   receipt, and the session journals its delivery as an
   `eve/chat-steer-v0` note carrying that token. The host also scans the
   session's main journal once per session (read-only replay, lock-free)
   and keeps the set of delivered steer tokens; a receipt already in that
   set returns `DeliveryState::Steered` without appending again. This scan
   covers a steer note journaled by a session whose delivery journal is
   absent. If the main journal cannot be read, the scan is skipped rather
   than blocking delivery.
4. A **started** turn's prompt is passed to `wisp exec` directly and the
   exec child journals a plain user note without the receipt; the durable
   delivery record, not that note, is what makes a started turn's receipt
   survive a restart. The bound is at-most-once within the recorded
   journal window — see the honest limits below.

### Durable delivery journal

**Where it lives.** A dedicated locked segment journal at
`<session-root>/channel-deliveries/` (the same `LockedSegmentWriter`
discipline as the `hook-receipts/` and `goals/` side journals, with its
sibling `<dir>.lock` lock). It is not the session's main `segments/`
journal, so `wisp replay` does not show it, and the host writes it without
racing the loop's own single writer.

**Record.** One `EventKind::Custom` envelope per delivery:

- schema tag `eve/channel-delivery-v0`, followed by `\n` and one flat JSON
  object with exact keys `v`, `session`, `receipt`, `state`;
- plugin provenance `channels`, schema version `V0`, the derived channel
  session id, branch `channel`, and a dense per-journal sequence from the
  segment writer;
- `v` is `1`; `session` is the record's session id (matching the
  journal's session); `receipt` is the platform receipt token; `state` is
  the closed delivery state `started`, `steered`, or `queued`
  (`DeliveryState::Queued` is part of the vocabulary for a future host
  policy; the v0 host never writes it).

**Key.** The journal is per session and the conversation key's
`<adapter>:<scope>` is folded into the derived session id, while the
platform receipt is already adapter-scoped (`discord:<message id>`,
`slack:Ev123`, …). The lookup key is therefore the pair
`(session, receipt)` — the `<adapter>-<scope>-receipt` identity — and a
record states that pair plus its delivery state.

**Bounds.**

| bound | value | behaviour past the bound |
| --- | --- | --- |
| record payload (flat JSON) | `MAX_DELIVERY_BYTES` = 1024 bytes | append refuses; never writes a partial record |
| receipt | 1..=128 bytes, no whitespace or NUL | append and parse refuse |
| session | the journal's own `SessionId`, exact match | foreign-session records are malformed |
| records per session | `MAX_SESSION_DELIVERIES` = 4096 | append refuses once the journal holds 4096 records |
| segment size | 1 MiB | the segment writer rolls over (never splits a frame) |
| journal budget | 8 MiB | measured against the journal directory itself (the rooted quota call), not the shared session root — the WISP-43 lesson: an unrooted quota scan would spend the budget on the turn journal beside it |

A malformed or foreign-session record is an error on replay, never read
as an empty record or silently skipped.

**Write order (write-ahead).** The record is committed before the turn
becomes visible:

- an **idle** delivery validates the turn, checks the journal for a
  recorded receipt, appends and commits the `started` record, and only
  then spawns the `wisp exec` child;
- a **busy** delivery appends and commits the `steered` record before the
  `steer.inbox` line is appended.

A journal open or append failure returns `Err` and starts nothing and
writes no inbox line; the receipt is not recorded in memory either. The
journal is append-only: if the child spawn or the inbox append fails after
the record commits, that failure is still returned as `Err` but the record
remains and the receipt stays consumed — a redelivery returns the recorded
state instead of trying again. That is at-most-once, not at-least-once: a
recorded receipt is never applied twice even when the visible step after
it failed.

**Reading on redelivery.** On the first `deliver` for a session in a host
process the host replays `<root>/channel-deliveries/` lock-free through
the same session-scoped replay as the hook receipts. A missing journal
directory reads as empty. If the journal exists but cannot be read or
holds a malformed record, delivery fails closed with `Err` (starts
nothing) rather than guessing the receipt is new.

**Honest limits.**

- **At-most-once only within the recorded journal window.** Once the
  4096-record cap or 8 MiB budget refuses a new record, further deliveries
  fail rather than dedupe; there is no compaction or retention policy.
- **No outbound queue or spool.** This journal records inbound delivery
  receipts; replies still have no durable queue, retry, or spool.
- **No cross-host coordination.** Two host processes on the same session
  directory conflict on the segment writer's sibling lock; the loser's
  append fails closed. There is no distributed lock, no shared clock, and
  no coordination across machines.
- **No tenant or tamper evidence.** The journal is a local file under the
  operator's own session root, not a tamper-evident or replicated ledger.

**Delivery state table.** The host returns one of the seam's
`DeliveryState` values:

| Session state | Host action | Returned |
|---|---|---|
| idle (no active turn child) | create `<root>`, spawn `wisp exec` with the prompt | `DeliveryState::Started` |
| running (an active turn child) | append one `eve/steer-v0` line to `<root>/steer.inbox` addressed to the session, token = the receipt | `DeliveryState::Steered` |
| — | no v0 host path returns `DeliveryState::Queued` | — |

The busy path writes exactly what `wisp steer` writes
(`docs/design/steer-inbox-v0.md`): the running child reads
`steer.inbox` during the turn and carries the prompt into the live
follow-up chain, or leaves it for its next turn. Writing the inbox is
*said*, not *delivered*; the child's `eve/chat-steer-v0` note is the
delivery receipt, as the steer contract states. An inbox write failure
returns `Err` and does not record the receipt.

`DeliveryState::Queued` remains part of the seam for a host with an
in-memory queue policy (as `wisp serve`'s `"queue"` turnPolicy has); the
v0 channel host has no turn-policy field on the seam and never returns
it.

### `SessionSink::decide`

An approval click from the adapter is a `ChannelDecision { session_id,
qid, allow, answer, receipt }`. The host settles it through the same UI
answer file `wisp answer` writes:

1. Validate the session id, the qid (`1..=64` bytes of printable ASCII
   with no whitespace, colon, or NUL), and the receipt.
2. Read `<root>/ui.outbox` with the existing inbox reader. The decision
   is accepted only when the outbox holds a request with that exact
   `qid` **and** that session id, and the request's method line is a
   park this decision can settle: `confirm` for a consent decision or
   `question` for an `ask_question` park. A missing outbox, an unknown
   qid, a qid from another session, and a `notify` notice are all
   refused with `Err` — a forged or stale button cannot consent to a
   later question.
3. Match the decision to the park: a `confirm` park requires
   `answer: None` and uses `allow` (`y`/`n`); a `question` park requires
   `answer: Some(text)` — non-empty after trimming, at most 4096 bytes,
   with control characters other than newline and tab refused — and
   ignores `allow`. A `confirm` with answer text or a `question` without
   an answer text is refused before anything is written. The adapters
   currently map button clicks and comment replies to consent
   (`allow`, `answer: None`): Discord/Slack components, Telegram
   `callback_query` presses, the GitHub, Linear, and Teams comment/message
   reply approval grammar, and the Twilio SMS approval keyword; a question answer is seam
   work for platform question prompts, not a shipped question UI.
4. Read `<root>/ui.inbox`. If a well-formed answer for that session and
   qid is already present (`y`/`n` for `confirm`; any non-empty text for
   `question`), return `Ok(())` without appending (idempotent, and the
   duplicate decision receipt is recorded in memory).
5. Otherwise append one `eve/ui-answer-v0` line via the existing
   `corelib::inbox::append_ui_answer` with token = qid, session =
   `session_id`, and text `y`/`n` (confirm) or the trimmed answer text
   (question) — byte-for-byte the line `wisp answer --dir <root>
   --session <session_id> <qid> y|n` or `wisp answer --dir <root>
   --session <session_id> --text <answer> <qid>` writes.

The parked exec child (waiting under `WISP_WEB_UI_APPROVAL=1`) reads the
answer file, matches session id and qid, and resumes or denies through
the session's own approval gate, delivering a question answer to the
model as the tool result. The answer file says yes or no, or carries the
question's text; the session still decides what yes means. Decision
receipts are remembered per session in process; a duplicate click returns
`Ok(())` without reading or writing again. There is no journal note for a
decision; the durable idempotence check is the answer file itself.

## Outbound replies

When a turn child settles, the host reads its `eve/final-result-v0`
object and derives at most one reply:

| Final result | Reply text |
|---|---|
| `completed` or `partial` with a non-empty `reply` | the reply verbatim |
| `completed` or `partial` with no/empty `reply` | no outbound message |
| `failed` or `cancelled` | `wisp: <error>` when `error` is non-empty, else `wisp: turn <outcome>` |
| unreadable, oversized, or schema-less output | `wisp: turn failed (no final result)` |

The text is bounded to 16 KiB (`\n…[truncated]` marker on a UTF-8
boundary), then the host builds:

```rust
ChannelReply {
    conversation,          // the conversation key of the turn that started the run
    session_id,            // the derived session id
    route,                 // derived from the conversation key (below)
    text,
}
```

**Route derivation.** `ChannelTurn` carries no route, so the host
derives it from the conversation key contract:

- `slack:thread:<channel>.<thread_ts>` and
  `telegram:thread:<chat id>.<message_thread_id>` become
  `<channel>:<thread_ts>` / `<chat id>:<message_thread_id>` (split at the
  first `.`);
- every other key (`discord:dm:<id>`, `discord:channel:<id>`,
  `discord:thread:<id>`, `slack:dm:<id>`, `slack:channel:<id>`,
  `telegram:dm:<chat id>`, `telegram:channel:<chat id>`,
  `github:channel:<owner>/<repo>#<number>`,
  `linear:channel:<TEAM>/<issue-uuid>`, `twilio:dm:<from>.<to>`, and
  `teams:dm|channel:<conversation id>`) becomes `<id>`.

This is the inverse of `channels::address::ConversationKey::route()` and
is pinned by a unit test against the address constructor, so a third
adapter/reply shape cannot silently disagree.

**Host cadence.** The settled reply is placed on a single in-process
FIFO channel consumed by the `channels serve` foreground loop; the loop
calls `adapter.deliver(&reply)` once per reply, on the main thread, in
settlement order. If `deliver` returns `Err`, the host logs the reason
and continues; there is no retry, no backoff, no spool, and no durable
queue. A process exit drops queued replies. A turn is settled when the
child exits and its reply is enqueued, not when the platform accepts
the send. One reply is sent per settled turn child; a steered message
joins that child's turn and does not produce a separate reply.

## Outbound transport

`crates/cli/src/channel_http.rs` ships `RealHttpTransport`, the real
implementation of `channels::http::HttpTransport`, wired into the
adapter start path (`post`, default `api_base`, and a stderr log seam).
The provider crate's locked `rustls = "0.23"` and `webpki-roots = "0.26"`
are reused; no new crate is added.

- **Request.** One absolute `http://` or `https://` JSON or form-encoded
  `POST`: `POST <path> HTTP/1.1` with `Host`,
  `Content-Type: application/json` (`post_json`) or
  `application/x-www-form-urlencoded` (`post_form`, used by Twilio's
  Messages API), `Content-Length`, `Connection: close`, then the adapter's
  headers.
  The URL and every header are validated before any socket is opened:
  whitespace/control characters and fragments are refused in the URL,
  a header that fails `Header::is_writable()` (notably a newline) is
  refused, transport-owned header names (`Host`, `Content-Type`,
  `Content-Length`, `Connection`, `Transfer-Encoding`) are refused from
  adapters, and a body over 256 KiB (`http::MAX_REQUEST_BYTES`) is
  refused. Each refusal is a transport failure (`Err(String)`).
- **Deadline.** One 10-second deadline (`http::SEND_TIMEOUT`) covers
  address resolution, connect, TLS handshake, write, and read for the
  whole request. There is no retry and no redirect following: a `3xx`
  is a non-2xx outcome.
- **TLS.** `https://` upgrades the std `TcpStream` with rustls 0.23,
  SNI and hostname/IP verification against the Mozilla root bundle from
  `webpki-roots` 0.26. No custom root environment is read by this
  transport in v0 (loopback tests use `http://`).
- **Response.** The raw response is read with a 16 KiB header cap and
  the 256 KiB body cap (`http::MAX_RESPONSE_BYTES`), stopping at
  `Content-Length` when present and otherwise reading to EOF (the
  request asked for `Connection: close`). `channels::http::parse_response`
  parses the status line, dechunks a chunked body, and enforces the
  body bound. An oversized, malformed, truncated, timed-out, or
  connection-failed response is `Err(String)`.
- **Three outcomes stay distinct.** A connect/TLS/timeout/oversized/
  malformed failure is `Err(String)`; a non-2xx status is
  `Ok(HttpResponse { status, body })`; a `2xx` with Slack's or
  Telegram's `{"ok":false}`, Linear's GraphQL `errors` or
  `commentCreate.success:false`, is `Ok(HttpResponse)` that the adapter
  refuses. The adapters report each in their own words and never retry.

`--api-base` can point the adapter at a loopback HTTP server for tests
and for an operator's proxy; the transport itself never retries or
queues.

## What this is not

- **Not a sandbox or multi-tenant service.** See the honesty bounds: the
  owner gate admits a turn, and the turn runs with the operator's full
  authority.
- **Not a durable outbound delivery log.** There is no outbound queue,
  spool, retry, or backoff; a reply that fails to send is logged and gone.
  Inbound receipts are journaled in `<session-root>/channel-deliveries/`
  (§ Durable delivery journal) for at-most-once dedupe only — the record
  stores the session, receipt, and delivery state, not the prompt or a
  replayable event.
- **Not streaming.** No partial tokens, progress edits, or typing
  indicators go out; one settled reply per turn is all the host sends.
- **Not a button poster.** The adapters parse approval components and
  the host settles a valid `qid` from the session's outbox, but v0/v1/v2
  do not automatically post an approval card with
  `wisp-approve:<qid>` / `wisp-deny:<qid>` components or Telegram inline
  keyboards; the turn output is text only. Posting approval prompts to
  the platform is not shipped.
- **At-most-once, not exactly-once.** Started and steered receipts both
  survive a host restart through the delivery journal, but a journal
  record committed before a failed spawn or inbox append consumes the
  receipt without delivering the turn, and the journal is capped by its
  record cap and budget rather than compacted.
- **Not a hosted daemon.** Foreground only, no restart, no lock file;
  stopping `serve` does not cancel an in-flight `wisp exec` child, which
  may finish its turn and journal its events with its reply going
  nowhere.
- **Not eve protocol compatible.** Wire identities, route keys, and
  answer files are wisp's own; see [`channels-v0.md`](channels-v0.md).

## Proves it shipped

- `crates/cli/src/channel_host.rs` (module tests) — idle deliver starts a
  turn and returns `Started`; busy deliver writes `steer.inbox` with the
  receipt token and returns `Steered` while the first turn is active;
  the inbox round-trips through the existing `read_from` reader; a
  duplicate receipt returns the recorded state without a second append
  or spawn; a journaled `eve/chat-steer-v0` receipt is recognized after
  a restart-like new host without touching the inbox; a started turn's
  `eve/channel-delivery-v0` record is already journaled when the turn
  child spawns; a fresh host over the same session root returns the
  recorded `Started` or `Steered` state for a redelivered receipt
  without a second turn or inbox line; a journal write failure and an
  unreadable journal fail closed without starting anything, and an
  inbox failure returns `Err` without a second turn; prompt, session
  id, receipt, and conversation refusals write nothing; `decide` writes
  the exact `ui.inbox` answer line and round-trips through
  `read_ui_answers_from`; unknown, foreign-session, and `notify` qids
  are refused; a duplicate decision is idempotent; final-result text
  selection and 16 KiB truncation; route derivation round-trips every
  `ConversationKey` shape including Telegram DM/channel/topic threads,
  GitHub repository-issue routes, Linear issue keys, Twilio from/to
  keys, and Teams conversation ids; Telegram, GitHub, Linear, Twilio, and
  Teams turns start sessions and queue their routes.
- `crates/cli/src/channel_delivery.rs` (module tests) — record encode /
  decode round-trips `started`/`steered`/`queued`, malformed records
  (bad version, unknown or missing keys, bad state, foreign session,
  bad receipt) are refused, the per-session record cap and oversized
  receipt/foreign-session appends write nothing, and a missing journal
  reads as empty.
- `crates/cli/src/channel_http.rs` (module tests) — loopback std
  `TcpListener` checks for 2xx, non-2xx, `{"ok":false}`, malformed and
  oversized responses, a short injected deadline, a body over the
  request cap, and a newline header refused before any connection; the
  real transport delivers a Slack `chat.postMessage` and a Twilio
  form-encoded `Messages.json` request through `deliver` to loopback
  receivers, and reports a JSON refusal or non-2xx as an error.
- `crates/cli/src/channel_cli.rs` (module tests) — serve plan parsing,
  adapter/flag refusals, per-adapter required variable names checked
  through an injected lookup (never values), and the eleven-adapter listing
  checks.
- `crates/cli/tests/channels.rs` — the shipped binary: eleven-adapter
  `channels list`, `channels --help` / serve usage, missing-environment
  refusals exit `2` naming only the variables (no value ever printed),
  discord-only `--port` refusal, and end-to-end `channels serve
  slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall --demo` runs
  receiving a signed Slack event, Telegram secret-header update, signed
  GitHub issue comment, signed Linear comment, signed Twilio SMS, signed
  Teams activity, signed Chat SDK envelope, signed iMessage webhook, or
  signed Board event and posting `chat.postMessage`, `sendMessage`, the
  issue comment, the Linear `commentCreate` mutation, the Twilio
  `Messages.json` form, a Bot Framework connector activity, a Chat SDK
  `{conversation, text}` JSON reply, a `message.parts` JSON reply, or an
  `{re, text}` `POST /messages` reply through the real HTTP transport to a
  loopback receiver, with the derived session root created on disk.
