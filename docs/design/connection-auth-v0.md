# Connection authentication, response mapping, and pagination v0

Parity slice on top of OpenAPI connections v0
(`docs/design/openapi-connections-v0.md`). It extends the declaration's
`auth` block beyond a static env-named header without changing the
frozen v0 declaration fields, and adds a bounded response projection plus
an explicit statement of what wisp does not ship for tenant credentials
and connection events.

## Auth shapes

`auth` is one strict JSON object. An optional `"type"` selects the shape;
omitting `"type"` is the v0 env-named header shape (`env`, `header`,
`prefix`). No shape stores a secret value in config: every secret is
named by an environment variable and read at call time.

| `type` | fields | header |
| --- | --- | --- |
| omitted or `"env"` | required `env`; optional `header` (default `Authorization`), `prefix` (default `"Bearer "`) | `<prefix><env value>` |
| `"basic"` | required `username_env`, `password_env`; optional `header` (default `Authorization`) | `Basic <base64(username:password)>` |
| `"oauth2_client_credentials"` | required `token_url`, `client_id_env`, `client_secret_env`; optional `scope`, `header` (default `Authorization`), `prefix` (default `"Bearer "`), `expiry_skew_ms` (default 30000, 0..=300000) | `<prefix><cached access token>` |

Rules shared by all shapes:

- Environment variable names are `[A-Za-z_][A-Za-z0-9_]*`, 1..=64 bytes.
- `header` is a valid header name and may not be transport-owned or
  `cookie`/`proxy-authorization`; it defaults to `Authorization`.
- `prefix` is header-safe ASCII of at most 128 bytes.
- Unknown fields — including any literal token/value/secret key — refuse
  the declaration. Static `headers` names that look credential-shaped or
  collide with the auth header are refused as in v0.
- A missing, empty, or whitespace-only environment variable fails the
  call before any socket opens, naming the variable and never its value.
- Header-unsafe values (control bytes outside tab/visible ASCII) fail the
  call; the value is never written to notices, errors, journal arguments,
  tool output, or `Debug` state.

### Basic auth

`basic` encodes `username:password` from the two environment variables
using standard Base64 with padding. A username containing `:` is refused
at call time naming `username_env` (RFC 7617 forbids it), before any
socket opens. Both variables are read on every call.

### OAuth2 client credentials

`oauth2_client_credentials` performs RFC 6749 §4.4 `client_credentials`:

- `token_url` is validated at declaration load with the same rule as
  `base_url`: lowercase `https://`, or `http://` only for loopback hosts
  (`localhost`, `127.0.0.0/8`, `::1`); no userinfo, fragment, query
  string, whitespace, or control bytes.
- One token request is a `POST` over the shared bounded std+rustls client
  (`web_http`) with `Accept: application/json`,
  `Accept-Encoding: identity`, and
  `Content-Type: application/x-www-form-urlencoded`, body
  `grant_type=client_credentials&client_id=<enc>&client_secret=<enc>`
  plus `&scope=<enc>` when `scope` is declared. `scope` is 1..=256
  printable ASCII bytes. The request has a 10-second overall deadline,
  a 64 KiB response cap, no redirects (a 3xx fails), and no retry.
- A 2xx response must be a JSON object with a non-empty string
  `access_token` (at most 8192 bytes, header-safe ASCII/tab) and an
  optional numeric `expires_in` in seconds, greater than 0 and at most
  604800 (fractional seconds are accepted). An absent `expires_in`
  defaults to 60 seconds.
- The token is cached in memory per connection for
  `expires_in * 1000 - expiry_skew_ms` milliseconds (saturating at 0) and
  reused until that refresh instant; the client id/secret are read only
  when a token is fetched. A non-positive effective lifetime refreshes on
  every call.
- A non-2xx token response fails the call with
  `token endpoint returned HTTP <status> <reason> (<error>)` where
  `<error>` is the response's JSON `error` field when present (bounded
  and control-cleaned); the response body head is not echoed. A redirect,
  transport failure, timeout, oversized body, invalid JSON, missing
  `access_token`, or bad `expires_in` fails the call with a clean
  connection-tool error. No API request is sent after a token failure.
