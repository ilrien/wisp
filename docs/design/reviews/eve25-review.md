# EVE-25 review — first-party git plugin (`crates/git`)

Scope: `crates/git/src/lib.rs` (status/diff/log ops + porcelain rendering + `run_git`), `src/main.rs` (stdio protocol loop), `tests/git.rs` (6 tests via supervised subprocess), spec `docs/design/git-plugin-v0.md`, validation `docs/design/reviews/eve25-validation.md`. Read-only; no edits, writes, or execution.

## 1. Read-only proof — PASS

- Only spawn site is `lib.rs:313` `Command::new(git)` with `.arg("--no-pager").args(args)`, `current_dir(repo)`, `stdin(null)`, piped stdout/stderr. No shell (`sh -c` absent), no `PATH` search — `main.rs` takes `<absolute-git-binary>` argv and exits(2) unless `is_absolute()`.
- `args` are fixed literals at three call sites only: `op_status` (`status --porcelain=v1 -z --untracked-files=all --branch`), `op_diff` (`diff --no-color --no-ext-diff [--cached] [-- path]`), `op_log` (`log --format=%H %s -n <count>`). No revision/branch/config/remote-mutating flags; `limit`/`count` is only `-n` value (range-checked `1..=100`); `staged` only toggles `--cached` (strict `0/1`); `path` passed as single argv after `--` (no globbing by plugin, no injection — argv, not shell).
- `GIT_OPTIONAL_LOCKS=0` (`lib.rs:319`) and `GIT_TERMINAL_PROMPT=0` set on every spawn; `repo` must be absolute existing dir before spawn (`check_repo`).

## 2. Porcelain parsing soundness — PASS

- NUL split (`raw.split(0)`), first chunk = branch line, rest = entries; empty chunks skipped.
- Branch forms: `No commits yet on <name>` → name/upstream none; `HEAD (no branch…` prefix → `detached`/none; else `name...upstream` split with empty-upstream → none; bare name → name/none. `ahead/behind` via `split([',',' ','[',']'])` + `strip_prefix("ahead"/"behind")` + `trim().parse().unwrap_or(0)` — malformed → 0, no panic.
- Unmerged set is exactly 7 pairs (`DD AU UD UA DU AA UU`) per docs.
- `-z` rename reversal restored: `R/C` chunk stashed as `rename_to`, next NUL chunk treated as `from`, emitted `XY from -> to`. Correct vs git's `-z` `to\0from` order.
- Slicing safety: every non-rename chunk passes `len() < 4 → continue` before use; stored `to` therefore `len ≥ 4`, so `to[..2]` / `to[3..]` cannot panic. Rename-follower chunk never sliced, only copied. Short/malformed chunks skipped without panic.

## 3. `run_git` soundness — PASS

- Memory bounded: stdout take `MAX_OUTPUT_BYTES+1`, stderr take `STDERR_HEAD_BYTES+1`, reader threads pump to join.
- Time bounded: waiter thread + `recv_timeout(timeout)` (default 30 s, max 300 s, min 1 ms); timeout path kills direct child, bounded `recv()` reap, joins pumps → `-32021`.
- Saturation-before-status: `stdout.len() > MAX` checked before `status.success()` → SIGPIPE-death with full buffer returns truncated success with marker, never failure. Mirrors `wisp-bash` semantics; correct ordering.
- Not-a-repo mapping (`code ∈ {128,129,-1}` + lowercased stderr contains `"git repository"` → `-32010`): covers `status`/`log` 128 vs bare `diff` 129/SIGPIPE forms. No false-positive masking a mutation failure — there are no mutating verbs to mask (only status/diff/log reach `run_git`). Residual risk (a hypothetical read failure whose stderr contains that phrase) misclassified as not-a-repo is P2 at most, not a safety hole.
- Error heads token-safe: `token_clean` maps `"`→`'`, `\`→`/`, non-graphic → space, capped (200 io / 400 git-failed), so `Frame::validate` never trips `-32603`.

## 4. Manifest/descriptors/spec/tests match — PASS

- `METHODS = ["git/status","git/diff","git/log"]`; `manifest()` built by iterating `METHODS`; `descriptors()` 3 entries with matching names, each requiring `repo: String` + documented optionals. `tests/git.rs::manifest_matches_served_methods` asserts all three equal. `dispatch` serves only those; anything else → `unknown_method` (`-32601`), asserted by `git/show` test.
- Spec prose matches code: no `show`/`checkout`/`fetch`/`push`/revision surface in `src/` (those strings appear only in test fixtures/snapshot helpers, never in plugin argv); truncation marker, caps, error taxonomy (`-32601/-32602/-32010/-32015/-32020/-32021`) match.
- Tests use repo-local `-c user.name/email` per invocation + `GIT_CONFIG_NOSYSTEM=1`/`GIT_CONFIG_GLOBAL=/dev/null`, never `--global`; `snapshot()` (HEAD, `branch --show-current`, `remote -v`, `config --global --list`) asserted unchanged in clean and conflict tests; missing-repo test asserts nothing created and relative `repo` → `-32602` pre-spawn.

## Review

- Correct: argv-pinned read-only exec surface with fixed flags, lock-free/prompt-free/pager-free env, argv pathspec, absolute-repo gate (lib.rs:287–340, main.rs).
- Correct: NUL porcelain rendering incl. detached/unborn/upstream/ahead/behind, 7-pair conflicts, rename restore, panic-free skips (lib.rs:356–440).
- Correct: bounded `run_git` (capped takes, deadline+kill+reap, saturation-wins, token-safe heads, not-a-repo mapping with no mutating verbs to mask).
- Correct: manifest/descriptors/`METHODS`/served methods agree; spec claims accurate; fixtures repo-local `-c` only with HEAD/branch/remotes/global invariance asserted.
- Fixed: none (read-only review, no edits).
- Finding: none qualifying. One P2-grade note only: not-a-repo classifier is string-based (`contains "git repository"`), so an exotic read-error containing that phrase would report `-32010`; unreachable as a mutation-masking path since no mutating verb exists. No action required.
- Merge verdict: OK

BLOCKERS: none