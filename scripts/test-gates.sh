#!/usr/bin/env bash
# Standalone gate regression harness, deliberately NOT collected by cargo test.
set -euo pipefail
root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
if command -v timeout >/dev/null 2>&1; then timer=timeout; else timer=gtimeout; fi
command -v "$timer" >/dev/null
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT
mkdir -p "$work/scripts" "$work/src"
cp "$root/scripts/verify.sh" "$work/scripts/"
cp "$root/scripts/clippy-build-scripts.sh" "$work/scripts/"
cp "$root/scripts/clippy-deny-warnings.sh" "$work/scripts/"
# The `lints` gate verify.sh runs is a script, not a cargo target, so the
# fixture project needs it too; without this copy the gate fails with 127
# ("No such file or directory") before any negative case runs.
cp "$root/scripts/check-crate-lints.sh" "$work/scripts/"
cp "$root/rust-toolchain.toml" "$work/"
printf '[package]\nname="wisp-gate-fixture"\nversion="0.0.0"\nedition="2021"\nrust-version="1.95"\n' > "$work/Cargo.toml"
printf '#[test]\nfn baseline() {}\n' > "$work/src/lib.rs"
# The clean fixture needs a build script: clippy-build-scripts.sh
# fails closed when it discovers no build.rs, so a fixture without
# one can never pass the clean run it must pass first.
printf 'fn main() {}\n' > "$work/build.rs"
(cd "$work" && "$timer" --kill-after=5s 120s cargo +1.95 generate-lockfile --offline)
# A clean fixture must pass first, so missing tools cannot masquerade as success.
# Unset the override so this also pins the documented default deadline.
# The clean run is a full six-gate pass, so its bound must exceed the sum
# of the per-gate budgets (6 x 600s) for the same reason the outer bound in
# docs/development.md and CI does.
env -u WISP_GATE_TIMEOUT_SECONDS "$timer" --kill-after=5s 5100s bash "$work/scripts/verify.sh" >"$work/clean.log" 2>&1
grep -Fq 'GATE test (deadline 600s + 5s kill grace)' "$work/clean.log" || {
    cat "$work/clean.log"
    echo 'clean fixture did not use the 600-second default test deadline' >&2
    exit 1
}
# Counts every negative case so the summary line below is derived, not typed.
negatives=0
expect_failure() {
    local gate=$1 expected=$2 marker=$3 status=0
    "$timer" --kill-after=5s 130s bash "$work/scripts/verify.sh" "$gate" > "$work/result.log" 2>&1 || status=$?
    if [[ $status != "$expected" ]] || ! grep -Fq "$marker" "$work/result.log"; then
        cat "$work/result.log"
        echo "Unexpected $gate result: got $status expected $expected ($marker)" >&2
        exit 1
    fi
    negatives=$((negatives + 1))
    echo "PASS negative $gate: status=$status marker=$marker"
}
for gate in fmt check clippy test; do
    cp "$root/tests/fixtures/quality/$gate.rs" "$work/src/lib.rs"
    case "$gate" in
        fmt) expect_failure fmt 1 'FAIL fmt status=1' ;;
        check) expect_failure check 101 WISP_EXPECTED_COMPILE_FAILURE ;;
        clippy) expect_failure clippy 101 clippy::unwrap_used ;;
        test) expect_failure test 101 WISP_EXPECTED_TEST_FAILURE ;;
    esac
