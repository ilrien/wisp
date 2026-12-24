# Handoff: wisp — evolved TypeScript wisp runtime (open source, general purpose)

Owner statement, 2026-12-22: another agent maintains this repo from now onwards. It will be an
**evolved version of the TypeScript wisp runtime**, open sourced and general-purpose — **not**
tied to any single consumer. The consumer codebase stays proprietary; nothing consumer-specific
belongs in this public repo. Read this before touching anything.

## 1. Where the repo stands

- GitHub `ilrien/wisp`, **visibility PUBLIC**.
- Checkout: `~/dev/projects/wisp`; origin `https://github.com/ilrien/wisp.git`.
- Branch `main` (maintainer handoff; consumer-specific content purged same day).
- The harness: MIT, Copyright (c) 2026 ilrien — Rust coding-agent
  harness, 36 crates, workspace `0.1.0`, `publish = false`, pinned toolchain 1.97.1 / MSRV
  1.95, edition 2021, locked builds whose crates are pinned by `Cargo.lock` and fetched
  from crates.io (`cargo fetch --locked` plus the guest fixture lockfile) before offline
  builds; the `vendor/` tree was removed 2026-12-24. README at repo root describes the product.
- Fork deltas carried so far: release-lane carve-out docs (`docs/RELEASE-LANE.md` + fork AGENTS
  note, narrow), danger-lane policy flag `ApprovalPolicy::with_danger_outranks_owner_allow`
  flag-gated default off, `Channel` trait skeleton in loop, `crates/channels`
  (456 src lines, four conformance tests green 4/4), clippy fix `bdfb3b0d`.
- Untracked scratch in checkout root: `facts.json` — throwaway, **do not push** it.

## 2. Direction and open questions (settle with the owner, do not guess)

Evolve the TypeScript wisp runtime. Reference implementation today: npm **`wisp` 1.9.0**
(Apache-2.0) — filesystem-first framework for durable backend agents: agent as a directory on
disk (markdown for human-readable parts, TypeScript for types and runtime), CLI `wisp init`
scaffolds `package.json` (with `wisp dev`, `wisp build`, `typecheck` scripts), `tsconfig.json`,
starter `agent/` files (`agent.ts`, `instructions.md`, `channels/wisp.ts`), installs
version-matched docs at `node_modules/wisp/docs/`, initializes Git.

Open questions this agent must settle with the owner:
- Does the Rust crate tree stay beside the TS runtime, get archived, or get replaced? A paused
  consumer-specific workstream record exists outside this repo; do not resume it without the
  owner.
- Upstream wisp AGENTS.md says "No registry, remote, publish, or network distribution — ever";
  the fork note supersedes it narrowly for one product's release lane. A public
  general-purpose open-source runtime is a different distribution posture — re-read
  `docs/RELEASE-LANE.md` and the fork AGENTS note and record what relaxes, narrowly, with the
  owner before shipping anything public-facing beyond what already exists (repo is already
  PUBLIC today).
- License stack when evolving the TS runtime: upstream crates MIT (Copyright ilrien 2026);
  npm wisp 1.9.0 **Apache-2.0** — attribution/notice obligations differ; keep both notices.

## 3. Rules that bite

- Commits: conventional style (`feat(scope):`, `fix(scope):`, `docs:`), review staged diff
  before push, never force-push, never rewrite published history. The device git adds a
  `Co-authored-by:` trailer on its own — never write one by hand, never pass
  `-c user.name`/`--author`.
- Fork gates: `bash scripts/verify.sh` (fmt, check, clippy `-D warnings`, test, msrv, lints) and
  `bash scripts/test-gates.sh`; offline locked builds (pinned crates fetched first); production `.expect("reason")`
  never `.unwrap()`; `unsafe_code = forbid` except core openpty test binding; every crate
  `[lints] workspace = true`; contracts-first conformance for new behavior.
- Secrets: never a secret value on disk, in a log, in an event, or in a diff. Repo is public —
  scan before any commit that could carry key-shaped strings. **No consumer-internal detail
  belongs in this repo**: proprietary surfaces, schemas, policies, and paths of any private
  codebase must stay out of public docs, code, and history.
- Verification bar: smoke run on the thing changed; never claim a pass without command +
  observed output; before/after numbers same host same unit for performance claims.
- Outward-facing writes and credential wiring: ask the owner first; live service credential
  wiring is **not** authorized.
- Merges: ask before merging pull requests unless standing rules say otherwise.
