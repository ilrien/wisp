# Channels v0 — Discord and Slack adapters over one seam

Status: implemented contract. `crates/channels` holds the first two messaging
adapters — a Discord gateway channel and a Slack webhook receiver — over one
typed seam in `looplib::channel`. The seam is the deliverable: both adapters
produce the *same* address and approval values, so a third adapter is a
mapping table and a transport, not a new contract. Telegram and GitHub
mention adapters extend the same seam in
[`channels-v1.md`](channels-v1.md), and Linear and Twilio SMS extend it in
[`channels-v2.md`](channels-v2.md); the host half — the `SessionSink`
implementation, the real outbound `HttpTransport`, and `wisp channels serve`
— lives in `crates/cli` and is specified in
[`channels-host-v0.md`](channels-host-v0.md).

## Honesty bounds

- **Ambient user authority.** A channel message becomes a turn in a local
  session, and that turn's tools run as the operator's own OS user with the
  operator's authority — exactly as `wisp exec` does. The adapters add a
  transport and an address map. They add no isolation, no per-user
  confinement, no tenancy, and no credential vault.
- **One operator per adapter.** Every adapter carries an owner gate: a
  message, command, or component interaction from anyone but the owner is
  dropped before it becomes a turn. `wisp` is a single-operator harness;
  a multi-user deployment is a different service boundary
  (`docs/design/web-hosted-boundary-v0.md`) and is not implemented here.
- **Secrets by environment variable name.** Configuration carries the *name*
  of the variable holding a token or secret, never the value. No adapter
  reads, logs, echoes, or journals a token, and `wisp channels list` prints a
  variable as set or unset and nothing else.
- **No live provider calls in tests.** Discord is exercised against scripted
  gateway frames through the injected `Stream` seam; Slack, Telegram,
  GitHub, Linear, and Twilio against a loopback HTTP receiver on `127.0.0.1`
  with fixture transports and injected clocks. Nothing in the gate suite
  reaches the internet.
- **Not eve's adapter surface.** The mapping rules follow eve's channel
  semantics where they are observable (owner addressing, thread continuation,
  button approvals), but the wire identities, receipt tokens, and session
  addressing are wisp's own. Nothing here claims eve protocol compatibility.

## The seam

`looplib::channel::Channel` is the host-side handle for one adapter:

```rust
pub trait Channel: core::fmt::Debug + pluginapi::registry::Disposable {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String>;
    fn describe(&self) -> String;
    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String>;
}
```