- Tokens and client secrets never appear in tool output, errors,
  notices, journal arguments, or `Debug` output: the cache redacts the
  token string in `Debug`, and the token is only ever placed in the
  configured auth header.

## Response mapping (`response.pick`)

An optional connection-level `response` object declares
`{ "pick": ["<path>", ...] }`:

- `pick` is 1..=16 unique dot-separated object-key paths; each path is
  1..=128 visible ASCII bytes with 1..=8 non-empty segments.
- For a 2xx JSON response whose body is a JSON object, the shaped
  `{ status, statusText, body }` result carries a new `body` containing
  only the picked paths (nested objects are rebuilt for the picked
  leaves). Paths that do not resolve are omitted; an empty projection is
  `{}`.
- A non-object body (JSON array/scalar, empty JSON body, or `text/*`
  response) with `response.pick` declared fails the call naming the
  mapping requirement.
- Non-2xx errors and the response caps are unchanged. `response.pick` is
  a projection, not a schema or type check; the model still receives
  the v0 `{ status, statusText, body }` envelope.

## `nextCursor` pagination pass-through

No automatic page following is shipped. A response body that contains
`nextCursor` (or any other cursor field) is returned unchanged inside
`body`, and a declared query parameter such as `cursor` is sent as an
ordinary encoded query value in declaration order. One tool call is
exactly one HTTP request; the model decides whether to pass the cursor
back for the next page. `response.pick` applies to `nextCursor` like any
other field: name it in `pick` to keep it.

## Tenant credentials and async-of-ctx auth (not shipped)

Wisp is a single-operator harness: a connection's credential is resolved
from the operator's own process environment at call time, and every
session on that machine sees the same credential. There is no per-caller
or per-tenant identity, no `ctx` object in the credential path, no
`connect()`/sign-in provider, no per-user OAuth flow, and no secret
manager integration.

Eve's async-of-ctx tenant credential — an async credential function
receiving the calling session's `ctx` and returning a per-tenant
token — would need, at minimum:

- a session/user principal carried into the tool-call path and into
  connection execution (wisp's tool calls carry the session's ambient
  authority and have no principal);
- an async credential hook awaited before request preparation, which
  the current synchronous call path does not have;
- a per-tenant secret store and token cache keyed by that principal
  (today's cache is keyed by connection name);
- policy and audit rules mapping callers to the credentials they may
  use.

None of those ship; this document makes no multi-tenant credential
claim. The shipped shapes above are operator-level credentials only.

## Connection events (not shipped)

Wisp exposes no connection event source. OpenAPI connections are
request/response tools only: no webhook receiver bound to a connection,
no `callbacks` or `links` interpretation, no subscription stream, and no
`eve__subscribe` tool (the reserved catalog tools ship `search`, `tool`,
`skill`, `task_wait`, and `task_cancel` only). An event source would
require a session event bus with subscription identity, a receiver route
with connection-scoped authentication, and an event-to-turn delivery
seam; none exists, so connection events are documented as not shipped.

## Verification (offline)

- `crates/mcps/tests/openapi.rs` covers strict parsing of the three auth
  shapes (unknown fields, missing env names, non-loopback `token_url`,
  bad scope and skew bounds, unknown `type`), `response.pick` parsing and
  projection (nested picks, missing paths omitted, non-object body
  refusal, bounds), and the unchanged v0 response shaping.
- Unit tests in `crates/cli/src/connections.rs` drive the real loader and
  HTTP path against loopback servers: basic auth header encoding and
  env-at-call-time behavior, OAuth2 token request form/headers, token
  caching across calls, refresh after expiry, clean token-endpoint
  failure and malformed-token errors with no API request, argument
  validation before any token request, no secrets/tokens in errors,
  output, notices, or `Debug`, `response.pick` projection, and
  `nextCursor` pass-through with a single request per call.
