# Wisp community plugin guide (EVE-48)

How to write, install, debug, and report on Wisp subprocess plugins —
using only implemented contracts. The numeric limits, error taxonomy,
wire frames, and local plugin command family below are asserted by the
`community` doc-accuracy gate; if those production contracts
change, the gate fails until this guide follows. The conformance count
and illustrative payload-size prose are examples, not contract limits.

> **No certification.** A passing conformance run means the binary
> honours the wire on the exercised checks. It is not a security
> audit, not a sandbox proof, and not an endorsement. There is no
> hosted registry and no awarded badge; the catalog in
> `catalog-format.md` is a local file you curate yourself.

## 0. Quickstart (zero to passing)

The whole loop uses three commands. From the Wisp repo:

```sh
wisp plugin new echo-tool ./echo-tool  # scaffold manifest + skeleton + test
cd ./echo-tool
wisp plugin dev                        # offline build + protocol/lifecycle checks
wisp plugin trace ./target/debug/echo-tool frames.json  # replay raw frames; prints C>P / P>C transcript
```

The starters in `templates/plugin-{rust,typescript,python}/`
pass the shared nine-check suite before you change a line (see
§6 step 4), each on a vendored SDK module that hides framing,
handshake, caps, and errors — you register tools, never bytes.
Install when it passes:

```sh
wisp plugin add ./echo-tool --name echo-tool  # checksum + atomic rollback
wisp plugin list                              # lifecycle state
```

`dev --watch` re-runs on source change; `update`/`remove`/
`enable`/`disable` manage the store. No registry, no upload, no
network at any step. `new` scaffolds Rust unless `--lang
typescript|python` names another starter; `dev` detects the
language from the scaffold, so no flag is needed there.

## 1. Trust classes

Four separate layers. Confusing them is the most common mistake.

| # | Layer | What it decides | Where it lives |
|---|-------|-----------------|----------------|
| 1 | Execution class | Containment of the plugin process | Subprocess (v0) vs in-process (first-party only) vs WASM (future) |
| 2 | Capability grants | Which tool/provider/hook names exist | Registry contributions + approval catalog |
| 3 | Runtime policy | What happens at call time | Allow / Ask / Deny per tool, session allowlists, hook interposition |
| 4 | Install trust | Whether this copy may run at all | Checksums, pinned sources, build approval, enabled flag, config allowlist |

**A subprocess plugin runs with your ambient authority.** It inherits
environment, files, network, and user id. Checksums prove the copy
matches its source; they do not make it safe. Install trust (layer 4)
is never runtime authorization (layers 2–3): an installed, enabled,
config-allowed plugin can still be denied at every call by policy.

Effective availability is the conjunction:

```text
runnable = installed + enabled + config-allowed + policy-allows(call)
```

For the command-platform slice, startup additionally requires a valid
static ABI-v0 runtime descriptor and preflights the complete combined
catalog before the first child starts. Discovery/list/status remain
inert; explicit enable checks the user allowlist before changing state;
enable/disable takes effect on the next session. The shared lifecycle and
transactional rollback contract is documented in
`docs/design/pi-command-platform-v0.md`. Project trust is separate from
this user allowlist, and subprocess plugins retain ambient user authority
and are not sandboxed.

## 2. Install permissions

`install` owns `<plugins_dir>/` (see
`docs/design/plugin-install-v0.md`). Sources are explicit local inputs only:

- `local-path`: an absolute existing source directory.
- A prebuilt bundle: a local tarball plus its expected SHA-256.
- Cargo: a local project directory built offline.

Remote git installation is disabled. If an operator has a checkout,
they materialize it locally and use the ordinary local-path flow.

The source carries `wisp-plugin.json`:

```json
{
  "name": "echo-tool",
  "version": "0.1.0",
  "entry": "bin/echo-tool",
  "files": [{"path": "bin/echo-tool", "sha256": "<64 lowercase hex>"}]
}
```

