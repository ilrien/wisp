# The surface gap — a tasklist for the returned TUI

**Status:** 2026-11-13, against Wisp revision `91c2e8ee` (the
fullscreen-surface-return increment). The observation that opened this
record is the operator's screenshot of a resumed session,
`~/Pictures/Screenshots/Screenshot_20261113_201250.png`: a transcript of
raw `call:` / `sys:` tagged lines, an approval line per auto-allowed
call, a provider 429 dumped as raw JSON twice, and `name done` tool
rows. The operator's words: *"realistically we are still faily behind
… like this is how we look like curr"*.

The substrate is ahead of the field — the journal, the conformance
gates, the approval model — and this record does not re-argue that
(see [`cli-capability-comparison.md`](../research/cli-capability-comparison.md)).
What it ranks is the gap between what the returned fullscreen surface
*draws* and what the field's surfaces draw, because that is the axis
the operator meets first. Every gap below is wiring or taste against
machinery that already exists in this tree; none is a new engine.

Execution is a `/list` queue of nine short items: this record first,
then one item per gap, each its own commit and audit. The queue order
is the ranking below.

> **Amendment (2026-11-13, after the first audit):** the original S7
> conflated two facts — the argv command ships, and the fullscreen
> surface does not surface it — and kept only the first. The gap the
> objective names is the second: the roadmap lists *surfacing the
> completion script on the fullscreen surface* as open code work
> (`docs/roadmap.md:115`, `:121`). S7 now records that gap with a
> code-level fix; the stale comparison cell is its own entry, S8.

## The method

- **Wisp's side is this tree at `91c2e8ee`.** Every "Wisp does X" cites a
  file and line a reader can open. The screenshot is named where it is
  the evidence; code is named where code decides.
- **The field's side is not re-read here.** The reference columns are
  the dated ones in
  [`cli-capability-comparison.md`](../research/cli-capability-comparison.md)
  (Pi 1.4.0 exact, OpenCode from its docs, 2026-10-20). This record
  adds no competitor claims of its own.
- **Pins are named, not weakened.** Where a fix touches an existing
  assertion, the assertion's intent is stated here so the repair makes
  the claim true instead of deleting the check.

## The verdict, by region

| Region | Where the surface stands |
|---|---|
| Resume | **Behind.** A resumed session replays raw journal lines; a live turn renders structured rows. The field re-renders a resume identically to live. |
| Transcript noise | **Behind.** Every policy-allowed approval and every internal protocol event prints a transcript line. The field prints nothing for a decision nobody made. |
| Errors | **Behind.** A provider failure dumps raw JSON as a sys line and again as the error bar. The hint is already appended; the JSON is the noise. |
| Tool rows | **Partly behind.** Live rows carry name/subject/status; the elapsed fact exists in the view but is not drawn, and replayed rows have no elapsed because the journal does not carry one. |
| Search | **Built, undrawn.** `find.rs` is implemented and handled; the fullscreen surface has no chord and no UI. |
| Palette | **Built, disabled.** The view and renderer carry `CommandPalette`; the driver switches it off because nothing draws it. |
| Shell completion, surface | **Built, unsurfaced.** The argv command works; the fullscreen surface has no palette entry, command or chord that reaches the generator. |
| Shell completion, record | **Shipped, misrecorded.** The comparison cell still says "no" for the argv command. |

## The ranked gaps

### S1 — Resume replays the wire format, not the view

**What the operator sees:** the whole upper transcript of the
screenshot — `call: fs/read path=docs/roadmap.md` followed by
`sys: [approval fs/read: AllowedByPolicy — policy allow]`, once per
call, for fifty restored turns.

**Evidence:** `replay_current_journal`
(`crates/cli/src/session.rs:14191`) delegates to
`rebuild_view_from_journal` (`crates/cli/src/session.rs:14687`),
which pushes plain `Role::Call` / `Role::System` chat lines — the call
push at `crates/cli/src/session.rs:14870`
(`view.push_call(&label, "")`, `push_call` defined at
`crates/frontend/src/view.rs:3279`), the custom-event push at
`:14855`; the role tags are drawn verbatim
(`crates/frontend/src/view.rs:952-953`). The live path instead
builds `ToolRow`, settle and result facts
(`crates/frontend/src/view.rs:1187`, `:3031`), which the renderer
draws as rows (`crates/tuilib/src/render.rs:1168`). Two sources, two
shapes — the journal has the facts; the replay throws away their
structure.

