//! M1 integration gate plan (EVE-30).
//!
//! Maps the M1 exit acceptance row in `implementation-backlog.md` to
//! existing per-crate coverage, then names the integration deltas
//! EVE-30 must add. Per-crate tests prove seams; the gate proves a
//! whole mocked coding session: read a fixture file, apply an
//! approved edit, run a harmless fixture command, inspect Git diff —
//! with denials never dispatching, cancellation settling durable,
//! and web/RPC/headless transcripts agreeing.

# M1 integration gate (EVE-30)

## Carried coverage (no new unit tests needed)

| M1 acceptance | Coverage |
| --- | --- |
| M0 checks onto new code | `m0/tests/gate.rs` (5) keeps passing unmodified under `verify.sh`; workspace gates stay green |
| Filesystem/shell/Git conformance | `wisp-fs/tests/fs.rs`, `wisp-bash/tests/sh.rs`, `wisp-git/tests/git.rs` shared `Suite` cases (EVE-29) |
| Common conformance harness | `wisp-conformance/tests/conformance.rs` (15): good pass, broken fail with expected/observed/hint |
| Permission denial/logging/session allowlists | `pluginapi/tests/approval.rs` (schema-before-policy, session gate log); `wisp-fs` denial-before-dispatch test |
| Provider streaming, mid-stream cancel, unknown, finish/usage, byte pressure | `providerhost/tests/conformance.rs` (13): scripted turn, cancel, death→Unknown, usage, backpressure, oversize, per-turn outcome |
| Loop-policy interposition + per-hook failure table | `hooks/tests/hooks.rs` (8): order/short-circuit, deny-never-runs-tool, fail-open notes, timeout/crash fail-closed, observer nonblock, turn steering, bounded error log |

## Integration deltas (EVE-30 work)

All new tests live in `crates/m0/tests/m1_gate.rs`, drive REAL
supervised subprocess binaries (`wisp-fs`, `wisp-bash`, `wisp-git`,
`fixture-provider`, `fixture-hook` resolved from the test
executable's sibling build directory), and use temp-dir fixtures
only. No sleeps; every wait is a supervisor deadline or a bounded
`yield_now` watch.

1. **M1-A mocked coding session** (`coding_session_read_edit_command_diff`):
   a scripted `SubprocessProvider` emits text plus `fs/read`,
   `fs/edit`, `bash/run` (harmless `echo`), and `git/diff` calls
   against a temp git repo fixture, then `finish`/`run_end`. The
   `AgentLoop` runs with a default-deny approval policy allowlisting
   exactly the four session tools; the script also calls denied
   `git/log`, which must settle denied with the executor's
   invocation log proving the plugin was never touched, and the
   additive `AgentLoop::approval_log` naming the denial. A
   permission-allow `fixture-hook` chain fronts every dispatch and
   its `hook/calls` seam must count exactly the dispatched tools,
   proving interposition is consulted on the real path. The edit
   lands byte-exact in the fixture file and `git/diff` output
   contains the replacement line.
2. **M1-B hook denial never runs the plugin**
   (`hook_deny_never_touches_plugin`): the same session shape with a
   `--pre=deny` permission hook and the REAL `wisp-fs` binary; the
   invocation log stays empty, the run settles the call failed, and
   the hook `hook/calls` seam stays `(0,0,0)`. Denial is enforced
   before dispatch, not after.
3. **M1-C conformance carry** (`tools_and_provider_pass_conformance`):
   compact `Suite::protocol + lifecycle + one tool case` runs
   against each shipping binary (`fs/read` exact bytes, `bash/run`
   echo, `git/status` on a non-repo expecting `-32010`) plus a
   provider walk against `fixture-provider`. The gate pins that the
   binaries it sessions with pass the same harness third parties
   use. Deep matrices (cancel, output-limit, broken fixtures) stay
   per-crate.
4. **M1-D cancel durability + parity**
   (`cancel_settles_durable_unknown` for the durable half,
   `headless_and_frontend_agree` for the projection half — *this corrects an
   earlier draft, which cited a single `cancel_settles_durable_and_views_agree`
   that has never existed. The behaviour was covered; the citation was
   stale, and `docs/design/reviews/eve30-review.md` already noted the
   split without fixing the reference.*): the session cancels
   in-band on the command call; the outcome is `Cancelled`; after
   close and reopen the history is dense, high-water matches, and
   the cancelled call is settled (no phantom re-dispatch on a
   resumed run). `HeadlessRunner` replay plus the frontend projection over
   the same events must surface the same session text and tool state.
5. **Evidence report** `docs/design/reviews/eve30-evidence/`: gate
   disposition table plus `verify.sh` logs and checksums, same shape
   as prior gates.

## Non-goals

No real network, no paid providers, no real user repositories: the
provider is the scripted `fixture-provider` binary, commands are
`echo`-class, and every repo is a temp dir created with repo-local
`-c` identity flags (`GIT_CONFIG_NOSYSTEM=1`,
`GIT_CONFIG_GLOBAL=/dev/null`, never `--global`), per EVE-25
doctrine. MCP (EVE-32), config/secrets (EVE-31), and install
lifecycle (EVE-33) stay out; their gates own those seams.
