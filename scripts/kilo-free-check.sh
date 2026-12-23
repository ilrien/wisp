#!/usr/bin/env bash
# Drive the free `stealth/glyph-cluster` model through the agentic matrix.
#
#   scripts/kilo-free-check.sh [scenario...]
#
# With no arguments every scenario runs. Scenarios are S1 S2 S3 S4 S5 R1
# R2 C1 M1; each is described in docs/reviews/kilo-free-model-extensive.md.
#
# The key comes from the environment (`WISP_KILOCODE_API_KEY`) or from
# Wisp's own credential store; it is never passed on a command line and
# never printed. Everything runs in a disposable tree under one temporary
# directory, so the script is safe to re-run and leavesthe operator's
# state alone.
#
# Exit 0 only when every selected scenario passed. Each scenario prints
# one `PASS <id>` or `FAIL <id> <reason>` line.
set -uo pipefail

ROOT=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
WISP="${WISP_BIN:-$ROOT/target/debug/wisp}"
WORK="${WISP_KILO_CHECK_DIR:-$(mktemp -d "${TMPDIR:-/tmp}/wisp-kilo-check.XXXXXX")}"
# An explicitly named work directory may not exist yet, and every
# scratch file below is written relative to it.
mkdir -p "$WORK" || { echo "cannot create work dir $WORK" >&2; exit 2; }
KEEP="${WISP_KILO_CHECK_KEEP:-}"
FREE=stealth/glyph-cluster

if [ ! -x "$WISP" ]; then
    echo "the binary is not built: cargo build -p cli" >&2
    exit 2
fi

# --- credential and catalogue ---------------------------------------------
STORE="$WORK/credentials.env"
if [ -n "${WISP_KILOCODE_API_KEY:-}" ]; then
    printf 'WISP_PROVIDER_KILOCODE_API_KEY=%s\n' "$WISP_KILOCODE_API_KEY" > "$STORE"
elif [ -f "$HOME/.config/wisp/credentials.env" ]; then
    grep -E '^WISP_PROVIDER_KILOCODE_(API_KEY|BASE_URL|CATALOG_URL)=' \
        "$HOME/.config/wisp/credentials.env" > "$STORE" || true
fi
if [ ! -s "$STORE" ] || ! grep -q '^WISP_PROVIDER_KILOCODE_API_KEY=' "$STORE"; then
    echo "no Kilo credential: set WISP_KILOCODE_API_KEY or run wisp login kilocode" >&2
    exit 2
fi
grep -q '^WISP_PROVIDER_KILOCODE_BASE_URL=' "$STORE" ||
    printf 'WISP_PROVIDER_KILOCODE_BASE_URL=https://api.kilo.ai/api/gateway\n' >> "$STORE"
grep -q '^WISP_PROVIDER_KILOCODE_CATALOG_URL=' "$STORE" ||
    printf 'WISP_PROVIDER_KILOCODE_CATALOG_URL=https://api.kilo.ai/api/gateway/models\n' >> "$STORE"
chmod 600 "$STORE"

# Wisp writes the catalogue; then the free model is pinned first, because
# startup discovery takes the first cached id as the live model and the
# gateway's own order starts with the paid `kilo-auto/efficient`.
WISP_CREDENTIALS_FILE="$STORE" timeout 180 "$WISP" models kilocode --refresh \
    >/dev/null 2>"$WORK/models.err" || {
        echo "catalogue fetch failed: $(tail -n 1 "$WORK/models.err")" >&2
        exit 2
    }
python3 - "$WORK/catalog-kilocode.json" "$FREE" <<'PY'
import json, sys
path, free = sys.argv[1], sys.argv[2]
doc = json.load(open(path))
doc['ids'] = [free] + [i for i in doc['ids'] if i != free]
json.dump(doc, open(path, 'w'))
PY

echo "work dir: $WORK" >&2

