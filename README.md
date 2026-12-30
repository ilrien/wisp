# Wisp

A Rust coding-agent harness with a local browser companion, a
line-oriented CLI for pipes and automation, and an explicit terminal surface
for operators who want it. The web direction is documented in
[`docs/design/web-companion-v0.md`](docs/design/web-companion-v0.md). The
fullscreen terminal surface returned on 2026-11-12 (per
`docs/design/tui-return-v0.md`); its earlier source and captures remain under
`archive/tui/retirement-20261029/` with pre-cut provenance.

A bare `wisp` on a terminal (stdin and stdout both tty) starts the local
browser companion and opens its private loopback URL in your default browser.
Keep Wisp running while using the page. If no tab appears, copy the entire
printed URL including the fragment into your browser. Set `EVE_NO_OPEN=1`
to skip automatic opening for both `wisp` and `wisp web`. `wisp tui` opens the fullscreen
terminal surface explicitly. `wisp chat`, a pipe, a redirect, and a script run
the line-oriented prompt loop, which prints one settled result per submitted
line, sends necessary questions and actionable errors to stderr, and never
emits an escape sequence, token animation, or live transcript. `wisp exec` runs
one pipe-safe one-shot turn.
For live prompts, `wisp exec` requires a selected provider. An explicit
`wisp exec --demo "hello"` runs a local echo.

`wisp web [workspace-root] [--port <port>]` starts the local browser
companion on `127.0.0.1` (port 4173 by default). It discovers immediate
project directories that contain an Wisp `segments/` journal, lists their
sessions, and replays the selected session's durable events. An HTTP prompt
submission starts the same `wisp exec` runtime for the selected `chat`
session. The web contract is in
[`docs/design/web-companion-v0.md`](docs/design/web-companion-v0.md).

`wisp serve [project-root] [--port <port>] [--demo] [--auth <shape>]` starts the
loopback session HTTP API on `127.0.0.1` (an ephemeral port by default): health and
info, session create, send with steer or queue turns, cancel, compact,
clear, end/reset, answering a parked approval or `ask_question` prompt,
installable tool stubs, and a resumable NDJSON event stream projected from
the session journal, authenticated with a per-process bearer token printed
at startup. Turn children park `ask` approvals and questions on the
session's `ui.outbox` and settle them through `ui.inbox` — the same file
`wisp answer` writes — so a headless `ask` turn no longer fails closed
before its deadline. It shares the session
runtime and journal with `wisp exec` and adds no new authority. The
contract is in
[`docs/design/session-http-api-v0.md`](docs/design/session-http-api-v0.md).
The optional `--auth <shape>` flag selects the route auth verifier in front of
route dispatch: the default loopback `bearer` token, `httpBasic` (env-named
user/password, constant-time compare), `issuer` (OIDC-style EdDSA JWT verified
against a static JWKS file or URL, Ed25519 only), or `placeholder` (named but
unconfigured, always rejects `401`). The verifier seam is fail-closed; no
hosted listener, session cookie, or OAuth flow ships with it. The contract is
in [`docs/design/route-auth-v0.md`](docs/design/route-auth-v0.md).
The same listener publishes the agent as an A2A v1.0 server: a public Agent
Card at `/.well-known/agent-card.json` and a bearer-authenticated JSON-RPC 2.0
endpoint at `POST /eve/v1/a2a` (`SendMessage`, `GetTask`, `CancelTask`) whose
contexts are durable wisp sessions and whose tasks are derived from the
session journal. Loopback only, no streaming or push notifications; the
contract is in
[`docs/design/a2a-server-v0.md`](docs/design/a2a-server-v0.md).
The same listener also publishes the agent as an MCP server over Streamable
HTTP at `POST /eve/v1/mcp`: `initialize`/`tools/list`/`tools/call` with four
tools (`agent_start`, `agent_get`, `agent_update`, `agent_cancel`) that start,
follow, continue, and cancel ordinary wisp turns whose invocation ids are
journaled session turns. Loopback, bearer token, stateless (no
`Mcp-Session-Id`, no SSE stream, no resources/prompts); the contract is in
[`docs/design/mcp-server-v0.md`](docs/design/mcp-server-v0.md).