`start` runs the adapter's loop in a thread and returns once it is running.
`deliver` is the adapter's one outbound method: the host hands it a
`ChannelReply` for a conversation the adapter owns and the adapter performs
the platform send. An adapter that cannot send answers `Err` with a bounded
reason; the host logs it and continues (a reply is not a turn's settlement).

The session side is a trait too, so the mapping layer stays free of session
policy and `crates/channels` keeps no `corelib` dependency:

```rust
pub trait SessionSink: Send + Sync {
    fn deliver(&self, turn: &ChannelTurn) -> Result<DeliveryState, String>;
    fn decide(&self, decision: &ChannelDecision) -> Result<(), String>;
}

pub enum DeliveryState { Started, Queued, Steered }
```

`SessionSink` is implemented by the host, not by `crates/channels`. v0's
host implementation (`crates/cli`, see
[`channels-host-v0.md`](channels-host-v0.md)) writes the existing
supervisor seams — the session's steer inbox
(`docs/design/steer-inbox-v0.md`) and the UI answer file (`wisp answer`) —
and starts a headless turn child for an idle session. The adapters never
learn which implementation they have: a sink that returns
`DeliveryState::Started` for every turn is as valid as one that steers
into a running turn, and the adapter reports what it was told.

## Identity mapping

Both adapters build their address through one function in
`channels::address`, and that shared function is the contract:

```
conversation_key = "<channel>:<scope>:<id>"
```

- `<channel>` is the adapter name, `discord` or `slack`.
- `<scope>` is `dm`, `channel`, or `thread`.
- `<id>` is the platform's own conversation identifier: for Discord the
  channel id (DM and channel scopes) or the thread id; for Slack the channel
  id plus, in thread scope, the thread's parent timestamp. An id that fails
  the identifier syntax (`corelib::ids`: printable ASCII, no quote or
  backslash, non-empty) refuses the event rather than being escaped, so a
  key can never need quoting or carry a delimiter.

The session that carries the conversation is a pure function of the key:

```
session_id = "<channel>-<scope>-<digest>"
digest     = 32 lowercase hex characters of FNV-1a-128(conversation_key)
```

The result always satisfies `SessionId`'s syntax and the 128-byte cap, is
readable enough to tell a Discord thread from a Slack DM at a glance, and is
stable across restarts and machines — the same conversation addresses the
same session on both sides of a reconnect. Two different keys colliding
needs a 128-bit FNV collision; the adapter does not consult the journal to
disambiguate, and a collision would address one conversation's session from
another (documented, not defended against — the digest is an identity, not a
credential boundary).

**Receipts.** Every inbound turn carries a receipt token, and every approval
interaction carries a question id (`qid`). The receipt token is the
adapter-scoped event identity:

- Discord: `discord:<message id>`
- Slack: `slack:<event_id>` (the Events API's own `event_id`)

and a decision's `qid` is the park id the session published to its outbox —
never a platform token and never a message id. The host refuses a decision
whose `qid` does not name a park in the addressed session, so a forged or
stale button cannot consent to a later question.

## Discord adapter

`channels::gateway` runs a synchronous gateway loop on its own thread with an
injected `Stream` for tests and `tungstenite` in production.

- **Identify and resume.** First connection sends `op 2` (intents `513`:
  guild messages plus direct messages); after a `READY` the loop remembers
  the session id and sequence and later connections send `op 6` with both.
- **Heartbeat.** `op 10` supplies `heartbeat_interval`; the loop sends `op 1`
  with the last sequence at that cadence and resets the timer on any frame.
- **Close-code policy.** `4013`/`4014` (invalid intents / disallowed intents)
  are portal errors that no reconnect can fix: the loop logs and returns.
  `4004` (authentication failed) and `4010` (invalid shard) are fatal for the
  process: the loop logs and exits non-zero. Every other close reconnects
  after a fixed 5-second backoff, keeping the session id and sequence, so a
  transient drop resumes rather than replaying.

**Message-create mapping.** A `MESSAGE_CREATE` becomes a `ChannelTurn` only
when all of these hold; the first failure drops the event silently:

| Rule | Drop condition |
|---|---|
| Author is not a bot | `author.bot == true` |
| Author is the owner | `author.id != <owner env value>` |
| Content is a prompt | trimmed content is empty, longer than 8192 bytes, or carries a NUL |

and one of these addressing rules applies:

| Conversation | Address | Why it is a turn |
|---|---|---|
| Direct message (`channel.type == 1`) | `discord:dm:<channel id>` | a DM is addressed to the bot by construction |
| Thread (`thread id` present, or channel type `11`/`12`, or a channel previously resolved as a thread) | `discord:thread:<thread id>` | the conversation continues the bot's thread |
| Guild channel, bot mentioned | `discord:channel:<channel id>` | an explicit mention is an address |
| Guild channel, no mention | — | ambient guild chatter is not a turn |

The prompt is the message content with the bot's own mention (`<@id>` or
`<@!id>`) removed, then trimmed. Channel type is resolved once per channel id
through the injected `fetch_channel_type` seam and cached (unresolved ids are
cached as unresolved), so a reconnect does not re-query a channel whose type
never changes.

**Interaction surface.** An `INTERACTION_CREATE` of type `2` (component) or
`3` (component, deferred) carrying an approval component becomes a
`ChannelDecision` when the owner gate passes. The component's `custom_id`
grammar is the only approval transport:

```
wisp-approve:<qid>     -> ChannelDecision { allow: true }
wisp-deny:<qid>        -> ChannelDecision { allow: false }
```

`<qid>` is the session's park id, ≤ 64 bytes of printable ASCII with no
whitespace, colon, or NUL. A `custom_id` outside this grammar — a foreign
button, a slash-command value, a malformed id — yields no decision. This is
deliberate: the adapter must not infer consent from a click it does not
understand. Types `4` and `5` (autocomplete and modal submit) are forwarded to
the raw `on_interaction` callback as before.

## Slack adapter

`channels::slack` is a loopback HTTP receiver plus an outbound sender, both
behind injected transports (`tungstenite`-free: the receiver owns its own
`TcpListener`).

- **Receiver routes.** `POST /slack/events` accepts an Events API payload.
  The listener binds `127.0.0.1` only and is started with an ephemeral port;
  the port is the operator's to forward, and the adapter never binds another
  interface.
- **URL verification.** A `url_verification` payload answers `200` with
  `{"challenge":"<echoed value>"}`. The challenge is echoed verbatim, bounded
  at 2048 bytes with no control characters; anything else is `400`.
- **Signature verification.** Every request must carry
  `X-Slack-Request-Timestamp` and `X-Slack-Signature`. The timestamp must be
  within 300 seconds of the receiver's injected clock (older or skewed is
  `401`), and the signature must equal
  `v0=` + lowercase hex HMAC-SHA256 over `v0:<timestamp>:<raw body>` keyed by
  `SLACK_SIGNING_SECRET`. Comparison is byte-wise over equal-length strings
  and the receiver records only that it refused — never the presented value.
  A missing secret in the environment refuses every request: the receiver
  does not fall back to unsigned mode.
