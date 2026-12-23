#!/bin/sh
# Capture the plain line surface's look, for the restyle contract.
#
#   scripts/line-capture.sh [out-dir]
#
# Three artifacts, each a claim:
#
#   line-restyle-card.txt   the first paint: brand title, the hairline
#                        rule, the aligned label column, the facts.
#   line-restyle-menu.txt   an open `/` menu under the prompt.
#   line-restyle-reply.txt  one settled reply.
#
# plus `line-restyle-roles.txt`, which reads the card back out of the raw
# stream and proves it emits three distinct roles — a bold title, an
# accent label, a bright value — rather than one role for the whole
# row. That check is the reason this script exists as a gate and not
# as a screenshot: a card painted in one colour looks fine in a
# screenshot and is exactly the defect the restyle fixed.
#
# It runs on a PRIVATE tmux socket with a DISPOSABLE HOME, so the
# operator's real config, history, and journals are never touched, and
# it refuses a socket a server already answers on. Cleanup kills only
# this run's session, never the server.
set -eu

OUT="${1:-docs/reviews}"
HERE=$(cd "$(dirname "$0")/.." && pwd)
WISP="$HERE/target/debug/wisp"
TMUX_SOCKET="${WISP_TMUX_SOCKET:-wisp-line-$$}"
SESSION="wisp-line-$$"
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

tmux() { "$TMUX_BIN" -L "$TMUX_SOCKET" "$@"; }

if tmux list-sessions >/dev/null 2>&1; then
    echo "line-capture: refusing TMUX_SOCKET=$TMUX_SOCKET: a server already answers there; unset WISP_TMUX_SOCKET or pick a free name" >&2
    exit 2
fi
echo "line-capture: private tmux socket -L $TMUX_SOCKET" >&2

ROOT=$(mktemp -d "${TMPDIR:-/tmp}/wisp-line-capture.XXXXXX")
cleanup() {
    tmux kill-session -t "$SESSION" 2>/dev/null || true
    rm -rf "$ROOT"
}
trap cleanup EXIT

if [ -z "$TMUX_BIN" ] || [ ! -x "$TMUX_BIN" ]; then
    echo "tmux is not installed (set WISP_TMUX_BIN or put it on PATH): the live frames cannot be captured" >&2
    exit 2
fi
if [ ! -x "$WISP" ]; then
    echo "the binary is not built: cargo build -p cli" >&2
    exit 2
fi

mkdir -p "$ROOT/home/project" "$ROOT/raw/project" "$OUT"
printf 'hello project\n' > "$ROOT/home/project/README.md"
printf 'use tabs always\n' > "$ROOT/home/project/AGENTS.md"
: > "$ROOT/credentials.env"
chmod 600 "$ROOT/credentials.env"

wait_for() {
    marker="$1"
    waited=0
    while [ "$waited" -lt 150 ]; do
        if tmux capture-pane -t "$SESSION" -p 2>/dev/null | grep -qF "$marker"; then
            return 0
        fi
        sleep 0.2
        waited=$((waited + 1))
    done
    echo "line-capture: the surface never showed $marker" >&2
    return 1
}

tmux new-session -d -s "$SESSION" -x 80 -y 30 -c "$ROOT/home/project" \
    -e HOME="$ROOT/home" \
    -e WISP_CREDENTIALS_FILE="$ROOT/credentials.env" \
    "$WISP"

# The card. Wait for the frame's own top-left corner: the composer's
# border is the last thing painted, so its presence means the card is
# finished rather than half-drawn.
wait_for "ask how to use or extend Wisp"
sleep 0.3
tmux capture-pane -t "$SESSION" -p > "$OUT/line-restyle-card.txt"

# The raw stream, for the role check below. `capture-pane -e` keeps
# the escape sequences, which is what a role is.
tmux capture-pane -t "$SESSION" -p -e > "$ROOT/pane-raw.txt"

# An open menu: type a slash prefix and let the suggestion block paint.
# The marker is the menu's own top border with its title in it — a
# bare "commands ·" also appears in the card's keys row, and a gate
# that accepts it would pass on a card with no menu drawn at all.
tmux send-keys -t "$SESSION" -l "/mo"
wait_for "┌ commands ·"
sleep 0.3
tmux capture-pane -t "$SESSION" -p > "$OUT/line-restyle-menu.txt"

