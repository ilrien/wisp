# Web workbench retirement

> **Later surface update (2026-10-29, partly superseded 2026-11-12):** the
> fullscreen TUI was retired on that date and **restored on 2026-11-12**
> under `docs/design/tui-return-v0.md`. The web workbench stays retired
> exactly as this document says. The current human frontend has two
> surfaces: a bare `wisp` on a terminal (or `wisp tui`) opens the fullscreen
> one, and `wisp chat`, a pipe, a redirect, or a script runs the line CLI
> (`docs/design/plain-cli-v0.md`). Recommendations below to use `wisp tui`
> are current again for the argv surface; every recommendation to use
> the web workbench remains historical.

## Status and scope

**Status: shipped.** The staged removal this document authorized has
landed: steps 1–2 in `c47375e2` (argv path retired behind a notice),
steps 3–7 in `ecdff597` (crate, adapter, session methods, deps, tests
and docs). Source baseline for the plan was `main` at `c142fee3`.
Observations are source review, not live terminal/auth acceptance.
Paths are repository-relative; named symbols are the lookup authority.
**Shipped** means present implementation (including explicitly named
limitations); **target** below is the plan's original wording, kept as
the record of what was authorized. Browser **automation** remains a
separate, optional **plugin capability** and was not removed by this
document.

Recorded deviations from the plan, both auditor-approved: the
`CommandId::Web` argv variant was retained as a retired stub (the
registry still resolves the name so the operator gets guidance, then
the binary exits 2 without starting a listener) instead of being
deleted; `ChatSession::agent_loop_cancel` and
`ChatSession::set_fanout_stop` were retained because live callers
exist (the usage-billing cancel test and the CLI `/fanout` path).
The pending-approval refusal the deleted `submit_web` carried moved
into `submit`/`run_slash`, so the session itself refuses second lines
while the modal owns the input.

**Out of scope here:**

- Browser automation as a plugin capability (see the shipped
  web-retirement row in
  [the archived terminal-platform-boundary blueprint](../../archive/tui/retirement-20261029/docs/design/terminal-platform-boundary.md)).
  Only the workbench UI went.
- Plugin protocol v0 ABI. Frozen; no change.
- Loadout manifest (`dist/loadout/default.json`). Tracked build
  input; no change.
- Vendored crate tree (`vendor/**`). Tracked build input; no change.
- `tui` non-TTY guidance that still recommends a terminal/exec
  surface after the workbench is gone.

**In scope.** Deletion of `crates/wisp-web/`, `crates/cli/src/web.rs`,
the `CommandId::Web` argv variant, the `submit_web*`/`answer_web*`
methods on `ChatSession`, the `wisp web` banner and non-TTY guidance
line, the `m0` stale dep, the `scripts/test-gates.sh` ledger
fixtures' `wisp-web` cites, and the doc reconciliation across the
design set, README, and roadmap. Reclassification of the EVE-53–
EVE-62 references that point only at the workbench ("Streaming POST,
SSE parsing into the web/headless projections" — headless stays;
the "web" side drops) is in scope. Other EVE-53–EVE-62 references
are generic chat parity and remain.

## What goes, what stays

### Retired with the workbench

- `crates/wisp-web/` — HTTP/1.1 transport, inlined HTML/JS at
  `crates/wisp-web/src/lib.rs:1378+`, the `SessionService` trait and
  every DTO (`SessionState`, `ReplayPage`, `SessionSummary`,
  `CommandReceipt`, `DiffReport`, `CheckpointList`, `CommandList`,
  `WorkerReport`, `UsageSummary`, `PendingApproval`, `ToolState`,
  `TranscriptLine`, `CommandEntry`, `DivergentPair`, `StreamEvent`,
  `StreamSinkClosed`, `ServiceError`). Verified no `SessionService`
  or DTO consumer exists in `frontend`, `tui`, `cli`
  outside `web.rs`, or any other crate.
- `crates/cli/src/web.rs` (2,281 lines: `CliWebService`,
  sessions-dir discovery, fan-out stop, busy/fast-path,
  `ChatSession` → `SessionService` projection) and the `web::*`
  imports the file brought into `main.rs`.
