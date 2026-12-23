# pi-like overhaul v3 — review record (goal 20261010190916-67y4au)

## Operator decision

The operator reviewed the fresh-vs-previous PNG pair and approved
it. Recorded decision: **"Screenshots approved — close the goal —
continue on this path."** (2026-10-10.)

Goal: rework wisp's first paint to the Kilo/Claude/pi shape, make
the advertised gestures true, cap the status strip, and pass the
"Ask anything…" composer placeholder. The surface stops looking
broken at first paint and stops lying about its own keys.

## Review artifacts (post-fix, audited build)

- `docs/reviews/fresh-first-paint.png` — the new compact brand block
  (80x24): a version line, a keybinding line advertising only real
  gestures, a one-sentence description, the provider tip with the
  `wisp login <provider>` pointer, the standing sandbox disclaimer,
  and an empty transcript with the dimmed "Ask anything…" composer
  placeholder. The inventory is gone from the first paint and lives
  behind `/status` and `/help` (Ctrl+O).
- `docs/reviews/previous-first-paint.png` — the wrapped startup
  paragraph the operator reported as broken-looking, kept on disk
  for the literal fresh-vs-previous comparison. Same surface, same
  audit, but the new strip is already in effect at the bottom.
- `docs/reviews/long-resumed-session.png` — long resumed session
  (80x50): unchanged from prior goals; the resume shape is the
  regression-resistant identity of the surface.

## What the new first paint addresses

The references (Kilo, Claude Code, pi) all share one shape:
brand + a compact tips block + the input box as the anchor, with
commands behind a chord. The two prior passes put the inventory
(`[Context]`, `[Skills]`, `28 commands…`, `[Extensions]`) at the top
of the first paint — the same wall the operator reported as broken,
just relabeled. The new surface has the brand, the keybinding
line, two tips, and a pointer — and the inventory moves to the
chord.

The first paint also no longer claims keys that do nothing: the
old `wisp <ver> · esc interrupt · / commands · ! bash · ctrl+o more`
line advertised Esc interrupt and Ctrl+O while Wisp had neither.
Both are real now: Ctrl+O opens the help overlay; Esc interrupts
a running turn via the turn pump (pinned by
`esc_via_the_turn_pump_cancels_an_active_turn`); the hotkeys list
documents Esc's true behaviour as "interrupt a running turn
(no-op at idle)".

## Status strip

`StatusSnapshot::line_fit` now caps the strip to the priority
subset (model, policy, trust) regardless of terminal width. A
200-column terminal no longer grows a wall; the cap is the cap.
The full `line()` wording stays for `/status`, logs, and the export,
so no information is lost. The cap is wider (39 chars) than the
old 200-col-everything strip was on a wide terminal.

## Composer

`composer_hint` returns `Ask anything…  ·  / for commands  ·  Enter to send`
and the renderer paints it dim so a typed character is visibly
different from the placeholder it replaces. The whole-surface
objective also covers the palette and approval prompt, which were
already pi-style after the prior passes (3/4-width centered panel
with marks; one-line approval with scope and destructive marker).
The help-overlay matcher now ignores lines that start with `  /`
but are not real command rows (the composer hint), so widening the
hint does not regress the overlay test.

## Build provenance

`target/debug/wisp` rebuilt at the head of this goal (c6a5856,
all four tasks committed as one). The same
`crates/tuilib/tests/screenshot_review.rs` + `scripts/screenshot_review.py`
pipeline produced the PNGs. To regenerate:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```

## Operator's reported complaints → where they land

| Complaint | Where it is now |
|---|---|
| "fundamentally doesnt start like an expected agent/code cli" | Kilo/Claude/pi shape: brand + tips + anchor composer, no inventory wall on first paint |
| "the model selector is a mess" | Model is rightmost in the capped strip, never grows into a wall regardless of width |
| "i still dont have a way to use ai" | `No provider yet — run \`wisp login <provider>\` to use a real AI · /model shows options` on every unlogged first paint; `wisp login <provider>` also still appears on every live-pane hint |
| "the keybinding line lies" | `esc interrupt` and `ctrl+o more` removed; the line names only gestures Wisp actually binds, with each gesture cross-checked against `hotkeys()` |

## Verification evidence (post-audit repair, 2026-10-10)

- `cargo test -p wisp-community --offline --test guide`: 4 passed
  (1 suite) — the doc-accuracy gate asserts the guide quotes the
  wire frames, limits, and codes byte-for-byte, so green means the
  quoted facts did not drift. `git diff` shows this goal touched no
  `docs/community/plugin-guide.md` bytes (last touched by the
  unrelated style commit `76463820`). Full
  `cargo test -p wisp-community --offline`: 12 passed (4 suites).
- `bash scripts/verify.sh` `test` gate: the `wisp-bash` failure the
  auditor hit (`a_command_inherits_the_plugin_environment_unscrubbed`:
  43 vars against an absolute `>= 50` floor) was environment-
  contingent, not a passthrough break — the child saw the whole host
  environment verbatim. The fixture now asserts the durable invariant
  (`child vars >= host vars`) instead of an absolute floor; it passes
  in the full developer env (119 vars) and in a 43-var auditor-like
  env. See `crates/bash/tests/sh.rs`.
- `bash scripts/test-gates.sh`: 17 negative cases pass; `cargo fmt
  --check` clean; `cargo clippy --workspace` clean.
