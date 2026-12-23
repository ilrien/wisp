#!/usr/bin/env bash
# Verify that every checked FIX entry in the audit ledger cites at least one
# commit that actually changed the file(s) the finding names.
#
# A disposition is only truthful if every file the finding names was changed
# by a commit it cites. Partial coverage is still a false claim: the fix has to
# land where the finding says it does. Citing a bookkeeping commit
# ("record ...") or a documentation-only commit makes the ledger claim a fix
# that never happened, so this gate fails closed.
#
# Entries may still excuse a cited file as context — unchanged surrounding
# evidence, a pre-existing API, or proof that already stood — but the excuse
# is per file: the disposition writes `<marker>: <path>` for every file it
# does not claim, with "unchanged" or "standing proof" as the marker and
# "fix site" naming where the fix landed. The marker used to be one
# free-floating word, so a fix that landed in a single cited file carried
# every other cited file with it and the gate checked nothing about them.
# Each annotation is itself checked: an excuse may only name a file the
# entry cites and no cited commit changed, a fix site must be a file a cited
# commit did change, and an annotation that is neither is a failure.
#
# The gate fails closed in three more cases, because each one used to print
# PASS while verifying nothing: a ledger whose entries no longer match the
# pattern (zero entries checked), a base ledger that cannot be read (the
# append-only preservation check never ran), and a citation whose only paths
# are root-level files, which the old separator-only filter dropped from the
# file set entirely. A fixture ledger outside this checkout is exempt from
# that base read only, so a temporary probe fails or passes for the reason it
# was written to test.
#
# Usage: bash scripts/check-ledger-attribution.sh [ledger-path]
# Exit:  0 all FIX entries attributed; 1 at least one check did not hold.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root" || exit 1

ledger="${1:-.pi-glla/audit-loop/findings.md}"
if [ ! -f "$ledger" ]; then
  echo "ledger not found: $ledger" >&2
  exit 1
fi

python3 - "$ledger" <<'PY'
import os
import re
import subprocess
import sys

ledger = sys.argv[1]
ledger_lines = open(ledger).read().splitlines()
# FIX lines: "- [x] FIX: <desc> (<files>) — <disposition>"
pat = re.compile(r"^- \[x\] FIX: (.*?)\(([^)]*)\) — (.*)$")
# A context annotation is `<marker>: <path>[, <path>]*`. "unchanged" and
# "standing proof" excuse the file they name -- unchanged surrounding
# evidence, a pre-existing API, or proof that already stood -- and
# "fix site" claims the fix landed there. The marker alone does nothing: it
# used to be a single free-floating word that carried every other cited
# file, so an entry whose fix landed in one file waved the rest through
# unchecked.
EXCUSE_MARKER = re.compile(r"(?:standing proof|unchanged)\s*:", re.IGNORECASE)
SITE_MARKER = re.compile(r"fix site\s*:", re.IGNORECASE)


# A citation names a real repository file when it carries a separator, is a
# manifest, or is a root-level name this checkout actually has (`.gitignore`,
# `.gitattributes`, extensionless build inputs). Requiring a separator or a
# `.toml` suffix emptied the file set for every root-level citation, so those
# entries reached `missing` as the empty set and passed while checking
# nothing. The same predicate filters each commit's file list, so a commit
# that touched a root file still counts as having touched it.
def is_cited_path(part: str) -> bool:
    if not part or any(char.isspace() for char in part):
        return False
    if "/" in part or part.endswith(".toml"):
        return True
    if os.path.exists(part):
        return True
    # A line range is not a path. An entry that cites one file with
    # several ranges splits on the comma into tokens like `945-990`,
    # and those tokens are not repository files.
    if part.replace("-", "").replace("_", "").isdigit():
        return False
    # A root-level name the repository has tracked is a citable path
    # even when it is absent from the working tree: a finding whose
    # fix DELETED the file it names would otherwise be checked
    # against an empty set, and the gate would verify nothing about
    # it. The deletion is then attributed the way any other change
    # is: the cited commit has to be the one that touched the file.
    return repo_knows(part)


