# Stale-screenshot diagnosis — pi-like overhaul, task 1

Operator screenshots `Screenshot_20261010_005807.png`,
`Screenshot_20261010_031344.png`, and `Screenshot_20261010_104037.png`
show `wisp: switched model smoke-model → smoke-model` after `you: hey`,
and were read as pre-parity output from a stale binary.

## Finding: not a stale binary — journaled model output

1. `you:`, `wisp:`, `sys:` are Wisp's own role tags
   (`wisp-frontend/src/view.rs`, `Role::tag`). So `you: hey` is a user
   turn (the operator typed "hey") and `wisp: switched model
   smoke-model → smoke-model` is an assistant turn: the model
   (loopback `smoke-model`) OUTPUT that string.
2. No wisp source in this repo's full history ever printed it: every
   revision back to the initial commit formats switch notices with
   ASCII `->`, and the audited build answers same-model switches with
   `model {id} already active`. Verified with
   `git show <oldest>:crates/cli/src/session.rs | grep`.
3. It replays on every open because it is journaled history, replayed
   verbatim by design (`a_reopened_session_shows_the_lines_the_live_one_did`).
   Rebuilds cannot remove it — only a new session root (or `/new`) does.
4. The installed binary IS the audited build: `~/.local/bin/wisp`
   resolves to `target/debug/wisp` at commit `f81a6e26`, and the binary
   contains the audited strings (`already active`, resume probe). No
   wisp process predates the rebuild; there is no release binary and no
   second install.

## Consequence for the plan

There is no stale binary to chase. What "still looks the same" really
is: resumed sessions replay the full transcript wall (doc dumps, old
turns, old mock replies) above the new chrome. The pi-like overhaul
therefore centers on the resumed-transcript experience — framing and
collapsing old history — not on re-laying the fresh first paint, which
live captures (`/tmp/wisp-first-look-fix/frame.txt`, real binary under
tmux 80x24) confirm already matches the audited goldens.

## Side observation (not this goal)

The loopback `smoke-model` mock emits Wisp-chrome-mimicking text
(`switched model … → …`), which confuses forensics and operators. Mock
wording is environment tooling, not the terminal surface; left as a
follow-up outside this goal.
