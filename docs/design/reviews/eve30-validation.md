# EVE-30 validation — M1 coding-session integration gate

## Contract

`docs/design/m1-gate-v0.md`: a whole mocked coding session over
real supervised subprocess binaries — read a fixture file, apply
an approved edit, run a harmless fixture command, inspect Git
diff. Done when subprocess tools and provider pass conformance,
denied operations do not run, cancellation is durable, and
TUI/headless results agree. No real network, no paid providers,
no user repositories; temp dirs only with repo-local git
identity (EVE-25 doctrine).

## Implementation

- `crates/looplib/src/lib.rs` (additive only): `AgentLoop::approval_log`
  returns the gate's audit trail (`Vec<ApprovalRecord>`) so gates
  can assert denials were logged without touching dispatch — the
  EVE-28 `hook_class` precedent (read-only accessor, no behavior
  change).
- `crates/m0/Cargo.toml`: dev-dependencies on
  `wisp-{conformance,provider-host,hooks,supervise,fs,bash,git}`
  (path-only; no new external crates, lockfile updated offline).
- `crates/m0/tests/m1_gate.rs` (5 tests): `sibling_bin`
  resolves shipping binaries from the test executable's build
  directory (workspace builds every bin before any test runs);
  `launch_world` spawns `wisp-fs`/`wisp-bash`/`wisp-git` plus
  `fixture-hook` and scripted `fixture-provider`, each under its
  own supervisor (the provider driver and the hook chain each hold
  `&mut` on theirs). `SessionExecutor` dispatches to the real
  plugins behind `HookExecutor` and records every dispatch in an
  invocation log. Script builders emit plain-string script shapes —
  NOT wire bytes (wire builders would double-encode args and the
  gate would see base64, not JSON; caught by the first red run).

## Matrix

- `coding_session_read_edit_command_diff` (M1-A): scripted
  `fs/read` → `fs/edit` → `bash/run echo` → `git/diff` settle
  (4/4), policy-denied `git/log` settles denied with the plugin
  never touched (invocation log exactly the four allowlisted calls
  in order) and `DeniedByPolicy` in the dense approval log; the
  allow-hook observes pre×4; the edit lands byte-exact and both
  `m1-ok` and `+BETA` reach the journal as settlement payloads.
- `hook_deny_never_touches_plugin` (M1-B): `--pre=deny` hook with
  the real `wisp-fs` binary; policy allows, the hook denies, the
  call settles failed, the log stays empty, seam reads `(1,0,0)`.
  Post stays zero by construction (no post hooks configured).
- `tools_and_provider_pass_conformance` (M1-C): compact
  protocol+lifecycle+one-case suites green against each shipping
  binary (`fs/read` exact bytes, `bash/run` echo, `git/status`
  `-32010` on a missing dir) plus a `fixture-provider` walk.
  One adoption fix: git taxonomy uses the real `repo missing`
  fragment (an existing dir refuses as `not-a-repo`).
- `cancel_settles_durable_unknown` (M1-D): in-band cancel on the
  command call → `Cancelled`, read settled + command
  durable-unknown; reopen is dense with matching high-water and
  the cancelled output never journaled.
- `headless_and_tui_agree` (M1-E): `HeadlessRunner` replay plus
  `ChatView` projection plus `TestBackend` render all surface the
  session text, tool strip, and turn marker.

Evidence: `docs/design/reviews/eve30-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