# Whether the repository has ever tracked a root-level path. Cached:
# the ledger names a handful of them, and `git log` is not free.
_known_paths: dict[str, bool] = {}


def repo_knows(part: str) -> bool:
    if part in _known_paths:
        return _known_paths[part]
    result = subprocess.run(
        # `:(literal)` so the name is matched as a path and not as a
        # glob: a plain pathspec would match any path containing the
        # token and make every short name look like a tracked file.
        ["git", "log", "--all", "--format=%H", "--", f":(literal){part}"],
        capture_output=True,
        text=True,
    )
    _known_paths[part] = bool(result.stdout.strip())
    return _known_paths[part]


# The cited-path form of one token, dropping a `:line` or `:first-last`
# suffix exactly the way the citation list does, so
# `crates/cli/src/queue.rs:291` and `crates/cli/src/queue.rs`
# are the same file. (The path was `crates/wisp-web/src/lib.rs` until
# the workbench retirement in `docs/design/web-retirement.md` step 5
# re-authored the fixture sites.)
def token_path(token: str) -> str:
    head = token.rsplit(":", 1)[0]
    return head if is_cited_path(head) else token


def annotations(disposition: str, marker: re.Pattern[str]) -> set[str]:
    """Cited paths one marker's annotations name, as written in the entry.

    An annotation runs from its marker to the next marker of either kind, a
    semicolon, or the end of a sentence, and every cited path inside it
    counts. A marker followed by no path names nothing -- that is the whole
    point: excusing a file is a visible act, not a side effect of a touched
    sibling.
    """
    marks = [
        (m.start(), m.end(), m)
        for m in list(EXCUSE_MARKER.finditer(disposition))
        + list(SITE_MARKER.finditer(disposition))
    ]
    marks.sort()
    named: set[str] = set()
    for index, (start, end, match) in enumerate(marks):
        if not marker.match(disposition[start:]):
            continue
        stop = marks[index + 1][0] if index + 1 < len(marks) else len(disposition)
        span = disposition[end:stop]
        # An extension is followed by a letter, so a sentence-ending period
        # is the only `.` that ends the run.
        span = re.split(r";|—|\.(?:\s|$)", span, maxsplit=1)[0]
        for token in re.split(r"[,\s]+", span):
            path = token_path(token.strip("`'\"()[]"))
            if is_cited_path(path):
                named.add(path)
    return named


checked = decided = unchecked = 0
unverified: list[str] = []
context_only: list[str] = []
failures: list[str] = []

