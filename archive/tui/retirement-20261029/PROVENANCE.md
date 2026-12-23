# Fullscreen TUI retirement archive (2026-10-29)

This directory preserves the fullscreen renderer and its CLI integration as
historical reference material, outside the active Cargo graph.

## Pre-cut revision

The exact committed source state immediately before this retirement is:

`1187bbc5f849c1fba3cd7da59be5a51b060d53dc`

The revision remains in Git history and is the provenance anchor for this
snapshot. No tag was created. A future operator may choose to tag this
pre-cut revision; this change does not create or imply such a tag.

## Contents

- `crates/tuilib/`: renderer crate, tests, and goldens moved out of the
  workspace.
- `crates/cli/src/tui.rs` and `crates/cli/tests/tui.rs`: fullscreen
  driver and process-boundary tests.
- `crates/cli/tests/default_surface.rs`: exact pre-cut copy of the mixed
  CLI/fullscreen integration test file; active line-CLI coverage remains in
  `crates/cli/tests/default_surface.rs`.
- `scripts/`: TUI parity, resize, scrollbar, regular-mode, screenshot, and
  claim-loop capture tools. The line-oriented CLI capture remains active at
  `scripts/line-capture.sh`.
- `docs/design/` and `docs/reviews/`: retired TUI-specific contracts,
  the terminal/platform ownership blueprint, historical reviews, captures,
  screenshots, and cell-grid source files.

The previous reference archive remains alongside this snapshot under
`archive/tui/cli/`. It preserves the earlier pre-retirement source at
`75fdad2b1095a50bce21203b03f55770806054ec`; this directory adds the later
fullscreen revival-era surface and does not overwrite that historical view.

Shared `wisp-frontend` state, the frozen `FrontendKind::Tui` v2 compatibility
contract and journal/plugin ABI-v0 fixtures remain active. The archived files
are not a build target and do not claim that the old TUI is currently shipped.
