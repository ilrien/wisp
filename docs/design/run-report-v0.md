# Static run report (non-TUI surfaces) — spec

**Status:** landed. `/report` renders the live view's settled facts
and `wisp report [session-root] [--out <file>]` renders a finished
run's journal through the same renderer (`crate::report`).

## Problem

Without a single surface there is no one artifact showing what a run
did. The transcript lives in the view, per-call durations live in the
tool row (`ToolRow::took`, recorded and restored for the fullscreen
surface per
`../../archive/tui/retirement-20261029/docs/reviews/tui-parity-audit.md`
F8), approvals live as inline `[y/n]` questions plus `sys:` verdict rows,
and tokens/cost live in the usage ledger (`wisp usage`). `wisp replay` prints a
raw event census, not a rendered transcript. Line-CLI operators need one
static page per run: transcript, calls, durations, approvals, and spend.

## What it is

`wisp report` renders the settled state of a finished run as static text:

1. Header: session id/name, model, loadout, when the run settled, overall
   outcome (done / failed / cancelled).
2. Transcript: user and assistant text in order, plain, no escapes.
3. Calls: one row per settled call — tool name, arguments, outcome, and
   `Took …` from the measured `took` fact (the same duration format
   retained from the former TUI strip).
4. Results: shares the TUI's preview of the first three lines, with long lines
   abbreviated. The report shows the hidden-line count and total byte count.
   Full bytes stay in the
   journal/`export` JSONL.
5. Approvals: one row per approval — tool, scope, decision, policy source.
6. Spend: billed turns, tokens in/out, estimated cost (the `wisp usage`
   rows, scoped to this run).

## Constraints (non-negotiable)

- Pipes stay plain: the line loop's piped bytes are a contract
  (`docs/design/plain-cli-v0.md`). Pretty output goes to a terminal or
  to `--out <file>` only, never to a redirected stdout unasked.
- No new terminal library in the render path: the pretty printer reads
  the settled `ChatView`/journal, like `/copy` reads
  `last_assistant_text`/`last_result_text`. Static text first; colour is
  an optional terminal-only layer on top, never the content.
- Durations are facts at settle time: read `took`, never a clock at
  render time.

## Proof it shipped

- `docs/reviews/live-run-report.txt`: a checked-in sample report from a
  scripted fixture run (sleep call, approval, billed turn).
- Fixture: a test that settles a scripted run and asserts the report
  carries the call row with `Took`, the approval row, and the spend row.
- `bash scripts/verify.sh test` and `bash scripts/test-gates.sh` pass.
