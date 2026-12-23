#!/bin/sh
# Capture the regular surface's scrollback contract, for F12b: the
# regular mode leaves the alternate screen, and the terminal's own
# scrollback holds the transcript.
#
#   scripts/regular-capture.sh [out-dir]
#
# Two panes, one claim each. The regular pane (`ui.tui_mode =
# regular`) runs echo-fallback exchanges, quits, and the capture
# reads tmux's scrollback: the exit print carries the transcript as
# tagged lines above the shell prompt, which only happens when the
# surface drew on the main screen. The fullscreen pane runs the same
# exchanges as the control: the alternate screen has no scrollback,
# so its history must be empty of transcript lines — fullscreen
# unchanged.
#
# It runs on a PRIVATE tmux socket, never the operator's server, and
# refuses a socket a server already answers on. Cleanup kills only
# this run's sessions, never the server.
set -eu

OUT="${1:-docs/reviews}"
HERE=$(cd "$(dirname "$0")/.." && pwd)
WISP="$HERE/target/debug/wisp"
TMUX_SOCKET="${EVE_TMUX_SOCKET:-wisp-regular-$$}"
# Resolve tmux once, preferring an explicit override and then PATH.
#
# These scripts used to hardcode /run/current-system/sw/bin/tmux, which
# exists only on NixOS: on an ubuntu or macOS host with tmux properly
# installed, every capture script printed "tmux is not installed" and
# exited 2 while the binary sat at /usr/bin/tmux. The parity captures
# are the evidence a TUI change is reviewed against, so this made the
# documented capture workflow unrunnable off one machine.
TMUX_BIN="${EVE_TMUX_BIN:-}"
if [ -z "$TMUX_BIN" ]; then
    TMUX_BIN="$(command -v tmux 2>/dev/null || true)"
fi

tmux() { "$TMUX_BIN" -L "$TMUX_SOCKET" "$@"; }

if tmux list-sessions >/dev/null 2>&1; then
    echo "regular-capture: refusing TMUX_SOCKET=$TMUX_SOCKET: a server already answers there; unset EVE_TMUX_SOCKET or pick a free name" >&2
    exit 2
fi
echo "regular-capture: private tmux socket -L $TMUX_SOCKET" >&2

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/wisp-regular-capture.XXXXXX}")
cleanup() {
    tmux kill-session -t "$REGULAR" 2>/dev/null || true
    tmux kill-session -t "$FULLSCREEN" 2>/dev/null || true
    if [ -f "$ROOT/provider.pid" ]; then
        kill "$(cat "$ROOT/provider.pid")" 2>/dev/null || true
    fi
    rm -rf "$ROOT"
}
trap cleanup EXIT

if [ -z "$TMUX_BIN" ] || [ ! -x "$TMUX_BIN" ]; then
    echo "tmux is not installed (set EVE_TMUX_BIN or put it on PATH): the live frames cannot be captured" >&2
    exit 2
fi
if [ ! -x "$WISP" ]; then
    echo "the binary is not built: cargo build -p wisp-cli" >&2
    exit 2
fi

# A project under the fake home, so the strip reads ~/project.
mkdir -p "$ROOT/home/project"
printf 'hello project\n' > "$ROOT/home/project/README.md"
if command -v git >/dev/null 2>&1; then
    git -C "$ROOT/home/project" init -q -b main
fi
: > "$ROOT/credentials.env"
chmod 600 "$ROOT/credentials.env"
mkdir -p "$ROOT/home/.config/wisp"

# The one named difference between the panes: the regular pane's
# config reaches the mode by name.
printf 'ui.tui_mode = regular\n' > "$ROOT/home/.config/wisp/config"
chmod 600 "$ROOT/home/.config/wisp/config"
printf 'ui.tui_mode = fullscreen\n' > "$ROOT/fullscreen-config"
chmod 600 "$ROOT/fullscreen-config"

