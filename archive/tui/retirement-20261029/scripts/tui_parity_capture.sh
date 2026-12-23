#!/bin/sh
# Capture the shipped binary's frame in a real terminal, for the
# terminal-parity audit (docs/reviews/tui-parity-audit.md).
#
#   scripts/tui_parity_capture.sh [out-dir]
#
# The goldens and the screenshot pipeline render the surface from the
# same `draw_in` path, but they render it into a buffer: they cannot
# show what a terminal does with the frame around it, and they cannot
# show what the surface does while a turn is *running* — the state
# every gap about "what the operator can see while it works" is about.
# This drives the real binary in a real terminal (tmux), against the
# scripted provider fixture, and writes what the terminal showed as
# text, so a reviewer can read the frame the operator read.
#
# It needs `tmux`, `python3` and the built binary
# (`cargo build -p wisp-cli`). It writes into docs/reviews/ by default
# and never into the session root it reads.
set -eu

OUT="${1:-docs/reviews}"
HERE=$(cd "$(dirname "$0")/.." && pwd)
WISP="$HERE/target/debug/wisp"
FIXTURE="$HERE/crates/cli/tests/fixtures/mock_provider.py"
PORT="${EVE_PARITY_PORT:-8931}"
ROOT=$(mktemp -d "${TMPDIR:-/tmp}/wisp-parity-capture.XXXXXX")
SESSION="wisp-parity-$$"

# Run on a PRIVATE tmux socket, never the operator's default server.
#
# History: these captures used to create and kill sessions on whatever server
# the ambient $TMUX pointed at. That is the operator's live session, so a
# capture run could destroy 40+ windows of unrelated work -- the failure mode
# documented in ~/.tmux/incident-20261009/ROOT-CAUSE.md. A private socket makes
# this script unable to reach the live server even by accident, and it also
# makes captures reproducible: the default server carries the operator's own
# config (status bar, pane-border-style, extended-keys), which would otherwise
# bleed into the frames.
#
# EVE_TMUX_SOCKET overrides the socket name.
TMUX_SOCKET="${EVE_TMUX_SOCKET:-wisp-parity-$$}"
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
# Make the isolated socket observable in the log, so a capture can never be
# mistaken for one taken against the live server.
echo "tui-parity-capture: private tmux socket -L $TMUX_SOCKET" >&2

if [ -z "$TMUX_BIN" ] || [ ! -x "$TMUX_BIN" ]; then
    echo "tmux is not installed (set EVE_TMUX_BIN or put it on PATH): the live frames cannot be captured" >&2
    exit 2
fi
if ! command -v python3 >/dev/null 2>&1; then
    echo "python3 is not installed: the scripted provider cannot run" >&2
    exit 2
fi
if [ ! -x "$WISP" ]; then
    echo "the binary is not built: cargo build -p wisp-cli" >&2
    exit 2
fi

mkdir -p "$OUT"
cleanup() {
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    # Private server only -- set by the function above, so this cannot reach
    # the operator's default server.
    tmux kill-server 2>/dev/null || true
    if [ -f "$ROOT/provider.pid" ]; then
        kill "$(cat "$ROOT/provider.pid")" 2>/dev/null || true
    fi
    rm -rf "$ROOT"
}
trap cleanup EXIT

# The scripted provider: one text fragment, three tool plans, one
# closing sentence. The optional delay holds the first answer back,
# which is how a capture reaches the state where the provider is
# thinking and the surface is idle.
start_provider() {
    delay="${1:-0}"
    if [ -f "$ROOT/provider.pid" ]; then
        kill "$(cat "$ROOT/provider.pid")" 2>/dev/null || true
        sleep 0.4
    fi
    python3 "$FIXTURE" "$PORT" "$delay" > "$ROOT/provider.log" 2>&1 &
    echo $! > "$ROOT/provider.pid"
    sleep 1
}

# Wait for the surface to paint. A fixed sleep is a race: on a loaded
# host the first frame can land after the sleep, and the capture then
# records an empty pane. Polling the pane for content makes the
# capture a function of what the surface drew, not of the clock.
#
#   wait_for_paint <marker>   the pane must contain the marker
#   wait_for_paint ""         the pane must be non-blank
wait_for_paint() {
    marker="$1"
    waited=0
    while [ "$waited" -lt 150 ]; do
        if tmux capture-pane -t "$SESSION" -p 2>/dev/null | grep -qF -- "$marker"; then
            return 0
        fi
        sleep 0.2
        waited=$((waited + 1))
    done
    echo "the surface never painted the expected content ($marker)" >&2
    return 1
}