- **`event_callback` mapping.** The event must be `message` or `app_mention`
  with no `bot_id`, no `subtype`, and `user` equal to the owner. Address:

| Event | Address |
|---|---|
| `team`/`channel_type == "im"` | `slack:dm:<channel>` |
| `thread_ts` present and different from `ts` | `slack:thread:<channel>.<thread_ts>` |
| otherwise | `slack:channel:<channel>` |

  Text is the event text with the bot's mention (`<@BOTID>`) removed, trimmed,
  bounded like Discord's. An edit echo (`subtype` present) is ignored: only
  the first delivery of an event is a turn, and a retry (`X-Slack-Retry-Num`
  present) is acknowledged with `200` and dropped rather than re-run.
- **Approvals.** A `block_actions` interaction becomes a `ChannelDecision` on
  the same `wisp-approve:<qid>` / `wisp-deny:<qid>` grammar, read from
  `actions[0].action_id`. The decision addresses the conversation the block
  was posted in (a thread when `container.thread_ts` or `message_ts` names
  one) and carries `trigger_id` as its receipt. A stranger's action or a
  foreign `action_id` yields no decision.
- **Acknowledge before delivering.** Slack expects a `200` within three
  seconds, so the receiver answers `200 {"ok":true}` first and hands the turn
  to the sink on a worker thread. A sink failure is logged through the
  adapter's log seam and does not change the already-sent `200`, so the
  platform never redelivers a turn the host has already attempted.
- **Outbound.** `deliver` posts a reply through the injected transport to the
  `ChannelReply.route` the turn carried (`<channel>` or `<channel>:<thread_ts>`),
  as `chat.postMessage` with the thread's `thread_ts` when the route names one.
  A send failure is reported to the host and never retried by the adapter.

## The outbound transport seam

`crates/channels` ships the trait, the request/response contract, and a
recording sender for tests; it compiles no network client itself. The real
sender lives in `crates/cli` (`RealHttpTransport`, wired into the adapter
start path) behind the same trait and is specified in
[`channels-host-v0.md`](channels-host-v0.md): std TCP plus rustls for
`https://`, the 10-second deadline, the 256 KiB response cap, no retry,
and the three distinct outcomes below. The gates prove the transport
contract against loopback receivers and the real sender against a
loopback HTTP receiver, never a live platform round trip.

```rust
pub trait HttpTransport: core::fmt::Debug + Send + Sync {
    fn post_json(&self, url: &str, headers: &[Header], body: &str)
        -> Result<HttpResponse, String>;
}
```

**Request shape.** One JSON POST. `url` is absolute (`http://` or `https://`)
with an optional port and path; `headers` are name/value pairs the adapter
composes (authorization, content type), and `body` is a serialized JSON object.
Adapters never see sockets, TLS, retries, or redirects: the transport owns all
of that, and the adapter only chooses the URL and the headers.

**Response shape.** `HttpResponse { status, body }`, where `body` is capped at
256 KiB. A sender that reads a larger body, a chunked body past the cap, or a
malformed status line answers `Err` — never a synthetic status. Slack's
`200 {"ok":false}` is a refusal, so `HttpResponse::json_ok` is consulted as
well as `status`.

**Error taxonomy.** The three outcomes an adapter branches on:

| Outcome | How it is reported | What the adapter does |
|---|---|---|
| Transport failure (connect, TLS, timeout, oversized or malformed response) | `Err(String)` from `post_json` | report the reason, no retry |
| Non-2xx status | `Ok(HttpResponse)` with `status` outside 2xx | report the status, no retry |
| 2xx with a JSON refusal (`{"ok":false}`) | `Ok(HttpResponse)` that fails `json_ok` | report the `error` member, no retry |

**Timeout and backoff.** The sender applies a connect and read deadline of
10 seconds per request (`http::SEND_TIMEOUT`) and performs no retry of its own.
The adapter performs none either: an outbound reply that fails is reported to
the host, which owns whatever cadence a future delivery queue uses. Backoff is
therefore a host concern and is not part of this crate's behavior.

