# Code Context

Read-only audit of the R4 evals corpus gate, R5 license gate, and the
build/release scripts. Findings only; strongest first.

### [BLOCKER] [FIX] ledger attribution gate verifies nothing when every cited path is a root-level dotfile or extensionless file
- Location: scripts/check-ledger-attribution.sh:55-59, 85-87; .pi-glla/audit-loop/findings.md (`.gitattributes:3,8` entry, `.gitignore:52` entry, `.gitignore:137,139` entry)
- Evidence:
```python
for part in refs.split(","):
    path = part.strip().rsplit(":", 1)[0]  # drop the line range
    if "/" in path or path.endswith(".toml"):
        files.add(path)
...
missing = files - touched
if not missing:
    continue
```
- Why it matters: `files` is empty for any entry whose cited paths are root dotfiles (`.gitattributes`, `.gitignore`) or extensionless files, because the filter requires a `/` or a `.toml` suffix. `missing` is then empty and the entry `continue`s with exit 0 — it only proves the cited commit hash exists. Three of the repo's BLOCKER dispositions (host clean filter rewriting vendored blobs, `dist/` un-ignoring, bare `build/`+`gen/` patterns) are verified by nothing; a bookkeeping commit carrying those hashes passes.
- Suggested change: keep any cited path that looks like a path (has a `/`, a `.`, or a known root-filename extension) and fail when the filtered set is empty for an entry that cites files.

### [BLOCKER] [FIX] ledger gate prints PASS when its regex matches zero entries and when the preservation check is skipped
- Location: scripts/check-ledger-attribution.sh:37, 49-52, 102, 130-131, 165
- Evidence:
```python
m = pat.match(line)
if not m:
    continue
...
if base.returncode != 0:
    print(f"note: base ledger {BASE} unavailable; skipping preservation check")
...
print("PASS: no original ledger entry was removed")
```
- Why it matters: `checked` is printed but never asserted, so a reworded ledger whose lines no longer match `^- \[x\] FIX: (.*?)\(([^)]*)\) — (.*)$` verifies zero entries and still prints `PASS: every checked FIX entry cites a commit that changed a cited file`. Separately, when base commit `d70943c7` is absent (shallow clone, history rewrite, `git gc`), the preservation check is skipped and line 165 still prints PASS for it. Neither gate is wired into `scripts/verify.sh` or `.github/workflows/quality.yml`, so the only evidence is manual output.
- Suggested change: fail when `checked == 0`, and print a distinct `SKIPPED` line (not PASS) — or fail — when the base ledger cannot be read.

