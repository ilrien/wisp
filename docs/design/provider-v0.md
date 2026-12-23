# Provider contracts + OpenAI-compatible adapter (v0)

## Surface

New host-side crate `provider` (library only — no subprocess,
no binary). Two layers:

1. **Contracts** (`provider.rs`): `ChatRequest` (model, messages,
   tools?, `stream_options.include_usage` always on), `Chunk`
   (`Text`, `ToolCallDelta`, `Usage`, `Finish`), `FinishReason`
   (`Stop`, `Length`, `ToolCalls` — cancellation reports
   `ProviderError::Cancelled`, never a finish reason), `Usage`
   (`prompt_tokens`, `completion_tokens`, `total_tokens`),
   `ProviderError` (`Transport`, `Timeout`, `Status`,
   `Protocol`, `Cancelled`), `CancelFlag` (atomic bool,
   cloneable, checked between reads), `ProviderConfig`
   (`base_url` http-only, `api_key`, `model`, timeouts).
2. **OpenAI adapter** (`openai.rs`): `POST {base}/chat/completions`
   with `stream: true`, Bearer auth, SSE response parsed
   incrementally into `Chunk`s delivered to a caller callback.
   Implements no `loop` trait in v0 (loop wiring is M1);
   the chunk vocabulary is designed to map 1:1 onto
   `ProviderEvent` (`Text`→`TextChunk`, assembled
   `ToolCallDelta`s→`ToolCall`, `Finish`→`TurnEnd`).

## Non-goals (v0)

- ~~`https://` refused loudly~~ — superseded by EVE-54 (see
  `provider-matrix-v0.md`): rustls + Mozilla roots are vendored,
  `https://` upgrades the socket at connect with SNI and
  hostname/IP verification, and an `https://` loopback fixture
  with a checked-in test root proves it offline. Non-HTTP
  schemes, empty hosts, and IPv6 literals are still refused.
- No retries, no backoff: `429/5xx` surface as `Status` with a
  token-safe body head. Retry policy is M1.
- No non-streaming fallback: `stream: true` always; the mock
  proves the streaming path.
- `[DONE]` terminates the stream and the adapter returns
  without inspecting trailing bytes (post-terminator bytes are
  transport padding, not protocol — strictness there would
  demand unbounded reads on close-delimited bodies).

## HTTP subset (std only, no client deps)

- `TcpStream` to `127.0.0.1`-or-`localhost`-or-any `http://`
  host (tests use loopback; non-loopback is allowed but
  documented as operator choice), `Content-Length` request,
  response accepts `Content-Length`, `Transfer-Encoding:
  chunked`, or close-delimited bodies.
- Caps: `MAX_RESPONSE_BYTES = 1 MiB` total, `MAX_LINE_BYTES =
  64 KiB` per SSE line, connect+send deadline and idle-read
  deadline from config (default 30 s / 300 s max). Both are the bounds
  between a broken or hostile server and the host's memory, on the only
  path where a server chooses how much to send, and both are pinned by
  fixtures that make the cap the *discriminator*: the same framing
  streams fine small and is refused large
  (`the_response_cap_refuses_a_stream_the_same_framing_accepts_small`,
  `the_line_cap_refuses_one_line_the_same_stream_accepts_small`).
  Neither cap had a fixture before — they existed in the
  implementation and in this sentence only.
- Header parsing: status line `HTTP/1.x NNN`; anything else is
  `Protocol`. Non-2xx → drain bounded body head → `Status`
  (oversize error bodies truncate to the head cap; the status
  is never lost to an error page).

## SSE mapping

- Lines starting `data:`: `{...}` parsed as a chat chunk
  (`choices[0].delta.content` → `Text`,
  `delta.tool_calls[]` (`index`,`id`,`function.name`,
  `function.arguments` fragments) → `ToolCallDelta`,
  `choices[0].finish_reason` → `Finish` (`stop`→`Stop`,
  `length`→`Length`, `tool_calls`→`ToolCalls`, anything else →
  `Protocol`)); top-level `usage` → `Usage`.
