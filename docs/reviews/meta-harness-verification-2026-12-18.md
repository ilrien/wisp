# Meta-harness verification evidence

This report records the current verification run for the optional meta-harness layer. Commands were executed from `/home/dev/wisp` on 2026-12-18.

## Executed gates

- `timeout --kill-after=5s 5100s bash scripts/verify.sh`
  - PASS: fmt, check, clippy, clippy-build-scripts, workspace test, MSRV, and lints.
- `timeout --kill-after=5s 4200s bash scripts/test-gates.sh`
  - PASS: 26 negative cases, including denied, failed, cancelled, and incomplete board evidence.
- `timeout 300 cargo test --locked --offline -p wisp-cli --test web -- --test-threads=1`
  - PASS: 18 passed, 0 failed. The added `web_replay_reconstructs_task_worker_and_review_after_reload` test explicitly checks the linked turn, child worker key, accepted review state, evidence, and rationale after reopening the board.
- `NODE_PATH=/tmp/tmp.Rl8saoFK1B/node_modules CHROMIUM="$(which chromium)" EVE_SCREENSHOTS=/tmp/wisp-current-shots timeout 300 node scripts/web-smoke.cjs`
  - PASS: `Wisp browser smoke passed`.

## Clean temporary worktree

A detached temporary worktree was reconstructed from the current diff, committed only inside that temporary worktree using the repository-configured identity, and verified with `git status --porcelain=v2` empty before and after testing. Tracked inputs were checked with `git ls-files --error-unmatch` for `dist/loadout/default.json`, `vendor/cc/src/target/llvm.rs`, and the embedded Prism asset. The clean temporary worktree then ran:

- `cargo test --locked --offline -p wisp-cli --test web -- --test-threads=1`
  - PASS: 18 passed, 0 failed.

The temporary worktree was removed after verification. The active worktree intentionally retains the user's existing mixed changes.

## Visual evidence

Current browser captures are in `docs/reviews/meta-harness-visual-evidence/`: chat, timeline/Activity, tool approval, board task controls, the human review gate, and accepted/reloaded board state.

## Auditor-requested raw receipts

The exact contract browser command was rerun with the exact requested `NODE_PATH` and its raw stdout/stderr plus `exit_status=0` is preserved in `docs/reviews/meta-harness-verification-raw/browser-smoke-contract.txt`.

The reconstructed temporary worktree was rerun and its raw receipt is preserved in `docs/reviews/meta-harness-verification-raw/clean-worktree-build-and-test.txt`. That receipt includes tracked-input checks, empty `status-before` and `status-after` output with exit status 0, `cargo build --locked --offline -p wisp-cli` with exit status 0, and the 18-test web target with exit status 0.

## Auditor-requested follow-up receipts

- `docs/reviews/meta-harness-verification-raw/test-gates-contract.txt` is the raw output of the exact `timeout --kill-after=5s 4200s bash scripts/test-gates.sh` command and ends with `exit_status=0`; it includes all 26 negative cases and the board denial/failure/cancellation/incomplete-evidence cases.
- `docs/reviews/meta-harness-verification-raw/replay-contract.txt` is the raw output of the narrowly scoped exact replay test command and ends with `exit_status=0`; it records `web_replay_reconstructs_task_worker_and_review_after_reload ... ok` and `1 passed; 0 failed`.
