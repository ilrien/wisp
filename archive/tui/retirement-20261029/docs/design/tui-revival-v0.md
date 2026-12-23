# Fullscreen terminal surface v0 — the product decision

## The decision

The plain line loop was the whole interface. A bare `wisp` on a
terminal now opens the fullscreen surface: the alternate screen, the
transcript, the status strip, the command palette, the help and diff
overlays, and a completion list under the caret.

> **Amended (the default is the plain loop again).** The fullscreen
> surface is now opened by name — `wisp tui` — and a bare `wisp` runs
> the plain prompt loop on every surface, terminal or not. The
> surface itself did not change: the alternate screen, the composer,
> the strip, the palette and the completion list are all still there,
> and `wisp tui` still opens them. What changed is the default, and
> the reason is the operator's scrollback: a default that took over
> the terminal took the scrollback with it, and the plain loop's
> bytes are the ones a script, a pipe and a redirect have always
> owned. The fullscreen surface also gained a regular mode
> (`ui.tui_mode = regular`) that leaves the alternate screen and
> lets the terminal's own scrollback hold the transcript, for the
> operator who wants the rich surface without the screen takeover.
> The rest of this document stands as the design of the surface.

This supersedes `docs/design/plain-cli-v0.md`'s clause that "terminal
input is a line editor at most, never a fullscreen keystroke/mouse
adapter". The renderer was never the problem — `crates/tuilib` was
built, kept in-tree, tested by the workspace gates, and used by no
binary. What was missing was a driver, and the driver is small.

The plain line loop is not gone. It is the contract for the bytes it
has always owned: a pipe, a redirect, a script, `wisp chat` by name,
and now a bare `wisp` on a terminal as well. It writes no escape
sequence ever, and the boundary gate says so.

## Why now

A terminal is not a consolation prize. The reference implementation
this project takes its patterns from is a terminal application, and
the things that make it pleasant — a completion list under the caret,
a status strip, a scrollback that scrolls, a frame that owns the
screen — are not GUI features. They are text features, and a line
loop cannot draw them.

The line loop's own affordances were the tell. Its suggestion menu
was a static list of up to four names, matched by prefix only, with
no way to pick a row: `/mo` offered nothing, and `/mdl` offered
nothing. The completer underneath it already knew every source a
completion could come from — commands, providers, model ids, session
ids, checkpoints, themes, MCP servers, paths — and threw all of it
away at the last step.

## The surface

`wisp` with no subcommand, on a terminal, opens it. `wisp tui
[session-root]` opens it by name. A pipe, a redirect, or an explicit
`wisp chat` keeps the plain line loop. A terminal surface needs a
terminal: `wisp tui` without one says so and exits 2, and it names
the surfaces that do not need one.

The frame is the same view model the plain surface prints
(`frontend::view::SessionView`), drawn by the same renderer the
archived driver used (`tuilib::render::draw_in`). The session is
handed an `InputKey` and answers with a view; the terminal lives in
one module, `crates/cli/src/tui.rs`, and the session knows none
of it.

### The completion list

The list is the reference implementation's shape, not a modal that
swallows the keystroke. A `/` is typed and the list under the caret
completes it; the command palette stays available for the model,
provider, session and theme pickers.

- **Ranked by fit.** A candidate that starts with what was typed
  comes first, a word-boundary match is close, a run of consecutive
  characters is closer, a skipped character costs, and an exact hit
  is closest. A token that is not a prefix still matches: `/mdl`
  finds `/model`.
- **Every candidate says what it is.** A command carries the
  registry's summary, a model its provider, a provider whether it is
  logged in, a path whether it is a file or a directory. A list of
  nineteen providers with no word about them is a list the operator
  has to decode. The words start in one column, so the list is read
  down rather than across: a second column that starts wherever the
  first name happened to end is a second column the operator has to
  find on every row.