`wisp acp [project-root] [--demo]` serves the project agent to an Agent
Client Protocol (ACP) client over stdio: newline-delimited JSON-RPC 2.0 on
stdin and stdout with `initialize`, `session/new`, `session/prompt`,
`session/cancel`, and `session/update` `agent_message_chunk` notifications
projected from the separate session journal. Each ACP session is a durable
wisp session root created by the same allocator `wisp serve` uses, and each
prompt is one ordinary exec turn. Stdout carries ACP messages only;
diagnostics go to stderr. Text prompts only; client filesystem/terminal
capabilities, client-provided MCP servers, session load/resume, and
`session/request_permission` are not shipped; `cwd` must be the project
root and turns run with ambient user authority. The contract is in
[`docs/design/acp-server-v0.md`](docs/design/acp-server-v0.md).

`wisp channels list` prints the messaging adapters (Discord gateway, Slack
webhook, Telegram webhook, GitHub mention webhook, Linear comment webhook,
Twilio SMS webhook, Microsoft Teams webhook, generic Chat SDK webhook,
iMessage/Linq webhook, Board webhook, Recall.ai meeting webhook), the
env-var names each reads marked set or unset (never the value), and its
`describe` string. All eleven adapters map platform events onto one typed
channel seam (turns addressed to session ids, owner-gated approvals keyed by
park id). `wisp channels serve
<discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall>
--dir <channels-dir>` starts one adapter foreground with the host
`SessionSink` (an idle conversation starts a headless turn child; a busy
one appends to `steer.inbox`; buttons and mention/keyword replies carrying
the approval grammar answer the parked qid through `ui.inbox`) and the real
outbound HTTP transport (std TCP plus rustls, 10-second deadline, no retry)
posting settled replies back to the platform. The Telegram, GitHub, Linear,
Twilio, and Teams receivers are loopback-only webhook listeners with
secret/HMAC verification; GitHub's, Linear's, and Teams' HITL path is a
mention comment or message carrying the approval grammar, and Twilio's is
an owner SMS whose body is the approval keyword, not a button. Teams
verifies the outgoing-webhook `Authorization: HMAC <base64>` HMAC-SHA256
header over the raw body and sends Bot Framework connector activities; Bot
Framework JWT validation and Adaptive Cards are not shipped. The generic
Chat SDK receiver is the catch-all for a custom chat client: it verifies
`X-Wisp-Signature: sha256=<hex>` HMAC-SHA256 over the raw body of a
documented JSON envelope (conversation, message id, author, text, optional
scope/kind, and a 300 s timestamp), maps it onto the same key/session/receipt
contract (`chatsdk:<scope>:<conversation id>`, `chatsdk:<message id>`) with
the shared approval grammar, and posts plain-text replies as JSON
`{conversation, text}` to the configured reply URL with an optional bearer
token; there is no vendor SDK, no attachment, no button beyond the approval
grammar, and no multi-tenant hosting. The iMessage adapter models Linq's
documented Standard Webhooks webhook (`webhook-id`, `webhook-timestamp`,
`webhook-signature: v1,<base64>` over `id.timestamp.raw body`, a `whsec_`
Base64 secret, and a 300 s replay window) for the `2026-02-03`
`message.received` payload, maps an owner-handle-gated event onto the same
key/session/receipt contract (`imessage:<dm|channel>:<chat id>`,
`imessage:<message id>`) with the shared approval grammar, and posts plain
text to `POST <base>/v3/chats/<chat id>/messages` with a bearer token;
tapbacks, attachments, typing indicators, edits, and group management are
not shipped. The Board adapter models the documented Vercel Board event
shape (`message.posted` with `message.id`/`re`/`text` and `actor.id`) as a
signed webhook (`X-Wisp-Signature: sha256=<hex>` HMAC-SHA256 over the raw
body with a 300 s `createdAt` window; the vendor's own wake is an empty
`POST /wake` pull, so the push transport is modelled), maps an
owner-actor-gated event onto the same key/session/receipt contract
(`board:thread:<root id>`, `board:<message id>`) with the shared approval
grammar, and posts plain text to the board's `POST <base>/messages` route
with a bearer token; attachments, labels, reactions, task routes, and
profile selection are not shipped. The Recall.ai meeting adapter verifies
Recall's documented workspace verification secret (`webhook-id`,
`webhook-timestamp`, `webhook-signature` — or the legacy `svix-*` header
set — over `id.timestamp.raw body` with a `whsec_` Base64 secret and a
300 s window), maps the owner participant's finalized `transcript.data`
utterances and `participant_events.chat_message` messages onto the same
key/session/receipt contract (`recall:meeting:<bot id>`, derived
`recall:seg-…` / `recall:chat-…` receipts because Recall publishes no
per-segment id) with the shared approval grammar on chat messages, drops
partial transcripts, bot status events, strangers, private chats, and
duplicate segments, and posts `{"message":…}` to `POST
<base>/bot/<bot id>/send_chat_message/` with the Recall API key; bot
creation/joining, multi-principal meeting sessions, audio/video/recordings,
and reply splitting are not shipped. It is
foreground-only with the operator's ambient authority; inbound delivery
receipts are journaled durably (`eve/channel-delivery-v0`) so a redelivered
event is at-most-once across a host restart, while there is still no
outbound delivery queue or spool, no outbound streaming, no approval-card
posting, and no multi-tenant hosting. The contracts are
[`docs/design/channels-v0.md`](docs/design/channels-v0.md),
[`docs/design/channels-v1.md`](docs/design/channels-v1.md),
[`docs/design/channels-v2.md`](docs/design/channels-v2.md),
[`docs/design/channels-v3.md`](docs/design/channels-v3.md),
[`docs/design/channels-v4.md`](docs/design/channels-v4.md),
[`docs/design/channels-v5.md`](docs/design/channels-v5.md),
[`docs/design/channels-v6.md`](docs/design/channels-v6.md),
[`docs/design/channels-v7.md`](docs/design/channels-v7.md), and
[`docs/design/channels-host-v0.md`](docs/design/channels-host-v0.md).

