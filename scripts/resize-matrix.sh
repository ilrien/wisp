#!/usr/bin/env bash
# Resize a real `wisp tui` through the named terminal sizes and print what
# each frame drew.
#
# The resize matrix in `crates/tuilib` proves the layout at twelve named
# sizes without a terminal. This proves the other half: that a real
# terminal, resized the way a person drags a window edge, shows a frame
# that agrees — and that the process survives the gauntlet, including the
# sizes tmux refuses outright, and still exits cleanly.
#
# Usage: bash scripts/resize-matrix.sh [path-to-wisp-binary]
# Needs tmux and a binary; with neither, say so rather than pretending.

set -euo pipefail

wisp_bin="${1:-target/debug/wisp}"
if [ -z "$TMUX_BIN" ] || [ ! -x "$TMUX_BIN" ]; then
  # Not a pass: the script exists to prove a real terminal survives the
  # resize gauntlet, and walking zero sizes proves nothing. Skipping it
  # silently was a gate that could only ever report success.
  echo "resize-matrix: tmux is required; the live half cannot run" >&2
  exit 1
fi
if [[ ! -x "$wisp_bin" ]]; then
  echo "resize-matrix: $wisp_bin is not executable; run: cargo build --bin wisp" >&2
  exit 1
fi
# tmux runs the pane from its own working directory, so a relative path
# would resolve somewhere else — and exit 127 says so after the fact.
wisp_bin="$(cd "$(dirname "$wisp_bin")" && pwd)/$(basename "$wisp_bin")"
if [[ ! -x "$wisp_bin" ]]; then
  echo "resize-matrix: $wisp_bin is not executable after resolution" >&2
  exit 1
fi

# The same sizes `wisp-tui`'s NAMED_TERMINAL_SIZES names — one list, not two
# that a person keeps in step: `the_live_resize_matrix_walks_every_named_size`
# in `crates/tuilib/src/layout.rs` reads this array and fails when a size is
# added there and not here, or the other way round. The degenerate sizes are
# here because the contract says this script survives them, and tmux 3.6a
# refuses a zero width or height outright: `resize-window` exits 1 with
# "width too small" or "height too small", and `window-size manual` does not
# lower that floor — the smallest pane it honours is 1x1. So the loop records
# the refusal and keeps going; what the visit proves is that the process is
# alive to be resized away from it, not that a pane reached zero columns.
sizes=(80x24 60x14 40x10 20x5 13x7 3x3 2x3 1x1 1x0 0x24 0x0 200x60)
session="wisp-resize-$$"
workdir="$(mktemp -d)"
# Run on a PRIVATE tmux socket, never the operator's default server.
#
# This script creates and kills sessions. On the default socket that is the
# operator's live session, so a resize run could destroy unrelated work -- the
# failure documented in ~/.tmux/incident-20261009/ROOT-CAUSE.md. It also matters
# for the measurements: the default server applies the operator's own tmux.conf,
# whose status bar changes the pane height the matrix is asserting about.
# WISP_TMUX_SOCKET overrides the socket name.
tmux_socket="${WISP_TMUX_SOCKET:-wisp-resize-$$}"
# Resolve tmux once, preferring an explicit override and then PATH.
#
# These scripts used to hardcode /run/current-system/sw/bin/tmux, which
# exists only on NixOS: on an ubuntu or macOS host with tmux properly
# installed, every capture script printed "tmux is not installed" and
# exited 2 while the binary sat at /usr/bin/tmux. The parity captures
# are the evidence a TUI change is reviewed against, so this made the
# documented capture workflow unrunnable off one machine.
TMUX_BIN="${WISP_TMUX_BIN:-}"
if [ -z "$TMUX_BIN" ]; then
    TMUX_BIN="$(command -v tmux 2>/dev/null || true)"
fi

tmux() { "$TMUX_BIN" -L "$tmux_socket" "$@"; }
# kill-server normally unlinks the socket, but a server that died on its own
# (this script deliberately resizes it down to 1x1) can leave the file behind;
# without the explicit rm every run leaked one into $XDG_RUNTIME_DIR. The path
# matches tmux's own resolution: $TMUX_TMPDIR, else $XDG_RUNTIME_DIR, else /tmp.
tmux_socket_dir="${TMUX_TMPDIR:-${XDG_RUNTIME_DIR:-/tmp}}/tmux-$(id -u)"
trap 'tmux kill-session -t "$session" 2>/dev/null || true;
      tmux kill-server 2>/dev/null || true;
      rm -f "$tmux_socket_dir/$tmux_socket";
      rm -rf "$workdir"' EXIT

tmux new-session -d -s "$session" -x 80 -y 24 -c "$workdir" \
  "$wisp_bin tui; echo EXITED-\$?; sleep 60"
sleep 4
# A draft that wraps, so the composer has rows to fight for.
tmux send-keys -t "$session" -l "what is the build status?"
sleep 1

failed=0
refused=0
for size in "${sizes[@]}"; do
  width="${size%x*}"
  height="${size#*x}"
  # A refused resize is data, not a failure: tmux answers a zero width or
  # height with exit 1 and a one-line reason, and `set -e` would otherwise
  # kill the walk one size in — leaving 200x60 unwalked and the exit check
  # below never reached, which is the state this script existed to catch.
  if ! refusal="$(tmux resize-window -t "$session" -x "$width" -y "$height" 2>&1)"; then
    refused=$((refused + 1))
    echo "resize-matrix: tmux refused ${width}x${height}: ${refusal}" >&2
  fi
  sleep 1
  echo "=== ${width}x${height} ==="
  tmux capture-pane -pe -t "$session" | grep -n . | head -6 || true
  if ! tmux has-session -t "$session" 2>/dev/null; then
    echo "resize-matrix: the tui died at ${width}x${height}" >&2
    failed=1
    break
  fi
done

if ((failed == 0)); then
  tmux resize-window -t "$session" -x 80 -y 24
  sleep 1
  # The walk typed a draft so the composer has rows to fight for, and
  # Ctrl-D on a non-empty draft is ignored by contract (it leaves on an
  # empty draft only) — clear it first, or the exit check below tests
  # the draft instead of the gauntlet.
  tmux send-keys -t "$session" C-c
  sleep 1
  tmux send-keys -t "$session" C-d
  sleep 2
  if tmux capture-pane -pe -t "$session" | grep -q "EXITED-0"; then
    echo "resize-matrix: PASS — ${#sizes[@]} named sizes walked, ${refused} refused by tmux's 1x1 floor, a frame at each, and Ctrl-D exited 0"
  else
    echo "resize-matrix: FAIL — the session did not exit 0 after the resize gauntlet" >&2
    failed=1
  fi
fi
exit "$failed"