# Walkthrough record — MCP stdio write-deadline fix

Goal `20261006165641-hm4rr9` (pi-goal-list-loop-audit), 2026-10-06.
Objective's final step and the verification contract's last item require an
interactive diff/test/bite walkthrough in chat before claiming. This file is
the durable, inspectable evidence of that walkthrough. (Note: custom sections
appended to `.pi-glla/goals/20261006165641-hm4rr9.md` were observed being
dropped by goal-state transitions, so this committed copy is authoritative;
a matching section was also appended to the goal file best-effort.)

## Items inspected together in chat

1. **Diff** (commit `cba5a6a9`, `crates/wisp-mcp/src/stdio.rs` `call()`):
   `Instant::now()` now starts before the first byte and the write runs via
   `write_line_deadline` (dedicated `wisp-mcp-request-writer` thread +
   `recv_timeout`, kill + `Timeout` on expiry). Pre-fix order quoted for
   contrast: unbounded `write_line` before `let start = Instant::now();`.
2. **Test pass**: `timeout 60 cargo test -p wisp-mcp --locked --offline --test
   mcp a_stalled_stdin_fails_the_call_inside_the_deadline` →
   `test result: ok. 1 passed; … finished in 2.28s`, EXIT=0. The test sends a
   128 KiB payload to the parked `stall-stdin` fixture, asserts
   `McpError::Timeout`, wall-clock under 15s, and a poisoned transport after.
3. **Bite** (re-run live in the walkthrough turn): with the pre-fix
   `write_line`/`start` order temporarily restored, the same test hung until
   `timeout 60` killed it (EXIT=124), never reaching the 15s-budget assertion.
   Fix then restored from a saved copy; `git status --porcelain` clean.
4. **Other gates** (auditor-verified, still green): full `wisp-mcp` suite
   6 lib + 3 catalog + 27 mcp with zero failures; `cargo fmt --check` clean;
   gate-scope `clippy --lib --bins` zero errors/warnings; commits `cba5a6a9`
   (fix) + `ab1f4090` (ledger) on `main` under `ilrien`; findings.md MEDIUM
   line reads `- [x] … — fixed in cba5a6a (args_json cap explicitly out of
   scope per user choice)`.

## User approval (quoted verbatim from chat)

> Walkthrough good — resume and claim now (Recommended) — continue on this path.

Out of scope, unchanged: capping `args_json` byte size (explicitly deferred
by user choice, recorded in the findings.md line above).