- **Every candidate says what it takes, and where it came from.** A
  command's row carries the registry's argument hint in its own
  column — `?`, `<provider/model>`, `<session-root>` — and a
  candidate that is not one of the built-ins carries its scope as a
  tag in front of its description (`[project]`). The hint comes from
  the registry, so the list and the palette cannot disagree about
  what a command takes; the tag is there because a plugin's command
  and one of ours must never look alike. A candidate that is one of
  ours carries no tag: a tag on every row is noise.
- **The title says how far down the list the pick is** — `completions
  · 5/36`. A list of thirty-six with eight rows on screen does not
  otherwise say how much of it is left, and the pick's position is
  the one number the operator cannot see.
- **A token that matched nothing says so.** The list opens with one
  row — `no matching commands` — rather than not opening at all. The
  surface heard the operator and had nothing to offer; a list that is
  simply absent leaves them to wonder whether the keystroke landed.
  Only a *named* token says so: an argument position with nothing in
  it is not a failed match, and saying "no matching commands" about
  an argument would be a sentence about the wrong thing.
- **The list has rows of its own**, directly below the composer, and
  the transcript shrinks to make room: the lines the operator was
  reading are the reason the list is worth opening
  (`docs/design/tui-chat-v0.md`, "Layout (80x24 contract)").
- **Up and down move the pick** while the list is open, and recall
  history when it is closed. **Tab accepts** the picked candidate.
  **Enter keeps its own meaning** — it submits — so a draft is never
  rewritten by the key that sends it.
- **The cost of a keystroke is bounded.** The completer works on a
  token of at most 256 bytes and a draft of at most 4 KiB: a longer
  one is a paste, and there is no word in a paste worth completing.
  The cap is a byte cap and the token boundary is a character
  question, so the floor it computes is snapped to a character
  boundary: a sentence in a non-Latin script is the paste the cap
  intends, not a way to take the surface down.

### The keys

| Key | What it does |
|---|---|
| `Ctrl-C` | Clears the draft. On an empty draft it leaves. |
| `Ctrl-D` | Leaves on an empty draft; ignored otherwise, the way the line editor has always read it. |
| `Esc` | Aborts the running turn; closes the topmost overlay. |
| `Ctrl-L` | The model picker (the same one `/model` opens). |
| `Ctrl+O` | The help overlay. |
| `Ctrl+T` | Expands the collapsed tool results, and collapses them again. |
| `Tab` | Accepts the picked completion. |
| `↑` / `↓` | Move the completion pick, or recall history. |
| wheel | Scrolls the transcript. |

A key that ends the session on its first press is a key an operator
hits by accident, and a draft is worth more than the session. So
`Ctrl-C` clears first, and `Ctrl-D` is the way out that never has to
be guessed: it leaves on an empty draft and is ignored otherwise, the
way the line editor has always read end-of-file.

### The first paint

The welcome names the surface's own keys, because a welcome that
names another surface's keys teaches the wrong thing. The facts it
carries are the ones a new operator needs: the version, the live
model (or the way to get one), what Wisp can be asked, and the
standing boundary statement that subprocess plugins run with ambient
user authority and are not sandboxed.

The first paint is a **card**, not a paragraph. The card is a titled
box with the facts filed under their labels — `model`, `keys`,
`note` — so the greeting reads as a set of facts rather than as a wall
of tagged prose, and a value that does not fit continues under itself
instead of running back to the margin. The card is the oldest content
of the frame: it scrolls away with the conversation rather than
standing over it, and it is drawn whole or not at all, because half a
box is a broken box.

The words are shared, the shape is not. The session builds the card
and both surfaces draw it — the fullscreen surface as a box in the
transcript, the line surface as the board it prints at start — from
one builder in the shared frontend, so the two cannot drift about
what the greeting says. A greeting is not a transcript line: the
operator did not say it and the journal does not carry it.

### The run's status

