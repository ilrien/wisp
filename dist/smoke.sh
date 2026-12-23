#!/usr/bin/env bash
# Verify artifacts and run the same loopback coding journey from the
# extracted native archive and the local source install.
# Usage: smoke.sh <package-out-dir>
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
# The package dir is caller-relative: resolve it against the
# caller's cwd BEFORE cd'ing to the repo root.
CALLER_PWD="$PWD"
OUT="${1:?usage: smoke.sh <package-out-dir>}"
case "$OUT" in
  /*) ;;
  *) OUT="$CALLER_PWD/$OUT" ;;
esac
cd "$ROOT"
# GNU sha256sum, stat and tar: macOS ships BSD ones and Homebrew
# installs the GNU ones under a `g` prefix.
# shellcheck source=dist/gnu-tools.sh
source "$ROOT/dist/gnu-tools.sh"

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
TARGET="$(rustc -vV | sed -n 's/^host: //p')"
NATIVE="$OUT/wisp-$VERSION-$TARGET.tar.gz"
WASM_BUNDLE="$OUT/wisp-wasm-$VERSION.tar.gz"

[[ -f "$NATIVE" ]] || { echo "smoke.sh: missing $NATIVE" >&2; exit 1; }
[[ -f "$WASM_BUNDLE" ]] || { echo "smoke.sh: missing $WASM_BUNDLE" >&2; exit 1; }

echo "smoke.sh: verifying checksums"
(cd "$OUT" && "$SHA256SUM" -c SHA256SUMS)

work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
"$TAR" -xzf "$NATIVE" -C "$work"
mkdir -p "$work/wasm-tmp"
"$TAR" -xzf "$WASM_BUNDLE" -C "$work/wasm-tmp"

echo "smoke.sh: native version probe"
probe="$("$work/bin/wisp" --version)"
[[ "$probe" == "wisp $VERSION" ]] || {
  echo "smoke.sh: version mismatch: got '$probe', want 'wisp $VERSION'" >&2
  exit 1
}
echo "smoke.sh: probe ok: $probe"

echo "smoke.sh: WASM component preamble"
magic="$(head -c 8 "$work/wasm-tmp/wisp-guest-fixture.wasm" | od -An -tx1 | tr -d ' \n')"
# 00 61 73 6d = \0asm, then 0d 00 01 00 = component layer version.
[[ "$magic" == "0061736d0d000100" ]] || {
  echo "smoke.sh: bad preamble: $magic" >&2
  exit 1
}
[[ -f "$work/wasm-tmp/plugin.wit" ]] || { echo "smoke.sh: plugin.wit missing" >&2; exit 1; }
echo "smoke.sh: component preamble ok"

echo "smoke.sh: notices coverage"
# `ls` on a missing or empty vendor/ yields zero directories and the
# pipeline status is `wc`'s, so the comparison below became trivially true:
# the third-party notices check passed while proving nothing. The vendored
# tree is a tracked build input (AGENTS.md), so its absence is a failure.
[[ -d "$ROOT/vendor" ]] || { echo "smoke.sh: vendor/ is missing; notices coverage cannot be proven" >&2; exit 1; }
vendored="$(ls -d "$ROOT"/vendor/*/ 2>/dev/null | wc -l)"
[[ "$vendored" -gt 0 ]] || { echo "smoke.sh: vendor/ holds no crate directories" >&2; exit 1; }
covered="$(grep -c -E '^[a-z0-9_-]+ +[0-9]' "$work/THIRD-PARTY-NOTICES" || true)"
[[ "$covered" -ge "$vendored" ]] || {
  echo "smoke.sh: notices cover $covered crates, vendor has $vendored" >&2
  exit 1
}
echo "smoke.sh: notices cover $covered vendored crates"