# Capture the pane when the live row shows the named clock marker,
# and append it to the file.
#
# The live row's marker moves with the frame, so a capture of a live
# frame is a sample of a picture that is moving: the same pane taken
# a moment later shows a different marker. Waiting for a *named*
# marker keeps the capture reproducible — a re-run writes the same
# bytes — and it is also the proof the frame is working: a frame
# whose clock had stopped would never reach the next marker, and the
# wait would fail instead of writing a picture of a frozen surface.
#
#   capture_at_marker <marker> <file> <what>
capture_at_marker() {
    marker="$1"
    out="$2"
    what="$3"
    tries=0
    while [ "$tries" -lt 100 ]; do
        pane=$(tmux capture-pane -t "$SESSION" -p)
        case "$pane" in
            *"$marker"*)
                {
                    echo "# $what; the frame's clock reached $marker"
                    printf '%s\n' "$pane"
                } >> "$out"
                return 0
                ;;
        esac
        sleep 0.05
        tries=$((tries + 1))
    done
    echo "the frame's clock never reached the marker ($marker)" >&2
    return 1
}

# Capture the pane when the live row shows the named elapsed reading,
# and append it to the file.
#
# The reading moves once a second, so a named reading is on screen for a
# whole second — long enough to be caught — and it is the same reading
# on every re-run, which is what keeps the capture byte-for-byte. The
# reading is whole seconds for the same reason: a reading that carried
# a fraction would be a different fraction on every repaint.
#
#   capture_at_reading <reading> <file> <what>
capture_at_reading() {
    reading="$1"
    out="$2"
    what="$3"
    tries=0
    while [ "$tries" -lt 200 ]; do
        pane=$(tmux capture-pane -t "$SESSION" -p)
        case "$pane" in
            *"$reading"*)
                {
                    echo "# $what; the live row read $reading"
                    printf '%s\n' "$pane"
                } >> "$out"
                return 0
                ;;
        esac
        sleep 0.05
        tries=$((tries + 1))
    done
    echo "the live row never read $reading" >&2
    return 1
}

# A project the surface can be opened in: a folder with a file in it,
# so the path completion has something to complete and the fs/read
# plan has a file to name, and a branch, so the strip's state line has
# one to say.
#
# The projects live under the capture's fake home, so the folder the
# strip shows reads `~/<name>` on every run: the capture root is a
# random directory, and a capture that carried the random path would
# differ on every re-run.
make_project() {
    name="$1"
    dir="$ROOT/home/$name"
    mkdir -p "$dir"
    printf 'hello project\n' > "$dir/README.md"
    # A real repository, so the branch the strip reads is a real
    # branch: the reader follows the working tree's own HEAD.
    if command -v git >/dev/null 2>&1; then
        git -C "$dir" init -q -b main
    fi
}

# The first project: the one the turn and the calls happen in.
make_project project

# A second project, for the capture that wants a fresh session: the
# restored transcript of the earlier surfaces would fill the picture
# with history, and the point of that capture is the one row that
# moves.
make_project quiet

# A third, for the capture that wants a settled call in a fresh
# session: the earlier surfaces' exchanges are journalled in their own
# roots, and a resumed frame would carry that history into the
# picture.
make_project settled

# The credential store and the model cache live beside each other: the
# catalog the picker reads is `catalog-<provider>.json` next to the
# credentials file, and a live provider with no cached model is
# refused ("run `wisp models openai`").
: > "$ROOT/credentials.env"
chmod 600 "$ROOT/credentials.env"
printf '{"ids":["mock-model"]}\n' > "$ROOT/catalog-openai.json"

start_surface() {
    # start_surface [provider-delay] [project-dir]
    start_provider "${1:-0}"
    dir="${2:-$ROOT/home/project}"
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    tmux new-session -d -s "$SESSION" -x 100 -y 30 -c "$dir" \
        -e HOME="$ROOT/home" \
        -e EVE_CREDENTIALS_FILE="$ROOT/credentials.env" \
        -e EVE_PROVIDER_OPENAI_API_KEY=key \
        -e EVE_PROVIDER_OPENAI_BASE_URL="http://127.0.0.1:$PORT/v1" \
        "$WISP" tui
    wait_for_paint "Ask anything"
}

start_surface
tmux capture-pane -t "$SESSION" -p > "$OUT/live-fresh-session.txt"

# A mistyped command: the error path an operator hits, and the state
# the operator's own screenshot shows after one.
tmux send-keys -t "$SESSION" -l "/mo"
wait_for_paint "completions"
tmux capture-pane -t "$SESSION" -p > "$OUT/live-completion-open.txt"
tmux send-keys -t "$SESSION" Enter
wait_for_paint "unknown session command"
tmux capture-pane -t "$SESSION" -p > "$OUT/live-after-bad-command.txt"

