# The fullscreen terminal surface returns — v0 contract

Fresh sessions run allowed tools without prompts. [Current tool approval contract](safety-yolo-v0.md)

> **Status:** operator decision, 2026-11-12. Supersedes the
> 2026-10-29 retirement (`archive/tui/retirement-20261029/PROVENANCE.md`,
> pre-cut revision `1187bbc5`). The archive stays as historical
> reference and as the source tree this contract restores from; it is
> not deleted and its provenance anchor does not move.

## Conversation layout

Wide terminals center the transcript, composer, and status in a
112-column reading area. Short conversations start at the top with the
composer fixed near the bottom. Taller conversations show the newest
rows that fit. Page Up and the mouse wheel reach earlier messages.

On reopen, the startup card shows the resume status. Typing reveals the
recent transcript at the current terminal size. Replayed tool calls
appear inline with their original results. The strip above the composer
shows recent tool activity and keeps replayed failures visible.

## The decision

Three decisions, taken together, because each one alone would be a
worse product than the three together.

1. **A bare `wisp` on a terminal opens the fullscreen surface.**
   `wisp chat [session-root]`, a pipe, a redirect, and a script keep the
   line loop exactly as it is today: one settled result per submitted
   line, no escape sequence ever. `wisp exec` and `wisp events` are
   unchanged. `wisp tui [session-root]` returns as the explicit name.
2. **The CLI ships no built-in deny list.** `tool/shell` and `bash/run`
   leave `BUILTIN_HARD_DENY_TOOLS`; every restriction is the operator's
   `policy.deny_tools`, which starts empty. The default posture becomes
   what the field actually ships: cataloged tools run without a prompt.
3. **The line CLI is not deprecated.** It is the contract for the bytes
   it has always owned — a pipe, a redirect, a script, `wisp exec`, and
   `wisp chat` by name. The fullscreen surface takes over a terminal, not
   the tool.

This document is the contract for (1). The posture change in (2) is
specified in [`safety-yolo-v0.md`](safety-yolo-v0.md) and lands in the
same commit as this surface, because it changes the safety story the
docs make and deserves its own review. It ships with the empty
deny list: `tool/shell` and `bash/run` are ordinary catalog entries,
and every restriction is the operator's `policy.deny_tools`.

## Why the retirement was right for its moment, and wrong now

The 2026-10-29 retirement was not a claim that the renderer was bad. The
archived crate's own header says what it was: a pixels-only surface that
"renders the same `frontend::view::SessionView` the RPC surface
projects, which is why parity between the two is a test rather than a
hope". Ten thousand lines, twenty-five golden frames, and a boundary
test that fails if a terminal reference appears outside the driver module.

What the retirement correctly recorded is narrower: **the default
experience**. A default that seizes the alternate screen takes the
operator's scrollback with it, and the line loop's bytes are what a
script, a pipe and a redirect have always owned. The archived amendment
kept `wisp tui` and made the default the line loop for exactly that
reason.

That trade-off is now losing on the axis that decides which harness
people use. Every population leader in the field is a full-screen,
multi-panel, pre-hooked surface — opencode, codex, claude code, pi, omp.
The roadmap already measured this against the field and wrote it down
(`docs/roadmap.md`): the line CLI is "not a fullscreen transcript UI" and
is behind on "images, transcript search, visible mid-turn queue… or
picker for `@` mentions". Two of those were already **built**; both
are now drawn on the fullscreen surface:

- **Transcript search** is implemented — `crates/cli/src/find.rs`
  (compile, match, collect, excerpt) wired to a session handler
  (`cmd_find`) and, since the search chord shipped, to the fullscreen
  surface: `Ctrl+Shift+F` opens a query bar over the transcript, the
  engine's hits scroll into view, and `Up`/`Down` step them. The line
  command `/find` is unchanged.
- **Shell completion** is implemented — `crates/cli/src/argv_spec.rs`
  generates bash, zsh and fish scripts (`render_bash`, `render_zsh`,
  `render_fish`) — and, since the completion command was promoted to
  `argv+session`, the fullscreen surface emits them too: `/completion
  <shell>` prints the same script into the transcript, and the palette
  lists it because it projects the one registry.

The honest reading: those shipped capabilities are no longer locked
away — the surface draws them back (search by chord, completion by a
palette-listed registry command), and what remains absent is named
below rather than silent.

## What the archive gives back

The split between what died and what stayed is the whole reason this is
a reconnection rather than a rewrite.