echo "smoke.sh: cargo-install channel (debug profile for speed)"
install_root="$work/install-root"
bash "$ROOT/dist/install-local.sh" --debug "$install_root"
installed_probe="$("$install_root/bin/wisp" --version)"
[[ "$installed_probe" == "wisp $VERSION" ]] || {
  echo "smoke.sh: installed version mismatch: '$installed_probe'" >&2
  exit 1
}
echo "smoke.sh: cargo-install channel ok: $installed_probe"

if [[ "${WISP_SMOKE_FAST:-}" == 1 ]]; then
  echo "smoke.sh: fast mode skips duplicated PTY journeys"
  echo "smoke.sh: ALL SMOKE CHECKS PASSED (target $TARGET)"
  exit 0
fi

echo "smoke.sh: coding from both installed layouts"
WISP_SMOKE_NATIVE_BIN="$work/bin/wisp" WISP_SMOKE_SOURCE_BIN="$install_root/bin/wisp" \
  cargo test --locked --offline -p cli --test coding_session \
  coding_loadout_drives_edit_verification_replay_and_resume -- --exact

echo "smoke.sh: bare wisp approval from both installed layouts"
WISP_SMOKE_NATIVE_BIN="$work/bin/wisp" WISP_SMOKE_SOURCE_BIN="$install_root/bin/wisp" \
  cargo test --locked --offline -p cli --test pty_surface \
  bare_wisp_asks_again_for_a_changed_shell_command -- --exact

echo "smoke.sh: terminal coding, recovery, and resume from both installed layouts"
WISP_SMOKE_NATIVE_BIN="$work/bin/wisp" WISP_SMOKE_SOURCE_BIN="$install_root/bin/wisp" \
  cargo test --locked --offline -p cli --test pty_surface \
  bare_wisp_connects_a_fresh_profile_and_approves_a_model_edit -- --exact

echo "smoke.sh: provider recovery from both installed layouts"
WISP_SMOKE_NATIVE_BIN="$work/bin/wisp" WISP_SMOKE_SOURCE_BIN="$install_root/bin/wisp" \
  cargo test --locked --offline -p cli --test pty_surface \
  bare_wisp_recovers_from_provider_failures_without_losing_the_draft -- --exact

mkdir -p "$work/probe/home" "$work/probe/project"
probe_wisp() (
  cd "$work/probe/project"
  env -i PATH="$PATH" HOME="$work/probe/home" \
    WISP_CREDENTIALS_FILE="$work/probe/credentials" \
    WISP_CONFIG_FILE="$work/probe/config" \
    WISP_PROJECT_CONFIG_FILE="$work/probe/project-config" \
    "$@" </dev/null
)
echo "smoke.sh: offline doctor in both installed layouts"
for installed in "$work/bin/wisp" "$install_root/bin/wisp"; do
  if ! probe_wisp "$installed" doctor --format json >"$work/probe/output" ||
     ! grep -F '"schema":"eve/doctor-v0","ok":true' "$work/probe/output" >/dev/null; then
    cat "$work/probe/output" >&2
    exit 1
  fi
done
[[ ! -e "$work/probe/project/.wisp-chat" ]]

echo "smoke.sh: broken companion diagnostics"
mv "$work/bin/wisp-fs" "$work/wisp-fs.saved"
if probe_wisp "$work/bin/wisp" doctor --format json >"$work/probe/output" ||
   ! grep -F '"id":"tool-fs","status":"error"' "$work/probe/output" >/dev/null; then
  cat "$work/probe/output" >&2
  exit 1
fi
if probe_wisp "$work/bin/wisp" chat >"$work/probe/output" 2>&1 ||
   ! grep -F 'binary "wisp-fs" is missing beside the wisp executable' "$work/probe/output"; then
  cat "$work/probe/output" >&2
  exit 1
fi
cp /bin/sh "$work/bin/wisp-fs"
if probe_wisp "$work/bin/wisp" chat >"$work/probe/output" 2>&1 ||
   ! grep -F 'coding loadout activation failed' "$work/probe/output"; then
  cat "$work/probe/output" >&2
  exit 1
fi

echo "smoke.sh: ALL SMOKE CHECKS PASSED (target $TARGET)"