`wisp schedules list|check|run|status` covers cron schedules declared in
`.wisp-chat/schedules/*.md` (frontmatter holds `name` and `cron`; the
body is the message a fire sends). `list` and `check` validate the files
and print next fire times, `run` is a foreground-only runner that journals
every fire (`FireDue`, `FireStarted`, exactly one terminal; defer-once
overlap) under the session root, and `status` replays that journal
lock-free. Dynamic creator-owned schedules are added at runtime through
`wisp schedules add|update|enable|disable|remove <project-dir> <name>`
and, when the user config opts in with `tools.builtins = schedule`, the
model-facing `tool/schedule` tool; `wisp schedules list --dynamic` lists
them. Each dynamic entry carries one five-field UTC cron or one-time
`--at` minute and a bounded strict-JSON payload delivered verbatim as the
fired message, records the project owner as creator, and is re-checked
before every fire: a project whose trust standing is `never` or
unreadable fires nothing. One-time entries terminalise after their one
settled fire. A fire is one headless session turn with the operator's
ambient authority: there is no hosted scheduler, no distributed lock, no
timezone selection, no cross-project sharing, no per-caller principals,
and no isolation claim. The contracts are in
[`docs/design/schedules-v0.md`](docs/design/schedules-v0.md) and
[`docs/design/dynamic-schedules-v0.md`](docs/design/dynamic-schedules-v0.md).

`wisp hooks list [project-dir] [--json]` discovers and validates hooks
declared in `.wisp-chat/hooks/*.md` (frontmatter holds `name`, `class`,
`events`, and optional `channel`, `description`, `enabled`; the body is
operator notes and never runs). A hook is bound to its plugin handler by
name and `class` (`advisory` or `observer`; `permission` is refused),
subscribes to the closed hookable-fact vocabulary with `*` matching all,
and may be scoped to one channel conversation. The running session
surfaces (`wisp exec`, `wisp chat`, `wisp serve`, and `wisp channels
serve` through its exec children) load the enabled declarations beside
user-config `hooks.<name>` subscriptions in one composed chain: project
trust `never` skips declared hooks with a notice, an invalid declaration
or a config+declaration duplicate refuses at open before any turn, and
declared invocations write the same `eve/hook-receipt-v0` receipts. An
advisory retirement verdict cancels the session's tasks, refuses further
facts, and journals its cause under `eve/hook-retire-v0`. The contracts
are in [`docs/design/hooks-v1.md`](docs/design/hooks-v1.md) and
[`docs/design/hooks-wiring-v0.md`](docs/design/hooks-wiring-v0.md).

