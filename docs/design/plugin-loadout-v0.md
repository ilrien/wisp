# Plugin platform + default loadout (direction plan)

## Goal

Lock in Wisp's product direction as a Rust-based coding harness in the
lineage of Pi, DeepSeek Harness (`dsh`), and `omp`: a tiny trusted core,
an everything-is-a-plugin architecture over the existing subprocess ABI,
first-class **cargo plugins** for explicit-source distribution,
unattended tool execution by default with opt-in approval, and an
`omp`-style **default loadout** that works out of the box yet stays
composable underneath.

## Success Criteria

- A plugin author can go from zero to a working, conformance-passing
  plugin in under 30 minutes using only `wisp plugin new`, `wisp plugin
  dev`, and an SDK that hides the wire protocol.
- Installing a plugin is one command (`wisp plugin add <source>`) with
  checksum verification and atomic rollback; no step requires hand-editing
  manifests or restarting the host by hand.
- A fresh `wisp` install ships a named default loadout (core + fs,
  bash, git, provider, skills) that passes the existing
  M2-equivalent mocked workflows with zero configuration. Optional
  local plugins are discoverable but remain off until the operator
  explicitly enables and allowlists them.
- Fresh sessions allow tools by default. Project trust gates supported
  repo-local resources. Subprocess tools run with ambient user authority.
  [Tool approval contract](safety-yolo-v0.md)
- Every new contract ships with conformance coverage and passes the
  existing gates (`scripts/verify.sh`, `scripts/test-gates.sh`).

## Context And Current Facts

- Wisp already owns the hard pieces: JSON-RPC 2.0 subprocess plugin
  protocol v0 (`docs/design/plugin-protocol-v0.md`,
  `crates/pluginapi`), a conformance runner (`wisp-conformance`),
  install lifecycle with SHA-256 + atomic rollback (`install`,
  `docs/design/plugin-install-v0.md`, `wisp-plugin.json` manifests),
  skills v0 (`SKILL.md` frontmatter, `docs/design/skills-v0.md`),
  staged Rust/Python/TypeScript templates (`templates/`), WASM
  substrate with fuel/memory/allowlist caps (`pluginwasm`),
  approval policy (`pluginapi/src/approval.rs`, EVE-18), and
  supervision with kill+reap (`supervise`).
- Roadmap standing rule (`docs/roadmap.md`): "take aggressively from the
  best, reimplement cleanly" — ideas and UX patterns are fair game,
  verbatim code is not; new takes land as roadmap rows plus conformance
  tests. Backlog (`docs/design/implementation-backlog.md`) covers
  EVE-01–EVE-51 as a serial chain and forbids adding queue items there;
  new scope belongs in the roadmap (which already runs to EVE-76).
  Current authorization explicitly excludes publication, registries,
  remote execution, and hosted distribution.
- Pi (TypeScript, minimal core, 4 tools) runs YOLO with no permission
  popups by philosophy; its one shipped gate is project trust
  (`ask`/`always`/`never`) for repo-local resources, and extensions are
  in-process with the container as the whole security boundary.
- `dsh` (TypeScript/Cordis, MIT) is everything-is-a-plugin including the
  loop itself, composes via profiles/bundles/patches, and ships sandbox
  backend + approval policy as replaceable seams; its SAFETY.md states
  plainly that sandboxing/approvals do not guarantee isolation.
- `omp` (Pi fork, MIT, TS surface + ~80k lines Rust core) proves the
  loadout shape: batteries included (31 tools, LSP, DAP, kernels),
  same-API-as-builtins extensions, zero-migration discovery of rival
  config formats, and destructive-tool permission prompts even in a
  YOLO-flavored product.

## Constraints And Non-goals

- No hosted registry, no network distribution, no remote execution, no
  publication: consistent with current authorization boundaries. Cargo
  means packaging + explicit sources (path, git pin, crate file), not a
  new package index.
- No in-process plugin loading (`cdylib` or equivalent): the subprocess
  boundary is the supported execution boundary and the differentiator.
  The WASM substrate is experimental and is not yet an authoring tier.
