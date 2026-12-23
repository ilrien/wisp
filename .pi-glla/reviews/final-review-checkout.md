# Final review — clean-checkout attestation

Independent re-verification. All git via `G=/run/current-system/sw/bin/git`
(nix git-2.51.2, not a PATH shim). READ-ONLY: no commit/add/checkout/reset/
stash/clean. Only `worktree add`/`remove` used; `/tmp/rv2` confirmed gone.

HEAD start: `e6c4b8fe29277a1d3ce6b9cca4dffce7427526af`
HEAD end:   `e6c4b8fe29277a1d3ce6b9cca4dffce7427526af` (unchanged)

## ITEM 1 — A CLEAN CHECKOUT BUILDS: **PASS**

`"$G" worktree add /tmp/rv2 HEAD` -> exit 0. `ls dist/` -> loadout/ runners/
README.md notices.sh package-plugin.sh package.sh site.sh smoke.sh soak-8h.sh.
`ls dist/loadout/` -> README.md default.json.

Vendor integrity (python3, sha256 vs every `.cargo-checksum.json` entry):
`pkgs=200 files=17310 mismatches=0`

`env | grep -Ei '^(RUST|CARGO)'` -> `(no RUST*/CARGO* env set)`. No
RUST_TEST_THREADS, no env override of any kind.

```
timeout 900 cargo check -p wisp-cli --offline                 EXIT=0
    Finished `dev` profile [unoptimized + debuginfo] target(s) in 1m 49s
timeout 900 cargo test -p wisp-m0 --test loadout_gate --offline EXIT=0
    running 6 tests ... test result: ok. 6 passed; 0 failed; 0 ignored
```

Symlink audit: `find . -type l | wc -l` = **0**; 0 targets referenced the main
tree. So this was a genuine fresh checkout, not shadowed by links.
`"$G" worktree remove --force /tmp/rv2` -> exit 0; `ls -d /tmp/rv2` -> gone;
`worktree list` shows only the main tree. **Cleanup done.**

Skeptical note: this is the repeatedly-failing item and it genuinely passes.
Build was fully offline against the committed vendor tree, and the previously
stripped inputs are all present in the fresh checkout.

## ITEM 2 — NOTHING STAGED OR MISSING: **PASS**

`"$G" status --porcelain=v2` -> **no output at all** (0 bytes), exit 0. No
staged, unstaged, or untracked entries.

`"$G" ls-files --error-unmatch` -> all tracked in HEAD: `dist/package.sh`,
`dist/site.sh`, `dist/loadout/default.json`, `vendor/cc/src/target/llvm.rs`,
`vendor/typenum/src/gen/consts.rs` (5/5 TRACKED).

## ITEM 3 — LEDGER ATTRIBUTION: **PASS**

`bash scripts/check-ledger-attribution.sh; echo exit=$?` -> **exit=0**:
```
FIX entries checked: 67
DECIDED entries: 10
unchecked entries: 15
original entries preserved: 29/31 verbatim, 2 authorized amendment(s)
entries citing unchanged annotated context: 4
  L42: P1: fullscreen TUI discarded mouse-wheel events (crates/wisp-tui/src/term.rs)
  L73: MEDIUM: frontend catch-up drops recovery-gap notices (crates/wisp-frontend/src/headless.rs)
  L86: MEDIUM: documented build approval has no public CLI action (crates/wisp-install/src/lib.rs, docs/community/plugin-guide.md)
  L87: MEDIUM: the mandatory production unwrap policy is not enabled (scripts/test-gates.sh, tests/fixtures/quality/clippy.rs)
PASS: every checked FIX entry cites a commit that changed a cited file
PASS: no original ledger entry was removed
```

Commit spot-checks (citations match reality):
* `6e524679` "track the dist/ release scripts and loadout inputs" — changes
  `dist/package.sh`, `dist/site.sh`, `dist/loadout/default.json` + 12 more.
* `a166e071` "restore the dist/ release scripts and loadout inputs dropped by
  auto-sync" — same `dist/` path set.
* `b67a3115` "restore vendored sources stripped by the auto-sync daemon" —
  includes `vendor/cc/src/target/llvm.rs` + `vendor/object/**`,
  `vendor/rustversion/build/**`.

Real diff lines, `534737e5 -- crates/wisp-test-support/src/binaries.rs`
("make gate tests self-heal missing workspace binaries", new file, +130):
```
+//! Resolution of sibling workspace binaries for integration tests.
+const WORKSPACE_BIN_PACKAGES: [&str; 4] = ["wisp-cli", "wisp-fs", "wisp-bash", "wisp-git"];
+const LOADOUT_MEMBER_BINS: [&str; 3] = ["wisp-fs", "wisp-bash", "wisp-git"];
```