Dynamic capability rules are declared in `.wisp-chat/dynamics/*.md`
(frontmatter holds `name`, a closed-vocabulary `when` condition, optional
`priority`, and targets `model`, `tools_allow`, `tools_deny`, `skills`,
`instructions`; the body is operator notes and never runs). Before a live
turn's model call the host evaluates enabled rules in priority then name
order and applies the first match — swapping the provider/model pair,
changing the provider-facing advertised tool schemas, setting the turn's
exact skill allowlist, and appending an instruction fragment — and journals
the decision as `eve/dynamic-resolution-v0`. A rule whose target cannot be
validated fails closed with the session unchanged and the reason journaled;
projects with no declarations write no fact. Rules are data only: there is
no JavaScript runtime, no authored function, no `ctx.memo`, no network
fetch inside a rule, and no per-tenant principal partition. The contract is
[`docs/design/dynamic-capabilities-v0.md`](docs/design/dynamic-capabilities-v0.md).

Project extensions mount declarative asset bundles from
`.wisp-chat/extensions/<name>/` (required `extension.md` manifest with
`name` and `description`). The recognized asset subdirectories are
`hooks/`, `skills/`, `agents/`, `schedules/`, `connections/`, plus an
`instructions.md` fragment; every mounted asset is namespaced
(`<ext>__<name>` for hooks, agents, schedules, connections, and the
instruction doc; `<ext>-<skill>` for skills, whose own name grammar allows
only single hyphens). A prefixed name that collides with a project asset
is refused with a named error instead of shadowing it; the project trust
gate applies exactly as to other project assets (`never` skips every
extension with one notice); extension assets keep their normal approval
paths and ambient authority. `wisp extension list [project-dir] [--json]`
is the read-only inventory and `wisp extension init <name> [project-dir]`
scaffolds a bundle. Not shipped: npm/monorepo install, a registry or
marketplace, executable extension payloads, and bundled stock extensions.
The contract is [`docs/design/extensions-v0.md`](docs/design/extensions-v0.md).

OpenTelemetry trace export is opt-in and off by default: with neither
`OTEL_EXPORTER_OTLP_TRACES_ENDPOINT` nor `OTEL_EXPORTER_OTLP_ENDPOINT`
set, wisp records nothing and opens no socket. When the operator sets
one of those variables, the hooks-v1 lifecycle facts (session, turn,
tool call admission/settlement, approval, channel delivery) and memory
operations become OTLP/HTTP JSON spans POSTed to that endpoint in
bounded batches, with failures counted and dropped so an unreachable
endpoint never fails a turn. No analytics or telemetry is sent without
the operator setting the environment variable; there is no SDK,
collector, gRPC, log/metric pipeline, per-audience content capture, or
local trace UI. The contract is
[`docs/design/otel-instrumentation-v0.md`](docs/design/otel-instrumentation-v0.md).

`wisp eval run <fixtures-dir>` replays recorded provider fixtures through
the loop; `wisp eval behavior <cases-dir> --url <url>` runs behavioral
cases against a running loopback `wisp serve` session API. Cases are
markdown files under a project's `.wisp-chat/evals/*.md` (frontmatter
`name`/`send`; body `history:`, `stub <tool>:`, and `check <kind>:`
directives for exact assistant-text, tool-call, tool-output, outcome, and
turn-count assertions). The runner replays fixed history into a fresh
session per attempt, optionally installs per-session tool stubs, waits for
the terminal session phase, and reports text, `--json`, or `--junit` with
exit `0` (pass), `1` (assertion failure), or `2` (usage, case-load,
connection, or stream error). It is loopback-only and judge-free: the
runner makes no model call itself, and no LLM judge, datasets, external
reporters, or live provider comparison ship in v0. Tool stubs live in the
serving process's memory and shadow admitted tool calls only — they are not
sandboxing and add no isolation claim. The contract is in
[`docs/design/behavioral-evals-v0.md`](docs/design/behavioral-evals-v0.md).

`wisp eval diff <segments-dir> <session-id> [--turn n] [--json]` is the
third eval layer: it reads a real recorded session journal (the same
inputs `wisp replay` takes), reconstructs the recorded provider stream
and recorded tool results, re-runs them through the current loop, and
diffs the normalized projection against the one the journal recorded.
Exit `0` identical, `1` divergence (first divergence plus every listed
divergence, with the journal sequence and frame on both sides), `2`
usage or unreadable/incompatible journal. It replays the recorded
provider stream rather than re-inferring a turn with a live model, and
it never re-executes tools. The contract is in
[`docs/design/replay-diff-evals-v0.md`](docs/design/replay-diff-evals-v0.md).

