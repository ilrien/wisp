<!--
  RETIRED 2026-10-11, then revived. The TUI was retired on
  2026-09-25 and this contract was preserved as a historical record
  only. The fullscreen surface is back by an explicit product
  decision (`docs/design/tui-revival-v0.md`); this file is kept as the
  historical record of the contract that was accepted then, and the
  active contract is the revival one. The git history of this file is
  the source of truth.
-->

# TUI chat v0 — accepted contract, not yet implemented

> **Status:** the TUI is the frontend direction again, pivoted to a
> TUI-first product (a Rust take on the original pi vision, which is also
> what makes a server-hosted session workable). `crates/tuilib` is back
> in the tree as a thin, pixels-only crate over the EVE-20 host
> contract, built from scratch: the deleted implementation is recoverable
> from `4ce67fda^` for reference, not as a starting point.
>
> **Shipped so far**, each with the test that pins it: terminal lifecycle
> and restoration (`teardown_runs_once_on_drop` and the four guards
> beside it), region geometry as pure functions of view state and area
> (`every_region_gets_its_row_when_the_view_has_all_of_them`), and
> rendering through `TestBackend` including streaming
> (`streaming_extends_the_last_row_and_never_rewrites_earlier_ones`).
> Reached through `wisp tui` — the name the surface answers to. It
> refuses a non-TTY stdout by name rather than
> writing escape sequences into a pipe, and the refusal names `wisp exec`
> (the headless surface that works without a terminal; the retired
> `wisp web` workbench was named there before
> `docs/design/web-retirement.md` re-pointed the guidance) so the surface
> that does work without a terminal is one word away
> (`a_piped_bare_wisp_refuses_and_points_at_wisp_exec`,
> `tui_without_a_tty_refuses_and_writes_no_escape_sequences`). With a
> terminal, `wisp tui` opens this surface and Ctrl-D leaves it
> (`the_fullscreen_surface_completes_what_is_typed`).
>
> **Shipped:** the command palette, as a modal overlay centred on the
> transcript. It is keys and rendering only — every behavioural decision
> (what matches, what is selected, what a key does) belongs to the shared
> `CommandPalette` driven through the same `SessionView` (the retired
> browser surface drove it before `docs/design/web-retirement.md`), so
> there is no second implementation free to drift. The
> terminal palette's drawn rows and selection are compared against a bare
> palette given the same keystrokes
> (`the_palette_opens_filters_selects_and_closes_like_the_shared_one`,
> `the_filtered_rows_and_the_selection_are_the_ones_on_screen`), and the
> whole surface is driven through real crossterm key events and checked in
> the pixels `draw_in` produces
> (`the_terminal_palette_opens_on_an_empty_composer_and_draws`).
>
> **Shipped:** the markdown subset for assistant lines, exactly as
> `tui-read-v0.md` specifies — headings, bold/italic/code runs, fences,
> bullets and quotes, `_` always literal, an unclosed marker literal and
> never swallowing the line, and user/system lines never interpreted.
> Details and fixtures live in `tui-read-v0.md`.
>
> **Shipped:** the windowed transcript — a frame's work is set by the
> window, not by the session's length, through a width-keyed per-line
> row-count cache keyed on a revision so a streamed chunk re-counts one
> line and not the history. Details and fixtures live in `tui-read-v0.md`.
>
> **Shipped:** copy-friendly export. `copy_text()` returns the tagged
> source lines, a `status:` line, a `state:` line, a `tools:` section, and
> the banner and permission lines, with no wrap artifacts and no ANSI —
> the last enforced in the export itself, since a plugin's output reaches
> the view through a pipe. Details and fixtures are in `tui-read-v0.md`.
>
> **Shipped:** the golden gate — twenty-two named states (`empty`,
> `streaming`, `tool`, `error`, `approval`, `palette`, `markdown`,
> `status`, among them) compared cell for cell, glyph *and* style, against
> committed snapshots through `TestBackend`, with no TTY anywhere. Details
> are in `tui-read-v0.md`.
>
> **Shipped:** the diff view — `/diff` opens a panel over the
> transcript showing every edit this session applied, coloured by the diff
> line's own kind rather than by re-reading the formatted text. Details
> are in `tui-read-v0.md`.
>
> **Shipped:** the help overlay — `/help` opens a panel listing every
> command grouped by category, rendered from the registry's structure
> rather than from formatted text, and `/help` still records the text so
> a headless turn and the export can answer for it. Details are in
> `tui-read-v0.md`.
>
> **Shipped:** mouse capture and the wheel — capture asked for on
> entry and released first on teardown, and a notch moves the transcript
> three rows in either direction while every other mouse event does
> nothing. Details are in `tui-read-v0.md`.
>
> **Not yet, and therefore not claimed:**
> clicking a palette row, and clicking inside the help or diff panels.
> The driver
routes every keystroke through one
> translation (`tui_input_key`) into the session's key path, which is
> what makes an Ask-gated tool call answerable: `y` and `n` reach the
> pending prompt (`the_tui_key_path_answers_a_pending_approval`), the
> navigation keys reach the view and report whether the frame has to be
> redrawn (`the_tui_key_path_scrolls_the_transcript_and_reports_the_redraw`,
> `every_contract_key_maps_to_a_view_action_and_a_redraw_answer`), and
> the mapping itself is asserted
> (`the_tui_key_path_maps_the_exit_chords_and_drops_the_rest`).
> Every claim below that is not named above is a target for
> test-assertion as it lands, not a description of behaviour. The
> CLI projection tests in `crates/frontend`
> remain shipped coverage (the `crates/wisp-web` half was retired per
> `docs/design/web-retirement.md`).