done
# The build-script lint trips on the fixture package's own
# build.rs while the library stays clean, proving the custom-build
# target is covered. The failure flows through the same
# cargo/clippy pipeline as the lib case, so the marker matches.
printf '#[test]\nfn baseline() {}\n' > "$work/src/lib.rs"
cp "$root/tests/fixtures/quality/clippy-build.rs" "$work/build.rs"
expect_failure clippy 101 clippy::unwrap_used
rm "$work/build.rs"
cp "$root/tests/fixtures/quality/timeout.rs" "$work/src/lib.rs"
# Precompile so the short deadline measures the parked test, not compilation.
(cd "$work" && "$timer" --kill-after=5s 120s cargo test --no-run --locked --offline)
WISP_GATE_TIMEOUT_SECONDS=2 expect_failure test 124 'FAIL test status=124'
WISP_GATE_TIMEOUT_SECONDS=0 expect_failure check 2 'must be an integer'
cp "$root/tests/fixtures/quality/check.rs" "$work/src/lib.rs"
expect_failure all 101 WISP_EXPECTED_COMPILE_FAILURE
if grep -q 'GATE clippy\|GATE test\|GATE msrv' "$work/result.log"; then
    echo 'FAIL: all did not stop at the first failing gate' >&2
    exit 1
fi
# The `lints` gate must fail closed when a member stops carrying a
# workspace lint level. It is the one gate whose failure mode is a
# silent loss of coverage: a script that always printed PASS would
# still be reported as a passing harness, because the clean run
# passes either way. The fixture is its own workspace, because the
# gate reads the tree it is copied into.
lints_fixture="$work/lints-fixture"
mkdir -p "$lints_fixture/scripts" "$lints_fixture/crates/good" "$lints_fixture/crates/bad"
cp "$root/scripts/check-crate-lints.sh" "$lints_fixture/scripts/"
cat > "$lints_fixture/Cargo.toml" <<'FIXTURE_EOF'
[workspace]
members = ["crates/good", "crates/bad"]
resolver = "2"

[workspace.lints.rust]
unsafe_code = "forbid"
FIXTURE_EOF
printf '[package]\nname="good"\nversion="0.0.0"\nedition="2021"\n\n[lints]\nworkspace = true\n' \
    > "$lints_fixture/crates/good/Cargo.toml"
printf '[package]\nname="bad"\nversion="0.0.0"\nedition="2021"\n\n[lints.rust]\nmissing_debug_implementations = "warn"\n' \
    > "$lints_fixture/crates/bad/Cargo.toml"
status=0
(cd "$lints_fixture" && "$timer" --kill-after=5s 130s bash scripts/check-crate-lints.sh) \
    > "$work/lints.log" 2>&1 || status=$?
if [[ $status != 1 ]] || ! grep -Fq 'drops workspace lint(s) unsafe_code' "$work/lints.log"; then
    cat "$work/lints.log"
    echo "Unexpected lints gate result: got $status expected 1 (drops workspace lint(s) unsafe_code)" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo 'PASS negative lints: a member that drops a workspace lint level is refused'
# The ledger attribution gate must fail closed on the two ways it used to
# print PASS while verifying nothing: a ledger whose entries no longer match
# the pattern, and a citation whose only path is a root-level file. The second
# probe cites `.gitignore` against a commit that never touched it; before the
# fix the separator-only filter dropped that path, the file set came out empty,
# and the entry passed.
# History-aware skip: the takeover dropped pre-takeover history at the fresh
# root commit, so the pre-takeover commits these probes cite no longer resolve
# on a fresh clone. When they are absent the probes cannot run meaningfully
# and are skipped with one explicit line; no PASS is claimed for them.
PRETAKEOVER_BASE=d70943c7
if git cat-file -e "$PRETAKEOVER_BASE^{commit}" 2>/dev/null; then
ledger_expect_failure() {
    local fixture=$1 marker=$2 status=0
    "$timer" --kill-after=5s 130s bash "$root/scripts/check-ledger-attribution.sh" \
        "$fixture" > "$work/ledger.log" 2>&1 || status=$?
    if [[ $status != 1 ]] || ! grep -Fq "$marker" "$work/ledger.log"; then
        cat "$work/ledger.log"
        echo "Unexpected ledger gate result: got $status expected 1 ($marker)" >&2
        exit 1
    fi
    negatives=$((negatives + 1))
    echo "PASS negative ledger gate: status=$status marker=$marker"
}
printf '# findings\n\nno entries here\n' > "$work/empty-ledger.md"
ledger_expect_failure "$work/empty-ledger.md" "no '- [x] FIX:' entry matched"
printf -- '- [x] FIX: MEDIUM: root dotfile probe (.gitignore:52) — fixed in a8681d7f\n' \
    > "$work/dotfile-ledger.md"