- `data: [DONE]` → end of stream; stream ending without it is
  `Protocol` ("truncated stream"). Blank lines ignored; lines
  without a colon ignored; `event:`/`id:`/`retry:` lines
  ignored (forward-compat).
- Incremental parser owns a byte buffer; unit tests feed it
  split at every boundary (deterministic segmentation proof —
  no sleeps anywhere).

## The read yields

The socket read waits a short poll interval
(`DEFAULT_POLL_INTERVAL`, 80 ms — the cadence Pi's loader ticks at)
and then hands the turn back to the caller. The idle deadline and
the cancel flag stay in the read's own loop, so a poll that finds
nothing is not a failure: the read checks the stop flag, checks the
deadline, hands control back through the sink, and tries again.

This is the difference between a provider that is slow and a surface
that is frozen. The read used to block for the whole idle deadline,
so a provider that was thinking held the surface for as long as the
deadline allowed: no repaint, no keyboard, no stop. Now the silent
provider costs the caller a repaint and nothing else.

The idle deadline is measured from the **last byte received**, not
from the start of the read. A provider that keeps talking never
trips it, and one that goes quiet trips it exactly as before: the
deadline is the same deadline, checked at a finer grain. A peer that
answers in pieces, with gaps between them, is still read whole — the
gap is the provider's pace, not a stall.

The yield is a first-class event, not a silent gap:
`ProviderEvent::Heartbeat` reaches the caller's one sink beside
`ProviderEvent::Chunk`, so the caller can repaint and read the
keyboard while the provider thinks. `stream()` keeps its old
signature and ignores the heartbeat; `stream_with_heartbeat()` is
the shape a surface uses. The TLS handshake is completed before the
short interval is armed, so a handshake that needs more than one
round trip is not cut short by it.

## Cancellation

`CancelFlag` (`Arc<AtomicBool>`, `Clone`): callback (or another
thread) sets it; the read loop checks after every chunk
delivery and after every read → `ProviderError::Cancelled`.
Socket drop closes the connection so a blocked mock reader
sees EOF promptly. Cancel wins over finish: a flag set before
`[DONE]` is consumed reports `Cancelled` even if the tail is
already buffered.

## Redaction

`ProviderConfig` has a manual `Debug` impl printing
`api_key: "<redacted>"`; the key is built into the
`Authorization: Bearer …` header bytes at send time, and is also
handed to the credential funnel that filters peer-controlled
strings.
Test asserts `format!("{:?}", config)` never contains the key.
`Clone` is derived (it copies the key in memory but prints
nothing); `Display` is not implemented
(deliberately — no accidental logging surface).

Every peer-controlled string that can reach a `Display`, the UI, or
the journal passes one funnel
(`crates/provider/src/redact.rs`): the credential-shaped half
(a well-known vendor prefix followed by a plausible key run) and,
where the adapter has the key, an exact comparison against it. The
exact half is the only one that sees an opaque key — a
self-hosted endpoint's token has no prefix to recognise — and it
runs before any diagnostic cap truncates the peer text, or a key
longer than that cap is cut down to a shape neither half
recognises. The HTTP body path and the SSE stream path share the
funnel: a provider that echoes the credential in an error body, in
a stream error frame, in a refusal reason, or in an unknown finish
reason cannot publish it.

## Error taxonomy

- `Transport(String)`: refused/connect/IO, token-safe head.
- `Timeout`: connect/send/idle deadline exceeded.
- `Status { code: u16, head: String }`: non-2xx with bounded
  body head (covers 401/429/5xx + mocks).
- `Protocol(String)`: bad status line, bad headers, bad JSON,
  unknown finish reason, oversize line/body. A stream that ends
  without declaring a finish reason is not a framing verdict: it
  is a clean `Stop` when the turn delivered content, and
  truncation (`Transport`) when it did not. Truncation (EOF
  without the terminal marker) is `Transport` since EVE-53 —
  retryable, never a framing verdict.
- `Cancelled`: cancel flag observed. Never retried by the
  adapter; the caller decides.