## How these claims get asserted

The improvement loop walks this file and `tui-read-v0.md` **one claim per
turn**: it verifies the claim against the code, writes a test that bites
or corrects the claim to match the code, and cites that test next to the
claim. Its target, its metric and the queue of claims still open are in
`docs/design/tui-claim-loop.md`, which is held by a gate rather than a
convention.

## Role

`wisp-tui` is a thin crate over the EVE-20 host contract
(`FrontendKind::Tui`, name `wisp-tui`). It owns pixels only: layout,
input editing, streaming display, tool/cancel/error presentation.
All durable truth stays behind `frontend::Session`; the crate
holds no journal, lock, quota, provider, or dispatch state, and no
business logic may bypass core contracts to reach the screen faster.

## How the surface is reached

`wisp` with no subcommand opens this surface. The workbench that used to
open there (retired per `docs/design/web-retirement.md`) ran on the
reasoning that a browser surface is the one that works everywhere — and
it was the one that did *not*: it needed a port and a browser, and on a
machine with neither it failed like a broken install rather than a missing
browser. A terminal surface needs a terminal and says so when there is
not one, naming the surfaces that do not need one. `wisp exec` and
`wisp tui` work by name (the retired `wisp web` no longer does); the
default moved, the surviving commands did not.

The fixture for this is at the process boundary, not in the registry: a
pty for the success path (a piped fixture would exercise the refusal for
every invocation, including the one it meant to test as success), and a
pipe for the refusal.

## Reopening a root

`wisp tui [dir]` opens the session root the same way every other
surface does, and a root that already holds history comes back with it:
`ChatSession::open` replays `<root>/segments` through the *same*
projection `/resume` uses, so a killed-and-restarted TUI shows the
conversation it was showing. The restored transcript is the live one
line for line — same roles, same text, same counts, each answer still
below its question — and the surface says where it came from
(`restored N user line(s), … from journal`) so a restored transcript is
never mistaken for a fresh one. What the reopen adds is only what it
announces about *this* process (project docs, provider, loadout,
posture), below the restored history, which is the shape `/resume` also
leaves: history first, the note about the rebuild last.

Pinned by `a_reopened_session_shows_the_lines_the_live_one_did`: two
real turns through the loop, the root reopened through the same `open`
the TUI calls, the same counts and the same conversation back, the
rebuild's notice present, the drawn frame at 80x24 showing both
questions, and `/resume` on the same root restoring the identical
conversation — a reopen is not a second dialect of resume.

## Layout (80x24 contract)

Top to bottom, recomputed every frame from the live area:

1. Transcript (flex): role-tagged lines (`you:` / `wisp:` / `sys:`),
   oldest-first, pinned to the latest line unless the user scrolled.
   Wrapped continuation rows render bare text at column 0 — only the
   first row of a line carries its tag. While history reaches past the
   window, the transcript's right column carries the scrollbar, whose
   thumb shows how far up the operator has read. The operator's rows are a
   block: they are painted on a background that reaches the right
   margin, so a long message is a region rather than a wall of tagged
   text, and the assistant's rows stay plain
   (`docs/design/tui-revival-v0.md`, "the operator's message"). On the
   fullscreen surface only, the operator's and the assistant's rows
   carry the terminal's prompt zones (`the_prompt_zones_cover_the_operator_and_the_assistant`).
2. Tool strip (auto, hidden when empty): one row per tool call,
   `name status` with `pending|running|done|failed`. A settled call
   says how long it took — `Took 4.2s` — in the shape a duration is
   read (`4.2s`, then `1m 30s`, then `2h 3m 4s`). The duration is
   measured around the work, so it is the call's own; a call that has
   not settled carries none, and a row that runs again carries no
   stale one.
3. Banner (1 line, hidden when empty): `error: …` or `cancelled …`.
4. Approval (auto, hidden when empty): the question and its risk
   marker, in as many rows as the question wraps to.