ledger_expect_failure "$work/dotfile-ledger.md" 'not changed by any cited commit: .gitignore'
# A checked box the gate cannot parse is a claim it never examined. Failing
# closed only when zero entries matched let one mis-formatted line drop out of
# the count silently and the PASS line verified nothing about it: 163 checked
# FIX lines existed and 162 were checked. The second fixture line below is that
# shape -- severity in parentheses, no separator, no commit -- so the regex
# skips it while the first line still matches, and a gate that only fails on
# zero matches would print PASS while verifying nothing about the entry.
printf -- '- [x] FIX: MEDIUM: well-formed probe (%s) — fixed in 7e4f67ae\n' \
    '- [x] FIX: MEDIUM (premise corrected by implementation): unparsable probe (%s)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" \
    > "$work/unparsable-fix-line-ledger.md"
ledger_expect_failure "$work/unparsable-fix-line-ledger.md" \
    'checked FIX line(s) do not match the attribution pattern'
# A context annotation must name the file it excuses. The marker used to be
# one free-floating word, so a fix that landed in one cited file carried every
# other cited file with it; these three fixtures pin the per-file rule from
# both sides -- a bare word is refused, an annotation for a file the commit
# did change is refused, and a per-file annotation is accepted.
printf -- '- [x] FIX: MEDIUM: bare marker probe (%s,%s) — fixed in 7e4f67ae (the web side is unchanged context)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" \
    > "$work/bare-marker-ledger.md"
ledger_expect_failure "$work/bare-marker-ledger.md" \
    'not changed by any cited commit and not annotated per file: crates/cli/src/queue.rs'
printf -- '- [x] FIX: MEDIUM: redundant annotation probe (%s,%s) — fixed in 7e4f67ae (unchanged: %s)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" "crates/cli/src/main.rs" \
    > "$work/redundant-annotation-ledger.md"
ledger_expect_failure "$work/redundant-annotation-ledger.md" \
    'annotates file(s) a cited commit changed: crates/cli/src/main.rs'
printf -- '- [x] FIX: MEDIUM: dangling annotation probe (%s) — fixed in 7e4f67ae (unchanged: %s)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" \
    > "$work/dangling-annotation-ledger.md"
ledger_expect_failure "$work/dangling-annotation-ledger.md" \
    'annotates file(s) the entry does not cite: crates/cli/src/queue.rs'
printf -- '- [x] FIX: MEDIUM: unproven fix-site probe (%s,%s) — fixed in 7e4f67ae (fix site: %s)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" "crates/cli/src/queue.rs" \
    > "$work/unproven-site-ledger.md"
ledger_expect_failure "$work/unproven-site-ledger.md" \
    'names a fix site no cited commit changed: crates/cli/src/queue.rs'
# A finding whose fix DELETED the file it names must still be
# attributable. The file is absent from the working tree, so the
# existence test used to drop it from the cited set and the entry
# was checked against nothing: the gate's PASS for it proved
# nothing. The deletion is attributed the way any other change is,
# and a citation of the wrong commit is refused.
printf -- '- [x] FIX: LOW: the tracked root file is referenced by nothing (hard) — fixed in 3d293dcc\n' \
    > "$work/deleted-file-ledger.md"
ledger_expect_failure "$work/deleted-file-ledger.md" \
    'not changed by any cited commit: hard'
