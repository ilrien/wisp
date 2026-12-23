# Start card review — the first paint, properly formatted

## What the operator reported

> "it looks kind of weak and the start needs to be properly formatted
> and styled"

against a live session screenshot. The first paint in that screenshot
was four `sys:`-tagged lines of prose — a version line, a three-row
wall of key names, a wrapped sentence and a provider tip — above a
large empty gap. The greeting read as log output, and prose where a
set of facts belongs is the same shape the operator had already
reported once ("the current start makes us look broken",
`pi-like-overhaul-v2-review.md`).

## What the start is now

A card: a titled box with the session's facts filed under their
labels.

```
┌ wisp 0.1.0 ─────────────────────────────────────────────────────────────┐
│ ask how to use or extend Wisp — it explains its own features            │
│ model  no provider yet — run `wisp login <provider>` for a real AI      │
│ keys   type to prompt · / commands · Tab completes · ↑/↓ pick ·        │
│        Ctrl+L model · Ctrl+O help · Ctrl+D leaves · `y`/`n` approves   │
│ note   Wisp is not a sandbox — run untrusted repos in a container       │
└────────────────────────────────────────────────────────────────────────┘
```

| Complaint                                   | Where it is now                                                        |
|---------------------------------------------|------------------------------------------------------------------------|
| "it looks kind of weak"                     | The card is a box with a hierarchy: a bold brand in the border, dim labels, plain values. The greeting is no longer four `sys:` lines of prose. |
| "the start needs to be properly formatted"  | The facts are filed in a column: `model`, `keys`, `note`, and a value that does not fit continues under itself instead of running back to the margin. |
| "and styled"                                | The brand is bold, the labels dim, the values plain, the box is the same shape the help overlay and the completion list use. |

## The pair

- `docs/reviews/brand-block-first-paint.png` — the **before**: the
  five tagged lines the operator reported, at 80x24.
- `docs/reviews/fresh-first-paint.png` — the **after**: the start
  card, at 80x24.

Both are rendered from the same `draw_in` path the goldens use, so
they are the real surface and not a hand-staged mock. The
`brand-block` fixture reproduces the retired lines byte-equal, so the
pair isolates this change from everything else.

## What did not change

- The facts the card carries: the version, the live model (or the way
  to get one), the keys this surface binds, and the standing boundary
  statement (`docs/design/tui-revival-v0.md`, "The first paint").
- The keys the fullscreen surface names: `Ctrl+L`, `Ctrl+O`,
  `Ctrl+D`, plus Tab and `↑`/`↓`. The comparison document's chord
  list is checked against the shipped gesture line by
  `session::tests::the_comparison_names_exactly_the_chords_the_first_paint_names`.
- The line surface's contract: the same card, printed as the board
  it has always printed, with the same bytes on a pipe (no card is
  painted without a terminal).

## How the card is built

One builder in the shared frontend (`frontend::view::start_block`)
and one layout (`frontend::view::start_card_rows`), so the two
surfaces cannot drift about what the greeting says or where a value
starts. The card is not a transcript line: the operator did not say
it and the journal does not carry it. It is the oldest content of the
frame, so it scrolls away with the conversation instead of standing
over it, and it is drawn whole or not at all — half a box is a broken
box (`crates/tuilib/tests/start_card.rs`).

## How the PNGs were made

Same pipeline as the prior review:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```
