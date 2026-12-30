# OpenAPI connections v0

Phase 2 parity slice: eve's OpenAPI connections, shipped contract-first
for Wisp's local project layout, catalog, approval gate, and std+rustls
HTTP client.

Cited eve docs (main-branch docs; read 2026-12-29):

- `https://eve.dev/docs/connections` — `defineOpenAPIConnection`,
  filename-as-connection-name, the shared connection options
  (`spec`, `description`, `auth`, `headers`, `approval`, `operations`),
  `<connection>__<tool>` naming, `<name>__` namespace reservation, and
  "the model never sees a connection's URL or credentials".
- `https://eve.dev/docs/connections/openapi` — OpenAPI 3.x/Swagger 2.0
  documents, operation-to-tool naming with deterministic derived names,
  `{ status, statusText, body }` results, `spec` URL rules (`https`, or
  `http` for loopback only), `baseUrl` and `servers` fallback, path
  parameters, operation filters, approval gates, and schema-annotation
  handling.

Wisp reimplements the behaviour in Rust; only the semantics are cited
here. Eve documents its `main` branch and can include unreleased
changes; version-matched docs live at `node_modules/eve/docs/` in an
installed eve project.

## What eve does (the target semantics)

- A connection is declared per file, and the file's stem is the
  connection name. An OpenAPI connection turns each operation in the
  document into a tool named `<connection>__<operationId>`; an
  operation without an `operationId` gets a deterministic
  `<method>_<sanitized-path>` name. The model calls it and receives
  `{ status, statusText, body }`; search results type `body` from the
  operation's success response.
- A connection reserves its name and every name that starts with
  `<name>__`; no other tool, subagent, or connection may use them.
- `spec` is a runtime-fetched URL or an inline OpenAPI document. A spec
  URL must use `https`, also after redirects; plain `http` works only
  for loopback hosts. `baseUrl` overrides the spec's `servers`; the
  base URL must be `https`, or `http` for loopback hosts, because calls
  carry the connection's credentials. Eve follows redirects only within
  the base URL's origin (up to 10 hops) and returns a cross-origin
  redirect to the model with its target `location`.
- Auth is per connection: a bearer token from `getToken` (read from
  `process.env` or a secrets manager on each attempt), extra `headers`
  for other schemes, or per-caller functions. The model never sees the
  URL or credentials, and tokens never enter conversation history.
- Every dynamic path segment needs a matching `in: "path"` parameter.
  Path, query, header, and cookie parameters are top-level tool inputs;
  the request body is the top-level `body` input. A path value of
  exactly `.` or `..` is rejected; other values are URL-encoded,
  including embedded slashes.
- `operations` filters with exactly one of `allow` or `block`, matching
  an operation's `operationId` and its generated tool name. Per-connection
  approval helpers compose with the connection's tool calls.

## Wisp declaration surface

A connection is one strict JSON file under
`<project>/.wisp-chat/connections/<name>.json` (the same source-control
project-resource convention as `.wisp-chat/hooks/*.md`,
`.wisp-chat/schedules/*.md`, `.wisp-chat/memory/*.md`, and
`.wisp-chat/skills/`). The filename stem is the connection name:

- 1..=32 bytes, lowercase ASCII `[a-z][a-z0-9_-]*`, no `__`, and never
  `eve` (the reserved `eve__*` catalog namespace is refused).
- Only regular `*.json` files at the top level of the directory are
  read; hidden files, subdirectories, and symlinks are ignored, in
  sorted filename order. At most 32 connection files are read; more
  disables the connection layer for the session with one notice.
- When project trust is `never`, connections are not read, no spec is
  fetched, and no connection tool is exposed. (Like memory slots and
  skills, an undecided or trusted project loads them; `/trust` changes
  rebuild the layer.)
- A file is at most 16 KiB and holds a JSON object; unknown fields,
  duplicate fields, and missing required fields refuse that connection
  naming the problem.

Example `.wisp-chat/connections/petstore.json`:

```json
{
  "description": "Pet store inventory and orders.",
  "spec_path": "petstore.openapi.json",
  "base_url": "https://petstore.example.com/v1",
  "auth": { "env": "PETSTORE_TOKEN" },
  "headers": { "X-Api-Version": "2026-01-01" },
  "timeout_ms": 15000,
  "operations": { "allow": ["listPets", "getPet"] }
}
```

| field | required | rule |
| --- | --- | --- |
| `description` | yes | non-empty metadata string, 1..=1024 bytes, no control characters. Shown in the connection-loaded session notice; the model reads operation descriptions on each tool. |
| `spec_path` | one of two | relative path to a local JSON spec file, resolved against the connection file's directory and required to stay inside the project root after canonicalization (symlinks that escape are refused). No absolute paths, no `\`, no control bytes, at most 512 bytes. |
| `spec_url` | one of two | absolute URL fetched at load time. `https://`, or `http://` only for loopback hosts (`localhost`, `127.0.0.0/8`, `::1`); lowercase scheme; no userinfo or fragment; at most 2048 bytes. No credentials are sent to fetch a spec. |
| `base_url` | no | overrides the spec's `servers`. Same URL rule as `spec_url`, plus no query string. When omitted, the first usable `servers` entry in the spec is used: an absolute `http`/`https` URL that passes the same rule and has no `{variable}` template. Relative server URLs, templated URLs, and specs with no servers require `base_url`. |
| `auth` | no | One strict object; `"type"` selects `env` (default), `basic`, or `oauth2_client_credentials` (`docs/design/connection-auth-v0.md`). The v0 env shape is `{ "env": "<ENV_NAME>", "header": "Authorization", "prefix": "Bearer " }`: `env` is required (`[A-Za-z_][A-Za-z0-9_]*`, 1..=64 bytes); `header` defaults to `Authorization`; `prefix` defaults to `Bearer ` (may be empty for raw API-key headers). Basic auth reads `username_env`/`password_env`; OAuth2 client credentials reads `client_id_env`/`client_secret_env` and fetches a cached token from `token_url` (refreshed before `expires_in` minus `expiry_skew_ms`). Unknown fields — including any literal token/value key — are refused, so config never holds a credential value. Values are read at call time (OAuth2 at token fetch/refresh); unset or empty fails the call before any socket opens, naming the variable and never a value. |
| `headers` | no | map of static, non-secret headers (for example an API version), at most 16 entries, name 1..=128 bytes, non-empty visible-ASCII/tab value at most 512 bytes. Transport-owned and credential headers (`host`, `content-type`, `content-length`, `connection`, `transfer-encoding`, `accept`, `user-agent`, `authorization`, `cookie`, `proxy-authorization`, and any name containing `token`, `secret`, `api-key`, `apikey`, or `password`) are refused; a static header colliding with `auth.header` is refused. Put credentials in `auth`, never here. |
| `timeout_ms` | no | per-call overall deadline in milliseconds, integer 100..=60000, default 15000. Covers DNS, connect, TLS, write, and the whole response. There is no retry. |
| `operations` | no | `{ "allow": [...] }` or `{ "block": [...] }`, exactly one, non-empty arrays of at most 128 unique non-empty strings (≤256 bytes). Entries match an operation's raw `operationId` or its derived bare tool name; an entry matching no operation is refused naming the entry, and an `allow` list that leaves no operations is refused. |
| `response` | no | `{ "pick": ["<dot.path>", ...] }`: a projection of the 2xx JSON object body (1..=16 unique paths, 1..=8 non-empty segments each, ≤128 bytes per path; missing paths omitted; non-object bodies refused). See `docs/design/connection-auth-v0.md`. |

Exactly one of `spec_path` and `spec_url` is required. There is no
dedicated CLI command in v0: the layer loads automatically at session open
(and rebuilds on a `/trust` transition), with load and refusal notices in
the session.

### Spec loading and trust

`spec_path` files are read as bytes and capped at **2 MiB**; larger
specs are refused naming the cap. `spec_url` fetch is a single GET with
`User-Agent: wisp openapi`, `Accept: application/json`, no credentials,
a 10-second deadline, a 2 MiB body cap, and **no redirect following**
(a 3xx fails naming the status). A failed fetch, non-2xx status,
timeout, or oversized spec refuses that connection naming the problem.

