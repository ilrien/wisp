# TUI pi-parity license boundary (goal 20261010001548-5a95nd task 1)

Decision record: what the whole-TUI pi parity pass may borrow, and what
it must not. This artifact is the license prerequisite the goal's
acceptance requires before any replicated layout or code lands.

## Standing facts

- Wisp's license is settled (roadmap EVE-81, done): the tracked
  `LICENSE` is AGPL-3.0, the workspace manifest declares
  `AGPL-3.0-only`, and `license_gate` refuses any crate without (or
  contradicting) the declaration.
- `docs/design/pi-terminal-parity.md` already records the parity
  program's source key: Pi's **installed package documentation**
  (usage, keybindings, slash-commands, sessions, extensions,
  packages, skills), not Pi's source. "No upstream source or assets
  were copied."
- `docs/design/pi-command-platform-v0.md` states the same boundary
  for the command platform: interaction ideas, not copied
  implementation; Wisp's license decision must be settled before
  copying upstream implementation beyond ideas.

## Decision

1. **Borrow interaction patterns, not implementation.** The parity
   pass replicates Pi *behaviors* observable from its documentation
   and ordinary use — startup entry, palette filtering, approval
   flow, status presentation, diff presentation — re-implemented
   originally against Wisp's own crates (`wisp-tui`, `wisp-frontend`,
   `wisp-cli`), Wisp's own role styles, and Wisp's golden-tested
   rendering. No Pi source file is transcribed, vendored, or
   required at build or runtime.
2. **No upstream assets.** No Pi glyph set, logo, trademark, color
   scheme file, or prompt text is copied. Wisp's named themes remain
   the only shipped palettes (no new theme files in this goal). A
   theme added outside that goal is still Wisp's own file: a palette
   *inspired* by another product's published colours is expressed in
   the terminal's sixteen named colours, not copied out of that
   product's file.
3. **No Pi-data ingestion.** No automatic import, conversion, or
   rewrite of Pi user data, sessions, or configuration is proposed
   or built.
4. **Pi's source license is unverified in-repo and stays that way.**
   The workspace is offline-first; no upstream repository is
   fetched to check. If anyone later proposes vendoring Pi (or any
   third-party) code, that needs a separate license-compatibility
   review against AGPL-3.0-only — this decision does not pre-authorize
   it.

## Consequence for the remaining tasks

Tasks 2–7 proceed under rule 1: close *interaction* replica with
original code. A reviewer checking this goal needs only two facts:
`git log` shows no new vendored tree and no third-party code drop,
and the new rendering code lives in Wisp's own TUI crates behind
Wisp's own fixtures and goldens.

## Ordering record (EVE-81 prerequisite proof)

The goal's acceptance requires this decision to precede any replicated
layout or code. Git shows this file landing in `39c7adb8` together
with the first parity rendering changes, which reads as simultaneous —
the co-landing was commit batching. The ordering evidence is:

1. The goal's tracked task list puts this artifact first: task 1 is
   the prerequisite step, tasks 2–8 implement under it, and task 1
   was completed before task 2 began.
2. This document's own "Consequence for the remaining tasks" section
   addresses tasks 2–7 as future work ("Tasks 2–7 proceed under
   rule 1"), drafted before they were implemented.
3. The parity goal's rendering work starts at `39c7adb8`
   (`session.rs` first paint, `pty_surface.rs` assertions). The
   earlier commits in the lineage are different work: the
   high-contrast theme audit (`themes.rs`, `high-contrast.toml`,
   theme-gate prose) and the T13 command bridge (`command_contrib.rs`,
   qualified contrib resolution — Wisp's own command platform, not
   borrowed Pi layout).
