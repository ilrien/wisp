# M2 alpha gate (EVE-38)

## Carried coverage (no new unit tests needed)

| M2 acceptance | Coverage |
| --- | --- |
| Local install lifecycle | `install/tests/install.rs`: interruption, conflicts, checksums, idempotent removal, build approval, no ambient scripts, local-path operation, lock contention, recovery sweep |
| Markdown/viewport/input + headless parity (the `wisp-web` projection leg retired) | `frontend` projection leg in M1-D; the `wisp-web` leg was removed per `docs/design/web-retirement.md` |
| Commands/prompts + resume/list + branches | `commands/tests/discover.rs` (8+2), `core/tests/segments.rs` listing (3), `loop/tests/nav.rs` (2), `cli/tests/nav.rs` (3) |
| Bounded context + compaction | `core` context units (3), `loop/tests/compact.rs` (6) |
| Config precedence/secrets/redaction | `config/tests/config.rs` |
| MCP negotiation/permission/timeout | `mcps/tests/mcp.rs` (fixture-mcp stdio server) |
| M1 mocked coding session + parity | `m0/tests/m1_gate.rs` unmodified |

## Integration deltas (EVE-38 work)

All new tests live in `crates/m0/tests/m2_gate.rs`, use one
clean temporary profile per test (installer store, plugin source,
config file, session segments — nothing shared, nothing touching
the real home), and drive the REAL `fixture-mcp` sibling binary.
No sleeps; every wait is a client deadline.

1. **M2-A install + configure** (`install_and_configure_clean_profile`):
   local plugin install into the profile store, enable, status, then
   a 0600 user-layer config allowlisting the same name; the gate
   asserts lifecycle state and effective config agree.
2. **M2-B session + MCP + resume**
   (`mocked_session_calls_mcp_tool_and_resumes`): the scripted
   provider calls `mcp/fx/echo` through the negotiated registry path
   (contribution + descriptor from live `list_tools`); the echo
   settles with durable output; reopen continues numbering and the
   five-fact history replays dense.
3. **M2-C parity** (`headless_and_frontend_agree_on_alpha_session`):
   `HeadlessRunner` replay and the frontend projection agree on session
   text, tool state, and turn markers.
4. **Evidence report** `docs/design/reviews/eve38-evidence/`:
   disposition table separating tested behavior, portability gaps,
   and deferred features.

## Non-goals

No real network, no paid providers, no real user repositories, no
`--global` git identity, no executed plugin binaries (the fixture
plugin is installed and enabled, never run — execution belongs to
the supervision/conformance gates).