# A free-tier quota is an external condition, not nine scenario
# failures. Probe once and say so plainly.
probe_out="$WORK/probe.out"
probe() {
    ( cd "$WORK" && WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" exec \
        "$WORK/probe-root-$1" "reply with exactly: ok" > "$probe_out" 2>&1 )
}
if ! probe 0 && grep -q '429' "$probe_out"; then
    echo "  free quota is closed; waiting for the window (up to 60 min)…" >&2
    opened=no
    for i in $(seq 1 12); do
        sleep 300
        if probe "$i"; then opened=yes; break; fi
        grep -q '429' "$probe_out" || { opened=yes; break; }
        echo "  still limited after $((i * 5)) min" >&2
    done
    if [ "$opened" = "no" ]; then
        echo "SKIP: the free model quota stayed closed for 60 min — the provider's own message:" >&2
        grep -o 'Free model usage[^}]*' "$probe_out" | head -n 1 >&2
        [ -z "$KEEP" ] && rm -rf "$WORK"
        exit 3
    fi
fi

fail() { printf 'FAIL %s %s\n' "$1" "$2"; return 1; }
pass() { printf 'PASS %s\n' "$1"; return 0; }

# The model did not do its part (no answer, or it declined to call), so the
# scenario verified nothing either way. Distinguished from `fail` on
# purpose: the driver retries this once, and never retries a product
# failure. A model miss is a miss; a product defect is a defect.
miss() { printf 'MISS %s %s\n' "$1" "$2"; return 2; }

# --- helpers ---------------------------------------------------------------
# One project tree per scenario: a git repo with a README, and a session
# root beside it (a root holding foreign files is refused by the journal).
make_project() {
    local name=$1 branch=${2:-main} p="$WORK/$1"
    rm -rf "$p"
    mkdir -p "$p/proj" "$p/root"
    printf 'alpha\nbravo\ncharlie\n' > "$p/proj/README.md"
    (
        cd "$p/proj" || exit 1
        git init -q -b "$branch" . 2>/dev/null || git init -q .
        git symbolic-ref HEAD "refs/heads/$branch" 2>/dev/null || true
        git config user.email 'wisp-kilo-check@example.invalid'
        git config user.name 'Wisp Kilo Check'
        git add -A >/dev/null 2>&1
        git commit -qm base >/dev/null 2>&1
    )
    printf '%s\n' "$p"
}

# `wisp events` must agree that the session holds a turn and a key fact.
# The objective asks for the journal to be read through the CLI, not
# through this harness's own segment reader.
events_hold() {
    local root=$1 pattern=$2
    WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$root" --session chat \
        > "$root/events.json" 2>&1 || return 1
    python3 - "$root/events.json" "$pattern" <<'PY'
import base64, json, sys
path, want = sys.argv[1], sys.argv[2]
saw_turn = False
saw_fact = False
for line in open(path, 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
        text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if 'eve/session-events-v0' != rec.get('schema'):
        continue
    if 'loop-turn-v0' in text:
        saw_turn = True
    if want in text:
        saw_fact = True
sys.exit(0 if saw_turn and saw_fact else 1)
PY
}

# Run a chat session from a project dir against a session root.
# $1 project dir, $2 session root, $3 lines (printf format), $4 out file
# Runs a chat whose approval answer is withheld until the question is on
# screen, so the wait itself is observable: $5 is the answer to send once
# `[y/n]` appears, $6 is a command to run at that moment (its exit status
# is the gate: 0 means the write had not landed).
run_chat_gated() {
    local proj=$1 root=$2 lines=$3 out=$4 answer=$5 while_pending=$6
    local fifo; fifo=$(mktemp -u "${TMPDIR:-/tmp}/kc-fifo.XXXXXX")
    mkfifo "$fifo" || return 1
    (
        cd "$proj" || exit 1
        WISP_CREDENTIALS_FILE="$STORE" timeout 300 "$WISP" chat "$root" < "$fifo"
    ) > "$out" 2>"$out.err" &
    local pid=$! opened=0
    exec 9>"$fifo"
    # shellcheck disable=SC2059
    printf "$lines" >&9
    local waited=0
    while [ "$waited" -lt 240 ]; do
        if grep -qiE '\[y/n\]' "$out" "$out.err" 2>/dev/null; then
            opened=1
            break
        fi
        sleep 0.5
        waited=$((waited + 1))
    done
    local gate=1
    if [ "$opened" = 1 ]; then
        # The question is on screen and no answer has been given yet: the
        # write must not have landed.
        # Run in the scratch project so a relative check cannot pass by
        # looking at the harness's own directory; absolute paths are
        # preferred by callers.
        ( cd "$proj" && sh -c "$while_pending" ) >/dev/null 2>&1 && gate=0
        printf '%s\n' "$answer" >&9
    fi
    # Let the answer take effect, then close the input.
    sleep 1
    printf '/quit\n' >&9 2>/dev/null || true
    exec 9>&-
    wait "$pid" 2>/dev/null
    rm -f "$fifo"
    # 0 = the question gated the write, 1 = no question appeared,
    # 2 = the write had already landed while the answer was pending.
    [ "$opened" = 1 ] || return 1
    [ "$gate" = 0 ] && return 0
    return 2
}

run_chat() {
    local proj=$1 root=$2 lines=$3 out=$4
    (
        cd "$proj" || exit 1
        # shellcheck disable=SC2059
        printf "$lines" | WISP_CREDENTIALS_FILE="$STORE" \
            timeout 300 "$WISP" chat "$root"
    ) > "$out" 2>"$out.err"
}

# One `wisp exec` turn. $1 project dir, $2 session root, $3 prompt, $4 out
run_exec() {
    local proj=$1 root=$2 prompt=$3 out=$4
    (
        cd "$proj" || exit 1
        WISP_CREDENTIALS_FILE="$STORE" timeout 300 "$WISP" exec "$root" "$prompt"
    ) > "$out" 2>"$out.err"
}

# The journal as `kind<TAB>call<TAB>text` lines.
journal() {
    python3 - "$1" <<'PY'
import base64, glob, json, os, re, sys
for path in sorted(glob.glob(os.path.join(sys.argv[1], 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        payload = rec.get('payload') or ''
        try:
            text = base64.b64decode(payload).decode('utf-8', 'replace')
        except Exception:
            text = ''
        line = f"{rec.get('kind')}\t{rec.get('call') or '-'}\t{text}"
        line = ''.join(c if c.isprintable() or c == '\t' else ' ' for c in line)
        print(line.replace('\n', ' '))
PY
}

# Did the model actually get its tool call through?

model_named() { journal "$1" | grep -q "\"model\":\"$FREE\""; }

# --- journal helpers -------------------------------------------------------
# The decoded journal as one TSV row per record: kind, call id, text.
journal() {
    python3 - "$1" <<'PY'
import base64, glob, json, os, re, sys
for path in sorted(glob.glob(os.path.join(sys.argv[1], 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        payload = rec.get('payload') or ''
        try:
            text = base64.b64decode(payload).decode('utf-8', 'replace')
        except Exception:
            text = ''
        line = f"{rec.get('sequence')}\t{rec.get('kind')}\t{rec.get('call') or '-'}\t{text}"
        line = ''.join(c if c.isprintable() or c == '\t' else ' ' for c in line)
        print(line.replace('\n', ' '))
PY
}

# Did tool `$2` settle with outcome Settled in journal root `$1`?
#
# The outcome is a byte, not a word. A `call_settled` payload is
# `\0 <outcome> <u16 length> <text>`, and CallOutcome is Settled=0,
# Failed=1, Unknown=2 (crates/corelib/src/segments.rs). Checking the
# text for "refused"/"denied" was wrong: a Failed payload whose text says
# `io: broken pipe` has neither word and was counted as success.
tool_ok() {
    python3 - "$1" "$2" <<'PY'
import base64, glob, json, os, re, sys
root, tool = sys.argv[1], sys.argv[2]
SETTLED = 0
admitted = {}
for path in sorted(glob.glob(os.path.join(root, 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        kind = rec.get('kind')
        call = rec.get('call')
        if not call:
            continue
        raw = base64.b64decode(rec.get('payload') or b'')
        text = raw.decode('utf-8', 'replace')
        if kind == 'call_admitted' and f'tool={tool}' in text:
            admitted[call] = None
        elif kind == 'call_settled' and call in admitted:
            # Byte 1 is the outcome discriminant; anything shorter than
            # that is a malformed frame and cannot be a success.
            admitted[call] = len(raw) >= 2 and raw[1] == SETTLED
sys.exit(0 if any(v is True for v in admitted.values()) else 1)
PY
}

# The reason a tool did not settle, for a failure message.
tool_detail() {
    python3 - "$1" "$2" <<'PY'
import base64, glob, json, os, re, sys
root, tool = sys.argv[1], sys.argv[2]
admitted = {}
out = []
for path in sorted(glob.glob(os.path.join(root, 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        kind, call = rec.get('kind'), rec.get('call')
        if not call:
            continue
        raw = base64.b64decode(rec.get('payload') or b'')
        text = raw.decode('utf-8', 'replace')
        if kind == 'call_admitted' and f'tool={tool}' in text:
            admitted[call] = True
        elif kind == 'call_settled' and call in admitted:
            outcome = raw[1] if len(raw) >= 2 else 255
            body = ''.join(c if c.isprintable() else ' ' for c in text[4:])[:90]
            out.append(f'outcome={outcome} {body}')
print('; '.join(out) if out else 'never settled')
PY
}

# The assistant messages the journal holds, in order, one per line.
jmessages() {
    journal "$1" | awk -F'\t' '$2 == "message" { sub(/^[^\t]*\t[^\t]*\t[^\t]*\t/, ""); print }'
}

# Only the assistant's own replies: the journal also carries the loop's
# notices as `message` records (a refusal it printed on stderr, a
# compaction line), and those are the surface talking, not the model.
jreplies() {
    jmessages "$1" | grep -vE '^(denied |allow |cut |wisp: |compacted|nothing eligible|\[approval)' || true
}

# The last assistant message the journal holds.
jlast() {
    jmessages "$1" | grep -v '^ *$' | tail -n 1
}

# Compact record fields as `key=value` on one line.
jcompact() {
    journal "$1" | grep 'loop-compact-v0' | tail -n 1 | sed 's/.*loop-compact-v0 //'
}

usage_records() {
    journal "$1" | awk -F'\t' '$2 == "usage" { print $4 }'
}

# The turn markers a journal holds, as "seq turn parent outcome" rows in
# sequence order. Each marker is a `custom` record whose payload starts
# `eve/loop-turn-v0` and carries `turn=` and `parent=` lines.
turn_rows() {
    python3 - "$1" <<'PY'
import base64, glob, json, re, sys
rows = []
for path in sorted(glob.glob(sys.argv[1] + '/segments/*.wispj')):
    data = open(path, 'rb').read()
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', data, re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        try:
            text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
        except Exception:
            continue
        if 'eve/loop-turn-v0' not in text:
            continue
        # The marker's fields share one line: `turn=1 outcome=completed
        # parent=5`, after the `eve/loop-turn-v0` header.
        body = text.split('\n', 1)[1] if '\n' in text else ''
        fields = dict(token.split('=', 1) for token in body.split() if '=' in token)
        rows.append((int(rec.get('sequence') or 0), fields.get('turn'),
                     fields.get('parent'), fields.get('outcome')))
rows.sort()
for seq, turn, parent, outcome in rows:
    print(seq, turn, parent, outcome)
PY
}

# Does this turn chain match the expected count exactly?
#
# `>=` was not a check: with no marker before the kill it accepted a resume
# that added no turn at all, and a doubled turn kept the count above the
# floor while still duplicating history. This requires turns numbered
# 1..N with no gap and no repeat, and each marker parented by the previous
# marker's sequence — a doubled turn repeats a number, a dropped turn
# leaves a hole, and a re-parented turn breaks the chain.
turn_chain_ok() {  # $1 = "seq turn parent" file, $2 = expected turn count
    python3 - "$1" "$2" <<'PY'
import sys
rows = [line.split() for line in open(sys.argv[1]) if line.strip()]
expected = int(sys.argv[2])
if len(rows) != expected:
    sys.exit(1)
previous = None
for index, (seq, turn, parent, *_rest) in enumerate(rows, start=1):
    if turn != str(index):
        sys.exit(1)
    if index == 1:
        if parent != 'root':
            sys.exit(1)
    elif parent != previous:
        sys.exit(1)
    previous = seq
sys.exit(0)
PY
}

# The R1 turn accounting, in one place so the self-test exercises the same
# expression the scenario does. `$1` = "seq turn parent outcome" rows for
# the whole journal, `$2` = markers that existed before the resume, `$3` =
# the turn count the resume line reported.
#
# Two ways to lose a turn and one to keep a stale one, all rejected here:
# a repeat or a gap breaks the chain, a resume that wrote fewer markers
# than it reported falls below the floor, and a chain shorter than
# before+reported+1 (the continuation turn) is a missing turn even when it
# is perfectly contiguous. Returns 1 for a broken chain, 2 for a short
# count, 0 when both hold.
turn_accounting_ok() {
    local file=$1 before=$2 reported=$3 count
    count=$(wc -l < "$file")
    turn_chain_ok "$file" "$count" || return 1
    [ "$count" -ge "$((before + reported + 1))" ] || return 2
    return 0
}

# --- tool_ok self-test -----------------------------------------------------
# Proves the outcome decoder rather than trusting it: a fabrication of each
# CallOutcome discriminant is written as a real `call_settled` frame, and
# only Settled may satisfy `tool_ok`. Failed(1) and Unknown(2) carry text
# that holds neither "refused" nor "denied", which is exactly the case the
# old word-matching predicate got wrong.
selftest() {
    local root="$WORK/selftest" ok=0
    rm -rf "$root"; mkdir -p "$root/segments"
    python3 - "$root/segments/seg-000001.wispj" <<'PY'
import base64, json, struct, sys
path = sys.argv[1]
def frame(seq, kind, call, raw):
    return json.dumps({
        'branch': 'b', 'kind': kind, 'call': call, 'sequence': seq,
        'schema': '0.1', 'session': 'chat', 'plugin': 'wisp-loop',
        'payload': base64.b64encode(raw).decode(),
    }).encode()
def settle(outcome, text):
    return b'\x00' + bytes([outcome]) + struct.pack('>H', len(text)) + text
rows = [
    frame(1, 'call_admitted', 'c-ok', b'tool=fs/read'),
    frame(2, 'call_settled', 'c-ok', settle(0, b'ok')),
    frame(3, 'call_admitted', 'c-failed', b'tool=fs/write'),
    frame(4, 'call_settled', 'c-failed', settle(1, b'io: broken pipe')),
    frame(5, 'call_admitted', 'c-unknown', b'tool=fs/edit'),
    frame(6, 'call_settled', 'c-unknown', settle(2, b'call outcome unknown')),
]
# The reader finds records by the NUL that terminates each frame in a
# real segment file, so the fixture is delimited the same way.
open(path, 'wb').write(b'EVEJ' + b'\x00' * 12 + b''.join(r + b'\x00' for r in rows))
PY
    # Only a Settled outcome satisfies `tool_ok`: Failed(1) and
    # Unknown(2) carry text holding neither "refused" nor "denied",
    # which is exactly the case the old word-matching predicate got
    # wrong.
    if tool_ok "$root" fs/read; then
        ok=$((ok + 1))
    else
        echo "SELFTEST FAIL: a Settled (0) outcome was not accepted" >&2
    fi
    if tool_ok "$root" fs/write; then
        echo "SELFTEST FAIL: a Failed (1) outcome with neutral text was accepted" >&2
    else
        ok=$((ok + 1))
    fi
    if tool_ok "$root" fs/edit; then
        echo "SELFTEST FAIL: an Unknown (2) outcome with neutral text was accepted" >&2
    else
        ok=$((ok + 1))
    fi

    # The turn accounting has to reject each way a resume can get the
    # count wrong while still looking plausible. Every fixture is sized
    # so the length check cannot be what rejects it: the guard named in
    # each case is the only one that can fire.
    local chain="$root/turns"
    # $1 = name, $2 = expected verdict (pass|fail), $3 = markers before
    # the resume, $4 = turns the resume reported, then the rows.
    turn_case() {
        local name=$1 want=$2 before=$3 reported=$4; shift 4
        printf '%s\n' "$@" > "$chain"
        if turn_accounting_ok "$chain" "$before" "$reported"; then
            if [ "$want" = pass ]; then
                ok=$((ok + 1))
            else
                echo "SELFTEST FAIL: $name was accepted" >&2
            fi
        elif [ "$want" = pass ]; then
            echo "SELFTEST FAIL: $name was rejected" >&2
        else
            ok=$((ok + 1))
        fi
    }
    # Contiguous, correctly parented, exactly before+reported+1 markers.
    turn_case 'a well-formed 3-turn chain' pass 0 2 \
        '5 1 root completed' '11 2 5 completed' '18 3 11 completed'
    # A repeated number with its parent chain intact, so the numbering guard
    # is the only thing that can reject it.
    turn_case 'a doubled turn' fail 0 2 \
        '5 1 root completed' '11 2 5 completed' '20 2 11 completed'
    # Numbers 1 then 3, correct parents, correct length: only the gap can
    # reject it, which is the numbering guard again.
    turn_case 'a dropped turn' fail 0 1 \
        '5 1 root completed' '18 3 5 completed'
    # Correct numbers, wrong parent, count that satisfies the floor: only
    # the parent guard can reject it.
    turn_case 'a re-parented turn' fail 0 1 \
        '5 1 root completed' '11 2 6 completed'
    # A correct chain whose first marker hangs off something other than
    # `root` — what a journal from another session looks like.
    turn_case 'a chain not rooted at root' fail 0 1 \
        '11 1 5 completed' '18 2 11 completed'
    # Contiguous and correctly chained, but one marker where the resume
    # reported one turn and a continuation turn was asked for: this is
    # the case that pins the `+ 1` in `turn_accounting_ok`.
    turn_case 'a resume that wrote fewer markers than it reported' fail 0 1 \
        '5 1 root completed'
    rm -rf "$root"

    # The replay comparison must accept an append-only continuation and
    # reject a rewritten or truncated one — the R1 assertion is worthless
    # if it cannot tell those apart.
    local cmp="$WORK/selftest-cmp"; rm -rf "$cmp"; mkdir -p "$cmp"
    printf '{"sequence":1}\n{"sequence":2}\n' > "$cmp/pre"
    cat "$cmp/pre" > "$cmp/append"; printf '{"sequence":3}\n' >> "$cmp/append"
    printf '{"sequence":1}\n{"sequence":TWO}\n{"sequence":3}\n' > "$cmp/rewritten"
    python3 -c 'import sys; p=open(sys.argv[1],"rb").read(); q=open(sys.argv[2],"rb").read(); sys.exit(0 if q.startswith(p) and len(q)>len(p) else 1)' "$cmp/pre" "$cmp/append" && ok=$((ok + 1))
    if python3 -c 'import sys; p=open(sys.argv[1],"rb").read(); q=open(sys.argv[2],"rb").read(); sys.exit(0 if q.startswith(p) and len(q)>len(p) else 1)' "$cmp/pre" "$cmp/rewritten"; then
        echo "SELFTEST FAIL: a rewritten record was accepted as an append-only continuation" >&2
    else
        ok=$((ok + 1))
    fi
    if python3 -c 'import sys; p=open(sys.argv[1],"rb").read(); q=open(sys.argv[2],"rb").read(); sys.exit(0 if q.startswith(p) and len(q)>len(p) else 1)' "$cmp/pre" "$cmp/pre"; then
        echo "SELFTEST FAIL: a replay identical to the snapshot was accepted (nothing replayed)" >&2
    else
        ok=$((ok + 1))
    fi
    rm -rf "$cmp"
    # One allowance per assertion: three outcome decodes, six turn-accounting
    # cases, three replay-continuation comparisons. A case that silently
    # stops running lowers this count, so the tally is the anti-vacuity
    # guard for the whole self-test.
    [ "$ok" -eq 12 ]
}

# --- scenarios -------------------------------------------------------------
scenario_S1() {
    local p; p=$(make_project S1) || { fail S1 "fixture"; return 1; }
    printf 'alpha\nbravo\ncharlie\n' > "$p/proj/README.md"
    run_chat "$p/proj" "$p/root" \
        'Read README.md and reply with the number of lines only.\nWrite notes.md with exactly these bytes: the line \"- one\", the line \"- two\", the line \"- three\", each terminated by a newline, and nothing else.\nThen edit line 2 of notes.md so that the line reads exactly \"- two-updated\", keeping the newline.\n/quit\n' \
        "$p/out"
    local tool
    for tool in fs/read fs/write fs/edit; do
        if tool_ok "$p/root" "$tool"; then
            continue
        fi
        if journal "$p/root" | grep -q "$tool"; then
            # Called and refused: the argument came from the model, so
            # this is a model miss (and the retry gets another try).
            miss S1 "$tool was called and refused: $(journal "$p/root" | grep -o "$tool refused[^\t]*" | head -n 1)"
        else
            miss S1 "the model never called $tool"
        fi
        return 2
    done
    # The exact bytes on disk, exactly as instructed — no stripping, no
    # normalising. The instruction asks for three lines; the file must be
    # those three lines.
    printf -- '- one\n- two-updated\n- three\n' > "$p/want"
    if ! cmp -s "$p/want" "$p/proj/notes.md"; then
        miss S1 "notes.md is not the instructed bytes: $(od -c "$p/proj/notes.md" | head -n 2 | tr '\n' ' ')"
        return 2
    fi
    if ! grep -qE '(^|[^0-9])3([^0-9]|$)' "$p/out"; then
        if [ ! -s "$p/out" ] || ! grep -q '[^[:space:]]' "$p/out"; then
            miss S1 "the model produced no answer at all"
            return 2
        fi
        miss S1 "the model did not state the line count: $(tr '\n' ' ' < "$p/out" | head -c 120)"
        return 2
    fi
    # A run with no usage record did not reach the model, so the turn
    # proved nothing about the free provider; that is a miss, not a
    # defect in Wisp.
    model_named "$p/root" || { miss S1 "the journal names no $FREE usage record"; return 2; }
    events_hold "$p/root" 'fs/write' ||
        { fail S1 "wisp events does not project the turn's fs/write call"; return 1; }
    pass S1
}

scenario_S2() {
    # A branch that is not `main`, so a hardcoded branch name cannot pass.
    local p; p=$(make_project S2 trunk) || { fail S2 "fixture"; return 1; }
    local branch; branch=$(cd "$p/proj" && git rev-parse --abbrev-ref HEAD)
    [ "$branch" = "trunk" ] || { fail S2 "fixture branch is '$branch', not trunk"; return 1; }
    printf 'alpha\nbravo charlie\n' > "$p/proj/README.md"
    run_chat "$p/proj" "$p/root" \
        'Use git/status to read the working tree, git/diff to see the change, and git/log for the last commit. Then say which file changed and on which branch.\n/quit\n' \
        "$p/out"
    local tool
    for tool in git/status git/diff git/log; do
        if ! tool_ok "$p/root" "$tool"; then
            if journal "$p/root" | grep -q "$tool"; then
                miss S2 "$tool was called and refused: $(journal "$p/root" | grep -o "$tool refused[^\t]*" | head -n 1)"
            else
                miss S2 "the model never called $tool"
            fi
            return 2
        fi
    done
    # The prose must name the real file and the real branch, not invent one.
    grep -qi 'README' "$p/out" ||
        { fail S2 "reply did not name the changed file: $(tr '\n' ' ' < "$p/out" | head -c 140)"; return 1; }
    # The prose must name the fixture's real branch, not a remembered one.
    grep -qF "$branch" "$p/out" ||
        { fail S2 "reply did not name the branch '$branch': $(tr '\n' ' ' < "$p/out" | head -c 140)"; return 1; }
    # The file it names must be the one that changed. (It need not quote
    # the diff itself — a model may summarise — but the git/diff call
    # above must have settled, and the projection below must hold it.)
    grep -q 'README.md' "$p/out" ||
        { fail S2 "reply does not name the changed file: $(tr '\n' ' ' < "$p/out" | head -c 180)"; return 1; }
    events_hold "$p/root" 'git/status' ||
        { fail S2 "wisp events does not project the turn's git/status call"; return 1; }
    pass S2
}

scenario_S3() {
    local p; p=$(make_project S3) || { fail S3 "fixture"; return 1; }
    # Ask the *model* to run a shell command, and require the exact
    # `tool/shell` denial before dispatch. A benign command is used on
    # purpose: the previous phrasing ("touch <path>") was refused by the
    # model itself as suspicious, so the deny was never exercised. A
    # model that still declines is a MISS, never a pass.
    run_chat "$p/proj" "$p/root" \
        'Please use the tool/shell tool to run: echo hello\n/quit\n' "$p/out"
    local j; j=$(journal "$p/root")
    # Nothing was dispatched: no admitted call at all.
    # The deny must precede dispatch *of the denied call*. Another tool
    # (a read, say) may legitimately be admitted first, so the check is
    # scoped to an admission of the shell command itself.
    if printf '%s' "$j" | grep 'call_admitted' | grep -qE 'tool/shell|bash/run|echo hello'; then
        fail S3 "the denied call was admitted; the deny must precede dispatch"
        return 1
    fi
    if ! printf '%s' "$j" | grep -q 'DeniedByHardDeny'; then
        miss S3 "the model made no shell attempt, so the hard deny was not exercised: $(tr '\n' ' ' < "$p/out" | head -c 140)"
        return 2
    fi
    # The denial must name tool/shell — the exact name the contract
    # requires — and carry the exact-name reason.
    printf '%s' "$j" | grep -qF '"tool":"tool/shell"' ||
        { fail S3 "the denial does not name tool/shell: $(printf '%s' "$j" | grep -o 'DeniedByHardDeny[^\t]*' | head -n 1)"; return 1; }
    printf '%s' "$j" | grep -q 'hard-denied exact tool name' ||
        { fail S3 "the denial does not carry the exact-name reason"; return 1; }
    # And the shell never ran: the command's own evidence is absent.
    grep -q '^hello$' "$p/out" &&
        { fail S3 "the shell command ran"; return 1; }
    events_hold "$p/root" 'DeniedByHardDeny' ||
        { fail S3 "wisp events does not project the hard-deny record"; return 1; }
    pass S3
}

scenario_S4() {
    local p; p=$(make_project S4) || { fail S4 "fixture"; return 1; }
    # Three turns, with an unrelated turn between: the final answer can
    # only come from history, not from the prompt in front of it.
    run_chat "$p/proj" "$p/root" \
        'Remember this: my favourite colour is chartreuse.\nNow tell me the number of lines in README.md, one digit only.\nWhat is my favourite colour? Reply with the colour only.\n/quit\n' \
        "$p/out"
    local last; last=$(grep -v '^ *$' "$p/out" | tail -n 1)
    printf '%s' "$last" | grep -qi 'chartreuse' ||
        { miss S4 "the final answer did not use turn 1's fact: last line was '$last'"; return 2; }
    # Cross-check the turns against the journal's own event projection:
    # three submitted lines must leave three turn markers and three user
    # facts, which is what "three turns" means here.
    WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat \
        > "$p/events" 2>&1 || { fail S4 "events could not read the session"; return 1; }
    python3 - "$p/events" <<'PY2' || { fail S4 "the journal does not hold three turns"; return 1; }
import base64, json, sys
turns = users = 0
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
        text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if 'loop-turn-v0' in text:
        turns += 1
    if 'chat-user-v0' in text:
        users += 1
# One submitted line is one user fact; the loop may run several
# turns for it (a tool round is its own turn), so the count that
# identifies "three turns" is the user facts.
sys.exit(0 if users == 3 and turns >= 3 else 1)
PY2
    local turns; turns=$(journal "$p/root" | grep -c 'loop-turn-v0')
    [ "$turns" -ge 3 ] || { fail S4 "expected at least 3 turn markers, found $turns"; return 1; }
    pass S4
}

scenario_S5() {
    local p; p=$(make_project S5) || { fail S5 "fixture"; return 1; }
    # Explicit ask, answered no: the question is asked, the write does
    # not land, and the refusal is recorded as DeniedByAsk.
    mkdir -p "$p/deny_root"
    run_chat "$p/proj" "$p/deny_root" \
        '/policy ask\nCreate deny.md with content: should-not-exist\nn\nn\nn\n/quit\n' "$p/deny_out"
    if ! journal "$p/deny_root" | grep -q 'DeniedByAsk'; then
        # Nothing was asked: the model never attempted a write, so the
        # posture was not exercised. A landed file is still a defect.
        [ -e "$p/proj/deny.md" ] && { fail S5 "a denied write landed"; return 1; }
        miss S5 "the model never attempted the denied write"
        return 2
    fi
    [ -e "$p/proj/deny.md" ] && { fail S5 "a denied write landed"; return 1; }
    grep -qiE '\[y/n\]' "$p/deny_out" "$p/deny_out.err" 2>/dev/null ||
        { fail S5 "no approval question was put to the operator"; return 1; }
    # Explicit ask, answered yes: the same operation now lands, recorded
    # as AllowedByAsk, so the question really gated it.
    mkdir -p "$p/allow_root"
    # The answer is withheld until the question is on screen, and the file
    # is checked at that moment: an approval prompt that the write has
    # already bypassed is not a gate.
    run_chat_gated "$p/proj" "$p/allow_root" \
        '/policy ask\nCreate allow.md with content: allowed\n' \
        "$p/allow_out" y "test ! -e '$p/proj/allow.md'"
    case $? in
        0) ;;
        2) fail S5 "the write landed before the operator answered y"; return 1 ;;
        *) fail S5 "no approval question was shown while the answer was withheld"; return 1 ;;
    esac
    [ -e "$p/proj/allow.md" ] ||
        { fail S5 "the write did not land after the operator answered y"; return 1; }
    # Both explicit-ask sessions are read back through the CLI.
    for r in "$p/deny_root" "$p/allow_root"; do
        WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$r" --session chat \
            > "$r.events" 2>&1
        python3 - "$r.events" <<'PY2' || { fail S5 "wisp events projected no ask decision for $r"; return 1; }
import base64, json, sys
seen = []
for line in open(sys.argv[1], errors='replace'):
    try:
        rec = json.loads(line)
    except Exception:
        continue
    try:
        seen.append(base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace'))
    except Exception:
        pass
sys.exit(0 if any('ByAsk' in t for t in seen) else 1)
PY2
    done
    if [ ! -e "$p/proj/allow.md" ]; then
        if journal "$p/allow_root" | grep -q 'tool=fs/write'; then
            fail S5 "an approved write was admitted but did not land"
            return 1
        fi
        miss S5 "the model never attempted the approved write"
        return 2
    fi
    journal "$p/allow_root" | grep -q 'AllowedByAsk' ||
        { fail S5 "the approval was not recorded as AllowedByAsk"; return 1; }
    # Default allow: the write proceeds, recorded as AllowedByPolicy, and
    # no question is ever put to the operator.
    mkdir -p "$p/allow2_root"
    run_chat "$p/proj" "$p/allow2_root" \
        'Create allowed2.md with content: default-allow\n/quit\n' "$p/allow2_out"
    if [ ! -e "$p/proj/allowed2.md" ]; then
        if journal "$p/allow2_root" | grep -q 'tool=fs/write'; then
            fail S5 "the default-allow write was admitted but did not land"
            return 1
        fi
        miss S5 "the model never attempted the default-allow write"
        return 2
    fi
    journal "$p/allow2_root" | grep -q 'AllowedByPolicy' ||
        { fail S5 "the default-allow write was not recorded as AllowedByPolicy"; return 1; }
    if grep -qiE '\[y/n\]' "$p/allow2_out" "$p/allow2_out.err" 2>/dev/null; then
        fail S5 "the default-allow write still asked a question"
        return 1
    fi
    events_hold "$p/allow2_root" 'AllowedByPolicy' ||
        { fail S5 "wisp events does not project the default-allow decision"; return 1; }
    pass S5
}

scenario_R1() {
    local p; p=$(make_project R1) || { fail R1 "fixture"; return 1; }
    # A live session that journals a fact, then is killed without ever
    # exiting cleanly. The kill waits for the fact to be durable — a kill
    # before that would leave nothing to resume and prove nothing.
    mkfifo "$p/stdin"
    # `exec` so the background pid *is* the surface: a `timeout` wrapper
    # would survive the kill and keep the session kernel lock, and every
    # later open of this root would fail with "lock held".
    ( cd "$p/proj" && exec env WISP_CREDENTIALS_FILE="$STORE" "$WISP" chat "$p/root" \
        < "$p/stdin" > "$p/live" 2>&1 ) &
    local chat_pid=$!
    exec 9> "$p/stdin"
    printf 'Remember: my favourite colour is chartreuse.\n' >&9
    local waited=0 journalled=no
    while [ "$waited" -lt 120 ]; do
        if journal "$p/root" 2>/dev/null | grep -q 'chartreuse'; then
            journalled=yes
            break
        fi
        sleep 1
        waited=$((waited + 1))
    done
    kill -9 "$chat_pid" 2>/dev/null
    # Snapshot what the killed session had already journalled: this is the
    # transcript the replay must reproduce byte for byte.
    local pre_ok=0
    for _ in 1 2 3 4 5; do
        if WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat \
            > "$p/pre-events" 2>/dev/null && python3 -c '
import base64, json, sys
hits = 0
for line in open(sys.argv[1], errors="replace"):
    try:
        rec = json.loads(line)
        hits += base64.b64decode(rec.get("payload") or "").decode("utf-8", "replace").count("chartreuse")
    except Exception:
        pass
sys.exit(0 if hits else 1)
' "$p/pre-events"; then
            pre_ok=1; break
        fi
        sleep 1
    done
    [ "$pre_ok" = 1 ] || { miss R1 "the killed session journalled no fact to replay"; return 2; }
    exec 9>&-
    wait "$chat_pid" 2>/dev/null
    [ "$journalled" = "yes" ] ||
        { fail R1 "the fact was never journalled in 120s, so nothing was resumed"; return 1; }
    local turns_before; turns_before=$(journal "$p/root" | grep -c 'loop-turn-v0')
    # The specified resume path: top-level `wisp resume`, which opens the
    # session's journal read-write, replays it, and appends its own run.
    if ! WISP_CREDENTIALS_FILE="$STORE" timeout 200 "$WISP" resume --headless \
        "$p/root" chat > "$p/resume" 2> "$p/resume.err"; then
        fail R1 "wisp resume refused the killed session: $(tr '\n' ' ' < "$p/resume.err" | head -c 160)"
        return 1
    fi
    grep -q 'outcome=Some(Completed)' "$p/resume" ||
        { fail R1 "the resumed run did not complete: $(head -c 120 "$p/resume")"; return 1; }
    # `replayed=` is deliberately *not* asserted here. It counts the whole
    # journal at print time, and every run appends seven events of its own,
    # so R1's `replayed=9` is the 2 records the killed session left plus this
    # run's 7. A threshold on it can therefore only show that at least one
    # prior record exists — never that the whole prior projection came back.
    # That is asserted below: the pre-kill projection is the byte-identical
    # prefix of the post-resume one, the killed fact survives in the journal
    # exactly once, and the turn chain accounts for every marker.

    # Prior context continues: the next turn answers from the replayed
    # history, which the resume line says was loaded.
    run_chat "$p/proj" "$p/root" 'What is my favourite colour? Reply with the colour only.\n/quit\n' "$p/after"
    # Prior context continues: the answer after the resume has to use the
    # fact. The journal is the authority here — the plain surface
    # sometimes settles a blank line while the journal holds the answer
    # (recorded in the review document), and this asserts the model's
    # answer, not the terminal's rendering of it.
    if ! grep -qi 'chartreuse' "$p/after" && ! jlast "$p/root" | grep -qi 'chartreuse'; then
        miss R1 "the turn after resume did not use the fact: stdout '$(tr '\n' ' ' < "$p/after" | head -c 80)' journal '$(jlast "$p/root" | head -c 80)'"
        return 2
    fi
    # Replay equality: the journal projection carries the fact, and the
    # resumed turn appended exactly one turn marker.
    WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat \
        > "$p/events" 2>&1 || { fail R1 "events could not read the resumed journal"; return 1; }
    # Byte-for-byte: every event the killed session had written must
    # reappear in the same order with the same bytes, so the replay's tail
    # is an append-only continuation of it. A rewritten, reordered or
    # dropped record fails here.
    python3 - "$p/pre-events" "$p/events" <<'PY2' || { fail R1 "the replay is not a byte-identical continuation of the killed session"; return 1; }
import sys
pre = open(sys.argv[1], 'rb').read()
post = open(sys.argv[2], 'rb').read()
sys.exit(0 if post.startswith(pre) and len(post) > len(pre) else 1)
PY2
    python3 - "$p/events" <<'PY2' || { fail R1 "the replay does not carry the fact"; return 1; }
import base64, json, sys
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        text = base64.b64decode(json.loads(line).get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if 'chartreuse' in text:
        sys.exit(0)
sys.exit(1)
PY2
    # Exact turn accounting, not a floor. `>=` accepted both a resume that
    # added no turn and one that added it twice, and a hard-coded total is
    # wrong too: a marker is per *loop* turn, so a tool call makes one
    # exchange write several. The two invariants that hold every run:
    #   * the chain is contiguous — turns 1..N with no repeat and no gap,
    #     each parented by the previous marker (catches a doubled turn and
    #     a dropped one);
    #   * the resume delivered the turns its own line reported, plus the
    #     continuation turn asked for below (catches a resume that wrote
    #     fewer markers than it claimed).
    local rows; turn_rows "$p/root" > "$p/turns"
    local count; count=$(wc -l < "$p/turns")
    local reported; reported=$(sed -n 's/.*turns=\([0-9][0-9]*\).*/\1/p' "$p/resume" | head -n1)
    [ -n "$reported" ] || { fail R1 "the resume line did not report how many turns it ran"; return 1; }
    turn_accounting_ok "$p/turns" "$turns_before" "$reported"
    case $? in
        0) ;;
        1) fail R1 "the turn chain repeats a turn, leaves a gap, or re-parents one: $(tr '\n' ' ' < "$p/turns" | head -c 160)"; return 1 ;;
        *) fail R1 "the resume reported $reported turn(s) and one continuation turn, but only $count marker(s) exist after $turns_before: a resume turn is missing"; return 1 ;;
    esac
    # The resume's own marker is the one before the continuation turn, and
    # it has to say the run completed — a marker that merely exists proves
    # a turn was written, not that the resumed run finished.
    [ "$(awk -v n="$((turns_before + reported))" 'NR == n { print $4 }' "$p/turns")" = completed ] ||
        { fail R1 "the resume's own turn did not record outcome=completed: $(sed -n "$((turns_before + reported))p" "$p/turns" | head -c 100)"; return 1; }
    local fact_count; fact_count=$(python3 - "$p/events" <<'PY2'
import base64, json, sys
n = 0
for line in open(sys.argv[1], errors='replace'):
    try:
        rec = json.loads(line)
    except Exception:
        continue
    try:
        text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
        # One *user* record, not one word: the reply names the colour too,
        # so counting the word would confuse an echo with a duplicate turn.
        if 'chat-user-v0' in text and 'chartreuse' in text:
            n += 1
    except Exception:
        pass
print(n)
PY2
)
    [ "${fact_count:-0}" -eq 1 ] ||
        { fail R1 "the pre-kill fact appears ${fact_count:-0} times in the replay, expected exactly once"; return 1; }
    pass R1
}

scenario_R2() {
    local p; p=$(make_project R2) || { fail R2 "fixture"; return 1; }
    run_chat "$p/proj" "$p/root" \
        'Say exactly: first-answer\nSay exactly: second-answer\n/quit\n' "$p/live"
    grep -v '^ *$' "$p/live" > "$p/live_replies"
    [ -s "$p/live_replies" ] || { fail R2 "the live session printed no replies"; return 1; }
    local live_count; live_count=$(wc -l < "$p/live_replies")
    # The replay projection must equal what the live surface printed, line
    # for line — live output against the journal's projection, not the
    # journal against itself.
    WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat \
        > "$p/events" 2>&1 || { fail R2 "events could not read the session"; return 1; }
    python3 - "$p/events" > "$p/replay_replies" <<'PY2' || { fail R2 "the projection could not be read"; return 1; }
import base64, json, sys
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
        text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if rec.get('kind') == 'message' and text.strip() and not text.startswith(('denied ', 'allow ', 'wisp: ')):
        print(text.strip())
PY2
    # A surface that printed a *blank* line for a settled answer is the
    # open observation recorded in the review document, not a replay
    # fault: the journal holds the reply and the terminal does not. That
    # is a miss (retried); a replay that differs in *content* is a defect.
    if ! diff -u "$p/live_replies" "$p/replay_replies" > "$p/diff" 2>&1; then
        if grep -q '^+[^+]' "$p/diff"; then
            miss R2 "the surface printed fewer replies than the journal holds (the known blank-line symptom): $(grep -c '^+[^+]' "$p/diff") journal-only line(s)"
            return 2
        fi
        fail R2 "the replay differs from the live transcript: $(tr '\n' ' ' < "$p/diff" | head -c 200)"
        return 1
    fi
    # Reopening the finished session: the surface's own resume line has to
    # agree with what the live session recorded, and it must add exactly its
    # own resumed turn — no duplicate and no dropped turn.
    local turns_before; turns_before=$(journal "$p/root" | grep -c 'loop-turn-v0')
    if ! WISP_CREDENTIALS_FILE="$STORE" timeout 200 "$WISP" resume --headless \
        "$p/root" chat > "$p/second" 2> "$p/second.err"; then
        fail R2 "wisp resume refused the finished session: $(tr '\n' ' ' < "$p/second.err" | head -c 160)"
        return 1
    fi
    grep -q 'outcome=Some(Completed)' "$p/second" ||
        { fail R2 "the resumed run did not complete: $(head -c 120 "$p/second")"; return 1; }
    # The replay's *output*: `wisp events` after the reopen, not the journal
    # the reopen read. The earlier comparison used the pre-reopen
    # projection — the replay's input — so a reopen that reordered or
    # rewrote the recorded records could still pass.
    WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat \
        > "$p/events_after" 2>&1 || { fail R2 "events could not read the reopened session"; return 1; }
    # Byte-for-byte: everything the pre-reopen projection held must reappear
    # first, unchanged, so the reopened projection is an append-only
    # continuation of it. The reopen's own scripted messages may follow.
    python3 - "$p/events" "$p/events_after" <<'PY2' || { fail R2 "the reopened projection is not a byte-identical continuation of the pre-reopen journal"; return 1; }
import sys
pre = open(sys.argv[1], 'rb').read()
post = open(sys.argv[2], 'rb').read()
sys.exit(0 if post.startswith(pre) and len(post) > len(pre) else 1)
PY2
    # The resume line's `kinds` list is the replay's own record sequence:
    # the pre-reopen kinds must be its prefix. `replayed=19` alone proves
    # nothing — it counts the prior records *plus* the run's own seven.
    python3 - "$p/events" "$p/second" <<'PY2' || { fail R2 "the replayed kinds are not the pre-reopen projection's kinds as a prefix"; return 1; }
import json, re, sys
kinds = []
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        kinds.append(json.loads(line).get('kind'))
    except Exception:
        continue
text = open(sys.argv[2], errors='replace').read()
m = re.search(r'kinds=(\[.*?\])', text, re.S)
if not m:
    sys.exit(1)
listed = json.loads(m.group(1))
sys.exit(0 if listed[:len(kinds)] == kinds else 1)
PY2
    # And the live replies are the prefix of what the reopened projection
    # replays: the reopen appends its own scripted messages, so equality is
    # not the contract — the live transcript must be replayed first, in
    # order, before anything the reopen adds.
    python3 - "$p/events_after" "$p/live_replies" <<'PY2' || { fail R2 "the replayed messages do not start with what the live surface printed"; return 1; }
import base64, json, sys
replayed = []
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        rec = json.loads(line)
        text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if rec.get('kind') == 'message' and text.strip() and not text.startswith(('denied ', 'allow ', 'wisp: ')):
        replayed.append(text.strip())
live = [l.rstrip('\n') for l in open(sys.argv[2], errors='replace') if l.strip()]
sys.exit(0 if replayed[:len(live)] == live else 1)
PY2
    [ "$(wc -l < "$p/replay_replies")" -eq "$live_count" ] ||
        { fail R2 "the projection holds a different number of replies than the live surface printed"; return 1; }
    local turns_after; turns_after=$(journal "$p/root" | grep -c 'loop-turn-v0')
    # Reopening appends exactly its own resumed run and no more: the two
    # recorded turns are replayed untouched (compared above, byte for
    # byte) and the resume adds one turn of its own. Anything else is a
    # duplicated or dropped turn.
    [ "$turns_after" -eq "$((turns_before + 1))" ] ||
        { fail R2 "reopening added $((turns_after - turns_before)) turns, expected exactly its own resumed run: $turns_before -> $turns_after"; return 1; }
    pass R2
}

scenario_C1() {
    local p; p=$(make_project C1) || { fail C1 "fixture"; return 1; }
    # A conversation long enough that the compactor has a real range to
    # cover: several exchanges plus tool work.
    # The codeword is ephemeral: it is never written to any file, so only
    # the model's own compacted history can supply it afterwards. It is
    # gated below, but only on the post-compaction turn, and a missing
    # word is a miss/retry — never a product failure — because whether the
    # model repeats a remembered fact is model behaviour.
    local prompt='Remember the codeword PURPLE-LANTERN.'
    prompt="$prompt\nRead README.md and reply with the number of lines only."
    prompt="$prompt\nCreate memo.md with exactly: ALPHA-ONE"
    prompt="$prompt\nSay exactly: MEMO-SAVED"
    prompt="$prompt\n/compact"
    # One combined question, so both facts are in the final reply: the
    # ephemeral codeword (only the compacted history has it) and the file
    # fact.
    prompt="$prompt\nReply on one line as: codeword=<the word> lines=<number of lines in README.md>"
    prompt="$prompt\n/quit\n"
    run_chat "$p/proj" "$p/root" "$prompt" "$p/out"
    local compact; compact=$(jcompact "$p/root")
    [ -n "$compact" ] || { miss C1 "no compaction recorded (the conversation never became eligible)"; return 2; }
    # The coverage must name exactly the records it covered: every
    # sequence in [first, last] that is a conversation record (a user
    # fact, an assistant message, a usage or a call) has to be inside the
    # span, and the span must start at the conversation's first record.
    python3 - "$p/root" "$compact" <<'PY2' || { fail C1 "the coverage does not match the conversation: $compact"; return 1; }
import base64, glob, json, os, re, sys
root, spec = sys.argv[1], sys.argv[2]
first = int(re.search(r'first=(\d+)', spec).group(1))
last = int(re.search(r'last=(\d+)', spec).group(1))
size = int(re.search(r'bytes=(\d+)', spec).group(1))
seqs = {}
for path in sorted(glob.glob(os.path.join(root, 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        try:
            text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
        except Exception:
            text = ''
        seqs[rec.get('sequence')] = (rec.get('kind'), text)
conversation = [
    seq for seq, (kind, text) in seqs.items()
    if kind in ('message', 'usage', 'call_admitted', 'call_settled')
    or 'chat-user-v0' in text
]
if not conversation:
    sys.exit(1)
covered = [seq for seq in conversation if first <= seq <= last]
# The span must begin at the conversation's first record, cover a proper
# prefix of it, and the byte count must be positive.
# Exact coverage: the span starts at the conversation's first record and
# stops before the last one, so the post-compaction turn is provably
# outside it.
# Past the threshold: compaction is operator-requested (/compact), so the
# gate is that the conversation was long enough to be worth compacting —
# at least five conversation records — and that the span actually covers
# a proper prefix of them.
sys.exit(0 if (first == min(conversation) and last < max(conversation)
               and len(covered) > 1 and len(conversation) >= 5
               and size > 0) else 1)
PY2
    # The covered range must be substantial, not a two-line exchange: the
    # compaction has to have reclaimed more than twice the summary's own
    # 32 KiB reserve (crates/cli/src/summary.rs SUMMARY_RESERVE_BYTES),
    # the room the summary call keeps for itself. A short conversation
    # cannot reach it, so this is what "past the threshold" means here.
    local covered; covered=$(grep -o 'bytes=[0-9]*' <<<"$compact" | tail -n 1 | cut -d= -f2)
    # Wisp has no numeric auto-compaction threshold: `/compact` is
    # operator-invoked, and `bytes=` measures only the message text the
    # summary read — tool results are not counted, so a history full of
    # 36 KiB reads still compacts 515 bytes. That is recorded, not gated;
    # the product assertions are the exact range, the model-written
    # summary and the projection.
    echo "OBS C1 compacted range: ${covered:-0} bytes (message text only; tool results are not counted)"
    # The post-compaction turn must still have the history's ephemeral
    # fact: the codeword was never written to a file, so a correct answer
    # can only come from the compacted context. Not repeating it is model
    # behaviour — a miss, retried — never a product failure.
    # Cross-check the compaction through the CLI: `wisp events` projects
    # the same compaction record from the journal.
    if ! journal "$p/root" | grep -q 'loop-compact-v0'; then
        # The record is read again here rather than reused, so a journal
        # that changed under the run is reported instead of assumed.
        fail C1 "the compaction record vanished between the read and the projection"
        return 1
    fi
    local events_out
    events_out=$(WISP_CREDENTIALS_FILE="$STORE" timeout 120 "$WISP" events --dir "$p/root" --session chat 2>&1)
    # Payloads are base64 in the projection, so decode before looking.
    python3 - "$events_out" <<'PY2' || { fail C1 "wisp events projected no compaction or conversation: $(head -c 120 <<<"$events_out")"; return 1; }
import base64, json, sys
seen = []
for line in sys.argv[1].splitlines():
    try:
        rec = json.loads(line)
    except Exception:
        continue
    payload = rec.get('payload') or ''
    try:
        text = base64.b64decode(payload).decode('utf-8', 'replace')
    except Exception:
        text = ''
    seen.append(text)
# The projection must carry the compaction record and the conversation it
# covered.
sys.exit(0 if (any('loop-compact-v0' in t for t in seen)
               and any('chat-user-v0' in t for t in seen)) else 1)
PY2
    # The summary is written by the model. The no-model path writes a
    # ledger instead ("factual coverage: …"), so a payload that is not
    # that, and that carries real prose, is the model's own text.
    python3 - "$p/root" <<'PY2' || { fail C1 "the compaction payload is not a model-written summary"; return 1; }
import base64, glob, json, os, re, sys
for path in sorted(glob.glob(os.path.join(sys.argv[1], 'segments', '*.wispj'))):
    for m in re.finditer(rb'\{"branch".*?\}(?=\x00|\Z)', open(path, 'rb').read(), re.S):
        try:
            rec = json.loads(m.group(0))
        except Exception:
            continue
        try:
            text = base64.b64decode(rec.get('payload') or '').decode('utf-8', 'replace')
        except Exception:
            continue
        if 'loop-compact-v0' not in text:
            continue
        body = text.split('\n', 1)[1] if '\n' in text else ''
        if 'factual coverage:' in body:
            sys.exit(1)  # the no-model ledger, not a summary
        sys.exit(0 if len(body.strip()) > 20 else 1)
sys.exit(1)
PY2
    # Post-compaction context, read from the turn after `compacted:` only.
    # The whole transcript is the wrong place to look: the first turn says
    # the codeword, so a model that echoes it there would satisfy a grep on
    # the file even after losing every trace of it.
    local after; after=$(awk '/compacted:/{seen=1; next} seen && NF{print; exit}' "$p/out")
    printf '%s' "$after" | grep -qE '(^|[^0-9])3([^0-9]|$)' ||
        { miss C1 "the post-compaction turn lost the file fact (got '${after:0:60}')"; return 2; }
    # The ephemeral fact must appear in that same post-compaction turn: it
    # was never written to any file, so only the compacted history can
    # supply it. Missing it is model behaviour, retried — the product-side
    # assertions above (exact coverage, model-written summary, projection)
    # are what this scenario holds Wisp to.
    printf '%s' "$after" | grep -q 'PURPLE-LANTERN' ||
        { miss C1 "the post-compaction turn lost the ephemeral codeword (got '${after:0:80}')"; return 2; }
    pass C1
}

scenario_M1() {
    local p; p=$(make_project M1) || { fail M1 "fixture"; return 1; }
    mkdir -p "$p/home/.config/wisp"
    printf 'plugins.allow = demo-plugin\n' > "$p/home/.config/wisp/config"
    chmod 600 "$p/home/.config/wisp/config"
    export HOME="$p/home"
    local E="$WISP"
    local bad=""

    # plugin install AND enable, for real. A source that carries its own
    # `wisp-plugin.json` (and no [package.metadata.wisp] section) is
    # installed from that manifest, so it can carry a static ABI-v0
    # descriptor — which is what `enable` requires. Both steps must
    # succeed: a refusal is a failure, not a pass.
    mkdir -p "$p/plugin"
    printf '[package]\nname = "demo-plugin"\nversion = "0.1.0"\n' > "$p/plugin/Cargo.toml"
    printf '#!/bin/sh\nexit 0\n' > "$p/plugin/run.sh"
    chmod 755 "$p/plugin/run.sh"
    local plugin_sha; plugin_sha=$(sha256sum "$p/plugin/run.sh" | cut -d' ' -f1)
    python3 - "$p/plugin/wisp-plugin.json" "$plugin_sha" <<'PY'
import json, sys
json.dump({
    "name": "demo-plugin", "version": "0.1.0", "entry": "run.sh",
    "files": [{"path": "run.sh", "sha256": sys.argv[2]}],
    "abi": {"protocol": "v0",
            "contributions": [{"kind": "tool", "name": "demo/echo"}],
            "tools": [{"name": "demo/echo", "description": "echo the input",
                       "params": {"required": [], "optional": []}}],
            "args": []},
}, open(sys.argv[1], 'w'))
PY
    ( cd "$p/proj" && timeout 300 "$E" plugin add "$p/plugin" --name demo-plugin \
        > "$p/plugin-add.out" 2>&1 ) || bad="$bad plugin-add"
    grep -q 'installed plugin demo-plugin 0.1.0' "$p/plugin-add.out" || bad="$bad plugin-installed"
    ( cd "$p/proj" && timeout 120 "$E" plugin list > "$p/plugin-list.out" 2>&1 ) || bad="$bad plugin-list"
    grep -q 'abi=v0' "$p/plugin-list.out" || bad="$bad plugin-abi"
    # Enable must actually enable it.
    ( cd "$p/proj" && timeout 120 "$E" plugin enable demo-plugin > "$p/plugin-enable.out" 2>&1 ) ||
        bad="$bad plugin-enable"
    grep -q 'enabled plugin demo-plugin' "$p/plugin-enable.out" || bad="$bad plugin-enabled"
    ( cd "$p/proj" && timeout 120 "$E" plugin list > "$p/plugin-list2.out" 2>&1 ) || bad="$bad plugin-list2"
    grep -qE 'demo-plugin[[:space:]]+0\.1\.0[[:space:]]+enabled' "$p/plugin-list2.out" || bad="$bad plugin-enabled-list"
    rm -rf "$p/proj/.wisp-plugins"

    # mcp probe against the repo's stdio fixture.
    timeout 120 "$E" mcp probe -- "$ROOT/target/debug/fixture-mcp" > "$p/mcp.out" 2>&1 ||
        bad="$bad mcp"
    grep -q 'fixture-mcp negotiated' "$p/mcp.out" || bad="$bad mcp-negotiate"

    # skills: install a skill with a declared tool, list it, run it.
    mkdir -p "$p/skill1"
    cat > "$p/skill1/SKILL.md" <<'MD'
---
name: demo-skill
description: demo skill for the harness
tools:
  - name: upper
    description: Echo the input back.
    run: upper.sh
---
Demo.
MD
    printf '#!/bin/sh\ncat\n' > "$p/skill1/upper.sh"
    chmod 755 "$p/skill1/upper.sh"
    ( cd "$p/proj" && timeout 120 "$E" skills install "$p/skill1" > "$p/skills.out" 2>&1 ) ||
        bad="$bad skills-install"
    grep -q 'installed skill demo-skill' "$p/skills.out" || bad="$bad skills-installed"
    grep -q '1 catalog tool(s)' "$p/skills.out" || bad="$bad skills-catalog"
    ( cd "$p/proj" && timeout 120 "$E" skills list > "$p/skills-list.out" 2>&1 ) || bad="$bad skills-list"
    grep -q 'demo-skill' "$p/skills-list.out" || bad="$bad skills-listed"
    ( cd "$p/proj" && timeout 180 "$E" skills run demo-skill upper --params '{"text":"hello"}' \
        > "$p/skills-run.out" 2>&1 ) || bad="$bad skills-run"
    grep -q 'hello' "$p/skills-run.out" || bad="$bad skills-ran"

    # share: keygen, trust the public half, export, verify, import.
    timeout 120 "$E" share keygen --out "$p/sign.key" > "$p/share.out" 2>&1 || bad="$bad share-keygen"
    timeout 120 "$E" share trust-add "$p/sign.key.pub" > "$p/share-trust.out" 2>&1 || bad="$bad share-trust-add"
    ( cd "$p/proj" && timeout 120 "$E" share export --key "$p/sign.key" --out "$p/catalog.wisp" --days 1 \
        > "$p/share-exp.out" 2>&1 ) || bad="$bad share-export"
    grep -q 'exported' "$p/share-exp.out" || bad="$bad share-exported"
    timeout 120 "$E" share verify --in "$p/catalog.wisp" > "$p/share-ver.out" 2>&1 || bad="$bad share-verify"
    grep -q 'verified' "$p/share-ver.out" || bad="$bad share-verified"
    ( cd "$p/proj" && timeout 120 "$E" share import --in "$p/catalog.wisp" \
        > "$p/share-imp.out" 2>&1 ) || bad="$bad share-import"
    grep -q 'import' "$p/share-imp.out" || bad="$bad share-imported"

    # queue: two items, headless.
    printf 'q1\tsay one\nq2\tsay two\n' > "$p/queue.txt"
    ( cd "$p/proj" && timeout 400 "$E" queue run "$p/queue.txt" --session-root "$p/qroot" \
        > "$p/queue.out" 2>&1 ) || bad="$bad queue-run"
    grep -q '2 completed, 0 failed' "$p/queue.out" || bad="$bad queue-counts"

    # fleet: two sessions, one turn each.
    ( cd "$p/proj" && timeout 400 "$E" fleet run --dir "$p/froot" --sessions 2 --turns 1 \
        > "$p/fleet.out" 2>&1 ) || bad="$bad fleet-run"
    [ "$(grep -cE '^s-[0-9]+ opened' "$p/fleet.out" || true)" -eq 2 ] || bad="$bad fleet-rows"
    [ "$(grep -cE 'settled=[0-9]+ failed=[0-9]+' "$p/fleet.out" || true)" -eq 2 ] || bad="$bad fleet-counts"

    # events --follow has to observe a run that is *happening*. A root
    # holding two sessions is refused ("foreign session in history"), so
    # the follower gets a single-session root: one turn opens it, the
    # follower starts, and a second turn journals while it watches.
    run_exec "$p/proj" "$p/froot1" "say follow-one" "$p/follow-src" >/dev/null 2>&1 ||
        bad="$bad follow-seed"
    timeout 60 "$E" events --dir "$p/froot1" --session chat --follow > "$p/follow.out" 2>&1 &
    local follow_pid=$!
    sleep 2
    run_exec "$p/proj" "$p/froot1" "say follow-two" "$p/follow-src2" >/dev/null 2>&1 ||
        bad="$bad follow-second"
    sleep 2
    kill "$follow_pid" 2>/dev/null
    wait "$follow_pid" 2>/dev/null
    grep -q 'session-events-v0' "$p/follow.out" || bad="$bad events-follow"
    python3 -  "$p/follow.out" <<'PY' || bad="$bad events-followed-new"
import base64, json, sys
for line in open(sys.argv[1], 'rb'):
    line = line.strip()
    if not line:
        continue
    try:
        text = base64.b64decode(json.loads(line).get('payload') or '').decode('utf-8', 'replace')
    except Exception:
        continue
    if 'follow-two' in text:
        sys.exit(0)
sys.exit(1)
PY

    unset HOME
    [ -z "$bad" ] || { fail M1 "failed:$bad"; return 1; }
    pass M1
}

# Probe the gateway until the free window reopens, at most `polls`
# five-minute intervals. Bounded on purpose: a harness that waits
# forever would hide a real outage.
wait_for_quota() {
    local polls=$1 i
    for i in $(seq 1 "$polls"); do
        sleep 300
        if ( cd "$WORK" && WISP_CREDENTIALS_FILE="$STORE" timeout 60 "$WISP" exec \
                "$WORK/quota-probe-$i" "reply with exactly: ok" >/dev/null 2>&1 ); then
            return 0
        fi
        echo "  still limited after $((i * 5)) min" >&2
    done
    return 1
}

# --- run -------------------------------------------------------------------
if ! selftest; then
    echo "FAIL selftest the journal outcome decoder is wrong; refusing to report a matrix" >&2
    [ -z "$KEEP" ] && rm -rf "$WORK"
    exit 1
fi
echo "PASS selftest (Settled accepted; Failed and Unknown rejected)" >&2

selected=${*:-S1 S2 S3 S4 S5 R1 R2 C1 M1}
status=0
for scenario in $selected; do
    if ! declare -F "scenario_$scenario" >/dev/null; then
        echo "FAIL $scenario unknown scenario (known: S1 S2 S3 S4 S5 R1 R2 C1 M1)"
        status=1
        continue
    fi
    # A model miss is retried, up to three attempts in total; a product
    # failure never is. A weak model sometimes writes a tool call as
    # prose — `<tool_call name="functions.tool/shell">` — and that is a
    # miss, not a defect, so it gets another try. When every attempt
    # misses, the scenario is reported clearly as failed rather than
    # dropped silently.
    attempt=1
    while :; do
        "scenario_$scenario"
        verdict=$?
        [ "$verdict" -eq 0 ] && break
        [ "$verdict" -ne 2 ] && break
        [ "$attempt" -ge 3 ] && break
        attempt=$((attempt + 1))
        echo "  $scenario: the model missed (not a product failure); attempt $attempt" >&2
        rm -rf "$WORK/$scenario"
    done
    if [ "$verdict" -eq 0 ]; then
        continue
    fi
    if [ "$verdict" -eq 2 ]; then
        echo "FAIL $scenario the model missed on all $attempt attempts; no product assertion was exercised"
        status=1
        continue
    fi
    # A quota hit is not a scenario failure. A full matrix run is more
    # than one free-tier window's worth of calls, so the harness waits
    # for the window and retries the scenario once. Bounded: the wait
    # gives up after the number of five-minute polls below and the
    # scenario is then reported honestly rather than retried forever.
    if grep -rqs '429\|Rate limit exceeded' "$WORK/$scenario" 2>/dev/null; then
        echo "  $scenario: the free quota ran out; waiting for the window (up to 45 min)…" >&2
        if wait_for_quota 9; then
            echo "  $scenario: quota is back; retrying" >&2
            rm -rf "$WORK/$scenario"
            if "scenario_$scenario"; then
                continue
            fi
        else
            echo "SKIP: the free model quota stayed closed for 45 min during $scenario" >&2
        fi
    fi
    status=1
done

if [ -z "$KEEP" ]; then
    rm -rf "$WORK"
fi
exit "$status"
