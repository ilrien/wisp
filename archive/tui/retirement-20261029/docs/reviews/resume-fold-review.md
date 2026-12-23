# Resume-fold review record (goal 20261011010319-ibdalv)

Goal: a resumed session whose replay stands taller than the viewport
folds its head behind a resume frame, so a wall of history never
buries the first paint again. Short resumes stay verbatim.

## Review artifacts (audited build)

- `docs/reviews/folded-resume.png` — eleven replayed turns at 80x24:
  the frame (`resumed history folded above: 4 user line(s),
  4 assistant turn(s) — scroll up to re-read · /compact folds older
  turns into a summary`) opens the transcript, then the viewport-fit
  tail (questions 4–10 with answers), the counts row, the nudge, and
  the brand block above the composer. Questions 0–3 stay in
  scrollback, readable on scroll-up, proven by the render fixture
  `scrolling_up_from_a_fold_reads_the_folded_rows`.
- `docs/reviews/short-resume.png` — the pair mate: the same resume
  chrome with two turns fits the viewport and paints verbatim, no
  frame. Folding triggers on height, never on the mere fact of a
  resume.
- `docs/reviews/fresh-first-paint.png`, `previous-first-paint.png`,
  `docs/reviews/long-resumed-session.png` — regenerated from the
  same pipeline on the audited build; byte-identical surfaces (no
  pending fold exists on those paths, so the fold code cannot move
  them).

## What changed and why

The 2026-10-11 operator screenshot showed the v3 chrome working but
buried: a resumed root replayed its whole journal verbatim (audit
probes included), and the `/compact` nudge never fired because it
counted turns (10 against a 20-turn floor) while one turn stood
screenfuls tall. Two defects, both in the resume path:

1. The nudge now counts rendered rows at an 80-column estimate
   (`RESUME_COMPACT_NUDGE_ROWS = 20`), so a single giant turn earns
   the pointer on its own.
2. The open path records a pending fold (`replay_start` + replayed
   rows); the first `fit_scroll` with real viewport geometry settles
   it — short replays dissolve to verbatim, tall ones keep the
   newest lines that fit (minus a two-row frame reserve) and fold
   the rest. Folded rows stay in the transcript: stuck to the bottom
   the window shows frame + tail; scrolled up they read verbatim
   with the frame at its natural position above the boundary.

Deliberately unchanged: the journal stays authoritative (the frame
is synthetic, never journaled), verbatim replay order is untouched,
and `clear_transcript` / `undo_last_exchange` drop the fold since it
describes the opened resume, not edited history.

## Build provenance

`target/debug/wisp` rebuilt on this goal's head. The PNGs come from
the same `draw_in` pipeline the goldens use
(`crates/tuilib/tests/screenshot_review.rs` + TSV + PIL/FreeMono),
with the new fitted path (`render_fitted_to_tsv`) driving the
production `fit_scroll`-then-draw sequence so the fold settles the
way it does on a real terminal. To regenerate:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```

## Operator decision

The operator reviewed the folded-vs-verbatim PNG pair and approved
it. Recorded decision: **"Screenshots approved — file the claim —
continue on this path."** (2026-10-11.)