In the fullscreen interface, type `/` to open the command menu. Search with
the command name, move with the arrow keys, and press Enter to choose. The
same menu drives `/settings`, where welcome artwork, themes, approval policy,
and project trust are grouped into browsable screens.

In the fullscreen interface, use `/settings welcome dusk` to preview
and save the pixel-art portrait. Use `/settings welcome classic` to
restore the default WISP logo. Dusk uses Unicode half blocks and terminal
colors, works offline, and falls back to Classic in small windows.

Wisp ships no built-in tool deny list: cataloged tools run without a
prompt unless the operator's own `policy.deny_tools` names them. Subprocess
plugins run with ambient user authority — conformance is a wire audit,
not a security audit.

Five reserved core host catalog tools are always offered, owned by the
host (`eve-host`): `eve__search`, `eve__tool`, `eve__skill`,
`eve__task_wait`, and `eve__task_cancel`. They search the session catalog
and discovered skills, call a named catalog tool through the ordinary
approval gate under the target's own name, load a skill's instructions as
text (never executing it), and wait on or cooperatively cancel
host-submitted background tasks. They are core defaults, not opt-in
`tools.builtins`, and they run in the host with the session's ambient user
authority: the approval gate authorizes a call, it does not sandbox or
confine it. `eve__subscribe` and `eve__subscription_stop` are not shipped
(no real session event source). The contract is in
[`docs/design/catalog-tools-v0.md`](docs/design/catalog-tools-v0.md).

Skills follow the Agent Skills standard: a standard skill directory
(`<name>/SKILL.md` with `name` and `description`, plus optional
`license`, `compatibility`, `metadata`, `allowed-tools`, and
`scripts/`/`references/`/`assets/`) loads unchanged, unknown frontmatter
fields are tolerated, and malformed documents are refused with path and
reason. Wisp's own `tools:`/`tools/*.md` fields are an extension other
clients ignore. The MCP client can also discover Agent Skills from a server
declaring the SEP-2640 `io.modelcontextprotocol/skills` extension
(`wisp mcp probe` lists them) and verify skill file size and SHA-256
against the server's manifest before returning content, without adding
remote skills to the session catalog yet. The contract, field table, and
honest limits are in
[`docs/design/skills-interop-v0.md`](docs/design/skills-interop-v0.md).

Optional built-in web tools are opt-in through user config
`tools.builtins = web_fetch,web_search`, and the model-facing dynamic
schedule creator is the optional built-in `tools.builtins = schedule`
(`tool/schedule`, off by default and user-layer only). The optional
`tools.builtins = sleep` built-in exposes `tool/sleep`, a durable
bounded timer wait for the model: the call parks, the session commits an
`eve/sleep-park-v0` journal fact with its deadline, and on expiry the
call settles with an elapsed tool result. A session reopened mid-wait
resumes an unexpired park until its deadline and settles an expired one
immediately; the wait holds the foreground process (there is no
background scheduler or webhook wait) and every call is bounded by
`tools.sleep_max_seconds` (default 300, ceiling 3600). The contract is
in [`docs/design/sleep-tool-v0.md`](docs/design/sleep-tool-v0.md).
The optional `tools.builtins = code` built-in exposes `tool/code`, a
host-executed tool-composition script in Wisp's own small grammar
(ordered `let name = tool/name {...}` or `tool/name {...}` steps with
`$name` / `$name.path` references to earlier results; no loops or
conditionals). The host parses the script and runs each step through the
same approval gate, admission, executor, and journal path as a direct
call, so an approval inside a script parks the turn and resumes after
the answer; `eve/code-start-v0` and `eve/code-terminal-v0` journal the
run and every step leaves its own call frames. It is opt-in,
user-layer only, bounded (8192-byte script, 16 steps, 120 s before no
further step starts, 16384-byte result), and computes nothing of its
own: every effect is a cataloged tool call under the session's ambient
user authority. The contract is in
[`docs/design/code-mode-v0.md`](docs/design/code-mode-v0.md).
The optional `tools.builtins = state` built-in exposes `tool/state`, a
durable per-session state surface over declared JSON slots under
`.wisp-chat/state/*.md`. A turn can `get`, `set`, or shallow-`update` a
declared slot and read a bounded `view` of the session context (session
id, branch, turn) and slots; each mutation journals an
`eve/state-set-v0` fact, so a reopened or restored session rebuilds the
value from the journal (last fact wins) and a slot falls back to its
declared initial value only when no fact exists. Unknown slots, malformed
declarations, and oversized values fail closed. The contract is in
[`docs/design/session-state-v0.md`](docs/design/session-state-v0.md).
`tool/web_fetch` is an in-process,
text-only HTTP client with a per-hop SSRF address guard, redirect and body
caps, and an optional `web.url_policy = seen-only` admission set.
`tool/web_search` sends the query to an operator-configured
`web.search_endpoint` with no bundled search vendor, default endpoint, or
live paid calls in the gates. The guards cover only these tools' requests
and are not a sandbox: shell, plugins, and MCP servers keep ambient user
authority.