- `ChatSession` methods that exist only for the workbench at
  `crates/cli/src/session.rs:1755,1848,1852,1867,1875,1915,1924,1935,1987,2019,2033`:
  `WebTurnError`, `force_restore_open_failures`, `agent_loop_cancel`,
  `turn_cancel_handle`, `set_fanout_stop`, `checkpoint_names`,
  `session_command_specs`, `submit_web`, `submit_web_stream`,
  `answer_web`, `answer_web_stream`. Verified: the only callers are
  `crates/cli/src/web.rs` and the workbench-side tests in
  `crates/cli/src/session.rs` itself.
- `CommandId::Web` variant (`command_registry.rs:71,112,578-583,886`),
  its `as_str` arm, its `spec()` row, the handler at
  `main.rs:83-94`, the `parse_web_port` helper at `main.rs:532-549`,
  the `wisp web` line in `usage()` (`main.rs:18`), the workbench
  blurb at `main.rs:60`, the workbench mention in the `wisp chat is
  retired` guidance at `main.rs:101`, and the "use `wisp web`"
  non-TTY guidance at `main.rs:2092`.
- Workspace member entry `"crates/wisp-web"` (`Cargo.toml:11`).
- `wisp-web = { path = "../wisp-web" }` from `crates/cli/Cargo.toml:21`
  and `crates/m0/Cargo.toml:14`. The `m0` line is a stale
  link — `crates/m0/tests/loadout_gate.rs` does not import
  `eve_web` (verified) — and drops first so the gate is clean
  before the crate itself is deleted.
- Cross-site / cancel / streaming tests inlined in
  `crates/wisp-web/src/lib.rs` (`#[cfg(test)] mod tests`, ~1,900
  lines of the 4,136-line file). Test parity properties move with
  the tests; HTTP-specific tests go.

### Retained (re-anchored, not deleted)