5. Queued (1 line, hidden when empty): the operator's own messages
   waiting for the running turn — how many, the chord that takes them
   back, and the newest one's first line. It is the row directly above
   the composer, and it is **view state, not journal state**: the
   journal records what was said, not what is pending.
6. Input (3 minimum, bordered): current prompt draft with a visible
   caret, drawn at the view's char index by display width; the box grows
   with a wrapped draft — input is never truncated while the transcript
   still has rows to yield, and the caret goes with the text when the
   draft wraps onto a second row. The run's live state lives in the
   box's top border, where it costs no row: the clock's marker, the
   phase, what it acts on and how long the phase has run
   (`the_composer_border_names_the_phase_and_what_it_acts_on`), and
   `↑ N more` when the draft scrolls past the box
   (`a_scrolled_draft_says_how_many_lines_it_hides`).
7. Completion list (auto, hidden when closed): the candidates for the
   token the caret is in, in rows of their own **directly below the
   composer** — the way the reference implementation's editor draws its
   own list, after its bottom border. The list never covers the
   transcript: it takes its rows out of the transcript's share, and the
   transcript shrinks to make room. The lines the operator was reading
   are the reason the list is worth opening, so they stay on screen
   while it is open. Its height is one function
   (`completion_list_height`) shared by the layout that gives it rows
   and the renderer that fills them. How many rows it shows is the
   operator's setting (`ui.completion_rows`), carried in the view so
   every renderer draws the same list, and clamped to what the surface
   can draw (`the_completion_list_height_follows_the_setting`).
8. Status strip (0–2 lines, hidden when empty): the identity line, and
   a state line when the state has a fact to say.

Below ~8 rows the transcript may hit zero height; input and banner
keep theirs. Every region is a pure function of view state + area, and
that is asserted rather than reviewed: each region takes a row only
when the view has one (`every_region_gets_its_row_when_the_view_has_all_of_them`),
a tall draft grows the input at the transcript's expense
(`a_tall_draft_grows_the_input_and_takes_from_the_transcript`), and under
pressure it is the transcript that yields rather than the actionable
words (`under_pressure_the_transcript_gives_way_never_the_actionable_words`;
degenerate areas are asserted never to panic or oversubscribe in
`degenerate_areas_never_panic_or_oversubscribe`). The completion list
is held to the same rule, one step further down: it takes its rows
from the transcript and from nothing else
(`the_completion_list_takes_its_rows_from_the_transcript`), and it
covers no line of the conversation
(`the_list_covers_no_line_of_the_conversation`). Widths go through
`unicode-width` display columns, never bytes or chars
(`display_width_is_columns_not_bytes_or_chars`), and the height count is
the same wrap the renderer draws with
(`wrapping_counts_rows_the_way_the_renderer_will_draw_them`).

## State transitions (view model, no I/O)

`ChatView` exposes push-only mutation, each O(chars) or O(1):

- `push_user(text)` appends one user line; `begin_assistant()` opens
  the current streaming line; `append_chunk(text)` extends it
  (streamed output never rewrites earlier lines).
- `set_tool(name, status)` upserts one tool row by name.
- `show_error(text)` / `show_cancelled()` / `clear_banner()`.
- Input: `insert_char(c)`, `backspace()`, `move_left/right/home/end`,
  `take_input()` drains the draft. The cursor is a char index, never
  a byte index.
- `scroll_up(n)` / `scroll_down(n)` / `scroll_to_top()` /
  `stick_to_bottom()`, all clamped to `set_max_scroll(rows)` — how far
  the history reached back in the last frame, which the driver measures
  with the renderer's wrap engine; any
  `push_*`/`append_chunk` re-sticks (new output wins over scrollback).
  A chunk re-counts the one line it changed, not the session — 50
  chunks over 2,000 lines re-count 50 lines, held by
  `a_streamed_chunk_recounts_only_the_line_it_changed` with the frame
  counters.

## Rendering

The backend is ratatui `Terminal<CrosstermBackend<Stdout>>` (0.29, from
the vendored tree); tests drive the same `render` through `TestBackend`
and assert on cell contents — no live TTY in gates. That is how the
shipped surface is pinned today: the four regions with their role tags
at 80x24 (`a_frame_at_80x24_shows_the_four_regions_with_their_tags`),
tool rows, banner and approval wording in the rows the layout chose
(`tool_status_banner_and_approval_render_where_the_layout_put_them`), a
quiet view drawing none of them
(`a_quiet_view_draws_no_strip_no_banner_and_no_approval`), and streaming
that extends the current line while every earlier row stays untouched
(`streaming_extends_the_last_row_and_never_rewrites_earlier_ones`).
Word wrapping is pinned separately because it is where a reader sees a
typo — a dropped space between words
(`wrapped_lines_keep_their_words_and_their_width`). Wrapping is one engine in `wisp-tui`
(`layout::wrap_row_text`: word-aware, wide-safe, `\n`-splitting), shared by
the height count, the renderer, the input box, and the caret, so
counting and drawing agree by construction instead of tracking the
widget's internal wrapper. Unicode flows through `unicode-width`
display widths for caret placement; the view never byte-slices.

