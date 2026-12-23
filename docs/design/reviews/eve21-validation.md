# EVE-21 validation — minimal default ratatui interface

## Spec

`docs/design/tui-chat-v0.md`: `wisp-tui` as the default EVE-20 `Tui`
frontend (name `wisp-tui`); pixels-only crate, no journal/lock/quota/
provider/dispatch state. Layout transcript/tool-strip/banner/input
with input>banner>tools>transcript priority; push-only `ChatView`
mutations; streaming chunks extend one line; char-indexed input;
`TerminalGuard` RAII restoration; TestBackend assertions, no live TTY.

## Implementation

- `crates/tuilib/src/chat.rs`: `Role/ToolStatus(token-pinned)/
  ChatLine/ToolRow/Banner/ChatView`; `push_user/begin_assistant/
  append_chunk/set_tool/show_error/show_cancelled/clear_banner`;
  char-indexed `insert_char/backspace/move_*/take_input`;
  `scroll_up/down/stick_to_bottom` with re-stick on output;
  `apply_event(&FrontendEvent)` projection (settlement detail stays
  with the driver via `set_tool` — the view never decodes payloads);
  `render` with bottom-carved regions + `cursor_xy` wide-aware cursor.
- `crates/tuilib/src/term.rs`: `TerminalGuard::enter` injectable
  setup/teardown (exactly-once `Drop`), `enter_real` crossterm pair
  via `ratatui::crossterm` (no second crossterm version), `draw`.
- Deps: `ratatui 0.29 + unicode-width =0.2.0 + wisp-frontend` (path).
  Vendored tree (`vendor/` + `.cargo/config.toml`) so locked+offline
  gates incl. 1.75 MSRV resolve: MSRV pins `instability =0.3.1`
  (pre-darling-0.24), `unicode-segmentation =1.12.0`; prebuilt
  Windows `lib/*.a|*.lib` pruned with checksum entries removed.
  Rules recorded in `docs/development.md`.
- `crates/tuilib/tests/chat.rs` (15 tests): empty chrome,
  streaming growth, tool tokens + upsert, banner render/clear,
  resize across 4 areas, Unicode widths + cursor + wrap, scrollback
  hold + re-stick, char-indexed editing, contract-event projection,
  guard restore-once + failed-setup-no-teardown, overlong wrap +
  growing input + asserted cursor, squeezed strip, full wrapping
  transcript keeps latest visible, spaced draft keeps every word,
  narrower-than-tag never panics.

## Review disposition (`eve21-review.md`, merge verdict was BLOCK-on-P0)

- P0 fixed: transcript and input `Paragraph`s now set
  `.wrap(Wrap { trim: false })`, matching the spec and the
  `transcript_height`/`cursor_xy` wrap models. Input box grows with
  its wrapped draft (`draft_rows + 2`, floored at 3) so long drafts
  never clip while the transcript has rows to yield; spec layout
  line updated (3 minimum, grows).
- `transcript_height` documented as a deliberate LOWER bound
  (widget word-wraps; underestimate leaves a blank row, never cuts
  the latest line).
- New tests: overlong-line wrap + growing input + asserted cursor
  `(5,8)` via `assert_cursor_position`, squeezed tool strip
  (border-only, no half-rows), `Pending` token row. Suite now 12.
- P2 accepted: `call-settled` → `Done` always; failed-vs-done
  mapping belongs to the future driver via `set_tool` (no driver
  exists in-repo; must be reviewed against core contracts when it
  lands). Windows prebuilt pruning recorded in `vendor-tree.txt`.

- Round-3 P0 fixed: continuation pieces fully inside a wrapped
  tag (widths below the 5-cell tag) skip instead of slicing
  backwards; regression test renders at 4/2/1-wide areas.
- Round-4 review of the skip fix: BLOCKERS none (all four slice
  sites forward-only, `first`-flag sound, counter/renderer share
  post-skip rows, test fails pre-fix by panic).

Evidence: `docs/design/reviews/eve21-evidence/{gates.log,gates-traced.log,sha256.txt,vendor-tree.txt}`.
