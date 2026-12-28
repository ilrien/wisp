# Built-in web tools v0 (`web_fetch`, `web_search`)

Phase 2 parity slice: eve's built-in web tools, shipped SSRF-safe and
offline-fixtureable. Contract first; the host path ships against this
document.

Cited eve docs (main-branch docs; read 2026-12-28):

- `https://eve.dev/docs/concepts/built-in-tools` — sections
  `web_fetch` and `web_search` (the pages the tool list links to).
- `https://eve.dev/docs/evals` — the `web_search` tool stub shape and
  the `{ query: string }` input.

Wisp reimplements the behaviour in Rust; only the semantics are cited
here. Eve documents its `main` branch and can include unreleased
changes; version-matched docs live at `node_modules/eve/docs/` in an
installed eve project.

## What eve does (the target semantics)

- `web_fetch` fetches URLs from the app runtime. It follows up to ten
  redirects and checks every destination for SSRF safety. Non-success
  responses return plain text with the response body when available.
- `urlPolicy: "seen-only"` (or `seenUrls()`) blocks model-invented URLs
  before any request runs. It admits URLs from direct user messages and
  structured `web_search` `.url` results, excluding `eve.imported`,
  `<slack_thread_context>`, framework messages, and untrusted tool
  output by default. Redirect targets are checked pre-request, and on
  remote providers the reported final URL is checked before content is
  returned. A custom policy function receives `messages`, `isSeenUrl()`,
  `phase`, and `ctx.channel`.
- `web_fetch` optionally routes through a remote backend (`exa`) or a
  custom `fetch` backend with `provider`; the direct fetch from the app
  runtime is the default.
- `web_search` uses provider-managed web search (AI Gateway models use
  Parallel unless `provider` is set; direct providers use native search;
  Exa, Browserbase, and Tako are selectable). Provider-managed search
  appears only for supported model providers; a model without search in
  production does not get `web_search`. Results are structured and carry
  `.url` entries.

## Wisp declaration surface

Both tools are **optional built-ins** under the existing user-layer
`tools.builtins` key (the same opt-in mechanism as `diagnostics` and
`ask_question`), absent from the default catalog and absent from the
default loadout:

```text
tools.builtins = web_fetch,web_search
```

- Enabled only when the user config names `web_fetch` and/or
  `web_search`. Leaving the key unset (or empty) keeps both off: no
  schema is sent and a direct call returns `Unavailable`.
- A project-layer `tools.builtins` value is ignored with one notice and
  cannot enable either tool.
- An unknown, empty-entry, or duplicate value disables optional
  built-ins with one session notice instead of blocking startup.
- Existing optional built-ins (`diagnostics`, `ask_question`) are
  unchanged.

Wisp ships both as opt-in rather than in the default catalog (eve's
`web_fetch` is a default tool): egress from a tool is a capability the
operator grants explicitly, and the offline-first default catalog must
not open sockets on its own.

The model-visible tools are `tool/web_fetch` and `tool/web_search`
(host namespace, matching `tool/diagnostics` and `tool/ask_question`).
Each passes the same catalog build, exact hard-deny
(`policy.deny_tools`), approval shape/base policy, permission-hook,
executor, and journal path as every host tool. `pluginapi`'s
`destructive_class("tool/web_fetch")` classifies it as `Network`
because its method is `fetch`; `tool/web_search` is not classified.
Both are read-only with respect to the workspace (no writes or execution)
and are gated by the operator's normal approval policy — no eve-style
exemption.

### Tool schemas

`tool/web_fetch`:

```json
{
  "url": "string, required, 1..=2048 bytes, absolute http:// or https:// URL"
}
```

`tool/web_search`:

```json
{
  "query": "string, required, 1..=512 bytes, non-empty, no control characters",
  "limit": "integer, optional, 1..=10, default 5"
}
```

Unknown fields and wrong types are refused by the gate's strict schema;
the tool's own parser repeats the bounds and loads the result error
into the journaled failure the model reads.

Both descriptors carry `shaping.offload = Some(OffloadContent::default())`
(20,000-byte model threshold, `Inline` fallback) with all other shaping at
its defaults, so an oversized result can be offloaded through the existing
tool-result shaping path like any other host tool.

### Configuration keys (user layer only)

- `web.url_policy = any | seen-only` — default `any`. The `tool/web_fetch`
  URL admission policy (the seen-URL guard below). The SSRF guard always
  applies, under both values.
- `web.search_endpoint = <absolute http/https URL>` — default empty. The
  operator's search provider endpoint; loopback is allowed because the
  operator chose it (it is not model-controlled). Empty means no
  provider is configured and `tool/web_search` refuses cleanly on call.