REGULAR="wisp-regular-$$"
FULLSCREEN="wisp-fullscreen-$$"

start_pane() {
    name="$1"
    config="$2"
    tmux kill-session -t "$name" 2>/dev/null || true
    tmux new-session -d -s "$name" -x 80 -y 24 -c "$ROOT/home/project" \
        -e HOME="$ROOT/home" \
        -e EVE_CONFIG_FILE="$config" \
        -e EVE_CREDENTIALS_FILE="$ROOT/credentials.env" \
        "$WISP tui; echo EXITED-\$?; sleep 60"
    waited=0
    while [ "$waited" -lt 150 ]; do
        if tmux capture-pane -t "$name" -p 2>/dev/null | grep -qF "Ask anything"; then
            return 0
        fi
        sleep 0.2
        waited=$((waited + 1))
    done
    echo "the $name surface never painted the composer" >&2
    return 1
}

drive_exchanges() {
    name="$1"
    n=1
    while [ "$n" -le 8 ]; do
        tmux send-keys -t "$name" -l "scrollback check number $n"
        tmux send-keys -t "$name" Enter
        sleep 0.4
        n=$((n + 1))
    done
    waited=0
    while [ "$waited" -lt 150 ]; do
        if tmux capture-pane -t "$name" -p 2>/dev/null | grep -qF "scrollback check number 8"; then
            return 0
        fi
        sleep 0.2
        waited=$((waited + 1))
    done
    echo "the $name surface never echoed the last exchange" >&2
    return 1
}

# Quit on an empty draft (the exchanges submit on Enter, so the draft
# is empty) and wait for the shell's EXITED line.
quit_and_wait() {
    name="$1"
    tmux send-keys -t "$name" C-d
    waited=0
    while [ "$waited" -lt 150 ]; do
        if tmux capture-pane -t "$name" -p 2>/dev/null | grep -q "EXITED-0"; then
            return 0
        fi
        sleep 0.2
        waited=$((waited + 1))
    done
    echo "the $name surface never exited cleanly" >&2
    return 1
}

start_pane "$REGULAR" "$ROOT/home/.config/wisp/config"
drive_exchanges "$REGULAR"
mkdir -p "$OUT"
tmux capture-pane -t "$REGULAR" -p > "$OUT/live-regular-frame.txt"
quit_and_wait "$REGULAR"

start_pane "$FULLSCREEN" "$ROOT/fullscreen-config"
drive_exchanges "$FULLSCREEN"
quit_and_wait "$FULLSCREEN"

{
    echo "# The regular surface's scrollback after eight echo exchanges"
    echo "# and a clean quit: the exit print holds the transcript as"
    echo "# tagged lines above the shell prompt. Only a surface drawn on"
    echo "# the main screen can leave this behind."
    tmux capture-pane -t "$REGULAR" -S -60 -p
} > "$OUT/live-regular-scrollback.txt"
{
    echo "# The fullscreen control: the same eight exchanges, the same"
    echo "# clean quit — and no transcript in the scrollback, because the"
    echo "# alternate screen has none. Fullscreen unchanged."
    tmux capture-pane -t "$FULLSCREEN" -S -60 -p
} > "$OUT/live-fullscreen-scrollback.txt"

# The gates, in the script rather than in a reviewer's eyes.
if ! grep -q "wisp: echo: scrollback check number 8" "$OUT/live-regular-scrollback.txt"; then
    echo "no transcript in the regular scrollback:" >&2
    cat "$OUT/live-regular-scrollback.txt" >&2
    exit 1
fi
if grep -q "wisp: echo: scrollback check number" "$OUT/live-fullscreen-scrollback.txt"; then
    echo "transcript leaked into the fullscreen scrollback:" >&2
    cat "$OUT/live-fullscreen-scrollback.txt" >&2
    exit 1
fi
echo "regular-capture: transcript in regular scrollback, fullscreen scrollback clean" >&2