The caret is `SessionView::cursor()` — a **char index**, which is not a
column — placed by that same engine
(`wrap_row_text_with_caret`), so a two-column glyph moves it two columns
and a combining mark moves it none. Two things are drawn: a reversed cell
on the character the caret is before (the space after the text when it is
at the end, and the last glyph's own cell when the row is full), and the
terminal's own cursor at the same place, because an input method
composes into the terminal's cursor and cannot see a block the surface
drew.

Every row is a **verbatim slice** of the text, and the caret's column is
the display width of that slice before the caret. One string serves both
jobs, so the caret cannot land where the drawing does not go. Rows used
to be built by joining their words with a single space, which re-spelled
the draft — two typed spaces came out as one, and the column was then
re-derived from those words, so a caret pointing at the space after a
word fell through to the *next* word's column and covered its first
glyph: `echo hi` at index 4 and index 5 drew the identical cell, and two
keystrokes looked like one caret. A row is drawn as it was typed
(`a_row_is_what_was_typed_and_nothing_else`), and a caret index that
names a character lands on that character's cell
(`the_block_is_on_the_character_the_caret_names`).

A space the wrap consumed at a break is drawn nowhere, so a caret
pointing at one is at the start of the row that draws the character
after it — where typing will put the next one. A caret before the first
character of a row is likewise at that row's start rather than at the
previous row's edge, which is what the caret did once before.

The cell is *marked*, never the character re-spelled into its own span:
ratatui segments each span into graphemes and drops the zero-width ones,
so a row split per character would erase every combining mark in the
draft. Asserted with wide, combining and ASCII characters in one draft
(`the_composer_draws_the_caret_in_display_columns`), at every caret
position, with the engine's own arithmetic pinned separately
(`a_caret_lands_in_display_columns`), a caret on a separator
(`a_caret_before_a_separator_lands_on_that_separator`), and a wrapped
draft putting the caret on the row its text is on
(`a_wrapped_draft_puts_its_caret_on_its_own_row`).

## Terminal lifecycle

`TerminalGuard::enter(setup, teardown)` runs setup, hands back a
guard whose `Drop` runs teardown exactly once — restoration holds on
clean exit, early error return, and unwind. The real setup enables
raw mode and enters the alternate screen; the real teardown leaves
the alternate screen and disables raw mode, idempotently. A failed
setup returns the error with no half-state (no guard, no teardown).
Init/restore are the only crossterm calls left anywhere near a
surface: the active CLI names no terminal crate at all outside the one
driver module (`docs/design/tui-revival-v0.md`), held by
`the_terminal_lives_in_the_driver_and_nowhere_else` in
`crates/tuilib/tests/crossterm_boundary.rs`: it walks `wisp-cli/src`
and `wisp-cli/tests`, and fails on the first terminal reference outside
`crates/cli/src/tui.rs`.

## Compatibility

- ratatui 0.29 via the vendored tree; MSRV-pinned transitive crates
  per `docs/development.md` (instability, unicode-segmentation).
- `cargo test` exercises resize at twelve named terminal sizes, from
  200x60 down to 1x1, 1x0 and 0x0 — the frame is accounted for and no two
  regions share a cell at every one of them
  (`every_named_terminal_size_lays_out_a_whole_frame`,
  `no_two_regions_share_a_cell_at_any_size`), the input and the banner
  keep their rows under pressure
  (`the_input_and_the_banner_keep_their_rows_under_pressure`), and a
  resize *sequence* re-measures every frame, and a size visited twice
  draws the same cells both times
  (`resizing_through_the_matrix_re_derives_every_frame`,
  `the_bottom_and_the_top_survive_a_resize`; the sizes live in
  `wisp-tui`'s `NAMED_TERMINAL_SIZES`, and `scripts/resize-matrix.sh`
  walks a real terminal through every one of them — tmux refusing the
  three degenerate ones at its 1x1 floor, which the script records and
  survives — one list held together by
  `the_live_resize_matrix_walks_every_named_size`). Also exercised: Unicode
  widths, the composer's caret at every index of a draft with wide,
  combining and ASCII characters, empty transcript, error/cancel banners,
  and guard restoration via injectable setup/teardown — restoration is
  proven without a TTY.
- Authorization ≠ containment: the TUI never claims keystroke or
  output isolation beyond what the host terminal provides.