Both surfaces answer the same question about the run, from one check
in the session: a failed dispatch, a refused or failed tool call, a
banner that reported an error or a cancellation, and a provider error
all fail the run, and a turn that recorded a result does not. So a
command that does not exist exits non-zero whether it was typed at a
pipe or at a terminal, and the default surface cannot quietly weaken
the rule the line surface has always held.

A request that did not do what it asked fails the run, and a
credential operation is such a request. The line surface's `/login`
stores a key before the line ever reaches the session, so it carries
the same flag the session's own rule sets: a refused key, an aborted
key prompt and a store that failed all fail the run. That is what
the argv surface already reported — `wisp login` exits non-zero when
nothing was stored — so the two surfaces agree about whether the
operation happened, and the failure is a failure on both.

### The run's live state

The frame carries one live line: the phase the run is in, and what it
is acting on. It lives in the composer's top border, where it costs
no row of the frame, and it exists only while a run is live.

```
⠋ running  bash/run  cargo test --workspace
```

The phase was already the run's state — the session published it, and
`/status` prints it — and the status strip dropped it on purpose: the
strip is identity (trust, policy, the live pair) and a run's phase is
not identity. So the phase had nowhere to go, and the frame could not
say whether it was streaming, running a call, or waiting on the
operator. It could not even say that *something* was happening: a
provider that takes ten seconds to answer left the frame frozen on
the operator's own draft.

**Amended — the strip is identity *and* state.** The decision that the
strip is identity has been widened: the strip's cap has grown a second
line, and the strip now says where the session is and what it has
spent as well as who it is talking to ("The strip's two lines" below).
A run's phase is still neither identity nor state — it changes every
few seconds and it is about the run, not the session — so it stays in
the border, where the frame's clock already says that something is
happening.

The border title is the answer, and it is drawn at every phase change:
the turn's start, the turn settling, a call's start, the follow-up
round. A pending approval prompt is the state while it is up — it
names the call and asks the question — so the border stands aside
rather than saying the same thing twice.

**The clock.** The leading marker is the frame's clock: it advances
on every repaint while the run is live, and the marker is read from
it. It is what separates a frame that is working from a frame that is
stuck — a provider that takes ten seconds to answer used to look
exactly like a wedged one, because the frame was drawn only when the
run had something to say. The clock counts the frame's own repaints
rather than reading a wall clock, so a frame that cannot repaint
cannot move the marker either: the two cannot disagree.

The repaints come from the waits. The provider's socket read waits a
short poll interval and then hands the turn back, so a silent provider
costs the surface a repaint instead of a frozen frame
(`docs/design/provider-v0.md`, "the read yields"). The supervisor's
response wait does the same while a *call* runs, so a child that takes
its time costs the surface a repaint too, and a stop pressed while it
runs reaches the call (`docs/design/subprocess-supervision-v0.md`,
"the wait yields").

