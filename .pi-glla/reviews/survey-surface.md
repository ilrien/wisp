## Findings (7)
### [BLOCKER] [FIX] Web workbench panics on its own first replay request
- Location: crates/wisp-web/src/lib.rs:508,511; crates/wisp-cli/src/web.rs:121-124
- Evidence:
```javascript
const e=await req('/api/v1/events?session='+encodeURIComponent(s)+'&after=0');
loadState();
```
```rust
.replay(after.map(|sequence| { eve_core::Sequence::new(sequence).expect("web sequence is bounded") }))
```
- Why it matters: `after=0` is always requested, but zero is the reserved invalid `Sequence`; the `expect` panics instead of returning an HTTP error.
- Suggested change: map zero to `None` or reject it as 400, and remove panic-on-input.

### [HIGH] [FIX] Plugin package paths interpolate manifest name/version
- Location: crates/wisp-cli/src/plugin.rs:421-425,539-540,594-598
- Evidence:
```rust
let stage = out_dir.join(format!("stage-{}-{}", spec.name, std::process::id()));
let bundle_name = format!("{}-{}-{}.tar.gz", spec.name, spec.version, triple);
let bundle = out_dir.join(&bundle_name);
out_dir.join(format!("{bundle_name}.sha256"))
```
- Why it matters: unlike `triple`, `spec.name`/`spec.version` are not component-validated; slash or `..` components can escape `out_dir` and overwrite unintended paths.
- Suggested change: validate both fields as single normal filename components before any path construction, or use opaque names.

### [HIGH] [FIX] Web prompt endpoint reports queued success after failed work
- Location: crates/wisp-cli/src/web.rs:154-164; crates/wisp-cli/src/session.rs:1020-1026,2064-2069
- Evidence:
```rust
session.submit_web(text);
Ok(Self::receipt(&session, "queued"))
```
```rust
pub(crate) fn submit_web(&mut self, text: &str) { ... self.submit(text, &mut draw); }
```
- Why it matters: `submit_web` returns no result, so journal refusals, provider failures, and invalid work can still become HTTP 202/`accepted:true`.
- Suggested change: return a typed submission result and map failures to an explicit error/non-success receipt.

### [MEDIUM] [FIX] Single-threaded web server has no request deadline
- Location: crates/wisp-web/src/lib.rs:140-144,192-197
- Evidence:
```rust
for stream in listener.incoming() { let Ok(stream) = stream else { continue }; let _ = handle_connection(stream, &self.service); }
```
```rust
reader.read_line(&mut request_line).map_err(|error| error.to_string())?;
```
- Why it matters: a local client can hold one incomplete connection forever and block every later workbench request.
- Suggested change: set bounded stream deadlines and/or handle connections concurrently while serializing session access.

### [MEDIUM] [FIX] `wisp plugin dev` omits `--locked`
- Location: crates/wisp-cli/src/plugin.rs:116-122
- Evidence:
```rust
Command::new("cargo").arg("build").arg("--offline").current_dir(dir)
```
- Why it matters: the documented offline authoring build can update the plugin lockfile, making it non-reproducible and contrary to the workspace locked-build policy.
- Suggested change: add `.arg("--locked")`.

### [MEDIUM] [FIX] WASM package selection is not tied to the current build
- Location: dist/package.sh:32-35,63
- Evidence:
```bash
cargo build --locked --offline -p wisp-plugin-wasm ${PROFILE:+--profile "$PROFILE"} --manifest-path "$ROOT/Cargo.toml"
WASM="$(find "$ROOT/target/$BINDIR/build" -name wisp-guest-fixture.wasm | LC_ALL=C sort | head -1)"
cp "$WASM" "$stage/wasm/wisp-guest-fixture.wasm"
```
- Why it matters: multiple/stale build outputs are reduced to the first sorted match with no current-build provenance check.
- Suggested change: use the exact build-script output path or verify a unique current artifact.

### [LOW] [FIX] Primary usage still advertises retired `chat`
- Location: crates/wisp-cli/src/main.rs:13-14,47-48,82-88
- Evidence:
```rust
eprintln!("usage: wisp [chat [session-root]]");
eprintln!("With no subcommand, wisp starts the local web workbench.");
eprintln!("wisp chat is retired; use `wisp web` ...");
```
- Why it matters: usage tells users to invoke a command that always exits as retired, while the actual no-argument surface is `web`.
- Suggested change: advertise `web` and remove `chat` from primary usage, or label it only as a retired compatibility alias.

## Checked and found clean
- `dist/package.sh:7-8,26-33` resolves its workspace root and uses locked/offline Cargo builds; `dist/smoke.sh:8-9,58` does likewise.
- `crates/wisp-cli/src/plugin.rs:533-537` validates target triples as safe filename components.
- `crates/wisp-web/src/lib.rs:131-134,192-238` binds only `127.0.0.1` and bounds request lines/bodies; `387-391` escapes JSON controls.
- `crates/wisp-cli/src/loadout.rs:260-288` rejects path syntax in loadout binary names and checks executable absolute resolution.
- `crates/wisp-cli/src/session.rs:1997-2000` describes a transport-neutral shared input seam; no live TUI dependency/import was found in the scoped files.

## BLOCKERS
No hard blocker. Read-only recon was partial: no tests/builds were run and not every branch of the 6K-line session implementation was exhaustively traced. The pre-existing ledger modification was not changed.

```acceptance-report
{"criteriaSatisfied":[{"id":"criterion-1","status":"satisfied","evidence":"Seven path/line-backed findings and residual scope limits are reported."}],"changedFiles":["/home/dev/Dev/wisp/.pi-glla/reviews/survey-surface.md"],"testsAddedOrUpdated":[],"commandsRun":[{"command":"read-only find/grep/read/nl inspection","result":"passed","summary":"Source evidence collected; no build or test command run."}],"validationOutput":["Quoted evidence was read from the cited files; ledger was checked first."],"residualRisks":["Runtime behavior was not executed.","Some session branches and auxiliary scripts were not exhaustively traced."],"noStagedFiles":true,"diffSummary":"Added only the requested audit report; no source changes.","reviewFindings":["7 FIX findings; no new DECIDE findings."],"manualNotes":"The existing .pi-glla/audit-loop/findings.md modification was left untouched."}
```