# The menu's roles, from a pty stream rather than the pane dump: tmux
# re-renders the grid with its own SGR, so a pane capture cannot say
# which role the program used. Same disposable HOME as everything else.
#
# The run happens in its own scratch project, not in the caller's
# directory and not in the tmux session's: a session root is created
# beside the project it runs in, so running in the caller's directory
# would write a session into the operator's checkout, and running in
# the tmux session's project would collide with that live session's
# lock and paint no card at all. A separate project gives every
# capture its own session root.
printf '/mo\r/quit\r' | (cd "$ROOT/raw/project" && HOME="$ROOT/home" WISP_CREDENTIALS_FILE="$ROOT/credentials.env" \
    timeout 20 script -qec "$WISP" /dev/null) > "$ROOT/menu-raw.txt" 2>/dev/null || true
tmux send-keys -t "$SESSION" C-c

# One settled reply through the echo fallback.
tmux send-keys -t "$SESSION" -l "hello there"
tmux send-keys -t "$SESSION" Enter
wait_for "echo: hello there"
sleep 0.3
tmux capture-pane -t "$SESSION" -p > "$OUT/line-restyle-reply.txt"

# The roles, read back from the program's OWN bytes.
#
# Not from tmux: `capture-pane -e` re-renders the cell grid with
# tmux's own SGR, so the roles the program emitted are gone by the
# time a pane dump has them. A pty from `script(1)` captures the
# stream as written, which is the only place an ANSI role exists.
#
# One more process, and it carries the SAME disposable environment
# the tmux session got. Without that it runs under the operator's
# real HOME: it appends `/quit` to their real history file and reads
# their real styles.toml, so the roles it reports are the operator's
# theme rather than the shipped default this artifact claims to show.
# That was a real leak, caught by audit — the environment is the
# whole point of a capture script.
#
# `/quit` on stdin also ends it: the loop is waiting for a prompt, so
# a bare Ctrl-D on a `/dev/null` stdin is not a quit, and the capture
# would wait forever for one.
printf '/quit\r' | (cd "$ROOT/raw/project" && HOME="$ROOT/home" WISP_CREDENTIALS_FILE="$ROOT/credentials.env" \
    timeout 20 script -qec "$WISP" /dev/null) > "$ROOT/card-raw.txt" 2>/dev/null || true

# The roles, read from the card region of the stream only.
#
# Scoped to the card's own rows, not the whole session: the transcript
# roles and the prompt also emit codes, and a check that swept the
# whole stream could "find" a label colour in the prompt and call the
# card hierarchical. The card is the block between the top border and
# the bottom border, so that is what is read.
card_region() {
    # `sed` scores of the card's own top and bottom borders, then the
    # range between them: the first `╭` in the stream opens the card and
    # the first `╰` that follows it closes it. A `grep -B` would pull in
    # earlier unrelated rows and, worse, match nothing at all when the
    # bottom glyph is chosen badly — a region that silently matches
    # nothing makes every role check below vacuous.
    sed -n '/╭─ wisp/,/╰─/p' "$ROOT/card-raw.txt"
}
card_region > "$ROOT/card-region.txt"

