# pi-like overhaul v2 — review record (goal 20261010140224-v61cu1)

Goal: replace the wrapped startup-summary wall and right-align the
model in the status strip; pin a literal fresh-vs-previous PNG pair
in `docs/reviews/`.

## Review artifacts (post-fix, audited build)

- `docs/reviews/fresh-first-paint.png` — the new welcome surface
  (80x24): a version and gestures line, a one-sentence description,
  the four inventory sections (`[Context]`, `[Skills]`, the command
  count, `[Extensions]`), the `[Model]` row with the `wisp login
  <provider>` pointer, the `[Status]` posture row, and the standing
  sandbox disclaimer on its own line. The composer hint sits below.
- `docs/reviews/previous-first-paint.png` — the retired surface
  (80x24): the wrapped `startup: ...` paragraph the operator
  reported as broken, with the same composer below. The status
  strip on this view is already the new right-aligned layout, so
  the pair isolates the first-paint change from the strip change.
- `docs/reviews/long-resumed-session.png` — long resumed session
  (80x50): unchanged from the prior review (the goal did not move
  the resume shape).

## Operator's reported complaints → where they land

| Complaint                                  | Where it is now                                              |
|--------------------------------------------|--------------------------------------------------------------|
| "the current start makes us look broken"   | Wall replaced with labeled sections; nothing wraps to a 3rd row |
| "the model selector is a mess"             | The live pair is rightmost in the strip; `/model` keeps the existing picker |
| "i still don't have a way to use ai"       | `[Model] none — echo fallback answers nothing; run \`wisp login <provider>\` to use a real AI` is on every unlogged first paint; the same pointer is appended to the live row so a box whose only provider is a local mock still names the fix |

## How the PNGs were made

Same pipeline as the prior review:
`crates/tuilib/tests/screenshot_review.rs` builds the view with the
same `draw_in` path the goldens use, dumps the Buffer to a TSV, and
`scripts/screenshot_review.py` paints the PNG via PIL + FreeMono.

To regenerate:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```

The new helper `previous_first_paint()` reproduces the retired
`startup: ...` shape byte-equal, so the pair isolates the change for
the auditor.