- No verbatim code from Pi, `dsh`, or `omp`: reimplement behind Wisp's
  contracts; `dsh`/`omp` are MIT; Wisp's license is MIT (the 2026-11
  AGPL-3.0 decision recorded for EVE-81 was superseded on 2026-12-18:
  `Cargo.toml` declares `MIT` and the tracked `LICENSE` is the MIT text),
  and Pi's license was not verified
  — so no verbatim borrowing regardless.
- No weakening of existing gates: `verify.sh` (fmt/check/clippy/test/
  msrv/lints) and `test-gates.sh` must pass throughout; offline-first builds stay.
- Not in this plan: LSP/DAP tools (backlog item only), hosted
  multi-user/fleet execution, full driver replacement, recursive
  subagent runtime beyond EVE-37's design-only scope.

## Shipped slice note

Units 1–11 below are the program plan; their implementation status and
contracts are tracked in `docs/roadmap.md`. The command-first terminal
slice and local ABI-v0 activation bridge are canonical in
`docs/design/pi-command-platform-v0.md`: `default` and `coding` alias
the same six-member manifest, local manifests use the existing
catalog/supervisor/executor path, activation is transactional, and there
is no hot reload or hosted registry.

## Lifecycle contract (as shipped)

Seven steps, each with the command that performs it and the refusal that
stops it. Everything below was run against a scratch store before it was
written down; where the product has no step, this says so rather than
describing a roadmap item as if it shipped.

| Step | Command | What ships | Refusal |
|------|---------|-----------|---------|
| Discover | `wisp plugin list [plugins-dir]`, `wisp plugin status <name> [plugins-dir]` | Inert read of the store: `version`, `enabled`/`disabled`, `inert`, `abi=v0`/`missing`, `tools=N`, `entry=…`, `validation=ok` or the reason. No child is started. | `plugin status failed: local plugin "echo-tool" stage=discovery: install: unknown plugin "echo-tool"` |
| Enable | `wisp plugin enable <name> [plugins-dir]` | Adds the name to the store's `enabled` file (atomic temp+rename). Takes effect on the next session; nothing reloads live. | `plugin enable failed: local plugin "echo-tool" stage=enable: plugin "echo-tool" is not allowlisted in the user layer` — the user-layer `plugins.allow` gate runs first, then `plugin enable failed: local plugin "echo-tool" stage=<approval|discovery>: plugin "echo-tool" has no valid static ABI-v0 descriptor or still needs build approval` (`approval` when `build_pending`, `discovery` when the static descriptor is missing or invalid); installer `BuildPending`/`BuildDenied` refusals for declared-but-unapproved or edited build scripts also stop at `stage=approval` |
| Disable | `wisp plugin disable <name> [plugins-dir]` | Removes the name from `enabled`; the files stay installed. Idempotent. | `plugin disable failed: local plugin "echo-tool" stage=disable: install: unknown plugin "echo-tool"` (a typo must not pass silently) |
| Replace | `wisp plugin add … --replace` | Swaps an installed copy in place. A replace is still an install, so it **clears** any retained backup at commit rather than parking the old one — only `update` does that. The clear is best-effort: if the unlink fails (or the process dies first) the survivor stays, and the next store open keeps it as rollback material when it still parses, or drops it as junk with `recovered: local plugin "<name>" stage=rollback: dropped committed backup <name>` when cleanup already gutted it. This is also the only CLI route to an older version. | without the flag: `plugin store failed: local plugin "echo-tool" stage=install: install conflict for "echo-tool": installed version "0.2.0" differs; pass replace:true to swap` |
| Upgrade | `wisp plugin update <name> <source> [plugins-dir]` | Compares versions and swaps; reports `already at` instead of reinstalling the same version. Keeps the newest backup. | older source: `plugin store failed: local plugin "echo-tool" stage=update: upgrade "echo-tool": "0.1.0" is older than installed "0.2.0"; pass allow_downgrade:true to force` — and the CLI exposes no `allow_downgrade` flag, so the honest instruction is to use `add --replace` |
| Rollback | **no CLI verb** | `Installer::rollback` swaps the retained `.backup/<name>` back in when the library is driven directly — one generation only, a second call toggles forward again. `Installer::open` repairs a crashed store and returns what it did as a `RecoveryReport` (`discarded_staging`, `restored_from_backup`, `dropped_backup`); the library prints nothing, the CLI renders each entry as `recovered: local plugin "<member>" stage=rollback: …`. A failed loadout activation unwinds what it staged and reports the rolled-back members (`activation rollback completed (rolled back: …)`). | `rollback "echo-tool": no retained backup (upgrade keeps one, install drops it)` |
| Refuse | every step above | The installer's reason on stderr, exit 1, bytes never partially committed — staging is extracted beside the target and renamed into place. The CLI prefix names the verb (`plugin store failed: …` for `add`/`update`, `plugin <verb> failed: …` for the rest) and every diagnostic wraps the reason as `local plugin "<member>" stage=<stage>: <reason>`. | `install "echo-tool": checksum mismatch for "<path>"`, `install "echo-tool": build script changed after install; approval voided, re-install then approve`, `install locked by another installer: <holder>`, `install "echo-tool": pinned to version "0.1.0", got "0.2.0"` |