**Fix:** replay reconstructs the same view facts the live turn
produces — tool rows with name/subject/status, settle records, result
facts, approval facts — from the journal entries. One view, two
sources. Shipped (item 2): the admission frame carries the call's
arguments after the tool name, so a replayed row names its subject
from the moment it appears, even a call that never settles; the run
fact's two argument shapes (the loop's raw JSON, the drain's named
detail) both read as the live row's named detail; the strip's row
gets the fact's subject; and the TUI's tag rule drops the wire tags
(`call:`, `sys:` on approvals) from tool and approval rows — the row
count reads the same rule, and the line CLI keeps its bytes. The
renderer's model is unchanged; only the tag rule moved.

**Cost:** the replay function and a resume-fixture test. The view API
already exists; this is a projection, not a model change.

**Proof it shipped:** a test resumes a journal fixture and asserts the
replayed view's tool-row names/subjects/statuses equal the live-turn
projection of the same facts; a render-level test asserts no raw
`call:` / `sys:` tagged transcript lines for replayed tool calls.
Both live in the tree: `replay_projects_the_same_rows_a_live_turn_draws`
(`crates/cli/src/session.rs`) and
`replayed_tool_rows_render_without_wire_tags`
(`crates/cli/src/tui.rs`, the driver — the only CLI module that
names a terminal crate).

### S2 — Approval and internal-event noise

**What the operator sees:** one `sys: [approval …: AllowedByPolicy —
policy allow]` line per auto-allowed call, and
`sys: custom: eve/session-phase-v0 {"v":1,"phase":"FAILED"}` —
machinery talking to itself in the transcript.

**Evidence (the gap, before item 3):** every approval decision became
a system chat line (`crates/frontend/src/view.rs:3174`,
`push_system("[approval {tool}: {decision} — {detail}]")`), including
`AllowedByPolicy`. Custom events were dumped verbatim
(`crates/cli/src/session.rs`, `push_system("custom: {text}")`,
now guarded by the `wisp/` skip at `:14979`).

**Fix:** the transcript filters policy-allowed approvals and internal
`wisp/*` protocol events; human-decided approvals still render. The
journal keeps every fact — the filter is a view rule, never a journal
deletion. The journal is the audit substrate; the transcript is a view
over it, and a view may choose what to draw. Shipped (item 3): the
rule lives in `SessionView::push_approval`
(`crates/frontend/src/view.rs`) — only `AllowedByAsk` draws a line,
every decision stays a fact — so both surfaces and both live and
replay paths read one rule; the replay's custom-event catch-all skips
the internal `wisp/` protocol namespace
(`crates/cli/src/session.rs`) while a plugin's own custom events
still read.

**Cost:** a view-level filter and tests.

**Pins repaired, not deleted:** `allow_runs_and_names_authority`
(`crates/cli/src/session.rs`) now asserts the authority is named
as a fact in `view.approvals()` and that an automatic grant draws no
transcript line — the intent (the grant's authority is recorded and
readable) survives on the fact, which is where the audit reads it.
The model-Ask pin (`[approval tool/shell` after a `y` answer) is
unchanged: a human-decided approval still draws.
`crates/frontend/src/view.rs:3511` and `:3527` skip `"[approval "`
lines when reading system text; their intent (approval lines are not
prose) is unchanged by the filter.

**Proof it shipped:** a test asserts an `AllowedByPolicy` fact and an
`eve/session-phase-v0` event are present in the journal but absent from
the view's chat lines, while a human-decided approval still renders:
`policy_grants_and_internal_events_stay_in_the_journal_not_the_transcript`
(`crates/cli/src/session.rs`), reading the journal back through its
own reader.

### S3 — Provider errors dump raw JSON, twice

**What the operator sees:** the 429 in the screenshot — the full
provider JSON as a `sys:` line *and* again as the red error bar.

**Evidence (the gap, before item 4):** the sys line's third slot was
the raw provider payload (`ProviderLiveness.detail = error.to_string()`),
and the red error bar repeated it
(`show_error("provider turn failed: {error}")` at the two generic
failure arms). The actionable hint was already there; the JSON blob
was the noise, and it was printed twice.