- `web.search_api_key_env = <ENV_NAME>` — default empty. Names an
  environment variable holding the bearer token sent only to the
  configured search endpoint. The value is never stored in config, never
  written to the journal or error text, and never sent to a fetched URL.

All three keys are user layer only; a project-layer suggestion is
retained only to produce one "ignored" notice and never changes the live
setting. An invalid value degrades the web tools to disabled with one
session notice (the same degrade-with-notice rule as `tools.builtins`),
rather than blocking startup. Endpoint syntax is validated (scheme
`http`/`https`, non-empty host, no userinfo, no fragment, no whitespace
or control bytes, ≤ 2048 bytes); the API-key env name must be a plain
env identifier.

## `web_fetch` security contract

The guard is **defense-in-depth for this tool's own requests**, not a
sandbox and not an isolation boundary: every other host tool (shell,
loadout subprocesses, MCP servers) still runs with the user's ambient
authority and can reach any address the operating system allows. The
guard refuses a fetch before any socket opens; it does not contain
anything else.

### Scheme and URL allowlist

- Only lowercase `http://` and `https://` are admitted. `file:`, `ftp:`,
  `gopher:`, `data:`, `javascript:`, and every other scheme refuse.
- The URL is ASCII visible text (bytes `0x21..=0x7e`), ≤ 2048 bytes,
  with no whitespace, control bytes, backslash, or fragment (`#`).
- Userinfo (`user:pass@host`) is refused: the tool has no credential to
  send and never forwards URL credentials.
- Host: a lowercase ASCII DNS name (labels of alphanumerics and hyphens,
  no empty/leading-hyphen/trailing-hyphen labels, ≤ 253 bytes), an IPv4
  literal, or a bracketed IPv6 literal (no zone identifier). Port, when
  present, is `1..=65535`; default 80 for `http`, 443 for `https`.
- Path defaults to `/` and carries the query; fragments are never sent
  and redirect fragments are stripped.

### Address policy

After parsing, the host is either a literal address (checked directly)
or resolved through the system resolver with a bounded deadline. **Every
resolved address is checked; if any address is non-public the whole URL
is refused** — a hostname with one public and one loopback answer is
refused, not raced.

Refused IPv4 ranges: `0.0.0.0/8` (unspecified/this-network),
`10.0.0.0/8`, `100.64.0.0/10` (CGNAT), `127.0.0.0/8` (loopback),
`169.254.0.0/16` (link-local, cloud metadata), `172.16.0.0/12`,
`192.0.0.0/24` (IETF protocol assignments), `192.0.2.0/24` (TEST-NET-1),
`192.88.99.0/24` (6to4 relay anycast), `192.168.0.0/16`,
`198.18.0.0/15` (benchmarking), `198.51.100.0/24` (TEST-NET-2),
`203.0.113.0/24` (TEST-NET-3), `224.0.0.0/4` (multicast), and
`240.0.0.0/4` (reserved and `255.255.255.255` broadcast). Every other
IPv4 address is public for this guard.

Refused IPv6: anything outside global unicast `2000::/3`, plus, inside
it, `2001::/32` (Teredo), `2001:2::/48` (benchmarking),
`2001:10::/28` and `2001:20::/28` (ORCHID), `2001:db8::/32`
(documentation), `2002::/16` (6to4), and `3ffe::/16` (6bone).
IPv4-mapped (`::ffff:0:0/96`), IPv4-compatible (`::/96`), NAT64
(`64:ff9b::/96`), unspecified (`::`), loopback (`::1`), unique-local
(`fc00::/7`), link-local (`fe80::/10`), site-local (`fec0::/10`),
discard (`100::/64`), and multicast (`ff00::/8`) are all refused. Mapped
IPv6 is refused outright rather than unwrapped, per the contract.

### Resolution and dialing discipline

- The guard resolves once per hop under the overall deadline and returns
  the checked `SocketAddr`s. The HTTP client dials **only those
  addresses** — it never resolves the hostname again, closing the
  DNS-rebinding window between check and dial.
- TLS uses the original hostname for SNI and certificate verification
  against the compiled-in webpki roots (`rustls 0.23` +
  `webpki-roots 0.26`, already in the lock file). No custom root store
  or environment override is read.
- Environment proxies are not honored (`std::net::TcpStream` only); the
  client connects to the checked address, not `HTTP_PROXY`.
- The redirect loop re-runs the full guard for every hop: parse, scheme
  check, fresh resolution, every-address check. A redirect to a private,
  loopback, link-local, or IPv4-mapped destination is refused before any
  socket for that hop opens.

