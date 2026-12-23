# EVE-25 validation — first-party git plugin

## Contract

`docs/design/git-plugin-v0.md`: `git/status`, `git/diff`,
`git/log` over an argv-pinned git binary; lock-free, pager-free,
prompt-free flags; structured status header with conflict count;
bounded outputs with truncation markers; read-only verbs only.

## Implementation

- `crates/git/src/lib.rs`: strict params parser (same
  string/int subset as `wisp-fs`/`wisp-bash`), `run_git`
  (direct spawn, capped takes, waiter thread + deadline, direct
  child kill, no process group — read-only verbs spawn no
  descendants), NUL-porcelain `render_status` (branch/upstream/
  ahead/behind/conflicts header, rename `to\0from` restored to
  reading order, 7-pair unmerged set), `cap_output` (cut back to
  last newline + marker), token-sanitized failure heads.
- `crates/git/src/main.rs`: absolute git-binary argv,
  production handshake, `git/*` dispatch on stdio (wisp-fs shape).
- `crates/git/tests/git.rs` (6 tests, temp repos, no
  sleeps): clean status/diff/log + HEAD/branch/remotes/global
  unchanged; dirty+untracked porcelain with staged/unstaged/path
  diff split; conflicted `UU` with `conflicts=1` stable across
  reads; missing/non-repo/relative taxonomy; oversize diff
  marker + param bounds + unknown method; manifest/descriptor
  shape. Fixtures use `-c` identity flags only (no config file
  written anywhere) with `GIT_CONFIG_GLOBAL=/dev/null`.

## Semantics decisions

- Not-a-repo mapping covers the verbs' disagreement: bare
  `diff` outside a repo exits 129 (or SIGPIPE-dies mid
  usage-dump) with "Not a git repository", vs 128 elsewhere;
  both map to `-32010`, never a mutation failure.
- Saturation wins over signal-death: a full stdout buffer plus
  SIGPIPE is a truncated success, mirroring `wisp-bash`.
- `GIT_OPTIONAL_LOCKS=0` keeps status from refreshing the
  index; no cancel events in v0 (verbs complete inside the
  deadline; supervisor kill is the backstop).

Evidence: `docs/design/reviews/eve25-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