Real diff lines, `9e0881f1 -- crates/wisp-cli/src/web.rs` ("fix the web replay
cursor panic and two survey findings"):
```
+                Err(eve_core::SequenceError::Reserved) => None,
+                Err(error) => {
+                    return Err(ServiceError::new("invalid-request", error.to_string()))
-            .replay(after.map(|sequence| {
-                eve_core::Sequence::new(sequence).expect("web sequence is bounded")
```

The 4 "unchanged annotated context" lines are informational; the script's two
terminal verdict lines are both PASS.

## ITEM 4 — GATE REPRODUCIBILITY: **UNVERIFIED (half-attested)**

**Run 1 — PASS.** `timeout --kill-after=5s 900s bash scripts/verify.sh 2>&1 |
grep -E '^(PASS|FAIL)'`; `PIPESTATUS[0]=0`, no env override, 284s wall:
```
PASS fmt
PASS check
PASS clippy
PASS test
PASS msrv
```
(`verify.sh` is read-only: `cargo fmt --check`, check, clippy, test, `+msrv check`.)

**Run 2 — NOT RUN.** Mid-run steering directed me to stop launching long
commands and report within 2 minutes.

**`bash scripts/test-gates.sh` — NOT RUN.** Not reached.

The task required *both* runs to pass. I observed one pass; I cannot attest the
second. Reported UNVERIFIED rather than assumed.

## ITEM 5 — SURVEY INSPECTABLE: **PASS**

All four exist, non-trivial: `survey-core.md` 7048B/114L, `survey-plugin.md`
5653B/92L, `survey-surface.md` 5987B/94L, `survey-quality.md` 5521B/92L.

`grep -h '^### \[' .pi-glla/reviews/survey-*.md | wc -l` = **19**. Per-file
counts match the reconciliation table exactly: core 5, plugin 5, surface 7,
quality 2 (= 19).

`.pi-glla/audit-loop/survey-reconciliation.md` (3361B) lists all 19 candidates
in a disposition table: 4 FIXED (`9e0881f1`) + 15 OPEN. Its "**15 findings are
open**" matches `grep -c '^- \[ \]' .pi-glla/audit-loop/findings.md` = **15**.
**No unaccounted candidate.** The 15 open items are honestly described as new
findings recorded but not closed, not claimed as fixed.

## ITEM 6 — TUI RETIREMENT HONESTY: **PASS**

`ls crates | grep -c wisp-tui` -> **0**; `grep -c wisp-tui Cargo.toml` -> **0**.
No `wisp-tui` crate dir, no manifest reference.

The 10 DECIDED entries are honest; the 8 TUI-surface entries each say the
finding is "an obsolete-surface disposition ... rather than a code fix" or
"not a current code fix":
* L67: "...the user selected TUI retirement, so this TUI-only finding is an obsolete-surface disposition rather than a code fix"
* L70: "...this TUI-only finding is an obsolete-surface disposition after the user selected TUI retirement, not a current code fix"
* L88: "...entry 4 is this retirement-disposition record and entry 5 covers the supported web/headless surface only — no TUI remediation remains claimed or outstanding"

None claims post-retirement TUI behavior was fixed or tested. L89 candidly
discloses that frozen goal-plan titles retain pre-decision wording and why the
edit does not persist.

---

VERDICT: PASS

BLOCKERS:
- **Unverified — incomplete attestation, NOT a defect:** ITEM 4's second
  `verify.sh` run and `bash scripts/test-gates.sh` were NOT executed, per a
  mid-run steering directive to stop long commands. Run 1 passed (5/5 gates,
  exit 0). To finish ITEM 4, run `timeout --kill-after=5s 900s bash
  scripts/verify.sh 2>&1 | grep -E '^(PASS|FAIL)'` (twice) and
  `timeout --kill-after=5s 300s bash scripts/test-gates.sh 2>&1 | tail -3`.
  **Treat this PASS as covering ITEMS 1, 2, 3, 5, 6 only.**
- **Residual risk (low):** the attribution script self-reports "unchecked
  entries: 15" and 4 FIX entries "citing unchanged annotated context".
  Attribution is machine-checked only for the 67 checked FIX entries.
- **Residual risk (informational):** 2 ledger entries are "authorized
  amendment(s)" not preserved verbatim (29/31). Disclosed by the script; I did
  not read the amendments to confirm they are benign.
- No substantive blockers: every check actually run passed.