### Redirects, timeouts, and caps

- Up to **10 redirects** (`301`, `302`, `303`, `307`, `308` with a
  `Location`). A missing `Location` on a redirect status is returned as
  a non-success response; an 11th redirect fails the call naming the
  hop limit.
- `Location` is joined against the current URL (absolute, scheme-relative,
  root-relative, relative, and query-only forms; dot segments normalized),
  bounded by 2048 bytes, re-checked by the seen-URL guard when enabled,
  and then re-admitted by the SSRF guard.
- One overall 15-second deadline covers DNS, connect, TLS, headers,
  body, and every redirect hop; connect attempts and reads use the
  remaining deadline (there is no separate per-connect budget).
- Response headers are capped at 16 KiB; more fails the call.
- The raw body read stops at **256 KiB** (or at the end of the body if
  smaller). Oversize is not an error: the first 256 KiB are kept and
  `truncated` is `true`. The connection is closed, not drained.
- Extracted text is capped at **64 KiB** on a UTF-8 character boundary;
  cutting the text sets `truncated` too.
- `Transfer-Encoding` supports `identity` (absent), `Content-Length`,
  chunked, and until-close. Unknown transfer codings are refused.
  `Content-Encoding` must be absent or `identity` on a successful
  response: compressed bodies are refused, not decoded (there is no
  decompressor in v0).

### Content-type handling and result shape

Media types are read from `Content-Type` (parameters stripped, name
lowercased). Absent `Content-Type` is treated as `text/plain`. Accepted
text types are `text/*` and the structured text types
`application/json`, `application/xml`, `application/xhtml+xml`,
`application/javascript`, `application/ld+json`, and
`application/x-ndjson`. Any other media type (`image/*`,
`application/octet-stream`, `application/pdf`, `application/zip`, …) is
refused as a failed call naming the content type; binary bytes are never
returned to the model.

Charset: absent, `utf-8`, or `us-ascii` only. Another declared charset
or invalid UTF-8 bytes on a 2xx response is refused with a named reason
(no transcoding; the model can still open the URL outside the tool).
Redirection is not followed from meta tags.

HTML conversion: `text/html` and `application/xhtml+xml` bodies are
converted to deterministic plain text before truncation: comments,
`<script>`, `<style>`, and `<noscript>` blocks are dropped; block and
line-break tags (`p`, `div`, `li`, `tr`, `h1`–`h6`, `br`, `pre`,
`blockquote`, `section`, `article`, `header`, `footer`, `table`, `ul`,
`ol`, `dt`, `dd`, `hr`) become newlines; remaining tags are stripped;
common named and numeric entities are decoded; whitespace is normalized
(blank-line runs collapse to one, line ends are trimmed). Control
characters other than newline and tab are folded into whitespace; plain-
text bodies normalize CR/CRLF line endings and replace control
characters other than newline and tab with spaces. No DOM, CSS, or
JavaScript is evaluated.

Result shapes:

- **2xx text response** — a JSON object the model reads:

  ```json
  {
    "url": "https://example.com/start",
    "final_url": "https://example.com/page",
    "status": 200,
    "content_type": "text/html",
    "truncated": false,
    "text": "Page title\n\nBody text…"
  }
  ```

  `url` is the requested URL, `final_url` the canonical URL after
  redirects, `content_type` the media type (no parameters), `truncated`
  true if the raw body cap or the text cap cut anything, and `text` the
  extracted text.
- **Non-2xx response** — plain text starting with `HTTP <status>`,
  followed by a blank line and the extracted body text when the body is
  text-compatible, UTF-8, and under the cap. A binary, compressed, or
  undecodable error body is omitted; the status line is still returned.
  This matches eve's non-success response shape; it is a successful tool
  call, not an error result.
- **Refusals and transport failures** — a failed tool call whose text
  names the reason (URL/scheme policy, non-public address, seen-URL
  guard, resolution failure, timeout, TLS failure, redirect limit,
  unsupported content type/encoding/charset, invalid UTF-8, oversized
  header). The failure is journaled like every other tool failure.

### No credential forwarding

`tool/web_fetch` sends only transport-owned headers: `Host`,
`User-Agent: wisp web_fetch`, `Accept`, `Accept-Encoding: identity`, and
`Connection: close`. It reads no cookie jar, no `~/.config/wisp`
credential, no environment secret, and no header from the operator's
provider or channel configuration. URL userinfo is refused. No
`Authorization`, `Cookie`, `Proxy-Authorization`, or `Referer` header is
ever sent, and redirects carry none. The search API key from
`web.search_api_key_env` is never visible to this module.

