# pi-like overhaul review — goal 20261010094226-folic6

Goal: `20261010094226-folic6`. Operator decision ("Screenshots approved —
close the goal — continue on this path.") with "go" recorded the same
turn.

## Review artifacts (post-fix, audited build)

- `docs/reviews/fresh-first-paint.png` — fresh first-start of the
  audited binary: one `startup:` summary line, a `you:` line, an
  empty transcript between the question and the composer, the
  bordered composer with its `/` placeholder, and the grouped
  status strip at the bottom. **80x24** — the default terminal
  frame.
- `docs/reviews/long-resumed-session.png` — long resumed session
  with the bracket intact: the `sys: resumed session history from
  journal` frame on row 0, the `sys: restored 11 user line(s), 11
  assistant turn(s), 0 summar(ies) from journal` counts notice on
  row 1, the `sys: restored history is longer than one screen —
  /compact folds older turns into a summary` pointer on row 2, then
  the full eleven user/assistant pairs, the `shell done` tool row,
  the composer, and the status line. **80x50** — taller than 24 so
  the bracket survives the scroll; a real 24-row terminal would
  scroll the bracket off the top, which is exactly the condition
  the nudge exists to flag.

Both PNGs are rendered by the same `draw_in` pipeline the goldens
use (`crates/tuilib/src/render.rs::draw_in` over
`frontend::view::SessionView`), dumped to a TSV by
`crates/tuilib/tests/screenshot_review.rs`, and rasterised to PNG
by `scripts/screenshot_review.py` with PIL + FreeMono. No hand-staged
mock frames; the buffer is the real surface.

To regenerate:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```

## Findings the surface review confirmed

1. Fresh first paint: one `startup:` summary line, no resume frame,
   status strip with no mid-word clip — visible to the operator and
   recorded in `docs/reviews/stale-screenshot-diagnosis.md`.
2. Resumed session: a long wall now points at `/compact` instead of
   dumping the transcript unbounded; the resume frame still brackets
   restored history.
3. Width-aware strip: a narrow window drops whole fields before
   mid-word clipping. The `startup-narrow` golden pins the 60-column
   fit; the palette test pins the drop order.

The two prerequisite diagnostics the goal's task 1 surfaced are
captured in the diagnosis doc: the previous shots showed journaled mock
replay, not a stale binary, and that drives the resumed-transcript
scope of the redesign.

## Build provenance for the rendered surface

The Buffer the PNGs come from is the audited binary at
`target/debug/wisp` (commit `556225d2` when the dumps were taken; the
review doc was last touched at `0c28099`). The TSV and PNG both
bypass tmux entirely — the ratatui `TestBackend` produces a pixel
grid from the same view model the operator sees — which is why the
PNG matches the actual frame, not whatever the terminal emulator
chose to do that day.
