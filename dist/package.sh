#!/usr/bin/env bash
# Local release packaging (EVE-43): native tarball + WASM bundle.
# Offline apart from the local toolchain; never publishes/uploads.
# Usage: package.sh [--release] <out-dir>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The out-dir is caller-relative: resolve it against the caller's
# cwd BEFORE cd'ing to the repo root, so a relative path keeps
# meaning what the caller meant. (dist/notices.sh never cd's; the
# templates refuse relative paths outright.)
CALLER_PWD="$PWD"
PROFILE="dev"
if [[ "${1:-}" == "--release" ]]; then
  PROFILE="release"
  shift
fi
OUT="${1:?usage: package.sh [--release] <out-dir>}"
case "$OUT" in
  /*) ;;
  *) OUT="$CALLER_PWD/$OUT" ;;
esac
mkdir -p "$OUT"
cd "$ROOT"
# GNU sha256sum, stat and tar: macOS ships BSD ones and Homebrew
# installs the GNU ones under a `g` prefix.
# shellcheck source=dist/gnu-tools.sh
source "$ROOT/dist/gnu-tools.sh"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
TARGET="$(rustc -vV | sed -n 's/^host: //p')"
VALIDATED_TARGET="x86_64-unknown-linux-gnu"
TOOLCHAIN="$(sed -n 's/^channel = "\(.*\)"/\1/p' "$ROOT/rust-toolchain.toml")"
LOCK_HASH="$("$SHA256SUM" "$ROOT/Cargo.lock" | cut -d' ' -f1)"
# Deterministic tarballs: Cargo.lock mtime unless overridden.
EPOCH="${SOURCE_DATE_EPOCH:-$("$STAT" -c %Y "$ROOT/Cargo.lock")}"

echo "package.sh: building the coding loadout ($PROFILE) for $TARGET"
cargo build --locked --offline --profile "$PROFILE" \
  -p cli -p fs -p bash -p git --manifest-path "$ROOT/Cargo.toml"
BINDIR="debug"; [[ "$PROFILE" == "release" ]] && BINDIR="release"
bins=(wisp wisp-fs wisp-bash wisp-git)
for bin in "${bins[@]}"; do
  [[ -x "$ROOT/target/$BINDIR/$bin" ]] || {
    echo "package.sh: no executable at target/$BINDIR/$bin" >&2
    exit 1
  }
done

echo "package.sh: building wisp-plugin-wasm (for the guest component)"
# Cargo reports the selected build script's output directory, including
# on a fresh cache hit. Other profiles and concurrent builds may leave
# components in the same target tree.
WASM="$(
  cargo build --locked --offline --profile "$PROFILE" -p pluginwasm \
    --message-format=json --manifest-path "$ROOT/Cargo.toml" |
  python3 -c '
import json
import pathlib
import sys

manifest = pathlib.Path(sys.argv[1]).resolve()
package_ids = set()
build_outputs = []
for line in sys.stdin:
    event = json.loads(line)
    if event["reason"] == "compiler-artifact":
        if pathlib.Path(event["manifest_path"]).resolve() == manifest:
            package_ids.add(event["package_id"])
    elif event["reason"] == "build-script-executed":
        build_outputs.append((event["package_id"], pathlib.Path(event["out_dir"])))
outputs = {path for package_id, path in build_outputs if package_id in package_ids}
if len(package_ids) != 1 or len(outputs) != 1:
    sys.exit("package.sh: Cargo did not identify a unique wisp-plugin-wasm output directory")
guest = outputs.pop() / "wisp-guest-fixture.wasm"
if not guest.is_file():
    sys.exit(f"package.sh: guest component missing at {guest}")
print(guest)
' "$ROOT/crates/pluginwasm/Cargo.toml"
)"

"$ROOT/dist/notices.sh" "$OUT/THIRD-PARTY-NOTICES"

stage="$(mktemp -d)"
trap 'rm -rf "$stage"' EXIT

# --- native tarball ---
mkdir -p "$stage/native/bin"
for bin in "${bins[@]}"; do
  cp "$ROOT/target/$BINDIR/$bin" "$stage/native/bin/$bin"
done
cp "$OUT/THIRD-PARTY-NOTICES" "$stage/native/"
cp "$ROOT/dist/README.md" "$stage/native/README"
cat > "$stage/native/manifest.json" <<EOF
{
  "name": "wisp",
  "version": "$VERSION",
  "target": "$TARGET",
  "profile": "$PROFILE",
  "toolchain": "$TOOLCHAIN",
  "cargo_lock_sha256": "$LOCK_HASH",
  "validated": $([[ "$TARGET" == "$VALIDATED_TARGET" ]] && echo true || echo false)
}
EOF
"$TAR" --sort=name --mtime="@$EPOCH" --owner=0 --group=0 \
  -czf "$OUT/wisp-$VERSION-$TARGET.tar.gz" -C "$stage/native" .

# --- WASM bundle (platform-independent) ---
mkdir -p "$stage/wasm"
cp "$WASM" "$stage/wasm/wisp-guest-fixture.wasm"
cp "$ROOT/crates/pluginwasm/wit/plugin.wit" "$stage/wasm/"
cp "$OUT/THIRD-PARTY-NOTICES" "$stage/wasm/"
cat > "$stage/wasm/manifest.json" <<EOF
{
  "name": "wisp-wasm",
  "version": "$VERSION",
  "target": "wasm32-component (platform-independent)",
  "profile": "$PROFILE",
  "toolchain": "$TOOLCHAIN",
  "cargo_lock_sha256": "$LOCK_HASH",
  "validated": false
}
EOF
"$TAR" --sort=name --mtime="@$EPOCH" --owner=0 --group=0 \
  -czf "$OUT/wisp-wasm-$VERSION.tar.gz" -C "$stage/wasm" .

(cd "$OUT" && "$SHA256SUM" "wisp-$VERSION-$TARGET.tar.gz" "wisp-wasm-$VERSION.tar.gz" > SHA256SUMS)
echo "package.sh: wrote $OUT (target $TARGET, version $VERSION)"
ls "$OUT"