A connection that fails to load or validate is refused with one
visible session notice naming the connection and the problem; its
tools are not exposed. Valid sibling connections still load.

## Supported OpenAPI subset (bounded honestly)

- **JSON only.** The spec text must be UTF-8 JSON parsed by Wisp's
  bounded JSON reader (floats allowed, nesting depth at most 32). YAML
  specs (including OpenAPI 3.x YAML) are **not supported** and are
  refused naming YAML; a non-JSON body is refused as invalid JSON.
- **OpenAPI 3.0.x and 3.1.x only.** The root `openapi` string must be
  `3.0.x` or `3.1.x` (numeric patch). Swagger 2.0 (`swagger` field) is
  refused naming Swagger as unsupported.
- **Local `$ref` only.** `$ref` values of the form `#/...` are
  resolved inside the same document (with `~0`/`~1` pointer decoding,
  a depth limit of 16, and cycle refusal). External refs and remote
  refs are refused naming the unsupported ref. Refs are resolved where
  this contract reads a node: path items, operations, parameters,
  request bodies, and parameter schemas.
- **Methods:** `get`, `post`, `put`, `patch`, `delete`. `options`,
  `head`, and `trace` operations are refused naming the unsupported
  method (HEAD has no body framing here).
- **Parameters:** `in: path`, `query`, and `header` are supported.
  `in: cookie` is refused naming the unsupported location. Path-level
  `parameters` are inherited by operations and overridden by the
  operation's same `(name, in)` entry. `in: path` parameters must be
  `required: true`; every `{name}` placeholder in the path template
  needs an exact-name `in: path` parameter, and every `in: path`
  parameter must name a placeholder — otherwise the connection is
  refused naming the operation and parameter. Header parameters may
  not name transport-owned headers (`host`, `content-type`,
  `content-length`, `connection`, `transfer-encoding`, `accept`,
  `user-agent`, `authorization`, `cookie`, `proxy-authorization`).
- **Request bodies:** only JSON media types (`application/json` or a
  `*+json` type) are supported. An operation whose `requestBody` has no
  JSON media type is refused naming the content types present. The
  body is the top-level `body` tool input; a parameter named `body`
  colliding with it is refused. `required: true` on the request body
  makes `body` required.