ledger_expect_pass() {
    local fixture=$1 label=$2 status=0
    "$timer" --kill-after=5s 130s bash "$root/scripts/check-ledger-attribution.sh" \
        "$fixture" > "$work/ledger.log" 2>&1 || status=$?
    if [[ $status != 0 ]] || ! grep -Fq 'PASS: 1 FIX entries verified' "$work/ledger.log"; then
        cat "$work/ledger.log"
        echo "Unexpected ledger gate result: got $status expected 0 ($label)" >&2
        exit 1
    fi
    echo "PASS ledger gate: $label"
}
# A finding whose fix DELETED the file it names must still be
# attributable. The file is absent from the working tree, so the
# existence test used to drop it from the cited set and the entry
# was checked against nothing: the gate's PASS for it proved
# nothing. The deletion is attributed the way any other change is,
# and a citation of the wrong commit is refused.
printf -- '- [x] FIX: LOW: the tracked root file is referenced by nothing (hard) — fixed in df2554dd\n' \
    > "$work/deleted-file-ledger.md"
ledger_expect_pass "$work/deleted-file-ledger.md" \
    "a deletion is attributed to the commit that deleted it"
printf -- '- [x] FIX: MEDIUM: per-file annotation probe (%s,%s) — fixed in 7e4f67ae (fix site: %s; unchanged: %s)\n' \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" \
    "crates/cli/src/main.rs" "crates/cli/src/queue.rs" \
    > "$work/annotated-ledger.md"
ledger_expect_pass "$work/annotated-ledger.md" "a per-file annotation is accepted"
else
    echo "SKIP ledger-attribution probes: pre-takeover history was dropped at takeover root 0ce28683, so the ledger citations (7e4f67ae, a8681d7f, 3d293dcc, df2554dd, d70943c7) no longer resolve"
fi
# A CI job's `timeout-minutes` is a hard kill that applies whatever the
# steps' own `timeout` values say, so a per-step bound raised above the sum of
# the per-gate budgets does nothing while the job bound stays smaller. Every
# job must therefore declare its bound, and must either declare step bounds or
# carry a written exemption -- a job that quietly dropped its step bounds used
# to skip this check entirely, which is the one case where the invariant stops
# being checked at all. The real workflow must satisfy the invariant, and a
# fixture that violates each clause must fail -- otherwise "the outer deadline
# covers six gates" is a claim no gate can check.
EXEMPTION='deadline-check: no-step-bounds'
deadline_check() {
    python3 - "$EXEMPTION" "$1" <<'PYEOF'
import re, sys
marker, text = sys.argv[1], open(sys.argv[2]).read()
failed = 0
# Only the top-level `jobs:` block holds jobs; everything above it (name, `on`,
# permissions) is a trigger or setting and carries no bounds of its own.
block = re.search(r'^jobs:\n(.*)\Z', text, re.S | re.M)
if not block:
    print('no top-level jobs: block, so no job is bounded at all', file=sys.stderr)
    sys.exit(1)
for m in re.finditer(r'^  ([\w-]+):\n(.*?)(?=^  [\w-]+:\n|\Z)', block.group(1), re.S | re.M):
    job, body = m.group(1), m.group(2)
    # First `timeout-minutes:` in the body is the job-level bound; any later
    # matches are step-level `timeout-minutes:` keys (they appear under the
    # `steps:` list, after the job-level key in the YAML order). The job's
    # own bound has already been captured by `bound` above; the step-level
    # values are a separate kind of per-step bound and must be added to the
    # inline `timeout` harvest so the sum reflects what the runtime actually
    # enforces. A step that carries both an inline `timeout` and a step-level
    # `timeout-minutes:` would be double-counted, but that combination is a
    # config error and summing is the conservative reading: the larger of
    # the two is what the runtime respects, so over-summing keeps the bound
    # above the worst case.
    bound = re.search(r'timeout-minutes:\s*(\d+)', body)
    step_inline = [int(x) for x in re.findall(r'timeout --kill-after=\d+s (\d+)s', body)]
    step_minutes = [int(x) * 60 for x in re.findall(r'timeout-minutes:\s*(\d+)', body)[1:]]
    steps = step_inline + step_minutes
    if not bound:
        print(f"  job {job}: declares no timeout-minutes, so nothing bounds it",
              file=sys.stderr)
        failed += 1
        continue
    if not steps:
        exempt = [ln for ln in body.splitlines() if marker in ln]
        reason = exempt[0].split(marker, 1)[1].strip(' \t-') if len(exempt) == 1 else ''
        if not reason:
            print(f"  job {job}: declares no step bounds and no '{marker} <reason>' "
                  f"exemption, so its job bound is unchecked", file=sys.stderr)
            failed += 1
        continue
    budget, total = int(bound.group(1)) * 60, sum(steps)
    if budget <= total:
        print(f"  job {job}: timeout-minutes={bound.group(1)} is {budget}s, "
              f"not above its {total}s of step bounds", file=sys.stderr)
        failed += 1
sys.exit(1 if failed else 0)
PYEOF
}
status=0
deadline_check "$root/.github/workflows/quality.yml" || status=$?
if [[ $status != 0 ]]; then
    echo 'FAIL: a CI job is not provably bounded; see the reasons above' >&2
    exit 1