- **View model** (`SessionView`, `CommandPalette`, `Role`, `InputKey`,
  transcript/turn state) at `crates/frontend/src/view.rs`. The
  view-ownership boundary guard
  (`crates/wisp-web/tests/view_home.rs`) moves to
  `crates/frontend/tests/view_ownership.rs`; the property
  ("`eve_web::view` outside `wisp-web` is refused", "no terminal
  crate depends on `wisp-web`", "`frontend::view` is reachable")
  is preserved. The new file's `fn` names
  (`no_crate_outside_the_web_imports_eve_web_view`,
  `no_terminal_crate_depends_on_the_web_workbench`,
  `the_view_model_is_reachable_where_it_should_be`) are what
  `crates/community/tests/claim_loop.rs:24` resolves from the
  claim-loop queue's `closed by \`the_test\`` clause.
- **Replay / journal handshake** (`frontend::Session`,
  `frontend::FrontendHello`). Used by `CliWebService::replay`
  today and by `frontend` tests; also retained for the CLI's
  own `/replay` slash command and any future headless consumer.
- **Fan-out stop flag** (`eve_fanout::StopFlag`). The CLI fan-out
  command path uses it; the workbench arm/disarm wrapper goes
  with `web.rs`.
- **Projection-parity + palette tests** at
  `crates/wisp-web/tests/projection-parity.rs` (512 lines) and
  `crates/wisp-web/tests/view.rs` (2,002 lines). The parity property
  ("one journal on disk, the headless reducer and the shared view
  model carry the same ordered facts") is a projection property,
  not a transport property; it lives in `wisp-web` only because
  `SessionService` does. Move both files into
  `crates/frontend/tests/{projection_parity,palette}.rs`,
  replacing `eve_web::{SessionSummary, ServiceError, …}` with local
  test structs and the `SessionService` trait with a local trait
  fixture. The fixture must keep the same method surface
  (`list_sessions`, `replay`, `state`, `submit`, `submit_stream`,
  `answer`, `answer_stream`, `cancel`, `diff`, `checkpoints`,
  `commands`, `workers`, `usage`) to exercise the same
  `frontend::view::CommandPalette` paths. Update the citation
  in `docs/design/m0-gate-v0.md:17` and
  `docs/design/tui-read-v0.md:246,256` in the same commit; the
  `fn` name (`the_view_and_the_headless_reducer_carry_the_same_ordered_facts`)
  is unchanged.

### Tracked inputs — not touched

- `dist/loadout/default.json`. Verified: no `wisp-web` member, no
  `web`/`workbench` reference.
- `vendor/**`. Verified: `vendor/cc/src/target/llvm.rs` and the
  full vendor tree tracked and present (`git ls-files --error-unmatch`
  is the post-step assertion from `AGENTS.md`).
- `dist/*.sh` (release, smoke, soak, site). No `wisp web`/`workbench`
  references.

## Removal sequence (gate-green at every step)

Each step keeps `bash scripts/verify.sh` and `bash scripts/test-gates.sh`
green before the next begins. None deletes `dist/` or `vendor/`.

### Step 1 — Compatibility notice (no behaviour change)

- Add `docs/design/web-retirement.md` (this file).
- `crates/cli/src/main.rs:18` — drop the `wisp web [session-root] [--port <port>]` line.
- `crates/cli/src/main.rs:60` — drop the workbench blurb.
- `crates/cli/src/main.rs:101` — drop the `wisp web` half of the
  `wisp chat is retired` guidance.
- `crates/cli/src/main.rs:2092` — rewrite the non-TTY guidance
  so a bare `wisp` recommends `wisp tui` / `wisp exec` only; the
  `wisp web` mention is deleted.
- `README.md` is **not** edited in this step — README
  reconciliation lands in step 6.

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
```

### Step 2 — Deprecate `CommandId::Web`

- `crates/cli/src/command_registry.rs:71` — mark `Web` variant
  `#[deprecated(note = "use \`wisp tui\` or \`wisp exec\`; web workbench
  is being retired — see docs/design/web-retirement.md")]`.
- `crates/cli/src/main.rs:83-94` — keep the handler callable
  but `eprintln!` the same deprecation note and exit nonzero on
  bare `wisp web` invocations (single release grace period).
- The deprecation lint is `warn`, not `deny`; the clippy gate is
  not tripped.

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

### Step 3 — Move projection tests + boundary guard to `frontend`

This step is atomic with its doc updates; if any sub-step lands
without the matching doc edit, the claim-loop gate fails on the
"test that bites does not exist" clause
(`crates/community/tests/claim_loop.rs:201-202,221`).

- Copy `crates/wisp-web/tests/projection-parity.rs` →
  `crates/frontend/tests/projection_parity.rs`. Replace
  `eve_web::{SessionSummary, ServiceError, …}` with local test
  structs; replace the `SessionService` trait import with a local
  trait fixture. Update `workspace()` so its `CARGO_MANIFEST_DIR`
  resolves from `crates/frontend`.
- Copy `crates/wisp-web/tests/view.rs` →
  `crates/frontend/tests/palette.rs`. Strip the `Inert` stub's
  `use eve_web::{…}`; replace with the local trait.
- Move `crates/wisp-web/tests/view_home.rs` →
  `crates/frontend/tests/view_ownership.rs`. Update the
  `workspace()` constant. No name collision with the existing
  `crates/frontend/tests/{contrib,host}.rs`.
- Update citations in the same commit:
  - `docs/design/m0-gate-v0.md:17` — replace
    `wisp-web/tests/projection-parity.rs` with
    `frontend/tests/projection_parity.rs`.
  - `docs/design/tui-read-v0.md:246,256` — same file rename; the
    `fn` name
    (`the_view_and_the_headless_reducer_carry_the_same_ordered_facts`)
    is unchanged.
  - `docs/design/tui-read-v0.md:661` — replace
    `crates/wisp-web/tests/view_home.rs` with
    `crates/frontend/tests/view_ownership.rs`.
  - `docs/design/tui-claim-loop.md:180` — replace
    `crates/wisp-web/tests/view_home.rs` with
    `crates/frontend/tests/view_ownership.rs` in the
    "same move as …" clause.
  - `crates/community/tests/claim_loop.rs:24` (doc-comment) —
    same file rename; the test's compile-time path check does not
    reference this path, only the doc text does.
  - `crates/tuilib/tests/crossterm_boundary.rs:11` (doc-comment)
    — same rename.
  - `crates/tuilib/Cargo.toml:13` (dep comment) — rephrase; the
    property still holds (`tui` reaches only
    `core`/`frontend`), but the "web workbench" phrase
    becomes anachronistic.
  - `crates/wisp-web/Cargo.toml:12` (the projection-parity gate
    comment) — goes with the crate in step 7; no separate edit.
- Delete the three originals from `crates/wisp-web/tests/`.

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

### Step 4 — Drop the stale `m0` dep

- Remove `wisp-web = { path = "../wisp-web" }` from
  `crates/m0/Cargo.toml:14`.
- `crates/m0/tests/loadout_gate.rs` does not import `eve_web`
  (verified), so the gate stays green.

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
```

### Step 5 — Re-author `scripts/test-gates.sh` ledger fixtures

`scripts/test-gates.sh:98,101,103,108,111,113,116,129,130` each
name `crates/wisp-web/src/lib.rs` as a fixture "fix site". After
step 7 the path is gone, so a fixture citing it would fail the
ledger gate. Replace with an extant path
(`crates/cli/src/main.rs`) in:

- the bare-marker ledger (`test-gates.sh:98,101`)
- the redundant-annotation ledger (`test-gates.sh:103`)
- the dangling-annotation ledger (`test-gates.sh:108,111`)
- the unproven-site ledger (`test-gates.sh:113,116`)
- the per-file annotation probe (`test-gates.sh:129,130`)

Keep the per-file annotation coverage intact (the `accept` fixture
at `test-gates.sh:129-130` is what holds the rule). Verify
`scripts/check-ledger-attribution.sh:82` (the comment that mentions
`crates/wisp-web/src/lib.rs:291` as an example) is updated to the
same extant path in the same pass.

```sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

### Step 6 — Doc reconciliation (one pass)

In this single commit:

- `README.md`: drop the workbench line (line 4), the `wisp web`
  paragraph (lines 7-13), and the `wisp-web` row + composition
  line (lines 27, 31).
- `docs/roadmap.md`: rewrite lines 25, 28-29, 47-48, 57, 85, 115
  so the workbench is no longer described as shipped. The
  EVE-53–EVE-62 list is generic chat parity and stays; the "local
  web workbenches" framing on line 57 is the workbench-only phrase
  that drops.
- `docs/design/{workbench-contract-v1,web-depth-v0}.md`: mark
  `Status: retired 2026-Q?` (do not delete — the claim-loop
  fixture cites them; the citations in `tui-claim-loop.md:180`,
  `tui-read-v0.md:246,661`, `m0-gate-v0.md:17`, and the inline
  `a_piped_bare_wisp_refuses_and_names_the_web_workbench` claim in
  `tui-chat-v0.md:21` are updated to point at the replacement
  test paths and this retirement doc).
- `docs/design/{pi-command-platform-v0,subagent-fanout-v0,
  ui-contrib-v0,tui-chat-v0,slash-commands-v0,implementation-plan,
  implementation-backlog,orchestration-v0,subagents-v0,
  frontend-host-v0,fixture-frontend-v0,pi-terminal-parity}.md`:
  drop workbench sections / rephrase the "web" mentions that
  describe only the dropped UI (the projection-parity and
  `wisp-web/src/lib.rs` references survive as historical notes
  pointing at the retired doc).
- `docs/design/wisp-architecture.md`: drop the localhost-web
  workbench references at lines 4, 16, 35. The "Headless host +
  local web host" bullet on line 35 loses the "local web" half;
  the headless-host half survives.
- `archive/tui/retirement-20261029/docs/design/terminal-platform-boundary.md`: the **Status and
  scope** paragraph at lines 19-23 and the **Future contract** row
  at line 146 currently defer to a future web retirement. After
  this design lands, they describe a retired feature, not a future
  one; rewrite both so the boundary doc no longer defers to web
  retirement. The `main.rs::run_tui` row at line 66 still names
  `command_registry.rs::CommandId::Web` for historical accuracy —
  re-annotate that citation to "CommandId::Web (retired; see
  web-retirement.md)" in step 7.

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
```

### Step 7 — Crate removal

- `git rm -r crates/wisp-web/`.
- Edit `Cargo.toml:11` — drop `"crates/wisp-web"` from the
  workspace member list.
- Edit `crates/cli/Cargo.toml:21` — drop
  `wisp-web = { path = "../wisp-web" }`.
- `git rm crates/cli/src/web.rs`. Edit
  `crates/cli/src/main.rs`:
  - remove `mod web;` (line 11) and the `web::` import block.
  - remove the `CommandId::Web => { … web::run … }` arm
    (lines 83-94).
  - remove `parse_web_port` (lines 532-549).
  - confirm the `wisp web` lines in `usage()` and the non-TTY
    guidance are already gone from steps 1 and 6.
  - confirm no `web::*` import remains in `cli/src/`.
- Edit `crates/cli/src/session.rs`: delete `WebTurnError`
  (line 1755), `force_restore_open_failures` (line 1848),
  `agent_loop_cancel` (line 1852), `turn_cancel_handle`
  (line 1867), `set_fanout_stop` (line 1875), `checkpoint_names`
  (line 1915), `session_command_specs` (line 1924), `submit_web`
  (line 1935), `submit_web_stream` (line 1987), `answer_web`
  (line 2019), `answer_web_stream` (line 2033). Verify with
  `grep -n 'submit_web\|answer_web\|WebTurnError\|set_fanout_stop\|turn_cancel_handle\|agent_loop_cancel\|diff_report\|checkpoint_names\|session_command_specs\|force_restore_open_failures' crates/cli/src/`.
- `dist/loadout/default.json` and `vendor/cc/src/target/llvm.rs`
  stay tracked and present (verified at every gate).

```sh
timeout --kill-after=5s 5100s bash scripts/verify.sh
timeout --kill-after=5s 4200s bash scripts/test-gates.sh
git ls-files --error-unmatch dist/loadout/default.json vendor/cc/src/target/llvm.rs
```

## Verification (per-step assertions)

- `bash scripts/verify.sh` runs fmt, check, clippy, test, msrv
  in order; an outer 3,300 s bound covers the per-gate 600 s
  budget × 5 (per `docs/development.md`).
- `bash scripts/test-gates.sh` runs the standalone gate harness
  (negative fixtures, timeout, ledger attribution); outer 3,600 s.
- `cargo test -p community claim_loop` (subset of the `test`
  gate) is the gate that bites on a `closed by \`the_test\``
  clause that names a function no longer under `crates/`. Step 3
  must land with its doc updates in the same commit.
- `cargo test -p tui crossterm_boundary` exercises the
  same-move property; the doc-comment ref to `view_home.rs` is
  not a compile-time constraint, only the tree walk in the test
  is.
- `crates/m0/tests/loadout_gate.rs` is not blocked by the
  removal: it never imported `eve_web`.
- The cold-target timeout caveat from `docs/development.md`
  (a fresh `cargo test --workspace` may exceed 600 s on a clean
  target) applies on the first run after step 7's crate
  deletion; warm the target before reporting a 124 as a failure.

No live credentials, model provider, network, or wall-clock fixture
is involved in any step. Verification is offline, locked, vendored.

## Residual risks

- ~1,900 lines of `#[cfg(test)] mod tests` in
  `crates/wisp-web/src/lib.rs` are counted in the line total but
  not surfaced as separate files. They go with the crate.
  Recommend a pre-step that moves any net-new unit test
  (bounded-transcript window, etc.) into `frontend` so step
  7's diff is code, not tests.
- `tests/view.rs` (2,002 lines) is the third file in
  `crates/wisp-web/tests/`. The local trait fixture it adopts at
  `frontend/tests/palette.rs` must keep the full
  `SessionService` method surface to exercise `CommandPalette` on
  the same code paths.
- The `workbench-contract-v1.md` "Status: implemented" wording
  is not asserted by any gate fixture (only the
  `view_home.rs`/`projection-parity.rs` paths and the claim-loop
  queue's `closed by` clause are). Confirmed by `grep` before
  step 6: no test asserts the exact "implemented" text.
- The `boundary-guard rename` is the only atomicity-sensitive
  step (step 3). If it lands without updating
  `tui-claim-loop.md:180` and `tui-read-v0.md:661` in the same
  commit, the claim-loop test fails on the "test that bites does
  not exist" clause. Default: one commit per step, but step 3
  carries the matching doc updates in the same diff.
- Browser automation follow-up is out of scope here. The
  archived `terminal-platform-boundary.md` "browser automation tools"
  future-contract row refers to a plugin capability, not the
  workbench UI.
- The `tui` non-TTY guidance keeps applying after retirement
  (it points at terminal/headless paths, not at `wisp web`); the
  rewrite of the `main.rs:2092` line is a CLI source change, not
  a TUI change.
