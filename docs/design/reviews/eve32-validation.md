# EVE-32 validation — MCP adapter (`wisp-mcp`)

## Scope

Spec `docs/design/mcp-adapter-v0.md`; crate `crates/mcps`
(`lib.rs`, `stdio.rs`, `http.rs`, `bin/fixture-mcp.rs`,
`tests/mcp.rs`); one-line workspace + `wisp-provider` re-export
touches. No new external dependencies (`libc` already vendored
via `wisp-bash`); `Cargo.lock` gains only the path crate.

## Gates

- `scripts/verify.sh`: 5/5 PASS (fmt, check, clippy, test, msrv).
- Full suite `--workspace --locked --offline --no-fail-fast`:
  **319 passed, 0 failed** (296 EVE-31 baseline + 23 new:
  4 unit + 19 integration).
- `wisp-mcp` alone: 4 unit + 19 integration green, 3 consecutive
  full runs during development.

## Spec deltas (behavior locked during implementation)

1. **Death before any reply is `Transport`, not `Negotiate`.**
   `die-on-init` fixture exits before replying; the awaiting
   handshake sees EOF. The `Negotiate` dead-child branch stays
   for death *on* `notifications/initialized` (valid reply, then
   EPIPE), with the stderr tail attached.
2. **`die-after=N` is observe-then-die.** The fixture serves N
   replies, reads one more line, and exits *without answering*,
   so the next op deterministically fails as transport death
   (bytes written exactly once, outcome unknown). Exiting
   immediately after the Nth reply raced the client's
   `notifications/initialized` write and was nondeterministic.
3. **HTTP `post()` reads and discards the reply.** The scripted
   server logs before replying, so a returned `post`
   rendezvouses with server-side receipt — no sleep-based sync.
4. **Empty HTTP reply is `Transport`.** Closed-without-a-byte is
   death, not a message; 202-without-body stays `Protocol`.
5. **Socket `WouldBlock` (read/write timeouts) maps to
   `Timeout`,** not `Transport` — Linux returns EAGAIN on
   `SO_RCVTIMEO` expiry.
6. **SSE uses `SseParser` as a line splitter only;** `data:`
   payloads are extracted in `wisp-mcp` (blanks/comments/other
   fields skipped), because `push` yields raw lines.

## Bugs caught by tests (all fixed, all pinned)

- P1: `esc()` returns a *quoted* JSON string; request builders
  wrapped it in a second pair of quotes (`"name":""fail""`),
  so the fixture fell through to echo-empty. Fixed every
  `esc` site (`call_tool`, `read_resource`, `get_prompt`,
  `render_json`, stdio/HTTP string ids). Pinned by
  `stdio_call_execute_and_server_error` (fail → `Server -32000`).
- P2: `SseParser` yields lines, not events — first SSE test
  drafted against event semantics. Fixed with `sse_data`.
  Pinned by `http_sse_stream_refuses_server_requests`.

## Flake log (recorded, not regressed)

- `wisp-m0 m1_gate coding_session_read_edit_command_diff` failed
  once under a full-workspace parallel run; green in isolation
  (5/5) and green in the subsequent locked `--no-fail-fast`
  full run (319/0). Same class as the EVE-29 bash-cancel
  parallel-load flake. No code path it exercises was touched
  (only a fmt reorder of an `wisp-provider` re-export plus the
  additive `wisp-mcp` member).
- `http_sse_stream_refuses_server_requests` failed twice during
  development under parallel load (log race on `try_iter`);
  fixed structurally via the `post()` read-back rendezvous,
  green in all full runs since.

## P2 notes for reviewer

1. `McpClient::negotiate` dead-child branch (stdio) has no
   deterministic test — `die-on-init` covers death-before-reply
   (`Transport`); the branch is defensive. Acceptable?
2. No cancel handle in v0 — every wait ends at its deadline.
   Documented as the v0 limit; cancel arrives with a later loop
   integration item. Acceptable?
3. `read_resource`/`get_prompt` map to content/message
   extraction shared with tools; no separate approval kinds for
   resources/prompts in v0 (host decides which mapped tools to
   register). Acceptable?
4. Unix-only group kill (`#[cfg(not(unix))]` is a documented
   no-op with `Child` reap covering the leader) — same stance
   as `wisp-bash`. Acceptable?