**Fix (shipped, item 4):** one human line — provider, status class, a
human classification, the existing switch/login hint — with the raw
payload kept in the journal and behind the result-expand path, not in
the transcript.
- `provider_failure_detail` (`crates/cli/src/session.rs:4152`)
  turns the error variant into human words (a 429 is "rate limited
  (HTTP 429)", a 401/403 "credentials rejected", a 5xx "provider server
  error"); the raw body never enters the line.
- `note_provider_failure` (`crates/cli/src/session.rs:6186`) draws
  that one line through `SessionView::push_provider_error`
  (`crates/frontend/src/view.rs:3431`) and journals the raw payload;
  the raw `show_error` bar is gone from both failure arms — the status
  row carries the failure, the line carries the fix.
- The raw payload rides behind the existing results chord: a hidden
  `CallResult` previews nothing collapsed and reveals the whole body
  on `Ctrl+T`. Hidden results are excluded from the reply, report, and
  journal-compare readers, so a failure is never mistaken for a call's
  answer.
- The raw payload is journaled as `eve/provider-failure-v0`
  (`crates/looplib/src/lib.rs:116`, `ProviderFailure`), and the replay
  reconstructs the same human line and hidden raw from it
  (`crates/cli/src/session.rs:15034`) — a resumed session reads
  exactly what the live one said.

**Pins repaired, not deleted:** the context-budget pin
(`followup_history_over_budget_ends_chain_before_socket`) now asserts
the breach is said as one human failure line and visible behind the
expand chord — the raw "exceeds context budget" body moved out of the
banner into the chord, which is the fix's design. The denied-call pin
(`the_input_path_answers_a_pending_approval`) is unchanged in intent: a
hidden failure is not a call result, so `last_result_text` still reads
`None` for a call that never ran.

**Cost:** a classification function, a hidden-result carrier, a
journal fact, and a fixture test.

**Proof it shipped:** `a_rate_limit_draws_one_human_line_and_keeps_the_raw_payload_out_of_the_transcript`
(`crates/cli/src/session.rs:28837`) feeds a 429 whose body is provider
JSON and asserts exactly one human-readable error line naming the
provider and the switch/login hint, no raw JSON in the transcript text,
the raw revealed only by the expand chord, and the same reading
reconstructed from the journal on replay.

### S4 — Tool rows: elapsed exists but is not drawn; replay has none

**What the operator sees:** `fs/list done`, `git/status done` — no
elapsed, no result preview in the frame, and no subject on the replayed
rows. The bottom strip is per-tool-name by design
(`crates/frontend/src/view.rs:1182-1187`, `StripState` — a summary,
not the per-call rows); the per-call rows do carry a subject when live.
The replayed rows lose it because the rebuild pushes empty arguments
(`crates/cli/src/session.rs:14870`), and the subject is derivable
from the journal's call arguments via `callargs::subject`
(`crates/cli/src/callargs.rs:84`).

**Evidence (the gap, before):** `draw_tools` drew name, subject,
status/reason but not `took`; the replayed strip row had no elapsed
because the rebuild's call-fact arm called `set_tool_detail` (which
clears `took`) and never `settle_tool`, while the live strip writes it
through `sync_tool_strip`. The result-preview seam
(`RESULT_PREVIEW_LINES = 10`, `RESULT_CHORD = "Ctrl+T"`,
`crates/frontend/src/view.rs`) existed but had no render coverage.

**Fix (shipped across items 2–5):**
- `draw_tools` draws `took` on settled rows
  (`crates/tuilib/src/render.rs:1206`, "Took {elapsed}").
- The replay derives the subject from the journal's real call
  arguments via `callargs::subject` (item 2), so a resumed row names
  what the call acted on instead of arriving empty.
- The replay's call-fact arm now writes the strip elapsed with
  `settle_tool` after `set_tool_detail`
  (`crates/cli/src/session.rs:14983`), mirroring the live
  `sync_tool_strip` (`crates/cli/src/session.rs:9554`) — the
  duration was already in the journal fact (`took_ms`); the gap was
  that the replay never put it on the strip. Old records without a
  duration still read as `None`; the append-only journal is unchanged.