fi
echo 'PASS: CI job bounds exceed their step-bound sums, or say why they cannot'
printf 'jobs:\n  probe:\n    timeout-minutes: 20\n    steps:\n      - run: timeout --kill-after=5s 3900s bash scripts/verify.sh\n' \
    > "$work/too-small-job.yml"
status=0
deadline_check "$work/too-small-job.yml" 2> "$work/deadline.log" || status=$?
if [[ $status != 1 ]] || ! grep -Fq 'not above its 3900s of step bounds' "$work/deadline.log"; then
    cat "$work/deadline.log"
    echo "Unexpected deadline result: got $status expected 1" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo 'PASS negative deadline gate: a 20-minute job over a 3900s step is refused'
# Same invariant, different per-step bound shape: a step that declares
# `timeout-minutes: N` (not an inline `timeout`) must count toward the sum
# too. The previous `deadline_check` harvested only inline `timeout`
# commands, so a step with `timeout-minutes: 10` and a 5-minute job bound
# would have been reported as PASS when the runtime would SIGKILL the
# step long before the job bound ever fires. This fixture pins the
# step-level `timeout-minutes:` half of the invariant.
printf 'jobs:\n  probe:\n    timeout-minutes: 5\n    steps:\n      - timeout-minutes: 10\n        run: echo hi\n' \
    > "$work/too-small-step-bound.yml"
status=0
deadline_check "$work/too-small-step-bound.yml" 2> "$work/deadline.log" || status=$?
if [[ $status != 1 ]] || ! grep -Fq 'not above its 600s of step bounds' "$work/deadline.log"; then
    cat "$work/deadline.log"
    echo "Unexpected deadline result: got $status expected 1" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo 'PASS negative deadline gate: a step-level timeout-minutes counts toward the sum'
# The other half of the invariant: a job that declares a bound but no step
# bounds is only allowed to skip the sum check by saying so in writing.
printf 'jobs:\n  probe:\n    timeout-minutes: 20\n    steps:\n      - run: echo hi\n' \
    > "$work/unbounded-steps.yml"
status=0
deadline_check "$work/unbounded-steps.yml" 2> "$work/deadline.log" || status=$?
if [[ $status != 1 ]] || ! grep -Fq "declares no step bounds and no '$EXEMPTION" "$work/deadline.log"; then
    cat "$work/deadline.log"
    echo "Unexpected deadline result: got $status expected 1" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo "PASS negative deadline gate: a job with no step bounds and no exemption is refused"
printf 'jobs:\n  probe:\n    steps:\n      - run: timeout --kill-after=5s 30s echo hi\n' \
    > "$work/unbounded-job.yml"
