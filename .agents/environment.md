# Environment and machine facts (wisp checkout, 2026-12-22)

Machine: paired device, Linux x86_64, user root. Checkout `~/dev/projects/wisp`.

## Toolchains (rustup)

- Pinned by `rust-toolchain.toml`: **1.97.1** profile minimal + rustfmt + clippy; MSRV floor
  1.95 declared in workspace. `wasm32-unknown-unknown` target **installed for 1.97.1** (was
  missing; blocker). Host target only otherwise.
- Installed toolchains: stable (default), nightly (pre-existing, leave), 1.97.1, 1.99.1,
  1.95 (msrv gate; installed locally).
- cargo 1.97.1 quirk observed with git sources: some packages fail git-source discovery under
  1.97.1 even online while member crates resolve; a newer toolchain discovers them.
  Pre-generate lockfiles under the newer toolchain when a git dep misbehaves.

## Disk

Root filesystem 96G. Stale `target/` cleared 2026-12-22 (~17G free at handoff; re-check before
large builds). Scratch throwaway dirs under `/tmp` recreate if missing; do not push scratch
into the repo (`facts.json` untracked at checkout root — do not commit).

## Sandbox quirks that break two upstream tests as root (verified)

- `/bin/sh` → dash 0.5.12: **drops environment variable names containing hyphens** on exec.
  cargo injects hyphenated `CARGO_BIN_EXE_<bin>` vars (e.g. `CARGO_BIN_EXE_wisp-bash`) into
  test processes; `wisp-bash` passthrough test counts vars through dash and fails as root-shell
  runs. Verify CI-style: run the test binary directly with clean env, or `su nobody`.
- Root bypasses 0o000 permissions: `config` unreadable-file test fails as root; passes as
  `nobody`. Run permission-denial tests as an unprivileged user to verify.
- GitHub reachable; `gh` authenticated as Kuureki (token in `~/.config/gh/hosts.yml`).

## Repository operations

- Push: `git push origin main` (the takeover lands one fresh single-commit root; fast-forward only after it). Repo `ilrien/wisp` public.
- Gates: `bash scripts/verify.sh [fmt|check|clippy|test|msrv|lints|all]` (600s deadlines per
  command; whole `all` ~ up to an hour cold); `bash scripts/test-gates.sh`. The clone was
  shallow at base `f5974305`; unshallowed — keep full history or ledger-attribution fixtures
  fail ("cites unknown commit").
- Cold rebuilds pay compile cost; keep disk headroom before `verify.sh all`.