- The collapsed result preview rides the existing expand seam:
  `attach_result` joins the output to the call's row live
  (`crates/cli/src/session.rs:8873`) and on replay
  (`crates/cli/src/session.rs:14907`), collapsed to
  `RESULT_PREVIEW_LINES` and revealed whole by `toggle_results`.

**Cost:** a replay settle call and render tests; no journal schema
change was needed — `took_ms` was already carried.

**Proof it shipped:** render tests assert a settled `fs/read` row shows
its path subject and elapsed
(`a_settled_fs_read_row_names_its_path_and_how_long_it_took`,
`crates/tuilib/src/render.rs:2266`), the preview is collapsed by default
within `RESULT_PREVIEW_LINES`
(`a_call_result_is_collapsed_to_a_preview_by_default`), and the expand
chord reveals the full result (`the_expand_chord_reveals_the_full_result`).
The replay-parity test (`replay_projects_the_same_rows_a_live_turn_draws`)
now mirrors the live `settle_tool`, so it proves the resumed strip row
carries the same elapsed as the live one.

### S5 — Transcript search is built and undrawn

**What the operator sees:** no way to search the fullscreen
transcript; Pi binds `ctrl+shift+f`.

**Evidence (the gap, before):** `crates/cli/src/find.rs`
(compile, match, collect, excerpt) was wired to a session handler
(`cmd_find`) but the fullscreen driver named neither find nor search;
the capability existed and nothing drew it.

**Fix (shipped, item 6):** a chord and a match/excerpt UI, Pi's
`ctrl+shift+f` as the reference; the line CLI's `/find` is unchanged.
- `Ctrl+Shift+F` maps to `InputKey::Search`
  (`crates/cli/src/tui.rs`, both the shifted-`f` and uppercase-`F`
  reports); the session opens a modal search overlay that owns the
  keyboard while open.
- The query is edited in the view (`SearchState`,
  `crates/frontend/src/view.rs`); Enter runs the shared engine over
  the view's own lines (`run_transcript_search`,
  `crates/cli/src/session.rs:14389`), so a hit maps straight to the
  row navigation scrolls to. The matcher, budget, and excerpt are
  `find.rs`'s — the two surfaces agree about what a match is.
