# EVE-29 Review — plugin conformance runner

Scope: `docs/design/conformance-runner-v0.md`, `docs/design/reviews/eve29-validation.md`, `crates/conformance/{Cargo.toml,src/lib.rs,src/main.rs,src/bin/fixture-good.rs,src/bin/fixture-broken.rs,tests/conformance.rs}`, `crates/wisp-{fs,bash,git}/tests` + `crates/provider-host/tests/conformance.rs`, workspace `Cargo.toml`, `docs/design/reviews/eve29-evidence/`.
Read-only; no tests or git commands run. Evidence from code + `gates.log` (15/15 conformance pass).

## Review

- Correct — (1) isolation/API gate: `src/lib.rs:259-268` absolute-path gate returns `runner_error` before any check; `327` uses `supervisor.spawn` only (`spawn_supervised` appears only in doc comment `lib.rs:6`); `SuperviseConfig{max_restarts:0}`; per-check `spawn_child` with `conform-{index}` + `shutdown_plugin` per branch; allowed `call`/`control_for`/`try_notify`/`is_running` only (`382-383,428-434,695-716`). Grep `sleep` in `src/` hits comments only. Fixtures use `thread::park`, no sleeps.
- Correct — (2) matrix: `tests/conformance.rs` 15 tests. Good: `echo` 5/5, `cancel-ack`, `provider` 2-poll, `stubborn` kill-pass vs `clean-eof`-fail-by-design (`killed=true` + `exit(0) at stdin EOF`). Broken 9 modes each via `only_failure` (exactly 1 failure, targeted name): `bad-version→9.9.9`, `garbage→handshake rejected`, `hang-handshake→timed out after 300ms`, `exit-early(3)→exited during handshake + exit code 3`, `exit-on-call(7)→lost its child + exit code 7`, `hang-call→timed out after 300ms`, `oversize→pass + healthy-echo fail (accepted + truncation is a silent lie)`, `wrong-id→uncorrelated response`, `error-always→-32000 + broken`. Strings originate in runner `fail()` + `SuperviseError` Display (`wisp-supervise/src/lib.rs:199-228,1112`).
- Correct — (3) bounds: `hang_handshake_times_out_bounded (133-143)` and `hang_call_times_out_bounded (173-183)` use `Instant::now()` + `assert elapsed < 10s` on 300ms deadlines. No `sleep` in test file (only `Duration`/`Instant`).
- Correct — (4) re-statement: `wisp-conformance/Cargo.toml` deps are only `wisp-core, wisp-plugin-api, wisp-supervise` — no `wisp-provider-host`. `lib.rs:28 PROVIDER_EVENTS=[text,tool_call,finish,usage,idle,run_end]` + `lib.rs:901 event_kind` string-scan; `run_provider` walks polls, terminal check, `provider/cancel` ack, `finish/cancelled` close. `vendor-tree.txt` confirms same closure.
- Correct — (5) CLI: `src/main.rs` exits 0 (`report.ok()`), 1 (checks failed), 2 (`usage()` + `runner_error`). `Report::render (lib.rs:122-141)` prints `conformance <bin>: N passed, M failed` + `PASS/FAIL <name>: <detail>` or `runner error:`. Test `cli_pass_fail_and_runner_error` asserts 0/1/2 + `4 passed, 0 failed`.
- Correct — (6) adoption: all four have `wisp-conformance = {path}` dev-dep and `shared_conformance_suite` driving a real binary via `Suite`: `wisp-fs/tests/fs.rs:334` (`CARGO_BIN_EXE_wisp-fs` + `protocol+lifecycle+fs/read OkEquals alpha`), `wisp-bash/tests/sh.rs:298` (`wisp-bash` + `bash/run echo hello`), `wisp-git/tests/git.rs:391` (`wisp-git` + `git/status ErrCode -32010/repo missing`), `wisp-provider-host/tests/conformance.rs:shared_conformance_suite` (`CARGO_BIN_EXE_fixture-provider` + `protocol+lifecycle+ProviderCase{2,finish}`), each `assert failed()==0`.
- Correct — (7) no core branches: `grep conform` in `wisp-core/src`, `wisp-supervise/src`, `wisp-plugin-api/src`, `wisp-loop/src` → no matches. Workspace `Cargo.toml` lists `wisp-conformance`. `sha256.txt` pins 13 files; `gates.log` shows fmt/check/clippy PASS + conformance 15/15 in 1.03s.
- Finding P2 — `Suite::run` calls `supervisor.shutdown_all()` (beyond the stated `spawn+call+control_for/try_notify+shutdown_plugin/is_running` list). Harmless final reap; consider documenting as allowed cleanup.
- Finding P2 — `Check::OutputLimit` success/kill arm (`lib.rs:545-575`) does not call `shutdown_plugin` (killed child lingers until final `shutdown_all`). Safe with fresh `conform-{index}` ids and single-check suites, but inconsistent with other checks.

- Merge verdict: OK with notes (P2s only).

## BLOCKERS

BLOCKERS: none