# EVE-32 review — MCP adapter (`wisp-mcp`)

Spec: `docs/design/mcp-adapter-v0.md`. Validation: `docs/design/reviews/eve32-validation.md`.
Crate: `lib.rs`, `stdio.rs`, `http.rs`, `bin/fixture-mcp.rs`, `tests/mcp.rs`, `Cargo.toml`.
Read-only; no source modified.

## Verdict: OK

## Correct (verified against code)

- **Transports match spec.** Stdio: absolute-path gate (`stdio.rs:spawn`), direct `Command` piped stdio, unix `setsid` group-leader + `kill(-pgid,SIGKILL)` cleanup. HTTP: `http://`-only `parse_target` refuses `https`/empty-host/`[IPv6]` (`http.rs`, `target_refuses_non_http`); one POST with `content-type: application/json`; single-JSON or SSE via `SseParser`; `Mcp-Session-Id` captured and resent (`handle_reply` + `http_negotiate_call_and_session_resend` asserts `sess-1` resent).
- **First-page lists.** `list_tools/resources/prompts` send `{}` with no cursor param and parse one page only (`lib.rs`).
- **Lossy scalar map.** `descriptor()` maps `integer/number/boolean→kinds`, everything else (incl. missing/`array`/`object`/union) → `String`; required stays required (`lib.rs`; pinned by `stdio_negotiate_lists_maps` + `mapping_schema_is_lossy_but_exact_at_name_level`).
- **No provider/loop authority.** `refuse_line`: `ping→{"result":{}}`, all else `−32601`, pure function, no host callback (`lib.rs`). Wired inline in stdio `call()` and HTTP SSE `pending_refusals` POSTs. No sampling/roots/elicitation bridge exists; deps are only `wisp-plugin-api, wisp-provider (esc/parse_json/SseParser), libc`. Pinned by unit `refuse_answers_ping…` + `stdio_server_authority_probes_are_refused_inline` (receipt shows `result:{}` only for ping, `−32601` otherwise) + `http_sse_stream_refuses_server_requests`.
- **Exactly-once / no retry.** Stdio `call()` writes once via `write_line`; any post-write failure (timeout/EOF/overlong/bad-json) `kill()`s, sets `dead`, returns `Timeout`/`Transport`; `check_dead` blocks reuse. HTTP `call()`/`post()` single `TcpStream`, single `write_all`, no retry loop, no reconnect; SSE refusals best-effort (`let _ = post`). Pinned by `stdio_timeout_settles_unknown…` (1 receipt line, 2nd call `Transport`) and `http_slow_server_times_out…` (exactly 1 `tools/call` POST).
- **Timeout poisons correctly.** Stdio timeout → group kill + poison (spec: kill stdio). HTTP timeout → close conn, client struct stays usable ("poisons nothing else"). Matches spec §Exactly-once. `WouldBlock→Timeout` mapping present in both (`stdio` recv-timeout arm; `http` write/read arms + `read_all`).
- **Error taxonomy.** 5 variants exactly as spec; `Server{code,message}` head-cleaned to 1024 chars via `head_line`. All 4 discriminants hold: empty HTTP reply→`Transport` (`handle_reply` trim-empty; `http_transport_death…`); 202-no-body→`Protocol` (`one_message` parse-fail; `http_202_without_result…`); death-before-reply→`Transport` EOF (`die-on-init`; `stdio_death_before_reply…`); un-offered family→`Protocol` before I/O (`require()`; `execute` prefix checks also `Protocol`).
- **Tests pin negotiation/timeout/crash/denial/transport-death, no sleep sync.** 4 unit + 19 integration as claimed. `bad-version` names both versions; `slow`+300 ms deadline; `die-after=2` crash; receipt-file denial proves zero `call` lines; `die`/`garbage`/`oversize`(300 KB)/`probe` covered. No `sleep` in tests/fixture (only `park`, client deadlines, bounded 5 s `read_until_id`); `post()` read-back rendezvous + pid+ nanos receipts are parallel-safe.
- **Unsafe is audited pattern only.** Two `unsafe` blocks total: `setsid` in `pre_exec`, `kill(-pid,SIGKILL)` in `kill_group`, each with SAFETY comment citing wisp-bash. `#[cfg(not(unix))] kill_group` no-op + reap documented; `Cargo.toml` explains `unsafe_code` exception. No other `unsafe`.

## P2 notes (validation.md §P2 — answers)

1. **Dead-child-on-`initialized` branch untested — Acceptable.** Defensive EPIPE race; `die-on-init` pins the deterministic death-before-reply (`Transport`) path. Branch keeps stderr tail diagnostics; leave as-is.
2. **No cancel handle — Acceptable for v0.** Every wait ends at its deadline; timeouts kill stdio group / close HTTP conn. Documented in `McpConfig` + module docs. Defer cancel to loop-integration item.
3. **Shared extraction, no separate approval kinds for resources/prompts — Acceptable.** Host decides registration; name-level Allow/Ask/Deny over `mcp/<server>/<tool>` is the gate. No authority leak.
4. **Unix-only group kill — Acceptable.** Same stance as `wisp-bash`; non-unix documented no-op with leader reap. No change.

## P2 observations (non-blocking, optional)

- P2: HTTP session-header capture handles `mcp-session-id:`/`Mcp-Session-Id:` only, not arbitrary casing (e.g. `MCP-SESSION-ID`). Consider case-insensitive compare; current fixtures cover the two forms.
- P2: `require()` un-offered-family path has no dedicated integration test (all stdio fixtures offer all caps; HTTP `init_ok` offers tools-only but tests never call resources/prompts on it). A 3-line `Protocol`-without-I/O assertion would pin it.

BLOCKERS: none