- The bar draws the query, the caret among the hits, and the current
  excerpt (`draw_search`, `crates/tuilib/src/render.rs:365`); `Up`/`Down`
  step with wraparound and scroll the transcript to the match
  (`scroll_to_line`, `crates/frontend/src/view.rs:2985`, using the
  frame's row counts the driver measures).
- [`tui-return-v0.md`](../design/tui-return-v0.md)'s planned-absence
  list no longer names the search chord; it is recorded as shipped.

**Cost:** a chord, a search overlay state, a one-row bar, a
scroll-to-line, and tests. The session stays terminal-free: the
scroll-geometry test lives in the driver, the only module that may
name a terminal crate.

**Proof it shipped:** a session test drives the chord and asserts the
search UI opens, a query produces matches, and the caret steps them
(`ctrl_shift_f_searches_the_transcript_and_steps_the_hits`,
`crates/cli/src/session.rs:17449`); a driver test asserts navigation
scrolls the transcript to the match
(`search_navigation_scrolls_the_transcript_to_the_match`,
`crates/cli/src/tui.rs:333`); a render test pins the bar
(`the_search_bar_draws_the_query_and_the_current_hit`,
`crates/tuilib/src/render.rs:2330`). The design doc no longer lists the
chord as absent.

### S6 — The palette is built and switched off

**What the operator sees:** no command palette; the field's surfaces
open one on a chord.

**Evidence (the gap, before):** the driver disabled the slash opener
(`chat.set_palette_on_slash(false)`) and no chord opened the command
palette. The widget (`CommandPalette`), its draw path (`draw_palette`),
and its selection-executes path (`PaletteAction::Dispatch` ->
`run_slash_with_pump`) all already existed — the model/provider pickers
were the only live use of the widget; the command list itself had no
opener.

**Fix (shipped, item 7):** an opener chord; the draw and dispatch paths
were already present and are reused, not rebuilt.
- `Ctrl+P` maps to `InputKey::ControlP`
  (`crates/cli/src/tui.rs:80`); the session opens the palette over
  the registry (`open_command_palette`,
  `crates/cli/src/session.rs:14382`), reprojecting the rows from
  `CommandRegistry::builtins().session_specs()` plus trusted
  contributions on open — the same registry the slash router
  dispatches, so the list and the dispatcher cannot disagree (one
  registry, no second command list).
- The query fuzzy-filters the registry names (`CommandPalette::filtered`,
  `crates/frontend/src/view.rs`); the existing `draw_palette`
  renders the rows under a "commands" title, and selecting a row
  dispatches that command through `run_slash_with_pump`, the same path
  a typed line uses.
- The line CLI is unchanged: `plain.rs` uses its own `EscapeKey`
  mechanism and never produces `ControlP`; its `/`-on-empty-composer
  palette is untouched.
- [`tui-return-v0.md`](../design/tui-return-v0.md)'s planned-absence
  list no longer names the palette; it is recorded as shipped.

**Cost:** an opener chord and a session method; the widget, draw path,
and dispatch were already built. Tests pin the chord, the filtering,
the dispatch, and the drawn rows.

**Proof it shipped:** a session test opens the palette via the chord,
asserts the rows are the registry's commands, that a query fuzzy-filters
them, and that selecting a row dispatches that registry command
(`ctrl_p_opens_the_registry_palette_filters_and_dispatches`,
`crates/cli/src/session.rs:17873` — selecting `help` opens the help
overlay); a driver test pins the chord
(`the_palette_chord_is_ctrl_p_and_a_bare_p_still_types`,
`crates/cli/src/tui.rs:336`); a render test pins the command rows
under the "commands" title
(`the_command_palette_draws_registry_rows_under_a_commands_title`,
`crates/tuilib/src/render.rs:2367`). The design doc no longer lists the
palette as absent.

### S7 — Shell completion is built; the fullscreen surface never surfaces it

**What the operator sees:** nothing in the frame — and that is the
gap. From inside the fullscreen surface there is no palette entry, no
session command and no chord that reaches the completion generator;
the operator must leave the surface and already know the argv command
exists. The generator itself works: `wisp completion zsh` prints a
working script today.

**Evidence (the gap, before):** the roadmap names this exact gap, in the same
built-but-undrawn family as S5 and S6 —
`docs/roadmap.md:115`: *"the transcript search engine and the
shell-completion generator are built but not yet drawn back by the
fullscreen surface"*; `docs/roadmap.md:121`: *"surfacing the completion
script … on the fullscreen surface"*; and
[`tui-return-v0.md`](../design/tui-return-v0.md):64-66, under *"a small
set of shipped capabilities is locked behind a surface that never
draws them back"*. The surface confirms it: the TUI palette carries
session commands only — diff, model, trust, undo and their kin, no
completion entry (`crates/tuilib/src/render.rs:4384-4520`,
`palette_commands`) — and the driver names no completion surface
(`crates/cli/src/tui.rs`). The argv half ships: the registry entry
(`crates/cli/src/command_registry.rs:312`, `:1072`), the dispatch
(`crates/cli/src/main.rs:167`), the renderers
(`crates/cli/src/argv_spec.rs`, `render_bash` at 675, `render_zsh`
at 867, `render_fish` at 1061). Observed on the built binary:
`wisp completion zsh` exits 0 with a `#compdef wisp` script;
`wisp completion bash` prints 119 lines.

**Fix (shipped, item 8):** the generator is surfaced on the fullscreen
surface — the registry entry was promoted from argv-only to
`argv+session`, and the session form emits the script into the
transcript, reading the same registry entry and the same `argv_spec`
renderers the argv surface dispatches (one registry, no second command
list).
- `CommandSurface::Both` on the completion spec
  (`crates/cli/src/command_registry.rs`); the argv-only decision
  entry was removed with the promotion, and the palette lists
  `/completion` because `session_specs()` projects the one registry.
- `/completion <bash|zsh|fish>` emits the script into the transcript
  (`cmd_completion`, `crates/cli/src/session.rs:10123`); the
  script's own header carries the install line. Unknown shells and
  wrong arity report a clean error and emit nothing. The argv
  `wisp completion` is unchanged.
- The gate-pinned counts moved with the promotion: G4 in
  [`pi-gap-tasklist.md`](pi-gap-tasklist.md) now reads 25 argv-only /
  10 argv+session / 34 session (total unchanged at 69), `/completion`
  left the argv-only list, and the recheck is re-dated 2026-11-14.
  [`cli-capability-comparison.md`](../research/cli-capability-comparison.md)
  no longer claims Wisp lacks a completion script (the table cell, the
  gap item, and the ranked move are corrected, re-dated the same day).
- [`tui-return-v0.md`](../design/tui-return-v0.md) records the
  generator as drawn, and [`roadmap.md`](../roadmap.md)'s surfacing
  entry is closed, in the same commit.

**Cost:** a surface promotion, one session handler wired to the
existing renderers, and tests. No new engine — the renderers and the
registry entry already existed.

**Proof it shipped:** a driver test types `/completion zsh` through the
surface's own command path — the slash opens the palette, the query
filters to the registry's completion row, Enter dispatches — and
asserts the emitted script is drawn in a real frame
(`completion_zsh_dispatches_from_the_palette_and_draws_the_script`,
`crates/cli/src/tui.rs:404`); a session test asserts the zsh script
carries the `#compdef wisp` header and the install tail, that fish comes
from the same renderers, and that unknown shells / wrong arity emit
nothing (`slash_completion_emits_the_argv_script_and_refuses_unknown_shells`,
`crates/cli/src/session.rs:17993`). The claim gates
(`comparison_claims`, `pi_gap_claims`) pass on the updated pins; the
roadmap's surfacing entry is closed and the design doc no longer lists
the generator as undrawn.

### S8 — The comparison record says "no" for a shipped argv command

**What the operator sees:** nothing — this half of the old S7 is in
the record, not the binary, and it is separately scoped from S7: the
argv command ships, and the field-comparison cell denies it.

**Evidence:**
[`cli-capability-comparison.md`](../research/cli-capability-comparison.md):163
still carries `| Shell completion script | no |` while the binary
ships the generator — observed: `wisp completion zsh` exits 0 with a
`#compdef wisp` script, `wisp completion bash` prints 119 lines (the
citations are S7's). The command count does not move — the entry is
already among the gate-pinned sixty-nine — so the count pins stay as
they are.

**Fix:** correct the cell to "yes" with the argv command named, and
re-date the recheck. Prose only; the roadmap's *surfacing* entry is
S7's to close, not this one's.

**Cost:** prose in a gate-pinned doc, with the pins re-run.

**Proof it shipped:** `cargo test --offline -p wisp-cli comparison_claims
pi_gap_claims` passes on the unchanged count pins; the comparison cell
reads "yes" and names `wisp completion`.

## Boundaries

- The journal remains the append-only audit substrate. Every filter
  here is a view rule; no journal fact is deleted or rewritten.
- The line CLI's byte contract
  ([`plain-cli-v0.md`](../design/plain-cli-v0.md)) is unchanged: pipes,
  redirects, scripts, `wisp chat`, `wisp exec` keep exactly their bytes.
- No protocol v0 changes, no network or registry additions, no new
  engines: every fix wires machinery already in this tree.
- Images and the queue-row increment remain the documented planned
  absence in `tui-return-v0.md` unless a later item takes them; S5, S6,
  S7 and the mention-picker increment amend that list only for what
  they ship.
- Existing pins are repaired by making the claim true, never by
  deleting the check; the return-contract gate
  (`crates/community/tests/claim_loop.rs`) stays green throughout.

## Queue mapping

| Item | Gap | One-line contract |
|---|---|---|
| 1 | this record | the doc exists, every Wisp claim cites a real file:line, gates green, no code changes |
| 2 | S1 | replayed view equals the live projection; no raw tagged lines |
| 3 | S2 | policy-allowed approvals and internal events out of the transcript, kept in the journal |
| 4 | S3 | one human error line; raw JSON in the journal, not the transcript |
| 5 | S4 | elapsed drawn and journaled; collapsed preview expandable |
| 6 | S5 | search chord + UI; design doc amended |
| 7 | S6 | palette drawn + wired; design doc amended |
| 8 | S7 | the fullscreen surface surfaces the generator; TUI test observes the script; roadmap entry closes |
| 9 | S8 | the comparison cell says what ships; count pins pass unchanged |