### Seen-URL guard (`web.url_policy = seen-only`)

When `web.url_policy = seen-only`, the fetch URL is additionally
admitted only if its canonical form is in the session's seen-URL set:

- URLs appearing in direct user messages in this session: the operator's
  journaled prompt and operator/supervisor steer messages (the journal's
  `Operator` and `Supervisor` spoken notes).
- Structured `.url` values from successful `tool/web_search` results in
  this session (recorded when the tool returns its shaped JSON).

Excluded: tool outputs, assistant text, recalled memory, project docs
and context blocks, imported context, framework messages, and redirect
targets unless they too were seen. Redirect targets are checked against
the same set on every hop before resolution.

URL normalization for the comparison: scheme and host lowercased,
default port removed, canonical IPv6 spelling, and the exact path+query
kept; fragments are not accepted in fetch URLs. Matching is exact — no
substring or domain-wide wildcard. `any` (the default) skips only this
seen-set check; the SSRF guard still runs. Refusals say the URL is not
in the seen-URL set and name `web.url_policy = seen-only`.

## `web_search` provider contract

### Provider seam

```rust
pub(crate) trait SearchProvider: std::fmt::Debug {
    fn search(&self, request: &SearchRequest) -> Result<Vec<SearchResult>, String>;
}
```

- `SearchRequest { query, limit }`; `SearchResult { title, url, snippet }`.
- Production adapter: `HttpSearchProvider`, built from
  `web.search_endpoint` and `web.search_api_key_env`. It is the only
  provider in a shipped binary and it talks to the operator's configured
  endpoint.
- **Offline fixture provider**: `FixtureSearchProvider` (test builds)
  returns scripted results or a scripted error and records every call's
  `(query, limit)`. Unit tests exercise result shaping and bounds through
  it with no socket.
- No configured provider: an `UnconfiguredProvider` returns a clean
  failure naming `web.search_endpoint`; the call fails normally and the
  model reads the reason. Nothing dials.

### Configured endpoint wire contract

The real provider is **operator-configured**: wisp ships no default
endpoint, no bundled search vendor client, and no paid/live search calls
in the gates. The endpoint is local configuration, not model input, so
it may be `http://` or loopback (including an offline fixture server in
the integration suite); its URL is still parsed under the same syntax
rules (scheme, host, port, path; no userinfo/fragment/control bytes).

- Request: `POST <endpoint>` with
  `Content-Type: application/json`, `Accept: application/json`,
  `User-Agent: wisp web_search`, `Connection: close`, and body
  `{"query":"…","limit":N}`.
- Credential: only when `web.search_api_key_env` is set. The host reads
  that environment variable at call time; unset or empty fails the call
  before any socket opens, naming the variable (never a value). The
  value rides one `Authorization: Bearer <value>` header to the
  configured endpoint only; it is never journaled, logged, shown in
  errors, or shared with `web_fetch`.
- Timeout: 10 seconds overall. Redirects are **not** followed: a 3xx
  answer is refused naming the status, and no `Location` is dialed.
  Non-2xx is refused naming the status.
- Response caps: headers 16 KiB, body 256 KiB (over refuses). Body must
  be JSON of the form:

  ```json
  {
    "results": [
      {"url": "https://example.com/a", "title": "A title", "snippet": "Short text"}
    ]
  }
  ```

  `results` is required; extra object fields are ignored. `url` is
  required and parsed under the same URL allowlist as `web_fetch`
  (`ParsedUrl::parse`: lowercase `http://`/`https://`, visible ASCII,
  no fragment/backslash/userinfo, 1..=2048 bytes, valid host and port)
  and then canonicalized before shaping and seen-set recording. `title`
  and `snippet` are optional strings (missing/empty becomes `""`) and
  are truncated on UTF-8 boundaries to 300 and 1000 bytes. Malformed JSON,
  a missing/non-array `results`, a missing/invalid result URL, or more
  than 100 results fails the call with a bounded reason.
- Shaping: only the first `limit` results are kept (more are dropped and
  set `truncated: true`); the model sees one JSON object:

  ```json
  {
    "query": "...",
    "limit": 5,
    "truncated": false,
    "results": [
      {"title": "A title", "url": "https://example.com/a", "snippet": "Short text"}
    ]
  }
  ```

  The object is bounded to 64 KiB; trailing results are dropped and
  `truncated` flips to `true` when needed. Result URLs are recorded in
  the session seen-URL set only from this successful shaped output.
  Search results are never fetched automatically; the model must call
  `tool/web_fetch` and that call passes the full guard.

## Explicitly not shipped