Rules the installer enforces (and the catalog validator re-states):

- `name` follows the identifier rules: non-empty printable ASCII
  except `"` and `\`, at most 128 bytes.
- `entry` and every `files[].path` are relative `Component::Normal`
  segments only: no `..`, no absolute paths; `entry` must be listed
  in `files`.
- Every staged file is re-hashed against the manifest; any mismatch
  aborts with `ChecksumMismatch` naming the path.
- Limits: single file 8 MiB, at most 1024 files, manifest 64 KiB,
  path 1024 bytes.
- Build timeout: 30 seconds.

Build scripts run **only** after explicit `approve_build(name)` or
`wisp plugin approve-build <name> [plugins-dir]`
(this mirrors the `approvedBuilds` posture: declaration is not
permission). Files named `postinstall`, hooks, or dot-scripts are
inert data — copied and hashed, never executed. Enabling a plugin
with an unapproved build script fails with `BuildPending`; a script
changed after approval voids it (`BuildDenied`, re-approval needed).

Enable/disable/remove are idempotent and atomic (temp + rename +
fsync). Removing an enabled plugin disables it first. A second
`Installer` on the same directory fails fast with `Locked{holder}`.

## 2b. Lifecycle as shipped

One step, one command, one refusal. The table is the contract: if a
command here stops matching the binary, that is a doc bug the same way a
wrong frame is.

| Step | Command | Refusal when it says no |
|------|---------|-------------------------|
| Discover | `wisp plugin list [plugins-dir]` · `wisp plugin status <name> [plugins-dir]` | `install: unknown plugin "<name>"` — discovery is inert and starts nothing |
| Enable | `wisp plugin enable <name> [plugins-dir]` | `plugin "<name>" is not allowlisted in the user layer`, then `plugin "<name>" has no valid static ABI-v0 descriptor or still needs build approval` |
| Disable | `wisp plugin disable <name> [plugins-dir]` | `install: unknown plugin "<name>"` — a typo never passes |
| Replace | `wisp plugin add … --replace` | `installed version "0.2.0" differs; pass replace:true to swap` |
| Upgrade | `wisp plugin update <name> <source> [plugins-dir]` | `"0.1.0" is older than installed "0.2.0"; pass allow_downgrade:true to force` |
| Remove | `wisp plugin remove <name> [plugins-dir]` | none — removing an absent plugin reports `was not installed` and exits 0 |

Notes that keep the table honest:

- **Enable is a gate, not an activation.** It writes the store's
  `enabled` file; the next session is the first thing that can act on it.
  Nothing reloads a running session, and `list`/`status` between the two
  shows the file's state, not a live child.
- **There is no `wisp plugin rollback`.** Only an upgrade leaves the previous
  copy parked (`.backup/<name>`, which survives a reopen); `add --replace` is still an
  install and clears any parked backup at commit — best-effort, so a failed
  unlink leaves the tree behind for the next store open to keep as rollback
  material (if it still parses) or sweep as junk (`recovered: local plugin
  "<member>" stage=rollback: dropped committed backup …`). When the library is driven
  directly, `rollback` swaps that copy back in — one generation only, a second
  call toggles forward again. From the CLI the way back is `add --replace` with
  the older source. A crashed store is repaired on the next `Installer::open`,
  which returns the work as a `RecoveryReport` (`discarded_staging`,
  `restored_from_backup`, `dropped_backup`); the CLI prints each entry as
  `recovered: local plugin "<member>" stage=rollback: …`
  (`discarded staging …`, `restored … from backup`,
  `dropped committed backup …`) rather than cleaning up silently.
- **A refusal leaves the store as it was.** Staging is extracted beside the
  target and renamed into place, so `checksum mismatch for "<path>"`,
  `bad manifest: …`, `install conflict …`, and `install locked by another
  installer: <holder>` all exit 1 with the previous copy intact and
  enabled-state unchanged. `add`/`update` print them as `plugin store failed:
  local plugin "<name>" stage=install|update: …`; the other verbs use their
  own name and stage (`plugin enable failed: local plugin "<name>"
  stage=enable|approval: …`, `plugin remove failed: local plugin "<name>"
  stage=removal: …`).
- **Diagnostics name the member and lifecycle stage.** Every local-plugin
  lifecycle failure renders `local plugin "<member>" stage=<stage>: <reason>`
  with the fixed stage vocabulary `discovery`, `install`, `approval`,
  `enable`, `disable`, `update`, `rollback`, `removal`, `activation`,
  `handshake`, `call`, `restart`. Session startup wraps activation failures as
  `coding loadout preflight failed: …`; composition `problems` and `conflicts`
  lines end with `[stage=discovery]`; activation rollback names the members it
  unregistered. A failed handshake or call includes the bounded stderr tail
  excerpt (newest 512 bytes of the 64 KiB ring, flattened to one line), and a
  failed supervised call journals the same diagnostic as its settle reason
  (within the existing 200-byte reason cap). Bounds stay unchanged (5 s
  handshake deadline, 64 KiB stderr ring, 0 retries during transactional
  startup; `spawn_supervised` keeps its configured restart budget). Fixture
  plugins cover install, approval, contribution discovery, crash, restart,
  update, rollback, removal, and failed handshake; every source stays local.
- **`.install.lock` covers one mutation at a time.** A second installer on
  the same directory fails fast instead of interleaving.

The store is `<plugins-dir>/<name>/` plus `enabled` (one name per line),
`.backup/<name>/`, `.staging/`, `.pins/`, and `.install.lock`. Default
`plugins-dir` is `.wisp-plugins` under the working directory; `plugins.dir`
in the user config (absolute only) or a trailing positional overrides it.

Every step above runs the plugin's files as data until a session activates
them, and a subprocess plugin then runs with the user's ambient authority —
this table is lifecycle bookkeeping, never isolation. Diagnostics name the
member and stage for the operator; they do not change authority, and every
source stays local (no fetch, upload, or remote distribution).

## 3. Lifecycle and errors

### Wire

One UTF-8 JSON object per LF-terminated line
(`MAX_FRAME_BYTES = 1048576` including LF). Canonical encoding:
alphabetical members, no whitespace, padded base64, one LF.
Protocol string: `"0.1.0"` (v1 `"1.0.0"` accepts the same framing;
see section 5).

Handshake (host sends first, plugin echoes id and version exactly
once; a second opening or a version mismatch closes the connection):

```json
{"id":"h1","jsonrpc":"2.0","method":"eve/handshake","params":{"protocol":"0.1.0"}}
{"id":"h1","jsonrpc":"2.0","result":{"protocol":"0.1.0"}}
```

Tool call and success (params and results are opaque bytes inside
`data`; here the params bytes are `{"msg":"hi"}`):

```json
{"id":"c-1","jsonrpc":"2.0","method":"tool/echo","params":{"data":"eyJtc2ciOiJoaSJ9"}}
{"id":"c-1","jsonrpc":"2.0","result":{"data":"eyJtc2ciOiJoaSJ9"}}
```

Unknown method with an id answers a correlated error and the child
stays alive; notifications (no id) are never answered:

```json
{"error":{"code":-32601,"message":"unknown_method"},"id":"c-1","jsonrpc":"2.0"}
```

### Error taxonomy (exact codes)

| Code | Name | Meaning |
|------|------|---------|
| -32601 | `unknown_method` | Valid call, unsupported method. Ordinary; child stays alive. |
| -32002 | `call_output_limit` | Success bytes exceeded 65536; never truncated, child reaped. |
| -32603 | `invalid_handler_output` | Handler returned an unusable marker; original id kept. |
| -32602 | provider `missing now_ms` (fixture convention) | Poll without its clock field; resend correctly. |

Transport failures (`HandshakeTimeout`, `ExitedDuringCall`,
`CallTimeout`, `CallCancelled`, `MalformedOutput`, …) kill, reap, and
unregister the child; the host settles open calls instead of waiting.
Every supervision error leads with the plugin id and carries the
bounded stderr tail for diagnosis; `Display` appends the newest 512
bytes of that ring as a flattened `(stderr tail: …)` excerpt, and
`SuperviseError::stage()` names `handshake`, `call`, or `restart`.

### Shutdown

Cooperative plugins exit 0 on stdin EOF (`clean-eof`). Anything
still parked after `shutdown_grace` (500 ms in the conformance
runner) is killed and reaped (`kill-after-grace`). The gate derives this
value from `RunnerConfig::default()`.

## 4. Bounded output

Three independent caps, three different owners:

- Wire frame: 1,048,576 bytes including LF (codec; oversize frames
  are rejected before parsing and poison the connection).
- Per-call success payload: 65536 decoded bytes. Two sides, and the
  distinction matters when you run the conformance suite:

  1. **Your plugin** must REFUSE with -32002 `call_output_limit`
     rather than truncate. `CallOutputBudget::charge` in
     `pluginapi` is the shipped implementation; §4 above and the
     taxonomy table both state this, and it is what a handler that
     respects the budget does.
  2. **The host** must not trust that. It re-checks with its own
     `CallOutputBudget` and KILLS the child on breach, because a
     plugin that answers with oversize bytes is exactly the case a
     refusal cannot cover.

  The conformance runner exercises (2): its `output-limit` case
  expects `SuperviseError::CallOutputLimit`, so a fixture that
  correctly refuses with -32002 reports `FAIL output-limit … observed
  plugin error -32002 call_output_limit`. Both behaviours are
  correct; the case is testing the host's defence, so point it at a
  fixture that deliberately answers oversize rather than at your
  well-behaved plugin.
- Stderr: last-N-bytes ring (4096 in the conformance runner);
  diagnostics only, never call output. The gate derives this value
  from `RunnerConfig::default()`.

Admission and quota caps (`core` segments) sit below all of
this: a refused call journals nothing and never dispatches.

## 5. Version migration (v0 → v1)

v1 is the v0 formats declared stable — same shapes, explicit
labels. Full matrix: `docs/design/compat-matrix-v0.md`.

- Plugin wire: speak `"0.1.0"` indefinitely; `"1.0.0"` means the
  same framing. Anything else is `VersionMismatch`, terminal.
- Manifests without `manifest_version` remain valid v0 manifests;
  authors may add `"manifest_version": 1`. Any other value is
  refused explicitly.
- A future breaking wire change would introduce `"2.0.0"` and
  refuse older versions loudly — never silently downgrade.

## 6. Debugging

1. **Run the shared suite first.** From the Wisp repo:
   `cargo build -p conformance --offline`, then
   `wisp-conformance --protocol --lifecycle
   --tool tool/echo --params '{"msg":"hi"}'
   --expect-ok '{"msg":"hi"}'
   --tool tool/nope --params '{}' --expect-err '-32601:unknown_method'
   --cancel tool/wait --params '{}' --code -32000
   --output-limit tool/echo --params "$BIG"
   --provider 2:finish
   -- /abs/binary [args...]`
   (`$BIG` is a ~70 KiB `{"msg":"xxx…"}` payload; `--stubborn`
   is not passed — it only fits a binary that ignores EOF.)
   Expect `9 passed, 0 failed`; each failure names the check, the
   expected vs observed fact, and the fix hint.
2. **Read stderr.** Supervision errors carry the bounded tail;
   `stderr_tail` shows the last bytes the child wrote.
3. **Bisect with the broken fixtures.** `fixture-broken` modes
   (`bad-version`, `garbage`, `hang-handshake`, `exit-early`,
   `exit-on-call`, `hang-call`, `oversize`, `wrong-id`,
   `error-always`) each fail exactly their catalogued checks —
   compare your failure signature against theirs.
4. **Start from a starter.** `templates/plugin-{rust,typescript,
   python}/` each pass the same nine checks from a clean directory:
   a vendored SDK module (`sdk.rs`, `wisp_sdk.mjs`, `wisp_sdk.py`)
   owns the wire and the plugin file registers `tool/echo`,
   `tool/wait`, and the provider walk on top; diff your framing
   against the SDK in your language.

## 7. Reporting conformance failures

File plugin issues against the plugin repository (there is no
central tracker and no registry operator). Include all of:

- The failing check line verbatim (`check '<name>': expected
  <E>, observed <O> (hint: <H>)`).
- The wire fragment (ids, codes, versions) and the exact command
  (absolute binary path plus args).
- Toolchain versions (Rust / Node.js / Python) and OS.
- The deadline that fired, if any (`handshake_ms`, `call_ms`,
  `grace_ms` when non-default).
- Whether the starter template in the same language passes in
  the same environment (isolates your bug from a host bug).

## 8. Local CI instructions (no badge claimed)

Run the same gates the workspace uses — locally, no remote
required:

```sh
bash scripts/verify.sh        # fmt, check, clippy, test, msrv, lints
bash scripts/test-gates.sh    # negative gate fixtures (standalone)
```

`templates/*/test.sh` takes the absolute `wisp-conformance`
binary path and reproduces the author-side suite offline.
Configuring a CI badge is out of scope for this guide: no
external service has awarded one, and none is implied.

## 9. Authoring tiers and the default loadout

One manifest shape, three supported authoring tiers. The WASM
substrate is experimental; no authoring tier implies sandboxing:

| Tier | What you write | Command |
|------|----------------|---------|
| Skill | `SKILL.md` + scripts, minutes | `wisp skills list/install/run` |
| Script plugin | Manifest-declared tools + one script per tool | `wisp plugin new/dev/add` |
| Cargo plugin | Rust crate compiling to a v0-speaking binary (`[package.metadata.wisp]`) | `wisp plugin package`, `add --cargo/--bundle` |
| WASM (future) | Experimental component substrate; no public authoring flow yet | Not available in v0 |

`wisp plugin <new|dev|trace|package|add|update|list|status|remove|approve-build|enable|disable|loadout>` is the complete local plugin command family. The exact install and approval examples are illustrative leaf syntax; the production command family is what this gate derives. `wisp plugin loadout` prints the first-party bundle with pinned versions. The
member set is named by the shipped manifest alone
(`dist/loadout/default.json`, which `wisp plugin loadout` reads): this guide
deliberately does not restate the list, so a manifest change cannot make the
guide stale. The subprocess members speak the same v0 ABI you use; the library
members are linked into the `wisp` binary and are not replaceable through the protocol. `wisp plugin loadout` also states source, trust, capabilities, and compatibility for each selected member, lists inert members excluded by trust or local-profile selection, and reports deterministic conflicts. A local profile is a bounded JSON file (`WISP_PROFILE_FILE`, or `loadout.json` beside the user config) whose `members` and `plugins` fields select composition without granting trust; `wisp plugin loadout preview <file>` shows the change without writing or spawning, and `wisp plugin loadout activate <file>` validates all conflicts and trust gaps before an exclusive-temp, atomic `0600` replace. An invalid update leaves the active profile and catalog intact, and existing journals still replay. Your tools run
under the host's policy seam (§1 layer 3): Allow/Ask/Deny per tool, with headless callers denying Ask
instead of prompting. The host safety posture (YOLO default, the
shell gate, project trust, and the absence of shipped sandboxing)
is stated in `docs/design/safety-yolo-v0.md`; your plugin inherits
the user's ambient authority, so say what your tools do plainly.