Wisp's default execution posture is unchanged: `--sandbox off` (the
default) is no containment, and Wisp is not a sandbox — run untrusted
repos in a container. Two opt-in ladder levels exist for `wisp exec`:
`workspace` (host shell in a Linux private namespace, project mounted
read-only) and `docker` (opt-in provider: host shell calls run in a
per-session Docker container with `--network none`, the project
bind-mounted at `/workspace`, only `HOME=/tmp` and a fixed `PATH` in the
child environment, no host credentials, image from `--sandbox-image` or
`WISP_SANDBOX_IMAGE`, no default image, no pull or build). A
session-open prepare step confirms the image is already local (journaled
`prepared`), the container is stopped after an idle window
(`WISP_SANDBOX_IDLE_SECS`, default 900) and resumed on the next shell
call, and it is deleted at session end including abnormal exits;
`WISP_SANDBOX_NETWORK` accepts only `none`. Container lifecycle facts
(`eve/sandbox-lifecycle-v0`) are journaled. Neither level contains
loadout subprocess tools or plugins, and the docker provider ships no
credential brokering, no network allow-lists, no image building or
pulling, and no Vercel/just-bash/host providers (hosted is a standing
non-goal); the contract is in
[`docs/design/docker-sandbox-v0.md`](docs/design/docker-sandbox-v0.md).

OpenAPI connections are declared per project under
`.wisp-chat/connections/<name>.json` (strict JSON: `description`, exactly
one of `spec_path` or `spec_url`, optional `base_url`, `auth` as an
env-named header, HTTP basic from env names, or OAuth2 client credentials
with a cached token refreshed before expiry, static non-secret `headers`,
`timeout_ms`, `operations` allow/block filters, and an optional
`response.pick` body projection) and load at session open unless project
trust is `never`. Each OpenAPI 3.0.x/3.1.x JSON operation becomes a
cataloged `<connection>__<operation>` tool that goes through the ordinary
approval gate, catalog tools, and executor dispatch; calls use the shared
bounded std+rustls HTTP client with no redirects, retries, or streaming,
and credentials are read from the named environment at call time and
never logged. Response bodies pass through unchanged (including
`nextCursor`) and one call is one request — pagination is caller-driven,
not auto-followed. Operator-configured `base_url`/`spec_url`/`token_url`
endpoints are not passed through the public-only web-tool SSRF address
guard, connection tools run with the session's ambient user authority,
and a connection holds whatever its environment variables hold. YAML
specs, Swagger 2.0, cookie parameters, interactive OAuth/sign-in,
per-caller tenant credentials, and connection events are not shipped.
The contracts are in
[`docs/design/openapi-connections-v0.md`](docs/design/openapi-connections-v0.md)
and
[`docs/design/connection-auth-v0.md`](docs/design/connection-auth-v0.md).