**Fixture sender.** `testsupport::RecordingTransport` records every request
(URL, headers, body) and answers from a scripted queue, so an outbound test
asserts on the exact send: Discord's channel and message reference, Slack's
channel and `thread_ts`, and the header carrying the credential. It refuses a
header with a newline, the same rule the real sender must apply, so a fixture
cannot pass a request the wire contract forbids.

## Trust gate

Both adapters resolve the owner the same way: the environment variable named
by the adapter's configuration (`WISP_DISCORD_OWNER_ID`,
`WISP_SLACK_OWNER_ID`), read once at start. An unset or empty owner variable refuses to start with a
reason — a channel with no owner gate would accept every message it can see,
which is the one failure mode this seam exists to prevent. A set-but-wrong
variable is the operator's to correct; the adapter only ever compares.

The owner token is compared by exact string equality after the platform's own
typing, and nothing else in the payload can widen it: guild membership roles,
Slack workspace admins, and thread participants are not consulted.

## Failure and retry semantics

| Event | Behavior |
|---|---|
| Gateway close `4013`, `4014` | log, stop the loop, `start` already returned |
| Gateway close `4004`, `4010` | log, exit the process non-zero |
| Any other gateway close, or a connect/read error | sleep 5s, reconnect, resume with the stored session id and sequence |
| Heartbeat write failure | treated as a broken stream: reconnect |
| Inbound turn whose sink errors | logged; for Slack the `200` already went out, for Discord nothing is sent |
| Outbound reply the transport rejects | logged; no adapter-level retry (the host may re-deliver) |
| Slack request with a missing or wrong signature | `401`, no delivery, no diagnostic carrying the presented value |
| Slack request older than 300 seconds | `401` (replay window) |
| Slack payload over 256 KiB | `413`, no parsing |
| Unknown route or method | `404`/`405`, never a silent 200 |
| Malformed JSON body | `400`, no delivery |
| Duplicate platform delivery (Slack retry) | `200`, dropped, not re-run |

The adapters have no queue and no spool. Delivery state lives in the session
sink; an adapter that stops loses only what was never handed to it.

## Configuration surface

Adapters are configured by environment variable name, never by value:

| Adapter | Variable | Meaning |
|---|---|---|
| discord | `WISP_DISCORD_TOKEN` (name configurable) | bot token |
| discord | `WISP_DISCORD_OWNER_ID` (name configurable) | owner user id |
| slack | `WISP_SLACK_SIGNING_SECRET` (name configurable) | request signing secret |
| slack | `WISP_SLACK_BOT_TOKEN` (name configurable) | `chat.postMessage` token |
| slack | `WISP_SLACK_OWNER_ID` (name configurable) | owner user id |

`wisp channels list` prints one line per adapter — its name, the `describe`
string the adapter serves, and each configured variable marked `set` or
`unset` (never its value) — and exits 0: the listing reports configuration
state, it does not require it. Usage errors exit 2 and `--help` prints the
usage line. It performs no network call and starts no loop.

`wisp channels serve <discord|slack|telegram|github|linear|twilio|teams> --dir
<channels-dir> [--api-base <url>] [--port <port>] [--demo]` starts one
adapter foreground with the host `SessionSink` and the real outbound
transport. Telegram and GitHub variables and startup lines are listed in
[`channels-v1.md`](channels-v1.md), and Linear and Twilio variables and
startup lines are listed in [`channels-v2.md`](channels-v2.md); the command
and exit-code contract are unchanged. Required variables are checked before
any listener, gateway, or session directory is touched; a missing or empty
one exits 2 naming the variable only. See
[`channels-host-v0.md`](channels-host-v0.md) for the runtime,
delivery-state, decision, reply, and exit-code contract.

## What this is not

- **Not a sandbox.** A channel turn runs with the operator's full authority.
  There is no per-conversation confinement, no read-only mode, and no
  difference in tool policy between a DM and a public channel beyond the
  owner gate that admitted it.
- **Not multi-tenant.** One owner per adapter. A shared bot serving several
  people is not supported, and the owner gate is the whole of the trust model.
- **Not a durable delivery log.** There is no adapter journal and no replay:
  the session's own journal is the record of what ran, and an event that was
  dropped at the adapter left no trace there.
- **Not a hosted service.** The Slack receiver is loopback-only; exposing it
  is the operator's tunnel or reverse proxy, and phase-1 has no TLS, no
  request logging, and no rate limiting beyond the size and signature bounds
  above. The Telegram and GitHub receivers in
  [`channels-v1.md`](channels-v1.md) and the Linear and Twilio receivers in
  [`channels-v2.md`](channels-v2.md) keep the same bound. `wisp channels
  serve` is a foreground process with no daemon or restart, and its host adds
  no delivery queue, retry, or outbound streaming
  (`docs/design/channels-host-v0.md`).