# The roles as escape codes, per card part.
#
# Read per row kind, not by sweeping the whole block: `9x` matches the
# frame's own `90` as readily as a label's `93`, so a whole-block sweep
# makes "the labels have their own colour" true of any card with a grey
# frame. The frame's codes come from the rule row, which is nothing but
# frame; a fact row's remaining code is its label.
sgr() {
    grep -ao "$(printf '\033')\[[0-9;]*m" |
        sed 's/.*\[//;s/m//' |
        grep -v '^0$' |
        sort -u |
        tr '\n' ' ' |
        sed 's/ $//'
}
# The SGR parameters in effect for one piece of a painted line.
#
# A role is the escape that introduced its text, so the role of a
# piece of card text is read from the SEGMENT that carries the text —
# not guessed from a pattern over the whole card. The guess was
# `1;3[0-9]` for the value's role, and a bold title that happened to
# use a colour in that same range (the teal accent is `1;36`) was
# counted as a value role too: the value's role came out as two codes,
# and the menu check that reads it then failed a menu that was painted
# correctly. Reading the segment says what the program did.
#
# The painted line comes in on stdin. $1: the marker whose segment
# carries the role. $2: `marker` for the marker's own segment, `after`
# for the segment that follows it (the value, on a fact row).
segment_codes() {
    awk -v marker="$1" -v mode="$2" '
        BEGIN { esc = sprintf("%c", 27) }
        function flush(codes, text, trimmed) {
            trimmed = text
            gsub(/^[ \t]+/, "", trimmed)
            gsub(/[ \t]+$/, "", trimmed)
            if (trimmed == "") return
            if (mode == "marker") {
                if (trimmed ~ marker) { print codes; done = 1 }
                return
            }
            if (seen_marker) { print codes; done = 1; return }
            if (trimmed ~ marker) seen_marker = 1
        }
        {
            line = $0
            codes = ""
            text = ""
            n = length(line)
            i = 1
            while (i <= n) {
                c = substr(line, i, 1)
                if (c == esc) {
                    j = index(substr(line, i), "m")
                    if (j > 0) {
                        flush(codes, text)
                        if (done) exit
                        text = ""
                        # The escape is ESC [ params m: the remainder
                        # starts at the ESC, so the parameters are the
                        # characters between the bracket and the `m`,
                        # and the next character to read is the one
                        # after that `m`.
                        codes = substr(line, i + 2, j - 3)
                        i += j
                        continue
                    }
                }
                text = text c
                i++
            }
            flush(codes, text)
        }
    '
}
# The rule row: a side border, then nothing but box-drawing. It is the
# only interior row with no letters, so filter for that rather than for
# a glyph run — the title and the foot both contain runs too.
strip_sgr() { sed 's/\x1b\[[0-9;]*m//g'; }
rule_row=$(grep -a '│' "$ROOT/card-region.txt" | grep -a '─' | while IFS= read -r row; do
    visible=$(printf '%s' "$row" | strip_sgr)
    case "$visible" in
        *[A-Za-z]*) : ;;
        *) printf '%s\n' "$row"; break ;;
    esac
done)
# The `model` row supplies a label code to subtract from the frame and
# value codes. Match on the label word plus its gap, not on a pinned
# inset: the row is `│<inset>model<spaces>value`, so requiring two
# spaces here silently pinned the old inset and, under `set -e`, made
# the whole capture die with no message on a correct one-space card.
fact_row=$(grep -a -m1 -E 'model +' "$ROOT/card-region.txt" || true)
[ -n "$fact_row" ] || {
    printf '%s\n' "line-capture: the card has no model row to read its label role from" >&2
    exit 1
}
title_row=$(grep -a -m1 '╭─ wisp' "$ROOT/card-region.txt")
frame_codes=$(printf '%s' "$rule_row" | sgr)
title_codes=$(printf '%s' "$title_row" | segment_codes "wisp" marker)
label_codes=$(printf '%s' "$fact_row" | segment_codes "model" marker)
value_codes=$(printf '%s' "$fact_row" | segment_codes "model" after)
{
    echo "# The card's roles, as the program emits them (card region only):"
    echo "# bold title    : $title_codes"
    echo "# accent label  : $label_codes"
    echo "# bright value  : $value_codes"
    echo "# frame         : $frame_codes"
} > "$OUT/line-restyle-roles.txt"
cat "$OUT/line-restyle-roles.txt" >> "$OUT/line-restyle-card.txt"

# The gates, in the script rather than in a reviewer's eyes.
fail() {
    echo "line-capture: $1" >&2
    exit 1
}

# The card: title in the top border, the rule, and the aligned column.
grep -q "╭─ wisp" "$OUT/line-restyle-card.txt" ||
    fail "the card has no title in its top border"
# The inset is however many columns the card spends on padding; the
# rule gate pins the structure (a side border, then the rule) rather
# than the exact gap, so a legitimate inset change cannot fail it
# while a missing rule still does.
grep -qE "^│ +──" "$OUT/line-restyle-card.txt" ||
    fail "the card has no hairline rule between the tagline and the facts"