for lineno, line in enumerate(ledger_lines, 1):
    if line.startswith("- [ ]"):
        unchecked += 1
    if "DECIDED" in line and line.startswith("- [x]"):
        decided += 1
    m = pat.match(line)
    if not m:
        continue
    checked += 1
    desc, refs, disposition = m.groups()

    files = set()
    # Entries cite several paths either comma-separated or, in the older
    # style, semicolon-separated with a prose clause after each
    # ("path:50-51 contradicts :12-16"). Splitting on the comma alone
    # left a whole `;`-joined clause as one token, which
    # `is_cited_path` rejected for containing whitespace, so those
    # entries ended up with no file set and the check verified nothing
    # about them. Take the leading token as the candidate path.
    for part in re.split(r"[,;]", refs):
        candidate = part.strip().split()[0] if part.strip() else ""
        path = candidate.rsplit(":", 1)[0]  # drop the line range
        if is_cited_path(path):
            files.add(path)
    commits = re.findall(r"\b([0-9a-f]{7,8})\b", disposition)

    # An entry whose cited paths are ALL unrecognisable used to pass
    # while checking nothing: `files` stayed empty, `files - touched`
    # stayed empty, and the entry counted as verified. Any name that is
    # not tracked, not on disk, and carries no separator vanished.
    # Require at least one citable path, so a typo or an invented name is
    # a failure rather than a silent pass.
    if not files and not EXCUSE_MARKER.search(desc):
        unverified.append(
            f"L{lineno}: {desc[:80]}\n      cites no recognisable repository path"
        )
        continue

    if not commits:
        unverified.append(f"L{lineno}: {desc[:80]}\n      cites no commit")
        continue

    touched: set[str] = set()
    for commit in commits:
        if subprocess.run(
            ["git", "cat-file", "-e", f"{commit}^{{commit}}"],
            capture_output=True,
        ).returncode != 0:
            unverified.append(
                f"L{lineno}: {desc[:80]}\n      cites unknown commit {commit}"
            )
            continue
        names = subprocess.run(
            ["git", "show", "--format=", "--name-only", commit],
            capture_output=True,
            text=True,
        ).stdout.split()
        touched |= {p for p in names if is_cited_path(p)}

    missing = files - touched
    # An annotation is a claim about this entry, so it is checked like one:
    # it may only cover a file the entry actually cites, and only a file the
    # cited commits did not change. A dangling or redundant annotation is
    # either a typo or an excuse for a file that needed none.
    declared = annotations(disposition, EXCUSE_MARKER)
    sites = annotations(disposition, SITE_MARKER)
    stray = (declared | sites) - files
    if stray:
        unverified.append(
            f"L{lineno}: {desc[:80]}\n"
            f"      annotates file(s) the entry does not cite: "
            f"{', '.join(sorted(stray))}"
        )
        continue
    unproven = sites - touched
    if unproven:
        unverified.append(
            f"L{lineno}: {desc[:80]}\n"
            f"      names a fix site no cited commit changed: "
            f"{', '.join(sorted(unproven))}"
        )
        continue
    redundant = declared & touched
    if redundant:
        unverified.append(
            f"L{lineno}: {desc[:80]}\n"
            f"      annotates file(s) a cited commit changed: "
            f"{', '.join(sorted(redundant))}; drop those annotations"
        )
        continue
    if not missing:
        continue
    if missing == files:
        unverified.append(
            f"L{lineno}: {desc[:80]}\n"
            f"      cites {', '.join(commits)}; "
            f"not changed by any cited commit: {', '.join(sorted(missing))}"
        )
        continue
    unexcused = missing - declared
    if unexcused:
        unverified.append(
            f"L{lineno}: {desc[:80]}\n"
            f"      cites {', '.join(commits)}; not changed by any cited "
            f"commit and not annotated per file: "
            f"{', '.join(sorted(unexcused))}; name each one beside its marker "
            f"('unchanged: <path>') or cite the commit that changed it"
        )
        continue
    context_only.append(
        f"L{lineno}: {desc[:80]} (annotated context: {', '.join(sorted(missing))})"
    )

print(f"FIX entries checked: {checked}")
print(f"DECIDED entries: {decided}")
print(f"unchecked entries: {unchecked}")

# A checked box this gate cannot parse is a claim it never examined. Failing
# closed only when ZERO entries matched is what let one mis-formatted line
# disappear: 163 checked FIX lines existed, 162 were checked, and the PASS
# line verified nothing about the one that did not match. Count them instead,
# so a reworded entry has to look like a gap rather than like a silence.
fix_lines = [line for line in ledger_lines if line.startswith("- [x] FIX:")]
unparsed = [line for line in fix_lines if not pat.match(line)]
if unparsed:
    failures.append(
        f"{len(unparsed)} of {len(fix_lines)} checked FIX line(s) do not match "
        "the attribution pattern, so this gate verified nothing about them; "
        "write it as '- [x] FIX: SEVERITY: <what> (files) — fixed in <commit>': "
        + " | ".join(row[:96] for row in unparsed)
    )
print(
    f"checked FIX lines matching the pattern: "
    f"{len(fix_lines) - len(unparsed)} of {len(fix_lines)}"
)