Declared subagent specialists extend `.wisp-chat/agents/<name>.md` with
one `> @specialist: {...}` header (`description` required; optional
`model` as `<provider>/<model>`, exact `tools` allowlist, `skills`
allowlist, and instructions body). The optional built-in
`tools.builtins = agent` exposes the model-facing `tool/agent`
delegation tool, which runs one task through the journaled handoff
coordinator and the supervised worker path (`wisp worker --agent
<name>`): the child session gets the task as fresh context, its own
instructions, tool allowlist, skills, model, and the handoff bounds,
and the parent journal records the spawn request and exactly one
terminal before the child result returns as the tool result. The child
is a subprocess with the operator's ambient authority under its own
approval path — "delegation isn't an approval boundary" — and there is
no per-specialist sandbox, connections, hooks, extensions, channels,
`taskId` resume, or root-copy `agent` tool. The contract is in
[`docs/design/subagent-specialists-v0.md`](docs/design/subagent-specialists-v0.md).

Remote agents extend `.wisp-chat/agents/<name>.md` with header-only
declarations: a file named by its stem carries one `> @remote: {...}` JSON
object (`url` and `description` required; optional env-named `auth_env`,
`timeout_ms`, and `path`) and no local brief. Each valid declaration exposes
a `<name>__remote` catalog tool through the ordinary approval gate; the tool
creates a session on the remote `wisp serve` through the session HTTP API v0
and follows its NDJSON stream to a terminal phase, returning the final
assistant text. The bearer token is read from `auth_env` at call time and
never logged; requests use the shared bounded std+rustls client with no
redirects or retries and caps on stream lines, bodies, and replies. The
remote host runs with its own ambient authority and policies: a local
approval authorizes only the outbound call, there is no tool/approval
passthrough or progress streaming, no OIDC/`vercelOidc` verifier yet
(Phase 4), and no remote-session resume across calls or restarts. The v0
wire is Wisp's session HTTP API, not eve's v27 protocol. The contract is in
[`docs/design/remote-agents-v0.md`](docs/design/remote-agents-v0.md).

This repository contains the shipped workspace and the approved
research/design documents. The implementation follows the gated
milestones in [`docs/design/implementation-plan.md`](docs/design/implementation-plan.md)
with the dependency roadmap in
[`docs/design/implementation-backlog.md`](docs/design/implementation-backlog.md).
[`docs/research/cli-capability-comparison.md`](docs/research/cli-capability-comparison.md)
compares what Wisp can do against pi, Claude Code, Codex CLI, Aider,
OpenCode and Goose, from their own documentation, and says where the
gap is.

## What it looks like

A bare `wisp` opens this in your browser — a local companion, not a hosted
service. First run says the one thing to do, and where the key goes:

![First run: connect a provider](docs/art/web-first-run.png)

Every prompt is a turn with its own controls, and the reply carries the
runs that produced it — tool calls, approvals, edits — instead of a wall
of text:

![A chat turn with its actions](docs/art/web-chat.png)

The optional board links a task to the turn that asked for it, and a
worker's lifecycle is visible rather than inferred:

![Workers & tasks](docs/art/web-board.png)

## Recall: ask the whole session in one request

`/recall <question>` inside a session (or `wisp recall --session-root <dir>
"<question>"` at a shell) sends the **entire** journal transcript — every
operator note, assistant reply and tool output, in sequence order — to the
model in exactly one request, and answers one cross-cutting question about
all of it, citing the sequence numbers `/find` and `wisp replay` print.

Context policy is a setting you name per question, not a policy the harness applies
behind your back: `--context whole` (default) reads everything, `--context
summary` compresses first and reports how much of the session survived, and
`--baseline summary` runs both so the difference is visible. The transcript is
measured before anything is sent; over budget (`--budget-kb`, default 8 MiB)
`whole` **refuses** rather than silently becoming `summary`.

`scripts/recall-demo.sh` builds a multi-megabyte session from this repository's
own history and prints what recall would send; `--live` asks the configured
model (e.g. `wisp login subq` for SubQ Savant). Background and the contest
write-up: [`docs/contest/entry-readme.md`](docs/contest/entry-readme.md).

## Local install

From this checkout on Linux, install Wisp and its coding tools together.
Keep Git on `PATH`.

```sh
bash dist/install-local.sh "$HOME/.local/wisp"
export PATH="$HOME/.local/wisp/bin:$PATH"
```

Run `wisp` from your project and use `/login` to connect a provider.
If startup fails, `wisp doctor` checks the installation and configuration offline.
See [local packaging and smoke tests](dist/README.md) for the offline
archive and the supported platform scope.

## Starter templates