### [MEDIUM] [FIX] the corpus gate's non-vacuity floor is an aggregate admit count, so the only denial fixture can be deleted silently
- Location: crates/wisp-eval/tests/corpus.rs:48-55; crates/wisp-eval/fixtures/openai-denial.eval
- Evidence:
```rust
    // Non-vacuous: the corpus pins admission, denial, and multi-call order.
    let admits: usize = fixtures
        .iter()
        .flat_map(|fixture| fixture.expect.iter())
        .filter(|event| matches!(event, eve_eval::ExpectEvent::Admit(_)))
        .count();
    assert!(admits >= 4, "corpus must pin admissions, got {admits}");
```
- Why it matters: the four committed fixtures contribute 1, 2, 0, and 2 admits (the denial fixture calls `nope`, which is not in the catalog, so denials journal nothing per the crate's own contract). Deleting `openai-denial.eval` leaves 5 admits, the assert passes, and the corpus stops pinning the gate-denial path entirely while still reporting green. Nothing asserts a per-fixture or per-category minimum, and nothing asserts the fixtures are git-tracked (the exact class of failure already recorded for `dist/`).
- Suggested change: assert an exact fixture count and that at least one fixture has `Counts { denied: n }` with `n > 0`, and verify the four fixture paths with `git ls-files` (or a checked-in expected-name list).

### [MEDIUM] [FIX] `wisp eval run` silently drops unreadable directory entries, so a gate can report green over a smaller corpus
- Location: crates/wisp-cli/src/main.rs:1519-1522 (contrast crates/wisp-eval/tests/corpus.rs:34-37)
- Evidence:
```rust
    let mut paths: Vec<std::path::PathBuf> = std::fs::read_dir(dir)
        .unwrap_or_else(|error| { ... std::process::exit(1); })
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
```
- Why it matters: `filter_map(...ok())` turns a per-entry read error into an absent fixture, so `wisp eval run <corpus>` prints `3 passed, 0 failed (3 fixtures)` and exits 0 with one fixture never executed. The crate-level corpus test uses `.expect("corpus entry")` for the same read, so the shipped CLI is the weaker of the two paths — a fail-open where the library gate fails closed.
- Suggested change: `map(|entry| entry.unwrap_or_else(|e| { eprintln!(...); std::process::exit(1) }))`, matching the corpus test.

### [MEDIUM] [FIX] the license gate enumerates `crates/` from the filesystem instead of the workspace `members` list, and never checks LICENSE content
- Location: crates/wisp-m0/tests/license_gate.rs:44-47, 55-64, 85-89
- Evidence:
```rust
    assert!(
        root.join("LICENSE").is_file(),
        "root LICENSE file is the license of record"
    );
...
    for dir in entries {
        let manifest = dir.join("Cargo.toml");
        if !manifest.is_file() { continue; }
```
- Why it matters: the gate claims "every member crate inherits it" but derives coverage from `read_dir(crates)`, so a workspace member added outside `crates/` (a new `members` path, a nested workspace root) is never license-checked, and `checked >= 30` is a floor against a 35-crate tree so removals stay green. `LICENSE` is verified by existence only: replacing the file's 662 lines of AGPLv3 text with any other license leaves the gate passing, which is the one thing the gate is named for.
- Suggested change: parse `members` (plus `exclude`) from the root manifest and assert that the set of checked manifests equals it, and assert the LICENSE file's first lines identify the GNU Affero General Public License v3.

### [MEDIUM] [FIX] `dist/package.sh` aborts opaquely at the artifact count, making its documented fail-closed message unreachable for the zero-artifact case
- Location: dist/package.sh:42-44; dist/package.sh:33-36 (comment); crates/wisp-cli/tests/package.rs:118-125
- Evidence:
```bash
WASM_LIST="$(find "$ROOT/target/$BINDIR/build" -name wisp-guest-fixture.wasm | LC_ALL=C sort)"
WASM_COUNT="$(printf '%s\n' "$WASM_LIST" | grep -c .)"
[[ "$WASM_COUNT" -eq 1 ]] || { echo "package.sh: expected exactly one current wisp-guest-fixture.wasm, found $WASM_COUNT" >&2; exit 1; }
```
- Why it matters: verified by running the same construct under `set -euo pipefail`: with an empty list `grep -c .` exits 1, the assignment inherits that status, and the script dies at line 43 with no message before reaching the diagnostic. The only coverage, `stale_wasm_artifact_fails_closed`, asserts merely `!status.success()`, so a missing guest artifact (wrong profile dir, guest build skipped) is indistinguishable from the intended ambiguity refusal.
- Suggested change: `WASM_COUNT="$(printf '%s\n' "$WASM_LIST" | grep -c . || true)"`, and tighten the test to assert the message text for both the 0 and 2 artifact cases.

### [LOW] [FIX] the deny-warnings clippy bar never covers `examples/`, and R4 added the workspace's first eval recorder there
- Location: scripts/verify.sh:38; scripts/clippy-build-scripts.sh:27; crates/wisp-eval/examples/record_corpus.rs
- Evidence:
```bash
clippy) run clippy cargo clippy --workspace --lib --bins --locked --offline -- -D warnings && run clippy-build-scripts bash scripts/clippy-build-scripts.sh ;;
...
done < <(find . -name build.rs -not -path './target/*' -not -path './vendor/*' ...)
```
- Why it matters: `--lib --bins` plus a `build.rs`-only sweep is the same class of omission the ledger already fixed for custom-build targets; `record_corpus.rs` is the tool that regenerates the committed regression baseline, so a `unwrap` or a swallowed error there ships unnoticed.
- Suggested change: extend the wrapper sweep to touch `examples/*` targets as well (or add `--examples` to a second clippy pass).

### [LOW] [FIX] `smoke.sh` notices coverage passes vacuously when `vendor/` is absent or empty
- Location: dist/smoke.sh:48-53
- Evidence:
```bash
vendored="$(ls -d "$ROOT"/vendor/*/ | wc -l)"
covered="$(grep -c -E '^[a-z0-9_-]+ +[0-9]' "$work/THIRD-PARTY-NOTICES" || true)"
[[ "$covered" -ge "$vendored" ]] || { ... }
```
- Why it matters: the pipeline status is `wc`'s, so a missing or empty `vendor/` yields `vendored=0` and the `covered >= vendored` check is trivially true — the same "input directory that is not shipped" vacuity the AGENTS.md warnings describe, on the path that is supposed to prove third-party license coverage.
- Suggested change: fail closed when `[[ ! -d "$ROOT/vendor" ]]` or the glob is unmatched before computing the comparison.

### [LOW] [FIX] the starter test wrappers' documented default path only resolves from the in-repo location
- Location: templates/plugin-rust/test.sh:10-15, templates/plugin-typescript/test.sh:10-15; templates/plugin-rust/README.md ("Test script" section); templates/plugin-typescript/README.md ("Test script" section)
- Evidence:
```bash
cd -- "$(dirname -- "${BASH_SOURCE[0]}")"
conf=${1:-"$PWD/../../target/debug/wisp-conformance"}
if [[ $conf != /* ]]; then
```
- Why it matters: after the `cd`, `$PWD/../../target` is correct only for `<repo>/templates/plugin-<lang>`; the README describes the default as "relative to a checkout next to the Wisp repo", which for a sibling `<parent>/plugin-rust` resolves to `<parent-of-repo>/target/debug/...`. A starter copied anywhere else dies at line 18 with a bare `No such file or directory` from `wisp-conformance` instead of the script's own usage text. The absolute-path guard itself matches its documented usage line, so this is wording/coverage only.
- Suggested change: state the in-repo default explicitly and probe the resolved path, exiting 2 with the usage line when it does not exist.

### [DECIDE] the annotation escape hatch lets one touched file carry an unverified claim for the rest
- Location: scripts/check-ledger-attribution.sh:89-94
- Evidence:
```python
    if missing != files and any(
        marker in disposition for marker in context_markers
    ):
```
- Why it matters: the markers (`"fix site"`, `"standing proof"`, `"unchanged"`) are matched anywhere in the disposition, so as long as one cited file was touched by any cited commit, every other cited file is excused on the strength of one word. Side A: that is what lets entries legitimately cite unchanged surrounding context. Side B: the gate then cannot distinguish an honest annotation from a blanket one, and the word is free to add. The cost of tightening is re-annotating the four current exceptions; the cost of leaving it is that the gate's strongest claim ("the fix landed where the finding says") is advisory for every multi-file entry.
- Suggested change: keep the escape hatch but require the annotation to name each excused file (a per-file "path — fix site" list) so a blanket word stops working.

## Architecture

- `crates/wisp-eval/src/lib.rs` owns the fixture envelope (magic `EVEEVL01`, version 1, 64 KiB cap, per-section element bounds so a corrupt count cannot drive a huge allocation). `run_suite` writes each fixture into its own `dir/f-<i>` subdir and returns a keyed verdict; `run_fixture` compares observed vs expected element-by-element and returns the first divergence. `observe` derives the expectation from the real journal replay plus the `RunReport` counts, so the baseline is loop-produced, not hand-written.
- The corpus gate (`crates/wisp-eval/tests/corpus.rs`) reads `CARGO_MANIFEST_DIR/fixtures`, sorts, loads every `*.eval`, and replays through `run_suite`. The CLI (`wisp eval run <dir>`, `crates/wisp-cli/src/main.rs:1510-1580`) is a second, independent driver of the same suite; `CommandId::Eval` is `CommandSurface::Argv`, so the session/web dispatcher routes it to the "not available in an interactive session" arm (`crates/wisp-cli/src/session.rs:3381`).
- The license gate (`crates/wisp-m0/tests/license_gate.rs`) is a hand-rolled TOML scanner over `crates/*/Cargo.toml`, checking `[workspace.package] license`, the nested guest-fixture workspace, and each member's `[package] license` (either `license.workspace = true` or the literal), plus a `checked >= 30` floor.
- `scripts/verify.sh` is the only wired gate (fmt/check/clippy/test/msrv, each `--locked --offline` under a bounded `timeout`); `scripts/test-gates.sh` proves each gate can fail; `scripts/check-ledger-attribution.sh` is manual-only. `dist/package.sh` → `dist/notices.sh` → `dist/smoke.sh` is the release path, all cwd-anchored on `BASH_SOURCE`, all `--locked --offline`, and profile-mapped `dev|release` → `debug|release` correctly.

## Residual risks

- I did not execute `cargo`, `dist/*.sh`, or the ledger script; the `set -e`/`grep -c` abort was proven by replaying the same construct in a throwaway `bash -c`, not by running `package.sh`.
- Binary `.eval` fixture contents were not decoded; the admit arithmetic (1/2/0/2) is derived from `record_corpus.rs` scripts and the crate's documented "denials journal nothing" contract, not from decoding the images.
- The 35th `crates/` directory reconciled against the root `members` + `exclude` lists with no discrepancy, so no orphaned crate is silently unchecked today; the finding is about the derivation method, not a present gap.

## Start Here

`scripts/check-ledger-attribution.sh:55-59` — the path filter that empties the file set, which is what makes three BLOCKER dispositions verify nothing. Read lines 37, 49-52, 85-87, 130-131, and 165 together; the same file also has the zero-match and skipped-check PASS holes.

## BLOCKERS

Could not inspect: `docs/design/evals-v0.md` and `docs/roadmap.md` (R4/R5 hunks) for doc-vs-code claims about eval scoring and the license declaration — not read within the tool budget; `.pi-glla/reviews/*` were skipped deliberately. Everything else in the assigned scope was read.