- **Not eve protocol compatible.** Eve's channel adapters share semantics,
  not a wire contract; the approval `custom_id` grammar, receipt tokens, and
  session ids here are wisp's.

## Proves it shipped

Contract-level conformance lives in `crates/channels/tests/`:

- `identity.rs` — the cross-adapter proof: structurally corresponding Discord
  and Slack events produce conversation keys that differ only in the adapter
  name, the same session-id derivation shape, the same receipt scoping, and
  the same approval grammar and `qid` extraction, so the two adapters cannot
  drift apart.
- `discord_turn.rs` — DM, thread, and mention turns; a guild message without a
  mention, a bot author, a stranger, empty, NUL and oversized prompts, and an
  injected sink that receives exactly the owner's turns with receipt tokens.
- `discord_decision.rs` — approve and deny components reach the sink as
  decisions; a stranger's click, a foreign `custom_id`, an autocomplete, and a
  modal submit never do; a DM component addresses the DM session.
- `gateway_seam.rs` — a retryable close reconnects and resumes with an
  `op 6` carrying the gateway session id and sequence, `RESUMED` is logged, a
  portal error (`4013`/`4014`) stops the loop without reconnecting, a sink
  failure is logged while the loop continues, and heartbeats follow the
  hello interval.
- `slack_receiver.rs` — a real loopback receiver: challenge echo, a signed
  message, thread reply, DM, mention, and block-action approval; unsigned,
  wrong-signature, stale-timestamp, oversized, malformed, unknown-route,
  wrong-method, and retry requests behave as the table above says; a bot
  message, an edit echo, and a stranger are acknowledged and dropped; the
  receiver acknowledges before delivery and logs a sink failure.
- `outbound.rs` — both adapters' `deliver` go through a recording fixture
  sender: Discord posts to `/api/v10/channels/<id>/messages` with the message
  reference for a thread route, Slack posts `chat.postMessage` with
  `thread_ts` from the route, a non-2xx, a JSON refusal, and a transport
  failure are three distinct errors, a header carrying a newline is refused
  before any send, and `start` refuses without the owner gate, the signing
  secret, or a sink.
- Module unit tests (`src/address.rs`, `src/http.rs`, `src/sign.rs`) pin the
  identifier boundaries, the `custom_id` grammar, URL and bounded-response
  parsing, header writability, SHA-256 against the NIST vectors, HMAC against
  RFC 4231, and the Slack `v0=` signature scheme and replay window.

The pre-existing gateway tests (`gateway.rs`, `owner.rs`, `interaction.rs`,
`cache.rs`) stay green: the raw string callbacks they assert are still the
gateway's edge (`EdgeSink`), and the typed seam is additive beside them.
`crates/looplib/tests/channel.rs` covers `deliver` on the trait.

The CLI listing and serve host are tested in `crates/cli/src/channel_cli.rs`,
`crates/cli/src/channel_host.rs`, `crates/cli/src/channel_http.rs`, and
`crates/cli/tests/channels.rs` (rendering with an injected variable lookup,
env-name reuse, distinct exit codes, no credential value in the output, the
host sink's inbox/answer-file round trips and delivery states, the real
outbound transport against loopback receivers, and `channels serve` refusing
a missing environment).

## Open gaps

- No slash commands: Discord `APPLICATION_COMMAND` and Slack `slash_commands`
  are not mapped in v0 (both arrive on the same seams and need a command
  registry decision first).
- No attachment, image, or file ingest: an attachment-only message has empty
  text and is dropped.
- No outbound streaming: a reply is sent once, when the turn settles, so a
  long turn is silent on the platform side.
- No outbound approval cards or buttons: the adapters parse
  `wisp-approve:<qid>` / `wisp-deny:<qid>` and the host settles a qid present
  in the session's outbox, but the host posts no message carrying those
  components in v0; turn output is text only.
- No host outbound delivery queue, retry, or backoff: a settled reply is
  queued only in process and delivered once; a send failure is logged, not
  retried. Started and steered receipts survive a host restart in the
  host's `eve/channel-delivery-v0` delivery journal
  (`channels-host-v0.md`), at-most-once within its cap and budget window.
- `wisp channels serve` is foreground-only with no daemon, supervisor, lock
  file, or auto-restart; stopping it does not cancel an in-flight turn child.
- No multi-tenant hosting, no receiver TLS, and no hosted deployment
  boundary; the receiver stays loopback-only and both adapters keep the one
  operator gate.
