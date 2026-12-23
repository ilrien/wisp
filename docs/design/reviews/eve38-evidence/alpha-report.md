# EVE-38 alpha evidence report

Clean-profile workflow gate over `crates/m0/tests/m2_gate.rs`
(3 tests). Each test builds its own temporary profile; the only
binaries involved are workspace-built (`fixture-mcp`) plus temp
fixture files. No network, no paid providers, no home-directory
contact.

## Tested behavior (all passing)

| Behavior | Proof |
| --- | --- |
| Local plugin install + enable + status in a clean profile | M2-A asserts `Installed{0.1.0}`, enabled status |
| Config allowlisting agrees with lifecycle state | M2-A `require_plugin` + `resolve` names `alpha` |
| Mocked session calls a real MCP tool via negotiated registry | M2-B `mcp/fx/echo` settles through contribution/descriptor from live `list_tools` |
| Tool output is durable history | M2-B output Message replays with `alpha-ok` |
| Resume continues numbering with dense history | M2-B `next_turn()==2`, five facts `1..=5` |
| Headless and TUI agree on text, tool standing, marker | M2-C view projection + `TestBackend` render |
| Workspace gates | `fmt --check`, `check --workspace`, `clippy --workspace --all-targets -D warnings`, `test --workspace` green; repeated default-parallel runs |

## Remaining portability gaps (not failures, not waived)

- The gate runs on this Linux host only; macOS/Windows path,
  process-spawn, and flock behavior are untested (single-platform
  alpha, same stance as M0/M1 gates).
- `fixture-mcp` speaks stdio only; MCP streamable-HTTP against a
  local harness is covered per-crate, not in the profile workflow.
- The fixture plugin is installed but never executed; real
  third-party plugin binaries in a profile remain a beta exercise.

## Deferred beyond alpha (explicit non-goals)

- Real providers and paid calls (mocked streams only).
- Subagent orchestration runtime (EVE-37 design exists; no runtime).
- WASM hosting, distribution channels, release artifacts (M3+).
- Cross-machine profiles and hosted registries (never planned).