Two honest limits on that table. **Rollback is not a user-facing
operation**: there is no `wisp plugin rollback`, so an operator who wants
the previous copy back re-runs `add --replace` with the older source, and
the retained backup exists for recovery and for the library caller. **Enable
is not activation**: it writes a gate, and a session that starts afterwards
is the first thing that can act on it — "the next session" is the next `wisp`
invocation or chat, so nothing needs restarting by hand, but a session already
running keeps the set it started with.

## Lifecycle diagnostics (as shipped)

Every local-plugin lifecycle failure names the **member** (the plugin
name or runtime id) and the **stage** it stopped at, in one line:

```text
local plugin "<member>" stage=<stage>: <detail>
```

The stage vocabulary is fixed: `discovery` (store reads, status, and
static contribution/conflict preflight), `install`, `approval`,
`enable`, `disable`, `update`, `rollback`, `removal`, `activation`
(transactional session startup), `handshake` (spawn and protocol
handshake), `call` (a supervised call), and `restart` (a supervision
restart budget).

- Store verbs keep their prefix and reason; the diagnostic wraps the
  reason, e.g. `plugin store failed: local plugin "alpha" stage=install:
  install "alpha": checksum mismatch for "bin/plugin"`, `plugin enable
  failed: local plugin "alpha" stage=approval: plugin "alpha" has no
  valid static ABI-v0 descriptor or still needs build approval`, and
  `plugin remove failed: local plugin "enabled" stage=removal: …`.
  Approval refusals stop at `stage=approval`; a missing rollback reports
  `stage=rollback`.
- Crash recovery prints `recovered: local plugin "<member>"
  stage=rollback: …` for each entry (`discarded staging <tag>`,
  `restored <name> from backup`, `dropped committed backup <name>`).
- Composition refusal lines (`problems`, `conflicts`) in `wisp plugin
  loadout`, profile preview/activate, and session startup carry the
  member name where a member is involved and end with
  `[stage=discovery]`. Activation failures wrap the failing member as
  `local plugin "<member>" stage=activation: …`, and the unwind lists
  the members it unregistered (`activation rollback completed (rolled
  back: …)`).
- A failed handshake or call carries the bounded stderr tail excerpt
  rendered by supervision: the newest 512 bytes of the configured ring
  (64 KiB in production), flattened to one line as `(stderr tail: …)`.
  A failed supervised call journals the same member/stage diagnostic as
  its settle reason (within the existing 200-byte reason cap), so
  replay, export, and follow-up model requests name the member and
  stage. A contributed provider's transport failure carries the same
  member and call stage before its bounded driver head.