status=0
deadline_check "$work/unbounded-job.yml" 2> "$work/deadline.log" || status=$?
if [[ $status != 1 ]] || ! grep -Fq 'declares no timeout-minutes' "$work/deadline.log"; then
    cat "$work/deadline.log"
    echo "Unexpected deadline result: got $status expected 1" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo "PASS negative deadline gate: a job with no timeout-minutes is refused"
# The outer bound a caller puts around `scripts/verify.sh` has to exceed
# the sum of the bounded commands the script runs. That sum is the
# script's own to report, so the documented and CI bounds are checked
# against it instead of against a hand-copied number: the check gate grew
# a second bounded command (the test-profile build) and the clippy gate
# grew a second one (the build-script lint), and the documented 3900s
# bound then sat below the real 4800s of deadlines -- a slow-but-passing
# run was SIGKILLed and reported as a failure.
gate_budget=$(bash "$root/scripts/verify.sh" budget)
outer_bound_check() {
    python3 - "$gate_budget" "$@" <<'PYEOF'
import re, sys
budget = int(sys.argv[1])
files = sys.argv[2:]
pattern = re.compile(r'timeout --kill-after=5s\s+(\d+)s\s+bash scripts/verify\.sh')
failed = 0
checked = 0
for path in files:
    try:
        text = open(path).read()
    except OSError as error:
        print(f'{path}: unreadable ({error})', file=sys.stderr)
        failed += 1
        continue
    bounds = [int(match) for match in pattern.findall(text)]
    if not bounds:
        print(f'{path}: declares no outer bound for scripts/verify.sh', file=sys.stderr)
        failed += 1
        continue
    for bound in bounds:
        checked += 1
        if bound <= budget:
            print(
                f'{path}: outer bound {bound}s is not above the {budget}s gate budget',
                file=sys.stderr,
            )
            failed += 1
if failed:
    sys.exit(1)
print(f'{checked} outer bound(s) exceed the {budget}s gate budget')
PYEOF
}
status=0
outer_bound_check \
    "$root/docs/development.md" \
    "$root/docs/design/core-contracts.md" \
    "$root/docs/design/web-retirement.md" \
    "$root/README.md" \
    "$root/dist/runners/OPERATORS.md" \
    "$root/.github/workflows/quality.yml" || status=$?
if [[ $status != 0 ]]; then
    echo 'FAIL: a documented or CI outer bound does not cover the gate budget' >&2
    exit 1
fi
echo "PASS: every documented and CI outer bound exceeds the ${gate_budget}s gate budget"
printf 'timeout --kill-after=5s 600s bash scripts/verify.sh\n' > "$work/too-small-outer-bound.md"
status=0
outer_bound_check "$work/too-small-outer-bound.md" 2> "$work/outer.log" || status=$?
if [[ $status != 1 ]] || ! grep -Fq "is not above the ${gate_budget}s gate budget" "$work/outer.log"; then
    cat "$work/outer.log"
    echo "Unexpected outer-bound result: got $status expected 1" >&2
    exit 1
fi
negatives=$((negatives + 1))
echo 'PASS negative outer-bound gate: a bound below the gate budget is refused'
# Use the real local HTTP fixtures; a renamed or filtered-out case must fail.
(cd "$root" && "$timer" --kill-after=5s 600s cargo test --locked --offline -p cli --test web web_board_ -- --test-threads=1) > "$work/board.log" 2>&1 || {
    cat "$work/board.log"; exit 1;
}
for case_name in denied_call_refuses_review failed_call_refuses_review cancelled_approval_refuses_review_and_resumes_child incomplete_evidence_refuses_review; do
    grep -Fxq "test web_board_${case_name} ... ok" "$work/board.log" || { cat "$work/board.log"; exit 1; }
    echo "PASS negative board: $case_name"
    negatives=$((negatives + 1))
done
# Derived from the counter, so it cannot drift from the cases actually run.
echo "PASS: $negatives negative cases; temporary fixture removed on exit"