- **No bundled search-vendor clients or billing**: no Exa, Parallel,
  Browserbase, Tako, AI Gateway, or model-vendor native web search
  integration, no fallback chains, no provider-specific options, no
  default endpoint or demo key. The real provider is operator-configured
  and the operator bears its access/cost; queries leave the machine only
  through that configured endpoint.
- **No remote `web_fetch` provider**: no Exa Contents or custom fetch
  backend; `tool/web_fetch` is the in-process guarded HTTP client only.
- **No JavaScript rendering, browser, or DOM**: HTML is reduced to text
  with a bounded deterministic stripper; no JS, CSS layout, meta-refresh
  following, PDF extraction, image/OCR handling, or binary decoding.
  Compressed responses are refused, not decompressed, and non-UTF-8
  charsets are refused, not transcoded.
- **No cookies, auth headers, session state, or proxy support**: fetch
  sends no credentials and reads no proxy environment; search credentials
  belong only to the configured search endpoint.
- **No custom `urlPolicy` predicate or domain allowlist**: only `any`
  and `seen-only`; `seenUrls({ allowDomains })` and per-channel policy
  callbacks are not shipped. Seen-URL matching is exact, not
  domain-wide.
- **No `robots.txt` fetch or rate limiting**; no retry loop, no
  streaming fetch, no HTTP/2, no keep-alive connection pool.
- **No sandbox or isolation claim**: the guard covers only
  `tool/web_fetch`'s own outbound requests. Shell, loadout plugins, MCP
  servers, and provider traffic retain ambient user authority and are
  unaffected; a prompt-injected page can still influence the model
  within the tool's text output.
- **No new CLI command or config command surface**: both tools ride the
  existing catalog, `tools.builtins`, approval shapes, and journal;
  nothing is added to the command registry, so the pinned command counts
  and `comparison_claims.rs` / `pi_gap_claims.rs` stay unchanged.
- **No `web_search` provider fallback on provider failure or unsupported
  model**: a failed or unconfigured provider is a failed tool call the
  model reads; the provider is never chosen by model vendor.

## Regression coverage (shipped with the implementation)

- `ssrf` unit tests: URL parse refusals (scheme, userinfo, fragment,
  control bytes, port, overlong, IPv6 zone), IPv4/IPv6 public/refused
  matrix including loopback, private, link-local, multicast,
  unspecified, CGNAT, documentation, IPv4-mapped, NAT64, 6to4, Teredo,
  unique-local; literal and hostname admission with an injected fixed
  resolver; every-resolved-address refusal; redirect join and dot-segment
  normalization; canonical seen-URL extraction and matching.
- `web_http` unit tests against a loopback `TcpListener`: bounded
  GET/POST responses, `Content-Length`, chunked, truncation flag,
  oversize refusal, header cap, and deadline timeout.
- `web_fetch` unit tests against a loopback HTTP fixture with the
  test-only loopback address policy: successful JSON/text/HTML-to-text
  fetch, content-type field, no credential headers, size-cap truncation,
  binary content-type refusal, charset and content-encoding refusal,
  redirect chain and relative locations, redirect ending at a private
  address refused, 10-hop limit, timeout, seen-only guard (unseen URL
  refused before a socket; seen user/search URL admitted past the seen
  gate), and the deny-all egress fixture: the production address policy
  refuses the loopback listener before any connection is accepted.
- `web_search` unit tests: request parsing and bounds; fixture-provider
  shaping, limit, truncation, and malformed provider output refusal;
  missing provider clean refusal; HTTP provider against a loopback
  fixture endpoint (POST body, optional bearer header from the named env
  var, missing env refusal, no redirects, non-2xx refusal, malformed
  response refusal, result URL recording).
- Shipped-binary integration tests (`crates/cli/tests/optional_builtins.rs`):
  both tools are off by default and ignored from project config; enabled
  `tool/web_fetch` refuses loopback literals before connecting (target
  listener records zero connections), honours hard denial and approval
  policy, and `web.url_policy = seen-only` distinguishes unseen URLs from
  user-prompt URLs; `tool/web_search` refuses without an endpoint and
  succeeds against a configured loopback fixture endpoint, shaping
  results into the model-visible transcript with no live or paid calls.

## Honest authority

The SSRF guard and seen-URL policy protect `tool/web_fetch`'s own
requests; they are a guard, not a sandbox. Wisp still runs subprocess
plugins, shell tools, and configured MCP servers with ambient user
authority, and `tool/web_search` intentionally sends the query to the
operator's chosen endpoint. The docs and prompts must not claim network
isolation for the harness as a whole.