if checked == 0:
    failures.append(
        "no '- [x] FIX:' entry matched the attribution pattern, so this "
        "gate verified nothing (a reworded ledger must not read as a pass)"
    )

# Preservation check: every original entry must still be present by identity
# (severity/class/description + cited files), even when its checkbox or
# disposition was amended. This is what makes "append-only" checkable rather
# than aspirational: a deleted entry fails here.
BASE = sys.argv[2] if len(sys.argv) > 2 else "d70943c7"

# The only sanctioned deviations from verbatim identity, each authorized by the
# recorded 2026-09-25 "Retire TUI now" answer. Both keep the same defect, the
# same cited path:line values, and the same implementing commit as the original;
# only tense and a historical qualifier changed.
AMENDMENT_EXCEPTIONS = (
    "fullscreen TUI discards mouse-wheel events",
    "TUI letter navigation prevents typing prompts",
)


def identity(line: str) -> str:
    body = line.split("FIX: ", 1)[-1].split("DECIDED: ", 1)[-1]
    return re.split(r"\s+—\s+", body)[0].strip()


base = subprocess.run(
    ["git", "show", f"{BASE}:{ledger}"], capture_output=True, text=True
)
# The preservation check exists to keep the repository's own ledger
# append-only. A fixture ledger outside this checkout never was in the base
# commit, so comparing it there checks nothing and failing on the unreadable
# base would make every fixture exit 1 for a reason that has nothing to do
# with the entry under test. An in-repository ledger that cannot be read at
# the base is a real loss of history and still fails.
ledger_relative = os.path.relpath(os.path.abspath(ledger), os.getcwd())
tracked = not os.path.isabs(ledger) and not ledger_relative.startswith("..")
preservation_ran = base.returncode == 0
if not preservation_ran and not tracked:
    print(
        f"SKIPPED: fixture ledger {ledger} is outside the repository; the "
        "append-only preservation check applies to the tracked ledger"
    )
elif not preservation_ran:
    print(f"SKIPPED: base ledger {BASE} unreadable; no PASS is claimed")
    failures.append(
        f"base ledger {BASE} is unreadable, so the append-only preservation "
        "check did not run"
    )
else:
    present = {identity(x) for x in ledger_lines if x.startswith("- [")}
    original = [x for x in base.stdout.splitlines() if x.startswith("- [")]
    lost: list[str] = []
    excused = 0
    for entry in original:
        if identity(entry) in present:
            continue
        if any(marker in entry for marker in AMENDMENT_EXCEPTIONS):
            excused += 1
            continue
        lost.append(entry)
    print(
        f"original entries preserved: "
        f"{len(original) - len(lost) - excused}/{len(original)} verbatim, "
        f"{excused} authorized amendment(s)"
    )
    if lost:
        print(f"REMOVED ORIGINAL ENTRIES: {len(lost)}")
        for row in lost:
            print(f"  {row[:120]}")
        failures.append(f"{len(lost)} original ledger entr(ies) were removed")

if context_only:
    print(f"entries citing per-file annotated context: {len(context_only)}")
    for row in context_only:
        print(f"  {row}")
if unverified:
    print(f"UNVERIFIED FIX entries: {len(unverified)}")
    for row in unverified:
        print(f"  {row}")
    failures.append(f"{len(unverified)} FIX entr(ies) cite no commit that changed a cited file")

# One verdict for every check: a run that skipped the preservation check and
# still had an unverified entry must report both, not exit on the first.
if failures:
    print("FAIL: ledger attribution gate did not hold:")
    for row in failures:
        print(f"  {row}")
    sys.exit(1)
print("PASS: every checked FIX entry cites a commit that changed a cited file")
if preservation_ran:
    print("PASS: no original ledger entry was removed")
print(f"PASS: {checked} FIX entries verified, {decided} DECIDED, {unchecked} unchecked")
PY