- Supervision bounds are unchanged: 5 s handshake deadline, 30 s
  loadout call deadline, 1 s shutdown grace, 64 KiB stderr ring, and
  `max_restarts: 0` for transactional startup; `spawn_supervised`
  keeps its configured bounded retry budget, reports
  `stage=restart` through `SuperviseError::stage()`, and its error text
  says `restart budget exhausted after N attempts`.

Fixture plugins cover the list in executable tests:
`crates/cli/tests/fixtures/abi-echo.sh` (`ok`, `fail`, `bad-handshake`,
`hang-handshake`, and `crash-call` modes) drives
`crates/cli/tests/local_plugins.rs` through install, approval,
contribution discovery, failed handshake, crash, update, restart,
rollback/recovery, and removal, while the supervision fixture binary
and its tests cover the restart budget and deadline bounds. Every
source stays local; nothing is fetched, uploaded, or distributed.
Diagnostics never change what runs: a subprocess member still runs with
ambient user authority.

## Effective loadout and local profiles (as shipped)

`wisp plugin loadout` renders the effective composition for the current
user profile. The first-party bundle lines keep their pinned versions and
resolved sibling paths; every selected member then states its provenance
and limits on four lines the CLI explains directly:

- `source`: the embedded `dist/loadout/default.json` bundle, or the local
  plugin store and installed root.
- `trust`: linked first-party library, bundled first-party sibling, or
  enabled in store plus user-allowlisted in `plugins.allow`. Every
  subprocess member states that it runs with ambient user authority.
- `capabilities`: tools, providers (with declared models), or hooks from
  the static ABI manifest; linked crates name their role alongside the
  crate — `corelib` (journal, turn loop, context budget, and approval
  primitives), `provider` (provider adapters, model catalog, and wire
  shapes), and `skills` (local `SKILL.md` catalog and script runner
  (`wisp skills`)).
- `compatibility`: bundle/ABI v0, workspace version pin, executable
  resolution, or static ABI-v0 validation, checksum verification, and
  entrypoint executability for a local plugin.

`excluded` explains inert members without starting them: enabled store
plugins missing from the user allowlist show their trust refusal, and
members outside a local profile show that they were not selected.
`conflicts` lists every collision in deterministic sorted order
(plugin ids, contribution kind plus name, duplicate or unmatched tool
descriptors) with sorted owner labels. `problems` lists deterministic
preflight refusals. Missing sibling binaries keep the
`loadout incomplete: ship the member binaries beside wisp` refusal.

Inside a session, `/loadout` renders the same composition as one
scriptable reply: the effective profile label, its source, every
excluded member, and one explanation line per active member (source,
trust, capabilities, compatibility). The status strip, `/doctor`,
`/session`, and the capability state's `loadout=` field name the active
local profile's label instead of the bundle alias, so an active
`coding-lite` composition is never reported as `coding`.

A local profile is a bounded JSON file at `WISP_PROFILE_FILE`, or
`loadout.json` beside the resolved user config file:

```json
{
  "profile": "coding-lite",
  "base": "default",
  "members": ["core", "fs", "provider", "skills"],
  "plugins": ["alpha"]
}
```

`base` accepts `default` (and the `coding` alias, canonicalized to
`default`). `members` is an optional subset of the six bundled members;
omitting it selects all of them. `plugins` is an optional sorted list of
local plugin names; omitting it selects none. With no profile file the
legacy composition remains: all six bundled members plus every
installed, enabled, and user-allowlisted local plugin. A profile selects
composition only. It cannot grant trust: a selected plugin must still be
installed, enabled in the store, and present in the user allowlist, or
the candidate is refused. Linked library crates remain compiled into
`wisp`; selecting a subset records which bundled members participate in
the profile's declared composition and spawns only the selected
subprocess members.

Two verbs manage the active profile without spawning plugin code:

- `wisp plugin loadout preview <file>` resolves the candidate with the
  same preflight as activation and prints added, removed, and changed
  bundled members, local plugins, and member signatures. It writes
  nothing and exits nonzero when the candidate has conflicts or problems.
