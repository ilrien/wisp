#!/usr/bin/env bash
# Every workspace member must carry every workspace lint level.
#
# 35 of the 36 members carry `[lints] workspace = true` (the AGENTS.md rule).
# `crates/corelib` cannot: a package's `[lints]` table
# REPLACES `[workspace.lints]` rather than merging with it, and Cargo offers
# no per-lint override, so inheriting would also inherit
# `unsafe_code = "forbid"` and fail to build
# `crates/corelib/tests/copy_seam_pty.rs`, whose glibc `openpty` binding is
# the one `unsafe` in that crate. The workspace `forbid` reaches that test as
# `-F unsafe_code`, which no in-file `#![allow]` can lift.
#
# So corelib restates the tables beside its one relaxation. A restatement is
# duplication, and duplication drifts: the restated copy was silent about
# `missing_debug_implementations` and `unwrap_used` and therefore dropped
# both, which is exactly the failure this gate exists to catch.
#
# Both namespaces are checked, because the two tables are not
# interchangeable. Restating a clippy level under `[lints.rust]` — as the
# first repair of this drift did — makes rustc emit
# `renamed_and_removed_lints` on every build of the crate, because
# `unwrap_used` is a clippy lint and rustc does not know that name. The lint
# then never fires on the path that matters.
#
# The invariant checked here is coverage, not identical values: a level a
# crate deliberately changes is a visible act in its own manifest, while a
# missing key is invisible until a lint quietly stops applying.
#
# Usage: bash scripts/check-crate-lints.sh
# Exit:  0 every member inherits or restates the full workspace lint tables;
#        1 at least one member does not.
set -uo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$root" || exit 1

python3 - <<'PY'
import re
import sys
from pathlib import Path

root = Path.cwd()
root_text = (root / "Cargo.toml").read_text()

# A manifest with no workspace lint table has no coverage invariant to
# enforce, so there is nothing to check. That is not a pass by accident: the
# fixture project scripts/test-gates.sh builds to exercise verify.sh has a
# [package] manifest and no workspace at all, and reading members out of it
# would crash rather than report.
if "[workspace]" not in root_text:
    print(
        "PASS: Cargo.toml declares no [workspace] section, so there is no "
        "workspace lint table to cover"
    )
    sys.exit(0)

# One workspace lint table, read by its header so the rust and clippy tables
# cannot bleed into each other.
def table(text: str, header: str) -> str:
    start = text.find(f"[{header}]")
    if start < 0:
        return ""
    return text[start + len(header) + 2:].split("\n[", 1)[0]


def levels(body: str) -> dict[str, str]:
    """`key = "level"` pairs, ignoring comments and blank lines."""
    found: dict[str, str] = {}
    for line in body.splitlines():
        line = line.split("#", 1)[0].strip()
        match = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"([a-z]+)"$', line)
        if match:
            found[match.group(1)] = match.group(2)
    return found


workspace = {
    namespace: levels(table(root_text, f"workspace.lints.{namespace}"))
    for namespace in ("rust", "clippy")
}
if not any(workspace.values()):
    print("FAIL: Cargo.toml declares no [workspace.lints.*] levels")
    sys.exit(1)

ws = root_text[root_text.index("[workspace]"):]
members = re.findall(
    r'"([^"]+)"', re.search(r"members\s*=\s*\[(.*?)\]", ws, re.S).group(1)
)
# A member written as `crates/*` expands on disk, the way Cargo expands it,
# so a glob entry cannot slip past the check by being unreadable.
expanded: set[Path] = set()
for member in members:
    expanded.update(root.glob(member) if "*" in member else [root / member])

failures: list[str] = []
inherited = 0
restating: list[str] = []
# Every declared member must actually be examined. The loop below drops a
# member whose `Cargo.toml` is missing or unreadable (the `.is_file()`
# filter), and nothing counts the drop — so a renamed, mistyped, or
# not-yet-created member path is silently unchecked and the PASS at the
# end is a claim about a strict subset rather than about the members.
# That is the same fail-open the ledger gate guards for its own entries:
# a checked line whose cited commit is gone reports as coverage, not as a
# gap. The declared set and the examined set must agree, or the gate has
# proven nothing about the difference.
examined: list[Path] = []
unexamined: list[Path] = []
for manifest in sorted(p for p in expanded if (p / "Cargo.toml").is_file()):
    examined.append(manifest)
if len(examined) != len(expanded):
    unexamined = sorted(set(expanded) - set(examined))
    print(
        "FAIL: member path(s) declare no readable Cargo.toml, so their lint "
        "coverage was never checked:"
    )
    for path in unexamined:
        print(f"  {(path / 'Cargo.toml').relative_to(root).as_posix()}")
    sys.exit(1)
for manifest in examined:
    rel = manifest / "Cargo.toml"
    label = rel.relative_to(root).as_posix()
    body = rel.read_text()
    # `[lints]` with `workspace = true` inherits every namespace at once.
    if re.search(r"^\[lints\]\s*$\n^\s*workspace\s*=\s*true\s*$", body, re.M):
        inherited += 1
        continue

    problems: list[str] = []
    for namespace, want in workspace.items():
        if not want:
            continue
        # Slice to the next table header so a line inside a later table
        # cannot be read as this one.
        header = f"[lints.{namespace}]"
        if header not in body:
            problems.append(f"restates no {header} table")
            continue
        have = levels(table(body, f"lints.{namespace}"))
        missing = [key for key in want if key not in have]
        if missing:
            problems.append(
                f"{header} drops workspace lint(s) {', '.join(missing)}"
            )
    if problems:
        failures.append(
            f"{label}: " + "; ".join(problems)
            + " (a package's [lints] table replaces [workspace.lints]; it does "
            "not merge, so a dropped level no longer applies to this crate)"
        )
    else:
        relaxed = sorted(
            f"{namespace}.{key}={levels(table(body, f'lints.{namespace}'))[key]}"
            for namespace, want in workspace.items()
            for key in want
            if levels(table(body, f"lints.{namespace}")).get(key) != want[key]
        )
        restating.append(label)
        note = f" (relaxes {', '.join(relaxed)})" if relaxed else ""
        print(f"OK   {label}{note}")

print(f"members inheriting [lints] workspace = true: {inherited}")
print(f"members restating the full workspace tables: {len(restating)}")

if failures:
    print("FAIL: workspace lint coverage:")
    for row in failures:
        print(f"  {row}")
    sys.exit(1)
print("PASS: every workspace member carries every [workspace.lints.*] level")
PY