- **Path templates:** start with `/`, visible ASCII, at most 512 bytes,
  no `?`, `#`, or `\`; placeholders are `{name}` with non-empty names
  of `[A-Za-z0-9_.-]`, balanced and non-nested.
- **Bounds:** at most **128 operations** per connection (more refuses
  naming the count and cap); at most 1024 bytes per tool description;
  at most 32 tool input fields (Wisp's descriptor limit); an operation
  that exceeds the field limit is refused naming the operation. Specs
  are capped at 2 MiB.
- **Not interpreted:** response schemas are not used for result typing
  or signatures; `default`/`example` annotations are not rewritten (they
  never reach the model — only input field names and scalar kinds do);
  `securitySchemes`, `security`, `callbacks`, `links`, and webhooks are
  ignored. Authentication is only the declaration's `auth` block
  (env-named header, basic-from-env, or OAuth2 client credentials; see
  `docs/design/connection-auth-v0.md`).

## Operations become tools

- A connection tool's mapped name is **`<connection>__<tool>`**, where
  `<tool>` is the sanitized operation name, at most 64 bytes:
  - With `operationId`: ASCII alphanumerics, `_`, and `-` are kept;
    other characters become `_`; runs of `_` collapse to one; leading
    and trailing `_`/`-` are trimmed; an empty result falls back to the
    derived name; a leading non-alphanumeric gets `op_`; overlong names
    are cut to 64 bytes on an ASCII boundary and trimmed again.
  - Without `operationId`: `<lowercase method>_<sanitized path>`, where
    the path without leading/trailing `/` turns runs of non-alphanumeric
    characters into `_`, collapses, trims, and falls back to just the
    method for `/` (for example `GET /pets/{petId}` → `get_pets_petId`).
- Duplicate mapped tool names within one connection (including two
  `operationId`s that sanitize alike) refuse the connection naming the
  duplicate; a connection reserves `<name>__*`, and a mapped name
  colliding with an existing catalog tool or another connection's
  namespace refuses that connection naming both names.
- Tool description: the operation's `summary` if non-empty after
  whitespace normalization, else `description`, else
  `"<METHOD> <path>"`, capped to 1024 bytes.
- Input schema: every supported parameter becomes a top-level field
  named by the parameter's `name`, required when the parameter is
  required, with kind `string`/`integer`/`number`/`boolean` from the
  schema's `type`; array/object schemas (and schemas without a scalar
  type but with `properties`/`items`/combinators) map to Wisp's `json`
  kind. A JSON request body becomes an optional/required top-level
  `body` field of kind `json`. All connection tools pass through the
  same catalog build and strict argument schema validation as any other
  tool; the descriptor carries default shaping (no offload, advertised
  directly, searchable through `eve__search`).
- Catalog ownership: connection tools are built in one staged registry
  plugin owned by plugin id `openapi` (not `eve-host`), so they cannot
  claim `eve__*` names. Connection tools are advertised directly (like
  Wisp's MCP tools) and are also searchable through `eve__search`; they
  are not deferred behind `eve__tool` as in eve.

## Call execution

Every connection call is an ordinary cataloged tool call: exact
hard-deny (`policy.deny_tools`), base/per-tool policy, approval shapes
(`always`/`once`/`auto`/`steered`), destructive gate, permission hooks,
argument validation, executor, and journal apply under the mapped name
`<connection>__<tool>`. There is no approval bypass and no pre-approval.

### Request mapping

Arguments are a strict JSON object matching the descriptor (unknown
fields and wrong kinds fail before any socket opens). Parameter values
must be JSON scalars (string, integer, number, or boolean); object or
array values for path/query/header parameters fail the call naming the
parameter.

- **Path:** each `{name}` placeholder is replaced by the matching
  parameter value percent-encoded on UTF-8 bytes (unreserved
  `A-Za-z0-9-._~` kept, everything else `%XX`, including `/`). A value
  exactly `.` or `..` is refused. The base URL's path prefix is joined
  with the operation path; if the base URL path ends with `/`, one slash
  is removed.
- **Query:** present query parameters append `?name=value` pairs (names
  and values percent-encoded) in spec declaration order.
- **Header:** present header parameters, the declaration's static
  headers, and the auth header must all have visible-ASCII/tab values; a
  duplicate header name (case-insensitive) across sources fails the
  call naming it.
- **Body:** the `body` argument is serialized as compact JSON, capped at
  64 KiB (over refuses naming the cap). `Content-Type: application/json`
  and `Content-Length` are added by the transport; no body means no
  content-type.
- **URL:** scheme, host, and port come only from the validated
  `base_url`; model input can only fill percent-encoded path segments
  and query values. The final request target path+query is visible ASCII
  and the full URL stays within 2048 bytes (over refuses naming the
  bound).
- **Auth:** when `auth` is declared, the host resolves the declared shape
  at call time: the v0 env header (env read every call, not cached at
  load), basic auth from `username_env`/`password_env`, or an OAuth2
  client-credentials bearer whose access token is fetched from `token_url`
  and cached until refreshed before expiry (details and bounds in
  `docs/design/connection-auth-v0.md`). Unset, empty, whitespace-only,
  or header-unsafe values fail the call before any request opens naming
  the environment variable and never the value. The value is formatted
  with the configured prefix into the configured header. It is never
  written to errors, notices, journal arguments, tool output, or `Debug`
  state. Token requests use the shared bounded HTTP client with a
  10-second deadline, form encoding, no redirects, and no retries.

### Wire behavior and response shape

- Outbound HTTP uses the existing std+rustls client (`web_http`, the
  same bounded HTTP/1.1 exchange the web tools use): rustls 0.23 with
  compiled-in webpki roots, no environment proxy, no cookie jar, no
  ambient credentials, `Connection: close`, one request per call.
  Methods are `GET`, `POST`, `PUT`, `PATCH`, `DELETE`; body bytes are
  written at most once.
- **No retries and no redirects.** Any 3xx is a failed call naming the
  status (the `Location` is never dialed and no credentials are sent
  anywhere else).
- **Timeout:** one overall deadline (`timeout_ms`, default 15 s) covers
  resolution, connect, TLS, request write, and response read. There is
  no mid-call cancellation handle in v0; the call ends at its deadline.
- **Response caps:** response headers 16 KiB, body **256 KiB** (over
  refuses the call naming the cap; bodies are never truncated). The
  shaped result is at most **256 KiB**; a result larger than that after
  escaping refuses naming the result cap. `Content-Encoding` must be
  absent or `identity`; compressed responses are refused, not decoded.
- **2xx responses:** the model receives one compact JSON object:

  ```json
  {
    "status": 200,
    "statusText": "OK",
    "body": { "pets": [] }
  }
  ```

  `statusText` is the response reason phrase (control characters
  flattened, bounded to 128 bytes). For `application/json` or `*+json`
  response media types, `body` is the parsed JSON value (float numbers
  supported); empty JSON body is `null`; invalid JSON on a 2xx fails
  the call naming the parse problem. For `text/*` or an absent
  content-type, `body` is a JSON string of the UTF-8 body (invalid UTF-8
  refuses). Any other media type (binary, HTML is text, etc.) is
  refused naming the content type; binary bytes are never returned.
- **Non-2xx responses:** the call fails with `HTTP <status>
  <statusText>` plus a bounded, control-character-cleaned head of the
  response body (up to 512 bytes when it is UTF-8 text); request headers
  and credentials are never included. The failed result is journaled
  like every tool failure.
- **Transport errors:** resolution, connect, TLS, write, read, timeout,
  and oversized-body failures are failed calls naming the mapped tool
  and the reason; the call is never retried.

## Authority and the address-policy question

- **Ambient authority, no sandbox.** Connection tools run in-process
  with the operator's ambient OS authority, like every host tool. The
  approval gate authorizes a call; it does not confine what the process
  can reach. No sandbox, isolation, or certification claim is made.
- **Normal approval model.** `policy.deny_tools` exact names block a
  connection tool before any schema/shape check; base/per-tool rules,
  approval shapes, hooks, and journaling apply unchanged.
- **Destructive class.** `pluginapi::approval::destructive_class`
  classifies names by their method segment: after the last `/`, else
  after the last `__`. The segment's leading verb word (case-insensitive,
  split at `_`/`-` and camelCase boundaries) is matched against the
  verb table (`run`/`exec`/`bash`/`shell`/`sh` → Execution;
  `write`/`edit`/`delete`/`remove`/`rename`/`mkdir`/`create`/`apply`/
  `commit`/`push`/`update`/`modify`/`patch` → Mutation;
  `fetch`/`post`/`put`/`request`/`upload` → Network). Thus
  `petstore__deletePet` and `petstore__createPet` classify as Mutation
  and are pinned to `Ask` under an armed destructive gate with an
  `Allow` default, while `petstore__getPet` stays unclassified. This is
  a name-shape policy prompt, not a proof of what the endpoint does.
- **What is enforced about endpoints.** At load time the connection's
  `base_url` (and `spec_url`) must be `https://`, or `http://` for a
  loopback host (`localhost`, `127.0.0.0/8`, `::1`). No userinfo,
  fragment, whitespace, or control bytes; base URLs carry no query.
  The model cannot change scheme, host, port, or header names; it can
  only supply values for the operation's declared parameters, which are
  percent-encoded or validated as header-safe, and `.`/`..` path values
  are refused. Redirects are never followed, so credentials cannot be
  forwarded to another origin. TLS verifies the base host against the
  compiled-in webpki roots; environment proxies are not honored.
- **What is the operator's responsibility.** Connection declarations
  are project files; when project trust is `never` the layer is
  disabled, and an untrusted repo can otherwise declare a connection
  whose `base_url` points at an internal service the operator can
  reach. Wisp deliberately does **not** apply the public-only SSRF
  address guard to operator-configured connection endpoints: internal
  services, intranet APIs, and loopback fixtures are legitimate targets
  the operator chose. The host resolves the configured host once per
  call under the deadline and dials the resolved addresses (no DNS
  rebinding between resolve and dial). The operator owns the endpoint
  choice, its network exposure, and the credential placed in the
  environment variable; the connection holds whatever that variable
  holds. No domain allowlist, network policy, multi-tenant credential
  broker, or per-user token is shipped.

## Explicitly not shipped

- **No YAML specs and no Swagger 2.0.** OpenAPI 3.0.x/3.1.x JSON only;
  YAML and Swagger 2.0 are refused naming the unsupported shape.
- **No inline spec object** in the connection declaration; use
  `spec_path` for a checked-in file or `spec_url` for a fetched one.
- **No interactive OAuth or sign-in flows**, no `connect()` provider,
  no per-caller/user auth or async-of-ctx tenant credentials
  (`principalType: "user"`), no `expiresAt`/refresh-token rotation, no
  secret manager integrations, no credential brokering beyond the
  declaration's own `auth` block (env header, basic, or OAuth2 client
  credentials) — see `docs/design/connection-auth-v0.md`. There is no
  connection event source (no connection webhooks, subscriptions, or
  `callbacks` handling).
- **No secret values in config.** Static headers cannot be transport
  headers or names that look credential-shaped (`authorization`,
  `cookie`, `proxy-authorization`, or names containing `token`,
  `secret`, `api-key`, `apikey`, or `password`); only the env-named
  `auth` header carries a credential.
- **No redirect following** (same-origin or cross-origin); a 3xx is a
  failed call, not a returned `location`.
- **No streaming responses**, no SSE, no chunked streaming delivery, no
  binary/form/multipart request or response bodies, no compression
  decoding, no charset transcoding (UTF-8 only).
- **No cookie parameters**, no response-schema result typing, no
  `providedArguments`, no per-connection approval policy override, no
  `toModelOutput` custom shaping (the bounded `response.pick` projection
  in `docs/design/connection-auth-v0.md` is the only body mapping), and
  no deferral behind `eve__tool`.
  The normal operator approval policy applies to every connection tool.
- **No retries and no connection pooling**; every call is one fresh
  connection, exactly-once write, bounded by its deadline.
- **MCP connection naming is unchanged**: existing MCP tools remain
  `mcp/<server>/<tool>`; only OpenAPI connection tools use
  `<connection>__<operation>` naming and `<name>__` reservation.

## Verification (offline)

- `crates/cli/tests/fixtures/openapi/petstore.openapi.json` is the
  committed fixture spec (OpenAPI 3.0.3 JSON with `$ref` parameters and
  schema, path/query/header/body operations, a derived-name operation,
  and failure routes).
- `crates/mcps/tests/openapi.rs` and unit tests in
  `crates/mcps/src/openapi.rs` cover pure declaration/spec validation:
  tool names and descriptors/schemas, `$ref` resolution, duplicate
  operation names, operation filters, bad spec and unsupported shape
  refusals naming the problem, bounds (operation count, spec size,
  descriptor fields), base URL rules, request planning/encoding, and
  response shaping.
- Unit tests in `crates/cli/src/connections.rs` drive the real loader
  and HTTP path against a loopback server implementing the fixture
  operations: project discovery under trust, spec path and spec URL
  loading, server-side verification of method/path/query/header/body
  mapping, response shaping, size caps, non-2xx and timeout error
  mapping, auth header read from the env-named variable at call time
  (and absent from errors), `deny_tools` hard-deny blocking a
  connection tool, destructive-class gating, namespace collisions, and
  the session catalog/executor path.

## Extension mounts

Extension bundles (`docs/design/extensions-v0.md`) contribute OpenAPI
connection declarations from `.wisp-chat/extensions/<name>/connections/`,
mounted as `<name>__<connection>` (tools `<name>__<connection>__<op>`)
by the same runtime, catalog, and approval gate; a prefixed name
colliding with a project connection refuses the mount.
