# EVE-26 review — provider contracts + OpenAI adapter

## Redaction — PASS
- Key sink is single: `src/openai.rs:193-197` builds `Authorization: Bearer {api_key}` header bytes; `write_all` only, never logged/stored elsewhere.
- `src/provider.rs:235-243` and `src/openai.rs:519-525` manual `Debug` redact to `"<redacted>"`; `redacted_summary` (`provider.rs:228`) omits key. No `Display` on `ProviderConfig`/`OpenAiAdapter` (only `ProviderError`, `JsonError`).
- All other `format!` touching secrets/bodies are safe: `parse_target` errors echo only `base_url`/`authority` (`openai.rs:39,67`); `bad tool schema {tool.name:?}` (`openai.rs:573`); `unknown finish_reason token_clean(..,64)` (`openai.rs:730`); `bad status token_clean(..,80)` (`openai.rs:540`); `Status` head via `token_clean(..,2048)` (`openai.rs:282`). `json.rs` errors carry offsets only, no input echo. `Target` derived `Debug` holds host/port/prefix only.

## Contract soundness — PASS
- `Chunk`/`FinishReason`/`Usage`/`ProviderError`/`CancelFlag` match `provider-v0.md`: `Stop/Length/ToolCalls`, `Transport/Timeout/Status/Protocol/Cancelled`.
- Cancel-wins: `check_done` (`openai.rs:642-651`) returns `Cancelled` on `is_cancelled` even at `[DONE]`; `feed` checks after every `on_chunk` and every read (`openai.rs:383,389`).
- Missing usage → zero: `unwrap_or(0)` for all three counters (`openai.rs:744-753`); `tool_calls` missing fields default (`703-710`).
- Unknown finish → loud `Protocol` (`openai.rs:727-732`).

## HTTP/SSE soundness — PASS with notes
- Construction refuses `https://`/non-`http://`, empty host, `[...]`, bad port (`openai.rs:38-73`); empty model refused (`openai.rs:128`); idle clamped (`openai.rs:136`). Covered by `tests/provider.rs:407-435` (6 bad URLs).
- Request: `POST {prefix}/chat/completions`, `stream:true`+`include_usage` (`openai.rs:563`), `Content-Length`, `Connection: close` (`openai.rs:193-202`); prefix honored (`tests/provider.rs:386-405`).
- Framing: `Content-Length`/`chunked`/close-delimited handled; `MAX_RESPONSE_BYTES` enforced cumulatively in `feed` (`openai.rs:367-372`); `MAX_HEADER_BYTES`/`MAX_LINE_BYTES` enforced (`openai.rs:224,611,618`); `Conn::push_front` preserves over-read (`openai.rs:480-486`); status strict `HTTP/1.0|1.1` (`openai.rs:534`); `SseParser::finish` detects cut tail (`openai.rs:625-631`). Segmentation-independence proven (`tests/provider.rs:437+`).
- `src/` has no `unwrap()`/`expect()`/`panic!`/`assert!`: hits are only `unwrap_or` and private `fn expect(byte)` (`json.rs:91`).

## MSRV 1.75 — plausible
- `rust-version="1.75"` (`Cargo.toml`); pin 1.97.1 (`rust-toolchain.toml`). Only post-1.65 API is `is_some_and` (1.70, `json.rs:290`); `strip_prefix`, `clamp`, inline `{var}` (≤1.58) fine. No `trim_ascii`, no `let-else`.

## Spec/validation accuracy — notes (doc-only)
1. Spec says "`Clone` is implemented manually" — code is `#[derive(Clone)]` (`provider.rs:201`). Behavior safe, doc wrong.
2. Spec HTTP subset lists only `Content-Length`/`chunked`; code + validation also accept close-delimited (`openai.rs:325-340,429-449`). Spec incomplete.
3. Spec "bytes after `[DONE]` are `Protocol`" — code returns `Ok(finish)` immediately (`openai.rs:411-418,434-440`), ignoring trailing bytes in same batch/body. Code is lenient/robust; spec overclaims.
4. Oversize non-2xx body (`>2048`) returns `Protocol("response exceeds 2048")` (`openai.rs:214,332`) instead of truncating to `Status{head}` as spec ("drain bounded head → Status") implies. Edge-case misclassification; no test covers it.
- Validation accurate otherwise: 11 `#[test]` counted, loopback-only (`TcpListener 127.0.0.1:0`), no `sleep`, no paid APIs/credentials (`API_KEY` is `test-key-that-must-never-leak`), no timing-dependent asserts (split writes + `recv_timeout` only).

## Review
- Correct: redaction, cancel-wins, usage defaults, framing caps, over-read, parser caps, MSRV, fixtures.
- Fixed: none (read-only).
- Finding P2: spec Clone/close-delimited/`[DONE]`-trailing/oversize-`Status` doc-vs-code gaps above with file:line proof.
- Merge verdict: OK with notes.

BLOCKERS: none