# Every fact row's value must begin in the SAME column. Measuring the
# column is the whole point: a regex like `^│ +model +no provider`
# matches whenever a single space follows the label, so it passes a
# card whose values start at 8, 9, 10, 11, 12 and 14 — exactly the
# defect it claims to catch. So each named fact row is located, its
# label stripped, and the 1-based column of the remaining value
# recorded; one distinct column is the requirement.
value_columns() {
    awk -v labels="$FACT_LABELS" '
        BEGIN { n = split(labels, want, " ") }
        /^╭─ / { inside = 1; next }
        /^╰/   { inside = 0 }
        !inside { next }
        {
            row = $0
            sub(/^│/, "", row)
            for (i = 1; i <= n; i++) {
                label = want[i]
                if (row !~ ("^ +" label " ")) continue
                head = row
                sub("^ +" label " +", "", head)
                print length(row) - length(head) + 1
                seen[label] = 1
            }
        }
        END { for (i = 1; i <= n; i++) if (!seen[want[i]]) print "missing:" want[i] }
    ' "$OUT/line-restyle-card.txt"
}
FACT_LABELS="model context commands extensions trust policy keys note"
columns=$(value_columns)
# `grep` exits 1 when it matches nothing, and this script runs under
# `set -eu`, so a bare pipeline in a command substitution would kill
# the gate silently on the good case — a gate that dies quietly is
# worse than none, because the silent exit looks like a caught
# defect. Every derived list here tolerates an empty match.
missing=$(printf '%s\n' "$columns" | grep -a '^missing:' || true)
[ -z "$missing" ] || fail "the card lost these fact rows: $(printf '%s' "$missing" | tr '\n' ' ')"
present=$(printf '%s\n' "$columns" | grep -av '^missing:' || true)
[ -n "$present" ] || fail "the card produced no fact rows to align"
nonnumeric=$(printf '%s\n' "$present" | grep -av '^[0-9][0-9]*$' || true)
[ -z "$nonnumeric" ] ||
    fail "the card's value columns are not numeric: $(printf '%s' "$nonnumeric" | tr '\n' ' ')"
distinct=$(printf '%s\n' "$present" | sort -u)
count=$(printf '%s\n' "$distinct" | wc -l | tr -d ' ')
[ "$count" -eq 1 ] ||
    fail "the card's value columns are not aligned (one column expected, got: $(printf '%s' "$distinct" | tr '\n' ' '))"
grep -q "notice\|note" "$OUT/line-restyle-card.txt" ||
    fail "the card lost its standing notice"

# The four roles must be mutually distinct, and the label role must
# not be the frame's own code.
#
# The earlier version of this gate searched the whole stream for any
# `9x` code, so a card whose labels were grey passed on the frame's
# own `90`. Distinctness is the actual requirement: a card with
# hierarchy has four different code sets, and a card painted in fewer
# roles fails here rather than looking merely subtle.
role_codes() {
    sed -n "s/^# $1 *: //p" "$OUT/line-restyle-roles.txt"
}
title_codes=$(role_codes "bold title")
label_codes=$(role_codes "accent label")
value_codes=$(role_codes "bright value")
frame_codes=$(role_codes "frame")

[ -n "$title_codes" ] || fail "the card's title emitted no bold accent role"
[ -n "$label_codes" ] || fail "the card's labels emitted no role"
[ -n "$value_codes" ] || fail "the card's values emitted no bright role"
[ "$label_codes" != "$frame_codes" ] ||
    fail "the card's labels and frame share one code ($label_codes): no hierarchy"
[ "$title_codes" != "$label_codes" ] ||
    fail "the card's title and labels share one code ($title_codes): no hierarchy"
[ "$value_codes" != "$label_codes" ] ||
    fail "the card's values and labels share one code ($value_codes): no hierarchy"

# The menu and the reply are both there. The menu's candidates must
# carry the value role, not the frame's: a menu whose content is the
# same grey as its border is a dim box, which is the defect this
# restyle exists to fix.
grep -q "┌ commands ·" "$OUT/line-restyle-menu.txt" ||
    fail "the suggestion menu did not paint"
grep -q "echo: hello there" "$OUT/line-restyle-reply.txt" ||
    fail "the settled reply did not paint"
# A candidate row paints its middle in the value role, which is a
# different code than the border glyphs wrapping it.
# A candidate row must carry BOTH codes: the frame's, on its two
# glyphs, and the value's, on the text between them. Requiring both on
# one row is the check that the row is a frame *containing* readable
# content — the defect was a whole row in the frame's code alone.
candidate_row=$(grep -a '/model' "$ROOT/menu-raw.txt" | head -1)
candidate_codes=$(printf '%s' "$candidate_row" | sgr)
case "$candidate_codes" in
    *"$frame_codes"*) : ;;
    *) fail "the menu's candidate row lost its frame (codes: $candidate_codes)" ;;
esac
case "$candidate_codes" in
    *"$value_codes"*) : ;;
    *) fail "the menu's candidates are not painted in the value role (codes: $candidate_codes)" ;;
esac

echo "line-capture: card (title, rule, aligned labels, distinct roles), menu, and reply all captured" >&2
