# EVE-26 validation — provider contracts + OpenAI adapter

## Contract

`docs/design/provider-v0.md`: host-side `wisp-provider` crate
defining stream chunks, finish reasons, usage, errors,
cancellation, and redacted configuration, plus an
OpenAI-compatible SSE adapter proven against a loopback mock
— no paid APIs, no user credentials, no network beyond
`127.0.0.1`.

## Implementation

- `crates/provider/src/provider.rs`: `ChatRequest` /
  `ChatMessage` / `ToolDef`, `Chunk` (`Text`, `ToolCallDelta`,
  `Usage`, `Finish`), `FinishReason` (`Stop`, `Length`,
  `ToolCalls`), `Usage`, `CancelFlag` (atomic, cloneable),
  `ProviderError` (`Transport`, `Timeout`, `Status`,
  `Protocol`, `Cancelled`), `ProviderConfig` with manual
  `Debug` (key → `<redacted>`), no `Display`, and a
  log-safe `redacted_summary`.
- `crates/provider/src/json.rs`: private bounded JSON
  subset (objects/strings/integers, depth ≤ 32, surrogate
  handling in the wisp-fs shape) plus a request string escaper.
- `crates/provider/src/openai.rs`: `OpenAiAdapter`
  (`POST {base}/chat/completions`, `stream: true`,
  `include_usage`, Bearer auth, `http://` only — `https://`
  refused, IPv6 refused); `Conn` buffered connection so
  header reads never swallow body bytes; incremental SSE feed
  with cancel-after-every-delivery (cancel wins over finish);
  `Content-Length` + `chunked` + close-delimited bodies;
  token-safe error heads; caller tool schemas validated
  before any byte is sent.

## Fixtures (`crates/provider/tests/provider.rs`, 12 tests)

Loopback `TcpListener` mock per test, one connection each,
raw request captured for assertion, no sleeps anywhere:
text stream (chunk sequence, usage counters, `Stop`, request
contract incl. auth/stream/model); tool-call deltas over
`chunked` framing (fragment assembly, `ToolCalls`);
mid-stream cancel (exactly one chunk, `Cancelled`, socket
drop EOFs the blocked mock); 401 → `Status` with safe head
(key absent); garbage status / pre-`[DONE]` close / unknown
finish reason → `Protocol`; broken tool schema sends nothing;
`/v1` prefix honored; `Debug`/summary redaction + URL/model
validation; SSE parser segmentation-independence over every
split point plus oversize/cut-tail refusal; oversize error
page truncates to `Status{500}` instead of misreporting
`Protocol`.

## Fixture-caught bugs (both fixed, both covered)

1. Leftover-order inversion: `read_until` prepended framing
   leftovers ahead of still-buffered (older) bytes, corrupting
   the stream whenever TCP segments coalesced (~40% failure on
   the chunked test). Leftovers are always newest, so `Conn`
   appends them (`push_back`) with the invariant documented.
2. Cap-check-before-search: a 2-byte chunk-size line followed
   by 400 coalesced payload bytes failed the 256-byte cap
   before the terminator was even sought. `read_until` now
   searches first and caps second.

Both were timing-dependent under parallel load and now pass
10/10 full-suite runs at `--test-threads=12`.

Evidence: `docs/design/reviews/eve26-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
