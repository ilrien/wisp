# First-start review record — whole-TUI pi parity pass

Goal `20261010001548-5a95nd`, acceptance item: operator reviews a real
first-start screenshot before close.

## Operator decision

The operator reviewed the live first paint (`wisp tui` in a fresh empty
directory) and approved it. Recorded decision: **"First paint approved —
close the goal — continue on this path."**

## Corroborating capture

The frame below was captured from the shipped binary under tmux at
80x24 (the same mechanism as the `pty_surface` smoke gate: real binary,
real pseudo-terminal, fresh directory, no keys sent), after the
resume-frame repair described below. It shows what the operator
approved: one `startup:` summary line, an empty transcript, the composer
hint, and the grouped status strip.

```
sys: startup: model loopback/smoke-model; loadout coding (8 tools); docs none;
tools run without prompts; loadout writes + shell ask (destructive gate);
project trust undecided (/trust always|never); Wisp is not a sandbox — run
untrusted repos in a container
















┌──────────────────────────────────────────────────────────────────────────────┐
│/ for commands · Enter to send                                                │
└──────────────────────────────────────────────────────────────────────────────┘
loadout coding · loopback/smoke-model · trust undecided · policy allow+destructi
```

Provenance notes, so a future reader does not misread the frame:

- The model reads `loopback/smoke-model` because this machine has a
  loopback provider in its credentials file. A machine with no login
  shows `model none — echo fallback (`wisp login <provider>` first)`
  with provider/model `echo/local` in the strip — that is the shape the
  `startup` golden pins.
- The strip clips at 80 columns (`policy allow+destructi…`); the
  renderer emits the full grouped line and the terminal clips it. The
  full line is `loadout coding · loopback/smoke-model · trust undecided
  · policy allow+destructive-ask · startup ready · /help · y/n
  approvals`.
- No `resumed session history from journal` frame: this root had no
  journaled records. An earlier capture of this same procedure showed
  the frame firing on header-only segment files the loop writer
  bootstraps at open; `ChatSession::open` now probes for journaled
  records (early-exit `replay_session_dir`) instead of directory
  entries, with `fresh_open_shows_no_resume_frame` pinning the quiet
  first paint and `a_reopened_session_shows_the_lines_the_live_one_did`
  pinning the framed resume.