**The duration.** The border title carries how long the current phase
has been running: `streaming  mock-model  4.0s`. It is the frame's own
reading of the elapsed time — the driver owns the clock and pushes the
reading into the frame when it draws, so the frame carries one reading
and the row reads that reading rather than reaching for a second one
(`docs/reviews/tui-visibility-review.md`, "What the live row does not
carry"). The clock counts repaints; the duration counts seconds, and
the two say different things: the clock says the frame is working, and
the duration says how long the operator has been waiting.

The reading moves once a second, the way the reference implementation's
one-second timer does, and it is whole seconds: the frame is repainted
many times a second while a run is live, and a number that changed
that often would be a flicker rather than a reading. A phase starts its
own reading — the question is how long *this* step has been running, not
how long the run has.

The duration is written the way the reference implementation writes its
durations: `4.2s` below a minute, then `1m 30s` and `2h 3m 4s`. The
live reading is whole seconds, so it reads `4.0s`. The settled call's
own duration is a separate thing and a separate item
(`docs/reviews/tui-parity-audit.md`, F8); it is measured once, when the
call settles, and it keeps the fraction.

### The strip's two lines

The strip is identity — trust, policy, the live pair — and it is also
state. The cap has grown a second line, and the strip now says where
the session is and what it has spent, as well as who it is talking to.

```
~/Dev/wisp · (main) · parity · ↑12k ↓4.5k · $0.012 · 6.2%/200k
trust undecided · policy allow+destructive-ask · openai/gpt-4o
```

The identity line is the strip's **bottom** row and the state line is
the row above it. The live pair therefore stays rightmost, and stays
where it was: the bottom-right of the screen, the way the reference
implementation puts the model at the bottom-right of its footer.

The state line is the reference implementation's footer in its shapes:
the folder with the branch in parentheses, the session's name, the
tokens in and out, the cost, and the context as a percentage of the
window it fills. The tokens are the reference implementation's token
shapes (`123`, `1.2k`, `123k`, `1.2M`) and the cost is its precision
(`$0.012`).

Every fact on the state line is a *reading*, and an unknown fact leaves
no label behind: the folder drops when there is no folder, the branch
when the working tree is not a repository, the session when it has no
name, the tokens and the cost before the first billed round, and the
gauge when the catalog does not know the model's window. The gauge
needs both halves — a context with no window to fill says nothing —
and the window comes from the registry's own row for the model: the
overlay `wisp models` writes carries the registry's prices *and* its
limits, and a model the registry does not cover has no window rather
than a guessed one.

The spend is the session's own: the tokens and the cost are summed
from the rounds that were billed, seeded from the journal when a
session is reopened, so a resumed session says what it has already
paid for. The context's size is the last billed round's prompt — the
context is what the model was handed most recently, and it grows with
the conversation rather than accumulating.

A narrow strip drops whole fields, in the reference implementation's
order: the spend goes first, because a narrow strip should still say
*where* it is. The folder is the last field to go, and when it is
alone and still too wide it shortens from the head — a path's tail
names the project, and a dropped head is marked with an ellipsis
rather than dropped silently (`Dev/wisp` reads as a different path than
`…/wisp` does).

The strip takes a second row only when the state has a fact to say: an
empty state line must not cost the transcript a row. When it does
take the row, the composer moves up one row with it — the strip is
below the composer, so a taller strip is a shorter conversation, and
that cost is the price of saying where the session is.

**The branch is a reading, not a watch.** The reference implementation
watches the working tree's `HEAD` and redraws when it changes; Wisp
reads `HEAD` when the session opens and when a turn starts. A branch
the operator switches mid-turn shows up on the next turn, not the next
frame. The read is the file, not a `git` subprocess, so a refresh
costs one small read and never a fork, and a worktree — whose `.git`
is a pointer to the real git directory — is followed rather than
guessed at.

### What each call acted on

A tool row reads `name  subject  status`, and a failed one carries
the reason:

```
fs/read  README.md  failed: path escapes the plugin root
bash/run  cargo test --workspace  done
```

The subject is the fact an operator needs — which file, which command
— and a tool's name is not that fact. The subject is derived from the
call's own arguments, in one place, so the row, the border title and the
approval question cannot disagree about what the call was.

A refusal carries the reason the executor gave. The reason was
already produced and already journaled; the surface used to point at
the journal instead of saying it, which is a signpost where an answer
was in hand. The model's result says the same thing, so a model that
is told a path escaped the plugin root can try something else.

### The call in the conversation

A call is part of the conversation, not a strip above it. The transcript
carries a row per call — the tool's name, the arguments it was given,
and the result that came back:

```
call: tool/shell  command=seq 1 14
$ seq 1 14
1
2
…
... (6 more lines, Ctrl+T to expand)
```

The strip still carries the settled summary: one row per tool, with the
subject and the outcome. The two are different jobs. The strip is the
index — what ran, and how it went, at a glance. The conversation is
the record — one row per call, so two calls to the same tool are two
rows, in the order they happened, where the operator reads the rest of
the turn.

The result is collapsed, and the marker says how many lines are hidden
and which key shows them. Ten lines are shown: enough to recognise what
came back, few enough that one call does not push the rest of the turn
off the screen. The chord expands every result at once — one flag for
the whole transcript, because an operator reads a turn and not a row —
and collapses them again.

The chord is `Ctrl+T`, and it is deliberately not `Ctrl+O`. The
reference implementation spends `ctrl+o` on the expansion; this surface
spends it on the help overlay, the first paint advertises it, and the
key table names it. Spending it twice would break a contract that
shipped. The chord moved to `ctrl+t` rather than to `ctrl+g` — which
the migration map reserves for the external editor — or to an
Alt-chord, which a terminal delivers as Escape followed by a letter,
and Escape is the cancel key here.

The result is the call's, not the assistant's: it belongs with the call
that asked for it. The line surface still prints it when a turn ends on
a call — the reply is what the operator was shown — so the pipe's bytes
do not move.

The arguments are named, and bounded the way the approval question
bounds them: the operator reads the same arguments in both places, and
a row that carried more than the question did would be a second,
longer reading of the same fact.

The arguments are view-local, like the system notes: the journal carries
the call's name and its output, so a resumed session rebuilds the row —
but not the arguments, which the journal does not carry.

### The operator's message

The operator's own message is a block, not a tag. The rows it wraps
across are painted on a background that reaches the right margin, so a
pasted file or a long instruction is a *region* the operator can pick
out of the transcript by its shape — and the tag on the first row says
nothing about the rows under it. The assistant's rows stay plain: the
two are told apart by shape, not by hue.

The reference implementation paints the operator's message on a
background and leaves the assistant's plain, and the two are told apart
by shape rather than by position or by hue. The tag stays here anyway:
the layout contract pins role-tagged lines (`you:` / `wisp:` / `sys:`),
and the block is an addition to that, not a replacement for it. The
continuation rows stay bare text at column 0 — the block is a field,
not an indent.

The difference has to survive a monochrome terminal, because a
background is a colour and a colour says nothing there. Two things
survive: the weight the operator's rows have always carried, and a
reversal, which the terminal renders by swapping the two — so the
operator's message becomes a filled block and the assistant's stays
plain text. The shipped monochrome theme (`dist/themes/mono.toml`) takes
that route, `reverse` rather than a background, and the golden frame
`crates/tuilib/tests/golden/monochrome.snap` is the transcript drawn
with that theme: the operator's row is a reversed band to the margin,
the assistant's row is plain, and no cell in the frame carries a
colour.

The background belongs to the theme, not to the renderer. The default
role table carries GitHub's blue accent on a black inset field
(`user = { bold = true, fg = "lightblue", bg = "black" }`); an operator
can turn it off with `user = { bg = "reset" }`. The row painter pads a
row to the margin only for a role that paints a region — a background
that is not the terminal's own default, or a reversal.

The line surface has no transcript region to fill: the operator's role
paints the prompt there, and a prompt is a label rather than a message.
So the line session drops that role's background and keeps the weight
and the colour, and the plain surface's look does not move
(`docs/design/plain-cli-v0.md`).

The themes ship as files under `dist/themes/`: `default`, `solarized`,
`high-contrast`, `mono`, and `github-dark`. The default is now the
GitHub-inspired dark semantic look: the canvas is the terminal's own
ground and semantic roles carry blue for interaction, green for success,
yellow for attention, red for danger, grey for context, and white for
content. The explicit `github-dark` theme remains available by name. A
theme is Wisp's own file: another product's published colours may be the
reference, but what ships is the nearest of the terminal's sixteen named
colours, and every role the renderer knows is named in the file, so no
role inherits a colour the theme did not choose. `/styles <name>`
switches to one; the active file is `~/.config/wisp/styles.toml`.

### The approval question

The question reads in words rather than in JSON — `allow bash/run
command=sleep 8?` rather than `allow bash/run {"command": "sleep
8"}?` — and it takes the rows it needs rather than being clipped to
one. A question cut off before its `[destructive]` marker says the
opposite of what it means.

## The boundary

The terminal lives in one module. `crates/tuilib/tests/crossterm_boundary.rs`
walks the active CLI and fails on the first terminal reference outside
`crates/cli/src/tui.rs`, and separately fails if the line surface
names one at all. The line surface's bytes are a contract: a pipe
that received one escape sequence would be a broken pipe.

Init and restore still live in exactly one module of the renderer
crate (`wisp-tui/src/term.rs`), and the teardown is the mirror of the
setup — raw mode in, alternate screen in, mouse capture in; mouse
capture out, alternate screen out, cooked mode out — so a failed
setup leaves no half-state and an operator is never left in raw mode
on a machine they do not own.

## Verification

- The frame is asserted through `TestBackend`, cell for cell, by the
  golden gate: `crates/tuilib/tests/golden/completion.snap` is the
  completion list's exact frame, and the gate fails on any changed
  cell of any named state.
- The list's own behaviour — the rows it shows, the highlighted one,
  and the scroll that keeps the pick visible — is asserted by
  `crates/tuilib/tests/completion.rs`.
- The border state, the tool rows and the approval question are asserted
  by the `activity` golden frames
  (`crates/tuilib/tests/golden/activity.snap`,
  `activity-narrow.snap`, `tool.snap`, `approval.snap`) and by the
  renderer's own fixtures: the phase and its subject are drawn in the border, an
  idle frame draws no live state, a tool row carries its subject and
  its reason, and the approval question keeps its risk marker at
  80 columns.
- The strip's two lines are asserted where they live: the state
  line's wording and its fitting in `crates/frontend/src/view.rs`
  (every fact drops out when it is unknown, and a narrow strip drops
  whole fields — the spend before the place), the strip's second row
  in `crates/tuilib/src/layout.rs` (and only when the state has
  something to say), the two rows in the renderer's own fixture, and
  the golden frames `crates/tuilib/tests/golden/strip.snap` and
  `strip-narrow.snap`. The session's own readings are asserted in
  `crates/cli/src/session.rs`: a billed round's tokens reach the
  strip, a reopened session still says what it spent, and the branch
  is read from the working tree's own `HEAD`
  (`crates/cli/src/repo.rs`).
- The view model's own facts are asserted where they live, in
  `crates/frontend/tests/activity.rs`: the live state, the
  prompt that hides it, the subject and the reason on a tool row.
- The session's end of it is asserted in `crates/cli/src/session.rs`:
  a turn publishes its live state while it runs and ends it
  afterwards, a refused call carries its own reason, and the model
  reads the same reason the operator does.
- The popup's state machine is asserted by
  `crates/frontend/tests/completion_popup.rs`: the pick, the
  wrap, the clear on a changed draft, and the replacement of a token.
- The wiring is asserted at the process boundary: `wisp tui` on a
  real terminal enters the alternate screen and draws the composer,
  and a bare `wisp` on a real terminal prints the plain prompt and
  never enters the alternate screen
  (`crates/cli/tests/default_surface.rs`).
- The completer's ranking and descriptions are asserted by the
  unit fixtures in `crates/cli/src/complete.rs`.
- The cap's boundary is asserted from both sides: the completer's own
  fixture drives a draft whose byte at the floor falls inside a
  multi-byte character, and the session's fixture types a long
  non-ASCII draft and asks for it back character for character
  (`crates/cli/src/complete.rs`,
  `crates/cli/src/session.rs`).

## What this is not

The surface is a terminal application, not a sandbox. Subprocess
plugins run with ambient user authority; the boundary statement in
the first paint says so and must keep saying so.
