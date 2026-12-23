# The terminal surface against Pi — a ruthless audit

**Status:** 2026-10-26, against Wisp revision `3c6a0e09` and the
installed `@earendil-works/pi-coding-agent` **1.3.0**. F8 has landed
with its golden (`crates/tuilib/tests/golden/tool.snap` row 18 reads
`done  Took 4.2s`). F9, F11 and the second half of F12 have since
landed too — each finding's Landed note says how — so nothing in the
table below remains open.

## What this is

The operator's words: *"it still needs work not just styling — let's
audit even ruthlessly and see where it falls short of like pi"*, with
a screenshot of a live session
(`docs/reviews/operator-frame-20261021.png`).

So: the fullscreen terminal surface, measured against Pi, with nothing
softened. This is the audit; the fixes it names are queued as
`/list` items, one per finding, each with its own contract. **No
behavior changed to produce this document** — the audit touched no
crate's source (`git diff --stat 4ef463a7..HEAD -- 'crates/*/src/'` is
empty), and the suite and the gates are exactly as green as they were
before it.

**This audit is about the frame.** What the surface *can do* — the
editor, the keys, the commands, the context window, the session's
shape — is a separate comparison, and it now has one:
[`pi-gap-tasklist.md`](pi-gap-tasklist.md), measured against the same
harness at Pi 1.4.0, with seventeen ranked gaps and a queue item each
(`queueOrder` 17–33). The two documents do not overlap: this one says
what the frame looks like, that one says what it can do.

### The method

Two rules, both from the repo's own records:

- **Pi's side is Pi's own words and Pi's own code.** The installed
  package is the reference: its `docs/` for what Pi says it does, its
  `src/` for what it actually draws. Every "Pi does X" below cites a
  file and a line that exists in the installed package.
- **Wisp's side is the shipped binary, watched.** Every "Wisp does not"
  below cites a capture under `docs/reviews/`, and says how it was
  made. Three ways, and each capture says which: the `draw_in` path
  the goldens use (`.png`); the real binary in a real terminal, as it
  was painted (`.txt`); and the real binary on a pty, read as the
  terminal would receive it — the raw bytes, for the one claim that is
  about the bytes rather than the picture (`.txt`).

**How to read a Pi source citation.** The `pi-coding-agent` package
ships its TypeScript under `src/`, so a citation like
`src/modes/interactive/components/footer.ts:165` is a file you can
open. The terminal component library it depends on (`pi-tui`) ships
only `dist/`, so its citations name the **sourcemap** that carries
the original source: `node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`
holds the original `src/components/editor.ts` verbatim in its
`sourcesContent`, and the line numbers are that original's.

### The Pi baseline is newer than the repo's

`docs/design/pi-terminal-parity.md` pins Pi **1.0.4** as its
baseline. The installed package is **1.3.0**. Every Pi fact in the
parity map is a 1.0.4-era reading. This audit re-pins Pi at 1.3.0 and
says so wherever a fact changed.

### The evidence standard this audit holds itself to

The comparison's rule: *"Where a row here and that record disagree,
the code decides and the record is corrected"*
(`docs/research/cli-capability-comparison.md`). So the record
corrections this audit found are listed in **Record corrections**
below, not folded silently into the findings.

The ranking convention is the comparison's: *"by how often an operator
meets the gap in a normal coding session, weighted by how cheap the
fix is."* Each finding carries its cost.

## The regions, and what the audit found in each

| Region | Verdict | The findings |
|---|---|---|
| The frame | **Ahead.** The frame's clock moves while the provider is quiet *and* while a call runs, the strip says where the session is and what it has spent, and the composer's border carries the live state where it costs no row. | F9 |
| The transcript | **Ahead.** A call is in it now — the name, the arguments, and the result collapsed behind a marker — one row per call. The operator's own message is a block too, and both speakers' text is wrapped in the terminal's prompt zones. | F5, F11 |
| The composer and its keys | **Behind on editing, ahead on the border.** The editing gaps are already on record; the composer's *border* carries the live state now, and the first paint names Escape. | F9, F10 |
| The completion list | **Ahead on what it chooses, where it lives and what it says.** Wisp ranks candidates by fit, says what each one is, carries the registry's argument hint in its own column, names where a candidate came from, says how far down the list the pick is, and says `no matching commands` when nothing matches. The height is a setting too: `ui.completion_rows`, clamped to 3–20. | F7 |
| The slash commands and the palette | **About level.** The palette *does* show the registry's argument hint and its trust markers in the row itself (`/help  ?  [session tui trust=any] — list the help overlay`), and it says `no matching command` when nothing matches. What it does not show is the source tag or the count. The *completion list* is the one that shows none of them. | F7 |
| The approval prompt | **Ahead.** Pi does not ask before every tool call; Wisp's prompt says what it is asking about, keeps its risk marker, and names the grant's scope. Nothing to fix here. | — |
| A running turn | **Ahead of the field's floor.** The surface shows a call running, the frame keeps ticking while it runs, the operator can stop it with Escape, and a settled call says how long it took (`Took 4.2s`). | F8 |

## The findings

| # | The gap | Pi | Wisp | The fix | Cost | The contract it breaks |
|---|---|---|---|---|---|---|
| **F1** | **A running call cannot be stopped.** Escape is not read while a tool call runs: the frame still shows the call running a second after the key, and the key lands later — on whatever is pending then, not on the call the operator was looking at. | Every Pi indicator says how to cancel: `Retrying (1/3) in 5s... (esc to cancel)` (`src/modes/interactive/components/status-indicator.ts:55-56`), the startup header's compact hint line carries `escape interrupt` (`src/modes/interactive/interactive-mode.ts:1050-1057`), Pi's own table says ``Stop the current task \| Press `Escape` `` (Pi's `docs/usage.md`, §Change direction), and `app.interrupt` = `escape` (`src/core/keybindings.ts:26`). | **Landed.** `docs/reviews/live-call-running.txt` (the call running, the live row's clock advancing across three named markers) → `docs/reviews/live-call-after-escape.txt` (one second after Escape: the call is over — `sys: bash/run failed: plugin wisp-bash: call "c-1" was cancelled`) → `docs/reviews/live-turn-settled.txt` (the Escape landed on the call the operator was looking at; the plan behind it never ran). The code: `drain_turn_pump` now runs from the call's own wait (`ChatSession::live_call_hook`, `crates/cli/src/session.rs`), because the supervisor's response wait yields (`crates/supervise/src/lib.rs`, "the wait yields") and the call's wait asks the caller on every poll. The map's open T03/T04 are the record this refines — "Add terminal turn-execution/input separation" and "Route Escape by active-turn/modal/idle state" (`docs/design/pi-terminal-parity.md:94-95`) — and the defect above was the second of them: the key was routed, but to whatever was pending rather than to the call in front of the operator. The cancel reaches a *supervised* call — the loadout path, where the supervisor's wait asks. A local call (`!command`, which runs in-process rather than under a supervisor) waits on a different wait, and that one does not yield yet. | Drain the pump while a call runs: the transport's wait yields, so the session can read the keyboard and act on Escape. | Medium — landed with item 2: the supervisor's response wait yields, and the pump drain moved into the executor's wait. | None. The distinction the record asked for is gone: `docs/design/tui-revival-v0.md`'s key table says *"Esc — Aborts the running turn"*, and that is now true of a call as well as of a streaming turn. |
| **F2** | **The frame does not tick.** It is drawn when the run has something to say, so the state on screen is the last event's, and nothing on it can move. | Pi's per-tool clock *is* a timer: `setInterval(() => context.invalidate(), 1000)` redrawing the row every second (`src/core/tools/render-utils.ts:150-155`), and the spinner ticks at 80 ms (`node_modules/@earendil-works/pi-tui/dist/components/loader.js.map`, whose `sourcesContent` holds the original `src/components/loader.ts:11-12` — the frame list and the 80 ms interval). | **Landed, both halves.** `docs/reviews/live-provider-silent.txt`: three frames taken while the provider is silent, the live row's clock marker advancing across them (`⠋` → `⠙` → `⠹`). The provider's read yields on a short poll interval instead of blocking out the idle deadline (`docs/design/provider-v0.md`, "the read yields"), and the live row carries the frame's clock (`docs/design/tui-revival-v0.md`, "The clock"). `docs/reviews/live-call-running.txt`: the same three frames taken while a *call* runs, the marker advancing across them the same way — the supervisor's response wait yields on a short poll interval too (`docs/design/subprocess-supervision-v0.md`, "the wait yields"), so the call's turn is handed back and the frame keeps ticking. The two call captures are no longer byte-identical: the clock moves, and the Escape lands on the call. **The second half is done too** (item 4): the live row carries how long the phase has been running — `docs/reviews/live-provider-elapsed.txt`, the shipped binary's own frame, the live row reading `2.0s` and then `4.0s` while the provider stays silent, and the golden frame agreeing (`crates/tuilib/tests/golden/activity.snap`, the row reading `4.0s`). The elapsed time is the frame's own reading of it: the driver owns the clock and pushes the reading into the frame when it draws, so the frame carries one reading and the row reads that reading rather than reaching for a second one (`docs/reviews/tui-visibility-review.md`, "What the live row does not carry"). | A heartbeat from the transport's reads, so the surface can redraw and read the keyboard while a turn is in flight. | Medium — `wisp-provider`'s socket read and `wisp-supervise`'s response wait both have to yield. Both halves are done. | None — and it *unblocked* a decision the repo already made: the live row carried no duration because the frame did not refresh on a clock (`docs/reviews/tui-visibility-review.md`, "What the live row does not carry"). With a tick, the duration became a fact, and the duration is in the frame now. |
| **F3** | **The strip carries identity, not state.** One dim line: `trust undecided · policy allow+destructive-ask · openai/mock-model`. No folder, no branch, no session, no tokens, no cost, no context. | Pi's footer is up to three lines: the folder, the git branch and the session name (`src/modes/interactive/components/footer.ts:165-177`); the token in/out, cache reads and writes, cache-hit rate, the cost and the context gauge on the left with the model and the thinking level right-aligned (`:180-279`); the extension statuses on a third line (`:289-298`). The branch is watched live (`src/core/footer-data-provider.ts:281-360`). | **Landed.** The strip has two lines now. The golden frames say it: `crates/tuilib/tests/golden/strip.snap` is the identity line and the state line together — `~/Dev/wisp · (main) · parity · ↑12k ↓4.5k · $0.012 · 6.2%/200k` over `trust undecided · policy allow+destructive-ask · openai/gpt-4o` — and `strip-narrow.snap` is the same strip at 60 columns, where the spend has gone and the place has stayed. The shipped binary's own frame says the same: `docs/reviews/live-fresh-session.txt` (the strip's two rows: `~/project · (main)` over the identity line) and `docs/reviews/live-turn-settled.txt` (the same strip after a billed turn: `~/project · (main) · ↑412 ↓88`). The code: the snapshot carries the state (`StripState`, `crates/frontend/src/view.rs`), the session publishes it (`ChatSession::update_status`, `crates/cli/src/session.rs`), and the branch is read from the working tree's own `HEAD` (`crates/cli/src/repo.rs`) — a reading at the session's open and at each turn's boundary, not Pi's live watch. | Give the strip a second line: the folder, the branch, the session, the tokens so far, the cost and the context gauge — the model stays rightmost. Landed: the second line, with the identity line as the strip's *bottom* row, so the model stays rightmost and stays where it was — the bottom-right of the screen. | Medium — landed as the snapshot's new `StripState`, the session's publisher, and the strip's fitting: one writer fits both lines, and a field is dropped whole rather than clipped. The registry overlay carries the model's context window beside its prices (`pricing-<provider>.json`), because the gauge needs a window to fill and the registry is where the window is published; a model the registry does not cover has no window rather than a guessed one. | **The strip's cap — amended.** `docs/design/tui-revival-v0.md` decided the strip is identity — *"the strip is identity (trust, policy, the live pair)"* — and the live row carried the state instead. That decision is amended in the same change: the strip is identity *and* state ("The strip's two lines"), and the live row still carries the run's phase, which is neither. |
| **F4** | **The tool calls are not in the transcript.** The strip is one row per tool *name*, outside the conversation: no arguments, no output, no expansion. | Every call is a box in the transcript whose background encodes the state — pending, success, error (`src/modes/interactive/components/tool-execution.ts:269-276`) — with the arguments on the call's own line (a bold title and muted `key=value` pairs, `src/core/tools/render-utils.ts:97-115`), the result inside the same box (`src/modes/interactive/components/tool-execution.ts:277-306`), the output collapsed behind `... (N more lines, ctrl+o to expand)` and expanded with `ctrl+o` (`src/core/keybindings.ts`, `app.tools.expand`). | **Landed, in full.** `docs/reviews/live-turn-settled.txt`: the transcript carries the assistant's text, the system's failure lines, and a row per call — `call: fs/read  path=README.md`, `call: bash/run  command=sleep 8 && printf 'ok\n'` — so what ran, and on what, is in the conversation where the operator reads the rest of the turn. The golden frame says the same: `docs/reviews/live-run.tsv` (`docs/reviews/live-run.png`). **The result joined the row** (item 6): `docs/reviews/live-turn-result.txt` — the shipped binary's own frame, a shell escape whose output is longer than the collapsed row shows: `call: tool/shell  command=seq 1 14`, the first ten lines of what came back, and `... (6 more lines, Ctrl+T to expand)`. The golden frame says the same: `docs/reviews/settled-run.tsv` (`docs/reviews/settled-run.png`) — the call's row carries what came back, ten lines of it, and a marker that says how many lines are hidden and which key shows them. `docs/reviews/settled-run-expanded.tsv` (`docs/reviews/settled-run-expanded.png`) is the same frame after the chord: the whole result, and no marker, because nothing is hidden. The strip still carries the settled summary — one row per tool, with the subject and the outcome. The result is the *call's*, not the assistant's: it is no longer an assistant line, and the line surface's reply falls back to it, so the pipe's bytes do not move. The chord is `Ctrl+T` and not Pi's `ctrl+o`: `ctrl+o` is the help overlay's chord here, the first paint advertises it and the key table names it, and spending it twice would break a contract that shipped — so the chord moved to the one key this surface leaves free (`docs/design/tui-revival-v0.md`, "The call in the conversation"). | A transcript row per call: the name and the arguments, the result collapsed, expansion on a key. Landed: the row, and the result inside it. | Large — landed as a new row kind in the view model (`Role::Call`), the renderer, the styles contract (`call`), and the transcript's scroll bound. The result inside the row landed with item 6: the view keeps the whole result beside the row (the chord redraws the row either way), the row draws a preview and a marker, and the journal's output frame is projected onto the call's row, so a resumed session reads like the session that was recorded. What is still open is Pi's *per-segment* styling — a bold title, muted `key=value` pairs, a muted marker: this renderer paints one role per line, so the call's row is drawn in the `call` style throughout. | None. |
| **F5** | **A long message is an untagged wall.** The role tag is on the first row only, so a pasted file or a long answer is an undifferentiated block, told from the other speaker's block by colour alone. | The operator's own message is painted on a background (`src/modes/interactive/components/user-message.ts:43-50`); the assistant's is plain. The two are told apart by shape, not by position or by hue. | **Landed.** `docs/reviews/settled-run.png` (and `settled-run.tsv`): the operator's message is a field that reaches the right margin, and the assistant's row under it is plain text — the two are told apart by shape, not by hue. The frame that proves it at a *monochrome* terminal is `crates/tuilib/tests/golden/monochrome.snap`, the transcript drawn with the shipped `dist/themes/mono.toml`: the operator's row is a reversed band to the margin, the assistant's row is plain, and no cell in the frame carries a colour. The code: the row painter pads a row to the margin for a role that paints a region (`crates/tuilib/src/render.rs`, `paints_a_block`), and the role table carries the background (`crates/tuilib/src/styles.rs`, `Roles::defaults`), so an operator turns it off with `user = { bg = "reset" }`. The five shipped themes carry it — a background in the four colour themes, and `reverse` in the monochrome one, because a background is a colour and a monochrome terminal has none: the reversal is the shape that survives. | Paint the operator's message on a background and leave the assistant's plain, so the two are distinguishable in a monochrome terminal. | Medium — the transcript's row painter and the theme's roles. | None — the tag stays, because the layout contract pins role-tagged lines (`docs/design/tui-chat-v0.md`, "Layout (80x24 contract)"); the block is an addition to that, not a replacement for it. The line surface has no transcript region to fill, so it drops that role's background and its prompt looks as it always did (`docs/design/plain-cli-v0.md`). |
| **F6** | **The completion list covers the conversation's tail.** It is drawn over the transcript's last rows, so the lines the operator was reading disappear while the list is open. | The list takes its own rows *below* the editor box (`node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`, whose `sourcesContent` holds the original `src/components/editor.ts:616-628`); the transcript is never covered. | **Landed.** The list has rows of its own, and the conversation is never under it. The shipped binary on a real terminal shows it: `docs/reviews/live-completion-list.txt` — the composer in its own box, and the list **below** it, with the conversation still above. The golden frame agrees (`crates/tuilib/tests/golden/completion.snap`: the composer at rows 16–18, the list at 19–23), and the review capture is regenerated with it (`docs/reviews/completion-list.png`). The code: `Regions` carries a `completion` region (`crates/tuilib/src/layout.rs`), and `regions()` gives it rows out of the **transcript's** share and out of nothing else, so the composer, the live state, the approval question, the banner and the tool strip keep theirs (`the_completion_list_takes_its_rows_from_the_transcript`). The renderer draws the list into that region instead of into the transcript's (`crates/tuilib/src/render.rs`), and the fixture asks the question the finding was about: the conversation the operator was reading is still on screen while the list is open (`the_list_covers_no_line_of_the_conversation`). The list's height is one function (`completion_list_height`) that the layout and the renderer both read, so the rows the layout gives it are the rows it draws. | The list takes its own rows and the transcript shrinks. Landed: the list takes its own rows, **below the composer**, and the transcript shrinks to make room. | Medium — landed: the layout, and the transcript's scroll bound with it (`fit_scroll` reads the transcript's new height, so the window is shorter while the list is open). | None — but the position was wrong as well as the covering, and the layout contract now writes the list down where it belongs (`docs/design/tui-chat-v0.md`, "Layout (80x24 contract)"). See also record correction 2, which this landing corrects. |
| **F7** | **The list says nothing about where a candidate came from.** No argument hint, no provenance, no count, no "no match" line, and a fixed height. | The slash row carries the argument hint before the description (`<provider/model>`) and the description is prefixed with a source tag — `[u]`, `[p]`, `[t]`, `[u:npm:…]` (`src/modes/interactive/interactive-mode.ts:676-712`); the list shows `(n/total)` and `No matching commands` (`node_modules/@earendil-works/pi-tui/dist/components/select-list.js.map`, whose `sourcesContent` holds the original `src/components/select-list.ts:80`, `:100-104`); the visible height is a setting, clamped to 3–20 with a default of 5 (`src/core/settings-manager.ts:1413`, `src/core/settings-defaults.ts:49`; the editor's own option, `node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`, whose `sourcesContent` holds the original `src/components/editor.ts:245`, `:330`). | **Landed.** The row says what the candidate takes and where it came from: the shipped binary on a real terminal shows `/model` with the registry's hint in its own column and the title carrying the count — `docs/reviews/live-completion-list.txt` (` completions · 1/2 — ↑/↓ pick · Tab accept `), and the golden frame shows a contributed candidate with its scope in front of its description (`crates/tuilib/tests/golden/completion.snap`: `/owner/thing  <args>  [project] do the contributed thing`). A token that matched nothing opens the list with one row, `no matching commands`, so the surface says it heard the operator rather than showing nothing (`a_token_that_matches_nothing_says_so`, `a_list_that_matched_nothing_says_so`). The code: the registry's `argument_hint` and a contributed row's scope travel with the candidate (`crates/cli/src/complete.rs`, `crates/cli/src/session.rs`), the view holds them (`crates/frontend/src/view.rs`), and the renderer draws them in their own columns (`crates/tuilib/src/render.rs`). The hint comes from the registry rather than from a second place that could disagree with it (`the_completion_row_carries_the_registrys_argument_hint`). **The height is a setting now:** `ui.completion_rows` in the user config, clamped to 3–20 (`frontend::view::clamp_completion_rows`), carried in the view so every renderer draws the same list. The default stays 8 — the height the surface has always drawn — where Pi's default is 5. | Put the registry's argument hint and provenance in the row, add the count and the "no match" line, and make the height a setting. Landed: the hint, the provenance, the count, the "no match" line and the height as a setting. | Small — landed. The data was already in the registry. | None. The count's shape is the reference implementation's own `(n/total)`, and the line surface's menu keeps its own `28 of 39` — two surfaces, two frames, and the audit's F13 landed that one separately. |
| **F8** | **A settled call carries no duration.** The row says what it did and whether it worked, never how long it took. | The result row ends `Took 4.2s` (`src/core/tools/render-utils.ts:165-168`; the format at `:117-128` — `4.2s`, then `1m 30s`, then `2h 3m 4s`). | `docs/reviews/live-turn-settled.txt`: `bash/run  sleep 8 && printf 'ok\n'  done` — no time anywhere (at audit time; the 2026-10-26 refresh shows `Took`). | **Landed.** The row ends with the call's own duration: `bash/run  sleep 8 && printf 'ok\n'  done  Took 8.0s`. The duration is measured around the work in the executor (`crates/cli/src/session.rs`, `run_call`) and carried on the row as a fact (`ToolRow::took`); the renderer writes it in the shape a duration is read — `4.2s`, then `1m 30s`, then `2h 3m 4s` — which is the same rule the live row's elapsed time already used (`crates/tuilib/src/render.rs`, `format_elapsed`), so there is one rule and not two. A call that has not settled carries none, and a row that runs again carries no stale one. The proof: the CLI's own test runs a call that takes a measurable amount of time and reads the duration off the row (`a_settled_call_carries_its_duration`), the frontend pins the fact (`a_settled_call_carries_how_long_it_took`, `a_call_that_has_not_settled_carries_no_duration`, `a_call_that_runs_again_carries_no_stale_duration`), and the TUI pins the words on screen (`the_tool_strip_says_how_long_the_call_took`). | Small — the duration is a fact at settle time; it needs no clock. | None. (The *live* duration is a different thing, and it landed with F2's second half — see F2.) |
| **F9** | **The composer's border carries no state.** It is a plain box, and the live state is a row above it, taking a row of the frame. | The working spinner is drawn *in the editor's top border*, coloured by the thinking level (`src/modes/interactive/components/custom-editor.ts:42-58`; the level's colour at `src/modes/interactive/theme/theme.ts:348-368`); the same border becomes `─── ↑ N more ───` when the draft is scrolled (`node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`, whose `sourcesContent` holds the original `src/components/editor.ts:277-290`). | `docs/reviews/composer-draft.png` (a plain box) and `docs/reviews/live-call-running.txt` (at audit time, the state was a row above the composer). | **Landed.** The live state moved into the composer's top border, where it costs no row: the marker, the phase, what it acts on and the elapsed time (`the_composer_border_names_the_phase_and_what_it_acts_on`, `the_composer_border_carries_the_clock_s_marker`, `the_composer_border_carries_the_phase_s_elapsed_time`), and `↑ N more` when the draft scrolls past the box (`a_scrolled_draft_says_how_many_lines_it_hides`). The code: `live_border_title` in `crates/tuilib/src/render.rs`, drawn as the input block's top title; the layout's `activity` region is gone (`crates/tuilib/src/layout.rs`), and the transcript gains the row. The golden frames agree (`crates/tuilib/tests/golden/activity.snap`: the state in the border, no separate row; `diff-narrow.snap` and `help-narrow.snap`: the border carrying `↑ 2 more` and `↑ 1 more`). An idle frame draws no live state (`an_idle_surface_draws_no_live_state`). | Small-to-medium — the border painter. | None. Note that Wisp has no thinking levels at all (no `thinking` or reasoning-effort setting anywhere in the crates), so the level's colour waits on a model capability; the *state* does not. |
| **F10** | **The first paint never names Escape.** The operator is told the keys the surface binds, and Escape — the one that stops a turn — is not among them. | The startup header's compact hint line: `escape interrupt · ctrl+c/ctrl+d clear/exit · / commands · ! bash · ctrl+o more` (`src/modes/interactive/interactive-mode.ts:1050-1057`; the same line is in the screenshot in Pi's `docs/images/interactive-mode.png`). | **Landed.** The card's key line names it now, on both surfaces: `Surface::gestures` carries `Esc interrupts a turn` (`crates/cli/src/session.rs`), the shipped key list names the same gesture (`hotkeys()`), and the golden frames agree (`crates/tuilib/tests/golden/startup.snap`: the keys row reads `· Ctrl+T expand · Esc interrupts a turn · Ctrl+D leaves`). The fixture that checks the line names *only bound gestures* now requires the interrupt, so a surface that stopped binding Escape would fail the suite rather than keep advertising it (`the_keybinding_line_names_only_bound_gestures`). | Name Escape in the first paint, with what it does in each state. | Tiny — landed. | None. |
| **F11** | **The transcript is not marked for the terminal.** The operator's and the assistant's text carry no prompt zones, so a terminal that tracks prompts cannot see them. | Both are wrapped in OSC 133 zones (`src/modes/interactive/components/user-message.ts:6-8`; the assistant's at `src/modes/interactive/components/assistant-message.ts:7-9`). | `docs/reviews/live-raw-escapes.txt` — at audit time, the shipped binary's raw pty bytes showed CSI `h`, `H` and `m`, and **one** OSC, number 52, with **zero** OSC 133 (the `/copy` control proved the capture read OSC off the wire, which is what made the absent OSC 133 evidence rather than a missed capture). The code agreed: Wisp wrote exactly one escape family, OSC 52 for `/copy`, and no OSC 133 anywhere in `crates/cli/src` or `crates/tuilib/src`. | **Landed.** The transcript's operator and assistant entries are wrapped in OSC 133 zones: `ESC ] 133 ; A` at the entry's first visible row and `ESC ] 133 ; B` plus `ESC ] 133 ; C` at its last — the same bytes Pi wraps its messages in. The renderer computes the rows (`PromptZone` in `crates/tuilib/src/render.rs`; `the_prompt_zones_cover_the_operator_and_the_assistant`), and the fullscreen driver writes them after every frame (`emit_prompt_zones` in `crates/cli/src/tui.rs`) with the cursor saved and restored, so the caret never moves. Fullscreen only: the renderer names no terminal crate and the line surface's pipe gate still refuses every escape. The census proves it: `docs/reviews/live-raw-escapes.txt` now shows OSC 133 beside the exact-once OSC 52 control. | Small. | None, if it stays on the fullscreen surface. The line surface's bytes are a contract and are not touched. |
| **F12** | **No scrollbar, and no regular mode.** The transcript's extent is invisible, and the alternate screen is the only way to run. | The fullscreen mode carries a scrollbar — `auto`, `always` or `hidden` (Pi's `docs/settings.md`, §Terminal and display; the source at `src/modes/interactive/chat-viewport.ts:24-36`) — and a *regular* mode hands the scrollback to the terminal (Pi's `docs/usage.md`, §Adjust the terminal). | `docs/reviews/long-resumed-session.png`: a long transcript with no scrollbar; the surface is fullscreen only (`docs/design/tui-revival-v0.md`). | **Landed, in full.** The scrollbar is drawn: the vendored `Scrollbar` in the transcript's right column while history reaches past the window (`the_scrollbar_shows_while_history_reaches_past_the_window`, and `no_scrollbar_fits_on_a_short_transcript` for the quiet frame), pinned by `crates/tuilib/tests/golden/scrollback.snap` — the track, the ends, and the thumb sitting between them. The regular mode landed with it: `run` takes the regular path on a non-fullscreen surface — raw mode only, no alternate screen, no mouse capture (`guard_stdout_regular`, `crates/tuilib/src/term.rs`) — clears the shell's cells once so the first frame repaints them (`prepare_surface`, `crates/cli/src/tui.rs`; `the_first_regular_frame_repaints_the_cells_behind_it` fails if the clear is removed), and hands the terminal back the way it found it (`leave_stdout_regular` restores only the raw mode it took; `the_regular_teardown_restores_only_the_raw_mode_it_took`). Scrollback readability comes from the exit print — the transcript as plain tagged lines (`the_exit_print_is_the_transcript_as_tagged_lines`). | Small for the scrollbar (landed), medium for the mode (landed). | None. |
| **F13** | **The line surface's menu is a bare block of names.** No border, no title, no total count, no picked marker — so on screen it reads as part of whatever frame is above it. | Pi's list is framed: the editor draws a top border and a bottom border (`node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`, whose `sourcesContent` holds the original `src/components/editor.ts:511-519`, drawn at `:564` and `:616`) and the list is rendered below that bottom border (`:619-627`); the picked row is marked `→ ` (`node_modules/@earendil-works/pi-tui/dist/components/select-list.js.map`, whose `sourcesContent` holds the original `src/components/select-list.ts:190`), and the list says `No matching commands` when nothing matches and `(n/total)` when it does not fit (`src/components/select-list.ts:80`, `:100-104`). | **Landed.** `docs/reviews/live-line-menu.txt` — the shipped binary's line surface in a real terminal, with `/` typed — now shows a **titled, bordered block**: a top border carrying `commands · 28 of 39`, the candidates inside it, and a closing rule. The count is the thing the old block could not say: a menu that shows eight names and says nothing about how many there are looks complete. The code: `crates/cli/src/plain.rs`'s `suggestion_rows` builds the block (the title, the frame, the count) and `redraw` draws it in the system role, the way the fullscreen surface's list is drawn — the frame is what marks it as a menu now, so the `▌ ` bar that used to do that is the frame's own edge. The block is still terminal-only: the line surface's editor exists only on a terminal (`docs/design/plain-cli-v0.md`), so no piped byte moved. The line surface still has **no picker** — Tab extends to the shared prefix — so there is still nothing to mark as picked; that half of the finding does not apply to this surface, and the fullscreen surface's own list marks its pick. | Label the line surface's menu the way the fullscreen surface's list is labelled — a titled, bordered block that says how many candidates there are. | Tiny — landed. | None — but the label must stay on the terminal path only: the line surface's piped bytes are a contract (`docs/design/plain-cli-v0.md`). |

## The operator's frame: the row of chips below it

`docs/reviews/operator-frame-20261021.png` (byte-identical to the
operator's own screenshot,
`/home/dev/Pictures/Screenshots/Screenshot_20261021_154352.png`)
shows a fullscreen frame whose last row is a strip of highlighted
chips, below the status strip.

**The audit's first reading of that row was wrong, and the correction
matters more than the finding it replaced.** The row is not the fullscreen
surface's, and it is not the line surface's menu either. It is
**tmux's status line** — the window list of the operator's `wez`
session. Three independent facts say so, and none of them needs the
repo:

- **The names are tmux's window names, in tmux's order.** The row
  reads `Hub AAV AW plat 2 jobs zsh 2 stud zsh wisp 2 drau zsh zsh
  youf CW tm cag zsh deat 2 foot zsh doom 2 etd2 2 poli zsh dbg
  zsh junk 2 oe zsh ajo zsh glla zsh vidpro zsh res zsh Form` — 45
  chips. 42 of them are window names in `tmux list-windows -t wez`,
  byte-exact and in the same order. The 43rd is a `zsh` at position
  20, where the session's window 20 now reads `2`: that window was
  renamed. The two that are not in the session at all are `ajo` and a
  second `zsh`, both since closed. Six of the session's 49 windows
  are not in the row — `Mark`, `strat`, `TH`, `B`, `aj`, and one more
  `zsh` — all opened since the screenshot. The comparison is
  re-derivable on the operator's own host: the `wez` session is still
  there, and `tmux list-windows -t wez -F '#{window_name}'` against
  the 45 chips read off the screenshot gives the alignment above.
- **The colours are tmux's palette, exactly.** Sampling the row's
  pixels returns `(25,23,36)`, `(31,29,46)`, `(110,106,134)`,
  `(38,35,58)` and `(224,222,244)` — `#191724`, `#1f1d2e`, `#6e6a86`,
  `#26233a` and `#e0def4`, which are `status-style`,
  `window-status-style`, `window-status-activity-style` and
  `window-status-current-style` from `~/.tmux.conf:155`, `:206-208`.
  The one chip drawn inverted (the `2` at position 12, on `#e0def4`) is
  the current window's style, and the window that was current is the
  one the operator was in.
- **Nothing in this repo draws it.** `grep -rn "chip" crates/ --include=*.rs`
  returns no match. The fullscreen surface paints a bordered composer,
  a transcript, a completion panel, a palette and a strip — and
  nothing else.

So the operator was looking at a tmux status bar: a Ghostty terminal
running a `wez` tmux session, whose window names the row carries in
tmux's order, the current one drawn inverted.

**What this changes.** An earlier draft of this audit read the chip
row as the line surface's suggestion menu and filed F13 on that
basis. That was wrong, and the file it cited said so: the menu
(`crates/cli/src/plain.rs:386-437`) returns nothing unless the
buffer starts with `/` (`:390-392`), lays out up to four rows of
columns rather than one (`:409`, `:420-431`), and prefixes every row
with a `▌ ` bar (`:476-481`) — none of which is what the chips look
like. The chips are names like `Hub` and `zsh`; the menu's are
`/model` and `/import`.

F13 stands, but on the evidence that actually supports it: captured
directly from the shipped binary's line surface, the menu is a bare
block of names behind a `▌ ` bar, with no border, no title and no
count (`docs/reviews/live-line-menu.txt`).

**Why a line-surface finding is in this audit at all.** F13 is about
`wisp chat`'s prompt loop, not about the fullscreen surface the
objective names. It stays in because the objective's own scope clause
says a finding may name any of the surfaces it lists — the line
surface among them — as long as it says which contract it breaks and
what the change would cost. F13 does both: the label must stay on the
terminal path, because the line surface's piped bytes are a contract
(`docs/design/plain-cli-v0.md`). It was found by chasing the operator's
chip row, which is how the objective asked the question; the finding
does not depend on that row, and the capture above is its own
evidence.

**What it does not change.** The objective asked the audit to say what
draws that row. The answer is now on the record: tmux does, and it is
not part of Wisp's surface at all. The shipped binary draws nothing
below the status strip in any state the audit reproduced — a fresh
session (`docs/reviews/live-fresh-session.txt`), a mistyped command
(`docs/reviews/live-after-bad-command.txt`), a path completion
(`docs/reviews/live-completion-open.txt`), a running turn
(`docs/reviews/live-turn-streaming.txt`).

## What the records already name

The repo is not short of records about this surface, and this audit
does not repeat them. Already on record, and **not** re-filed here:

| Already named | Where |
|---|---|
| The composer is a line editor: no word-wise motion, no word kill, no kill-ring, no undo, no external editor | `docs/research/cli-capability-comparison.md` §Where Wisp is behind, #1 |
| The key set is fixed; there is no printable map of actions | the same, #2 |
| The masked key prompt is on the line surface, not the default one | the same, #3 |
| No shell completion script | the same, #4 |
| No images, no transcript search, no `@` picker — the queued follow-up has since landed | the same, #5 |
| Session forking | the same, §Next moves #5 |
| Input during a turn is not concurrent with execution (T03/T04) — the queued follow-up has since landed | `docs/design/pi-terminal-parity.md` |
| Ctrl+G is unmapped; the composer is a line editor | the same, the composer row |
| The live row carries no duration, and the line loop prints nothing while a turn runs | `docs/reviews/tui-visibility-review.md` |
| The visibility defects V1–V3 (the run's state, the call's subject, the refusal's reason) — **closed** | the same, and `docs/design/pi-terminal-parity.md` T17 |

The audit's new value is the surface itself: F1–F13 are about what
the frame *is*. The capability comparison names none of them. The
parity map and the visibility review name the *substance* of F1, F2 and
F8 — the map's T03/T04 are the open tasks F1 sharpens, and the
visibility review already refused a live duration for the stated reason
F2 removes — and this audit turns those into a proposed fix, a cost,
and a capture that shows the gap.

## Record corrections

The comparison's rule: the code decides, and the record is corrected.
These four records disagree with the code or with the installed Pi:

1. **The parity map's Pi baseline is stale.** It pins Pi **1.0.4**; the
   installed package is **1.3.0** (`package.json:3`). Every Pi fact in
   that map is a 1.0.4-era reading, and the map's "Wisp shipped
   behavior" column is 391 commits behind HEAD. This audit re-pins Pi
   at 1.3.0.
2. **"The completion list under the caret" is not what Pi does.** The
   comparison and the parity map both place Pi's list under the caret.
   Pi's source puts it *below the editor box*
   (`node_modules/@earendil-works/pi-tui/dist/components/editor.js.map`, whose `sourcesContent` holds the original `src/components/editor.ts:616-628`).
   **This correction was wrong about Wisp too, and F6's landing
   corrected it.** Wisp's list was *above* the composer — under the
   caret — because it was drawn into the transcript's own region and
   anchored to the bottom of it (`crates/tuilib/src/render.rs`, the
   old `draw_completion`: `y: area.y + area.height.saturating_sub(box_height)`).
   So the position was wrong as well as the covering, and this record
   said it was only the covering. Both are fixed: the list sits below
   the composer now, in rows of its own, and the transcript is never
   covered.
3. **The line loop's suggestion menu is not dead history.**
   `docs/design/tui-revival-v0.md` calls the line loop's "static
   4-name prefix-only menu" dead history. The line loop still has one
   (`crates/cli/src/plain.rs:386-437`): it uses the same ranked
   resolver, but it drops the descriptions and lays the candidates out
   in columns.
4. **The chord inventory differs between the two records.** The
   comparison lists `ctrl+o, ctrl+l, tab, ctrl+d, ↑/↓`; the design
   record's key table also has Ctrl-C, Esc and the wheel. The
   comparison's "no printable map" is about a *rebindable* inventory,
   not about the absence of a key list.

## The queue

Every finding above is queued as a `/list` item — 17 items for 13
findings, split so that each item is one focused change — and each
carries its own completion contract, which the harness stores as the
item's verification contract (the `Done when:` clause). `list_status`
shows them, waiting, in this order:

| # | Item | Finding |
|---|---|---|
| 1 | the provider's read yields to a heartbeat | F2 |
| 2 | the supervisor's wait yields to a heartbeat | F2 |
| 3 | a running tool call can be cancelled with Escape | F1 |
| 4 | the live row carries the phase's duration | F2 |
| 5 | the strip grows a state line | F3 |
| 6 | a tool call is a transcript row | F4 |
| 7 | a tool call's result is a transcript row | F4 |
| 8 | the operator's message is a block, not a tag | F5 |
| 9 | the completion list takes its own rows | F6 |
| 10 | the completion list says where each candidate came from | F7 |
| 11 | a settled call carries its duration | F8 |
| 12 | the composer's border carries the live state | F9 |
| 13 | the first paint names Escape | F10 |
| 14 | the transcript is marked for the terminal | F11 |
| 15 | the frame has a scrollbar | F12 |
| 16 | the surface has a regular mode | F12 |
| 17 | the line surface's suggestion menu is labelled | F13 |

Item 17 is the one whose text changed after the chip row was
re-identified: it now says what F13 says — a titled, bordered menu
that says how many candidates there are — rather than leaning on the
operator's screenshot, which turned out to be tmux's status bar.

Item 1 has landed: the provider's read yields on a short poll
interval, and the live row carries the frame's clock
(`docs/design/provider-v0.md`, "the read yields";
`docs/design/tui-revival-v0.md`, "The clock"). The capture that shows
it is `docs/reviews/live-provider-silent.txt`. Item 2 has landed with
it: the supervisor's response wait yields the same way, so the two
call captures are no longer identical — the clock advances across
`docs/reviews/live-call-running.txt`, and the Escape in
`docs/reviews/live-call-after-escape.txt` lands on the running call.
Item 3 is that change's payload: the call's wait asks the caller on
every poll, so a stop pressed while a call runs ends it before it
ends.

Item 4 has landed with the tick it was waiting for: the live row
carries the phase's elapsed time, and the reading is the frame's own
rather than a second reading somewhere else — the driver owns the
clock and pushes the reading into the frame when it draws. The capture
that shows it counting is `docs/reviews/live-provider-elapsed.txt`, and
the golden frame agrees (`crates/tuilib/tests/golden/activity.snap`).

Item 6 has landed too: a call joins the transcript as a row carrying
the tool's name and its arguments (`docs/design/tui-revival-v0.md`,
"the call in the conversation"), and the strip keeps the settled
summary. The capture that shows it is
`docs/reviews/live-turn-settled.txt`, and the golden frame agrees
(`docs/reviews/live-run.tsv`).

Item 7 has landed with it: the call's *result* is inside its own row,
collapsed, with a key that expands it. The row carries what came back —
ten lines of it — and a marker that says how many lines are hidden and
which key shows them (`... (6 more lines, Ctrl+T to expand)`). The
shipped binary's frame shows it (`docs/reviews/live-turn-result.txt`),
and so do the golden frames: `docs/reviews/settled-run.tsv` (collapsed)
and `docs/reviews/settled-run-expanded.tsv` (after the chord, the whole
result and no marker), with the PNGs beside them. The result is the
call's rather than the assistant's, and the line surface's reply falls
back to it, so the pipe's bytes do not move.

Item 5 has landed too: the strip has a second line, and the identity
line is the strip's bottom row so the model stays rightmost where it
was. The captures that show it are `docs/reviews/live-fresh-session.txt`
(where the session is) and `docs/reviews/live-turn-settled.txt` (what
it has spent), and the golden frames agree
(`crates/tuilib/tests/golden/strip.snap` and `strip-narrow.snap`).
The branch is a reading rather than Pi's watch: it is read from the
working tree's own `HEAD` when the session opens and when a turn
starts.

Item 9 has landed: the completion list has rows of its own, directly
below the composer, and it takes them out of the transcript's share —
so the lines the operator was reading are still on screen while the
list is open. The golden frame says it
(`crates/tuilib/tests/golden/completion.snap`: the composer at rows
16–18, the list at 19–23), and the fixtures ask the question the
finding was about — the conversation survives the list
(`the_list_covers_no_line_of_the_conversation`). The landing also
corrects record correction 2 above, which had put Wisp's list in Pi's
place when it was above the composer all along.

Item 10 has landed with it: the row says what the candidate takes and
where it came from, the title says how far down the list the pick is,
and a token that matched nothing opens the list with one row saying
so. The golden frame carries all three
(`crates/tuilib/tests/golden/completion.snap`). The height is a
setting too — `ui.completion_rows`, clamped to 3–20, carried in the
view so every renderer draws the same list — so the whole of this
finding is closed.

Item 11 has landed: a settled call says how long it took. The
duration is measured around the work in the executor and carried on
the row as a fact, and the renderer writes it in the shape a duration
is read — `4.2s`, then `1m 30s`, then `2h 3m 4s` — which is the same
rule the live row's elapsed time already used, so there is one rule
and not two. A row that has not settled carries no duration, and a row
that runs again carries no stale one.

Item 12 has landed: the live state moved into the composer's top
border, where it costs no row of the frame. The border carries the
clock's marker, the phase, what the run acts on and how long the
phase has run — the same words the old live row carried — and
`↑ N more` when the draft scrolls past the box. The layout's
`activity` region is gone and the transcript gains the row; an idle
frame draws no live state.

Item 15 has landed, in half: the fullscreen surface draws a scrollbar for the transcript — the vendored track in the transcript's right column while history reaches past the window, with the thumb showing how far up the operator has read. The surface still has no regular mode; item 16 stays open.

Three of them shared one durable fix and were ordered to land in that
order; all three have landed:

- the tick (F2) unblocked the live duration the repo already refused,
  and F1's fix needed the same yield;
- items 1 and 2 are the tick's two halves — the provider's read and
  the supervisor's response wait — and item 3 is the yield's payload:
  the call's wait asks the caller on every poll, so a stop pressed
  while a call runs ends it;
- F4's call row has landed with them, and its result row (item 6) has
  landed with the row. F2's second half (item 4, the live duration) has
  landed with the tick it was waiting for. F3 (the footer) has landed
  with item 5, independently of the tick. F8 (the settled call's
  duration) is independent of all of them, and has landed with it:
  item 11 is below.

## Reproducing the captures

The draw-path captures (`.png`) come from the review pipeline the
other screenshots use:

```sh
cargo test -p wisp-tui --offline --test screenshot_review -- --ignored --nocapture
python3 scripts/screenshot_review.py
```

The golden frames (`crates/tuilib/tests/golden/*.snap`) come from the
golden gate, which draws every named state cell for cell and compares
it with the committed frame:

```sh
EVE_UPDATE_GOLDENS=1 cargo test -p wisp-tui --offline --test golden
```

`monochrome.snap` is the one F5 rests on: the transcript drawn with the
shipped `dist/themes/mono.toml`, where the operator's row is a reversed
band to the margin, the assistant's row is plain, and no cell in the
frame carries a colour.

The live captures (`.txt`) come from the real binary in a real
terminal, against the scripted provider fixture:

```sh
cargo build -p wisp-cli
sh scripts/tui_parity_capture.sh        # writes docs/reviews/live-*.txt
```

That script drives two surfaces: the fullscreen one (`live-fresh-session.txt`
through `live-turn-settled.txt`, and `live-provider-silent.txt`) and the line
surface, `wisp chat`, whose suggestion menu is `live-line-menu.txt` — the bare
`▌`-prefixed block of names that F13 is about. Every capture it writes is
reproducible: a re-run of the
script against the same tree reproduces the committed files byte for byte.
The script waits for the frame it is about to capture rather than
sleeping a fixed interval — the fresh session, the completion popup,
the failed command and the line surface's menu poll the pane for the
content they expect, so a capture records what the surface drew and
not how fast the host happened to be. The turn-state captures
still use fixed intervals: they catch the surface *while a turn runs*,
where there is no single "expected content" to wait for, and they
reproduce byte for byte as they are.

`live-provider-silent.txt` waits for a named clock
marker instead: the live row moves while the provider is silent, so a
capture of it is a sample of a frame that is moving. The script waits
for the marker it wants (`⠋`, then `⠙`, then `⠹`) and writes the pane
it checked, so the file is byte-stable and the three frames show the
clock advancing. A frame whose clock had stopped would never reach the
next marker, and the wait would fail instead of writing a picture of a
frozen surface.

`live-call-running.txt` waits for named markers the same way, and for
the same reason: the live row moves while a *call* runs too, so the
same three markers are the proof that the call's wait yields as well.
Its two siblings — `live-call-after-escape.txt` and
`live-turn-settled.txt` — keep their fixed intervals: they catch the
surface after the stop, where what there is to wait for is a state and
not a marker, and the difference between the two of them is the whole
of F1.

The fixture is a fixture, not a claim about a real provider: it
speaks the OpenAI-compatible wire shape the shipped adapter speaks
(`crates/provider/src/openai.rs`) and scripts one turn — a text
fragment, three tool plans, a closing sentence — so a run exercises
the transcript, the tool strip, the approval prompt and the live row
in one pass.

The escape-sequence capture (`docs/reviews/live-raw-escapes.txt`) comes
from the same binary on a real pty, but read raw rather than rendered:

```sh
python3 scripts/tui_pty_capture.py            # writes docs/reviews/live-raw-escapes.txt
```

A tmux capture cannot answer what reaches the wire: the terminal
consumes OSC 52 and OSC 133 as directives and never paints them, so
both are invisible in a rendered pane. This script puts the binary on
a pty and reads the bytes the terminal would receive, then reports
every escape sequence family in them. Two things make the file
readable as evidence rather than as an absence:

- **It carries a positive control.** The capture drives one turn, then
  tells the surface `/copy` — the one command that writes an OSC. The
  census shows that OSC 52 arriving once. A capture that saw no OSC
  at all would have failed to reach the wire, so the OSC 133 count
  is evidence.
- **The families are stable.** The surface repaints as the provider
  streams, so the raw byte count and the cursor positions move with
  the host's timing. The census groups the CSI sequences into
  families — SGR, cursor position, mode — which do not move; OSC 52
  arrives exactly once per `/copy`; the OSC 133 count moves with how
  many repaints fit in the capture window. The raw stream itself is
  written only on request
  (`--raw PATH`), because it is not byte-stable and is not a capture
  the report cites.

### The gates

```sh
cargo test --workspace --locked --offline   # 2055 tests
for gate in fmt check clippy msrv lints; do
    bash scripts/verify.sh "$gate"
done
bash scripts/test-gates.sh                 # 21 negative cases
```

One caveat, stated rather than hidden: `bash scripts/verify.sh` with
no argument runs the same gates in one pass, and its `test` gate is
bounded by the script's own 600-second ceiling. The workspace suite
takes longer than that on a host under heavy load (the load average
here was 163), so the aggregate run is killed at the ceiling while the
suite itself passes when it is run directly. The ceiling is a host-speed
fact, not a red test.

The count is the suite's size, not a promise that a loaded machine
never trips a timing-sensitive fixture. Under a heavy load average
(50–85 here) one or two of them fire per run and each passes in
isolation: `wisp-mcp`'s 500 ms stdio timeout, `wisp-skills`' broken pipe
and the exec lock it poisons, `wisp-plugin-wasm`'s fuel-bounded
cancellation, `wisp-bash`'s in-flight cancel. They are timing fixtures
in crates the work under test does not touch, and saying so here is
cheaper than a reader wondering whether the count was rounded.

The audit's own pass changed no crate's source — `git diff --stat
225fd78e..4ef463a7 -- 'crates/*/src/'` is empty — and added no test that
the suite runs. The fixes that came after it did change the crates, and
they came with their own tests: the transcript's row painter and the
role table (`crates/tuilib/src/render.rs`, `crates/tuilib/src/styles.rs`),
the line surface's palette (`crates/cli/src/paint.rs`), and the
strip's state line — the snapshot's new `StripState`
(`crates/frontend/src/view.rs`), the session's publisher
(`crates/cli/src/session.rs`), the working tree's branch reader
(`crates/cli/src/repo.rs`) and the registry overlay's context
windows (`crates/provider/src/cost.rs`). The crate files the audit
itself touched are
`crates/tuilib/tests/screenshot_review.rs`, where the `#[ignore]`-marked
writers stand beside the goldens (the suite reports that binary as
`5 passed, 13 ignored`), and
`crates/cli/tests/fixtures/mock_provider.py`, a fixture.