| Layer | Where | State | Size |
|---|---|---|---|
| View model, collapse/palette/completion/approvals/diff | `crates/frontend/src/view.rs` | **alive** | 5,057 lines, 183 `pub fn` |
| Declarative plugin UI contributions | `crates/frontend/src/contrib.rs` | **alive** | 466 lines, budgets pinned |
| Renderer | `archive/…/crates/tuilib/src` | archived | 10,603 lines |
| Terminal driver | `archive/…/crates/cli/src/tui.rs` | archived | 463 lines |

Every public type the archived renderer imports still exists in the live
view model — verified by name against `view.rs` for `ChatLine`, `Role`,
`SessionView`, `ToolRow`, `CommandPalette`, `CompletionCandidate`,
`ApprovalFact`, `CallRecord`, `SettleRecord`, `ResultFact`, `Activity`,
`Banner`, `StripState`, `StatusSnapshot`, `PermissionPrompt`, `DiffLine`,
`HelpEntry`, `PaletteCommand`, `PaletteAction`, `StartBlock`,
`StartFact`, `StartCardRow`, plus `toggle_results`,
`truncate_rows`, `MAX_DIFF_ROWS`, `RESULT_PREVIEW_LINES` and
`RESULT_CHORD`. The port is a recompile against a moved API, not a
rebuild of a model.

Archived renderer, by module:

| Module | Lines | What it draws |
|---|---|---|
| `render.rs` | 5,736 | transcript, tool rows, approvals, palette, diff, start card, strip |
| `layout.rs` | 2,029 | the frame's regions, narrow/wide fitting, scroll |
| `styles.rs` | 1,291 | the theme grammar shared with `dist/themes/*.toml` |
| `markdown.rs` | 741 | fenced code, emphasis, links in model text |
| `term.rs` | 592 | raw mode / alternate screen / mouse capture, restore-on-drop |
| `start.rs` | 145 | the start card |
| `lib.rs` | 69 | the crate boundary and the frame-work counters |

Its verification apparatus comes back too: `golden/` holds 25 exact
cell-for-cell frames (`golden.rs`, 36.2K), `crossterm_boundary.rs`
(7.0K) is the "terminal lives in one module" gate, and
`screenshot_review.rs` (31.8K) plus the archived `.tsv` captures are the
review harness.

### The dependency question is already answered

The 2026-10-29 retirement left the vendored tree intact — deliberately:
`plain-cli-v0.md` says "vendored sources remain offline build inputs even
when no active crate depends on them". Comparing the pre-cut
`Cargo.lock` at `1187bbc5` against today's:

- The pre-cut and restored locks contain the same package-name set;
  the restored dependency graph is present in `vendor/` for the offline
  build, including `ratatui 0.29.0` and `crossterm 0.28.1`.

MSRV is not a risk: ratatui declares `rust-version = "1.74.0"` and
crossterm `1.63.0`, both below Wisp's 1.95 floor, so the `msrv` gate
already covers them without an exception.

The work is a **lock rebuild plus a vendor check**, in the order
`docs/development.md` prescribes (registry surgery with the vendor
pointer moved aside, then `cargo fetch`/`cargo vendor`, restore, and a
locked+offline verification run) — never a network dependency added to a
build that was offline-first.

## The seam

One driver module, one Cargo feature, no second truth.

- **`crates/cli/src/tui.rs` is the only module in the CLI that names
  a terminal library.** The archived `crossterm_boundary.rs` gate is
  restored as an active workspace test and walks the CLI source failing
  on the first reference outside that module — and separately fails if
  the line surface names one at all. This is the same rule the crate
  header stated, and it is the reason the line loop's bytes stayed
  honest through the whole retirement.
- **`crates/tui` returns as a workspace member** with
  `[lints] workspace = true`. It depends on `frontend`, the
  terminal crates, and `unicode-width` for display widths, and on no
  other Wisp crate: no journal, no lock, no quota,
  no provider, no dispatch. A renderer that can reach the executor is a
  renderer that will eventually write to it.
- **The feature is `tui` on `cli`, default-on.** A
  `--no-default-features` build still produces the line binary with no
  terminal crate in its resolved dependency graph, which keeps the
  offline-first, std-only thesis available for CI and constrained
  hosts rather than quietly abandoning it. The lock still lists the
  optional terminal crates — a lock names what the workspace may build,
  not what one feature set resolves — so the graph, not the lock, is
  what this claim is about.

### Naming, and the flag that distinguishes the two openers

`CommandId::Chat` currently carries both a bare `wisp` and `wisp chat`, so
the argv path cannot tell which the operator typed. The seam is one
explicit field rather than an inference from an empty argument list:

- `CommandInvocation` gains `implicit: bool`, set only by the
  empty-argv branch (`crates/cli/src/command_registry.rs:618`). An
  empty `wisp chat` is not implicit; a bare `wisp` is.
- `CommandId::Tui` returns, resolving `wisp tui [session-root]`.
  `wisp tui` on a pipe, a redirect, or with no terminal says so and
  exits 2 naming the surfaces that do not need one — the same
  fail-loud shape the archived driver had.
- `resolve_argv` decides the surface for the implicit case: a terminal
  on **both** stdin and stdout opens the fullscreen surface, anything
  else runs the line loop. The line loop keeps working on a terminal
  without stderr (`crates/cli/src/main.rs:2536` already separates
  those two cases for the editor); the fullscreen surface needs both,
  because a frame drawn on stderr with prompts on stdin is one stream
  short of a screen.

## The surface

The first increment is one usable turn end to end, drawn by the
restored renderer:

| Region | Content | Comes from |
|---|---|---|
| transcript | user lines, model lines, tool rows with status, collapsed results | `SessionView::lines`, `ToolRow`, `result_row_text` |
| composer | the multi-line draft with the completion list under the caret | `InputKey`, `CompletionCandidate`, `MAX_COMPLETION_ROWS` |
| status strip | model, policy, trust, spend, place; drops whole fields when narrow | `StripState`, `StatusSnapshot` |
| activity border | what the run is doing, its subject, its reason | `Activity`, `ActivityPhase` |
| approval prompt | the question with its risk marker, answerable by key | `PermissionPrompt`, `ApprovalFact` |
| collapse | `Ctrl+T` expands and collapses every result at once | `toggle_results`, `RESULT_CHORD` |

The transcript previews up to three lines of each tool result and abbreviates
long lines. Tool headings use the call accent, while output uses the quieter
status color. Empty assistant messages take no screen space, and the activity
strip shows the three most recent tool entries.

That is a complete operator loop: type, watch, approve, read, collapse.
The restore is wholesale, so the surface draws more than that core loop
on day one: the archived renderer and the shared session it reconnects
already carry the overlays below. What is *not* reconnected is listed
after them as **planned absence**, not silent gap.

### What the restore already draws

These come back with the archived renderer and the live session it
plugs into; the restored `golden/` frames pin each one cell for cell.
No new feature work is implied — they are the archive's own behavior,
recompiled against the moved view model.

- **Help overlay** — `Ctrl+O` (and `/help`) opens the command reference
  over the transcript (`show_help_overlay`, `HelpEntry`); the
  `help`/`help-narrow`/`help-scrolled` frames pin it.
- **Proposal diff** — an edit awaiting approval opens its colored diff
  (`open_proposal_diff`, `DiffLine`, `MAX_DIFF_ROWS`); the `diff` frames
  pin it. A rejection retracts exactly the rows it proposed.
- **Mid-turn queue row** — typing during a turn and pressing `Enter`
  queues the draft (`queue_pending_message`), the row above the composer
  draws it (`draw_queued`), and `Alt+Up` (`InputKey::RecallQueue`) hands
  it back without stopping the run; the `queued` frame pins it.
- **Model / provider picker** — `Ctrl+L` opens the model list, or the
  provider list when there is no live pair, over the palette widget
  (`open_model_or_providers`, `PaletteCommand`); the `palette` frame
  pins the widget's drawing.
- **Transcript search** — `Ctrl+Shift+F` (`InputKey::Search`) opens a
  query bar over the transcript (`draw_search`, `SearchState`); the
  host runs `find.rs` over the view's lines, the hits scroll into view
  (`scroll_to_line`), and `Up`/`Down` step them with wraparound. The
  line `/find` is unchanged; the search render test pins the bar and a
  session test drives the chord through to a scrolled match.
- **Command palette** — `Ctrl+P` (`InputKey::ControlP`) opens the
  searchable, registry-backed list of commands over the palette widget
  (`open_command_palette`, `CommandPalette`); the rows are the same
  `CommandRegistry` the slash router dispatches (builtins plus trusted
  contributions), so the list and the dispatcher cannot disagree — one
  registry, no second command list. Selecting a row dispatches that
  command through `run_slash_with_pump`, the same path a typed line
  uses. Every search word must match a row. An exact command or alias
  keeps the rest of the input as its arguments. Search accepts ordered
  shorthand in names and providers, so `minimax3` finds `MiniMax-M3`.
  Literal matches rank before shorthand matches. Model searches can match
  words across the model ID and provider, and Enter switches to the
  highlighted pair. An unmatched multiword search stays open for editing.
  Use `/model <provider> <id>` to enter an uncached qualified model directly.
  The menu shows the selection position in its title and keyboard
  actions in the footer. Rows put command descriptions next to the
  command and highlight the full selection. Destructive actions carry
  an exclamation mark. Model rows show their provider, and saved session
  rows show their name. The `palette` frame pins the widget, a render test pins the
  command rows, and a session test drives the chord through filtering
  to a dispatched command. The line CLI's `/`-on-empty-composer palette
  is unchanged.