- `wisp plugin loadout activate <file>` refuses an invalid candidate
  before touching disk. A valid candidate's bytes are committed with an
  exclusive sibling temp file, `0600` creation, file sync, atomic rename,
  and directory sync. An invalid update leaves the active profile file
  and its effective catalog unchanged. Activation still does not spawn
  plugins; the next session activates the composition transactionally
  through the existing registry and supervisor path. The journal format
  is unchanged, so a previous session's journal still replays after a
  profile update.

Optional built-in host tools are not loadout members. `tools.builtins =
diagnostics` in the user layer adds the in-process, read-only
`tool/diagnostics` entry to the session's merged host catalog without
changing the six-member `dist/loadout/default.json` bundle, local profile
selection, or `/loadout` output. It is disabled by default, ignored from
the project layer, and passes the same catalog, hard-denial, approval,
journal, and executor path; see
[optional built-ins](plain-cli-v0.md#optional-built-ins-rd-38).

Store layout, for the operator who has to repair one by hand:
`<plugins-dir>/<name>/` per plugin, `enabled` (one name per line),
`.backup/<name>/` (the copy an *upgrade* parks — it survives `open` so a
rollback works across processes, and a later `add --replace` or `remove`
clears it), `.staging/`, `.pins/` once a version pin is set,
and `.install.lock` held by the installer for the duration of a mutation. A
replace normally leaves no `.backup/<name>`, but the clear is best-effort: an
unlink that fails (or a crash before it runs) leaves the parked tree in place.
The next `Installer::open` — reached by a mutating verb, since `list` and
`status` never open the store — keeps a survivor it can still parse as
rollback material beside the valid current, and drops one it cannot parse,
reporting `recovered: local plugin "<name>" stage=rollback: dropped committed backup <name>`. The next supersede or
`remove` clears it either way. The
default store is `.wisp-plugins` in the working directory; `plugins.dir`
(user layer only, absolute path) moves it, and a trailing positional
overrides it for one command.

**What none of this promises.** A subprocess plugin runs with the user's
ambient authority: same uid, same files, same network. Checksums prove a
copy matches its source, `enabled` proves the operator asked for it, and
the allowlist proves the human layer agreed — none of them contain the
process, and no step above is a sandbox. Discovery reads manifests and
never executes them; the first execution is a session activating the
plugin. [Tool approval contract](safety-yolo-v0.md)

## Key Decisions

1. **Subprocess protocol stays the ABI; cargo is packaging.**
   A cargo plugin is a crate that compiles to a binary speaking
   protocol v0. Rejected: `cdylib` loading (ABI fragility, `unsafe`,
   crash coupling) and inventing a second wire format. The 1 MiB
   frames-over-stdio cost is unobservable next to LLM latency.
2. **Allow by default.** Fresh CLI sessions run allowed tools without
   confirmation. Operators can select Ask or Deny per session.
   Project trust and the installed-plugin allowlist remain separate controls. [Tool approval contract](safety-yolo-v0.md)
3. **Policy stays replaceable.** The EVE-18 approval machinery and
   supervision policy support multiple callers without a core fork.
4. **One manifest shape across the supported authoring tiers.**
   Skill (markdown + scripts, minutes) → script plugin (SDK, no
   protocol code) → cargo plugin (compiled Rust). The WASM substrate
   is an experimental execution substrate; a public WASM authoring
   tier remains EVE-82. No authoring tier implies sandboxing.
   Rejected: separate manifest per tier (fragments the ecosystem).
5. **Loadout is a named bundle, not the core.**
   `core` stays minimal; the default install composes versioned
   first-party plugins behind the same ABI third parties use
   ("nothing is reserved" among the subprocess members — fs, bash,
   git). The library members (core, provider, skills) are linked
   into the `wisp` binary and are not replaceable through the
   protocol, per the community guide. Rejected: absorbing tools
   into the core for convenience.
6. **Zero-migration discovery is read-only.**
   Wisp reads `AGENTS.md` and known rival config dirs natively but
   never writes or converts them (foreign files are interpreted
   conservatively, per the EVE-22 ledger lesson).

## Recommended Approach

Treat this as a distribution + developer-experience program on top of
the existing protocol, sequenced so each phase is usable alone:

1. Freeze and document protocol v0 as the stable ABI, with an SDK-first
   authoring story that hides framing, handshake, caps, and errors.
2. Build the `wisp plugin` CLI (scaffold, dev-loop, trace, install,
   update, remove) and the declarative script-plugin tier on
   `skills`, so convenience matches Pi/`dsh` minutes-to-working.
3. Define cargo-plugin packaging (`[package.metadata.wisp]`, prebuilt
   bundles from `dist/package.sh`, checksum provenance) without any
   hosted index.
4. Ship the named default loadout with zero-migration discovery and
   the documented tool approval defaults.
5. Take the audit backlog (missing `[lints]`, `wisp-fs` atomic-write and
   unbounded-read hardening, credentials 0600-atomic creation, MSRV
   drift) as blocking correctness work inside the same program, since
   a plugin platform cannot launch on a soft core.

## Work Plan

Proposed as roadmap rows EVE-77+ (never backlog edits, per backlog
rules). Each unit is independently shippable and gated.

The staged template set is gated as a *set*, not as a list someone
remembers. Each named template is copied to a clean directory, built
offline, and run through the applicable conformance suite, and the
directories present on disk are asserted to be exactly the gated ones
(`every_template_directory_is_a_gated_template`). Without that last
check, adding a fourth template is not a failure: the new directory is
never copied, never built, and never conformance-checked, and the suite
stays green — the gate would cover whatever was written down rather than
whatever ships.

- **Unit 1 — ABI freeze + SDK core (Rust).**
  Surfaces: `crates/pluginapi` (freeze v0, stability policy doc),
  new `crates/pluginsdk` (handler-trait SDK hiding the wire),
  `templates/plugin-rust` (rewrite onto the SDK).
  Reuse: `wisp-conformance` good/broken fixtures as SDK tests.
- **Unit 2 — `wisp plugin new/dev/trace`.**
  Surfaces: `crates/cli` (new subcommands), `wisp-conformance`
  (dev-loop reload + per-reload conformance), new protocol tracer.
  Scaffolding emits manifest + skeleton + conformance test.
- **Unit 3 — Declarative script-plugin tier.**
  Surfaces: `crates/skills` (generic runner: manifest-declared
  tools + script per tool), shared manifest schema with Unit 1.
  Pi-skills-style authoring; no binary required.
- **Unit 4 — `wisp plugin add/list/update/remove`.**
  Surfaces: `crates/cli` over `crates/install` (verified
  staging the installer already does), local-dir auto-discovery for
  dev, `wisp-plugin.json` ↔ `[package.metadata.wisp]` mapping.
- **Unit 5 — Cargo packaging + prebuilt bundles.**
  Surfaces: manifest convention doc, `dist/package.sh` extension to
  per-plugin bundles (lockfile hash, target triple, checksum
  manifest), install-from-crate-file path. No index, no resolution.
- **Unit 6 — Python + TypeScript SDKs.**
  Surfaces: `templates/plugin-python` (`wisp_sdk.py` → real SDK),
  `templates/plugin-typescript` (same), both tested against
  `wisp-conformance`. *A note on what "tested" means for these two:* the
  per-template `test.sh` scripts are run by no gate, so their coverage
  comes from the hermetic cross-template gate instead
  (`every_starter_sdk_declares_the_frozen_protocol_label`,
  `every_starter_sdk_compares_an_inbound_handshake_against_that_label`,
  `the_non_rust_templates_answer_the_frozen_handshake_method`, in
  `crates/conformance/tests/templates.rs`) — those bind the frozen
  protocol facts, they do not execute the templates. Rust SDK first
  (Units 1–2 unblock authors).
- **Unit 7 — Default loadout bundle.**
  Surfaces: bundle definition (core + fs/bash/git/provider/skills,
  pinned versions — the web/headless projections were retired with
  the web surface before the bundle shipped, so the six-member
  bundle in `dist/loadout/default.json` is the shipped scope),
  clean-profile mocked workflows, bundle
  conformance test. Built-ins stay behind the public ABI.
- **Unit 8 — Zero-migration discovery (read-only).**
  Surfaces: `crates/config` (native `AGENTS.md` + known-dirs
  readers), trust interaction with Unit 9 (foreign content is
  untrusted input until project-trust allows).
- **Unit 9 — Tool approval and project trust.**
  Surfaces: configurable defaults and the approval seam
  (`pluginapi/src/approval.rs`), project trust
  ask/always/never for repo-local resources, destructive-tool
  prompt flag, container guidance in docs and startup copy,
  `docs/design/config-secrets-v0.md` alignment.
- **Unit 10 — Audit hardening (blocking).**
  Surfaces: add `[lints] workspace = true` to the 5 crates missing
  it; `wisp-fs` O_EXCL temp files + bounded reads; credentials
  0600-atomic creation; MSRV 1.95 unification (CI, `test-gates.sh`,
  8 manifests, docs); `clippy::unwrap_used` policy.
- **Unit 11 — Docs + ecosystem enablement.**
  Surfaces: plugin author guide, loadout + trust docs, roadmap rows,
  `docs/community/` updates, `AGENTS.md`-style contributor notes.

## Validation Plan

- Every unit: `bash scripts/verify.sh` (all six gates) and
  `bash scripts/test-gates.sh` pass; no new warnings.
- Units 1–3: new SDK/template plugins pass `wisp-conformance`
  good fixtures and fail broken fixtures usefully; timed
  authoring walkthrough (zero → passing plugin) recorded.
- Unit 2: `wisp plugin dev` restart-on-change + stderr streaming
  verified against a fixture plugin; `wisp plugin trace` output
  checked byte-stable on a scripted session.
- Units 4–5: install/update/remove/rollback paths tested on
  temporary dirs with checksum-mismatch and concurrent-install
  fixtures (existing `install` test style).
- Unit 7: clean-profile mocked coding/MCP/resume workflows pass
  with the loadout and no extra config (M2-exit style evidence).
- Unit 8: discovery fixtures prove rival configs load read-only
  and never execute, write, or convert.
- Unit 9: project-trust ask/always/never matrix tested;
  destructive-tool prompt on/off tested; docs reviewed for any
  sandboxing claim beyond what ships.
- Highest-risk validation: Unit 9's trust matrix plus Unit 7's
  clean-profile gate — a wrong default here is a silent security
  regression, so these get explicit negative fixtures, not just
  happy-path checks.

## Risks / Rollback

- **Legacy Allow state is ambiguous.** Reopened sessions ask first
  until the user explicitly selects Allow. Legacy named grants retain
  their source and can be revoked with `/policy ask`.
- **ABI freeze too early.** Mitigation: freeze covers v0 wire bytes
  only; SDKs absorb evolution; v0→v1 migration path (EVE-39) stays
  the escape hatch.
- **Scope creep into hosting.** Guardrail: any registry/index/upload
  work is out of scope and needs separate authorization per backlog
  rules; review each unit against the non-goals.
- **Convenience work dilutes core hardening.** Guardrail: Unit 10 is
  blocking and scheduled with (not after) the DX units.
- Rollback per unit: additive CLI/SDK/docs revert cleanly; bundle
  and policy defaults revert via config; no migrations touch the
  journal format.

## Open Questions

- None that block planning. Wisp's license is decided (MIT,
  EVE-81); the exact default-loadout tool list is recorded as a
  Unit 7/11 decision for the author, not a plan gap.

## Sources

- https://raw.githubusercontent.com/badlogic/pi-mono/main/packages/coding-agent/README.md
- https://raw.githubusercontent.com/deepseek-ai/deepseek-harness/master/README.md
- https://raw.githubusercontent.com/deepseek-ai/deepseek-harness/master/SAFETY.md
- https://raw.githubusercontent.com/deepseek-ai/deepseek-harness/master/docs/architecture.md
- https://raw.githubusercontent.com/can1357/oh-my-pi/main/README.md