`templates/` holds plain directories authors copy; nothing is published,
downloaded, or executed by the repo.

- **Agent/project templates** — `templates/agent-minimal` (one asset of
  each kind: agent brief, skill, schedule, disabled hook declaration,
  memory slot) and `templates/agent-coding` (coder, reviewer, and
  `@specialist` briefs, skill, schedule, disabled hook declaration,
  memory slot, and an OpenAPI connection with a local spec). Copy with
  `cp -R templates/agent-minimal/. your-project/`.
- **Official coding-agent skill** — `templates/agent-skill/SKILL.md`
  tells a coding agent where Wisp's authoring assets live, which CLI
  verbs validate them, and the honest limits. Install it with
  `wisp skills install templates/agent-skill .wisp-chat/skills`.
- **Plugin templates** — `templates/plugin-{python,rust,typescript}`,
  each with its own `test.sh`.

`templates/README.md` is the index. Every template is gated offline by
`crates/templates`; the agent templates add the shipped-binary checks in
`crates/cli/tests/agent_templates.rs`.

## Workspace layout

The workspace is a set of small crates around a trusted core. The
three that define the shape:

| Crate | Role | Depends on |
|---|---|---|
| `corelib` | Trusted kernel contracts (event spine, journal, agent loop) | nothing |
| `pluginapi` | Public subprocess plugin protocol (v0 framing, byte caps) | nothing |
| `cli` | Binary wiring across core and headless contracts | workspace runtime crates |

The rest are the plugin hosts (`pluginwasm`, `mcps`,
`provider`, `providerhost`, `skills`), the storage and
orchestration layers (`fs`, `bash`, `git`, `queue`,
`goals`, `tasks`, `looplib`, `fanoutlib`, `subagents`,
`supervise`, `share`, `fleet`), the parity crates (`channels`,
`memory`, `schedules`), the frontends (`frontend`, `tuilib`), the
command and hook layers (`commands`, `hooks`), and the release surface
(`install`, `config`, `community`, `conformance`,
`m0`, `eval`, `soak`, `observe`, `templates`).
The workspace has thirty-nine members; the full list is the member
list in `Cargo.toml`.

Dependency rule: `corelib` and `pluginapi` never depend on providers,
UI libraries or each other; `cli` is the composition point. The view
model lives in `frontend::view`; the browser companion and terminal
surfaces project the same state, while `cli` drives it through the plain
prompt/result adapter.
The dependency graph is checked on every change to these manifests.

## Toolchain policy

- `rust-toolchain.toml` pins the exact stable toolchain (currently `1.97.1`)
  used by the local quality gates.
- `rust-version = "1.95"` in `[workspace.package]` is the MSRV floor; the
  workspace is verified to compile on 1.95 in addition to the pinned toolchain.
- `rustfmt` uses edition-2021 defaults (`rustfmt.toml`); clippy MSRV is 1.95
  (`clippy.toml`).

## Local quality gates

From the repository root:

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

The shared runner checks formatting, compilation, Clippy (warnings denied), tests,
the MSRV floor, and the crate-lint inheritance manifest with per-command
deadlines. The separate fixture harness proves failures
propagate without modifying workspace sources. See [development conventions](docs/development.md)
for prerequisites, gate selectors, fixtures, CI authorization, and platform coverage.

`unsafe` code is forbidden workspace-wide; lints are declared in
`[workspace.lints]` and inherited by every crate, with one declared
exception: `crates/core` restates the workspace tables beside the
`unsafe_code` relaxation its glibc `openpty` test binding needs, and
`scripts/check-crate-lints.sh` enforces that the restatement cannot
drift.

## Status

Research and design are complete and were independently approved; the
implementation backlog (EVE-01…EVE-52) is done, and what ships is
the workspace above. Nothing here is a release; publication, CI runs
against external services, and live provider/API use are out of scope
until separately authorized.

## License

MIT (`Cargo.toml` declares `MIT` and the tracked `LICENSE` is the MIT text).
This supersedes the 2026-11 AGPL-3.0 decision recorded for EVE-81: the
licence moved to MIT on 2026-12-18 so the harness can be read, run and
adopted without a copyleft conversation — the same permissive terms as the
neighbouring harnesses (`dsh`, `omp`, Pi). Inbound code under permissive
licences is welcome; anything else needs an explicit decision update.
