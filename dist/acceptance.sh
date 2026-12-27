#!/usr/bin/env bash
# Operator-runnable beta exit-gate acceptance matrix.
#
# Builds the packaged layouts the documented install channels produce
# (the native archive from dist/package.sh and the source install from
# dist/install-local.sh), then runs the Install, Daily use, Unattended
# use, and Supported surface probes as suites from those installed
# binaries with the offline loopback provider. Nothing here makes a
# paid or live provider call; the live-provider check stays opt-in in
# .github/workflows/live-provider.yml.
#
# Usage: bash dist/acceptance.sh [--release] <work-dir>
#
# Needs Bash, Git, Python 3, GNU coreutils/tar (see dist/gnu-tools.sh),
# tmux and util-linux script(1), and a checkout whose locked crates are
# already fetched (`cargo fetch --locked` plus the guest fixture
# manifest). Evidence logs and the per-gate summary land under
# <work-dir>/evidence; the exit status is nonzero when any suite or the
# layout build fails.
set -uo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CALLER_PWD="$PWD"
PROFILE="debug"
if [[ "${1:-}" == "--release" ]]; then
  PROFILE="release"
  shift
fi
if [[ $# -ne 1 || -z "${1:-}" ]]; then
  echo "usage: acceptance.sh [--release] <work-dir>" >&2
  exit 2
fi
WORK="$1"
case "$WORK" in
  /*) ;;
  *) WORK="$CALLER_PWD/$WORK" ;;
esac
mkdir -p "$WORK"
WORK="$(cd "$WORK" && pwd)"
cd "$ROOT"

if ! source "$ROOT/dist/gnu-tools.sh"; then
  echo "acceptance: the GNU packaging tools are missing; see dist/gnu-tools.sh" >&2
  exit 1
fi

missing_tools=()
for tool in cargo git python3 rustc script tmux; do
  if ! command -v "$tool" >/dev/null 2>&1; then
    missing_tools+=("$tool")
  fi
done
if [[ ${#missing_tools[@]} -ne 0 ]]; then
  echo "acceptance: missing required tool(s): ${missing_tools[*]}" >&2
  echo "acceptance: install them (tmux and util-linux script(1) are required for the terminal suites)" >&2
  exit 1
fi
if [[ -n "${WISP_LIVE_TEST:-}" ]]; then
  echo "acceptance: WISP_LIVE_TEST is set; this matrix is offline-only and refuses to run live checks" >&2
  exit 2
fi
if [[ -r /proc/sys/kernel/apparmor_restrict_unprivileged_userns ]] &&
  [[ "$(cat /proc/sys/kernel/apparmor_restrict_unprivileged_userns)" == 1 ]]; then
  echo "acceptance: warning: kernel.apparmor_restrict_unprivileged_userns=1;" >&2
  echo "acceptance: workspace-sandbox probes need unprivileged user namespaces" >&2
  echo "acceptance: (Ubuntu 24.04: sudo sysctl -w kernel.apparmor_restrict_unprivileged_userns=0)" >&2
fi

VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)"
TARGET="$(rustc -vV | sed -n 's/^host: //p')"
NATIVE="$WORK/native"
SOURCE="$WORK/source"
NATIVE_WISP="$NATIVE/bin/wisp"
SOURCE_WISP="$SOURCE/bin/wisp"
EVIDENCE="$WORK/evidence"
LOGS="$EVIDENCE/logs"
RESULTS="$EVIDENCE/results.tsv"
mkdir -p "$LOGS"
: > "$RESULTS"
GATES=("Install" "Daily use" "Unattended use" "Supported surface")

gate_suite() {
  local gate="$1" suite="$2"
  shift 2
  local log="$LOGS/$suite.log"
  local started ended status=0
  started="$(date +%s)"
  echo "== [$gate] $suite"
  "$@" >"$log" 2>&1 || status=$?
  ended="$(date +%s)"
  if [[ $status -eq 0 ]]; then
    printf '%s\t%s\tPASS\t%s\t%s\n' "$gate" "$suite" "$((ended - started))" "$log" >>"$RESULTS"
    echo "   PASS ($((ended - started))s, $log)"
  else
    printf '%s\t%s\tFAIL(%s)\t%s\t%s\n' "$gate" "$suite" "$status" "$((ended - started))" "$log" >>"$RESULTS"
    echo "   FAIL (exit $status, $((ended - started))s) — see $log" >&2
    tail -n 40 "$log" | sed 's/^/   | /' >&2 || true
  fi
}

build_step() {
  local name="$1"
  shift
  local log="$LOGS/build-$name.log"
  echo "== [build] $name"
  if "$@" >"$log" 2>&1; then
    echo "   PASS ($log)"
    return 0
  fi
  echo "   FAIL — see $log" >&2
  tail -n 40 "$log" | sed 's/^/   | /' >&2 || true
  return 1
}

isolated_wisp() {
  local dir="$1" bin="$2"
  shift 2
  mkdir -p "$dir/home" "$dir/project"
  (
    cd "$dir/project" || exit 1
    env -i \
      PATH="$PATH" \
      HOME="$dir/home" \
      WISP_CREDENTIALS_FILE="$dir/credentials" \
      WISP_CONFIG_FILE="$dir/config" \
      WISP_PROJECT_CONFIG_FILE="$dir/project-config" \
      WISP_TRUST_FILE="$dir/trust" \
      GIT_CONFIG_NOSYSTEM=1 \
      GIT_CONFIG_GLOBAL="$dir/missing-global-config" \
      "$bin" "$@"
  )
}

install_probes() (
  set -euo pipefail
  for entry in "native:$NATIVE" "source:$SOURCE"; do
    label="${entry%%:*}"
    layout="${entry#*:}"
    bin="$layout/bin/wisp"
    for name in wisp wisp-fs wisp-bash wisp-git; do
      if [[ ! -x "$layout/bin/$name" ]]; then
        echo "acceptance: $layout/bin/$name is missing or not executable" >&2
        exit 1
      fi
    done
    probe="$(isolated_wisp "$WORK/probe/install-$label-version" "$bin" --version)"
    if [[ "$probe" != "wisp $VERSION" ]]; then
      echo "acceptance: $label version probe: got '$probe', want 'wisp $VERSION'" >&2
      exit 1
    fi
    loadout="$(isolated_wisp "$WORK/probe/install-$label-loadout" "$bin" plugin loadout)"
    grep -Fq "default loadout (abi v0):" <<<"$loadout" || {
      echo "acceptance: $label loadout report has no default bundle header" >&2
      printf '%s\n' "$loadout" >&2
      exit 1
    }
    for member in core fs bash git provider skills; do
      if ! grep -Fq "  $member " <<<"$loadout"; then
        echo "acceptance: $label loadout report omits member $member" >&2
        exit 1
      fi
    done
    if grep -Fq "MISSING" <<<"$loadout"; then
      echo "acceptance: $label loadout report names a missing companion" >&2
      printf '%s\n' "$loadout" >&2
      exit 1
    fi
    doctor="$(isolated_wisp "$WORK/probe/install-$label-doctor" "$bin" doctor --format json)"
    grep -Fq '"schema":"eve/doctor-v0","ok":true' <<<"$doctor" || {
      echo "acceptance: $label doctor did not report ok" >&2
      printf '%s\n' "$doctor" >&2
      exit 1
    }
    echo "$label layout probes passed: $probe, all loadout members resolved, doctor ok"
  done
  manifest="$NATIVE/manifest.json"
  [[ -f "$manifest" ]] || {
    echo "acceptance: native archive has no manifest.json" >&2
    exit 1
  }
  cat "$manifest"
  grep -Fq "\"target\": \"$TARGET\"" "$manifest" || {
    echo "acceptance: manifest target does not match host $TARGET" >&2
    exit 1
  }
  if [[ "$TARGET" == "x86_64-unknown-linux-gnu" ]]; then
    grep -Fq '"validated": true' "$manifest" || {
      echo "acceptance: validated target manifest is not stamped validated: true" >&2
      exit 1
    }
  else
    grep -Fq '"validated": false' "$manifest" || {
      echo "acceptance: non-validated target must not stamp validated: true" >&2
      exit 1
    }
  fi
  [[ -f "$NATIVE/README" && -f "$NATIVE/THIRD-PARTY-NOTICES" ]] || {
    echo "acceptance: native archive is missing README or THIRD-PARTY-NOTICES" >&2
    exit 1
  }
  ls -l "$WORK/dist"
)

clean_repo_probe() (
  set -euo pipefail
  bin="$1"
  dir="$2"
  project="$dir/project"
  home="$dir/home"
  rm -rf "$dir"
  mkdir -p "$project" "$home"
  git_probe() {
    env -i \
      PATH="$PATH" \
      HOME="$home" \
      GIT_CONFIG_NOSYSTEM=1 \
      GIT_CONFIG_GLOBAL="$dir/missing-global-config" \
      git -C "$project" "$@"
  }
  git_probe init --quiet -b main
  printf 'base\n' >"$project/note.txt"
  git_probe -c user.name=Fixture -c user.email=fixture@example.invalid add note.txt
  git_probe -c user.name=Fixture -c user.email=fixture@example.invalid commit -qm base
  probe() {
    env -i \
      PATH="$PATH" \
      HOME="$home" \
      WISP_CREDENTIALS_FILE="$dir/credentials" \
      WISP_CONFIG_FILE="$dir/config" \
      WISP_PROJECT_CONFIG_FILE="$dir/project-config" \
      WISP_TRUST_FILE="$dir/trust" \
      GIT_CONFIG_NOSYSTEM=1 \
      GIT_CONFIG_GLOBAL="$dir/missing-global-config" \
      "$bin" "$@"
  }
  status="$(cd "$project" && probe changes)"
  grep -Fq "working tree status" <<<"$status" || {
    echo "acceptance: clean repo /changes title missing" >&2
    printf '%s\n' "$status" >&2
    exit 1
  }
  grep -Fq "## main" <<<"$status" || {
    echo "acceptance: clean repo status omits the branch" >&2
    printf '%s\n' "$status" >&2
    exit 1
  }
  if grep -Eq '^( M|M |A |D |R |\?\?)' <<<"$status"; then
    echo "acceptance: clean repo status listed a change" >&2
    printf '%s\n' "$status" >&2
    exit 1
  fi
  review="$(cd "$project" && probe review)"
  grep -Fq "unstaged changes against the index" <<<"$review"
  grep -Fq "No changes in this view." <<<"$review"
  staged="$(cd "$project" && probe changes staged)"
  grep -Fq "staged changes against HEAD" <<<"$staged"
  grep -Fq "No changes in this view." <<<"$staged"
  echo "clean repository probe passed: status is clean, review and staged views report no changes"
)

resize_probe() (
  set -euo pipefail
  bin="$1"
  dir="$2"
  rm -rf "$dir"
  mkdir -p "$dir/home" "$dir/project"
  cd "$dir/project"
  env \
    HOME="$dir/home" \
    WISP_CREDENTIALS_FILE="$dir/credentials" \
    WISP_CONFIG_FILE="$dir/config" \
    WISP_PROJECT_CONFIG_FILE="$dir/project-config" \
    WISP_TRUST_FILE="$dir/trust" \
    WISP_HISTORY_FILE="$dir/history" \
    WISP_NO_OPEN=1 \
    bash "$ROOT/scripts/resize-matrix.sh" "$bin"
)

host_probe() (
  set -euo pipefail
  echo "uname: $(uname -srm)"
  rustc -vV | sed -n 's/^host: /rustc host: /p'
  echo "acceptance target: $TARGET (profile $PROFILE)"
  grep -Fq "\"target\": \"$TARGET\"" "$NATIVE/manifest.json"
  if [[ "$TARGET" == "x86_64-unknown-linux-gnu" ]]; then
    grep -Fq '"validated": true' "$NATIVE/manifest.json"
  else
    grep -Fq '"validated": false' "$NATIVE/manifest.json"
  fi
  if [[ -n "${WISP_LIVE_TEST:-}" ]]; then
    echo "acceptance: live provider env leaked into the offline matrix" >&2
    exit 1
  fi
  echo "offline loopback only: live/paid provider checks stay opt-in in .github/workflows/live-provider.yml"
)

layout_ok=1

if [[ "$PROFILE" == "release" ]]; then
  build_step package bash "$ROOT/dist/package.sh" --release "$WORK/dist" || layout_ok=0
else
  build_step package bash "$ROOT/dist/package.sh" "$WORK/dist" || layout_ok=0
fi
if [[ $layout_ok -eq 1 ]]; then
  mkdir -p "$NATIVE"
  if ! build_step extract "$TAR" -xzf "$WORK/dist/wisp-$VERSION-$TARGET.tar.gz" -C "$NATIVE"; then
    layout_ok=0
  fi
fi
if [[ $layout_ok -eq 1 ]]; then
  if [[ "$PROFILE" == "release" ]]; then
    build_step source-install bash "$ROOT/dist/install-local.sh" "$SOURCE" || layout_ok=0
  else
    build_step source-install bash "$ROOT/dist/install-local.sh" --debug "$SOURCE" || layout_ok=0
  fi
fi

cargo_offline() {
  env -u WISP_ACCEPTANCE_BIN -u WISP_SMOKE_NATIVE_BIN -u WISP_SMOKE_SOURCE_BIN \
    cargo test --locked --offline "$@"
}

cargo_offline_bin() {
  local bin="$1"
  shift
  env -u WISP_SMOKE_NATIVE_BIN -u WISP_SMOKE_SOURCE_BIN WISP_ACCEPTANCE_BIN="$bin" \
    cargo test --locked --offline "$@"
}

if [[ $layout_ok -eq 1 ]]; then
  # Install: both documented channels, artifact checks, the bare `wisp`
  # browser companion, coding tools and filesystem assertions from the
  # packaged layouts.
  gate_suite "Install" install-smoke \
    env -u WISP_ACCEPTANCE_BIN bash "$ROOT/dist/smoke.sh" "$WORK/dist"
  gate_suite "Install" install-probes install_probes
  gate_suite "Install" install-bare-wisp-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test default_surface -- --test-threads=1
  gate_suite "Install" install-bare-wisp-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test default_surface -- --test-threads=1
  gate_suite "Install" install-web-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test web -- --test-threads=1
  gate_suite "Install" install-web-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test web -- --test-threads=1

  # Daily use: terminal journeys at 44x16 and 80x24, trust, review,
  # ranked command/file search, clean and dirty repositories, redraw
  # and reopening, plus the lower-level render goldens.
  gate_suite "Daily use" daily-pty-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test pty_surface -- --test-threads=1
  gate_suite "Daily use" daily-pty-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test pty_surface -- --test-threads=1
  gate_suite "Daily use" daily-trust-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test authority_matrix --test policy_trust_matrix -- --test-threads=1
  gate_suite "Daily use" daily-trust-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test authority_matrix --test policy_trust_matrix -- --test-threads=1
  gate_suite "Daily use" daily-changes-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test changes -- --test-threads=1
  gate_suite "Daily use" daily-changes-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test changes -- --test-threads=1
  gate_suite "Daily use" daily-search cargo_offline -p frontend -- --test-threads=1
  gate_suite "Daily use" daily-render cargo_offline -p tuilib -- --test-threads=1
  gate_suite "Daily use" daily-clean-repo-native clean_repo_probe "$NATIVE_WISP" "$WORK/probe/clean-native"
  gate_suite "Daily use" daily-clean-repo-source clean_repo_probe "$SOURCE_WISP" "$WORK/probe/clean-source"
  gate_suite "Daily use" daily-resize-matrix resize_probe "$NATIVE_WISP" "$WORK/probe/resize"

  # Unattended use: scripted outcomes, refusal, interruption and usage
  # through the installed binaries with loopback providers.
  gate_suite "Unattended use" unattended-exec-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test exec -- --test-threads=1
  gate_suite "Unattended use" unattended-exec-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test exec -- --test-threads=1
  gate_suite "Unattended use" unattended-provider-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test provider_failures -- --test-threads=1
  gate_suite "Unattended use" unattended-provider-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test provider_failures -- --test-threads=1
  gate_suite "Unattended use" unattended-queue-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test queue -- --test-threads=1
  gate_suite "Unattended use" unattended-queue-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test queue -- --test-threads=1
  gate_suite "Unattended use" unattended-fleet-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test fleet -- --test-threads=1
  gate_suite "Unattended use" unattended-fleet-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test fleet -- --test-threads=1
  gate_suite "Unattended use" unattended-journal-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test usage --test events --test state --test report -- --test-threads=1
  gate_suite "Unattended use" unattended-journal-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test usage --test events --test state --test report -- --test-threads=1
  gate_suite "Unattended use" unattended-coding-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test coding_session -- --test-threads=1
  gate_suite "Unattended use" unattended-coding-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test coding_session -- --test-threads=1

  # Supported surface: host-local packaged target evidence and the
  # offline provider/credential conformance suites. Native evidence for
  # other hosts stays a separate manual native-platform run.
  gate_suite "Supported surface" surface-host host_probe
  gate_suite "Supported surface" surface-provider \
    cargo_offline -p provider -- --test-threads=1
  gate_suite "Supported surface" surface-credentials \
    cargo_offline -p config --test credentials --test trust -- --test-threads=1
  gate_suite "Supported surface" surface-auth-native \
    cargo_offline_bin "$NATIVE_WISP" -p cli --test auth --test oauth -- --test-threads=1
  gate_suite "Supported surface" surface-auth-source \
    cargo_offline_bin "$SOURCE_WISP" -p cli --test auth --test oauth -- --test-threads=1
fi

gate_verdict() {
  local gate="$1"
  local total=0 failed=0 row_gate row_suite row_status row_seconds row_log
  while IFS=$'\t' read -r row_gate row_suite row_status row_seconds row_log; do
    [[ -z "$row_gate" ]] && continue
    if [[ "$row_gate" == "$gate" ]]; then
      total=$((total + 1))
      if [[ "$row_status" != "PASS" ]]; then
        failed=$((failed + 1))
      fi
    fi
  done <"$RESULTS"
  if [[ $total -eq 0 || $failed -ne 0 ]]; then
    echo "FAIL"
  else
    echo "PASS"
  fi
}

summary_file="$EVIDENCE/summary.md"
{
  echo "# Wisp exit-gate acceptance summary"
  echo
  echo "- Commit: $(git -C "$ROOT" rev-parse HEAD 2>/dev/null || echo unknown)"
  echo "- Host: $(uname -srm)"
  echo "- Target: \`$TARGET\` ($PROFILE profile)"
  echo "- Work dir: \`$WORK\`"
  echo "- Evidence: \`$EVIDENCE\`"
  if [[ $layout_ok -ne 1 ]]; then
    echo
    echo "**Layout build failed.** See \`$LOGS/build-*.log\` before trusting any gate row."
  fi
  echo
  echo "| Gate | Verdict |"
  echo "| --- | --- |"
  for gate in "${GATES[@]}"; do
    printf '| %s | %s |\n' "$gate" "$(gate_verdict "$gate")"
  done
  echo
  echo "## Suites"
  echo
  echo "| Gate | Suite | Result | Seconds | Log |"
  echo "| --- | --- | --- | --- | --- |"
  while IFS=$'\t' read -r row_gate row_suite row_status row_seconds row_log; do
    [[ -z "$row_gate" ]] && continue
    printf '| %s | %s | %s | %s | `%s` |\n' \
      "$row_gate" "$row_suite" "$row_status" "$row_seconds" "$row_log"
  done <"$RESULTS"
  echo
  echo "Supported surface scope: this matrix proves the current host's packaged"
  echo "layout and offline provider conformance only. Native evidence for other"
  echo "advertised hosts is a separate manual \`.github/workflows/native-platform.yml\`"
  echo "run, and paid/live provider checks remain opt-in in"
  echo "\`.github/workflows/live-provider.yml\`."
} | tee "$summary_file"

status=0
for gate in "${GATES[@]}"; do
  if [[ "$(gate_verdict "$gate")" != "PASS" ]]; then
    status=1
  fi
done
if [[ $layout_ok -ne 1 ]]; then
  status=1
fi
echo
echo "acceptance: evidence and logs under $EVIDENCE"
exit "$status"
