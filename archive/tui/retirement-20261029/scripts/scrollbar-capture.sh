#!/bin/sh
# Capture the fullscreen surface with history past the window, for the
# F12a scrollbar: twenty echo-fallback exchanges overflow the
# transcript, and the frame must carry the scrollbar (the track ends
# and the thumb between them) in the transcript's right column.
#
#   scripts/scrollbar-capture.sh [out-dir]
#
# The echo fallback answers instantly with no approvals and no sleeps,
# so twenty turns take seconds; the scripted provider would ask three
# approvals and sleep eight seconds per turn. It runs on a PRIVATE
# tmux socket, never the operator's server, and writes the pane as
# text into <out-dir>/live-long-session.txt.
set -eu

OUT="${1:-docs/reviews}"
HERE=$(cd "$(dirname "$0")/.." && pwd)
WISP="$HERE/target/debug/wisp"
SESSION="wisp-scroll-$$"
TMUX_SOCKET="${EVE_TMUX_SOCKET:-wisp-scroll-$$}"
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
# The socket must be ours alone: sharing it with another session
# would put a stranger's panes next to the capture, and a stranger's
# teardown next to ours. Fail closed before creating anything.
if tmux list-sessions >/dev/null 2>&1; then
    echo "scrollbar-capture: refusing TMUX_SOCKET=$TMUX_SOCKET: a server already answers there; unset EVE_TMUX_SOCKET or pick a free name" >&2
    exit 2
fi
echo "scrollbar-capture: private tmux socket -L $TMUX_SOCKET" >&2

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/wisp-scroll-capture.XXXXXX")
cleanup() {
    # Only the session this run created: the server is left alone.
    # A `kill-server` here would terminate whatever else shares the
    # socket — including a second capture started with the same
    # EVE_TMUX_SOCKET — so it is never called. A tmux server with no
    # sessions left exits on its own, which is the whole cleanup.
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    rm -rf "$ROOT"
}
trap cleanup EXIT

if [ -z "$TMUX_BIN" ] || [ ! -x "$TMUX_BIN" ]; then
    echo "tmux is not installed: the live frame cannot be captured" >&2
    exit 2
fi
if [ ! -x "$WISP" ]; then
    echo "the binary is not built: cargo build -p wisp-cli" >&2
    exit 2
fi

# A project under the fake home, so the strip reads ~/project: a
# capture that carried the scratch path would differ on every re-run.
mkdir -p "$ROOT/home/project"
printf 'hello project\n' > "$ROOT/home/project/README.md"
if command -v git >/dev/null 2>&1; then
    git -C "$ROOT/home/project" init -q -b main
fi
# No provider env and no credentials: the surface runs the echo
# fallback, which answers every line instantly.
: > "$ROOT/credentials.env"
chmod 600 "$ROOT/credentials.env"

mkdir -p "$OUT"
# The fullscreen surface by name: a bare `wisp` is the plain prompt
# loop, so the surface this script captures is asked for.
tmux new-session -d -s "$SESSION" -x 80 -y 24 -c "$ROOT/home/project" \
    -e HOME="$ROOT/home" \
    -e EVE_CREDENTIALS_FILE="$ROOT/credentials.env" \
    "$WISP" tui

# The first paint, not the clock: the echo fallback has no live row.
waited=0
while [ "$waited" -lt 150 ]; do
    if tmux capture-pane -t "$SESSION" -p 2>/dev/null | grep -qF "Ask anything"; then
        break
    fi
    sleep 0.2
    waited=$((waited + 1))
done
if [ "$waited" -ge 150 ]; then
    echo "the surface never painted the composer" >&2
    exit 1
fi

# Twenty exchanges, two transcript rows each: history reaches past
# a 24-row window several times over.
n=1
while [ "$n" -le 20 ]; do
    tmux send-keys -t "$SESSION" -l "scroll check number $n"
    tmux send-keys -t "$SESSION" Enter
    sleep 0.4
    n=$((n + 1))
done
# The last echo lands after its Enter; poll for it rather than
# sleeping a fixed span.
waited=0
while [ "$waited" -lt 150 ]; do
    if tmux capture-pane -t "$SESSION" -p 2>/dev/null | grep -qF "scroll check number 20"; then
        break
    fi
    sleep 0.2
    waited=$((waited + 1))
done

{
    echo "# Twenty echo-fallback exchanges on the fullscreen surface: history"
    echo "# reaches past the 24-row window, so the transcript carries the"
    echo "# scrollbar in its right column (the track ends and the thumb)."
    tmux capture-pane -t "$SESSION" -p
} > "$OUT/live-long-session.txt"

# The gate, in the script rather than in a reviewer's eyes: the frame
# must show the scrollbar's track and thumb, not just long history.
if ! grep -q "█" "$OUT/live-long-session.txt" || ! grep -q "║" "$OUT/live-long-session.txt"; then
    echo "no scrollbar in the captured frame:" >&2
    cat "$OUT/live-long-session.txt" >&2
    exit 1
fi
echo "scrollbar-capture: scrollbar present in $OUT/live-long-session.txt" >&2
