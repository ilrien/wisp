#!/usr/bin/env bash
# THIRD-PARTY-NOTICES generator (EVE-43): offline, deterministic.
# Reads name/version/license from the crates.io .crate archives cached
# by `cargo fetch` for every registry package pinned in `Cargo.lock`
# and the workspace-excluded WASM guest fixture lock, plus lists the
# workspace's own crates. Fails loudly on any missing archive or
# license field instead of shipping a silent gap.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
OUT="${1:?usage: notices.sh <output-file>}"

tmp="$(mktemp)"
trap 'rm -f "$tmp"' EXIT

python3 - "$ROOT" "$tmp" <<'PY'
import os
import re
import sys
import tarfile

root, out = sys.argv[1], sys.argv[2]
locks = [
    os.path.join(root, "Cargo.lock"),
    os.path.join(root, "crates", "wasmguestfixture", "Cargo.lock"),
]
pins = set()
for path in locks:
    name = version = None
    registry = False
    with open(path, encoding="utf-8") as handle:
        for raw in handle:
            line = raw.strip()
            if line == "[[package]]":
                if name and version and registry:
                    pins.add((name, version))
                name = version = None
                registry = False
            elif line.startswith('name = "'):
                name = line.split('"', 2)[1]
            elif line.startswith('version = "'):
                version = line.split('"', 2)[1]
            elif line.startswith('source = "registry+'):
                registry = True
    if name and version and registry:
        pins.add((name, version))
if not pins:
    sys.exit("notices.sh: lockfiles pin no registry crates")

cargo_home = os.environ.get("CARGO_HOME") or os.path.expanduser("~/.cargo")
cache_root = os.path.join(cargo_home, "registry", "cache")
archives = {}
if os.path.isdir(cache_root):
    for index_dir in sorted(os.listdir(cache_root)):
        cache_dir = os.path.join(cache_root, index_dir)
        if not os.path.isdir(cache_dir):
            continue
        for filename in sorted(os.listdir(cache_dir)):
            if filename.endswith(".crate"):
                archives.setdefault(filename, os.path.join(cache_dir, filename))

crates = {}
for name, version in sorted(pins):
    archive = archives.get(f"{name}-{version}.crate")
    if not archive:
        sys.exit(
            f"notices.sh: {name} {version} is missing from {cache_root}; "
            "run cargo fetch --locked (and the guest fixture fetch) first"
        )
    member = f"{name}-{version}/Cargo.toml"
    with tarfile.open(archive, "r:gz") as tar:
        try:
            manifest = tar.extractfile(member)
        except KeyError:
            manifest = None
        if manifest is None:
            sys.exit(f"notices.sh: {archive} has no {member}")
        text = manifest.read().decode("utf-8")
    match = re.search(r'^license\s*=\s*"([^"]*)"', text, re.M)
    license_id = match.group(1).strip() if match else ""
    if not license_id:
        sys.exit(f"notices.sh: {name} {version} has no license field")
    crates[(name, version)] = license_id

lines = [
    "Wisp third-party notices.",
    "Generated offline from cached crates.io sources (registry closure pinned by Cargo.lock).",
    "",
    f"{'CRATE':<40} {'VERSION':<14} LICENSE",
]
for (name, version), license_id in crates.items():
    lines.append(f"{name:<40} {version:<14} {license_id}")
lines.extend(
    [
        "",
        "Workspace crates (wisp-*, local sources, same tree):",
    ]
)
crates_dir = os.path.join(root, "crates")
for entry in sorted(os.listdir(crates_dir)):
    if os.path.isfile(os.path.join(crates_dir, entry, "Cargo.toml")):
        lines.append(f"  {entry} (path: crates/{entry})")
with open(out, "w", encoding="utf-8") as handle:
    handle.write("\n".join(lines) + "\n")
PY

count="$(grep -c . "$tmp")"
mv "$tmp" "$OUT"
trap - EXIT
echo "notices.sh: wrote $OUT ($count lines)"
