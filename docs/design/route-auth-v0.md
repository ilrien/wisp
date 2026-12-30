# Route auth verifiers v0 (`wisp serve --auth`)

Status: implemented contract for the **verifier layer** on the loopback
`wisp serve` surface. The hosted web boundary itself
(`docs/design/web-hosted-boundary-v0.md`) stays a standing non-goal: the
listener still binds `127.0.0.1` only and performs the loopback Host check.

The local session HTTP API (`docs/design/session-http-api-v0.md`) authenticates
callers with a per-process bearer token. This contract adds a verifier seam in
front of route dispatch so a deployment can name one of three additional
credential shapes — `httpBasic`, an OIDC-style issuer JWT, and a fail-closed
`placeholder` — without changing the default loopback bearer behaviour.

## One seam, fail-closed

Every request on `wisp serve` passes the same pre-dispatch checks:

1. Loopback Host check (`403 forbidden` on mismatch), unchanged.
2. Public routes bypass auth: `GET /eve/v1/health` and
   `GET /.well-known/agent-card.json` only. Every other path, known or unknown,
   goes through the configured verifier before route dispatch.
3. The verifier returns allow or deny. **No credential, a malformed credential,
   a failed signature, an expired token, an unsupported algorithm, an unknown
   key, or any verifier error is a `401`, never an allow.** The loopback bearer
   verifier keeps its existing constant-time token comparison; the new verifiers
   use the same constant-time byte comparison for shared-secret material.

With no `--auth` flag, the verifier is the existing loopback bearer token and
the serve contract is byte-for-byte unchanged (`--auth bearer` is the explicit
spelling). A `401` keeps the wisp error body
`{"ok":false,"code":"unauthorized","error":"..."}`; the message is generic and
never echoes a credential, token, or environment variable name.

## Selecting a verifier

```
wisp serve [project-root] [--port <port>] [--demo] [--auth <shape> [shape flags]]
```

`--auth <shape>` selects the verifier for every non-public route:

| Shape | Shape flags | Verifier |
|---|---|---|
| `bearer` (default) | none | existing per-process loopback bearer token |
| `httpBasic` | `--auth-user-env <ENV> --auth-password-env <ENV>` | HTTP Basic user/password |
| `issuer` | `--auth-issuer <URL> --auth-audience <AUD> [--auth-jwks <PATH\|URL>]` | OIDC-style issuer JWT (EdDSA only) |
| `placeholder` | none | always rejects non-public requests with `401` |

Malformed selection (unknown shape, a shape flag without its shape, a missing
required shape flag) is a usage error before the listener binds (`exit 2`).
Configuration that cannot be resolved (missing credential env var, unreadable
or unusable JWKS, failed JWKS fetch) refuses to start (`exit 1`), prints only
the configuration fact — never a secret value — and binds nothing.

Shape flags outside their shape are refused; no flag has a silent default
beyond the loopback bearer shape.

## Request shapes

Only the `Authorization` request header carries credentials:

- `bearer` / `issuer`: `Authorization: Bearer <token-or-JWT>`.
- `httpBasic`: `Authorization: Basic <base64(user:password)>` (standard base64,
  padded). The decoded bytes split at the first `:`; username and password are
  compared against the configured environment values in constant time, both
  comparisons always evaluated.

No cookie credential is read or issued. No session cookie, fragment secret, URL
query credential, or forwarded-principal header is accepted or minted here;
those belong to the hosted boundary and are not shipped.

Response headers on rejection:

- `bearer` and `issuer`: `WWW-Authenticate: Bearer`.
- `httpBasic`: `WWW-Authenticate: Basic realm="wisp"`.
- `placeholder`: `401` with no challenge.
- The MCP route's existing JSON-RPC `401` body is unchanged.

## `httpBasic`

- Secrets are named, never inline: `--auth-user-env` and `--auth-password-env`
  take environment variable **names**, read once at startup. Both must be
  present and non-empty; a missing or empty variable refuses to start and names
  the variable, never its value. The values are never printed, logged, or
  returned in a response body.
- Comparison is constant-time over the raw bytes of both fields. Missing,
  non-`Basic`, invalid-base64, and no-colon credentials reject `401`.

## `issuer` JWT

An OIDC-style issuer verifier for compact JWS tokens signed with Ed25519.

- **Issuer/audience:** `--auth-issuer <URL>` is the expected `iss` claim
  (exact string match); `--auth-audience <AUD>` is the required `aud` claim
  (a matching string, or an array containing it). Both are required.
- **Keys:** `--auth-jwks <PATH|URL>` names a local JWKS file or an `http://` /
  `https://` JWKS URL. Without it the verifier fetches
  `<issuer>/.well-known/jwks.json` (a trailing `/` on the issuer is trimmed
  first). A URL fetch runs once at startup with a 5-second deadline and a
  64 KiB body cap; `https://` uses the locked rustls stack. A fetch, parse, or
  transport failure refuses to start. Keys are static for the process lifetime:
  there is no per-request refetch and no key rotation automation.
- **JWKS bounds:** the document must be a JSON object with a `keys` array of
  1..=16 entries, each an OKP/Ed25519 signature key (`"kty":"OKP"`,
  `"crv":"Ed25519"`, `"x"` 32 bytes base64url, optional `"alg"` that must be
  `"EdDSA"`, optional `"use"` that must be `"sig"`, optional unique `"kid"`).
  Any malformed entry refuses the whole document; a zero-key document refuses
  to start.
- **Algorithms:** the allow-list is exactly `EdDSA` over Ed25519 via the
  in-tree `share` crate (`aws-lc-rs`). Any other header `alg` — including
  `none`, `HS256`, and `RS256` — is refused, as is a missing or non-string
  `alg`. `typ`, when present, must be `JWT`.
- **Token bounds and claims:** the compact JWS is at most 8 KiB and has
  exactly three unpadded base64url segments. The signature is verified over
  the exact `header.payload` bytes against the key whose JWKS `kid` matches the
  header `kid`; with no `kid`, each key is tried and any verifying key allows
  (at most 16). `iss` must equal the configured issuer. `aud` must contain the
  configured audience. `exp` is required and the token is rejected once
  `now > exp + 60` seconds of clock skew; `nbf`, when present, is rejected when
  `now + 60 < nbf`. `iat` is not required. Malformed JSON, missing claims, or
  wrong claim types reject `401`.
- Error bodies and headers never include the presented token or signature.

## `placeholder`

`--auth placeholder` names a verifier that is deliberately unconfigured and
**always rejects** every non-public request with `401`. It is the fail-closed
shape for a configuration that names a verifier before wiring one: it has no
credential satisfying it, takes no shape flags, and never allows. The two
public routes (health, Agent Card) stay public, as under every shape.

## Not shipped (honest bounds)

- **No hosted listener or routing.** The listener stays `127.0.0.1` with the
  loopback Host check; `docs/design/web-hosted-boundary-v0.md` remains a
  design contract and standing non-goal.
- **No session cookies, OAuth flows, or sign-in.** No `HttpOnly` cookie is
  issued or read, no browser sign-in, no OIDC discovery flow, no `/authorize`
  or token exchange.
- **No CSRF/origin middleware beyond the existing Host check.** The hosted
  contract's origin check plus per-session CSRF token is not implemented.
- **No forwarded principals or trusted-proxy headers.** Callers are not
  attributed beyond allow/deny.
- **No key rotation automation.** JWKS is read once at startup; restart to
  pick up a new key set. Only EdDSA (Ed25519) tokens are supported.
- **No tenant boundary, authorization roles, or rate limiting.** A valid
  credential reaches the same single-operator session API with ambient user
  authority as before.
