# TUI read path v0 — what `wisp-tui` ships, and what is still open

> **Status:** the read path returns to the TUI with the chat surface
> (`tui-chat-v0.md`), under the same pivot and the same honesty: the
> `wisp-tui` crate is in the tree and carries this contract — 129 tests and
> 22 golden frames — and `wisp tui` is a command that runs it. Sections
> below mark a claim `Shipped` where this surface carries it and name the
> functions that carry the rest; claimed-and-open work is queued in
> `tui-claim-loop.md`, and what is deliberately left unclaimed is labelled
> as such. The web/RPC projection and headless replay stay the parity
> reference this surface must match.
>
> The status above once contradicted the tree. `crates/tuilib` landed
> after this header was written, the sections below were marked and gated
> as each claim landed, and the header was not revisited with them — so
> the one sentence every reader meets first described a crate and a
> surface that were already here. It is rewritten rather than appended
> to, because correcting a claim the tree contradicts is what this loop
> is for, and the record of the correction belongs beside the claim.

Readable sessions: bounded markdown, windowed transcript, keyboard/mouse
navigation, copy-friendly export, explicit permission/error states. Pixels
only — no journal, lock, quota, provider, or dispatch state, per
`tui-chat-v0.md`. Headless parity is projection parity: the same event
stream projected into `ChatView` must carry the same facts, in order, as
the headless `TranscriptReducer` consumes — asserted, not folklore.

## How these claims get asserted

The improvement loop walks this file and `tui-chat-v0.md` **one claim per
turn**: it verifies the claim against the code, writes a test that bites
or corrects the claim to match the code, and cites that test next to the
claim. Its target, its metric and the queue of claims still open are in
`docs/design/tui-claim-loop.md`, which is held by a gate rather than a
convention.

## Markdown subset (assistant lines only)

Single pass, O(chars), no nesting, no allocation beyond the cleaned
string plus style runs. Markers inside `` `code` `` are literal; an
unclosed marker renders literally (never swallows the line). `_` is
always literal (snake_case stays intact); only `*` italicizes.