- **Shell completion** — `/completion <bash|zsh|fish>` (registry
  surface `argv+session`) emits the same script the argv form prints,
  from the same `argv_spec` renderers, into the transcript; the palette
  lists it because `session_specs()` projects the one registry. A
  driver test types the slash line through the palette and asserts the
  script is drawn in a real frame; the argv `wisp completion` is
  unchanged.
- **The `@`-path picker** — typing `@` opens the completion popup over
  the project's files (`mention_candidates`, the same completer and
  the same project root the line CLI drives), so the list and the
  resolver cannot disagree — one engine, no second picker. A file pick
  keeps its `@` and submits as a mention the resolver inlines; a
  directory pick walks in with its trailing slash and the line stays
  open; the `@` in an email address opens nothing. Session tests drive
  the keystrokes through the popup to the inserted text; the resolver
  rules (regular files only, secret shapes and escapes never offered)
  are pinned once, at the engine. The line CLI's picker is unchanged.

### Image attachment and clipboard

`Alt+A` opens the project file picker for a file attachment. In a local
Linux fullscreen session, `Ctrl+V` reads a PNG from the clipboard using
`wl-paste` on Wayland or `xclip` on X11. The key is configurable as
`tui.paste-image`. An existing fullscreen Ctrl+V binding takes precedence.

The composer border shows `clipboard.png attached`. Paste replaces the
staged image, and Ctrl+C clears the draft and its image. Enter with a
prompt sends the image through the same model capability check and
8 MiB total image limit as file attachments. Images stored for a turn
are recorded with the session's other attachments. Clipboard access is
limited to the idle composer. A failing clipboard read leaves the prior
draft intact. The helper read is limited to 8 MiB and two seconds.

### External editor and context gauge

`Ctrl+G` opens the idle composer draft in `$VISUAL` or `$EDITOR`.
Rebind it with `tui.external-edit` in `keybindings.json`. An existing
fullscreen binding for Ctrl+G takes precedence over the editor default.
Wisp leaves the alternate screen and restores the terminal mode for the editor. A
successful edit returns as a single undoable draft change. Launch and
editor failures leave the draft intact. Modal prompts retain keyboard
ownership, and the gesture is ignored while a turn streams.

The footer's context gauge uses the latest reported fresh input, cache
reads, and cache writes against the live model's context window. It uses
the theme's cancellation colour above 70% and its error colour above
90%, matching the thresholds in `/usage`. Unknown or zero windows omit
the gauge. Narrow footers may omit it to fit higher-priority fields.

### Still planned absence, in this order

1. **Images** in the transcript, through the provider input-limits
   path rather than a second image stack.

## Long conversations: three folds, none of them destructive

The operator's question — "can we hide the longer convos" — has three
answers, and two of them already exist in the live view model.

| Fold | Grain | State | Where |
|---|---|---|---|
| result | one tool call's output | **shipped** | `toggle_results`, `RESULT_PREVIEW_LINES`, `RESULT_CHORD` |
| turn | one exchange's calls, into one line with a count | new | `view.rs` projection over `ToolRow`/`CallRecord` |
| transcript | everything before a boundary, into a summary | new | a fold over the journal |

The third fold is the same fold as the compaction range, and it is the
one that carries the memory lever: the surface draws a window, not a
session.

**Why this is safe here and is not safe in the field.** Because the
journal is the single truth, collapsing is a projection and never a
deletion. Pi and opencode compact or drop; Wisp can re-fold from disk —
`wisp replay`, `wisp find`, and a re-expand all read the same record. A
fold that the operator cannot reopen is a fold that loses work; one that
re-reads a journal cannot.

## Memory: what the renderer does and does not buy

This is stated plainly so the pivot is not sold on a claim it cannot
keep.

- **A renderer does not fix per-agent resident gigabytes.** The roadmap
  already located that cost correctly and already shipped the two
  things that actually move it: per-worker resident bytes through
  `observe`, and the bounded fleet pool (`--concurrency`) so the
  fleet's resident cost is the pool's and not the session count's. A
  fullscreen surface adds one frame buffer and one view model per
  *attended* session; a hundred headless workers have neither.