# A turn, and the tool call inside it: the surface while the provider
# is answering, and the surface while a call runs.
start_surface
tmux send-keys -t "$SESSION" -l "look at the project and run the tests"
tmux send-keys -t "$SESSION" Enter
sleep 2
tmux capture-pane -t "$SESSION" -p > "$OUT/live-turn-streaming.txt"
sleep 2
tmux capture-pane -t "$SESSION" -p > "$OUT/live-turn-approval.txt"
# Answer the approval, so the calls run, and look at the frame while
# one does.
#
# The three frames are taken at three named clock markers, so the
# capture shows the clock advancing across them and still writes the
# same bytes on a re-run. A call that held the turn would never reach
# the next marker: the wait would fail instead of writing a picture of
# a frozen surface.
tmux send-keys -t "$SESSION" -l "y"
: > "$OUT/live-call-running.txt"
for marker in ⠋ ⠙ ⠹; do
    capture_at_marker "$marker" "$OUT/live-call-running.txt" "the call is running"
done
# Escape while the call runs: the frame after it has to show the call
# stopped, not still running. A call that cannot be stopped leaves the
# operator watching a row that says "running" until the child answers
# on its own.
tmux send-keys -t "$SESSION" -l ""
tmux send-keys -t "$SESSION" Escape
sleep 1
tmux capture-pane -t "$SESSION" -p > "$OUT/live-call-after-escape.txt"
sleep 9
tmux capture-pane -t "$SESSION" -p > "$OUT/live-turn-settled.txt"

# The provider's silence: the frame has to keep working while the
# model thinks. The scripted provider holds its first answer back, so
# the surface sits in the state the operator sees when a provider is
# slow — and the live row's clock keeps moving.
#
# The three frames are taken at three named clock markers, so the
# capture shows the clock advancing across them. The live row also
# carries the phase's elapsed time, and that is a wall-clock reading: a
# re-run can differ in that one number, which is why the capture that
# shows the reading counting waits for named readings instead.
start_surface 8 "$ROOT/home/quiet"
tmux send-keys -t "$SESSION" -l "look at the project and run the tests"
tmux send-keys -t "$SESSION" Enter
wait_for_paint "streaming"
: > "$OUT/live-provider-silent.txt"
for marker in ⠋ ⠙ ⠹; do
    capture_at_marker "$marker" "$OUT/live-provider-silent.txt" "the provider is silent"
done

# The live row's elapsed time: the frame carries how long the phase
# has been running, and the reading moves once a second. Two frames
# taken at named readings show the row counting — and the readings are
# whole seconds, so a re-run writes the same bytes.
: > "$OUT/live-provider-elapsed.txt"
capture_at_reading "2.0s" "$OUT/live-provider-elapsed.txt" "the provider is silent"
capture_at_reading "4.0s" "$OUT/live-provider-elapsed.txt" "the provider is still silent"

# The line surface's own suggestion menu. It is a different surface
# from the one above (`wisp chat` is the plain prompt loop), so it gets
# its own session: the menu is drawn under the line prompt, and it is
# what F13 is about.
start_line_surface() {
    start_provider
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    tmux new-session -d -s "$SESSION" -x 100 -y 30 -c "$ROOT/home/project" \
        -e HOME="$ROOT/home" \
        -e EVE_CREDENTIALS_FILE="$ROOT/credentials.env" \
        -e EVE_PROVIDER_OPENAI_API_KEY=key \
        -e EVE_PROVIDER_OPENAI_BASE_URL="http://127.0.0.1:$PORT/v1" \
        "$WISP" chat "$ROOT/chat"
    wait_for_paint "wisp>"
}

start_line_surface
# A slash prefix opens the menu, and the menu is drawn under the
# prompt as a bare block of names.
tmux send-keys -t "$SESSION" -l "/"
wait_for_paint "commands ·"
tmux capture-pane -t "$SESSION" -p > "$OUT/live-line-menu.txt"

# A call that settles, and the frame that shows what came back in the
# call's own row: the shell escape runs in-process, and its output is
# longer than the collapsed row shows, so the row carries the marker
# that says how many lines are hidden and which key shows them. This
# is the frame F4 asks for, read off the shipped binary rather than
# off a fixture.
#
# It runs last on purpose: the escape's exchange is journalled, and a
# capture that follows it in the same root would open on a resumed
# session instead of the fresh one it is meant to show.
tmux kill-session -t "$SESSION" 2>/dev/null || true
start_surface 0 "$ROOT/home/settled"
tmux send-keys -t "$SESSION" -l "!seq 1 14"
tmux send-keys -t "$SESSION" Enter
wait_for_paint "y allow for this session"
tmux send-keys -t "$SESSION" -l "y"
sleep 1
tmux capture-pane -t "$SESSION" -p > "$OUT/live-turn-result.txt"

echo "captured into $OUT"
