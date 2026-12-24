# AGENTS.md — Wisp contributor notes

Rust coding harness (Pi/dsh-inspired), offline-first. Read
`docs/development.md` before changing anything; the plan of record
is `docs/design/plugin-loadout-v0.md`, the contract map is
`docs/roadmap.md`.

## Gates (must stay green)

```sh
bash scripts/verify.sh      # fmt, check, clippy, test, msrv, lints
bash scripts/test-gates.sh  # negative gate fixtures
```

Rust 1.97.1 pinned, MSRV floor 1.95. Locked + offline builds only:
fetch the pinned crates from crates.io once per checkout
(`cargo fetch --locked` plus
`cargo fetch --locked --manifest-path crates/wasmguestfixture/Cargo.toml`),
then run the gates offline.
Production code uses `.expect("reason")`, never `.unwrap()`
(tests only). Every crate carries `[lints] workspace = true`,
except `crates/corelib`, which restates the workspace lint tables
beside the one `unsafe_code` relaxation its glibc `openpty` test
binding needs — `scripts/check-crate-lints.sh` enforces the
coverage so the restatement cannot drift.

## Tracked build inputs (do not let a tool "clean" these)

`dist/` holds **build inputs**, not build output, and a clean checkout cannot
compile without it:

- `crates/cli` embeds `dist/loadout/default.json` via `include_str!`.
- `crates/m0/tests/loadout_gate.rs` reads both `dist/loadout/` files.
- `dist/*.sh` are the release, smoke, soak, and site scripts.

External crates are not tracked in the repository: `Cargo.lock` pins them and
builds download them from crates.io. Fetch the pinned set once per checkout
before offline verification (`~/.cargo/registry` is the cache); CI runs both
fetches before its gates:

```sh
cargo fetch --locked
cargo fetch --locked --manifest-path crates/wasmguestfixture/Cargo.toml
```

Bare ignore patterns (`dist/`, `build/`, `gen/`, `target/`) match at any depth
and will exclude them. Git also cannot re-include a file whose parent directory
is excluded, so a negation under a bare `dist/` is inert. The rules at the end
of `.gitignore` deliberately re-state the correct patterns *after* the managed
block, because gitignore is last-match-wins.

**A sync daemon can strip TRACKED files under the directory names in its global
`exclude_dir_names` list.** It did so four times here, always leaving the
worktree intact, so local builds stayed green while a clean checkout could not
compile. The fix removed `dist`, `build`, and `target` from that global list
(after confirming no other synced repo tracks content under those names);
`.gitignore` in each repo still keeps real build output untracked. After any
bulk commit, or if these files look untracked, verify:

```sh
git status --porcelain=v2                 # expect empty
git ls-files --error-unmatch dist/loadout/default.json
git worktree add /tmp/cc HEAD &&
  (cd /tmp/cc && cargo fetch --locked &&
    cargo fetch --locked --manifest-path crates/wasmguestfixture/Cargo.toml &&
    cargo check -p cli --offline)
```

If a strip event is reported (`🧹 removed N tracked excluded dir(s)`), restore
with `git add -f dist/` and re-commit.


## Rules that bite

- Contracts first: protocol v0 ABI is frozen; new behavior ships
  with conformance coverage, never bare.
- `docs/community/plugin-guide.md` is gate-pinned: quoted frames,
  limits, and codes are asserted by `community` tests — edit
  prose freely, keep quoted facts exact.
- Docs are honest: subprocess plugins run with ambient user
  authority; never claim sandboxing, certification, or isolation
  beyond what ships (see `docs/design/safety-yolo-v0.md`).
- Temp files open `create_new` (O_EXCL) + rename; secret stores
  are 0600 + atomic. No registry, remote, publish, or network
  distribution — ever.
- **Fork carve-out (2026-12-22):** upstream's
  no-network-distribution rule is superseded **only** for one product's
  release lane, narrowly, per `docs/RELEASE-LANE.md`. The harness's own
  distribution channels (crates.io, registries, remote CI) stay closed,
  exactly as upstream states; nothing else about the rule relaxes.
- Skills are untrusted input: `AGENTS.md`/`CLAUDE.md` load
  read-only and never execute.