- **The renderer's own state is bounded where it needs to be.**
  `MAX_DIFF_ROWS = 800` with `truncate_rows`
  (`crates/frontend/src/view.rs:3880`, `:3925`) caps the one
  genuinely unbounded collection; the frame is asserted bounded by the
  archived crate's work counters, not by assertion-in-prose.
- **One unbounded vector is real and is fixed regardless of surface.**
  `SessionView::lines: Vec<ChatLine>` (`view.rs:1724`) grows for the
  whole session, and the line CLI has the same growth. This is a
  `view.rs` defect, not a TUI cost. It is fixed by the third fold above,
  under the same window the surface draws.

## What the docs stop saying

The retirement wrote the opposite of this contract into five places.
Leaving them would make the docs claim what does not ship, which is the
failure this repository's gates exist to prevent. Each is amended in the
same change as this document, with the old claim replaced rather than
quietly deleted:

| Document | The claim it stops making |
|---|---|
| `docs/design/plain-cli-v0.md` | "The fullscreen TUI is retired: `wisp tui` is an unknown command" — the line contract itself is unchanged and is now the pipe/script/`wisp chat` path |
| `docs/roadmap.md` | "The supported human interface is the line CLI" and the 2026-10-29 retirement paragraph |
| `README.md` | "The fullscreen TUI is retired: `wisp tui` is an unknown command" |
| `docs/design/ui-contrib-v0.md` | the header note that the contribution contract "does not claim an active UI renderer" — it now has the renderer it was written for |
| `docs/design/wisp-architecture.md` | item 2, "The supported frontend direction is the line CLI and headless/event readers" |
| `docs/reviews/pi-gap-tasklist.md` | the header's "TUI references describe the retired surface" — dated amendment appended, historical body untouched |

## Verification

The contract is pinned by fixtures on both sides of the boundary, and by
the line surface's byte contract staying exactly as it is:

- **The line surface never emits an escape.** `a_piped_bare_wisp_runs_prompts_and_quits_cleanly`
  and `a_piped_bare_wisp_with_eof_quits_quietly`
  (`crates/cli/tests/default_surface.rs:350`, `:405`) stay green
  unchanged; they are the reason the two openers can share a registry.
- **`wisp chat` on a terminal stays the line loop.**
  `a_chat_on_a_terminal_runs_the_plain_prompt_loop` (`:323`) stays green
  unchanged.
- **`bare_wisp_with_a_terminal_runs_the_plain_prompt_loop` (`:250`)
  flips** to `bare_wisp_on_a_terminal_opens_the_fullscreen_surface`, and
  asserts the alternate screen is entered — the inverse claim, same seam.
- **`eve_tui_is_an_unknown_command` (`:849`) flips** to a fixture that
  `wisp tui` on a pipe refuses with exit 2 and names the surfaces that
  work, and that it creates no session root on refusal.
- **`help_and_session_completion_omit_tui_but_preserve_chat_and_web_notice`
  (`crates/cli/tests/command_registry.rs:366`) flips** to require
  `tui` in the argv inventory and still absent from the session slash
  inventory — the fullscreen surface is an argv surface, not a slash
  command.
- **The frame is asserted cell for cell** by the restored `golden/`
  suite (25 frames) through `TestBackend`, and any changed cell of any
  named state fails.
- **The boundary holds**: the restored `crossterm_boundary` gate fails on
  the first terminal reference outside `crates/cli/src/tui.rs`,
  including in `plain.rs`, `paint.rs` and `ui.rs`.
- **The terminal is always handed back**: `term.rs` teardown mirrors
  setup step for step, and the guard is idempotent, so a failed setup
  leaves no half-state and no operator is left in raw mode.
- **The offline build stays offline**: `bash scripts/verify.sh` and
  `bash scripts/test-gates.sh` pass with the vendor pointer restored and
  the lock rebuilt, and `cargo build -p cli --no-default-features
  --offline` produces a binary whose dependency graph contains no
  terminal crate.
- **The `dist/` and `vendor/` build inputs stay tracked**:
  `git ls-files --error-unmatch dist/loadout/default.json
  vendor/ratatui/Cargo.toml vendor/crossterm/Cargo.toml`.

## What this is not

The surface is a terminal application, not a sandbox. Subprocess plugins
run with ambient user authority; the first paint must keep saying so. No
document in this repository may claim containment, certification, or
isolation on the strength of a renderer.