| Syntax | Renders as |
|---|---|
| `# text`, `## text` (line start) | bold heading line, markers stripped |
| `**bold**` | bold run |
| `*italic*` | italic run |
| `` `code` `` | code run (distinct color), contents literal |
| ` ``` ` fence lines | fence markers hidden; fenced rows literal |
| `- item` (line start) | bullet row, marker kept |
| `> quote` (line start) | dimmed prefix run |

Bounds: fences pair **within one `ChatLine`** — an unclosed fence is
literal text, so windowed rendering never needs cross-line fence state.
User/system lines render plain (never interpreted).

## Windowed transcript (never materializes)

`render` must not build styled rows for the whole transcript. A
width-keyed wrap-count cache (`Vec<u32>` per line + total, interior
mutable, reconciled in `render`) locates the visible window with integer
math; only intersecting lines are wrapped into styled rows and the loop
breaks once the viewport is full. Allocation per frame is O(viewport),
never O(transcript). `transcript_rows(width)` exposes the cached total
for gates. Lines are append-only, so the cache only ever extends —
except on width change, which rebuilds once per resize.

## Navigation (pure event mapping, no I/O)

`handle_event(&Event, view_height) -> bool` maps input to view actions
and reports whether a redraw is needed. Shipped as
`SessionView::handle_key(InputKey) -> bool`: the view is
transport-neutral and holds no crossterm type, and the driver translates
a keystroke into the same `InputKey` every other surface sends.

A scroll offset is only a position if the view knows how far the history
reaches, so the driver hands it that with the page size, in one geometry
step per frame (`tuilib::layout::fit_scroll`: the transcript region's
height, and the rows above it counted by the renderer's own wrap engine).
Both numbers are geometry, both come from the frame being drawn, and
neither the driver nor a test re-derives either by hand.

- `Up` / `k` → 1 row up; `Down` / `j` → 1 row down
- `PageUp` / `PageDown` → `view_height` rows
- `Home` / `g` → top (`scroll_to_top()`, as many rows up as the history
  reaches); `End` / `G` → re-stick
- Mouse wheel up/down → 3 rows (`WHEEL_ROWS`), while capture is on
- Any key not named above → no-op (`false`)
- Any `push_*` / `append_chunk` / `apply_event` re-sticks (unchanged)

The wheel row is in the table because capture is on:
`the_wheel_moves_three_rows_and_every_other_mouse_event_is_a_no_op`
(`wisp-cli`) asserts the row deltas — 3, then 6, then 3, then 0 — and that
a click, a drag, a motion and a horizontal notch are no-ops. What capture
costs the operator, and why teardown releases it first, is argued under
**Shipped** further down rather than here.

The letter gestures need to be **repeated** (`kk`, `jj`, `gg`, `GG`).
`k`, `j`, `g` and `G` are the first letters of ordinary words, and a
TUI that swallows the `g` of "git status" cannot type. vim separates
gesture from text with modes; this surface has one keyboard, so the
first press is typed — the operator sees it — and the repeat takes the
letter back and scrolls. Every word that does not *double* one of those
letters stays typable, and a doubled one ("kill", "jitter") is the
price: the second letter is the gesture
(`a_navigation_letter_is_typed_when_the_word_turns_out_to_need_it`).
An arm belongs to the draft it was typed in, so submitting disarms it —
otherwise the first `k` of the next word would be taken back
(`a_submitted_letter_does_not_arm_the_next_word`).

Two surfaces own the keyboard before the table above applies: a pending
tool approval swallows every key but its own answers (`y`/`n`/`Esc`),
and an open command palette swallows them as palette input, `PageUp`
and `PageDown` among them
(`an_unmapped_key_changes_nothing_and_says_so`). The palette is drawn
here: `/` opens it as a modal overlay centred on the transcript, filters
and selects like the shared palette's (the retired browser surface drove
it before `docs/design/web-retirement.md`)
(`the_palette_opens_filters_selects_and_closes_like_the_shared_one`). What
`tui-chat-v0.md` lists as not claimed is clicking a palette row, not it.

An offset past the top is the top, because the view clamps to the rows
above the window rather than counting toward a number nothing will
read: `Home` used to answer `u16::MAX`, and every `Down` after it
subtracted from a request no view could answer, so the frame sat still
while the key claimed it had moved. The window clamps too, on its own
count, so a bound that went stale between frames cannot blank it. That
count *is* the drawing's, and it takes the same two widths the rows are
built with: a role tag narrows the first row and nothing else. Counting
every row at the tag-narrowed width instead gives a line that fits a
continuation row but not the tagged first row two rows instead of one,
and a clamp sized from that count reaches past the history it measured
until `Home`/`gg` shows a blank transcript
(`an_entry_counts_the_rows_it_will_draw_at_every_width`,
`a_narrowed_first_row_is_counted_at_its_own_width`,
`a_top_past_lines_wider_than_the_first_row_still_shows_rows`,
`from_the_top_the_downward_keys_move_the_window`,
`a_wider_window_after_the_measurement_shows_the_top`).

## Copy-friendly export

`copy_text()` returns the whole transcript as plain `tag + raw source
text` lines (markdown source, never styles or borders), then a `status:`
line when one is set, then a `tools:` section of `name status` rows, then
any banner/permission line. What the operator copies is what the model
said — no wrap artifacts, no ANSI.

Two of those properties are guaranteed by the implementation rather than
assumed of its inputs.

**No wrap artifacts** comes from exporting the *source*, not the drawn
rows. A line wider than any terminal is one exported line
(`a_line_longer_than_the_window_exports_as_one_line`), and the markdown
markers come back as the model wrote them — `**bold**` stays `**bold**`,
because a reader who copies it to search or quote wants those characters
back, not a cleaned string that cannot be matched against the original
(`the_markdown_source_exports_as_written`).

**No ANSI** is enforced in `push_plain`, which every text fragment passes
through on its way into the export. That is not paranoia: subprocess
plugins run with the user's own authority and write to a pipe, so an
escape reaches the view as an ordinary character in `push_user` or
`append_chunk`. Pasting one back into a shell puts bytes there the shell
treats as themselves; pasting one into a terminal clears it or retitles
it. Two things are dropped:

- **Control bytes** other than newline and tab. Newline is the export's
  own line structure and tab is horizontal space a model may have meant;
  a "strip all control bytes" implementation silently deletes both, and
  `tab_and_newline_survive_the_export` is what stops that.
- **Escape sequences**, whole. Dropping the `ESC` alone would leave
  `[2J` behind as four visible characters, so a clear-screen would arrive
  at the paste target as text instead of as nothing. The scanner follows
  ECMA-48: CSI and the string families run to their own terminator, and an
  escape with intermediate bytes is three or more bytes.

Two rules there are about not losing text rather than about removing it,
and both were found by the fixture rather than by reading the code.

Every byte of an ECMA-48 sequence is 7-bit, so a byte of `0x80` or above
after an `ESC` is the start of a character the model wrote, not a sequence
parameter — consuming it would delete the character. And a length computed
from the bytes can land *inside* a UTF-8 character (`ESC`, one ASCII byte,
then a two-byte character lands mid-character), where slicing either
panics or, with a fallback that returns an empty string, silently deletes
everything after it. An exported transcript that quietly ends mid-sentence
is the worst outcome this function can have. So `escape_len` returns 1 for
a lead byte, and `after_escape` falls back to dropping the `ESC` alone
whenever the computed length is not a char boundary. The two are
independent: each one alone prevents the loss, and both are what make it
impossible rather than merely unlikely.

`no_escape_byte_survives_into_the_export` drives twenty-one sources — CSI,
OSC including a hyperlink, a DCS string, an unterminated string, an
intermediate-byte escape, a lone ESC, DEL, NUL, BEL, BS, VT, CRLF, and
six that put a multi-byte character next to an escape — through every
section that carries text, transcript, status, tools, banner and
permission, and asserts for each both that no control byte survives and
that the exact expected export is produced.

The order of the sections is itself the contract, so the full export is
pinned as one string rather than by `contains`
(`the_export_is_exactly_the_transcript_and_the_sections_after_it`); a
`contains` test passes for an export that has everything in the wrong
order. The `status:` line is beyond what this section's opening list
names, and is kept because dropping it would strip the loadout, provider,
model, trust, policy and phase that an exported transcript is provenance
for.

## Permission and error states

Errors and cancels keep their banner line (`error: …`, `cancelled …`).
Tool permission is a distinct owned region above the banner:

```text
y allow / n deny: allow shell rm -rf /tmp/x?
```

The hint leads so narrow widths clip detail, never the actionable
words. `show_permission(tool, detail)` / `clear_permission()`; only one prompt
at a time (a second replaces the first — the driver serializes
approvals). Priority under pressure: input > permission > banner >
tools > transcript.

## Gates (no TTY anywhere)

Long-transcript render (tens of thousands of lines: latest pinned,
scrolled window exact, top reachable), resize matrix incl. degenerate,
Unicode widths/cursor, headless projection parity (same events → same
ordered facts in `copy_text`), guard restoration, `clippy`/`fmt`, and
repeated default-parallel runs.

**Where the gates stand today.** Asserted, with no TTY involved: terminal
restoration on every exit path (`teardown_runs_once_on_drop`,
`a_panic_unwinds_back_to_a_restored_terminal` and the rest of that group
in `tui-chat-v0.md`), region geometry including degenerate areas
(`degenerate_areas_never_panic_or_oversubscribe`), display widths in
columns rather than bytes (`display_width_is_columns_not_bytes_or_chars`),
word wrap as the renderer draws it
(`wrapped_lines_keep_their_words_and_their_width`), and the frame at
80x24 with its regions, tool rows, banner and approval wording
(`a_frame_at_80x24_shows_the_four_regions_with_their_tags`,
`tool_status_banner_and_approval_render_where_the_layout_put_them`).

**Projection parity** is asserted, not folklore
(`wisp-frontend/tests/projection_parity.rs`, formerly
`wisp-web/tests/projection-parity.rs` until the workbench retirement
in `docs/design/web-retirement.md` step 3 moved it): one journal on disk, reduced by
the headless `TranscriptReducer` and replayed into the shared view model,
compared **after every event** so a divergence is named at the fact that
caused it. The expected side is a model written in the test from each
kind's documented meaning — a message appends to the open answer or opens
one, an admission and a settle set one tool row, usage and custom each add
a system line — and never a second call to `apply_event`, because a gate
whose oracle is the code under test cannot fail. Five mutations of the
view confirm it: dropping a message, reordering a notice, projecting one
twice, inventing a system line, and inventing a tool row each fail
(`the_view_and_the_headless_reducer_carry_the_same_ordered_facts`), and a
companion test shows the four failure modes are differences rather than
things the comparison swallows
(`the_oracle_notices_a_dropped_a_reordered_and_a_duplicated_fact`). The
settle fixtures use the writer's own payload layout, so the statuses are
the discriminant's doing and not an accident of a byte happening to be
zero.

The **resize matrix** is asserted at twelve named sizes — 80x24, 60x14,
40x10, 20x5, 13x7, 3x3, 2x3, 1x1, 1x0, 0x24, 0x0, 200x60 — from one list
in `wisp-tui::layout` (`NAMED_TERMINAL_SIZES`), so a size cannot be
asserted in the geometry and forgotten in the drawing. Each size is drawn
with every region occupied and every awkward string in it
(`every_named_terminal_size_lays_out_a_whole_frame`), and three claims
are pinned separately because each is a different failure:

- **No two regions share a cell** (`no_two_regions_share_a_cell_at_any_size`),
  swept over seven widths, nine heights and two origins. The row total is
  not this claim: two one-row regions on the same row still sum to the
  frame's height.
- **Input and banner keep their rows under pressure**
  (`the_input_and_the_banner_keep_their_rows_under_pressure`), squeezed
  from 24 rows to none: the input takes what it asks for, then the
  approval, then the banner, then the tool rows, and the transcript is
  what gives way.
- **A resize is a sequence, not a set of sizes**
  (`resizing_through_the_matrix_re_derives_every_frame`,
  `the_bottom_and_the_top_survive_a_resize`): the viewport moves to the
  transcript height each size measures (the expected heights are written
  out, so a measurement that stopped moving fails), two sizes are visited
  *twice* and must draw the same cells both times — a layout carrying
  state between frames would draw the frames in between instead — the
  newest line stays visible after every resize, and an offset parked at
  the top is clamped to the history the new width actually has.

At a size too small to hold both, the composer takes the rows and there is
no transcript above it — the documented priority, asserted rather than
assumed, at every named width and not only at 80 columns. The resize tests
use a view where the transcript keeps a row at each size so that "the
bottom stays visible" is asserted where it is possible, and a second view
whose draft is greedy enough to take the frame, which asserts the
complementary truth: no transcript row means no history on screen, not
history drawn over the composer.

The live half is `scripts/resize-matrix.sh`: it resizes a real `wisp tui`
through the named sizes under tmux, prints each frame, and checks the
process survives the gauntlet and still exits 0 on `Ctrl-D`. The two are
one list — the script's array is compared with `NAMED_TERMINAL_SIZES` by
`the_live_resize_matrix_walks_every_named_size`, so a size added to one
and not the other fails instead of quietly leaving the live half walking
fewer sizes than the buffer suite proves. Three of the named sizes are
degenerate, and tmux 3.6a refuses them: `resize-window` exits 1 with
"width too small" or "height too small", and `window-size manual` does not
lower the floor — the smallest pane it honours is 1x1. The script records
each refusal and keeps walking, so what a degenerate size proves is that
the process is alive to be resized away from it, not that a pane reached
zero columns. The buffer suite proves the layout without a terminal; that
script proves the terminal agrees.

**Shipped:** the markdown subset above. `wisp-tui`'s `markdown` module is the
whole vocabulary in the table and nothing beyond it, and `entry_rows` calls it
for assistant lines only — a user quoting a shell transcript and a system line
carrying a path keep their markers, because those are characters, not a
document. Fence pairing and interpretation are two `O(chars)` walks rather than
one: a fence must be known to pair within the `ChatLine` before the first of the
pair can be hidden, and that is lookahead no single forward pass can do
(measured flat at ~39 ns/char from 680 to 68,000 chars). Run offsets are char
offsets because the wrap pass reports char ranges, and
`wrap_row_text_ranges` returns those from the *same* placement pass that
builds the rows rather than re-deriving them.

The "no allocation beyond the cleaned string plus style runs" line above holds
for fence-free text, which is the common case: the fence pass records *only
boundaries* rather than a state per line, so a message with no ``` in it
allocates a vector that is never filled, and the inline scan advances by byte
offsets rather than collecting each line's characters. The three allocations the
first implementation made — a `Vec<&str>` of the lines, a `Vec<Fence>` of their
states, and a `Vec<char>` **per line** — were all off a path that runs for every
line of every message on every frame.

The row count and the drawing have to agree about the text they measure, and
they now go through one function, `layout::entry_display_text`. Stripping
markers changes how many wrapped rows a line occupies, so a count taken from the
raw text over-reports, `max_scroll` grows past the rows that exist, and scrolling
to the top of the history shows blank screen instead of the start of the answer
— a 32-paragraph markdown answer did exactly that, and no fixture caught it,
because every earlier scrolling fixture sat at the *bottom* of a transcript,
where an over-counted bound is invisible. `the_row_count_measures_the_text_the_renderer_draws`
pins the agreement over three widths and three answer sizes; it pads each
paragraph until the raw form wraps to one more row than the interpreted form,
because ordinary prose barely loses a row across a whole answer and a
hand-written fixture does not reliably reproduce the condition.

Pinned at both ends. Every table row goes through the production parser
(`every_row_of_the_contract_table`), the fence rules through
(`fences_hide_their_markers_and_their_rows_are_literal`,
`an_unclosed_fence_is_literal`), the unclosed markers through
(`every_unclosed_marker_is_literal`, `an_unclosed_marker_draws_the_whole_line`),
`_` through (`underscore_is_always_literal`), and the role gate through
(`the_subset_is_drawn_on_an_assistant_line`,
`user_and_system_lines_are_never_interpreted`). A run crossing a row
boundary is pinned by `a_run_that_crosses_a_row_boundary_is_cut_and_restarted`,
whose last row holds a single character — the case a handler that only
restarts a run when a row is *full* would miss. The run-into-cell step is
asserted per column rather than per row, because the three inline runs share a
row and a row-level question would pass for a style that had spread across the
whole line.

**Shipped:** the windowed transcript. A frame's work is set by the window, not
by the length of the session, and two things make that true rather than
merely intended.

The **counts are per line and width-keyed**, not one total. Drawing a window
near the top of a long session has to find which lines fall inside it, and
counting each line as the walk passes it would wrap — and clean a copy of —
every line in the session, on every frame. `view::RowCounts` holds
`rows: Vec<u16>` indexed as the transcript's lines are, so the walk is
arithmetic and only the lines the window actually shows are touched.

The cache is keyed on **what changed, not on a line count**. A streamed answer
grows its last assistant line in place, so the line count standing still is not
evidence that the count still holds. Every transcript mutation marks each cached
width with the lowest line index that changed, so a chunk re-counts one line
rather than the session — a cache that dropped to zero on each chunk would
re-wrap the whole history once per chunk, which is the cost the cache exists to
remove. Pinned: 50 chunks over a 2,000-line session re-count 50 lines in total,
one per chunk (`a_streamed_chunk_recounts_only_the_line_it_changed`).

That watermark has to be **per width, and it was not, at first**. Re-counting one
width absorbs only that width's pending changes, so a single watermark held on
the view was consumed by whichever width was asked first: the second width read
"nothing has changed", kept its stale prefix, and re-stamped it as current. The
count still came back, the bound was still set, the frame still drew — and the
session carried a scroll bound from counts that had stopped describing it, one
row more wrong with every chunk. The fixture that existed could not see it,
because it re-fit the first width straight after the chunk, so the interleaving
that breaks it never happened. `the_counts_of_every_width_survive_each_other`
now fits both widths, mutates, and refreshes the *other* one first;
`the_window_is_still_exact_after_the_widths_interleave` asserts the drawing too,
since a stale count is invisible in a number and visible as a window one row out
of place. Both fail if the watermark is shared again.

A `Vec<u16>` per width is kept for a bounded number of widths, least recently
used first: a drag-resize can visit more widths than any terminal really uses,
and each entry costs a vector as long as the transcript. Eight are kept, and a
width evicted this way simply re-counts when it next appears.

An entry that ends above the window is skipped on its **count**, never on its
rows. Building styled rows for each of them — an owned `String` per wrapped row
— is what made a scrolled frame cost the whole transcript.

Measured, not asserted: at 80x24 both stuck to the newest rows and scrolled into
the history, 100 messages and 20,000 messages each build 22 styled rows and
count 11 lines. Without the per-line skip the 20,000 case builds 1,022 rows
against 200; without the cache it counts 20,022 lines against 122. Both
failures are in `a_tens_of_thousands_of_lines_session_renders_at_the_cost_of_the_window`,
which reads counters rather than a wall clock, so it cannot be flaky.

The count is read from the cache by the drawing clamp through a `&SessionView`,
because a clamp needing `&mut` would force every drawing frame to take one; a
stale cache is counted on the spot instead, which is what the buffer fixtures
exercise.

Exactness is pinned against the whole transcript rather than a second windowing
of the same code — a window that is merely self-consistent would pass a fixture
comparing it with itself
(`the_window_is_exact_at_every_offset_of_a_long_session`, over eight offsets
including both ends), and cache invalidation is pinned for the three things
that actually change a transcript (`the_counts_follow_a_stream_a_resize_and_a_clear`).

A counting global allocator would be the direct instrument here and this crate
cannot have one: the workspace forbids `unsafe`. The counters sit on the two
operations the contract names instead.

**Shipped:** the golden gate. Every other fixture here asks a question —
is the tag there, do the counts agree, does the window land on the right
rows — and a question is answered by looking for something, so a frame can
be wrong in a place nobody thought to look for. The golden gate asks the
other kind: *is this frame exactly this frame*. Twenty-two named states —
`empty`, `streaming`, `tool`, `error`, `approval`, `palette`, `markdown`,
and `status`, which carries every strip at once, among them — are rendered
through `TestBackend` and compared cell for cell against
`crates/tuilib/tests/golden/*.snap`.

The encoding is **per cell and includes the style**, not just the glyph,
merged into runs per row so a bordered row is three lines of diff rather
than eighty. A text-only golden would be blind to a colour change, and a
colour change is a change: `Mark::Code` is drawn in a distinct colour
precisely so that it is visible. Verified by mutation — recolouring the
code run from `Cyan` to `LightCyan` changes no glyph and fails the gate,
naming `row 01` and showing `Cy-Rs--[cargo test]` against `Lc-Rs--[cargo
test]`.

Its own sensitivity is pinned rather than assumed
(`one_changed_cell_is_rejected_and_named`): one cell is changed in a drawn
frame and the comparison must reject it and name that cell, a second time
for a style-only change, and a third time for a cell in the last row and
column so a gate that only notices changes near the top is caught too.
That fixture is the one that would rot first — a comparator that quietly
compared less than it claims to keeps passing while the gate above it stops
meaning anything.

Regeneration is explicit: `EVE_UPDATE_GOLDENS=1 cargo test -p wisp-tui
--test golden`. A gate that silently rewrote itself would agree with
whatever the code did today, which is the one thing a golden gate is not.
Writes go through a temporary file and a rename, so a half-written golden
— which reads as a deliberate expectation and passes — cannot survive.
Failures name the row and character and tell the reader to read the diff
before regenerating.

No TTY is involved: `TestBackend` is an in-memory grid, so this runs
headless and needs no terminal to restore.

**Shipped:** the diff view — the feature the deleted crate had and the
re-opened contracts never covered. `/diff` opens a panel over the
transcript showing every file edit this session has applied, one row per
diff line with its line number, its sign, and its colour: red for a
removal, green for an addition, bold for a `---`/`+++`/`@@` header, dim
for context.

It renders from **view state**, and the state is the diff's *structure*
rather than its text. `frontend::view::diff_lines` produces
`Vec<DiffLine>` — `Header`, `Context`, `Removed`, `Added`, `Truncated`,
`NoChanges` — and both surfaces read it: `render_unified_diff` formats it
for the approval prompt and the web projection, and the TUI colours it. A
renderer that decided a removal by reading the first character of a
formatted line would be parsing a string to recover what the diff already
knew, and the formatter's idea of a removal and the renderer's would be
free to disagree — invisibly, until someone looked at a frame. Making
`render_unified_diff` derive from `diff_lines` is what makes that
impossible rather than unlikely; its existing twenty-odd fixtures pin the
text byte for byte, and they were run against the derived implementation
unchanged.

The rows are computed once, when an edit is applied, and stored. A view
that re-diffed on every frame would do the most expensive thing in the
surface sixty times a second to draw the same twenty lines — the reason the
transcript's own row-count cache exists.

Keys are the view's while it is open: `Up`/`Down`, `PageUp`/`PageDown`,
`Home`/`End` and `Esc`, and anything else is left alone rather than
swallowed. The window is clamped to the rows by both `scroll_by` and
`scroll_to`, so it cannot be pushed past its own end and show blank space
where there are no more changes — the fixture drives both paths, because a
fixture that drove only one would leave the other free to run off the end.

It is bounded at `MAX_DIFF_ROWS` across the whole session, and says so with
the truncation marker rather than simply ending.

Snapshot coverage is its own: `diff`, `diff-narrow` and `diff-unchanged`
alongside the other eight states, plus `the_diff_view_scrolls_over_its_rows_and_stops_at_the_end`
and `the_diff_view_draws_the_views_own_rows_in_order`.
`diff-narrow` is drawn at 24 columns, below the panel's own floor, and
asserts that **nothing** is drawn: a one-column body is a column of
characters, and a misleading fragment is worse than none.

**Shipped:** the help overlay, the third of the modals. `/help` opens a
panel over the transcript listing every command grouped by category — the
heading in yellow, the name in cyan, the argument hint dim, the summary
plain, and the `surface=…; trust=…` markers dim, or **red on a destructive
command's name as well as its markers**, because an operator scanning a
reference list reads the names and not the bracketed metadata at the end
of each line.

It renders from view state, and the state is the registry's *structure*.
`frontend::view::HelpEntry` carries category, name, argument, summary,
surface, trust and destructive as fields, and `HelpView` holds the sorted
list. The panel reads those fields directly rather than a formatted line,
for the same reason the diff panel reads `DiffLine`: the registry knows
all seven separately, and recovering them from the text `wisp help` prints
would be a second reader of a format with one author.

`CommandRegistry::help_entries()` produces that structure, and `help()` is
now **derived from it** rather than walking the specs a second time — so
the overlay and `wisp help` on a pipe describe the same list, in the same
order, with the same markers. The registry's existing help fixture pins
the markers each of its named commands carries, and the session's
`exec_turn("/help")` fixture pins the projection a headless turn returns;
both were run against the derived version unchanged. Neither is a
byte-for-byte snapshot of the whole listing — what holds the text exactly
is that the old and new formatters are the same two `format!` strings
re-fed the same fields. The overlay half of that comparison is retired
with the terminal surface (`docs/design/plain-cli-v0.md`): `wisp help`
on a pipe is now pinned by `help_lists_the_prompt_loop_and_marks_retired_surfaces`,
which fails when a summary, category or marker differs.

`/help` still pushes the text into the transcript, because the overlay
cannot answer three questions the transcript can: what survives the
overlay closing, what `copy_text` exports, and what a **headless** turn
returns — there is no overlay outside a terminal. Both, not either.

Two row-count traps, both the shape of the transcript's, both found by the
fixtures rather than by reading:

`HelpView::row_count` counts *rows* — commands, category headings, and the
blank separator between groups. A panel that skipped *entries* by that
offset would be short by exactly the headings and blanks, which is why
`draw_help` builds the whole row list and slices it. A `debug_assert_eq!`
against `row_count()` keeps the two from drifting again.

And the **scroll bound** needs the panel's body height, not the region's.
An overlay draws a border, so its body is two rows shorter; a bound
computed against the region cannot reach the last page, and a long
reference stops two rows short of its own end. `layout::overlay_body_height`
is the one place that rule lives, used by the driver, by the panel, and
by the fixtures.

Snapshot coverage is its own: `help`, `help-narrow` (30 columns, below
the panel's width floor, asserting **nothing** is drawn) and
`help-scrolled`, which uses a 28-row reference and really is scrolled —
its title reads `9-27/28`, so a "scrolled" golden that did not scroll
could not pass under that name. Plus `the_help_panel_groups_the_entries_it_is_given_and_stops_at_the_end`
and `a_help_row_that_does_not_fit_drops_its_markers_whole`: a row too wide
for its markers drops them **whole**, because a clipped
`[surface=session; trust` reads as a command with no trust level — a
plausible reading, which is why nothing downstream would catch it.

**Shipped:** mouse capture and the wheel. The surface asks for capture on
entry and releases it on teardown, and a wheel notch moves the transcript
**three rows** in either direction. Nothing else a mouse can do moves
anything: a click, a drag, a motion and a horizontal notch all map to
nothing and cost no redraw.

Three is `frontend::view::WHEEL_ROWS`, a named constant rather than a
literal at the call site, because "three rows" is one fact and two
literals can disagree. A notch is a much larger gesture than a key press
— the hand moves rather than the finger — and one row per notch turns
reading back through a long answer into dozens of presses, which is the
outcome the wheel exists to avoid.

The wheel is the **view's** decision, not the driver's.
`crossterm::event::MouseEvent` becomes `InputKey::WheelUp`/`WheelDown`
in one mapping beside `tui_input_key`, and `SessionView` says how far.
A driver that turned a notch into a scroll of its own would be a second
implementation of what the browser surface already drives through the same
key. The mapping is also why a click is inert: capture is what took the
terminal's own text selection away, and giving a click a meaning would
give back less than capture took.

With an overlay open the wheel is ignored, and the palette says so
explicitly: its match list is clipped rather than paged, so a notch has
nowhere to land, and `PaletteAction::Ignored` means it does not even cost
a frame.

**Capture is released first on the way out**, before the alternate screen
and before the mode. Capture is what makes a terminal report clicks and
wheels instead of selecting text, so a capture that outliving the surface
leaves an operator with a shell whose selection has silently stopped
working. `term.rs` states its lifecycle as two named, ordered step lists
rather than three calls in a row, because the mirror of one is what
restores the terminal and the two have to stay symmetric — that symmetry
is what prevents the failure this module exists to prevent.

Pinned without a terminal, which is the point:
`the_teardown_releases_mouse_capture_first` pins the **order** (capture,
screen, mode) and the pairing, not merely that capture is released — a
teardown that released it last would pass a test that only asked whether
it was released. `the_teardown_runs_once_even_when_restored_before_the_drop`
runs the real step list through a recording guard and asserts `restore()`
followed by `drop()` runs each step exactly once, because "restore, then
drop" is the driver's ordinary path rather than an odd one. A setup that
fails halfway undoes the steps it applied, by running the **tail** of that
same leave list — the two are mirror images rather than the same list,
because a teardown unwinds the setup, so undoing enter steps `0..=i` is the
tail of `leave_steps` and not its head. `rollback_steps` is that selection,
named and separate from the error path precisely because getting it wrong
leaves raw mode on: an earlier version took the head, undid `mouse
capture` where it needed `cooked mode`, and left an operator in the state
this module exists to prevent on every failure path. It is asserted by step
name for every failing index — the assertion a name-order test cannot make,
and one a counter wired to nothing cannot make at all.

Retired with the terminal surface (`docs/design/plain-cli-v0.md`): the
line session never enables mouse reporting, so there is no flag to
take or release and no wheel mapping to assert. What the pty gate
still proves is the prompt loop itself under tmux —
`the_prompt_loop_answers_on_a_real_terminal_and_leaves_cleanly` types
a line and reads the settled result back, exiting 0 on Ctrl-D.

The wheel mapping assertion (`the_wheel_moves_three_rows_and_every_other_mouse_event_is_a_no_op`
in `wisp-cli`) went with the same retirement: a line session has no
viewport, so there are no row deltas to assert — 3, then 6, then 3,
then 0 belonged to the transcript geometry the plain CLI removed.

**Not yet gated, so not claimed:** clicking a palette row, and clicking
inside the help or diff panels — a separate item from the wheel and
capture this contract names.

## Where the view model lives

The shared view model — `SessionView`, the palette, the diff view, the help
view, the transcript — lives in **`frontend::view`**. It used to live
in `wisp_web::view`, because the browser workbench drew it first and the
module took the host crate's name.

That was wrong in a way the dependency graph made visible: `wisp-tui` and
`wisp-cli` depended on a crate called `wisp-web` for a model with no
transport, no socket and no markup in it, so a terminal binary claimed
to reach the web. The model is transport-independent state that every
reader projects into, and that is exactly what `wisp-frontend` already
promises to be — "frontends are readers" — so it now lives there.
`wisp-web` keeps the service layer and nothing of the model, and
`cargo tree -p wisp-tui` has no path to it at all.

**Held by a gate, not a comment.**
`crates/frontend/tests/view_ownership.rs` (formerly
`crates/wisp-web/tests/view_home.rs` until the workbench retirement
in `docs/design/web-retirement.md` step 3 moved it) walks the tree
and fails on the first `wisp_web::view` outside `wisp-web`, fails if a
terminal crate declares an `wisp-web` dependency, and — after the
crate itself is gone in step 7 — fails if `wisp-web/Cargo.toml` ships
or the workspace `members = [ … ]` still lists `crates/wisp-web`.
Re-pointing every import once does not
hold the move: the next crate to need a role tag reaches for the path it
can see, and the dependency comes back without anyone deciding to add it.

## The pty smoke gate

Everything above is asserted against a `Buffer` or a string. That is
right for most of it and wrong for two things: this surface has had
rendering defects that are **invisible to `TestBackend`** because the
buffer they produce is correct and the terminal they reach is not. Two of
them — a transcript showing its *oldest* rows when it overflowed, and a
role tag clipped off the front of a row — are pinned here.

So `crates/cli/tests/pty_surface.rs` runs the **built binary** under
`tmux`, which is a terminal emulator rather than a mock, and reads the
pane back. Three checks, all at 80x24:

- the surface opens on a real pty, draws a real composer, and Ctrl-D
  leaves it with status 0 read out of the pane the process itself
  printed to;
- an overflowing transcript keeps its **newest** rows on screen — the
  last category `/help` pushes is visible *and* the first row is not,
  which is what makes it an overflow rather than a short transcript;
- every visible **entry** shows its role tag in front of its first row.

`/help` is what fills the transcript in the overflow check: a builtin that
needs no provider and no network, pushing more lines than the window can
hold. The tag check deliberately does *not* use it — the whole listing is
one entry, so every visible line of it is a wrapped continuation that
correctly has no tag. It reads the startup transcript instead, where the
surface pushes several separate system entries.

**tmux is required, not optional.** There is no meaningful fallback:
without a pty there is nothing to look at, and a gate that prints
"skipped" and passes is the failure this repository keeps warning about.
The fixture says so and fails, and CI installs it
(`.github/workflows/quality.yml`). Headless throughout — a detached
session, no window.

Navigation *is* gated now, at both ends: the key mapping, its redraw
answers and the untyped-key no-op in the shared view model
(`every_contract_key_maps_to_a_view_action_and_a_redraw_answer`,
`an_unmapped_key_changes_nothing_and_says_so`), the same keys driven as
real crossterm events through the TUI driver
(`the_tui_key_path_scrolls_the_transcript_and_reports_the_redraw`), and
the pixels that follow, including the clamped top and the keys below it
(`scrolling_moves_the_window_over_the_same_history`,
`from_the_top_the_downward_keys_move_the_window`,
`a_top_past_lines_wider_than_the_first_row_still_shows_rows`,
`a_wider_window_after_the_measurement_shows_the_top`) and the
count/draw agreement the clamp rests on
(`an_entry_counts_the_rows_it_will_draw_at_every_width`).
