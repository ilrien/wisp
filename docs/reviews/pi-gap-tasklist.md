# The gap to Pi — a tasklist

**Status:** Historical field comparison dated 2026-10-23, against Wisp
revision `ca617d20` and the installed
`@earendil-works/pi-coding-agent` **1.4.0** — the binary the operator
actually runs (`pi --version` → `1.4.0`). The G4 command inventory was
rechecked on 2026-10-29 after the line-first cut.

> **Amendment (2026-11-12):** the line-first cut is superseded. The
> fullscreen surface returned under
> [`../design/tui-return-v0.md`](../design/tui-return-v0.md) — a bare `wisp`
> on a terminal opens it, `wisp tui` opens it by name, and `wisp chat`, pipes,
> redirects, scripts and `wisp exec` keep the line loop. The TUI rows below
> are therefore live gaps again rather than descriptions of a retired
> surface. The body is left as written so the record is dated, not rewritten.

**Worktree update (2026-11-27).** G13 and the colour portion of G17
have shipped in the current worktree. Both composers open `$VISUAL`
or `$EDITOR` with Ctrl+G. The fullscreen PTY fixture covers the
cooked-mode handoff, multiline readback, undo, editor failure and
terminal restoration. The fullscreen context gauge uses the thresholds
and effective input accounting from `/usage`, which also prints the
separate cache counts. [Fullscreen contract](../design/tui-return-v0.md#external-editor-and-context-gauge)

## What this is

The operator's words: *"better but still need a ton of work we really
should tasklist against the likes of pi code so we see where we are
lacking"*.

So: every place where Wisp is behind Pi, ranked, each with the fix, the
cost, the contract it breaks, and **the thing that proves it shipped**.
This is the tasklist the Sept comparison ranked but never turned into
work items; it is also the first pass measured against Pi 1.4.0 rather
than against the 1.3.0-era reading the repo's records carry.

It is a **capability** comparison, so it sits beside
[`tui-parity-audit.md`](../../archive/tui/retirement-20261029/docs/reviews/tui-parity-audit.md), which is a **frame**
comparison (what the surface looks like). Nothing here overlaps the
audit's F-findings except where it says so, and nothing here changed
any crate's source to produce it.

### The method

The audit's two rules, unchanged:

- **Pi's side is Pi's own code.** Every "Pi does X" below cites a file
  and a line in the **1.4.0** install. That install ships `dist/`, so
  each citation names the `dist/**.js.map` a reader can open *and* the
  original TypeScript path and line the sourcemap carries in its
  `sourcesContent`. The line numbers are the original's.
- **Wisp's side is the shipped code and the shipped binary, watched.**
  Every "Wisp does not" below cites the file and line in this tree that
  proves it, and says what was run.

Two honesty notes about the baseline:

- **The operator does not run stock Pi.** `/home/dev/.local/bin/pi`
  is a wrapper that injects three `--import` patches at launch
  (`pi-preserve-transcript.mjs`, `pi-no-color-query.mjs`,
  `pi-agent-core-node-export.mjs`). They rewrite the interactive mode's
  display of a compacted branch and its colour capability queries.
  None of them touch keybindings, the editor, sessions, extensions or
  the footer, so every citation below holds for the running binary —
  but the *rendered transcript* differs from stock 1.4.0.
- **Pi's slash-command count has three defensible numbers.** 24
  built-ins in code (`src/core/slash-commands.ts:19-44`), 25 in the
  docs (the extra is `/llama`, which comes from the bundled llama
  extension, `src/extensions/llama/index.ts:183`), and 27 handled by
  the interactive mode if the three undocumented commands count
  (`/debug`, `/arminsayshi`, `/dementedelves`,
  `src/modes/interactive/interactive-mode.ts:3277-3291`). This document
  says which it means each time.

### The baseline moved under the repo's records

The repo's parity plan pins Pi 1.0.4
(`archive/tui/retirement-20261029/docs/design/pi-terminal-parity.md`); the Sept comparison read an
earlier install; the audit re-pinned 1.3.0. **1.4.0 is materially
larger than any of those readings**, and three of its changes move the
gaps in this document:

| | the older reading | Pi 1.4.0 |
|---|---|---|
| Rebindable key actions | 72 | **90** — 47 `tui.*` (`pi-tui src/keybindings.ts:71-210`) and 43 `app.*` (`src/core/keybindings.ts:25-171`), merged at `src/core/keybindings.ts:180-199` |
| MCP | "intentionally does not include built-in MCP" | **ships** — a bundled, replaceable built-in extension (`src/extensions/index.ts:13`, `src/extensions/mcp/index.ts:1260`), with core schema and allowlist support (`src/core/mcp-servers.ts`) |
| Transcript search | not seen | **ships** — `ctrl+shift+f`, "Find in transcript" (`pi-tui src/alt-screen-search.ts:197-201`, `src/tui-alt-screen.ts:741-757`) |

1.4.0 also bundles four extensions Wisp has no answer to — `llama.cpp`,
`codemode`, `tool-search` and `mcp` (`src/extensions/index.ts:7-14`) —
and documents **virtual models** (`docs/virtual-models.md:3`) and four
**containerization** methods (`docs/containerization.md:9-14`).

## The verdict, by region

| Region | Where Wisp stands against Pi 1.4.0 |
|---|---|
| The composer | **Well behind.** Pi's editor is a text editor — word-wise motion, word and line kills, a kill ring, snapshot undo, bracketed paste, a 100-entry history. Wisp's is a line editor with a handful of chords. |
| The keys | **Well behind.** Pi has 90 named actions, a `keybindings.json`, a disable convention, conflict detection and `/hotkeys` printing the *resolved* map. Wisp has no binding file and no printable map of its own chords. |
| The commands | **About level on reach, behind on count.** Wisp's registry has 85 entries in seven groups, compared with Pi's 24 built-ins; **31 are argv-only**, so a third of the registry cannot be typed in a session. `wisp tui` is one of them: the fullscreen surface is a shell command, not a slash command. |
| The context window | **Behind, and behind in the way that hurts.** Both compact. Pi asks the model to write the summary; Wisp's policy throws the detail away and leaves a byte count. |
| The turn | **Behind.** Pi steers a running turn and queues a follow-up. Wisp preserves what was typed and replays it after the turn ends — the code says so itself. |
| The session | **Behind on branching, ahead on durability.** Pi's session is a tree that can fork and clone; Wisp's journal is linear but is replayable, auditable and exportable. |
| The surfaces | **Behind.** Pi has print, JSON-event and RPC modes over one core; Wisp has text-only headless runs. |
| The extensions | **About level, and Wisp is stricter in places.** Both have providers, tools, commands and UI hooks. Wisp's conformance rig and its refusal to run plugins as anything but subprocesses are ahead. |
| The approval prompt | **Ahead.** Pi does not ask before a tool call; Wisp's prompt names the call, keeps its risk marker and names the grant's scope. |

## The adjustment: scale first, not ergonomics

The ranking below was written against **a normal coding session**. The
operator's actual workload is not a normal coding session: it is
**a hundred autonomous agents on one machine**, and the machine
struggles at thirty to fifty. That changes the order, so the order
changed.

The operator's own words, from the conversation they asked me to read:

> *"i already have the goals too lets assume that to be a solved
> problem like you can eaisly loop for ex, the problem is that its done
> with tuis and after liek 30-50 perhaps sooner with guis we choke it
> doesnt scale i cap memory wven with zram, ok not cap but struggle"*

So: **the goal engine is already solved** — that is Wisp — and the
bottleneck is elsewhere. Both conversations agree on where.

**ChatGPT's conclusion:** *"The thing to optimize is GiB per active
autonomous coding agent — not how fast you can interact with agents,
how many terminal panes you can navigate, or how cleverly you schedule
goals."* Going from 40 agents to 100 on the same memory budget needs a
**60% reduction in effective RAM per agent**, and it warns that the
obvious move is not the effective one:

| transition | RAM reduction | assessment |
| --- | --- | --- |
| heavy coding GUI → headless CLI | 30–80% | potentially huge |
| AI coding TUI → the *same agent* headless | 0–20% | usually modest |
| heavy TUI agent → a lightweight CLI implementation | 20–60% | potentially major |
| independent processes → a shared server/runtime | 10–50% | very implementation-dependent |
| headless CLI + shared tooling + a lean runtime | 30–70% | **the most promising combination** |

And what to build: *"a small service whose only job is to run and
manage your existing autonomous coding loops efficiently"* — launch,
resume, isolate, observe, restart, with memory telemetry and resource
limits. *"Not an orchestrator for goals. Not another TUI."*

**Gemini's conclusion:** the same shape, with the numbers and the two
primitives that make it real. Its efficiency matrix puts
**headless pool + lazy PTY** at **18.1× human throughput and ~92% less
RAM** against 100 open TUIs, and names the two pieces that do it:

1. **A structured state hook** — the worker emits its state transitions,
   so the orchestrator knows *why* a session needs a human without
   polling it. Gemini's framing: *"This gives Terhub instant,
   zero-polling awareness of why a session needs you."*
2. **A headless queue subcommand** — a hundred targets, bounded
   concurrency, live progress into one table, and **no terminal pane
   unless a task exits non-zero or asks for input**.

Plus the two mechanisms underneath: a **state reducer** over the JSON
events (`RUNNING`, `VERIFYING`, `WAITING_FOR_HUMAN`, `DONE`, `FAILED`)
with bounded ring buffers, and **lazy PTY promotion** — a PTY is
spawned only for the ~10% that fail or need a person.

### What that does to the ranking

| rank | item | why it moves |
| --- | --- | --- |
| 1 | **G10** the event stream *(landed — read, write and drive)* | the substrate for everything else: the state reducer, the fleet table and an external orchestrator all consume it. Nothing above it can be built without it. **Shipped:** `wisp events` projects a session's journal as NDJSON, `--follow` tails it live, `wisp steer` writes into the session's inbox so a supervisor can speak to a run that is already working, and `wisp cmd` writes into the session's *command* inbox so a supervisor can drive one — the session's own command language, dispatched through the same handler a typed line goes through. A command that needs a human is refused by name: there is nobody at the other end to answer it. What is left of G10 is a *protocol* — Pi's JSON-lines RPC — and that is Pi's shape rather than Wisp's; Wisp's is a file in the session root, offline and readable with `cat`. |
| 2 | **N1** per-worker memory telemetry *(new — landed)* | *"the most useful next diagnostic would be knowing your total physical RAM and which actual coding agents make up those 30–50 instances."* Wisp measured a process tree (`wisp-observe`); it is now a per-worker number in the stream: a settled item carries the resident bytes of the tree that ran it, absent when that tree could not be measured. |
| 3 | **N2** the fleet table *(new — landed)* | one viewport, one row per worker, the state machine, and the key that promotes a worker into an interactive session. Gemini's "air-traffic control tower". Shipped: `wisp fleet status --table` renders one aligned row per worker with its state, `wisp fleet promote` opens the session that worker actually ran, and the table is **live** — every session is a row from the first moment (queued, running, waiting), and `wisp fleet run` writes the rows file as the fleet moves, so a supervisor in another shell watches the fleet it has now. The viewport itself can be watched now too: `wisp fleet status --table --follow` repaints the table in place as the fleet moves (and appends the changed tables on a pipe, where an escape would be a contract broken), and it ends on the fleet's own `done` marker rather than waiting to be interrupted. |
| 4 | **G8** session branch | a hundred agents on one repository need worktree isolation and merge orchestration. Without a branch, "fork a task" is not expressible. **Both halves have landed**: `wisp worktree add\|list\|merge\|remove` gives each agent its own working tree beside the repository, on its own `wisp/<name>` branch, and merges the work back — safely, or not at all; and the *journal* half is a branch in the session itself — the turn markers carry a parent pointer, `/tree` shows the turns as a tree, and `/fork <turn>` moves the session's tip without rewriting anything, so the abandoned path keeps its turns and is summarised. The summary's *prose* has landed too: the model writes it through the compact-policy machinery, with the ledger underneath as the fallback when the model writes none — and `/clone` duplicates the root so the copy continues from the shared tip. |
| 5 | **G4** the argv-only commands | at scale the shell *is* the control plane: `wisp fleet status`, `wisp goals status`, `wisp queue status` must be reachable. |
| 6 | **G6** steering and the queued follow-up *(new — landed, visible row too)* | Gemini's *"inject a steering prompt into its stdin queue"*. Shipped: the draft is separated from the execution, so what the operator types while a run works is visible while they type it; `Enter` hands it to a bounded queue that belongs to the running turn; a message past the bound is refused and handed back; a cancelled turn hands the queued messages back to the composer. **A message written during a run belongs to that run**: when the turn can carry it — a follow-up chain is alive — the message rides that turn's next model request and the model sees it mid-turn, which is steering, and the message is journalled as the user note it is. A turn that ends without carrying it runs the message as the next turn, which is the follow-up. The **recall** (`Alt+Up`, the reference implementation's `app.message.dequeue`) hands the queued messages back to the composer so they can be edited and sent again, without stopping the run — cancelling is `Esc`'s job. The queue's own visible row ships too: a row above the composer says how many messages are waiting, names the chord that takes them back, and shows the newest one's first line. |
| 7 | **N3** a bounded-concurrency fleet *(new — landed, first slice)* | `wisp fleet` today is a scripted fixture that opens every session at once. Shipped: `--concurrency` is the pool width, the briefs queue, and a worker takes the next one when it finishes — so the fleet's resident cost is the pool's and not the session count's. The **worktree** half has landed: `wisp worktree` gives a worker its own working tree, and `wisp fanout --worktrees` gives each of a fan-out's workers one — so a hundred agents do not fight over one `.git` and its `index.lock` (Gemini's warning, and the same fact as G8). What remains is the *fleet* using it: the fleet's own pool is a scripted fixture whose workers never touch a repository, so they have nothing to isolate yet. |
| 8 | **G16** a contributed provider *(landed — the wire and the session)* | the runtime-adapter layer: a hundred workers must be able to run different harnesses, not just different endpoints. **Shipped, both halves:** a provider plugin is handed what the model is asked and writes the request in **its own shape**, on its own wire — `provider/request` on the provider protocol (`docs/design/provider-subprocess-v0.md`); and the **session drives it**: the turn path asks a `TurnSource` for a stream, so an endpoint pushes and a contributed provider is pulled, one polled event at a time. The request shape now travels with the plugin rather than with a release, so a provider whose endpoint wants its own shape no longer needs a change to `crates/provider`. The operator picks a contributed provider by name — `/model <provider> <id>` — with no credential, because a contributed provider is not an endpoint. |
| 9 | **G5** compaction summarises *(landed — the conversation, the account and the budget)* | a worker that forgets its own decision is a worker that repeats it. The model is given the conversation so far — the journal's exchanges before this turn, as real provider messages, bounded so the request still fits the model's window, and read from the journal so a resumed session keeps its history. And the summary is the model's **own** account of what was decided, written against Pi's six headings and carried forward from the one before, so it describes the session rather than the last slice that fell out. The model is given that account *instead of* the turns it covers. The **budget** landed with it: the separate compaction budget is gone, and the session summarises when the conversation it measured does not fit the model's window — the bound names the range it could not hold, and that range is what the summary covers. A tool-heavy worker no longer pays a summary call per turn, because a tool's output is not part of the conversation the model reads. |
| 10 and below | **G1–G3, G7, G9, G11–G15, G17** | real, and worth doing — but they are *single-session ergonomics*, and they are not the bottleneck. |

The frame findings (F6–F13) keep their place at the head of the queue:
they are cheap, they are specified, and they do not compete for the
same machine. **The capability work behind them has been re-ordered**,
and the three new items are the ones the conversations added that this
list did not have.

### What has already landed

The event stream — G10's first slice — is **shipped**, because it is
the substrate and nothing else can be built on a view of it:

- `wisp queue run --events <path>` writes **one JSON object per record,
  one line each**, as the run journals it. `-` is stdout; with the
  stream on stdout the human report moves to stderr, so a pipe into
  `jq` sees NDJSON and nothing else.
- The stream is a **view of the journal, never a second truth**: the
  sink fires *after* the commit, so a consumer is never told about a
  transition the journal does not hold, and the end-to-end test
  asserts the stream and the journal agree record for record.
- A refused run writes **no** stream at all.
- `wisp events --dir <session-root>` is the **catch-up half** of the
  single-session stream: it projects a session's journal as the same
  one-object-per-line NDJSON (`schema`, `sequence`, `kind`, `call`,
  `payload`), pages the bounded replay, and takes `--after <sequence>`
  as the resync point. It **reads and creates nothing** — a supervisor
  polls it with `--after` and gets exactly the events it has not seen.
- `wisp events --follow` is the **live half**: the same projection,
  kept open, so a supervisor watches a session as it runs. It tails the
  journal (the only cross-process channel, and the truthful one), it
  waits rather than failing on a torn head, and it asks the journal's
  *shape* before every read so an idle session costs a listing and a
  stat per segment instead of a replay of its whole history — which is
  what makes a hundred watched sessions affordable.
- A settled queue item carries the **resident bytes of the tree that
  ran it** — the agent process and everything it spawned, measured
  through `wisp-observe` — so "which of my thirty workers is costing the
  machine" is answerable from the stream. The number is **absent**
  when the tree could not be measured: absent is not zero.
- `wisp fleet status --table` renders the **viewport**: one aligned row
  per worker, with the state that says what the operator should do
  next (`running`, `verifying`, `waiting-for-human`, `done`,
  `failed`). `wisp fleet promote --dir <dir> <session>` opens the
  session that worker actually ran — its own root, its own journal —
  and the table's note column carries that command for the worker
  waiting on a person.

- `wisp steer --dir <session-root> --session <id> <message>` is the
  **write side**: a supervisor's message into a session that is already
  running. The channel is an addressed, append-only **inbox** in the
  session root (`<root>/steer.inbox`), and the running session reads it
  while the turn runs: a message that arrives mid-turn rides the
  follow-up chain's next model request, so the model sees it while the
  turn is still working. The journal is the **receipt** — the delivery
  is recorded with the message's token, so a session that restarts does
  not deliver the same message twice, and a message it never delivered
  is still owed. A steered message is a **prompt, not a command**: a
  slash command or a shell escape written by another process is refused
  by name. The inbox is core-managed, so the quota ledger gives it a
  category of its own — a swept inbox is a lost instruction.

What is left of G10: a **protocol**. The live half of the
single-session stream has landed — `wisp events --follow` tails the
journal and prints what the session journals as it runs, so a
supervisor watches a session instead of polling it, and an idle
session costs a stat per segment rather than a replay of its whole
history — and the write side has landed with it, so the supervisor can
speak to the session as well as watch it. The **drive** side has
landed too: `wisp cmd` sends the session's own command language into a
running session, refused by name when the command would need a human
(`docs/design/command-inbox-v0.md`). What is left is Pi's 33-command
JSON-lines RPC over a session's stdin, and Wisp's answer to that is a
file in the session root rather than a wire format.

## The gaps

Ranked by how often an operator meets the gap in a normal coding
session, weighted by how cheap the fix is — the September comparison's
convention, kept so the two documents can be read together.

---

### G1. The composer is a line editor

**What Pi does.** Its editor is a text editor with real text-processing
semantics. Word-wise motion: `alt+left`, `ctrl+left`, `alt+b` and
`alt+right`, `ctrl+right`, `alt+f` (`pi-tui src/keybindings.ts:90-97`;
the motion itself is `src/word-navigation.ts:22` and `:78`). Word and
line kills: `ctrl+w`/`alt+backspace`, `alt+d`/`alt+delete`, `ctrl+u`,
`ctrl+k` (`pi-tui src/keybindings.ts:124-139`). A **kill ring** whose
consecutive kills accumulate into one entry, with `ctrl+y` to yank and
`alt+y` to pop (`pi-tui src/kill-ring.ts:8-41`,
`src/components/editor.ts:1998` and `:2013`). **Snapshot undo** on
`ctrl+-`, popping a deep-cloned state
(`pi-tui src/undo-stack.ts:7-23`, `src/components/editor.ts:2120`).
Bracketed paste with CSI-u repair for tmux and a marker for a paste
over ten lines or a thousand characters
(`pi-tui src/components/editor.ts:720-744`, `:1267-1277`, `:1298-1316`).
A prompt history capped at 100 entries
(`pi-tui src/components/editor.ts:428-438`).

**What Wisp does.** The composer's `InputKey` vocabulary includes the
line editor's word motions, kills, kill ring, and undo; the line
editor implements them in `crates/cli/src/plain.rs` and the
fullscreen surface maps the same gestures in `crates/cli/src/tui.rs`.
The line editor has the same ceiling
(`crates/cli/src/plain.rs`, a byte-wise `Vec<char>` buffer).

**The fix.** Grow the composer's key set into a text editor's: word
motion, word and line kills, a kill ring with yank and yank-pop, and a
snapshot undo.

**Cost.** Medium-large. The input layer is two places — the line editor
(`crates/cli/src/plain.rs`) and the fullscreen surface's key
handler — and the enum has to grow, not just the handlers.

**The contract it breaks.** None. `InputKey` is transport-neutral
(`crates/frontend/src/view.rs:1-8`) and the line surface's *bytes*
are a contract (`docs/design/plain-cli-v0.md`); new chords are
new gestures, not changed ones.

**Proves it shipped.** A drive-by fixture: `alt+left` crosses a word,
`ctrl+w` kills it, `ctrl+y` brings it back, `alt+y` brings back the
one before that, `ctrl+-` undoes the kill — driven through the same
`handle_key` seam the chords already use, with the draft asserted after
every step.

---

### G2. The key set is fixed

**What Pi does.** Ninety named actions in one flat registry
(`pi-tui src/keybindings.ts:71-210`; `src/core/keybindings.ts:25-171`;
merged `src/core/keybindings.ts:180-199`), read from
`~/.pi/agent/keybindings.json` (`src/core/keybindings.ts:338-339`).
A user value of `[]` **disables** an action
(`pi-tui src/keybindings.ts:265`, `docs/keybindings.md:21-27`).
`/reload` re-reads the file without a restart
(`src/modes/interactive/interactive-mode.ts:6458`,
`src/core/keybindings.ts:343-346`). Two user actions claiming one key
are recorded as a conflict (`pi-tui src/keybindings.ts:243-268`), and
`/hotkeys` prints the **resolved** map as a table
(`src/modes/interactive/interactive-mode.ts:6782-6894`).

**What Wisp does.** The line CLI reads `keybindings.json` through
`crates/cli/src/keybindings.rs`; `/reload` re-reads it, conflicts
refuse loudly, and `/hotkeys` prints the resolved line map. The
fullscreen surface maps the same chords in its own driver, so the
bindings are no longer absent from the repository.

**The fix.** A named-action table over the chords that exist, a
`keybindings.json` in the agent directory read with Pi's conventions
(an empty list disables, `/reload` re-reads, conflicts reported), and
`/hotkeys` printing the resolved map for **both** surfaces.

**Shipped (C4, line surface only).** 23 named `line.*` actions
(`crates/cli/src/keybindings.rs`); `keybindings.json` beside the
config file; `[]`/`""` unbinds; `/reload` re-reads with a count line;
unknown actions, bad keys, fixed-key claims (Enter/Ctrl-C/Ctrl-D stay
structural), and conflicts refuse the file with the name quoted; a
broken file at open or reload keeps the working table with one notice;
`/hotkeys` prints the resolved map. The fullscreen surface maps the
same chords in its driver; the line editor's actions remain the
line-surface table.

**Cost.** Medium. A table, a file, the dispatch that reads it, and the
printable inventory.

**The contract it breaks.** None — but `/hotkeys`'s current wording is
load-bearing for the line surface (the terminal owns its line
discipline, and the session sees only finished lines). The fix adds the
fullscreen surface's map rather than replacing the line surface's.

**Proves it shipped.** A fixture writes a `keybindings.json` that
rebinds one chord and disables another, then drives the session and
asserts the rebind took effect and the disabled action does not fire;
`/hotkeys`'s output names the resolved key.

---

### G3. The masked key prompt is on the wrong surface

**What Pi does.** `/login` opens an auth-type selector — *"Sign in with
an account"*, *"Sign in with an API key"* — and then the matching
dialog inside the terminal application
(`src/modes/interactive/interactive-mode.ts:5858-5900`, `:6165`
API-key, `:6311` OAuth; the component is
`src/modes/interactive/components/login-dialog.ts:12`).

**What Wisp does.** The mask lives in the **line** editor
(`crates/cli/src/plain.rs:328`, `:387`, `:468`). The fullscreen
surface's `/login` declines and points elsewhere:

> `/login runs in `wisp chat`: type /login <provider> and paste the key
> at the masked prompt (or `wisp login <provider>` in a shell)`

(`crates/cli/src/session.rs:6902`)

So the operator who is already in the terminal has to leave it to
authenticate.

**The fix.** A masked read on the fullscreen surface, so `/login` works
where the operator is.

**Cost.** Small-to-medium. The fullscreen surface already owns a
raw-mode editor; it needs one masked read and the `/login` handler to
stop declining.

**The contract it breaks.** None. A masked read writes no bytes to the
transcript; the key never reaches the journal or the provider.

**Proves it shipped.** A fixture drives `/login` on the fullscreen
surface, types a key, and asserts the key is stored, the draft is not
echoed, and the transcript carries no trace of it.

---

### G4. Thirty-one of eighty-five commands cannot be typed in a session

**What Pi does.** Every built-in is typed in the session: the 24 in
`BUILTIN_SLASH_COMMANDS` (`src/core/slash-commands.ts:19-44`), plus
the extension, prompt and skill commands merged into one namespace
with provenance.

**What Wisp does.** The registry resolves **85 commands** in seven groups.
As of 2026-12-29, **31 are `surface=argv`,
13 are `surface=argv+session`,
41 are `surface=session`**. Doctor runs from the shell and within a
session. Bare Wisp opens fullscreen in a terminal. The legacy `tui`
spelling still resolves and is omitted from discovery.
The 31 argv-only commands are `/acp`, `/plugin`, `/skills`, `/auth`,
`/logout`, `/default`, `/models`, `/chat`, `/channels`, `/cmd`, `/eval`,
`/events`, `/exec`, `/extension`, `/fleet`, `/goals`, `/hooks`, `/list`, `/queue`, `/replay`, `/run`,
`/schedules`, `/serve`, `/steer`, `/version`, `/web`, `/worker`, `/worktree`,
`/answer`, `/ui` and `/tui`.

**Landed, first slice.** Every argv-only command now carries a
**recorded decision** — why it cannot be typed in a session and where
the same thing lives — and the session's refusal *is* that decision
rather than a shrug. The decisions live in one table
(`ARGV_ONLY_DECISIONS`, `crates/cli/src/command_registry.rs`), and
a fixture pins the table against the registry's own surface tags: a
command promoted to the session surface without losing its entry, or
an entry left behind for a command that is no longer argv-only, fails
the suite.

Two commands were **promoted** rather than excused: `/usage` is now
`argv+session`, because the shell form reads any session root's
ledger and the session form reads *this* session's own — the one the
operator is looking at when they ask what it has cost. `/completion`
is `argv+session` too (2026-11-14): the session form emits the same
script the shell form prints, from the same `argv_spec` renderers, so
the fullscreen surface reaches the generator without leaving it.

The rest are decided, not excused. `/run`, `/worker`, `/exec`,
`/queue`, `/fleet`, `/events`, `/steer`, `/worktree`, `/replay` and
`/eval` drive *another* session or journal, and typing them inside a
live one is a category error. `/goals`, `/models` and `/list` have an in-session form
already (`/goal`, `/model`, `/resume`), and the shell form does
something the session's cannot — the goal ledger's repair path, a
named provider's catalogue, an arbitrary segments directory.
`/auth`, `/logout`, `/skills` and `/plugin` are the shell's business
outright: a credential store, an install, an approval. `/chat` is the
supported line surface. Bare `wisp` opens fullscreen, with an argv-only
compatibility alias (`docs/design/tui-return-v0.md`);
`/web` is retired, and `/version` is on the start card.

**Current disposition.** The 2026-10-23 recommendation is historical:
argv-only decisions are recorded and pinned against the registry by the
active claim test. `/tui` returned as an argv-only entry with the fullscreen
surface on 2026-11-12, carrying its own recorded decision; `/completion`
left the argv-only set on 2026-11-14 when the fullscreen surface began
emitting the script; the meaningful registry/count checks remain in place.

**Cost.** Medium — one handler per command that earns one, and a
decision recorded for the rest.

**The contract it breaks.** None. The `surface` tag is already the
registry's own field (`crates/cli/src/command_registry.rs`); this
closes the gap between the tag and the behaviour.

**Proves it shipped.** A fixture asserts that every command whose
registry entry is `argv+session` is reachable by typing it in a
session, and that the set of `surface=argv` commands is the set the
registry says it is — so the two cannot drift.

---

### G5. Compaction elides the history instead of summarising it

**What Pi does.** When the context outgrows the window, Pi asks the
model to write the summary, against a **fixed template**
(`src/core/compaction/compaction.ts:507-538`): *"Use this EXACT
format:"* and then `## Goal`, `## Constraints & Preferences`,
`## Progress`, `## Key Decisions`, `## Next Steps`,
`## Critical Context`. The budgets are in **tokens against the model's
real window** — `reserveTokens: 16384`, `keepRecentTokens: 20000`
(`src/core/settings-defaults.ts:9-13`), the newest `keepRecentTokens`
kept verbatim and the rest summarised. Branch summarisation is the
same machinery aimed at an abandoned branch
(`src/core/compaction/branch-summarization.ts:258`, `:305`).

**What Wisp does.** Wisp also compacts, and it compacts *at most once per
committed turn* (`crates/looplib/src/lib.rs:360-365`). The mechanism
is right: a budget admits the most recent fitting suffix
(`crates/corelib/src/context.rs:46`, `ContextBudget::select`), and the
summary is a **protected** event that replaces the covered prefix
(`crates/looplib/src/lib.rs:801`, `:808`).

**The first half has landed: the model is given the conversation.** A
turn's request used to carry exactly one message — the operator's line —
so the model saw no earlier turn at all and could not know what it had
already decided. The request now carries the exchanges that came
before, as real provider messages, bounded so the request still fits
the model's window: this turn's question and the tool schemas take
their share first, and what is left is what the earlier turns may have,
admitted newest-exchange-first and whole. The conversation is the
**journal's**, so a resumed session gives the model its history too
(`docs/design/model-context-v0.md`; the fixtures are
`the_model_is_given_the_conversation`,
`a_resumed_session_still_gives_the_model_its_history` and
`the_conversation_the_model_is_given_is_bounded`).

**The second half has landed too: the summary is the model's own
account, and it reaches the model.** `FactualPolicy` — *"no model call,
just a coverage ledger"* — is gone. The policy now spends the model:
it asks for the summary against **Pi's template** (the same six
headings: `## Goal`, `## Constraints & Preferences`, `## Progress`,
`## Key Decisions`, `## Next Steps`, `## Critical Context`) and writes
what comes back (`crates/cli/src/summary.rs`). The summary
**carries the earlier one forward**, so the account describes the
session and not the last slice that fell out of the window; the loop
recovers the journalled summary at attach, so a resumed session
continues the account rather than restarting it
(`crates/looplib/tests/compact.rs`,
`the_previous_summary_is_handed_to_the_policy` and
`a_resumed_policy_is_handed_the_journalled_summary`).

**And the summary replaces what it covers.** The model's conversation is
the journal's turns with the covered prefix replaced by the account, so
the model is no longer told how many bytes it can no longer read and
nothing else — it is told what it agreed, what it decided and what it
was about to do
(`the_compaction_summary_is_written_by_the_model_and_reaches_it`).

**The journal says which kind of summary it is.** The header carries
`kind=`: an `account` stands in for the turns it covers, a `ledger`
only records the coverage and therefore replaces nothing. A session
with **no model to ask** writes a ledger, because nobody will read
that conversation; a provider that *fails* fails closed instead — the
history stays intact, the coverage is not extended, and the turns stay
in the model's view.

**The budget is the model's window, and it is measured over the
conversation.** The separate compaction budget is gone.
`COMPACT_BUDGET_BYTES = 64 << 10` was a fixed byte count over the
*journal*, so it compacted far too eagerly for a million-token model
and not at all for a small one — and because the journal's bytes
include tool outputs and usage frames, a tool-heavy worker compacted
roughly once per turn, and each compaction is now a model call. The
session now measures the conversation the model actually reads, and
that measurement is the trigger: when the conversation does not fit the
model's window, the bound **names the range it could not hold**, and
that range is what the summary covers.

So the compaction is **range-driven**: the host names the range, the
loop owns the durable write and the provenance, and there is no second
measure of the model's context inside the loop to drift from the first
(`AgentLoop::compact_range`; `docs/design/context-budget-v0.md`). The
account is written *before* the turn, so there is no turn in which the
model is given a gap and nothing in its place. And only what was
**said** is covered — a tool's output is not part of the conversation
the model reads, so it is not counted in it and not summarised with it
(`only_what_was_said_is_covered`).

The chat-input ceiling is still a byte constant
(`MAX_CHAT_INPUT_BYTES = 1 << 18`, `MAX_CHAT_INPUT_BYTES_EXTENDED =
1 << 20`, `crates/cli/src/turn.rs:23`, `:35`, `:46`), which is a
refusal ("request N bytes exceeds context budget M",
`crates/cli/src/turn.rs:349`) rather than a compaction. The ceiling
now covers the conversation's earlier turns as well as the turn's own
question (`docs/design/model-context-v0.md`), so it refuses a little
earlier than it did when a request was one message.

**Cost.** Medium-large, and it is the one gap here that can lose a
session's meaning rather than its convenience. It has been paid: the
summary is a model call, and `/compact` spends one.

**The contract it breaks.** None — the journal keeps every original
frame; the summary is a *view* over it, exactly as now. But a summary
that carries the content stops being a "factual coverage" record, and
the compaction schema (`eve/loop-compact-v0`,
`crates/looplib/src/lib.rs:31-34`) is a wire schema tag — a new
summary shape needs its own tag, not a silent change of this one. The
shape did not change: the schema still carries a header and a body,
and the header now says **what kind** of summary the body is
(`kind=account` or `kind=ledger`), so a reader knows whether the body
stands in for the turns it covers or only records that they are gone.

**Proves it shipped.** A fixture drives a session past the model's window
and asserts the summary the model receives names the goal, the decision and
the next step — not a byte count — and that the original frames are
still in the journal afterwards. That is
`the_compaction_summary_is_written_by_the_model_and_reaches_it`: the
model is asked for the account against the template, the next turn is
given the account instead of the turn it covers, and the transcript
still shows the turn. The range-driven contract is pinned at the loop's
level: `a_named_range_is_covered_by_one_summary`,
`only_what_was_said_is_covered` and
`only_what_the_policy_read_is_covered`
(`crates/looplib/tests/compact.rs`).

---

### G6. No steering, no queued follow-up, no recall

**What Pi does.** `alt+enter` queues a follow-up, `alt+up` pulls the
queue back into the composer, Enter during a stream steers the running
turn, and Escape restores the queued messages
(`src/core/keybindings.ts:67-74`; Pi's own table, `docs/usage.md:33-40`). The RPC
surface has `steer`, `follow_up` and `clear_queue` for the same thing
(`docs/rpc-commands.md`).

**What Wisp does.** The code is honest about what it has. The turn's
keys are drained into `turn_buffer` and *"Replayed through
`handle_input` once the turn settles ... what the operator typed during
a stream lands exactly where it would have landed had the turn returned
first"*
(`crates/cli/src/session.rs`). The `followup` chain in
the same file (`seed_followup`) is the **model** chaining its
own follow-up calls, and it is now also where the operator's message
goes: a message written during a run is carried by that chain's next
model request when the chain is alive, so the model sees it mid-turn.

So: nothing typed during a turn is lost, a message typed during a turn
reaches the running turn when the turn can carry it, a turn that cannot
leaves it queued for the next one, and the queued messages can be pulled
back into the composer with `Alt+Up` without stopping the run.

**The fix.** A visible queue: a pending message the operator can see,
pull back with a chord, and deliver mid-turn. The delivery and the
recall ship, and so does the **visible row**: the fullscreen surface
carries a row above the composer for the messages waiting for the turn
— how many, the chord that takes them back, and the newest one's first
line. The row is *view state*, not journal state (the journal records
what was said, not what is pending), and it is terminal-only, because
the line surface's piped bytes are a contract.

**Cost.** Medium, and the repo already has the design target (T14 in
`archive/tui/retirement-20261029/docs/design/pi-terminal-parity.md`).

**The contract it breaks.** None — but the queue must be a *view*
state, not journal state: the journal records what was said, not what
was pending.

**Proves it shipped.** `what_the_operator_types_during_a_run_is_in_the_composer`
(what the operator types while the run works is in the composer, not a
blind buffer), `a_message_written_during_a_run_waits_for_it_and_runs_after`
(a turn that cannot carry the message runs it as the next turn),
`a_message_written_during_a_run_reaches_the_running_turn` (a turn that
can carries the message into its next model request, so the model sees
it mid-turn, and the journal holds the note), `the_queue_is_bounded_and_a_refused_message_comes_back`,
`a_cancelled_turn_hands_the_queued_messages_back`, and
`the_recall_chord_hands_the_queued_messages_back_without_stopping_the_run`
(the recall brings the queue back to the composer and leaves the run
going).

---

### G7. The `@`-mention has no picker

**What Pi does.** Typing `@` fuzzy-searches the project's files with
`fd` — *"Use fd to walk directory tree (fast, respects .gitignore)"*
(`pi-tui src/autocomplete.ts:145-146`, spawn at `:191`, the suggestions
at `:756-782`) — and inserts the path (`pi-tui
src/autocomplete.ts:444-450`).

**What Wisp does.** The mention **resolves** — `expand_mentions` strips
the `@`, resolves the path under the project root, and inlines the
file. It refuses anything that escapes the project root
(`crates/cli/src/session.rs:10776-10778`), looks like secret
material (`:10779-10792`), is a directory (`:10795`) or is binary
(`:10799-10801`); it truncates a file over 32 KiB
(`:10802-10803`, `MAX_MENTION_FILE_BYTES` at `:10714`) and refuses the
turn when the inlined bytes would pass 64 KiB (`:10805-10809`,
`MAX_MENTION_TOTAL_BYTES` at `:10717`). The mention tokens themselves
come from `mention_tokens` (`:10868-10893`). That is stricter than
Pi's.

But there is **no picker**. The completer's token is the raw
whitespace-delimited word ending at the caret
(`crates/cli/src/complete.rs:496`), so the `@` is still attached
when `path_like` asks whether the token is a path
(`crates/cli/src/complete.rs:440-442`) and when `path_candidates`
splits it (`crates/cli/src/complete.rs:444-462`):

- `@src/ma` contains a `/`, so it *is* path-like — and then the
  directory it looks in is literally named `@src`, which does not
  exist, so it yields nothing.
- `@ma` has no `/` and no leading `.` or `~`, so it is not path-like
  at all, and the completer returns nothing.

**Typing `@` and a file name offers no candidates. Ever.**

**The fix.** Strip the `@` the way `mention_tokens` already does, and
offer the project's files for the remainder — a read-only directory walk
is enough; `fd` is not required.

**Cost.** Small-to-medium. The resolver, the mention expansion and the
candidate ranking all exist; the completer just never looks.

**The contract it breaks.** None — a completion candidate is a
proposal, and the mention's own guards still apply on submit.

**Proves it shipped.** A fixture types `@` plus a partial file name and
asserts the completion list offers the matching project file with its
path, and that the inserted text submits as a mention that inlines the
file.

**Landed.** The completer now reads the `@` the way the resolver does
— at the start of a word — and offers the project's files for the
remainder. The candidate carries its `@` back, so the inserted text is
a mention rather than a bare path, and the mention is what the resolver
inlines on submit. The `@` in an email address is not at a word
boundary, so it opens no picker: the picker is offered where a mention
is, and nowhere else. Covered by
`a_mention_offers_the_projects_files` and
`an_email_address_is_not_a_mention`, with a real-terminal gate
(`typing_a_mention_offers_the_projects_files`) that fails when the
picker is switched off.

The picker was then audited against the resolver and found to offer
names the resolver refuses: the first cut listed every directory
entry, so it recommended `.env`, `id_rsa`, `credentials`, binary
files, and even `@/etc/passwd` and `@../outside.txt`. Each of those
fails on submit — a secret-shaped basename is refused, a binary is
refused, and a path outside the root is refused as an escape — so the
picker was handing the operator a name the surface had just
recommended and then rejecting it. It now applies the resolver's own
rules before offering anything, and a directory pick walks into the
directory instead of submitting a name the resolver refuses as a
directory. Covered by
`the_mention_picker_offers_only_names_that_submit` (red when the
resolver rules are removed) and `a_directory_pick_walks_instead_of_submitting`.

Auditing that fix against the resolver found a worse defect underneath
it: both paths refused directories and then *opened* everything else,
and opening a FIFO blocks in the kernel until a writer appears. A
project holding a named pipe froze the keystroke that typed `@` — no
menu, no error, no timeout — and `@pipe` submitted directly hung the
turn the same way (observed as `wait_for_partner` in
`/proc/<pid>/wchan`). The shape check is now positive in both places:
a regular file is the only thing that can be read, and anything else
refuses by name. Covered by
`the_mention_picker_never_opens_a_named_pipe` and
`mention_refuses_a_named_pipe_instead_of_blocking_on_it`; without
either guard the test hangs and the gate deadline is what fails it.

---

### G8. No session branch

**What Pi does.** The session is an **append-only tree**: every entry
carries a `parentId` and the file is never rewritten
(`src/core/session-manager.ts:57-62`, `:1515-1522`, `:1187`), branching
moves the leaf pointer (`:1579-1583`). From that: `/tree` opens a
navigator over the entries
(`src/modes/interactive/interactive-mode.ts:3240-3241`, `:5532-5560`),
`/fork` starts a new session file from a chosen earlier user message
(`:3230-3231`, `:5473-5509`), `/clone` duplicates the active branch
(`:3235-3237`, `:5511-5530`), and navigating to another branch
**summarises the abandoned one** with the model
(`src/core/agent-session.ts:4024-4027`, `:4055-4059`, `:4120`).

**What Wisp does.** Wisp's journal is linear and durable. `/checkpoint`
and `/restore` take named snapshots of it
(`crates/cli/src/command_registry.rs`), which is a different
thing: a snapshot restores, a branch continues from. `/clone` is still
absent, and the words "fork" and "branch" in
`crates/cli/src/session.rs` are about process forks and the git
branch, not the session.

**The fix.** A branch is a journal boundary. The journal is
append-only already, so a branch is a parent pointer on the turn
markers plus a leaf the operator can move — and the abandoned branch
needs a summary, exactly as Pi's does.

**Landed.** The **journal half** has shipped. A turn marker now
carries its parent: the payload is
`turn=<N> outcome=<o> parent=<p>`, where `<p>` is the journal
sequence of the marker the turn descends from (`root` for a turn that
descends from nothing). The parent pointer is what makes the turns a
tree, and the tree is read out of the journal — there is no second
tree file to keep in step.

`/tree` prints the turns with their outcomes, the turn each descends
from, and two marks: `current` for the turn the session continues on,
`abandoned` for a turn that is not on that path. `/fork <turn>` moves
the session's tip: the next turn descends from the named turn, and
**nothing is rewritten** — the path the session leaves keeps its own
turns in the journal, so the original path is still reachable and the
tree can describe both branches. Forking back abandons what came
after; forking *into* an abandoned branch resumes it. The branch that
is left is **summarised** (`eve/loop-abandoned-v0`): the summary names
the turns it covers and what was asked on them and what came back,
and it rides the next turn's provider context, so the model knows what
the session walked away from. The summary is a ledger of the journal's
own facts, not a model-written narrative — that half is still to come.
(`docs/design/session-branch-v0.md`.)

**Cost.** Large. This is the deepest structural gap in the list.

**The contract it breaks.** None, and it is the one gap that could
*strengthen* a contract: a branch is more honest than a snapshot,
because it keeps the abandoned path rather than replacing it.

**Proves it shipped.** A fixture forks from a mid-session turn, makes a
different turn, and asserts the original path is still reachable, that
the fork's summary names what the abandoned branch was doing, and that
`/tree` shows both. *(Landed: `a_fork_leaves_the_branch_it_left_summarised`,
`crates/cli/src/session.rs`.)*

**What remains.** The summary is a ledger; Pi's is written by the
model, and a model-written summary of the abandoned branch is the next
piece. `/clone` — Pi's duplicate of the active branch — is also still
absent.

---

### G9. No transcript search

**What Pi does.** `ctrl+shift+f` opens *"Find in transcript"* — a
literal/regex search over the rendered transcript lines, with
next/previous/close (`pi-tui src/alt-screen-search.ts:197-201`,
`src/tui-alt-screen.ts:741-757`, binding `pi-tui
src/keybindings.ts:192-195`). The alt-screen is the **default**
renderer (`src/core/settings-defaults.ts:62`), so this is the ordinary
way an operator searches a conversation.

**What Wisp does.** Nothing. There is no search function in
`crates/cli/src` or `crates/tuilib/src`; the transcript is drawn
from a ring the session keeps, and nothing scans it.

**The fix.** A search over the transcript's own lines, opened by a
chord, with next/previous.

**Cost.** Medium.

**The contract it breaks.** None.

**Proves it shipped.** A fixture searches for a phrase that appears
twice in a long session and asserts both hits are reachable and the
match is highlighted.

---

### G10. No machine-readable event stream and no RPC

**What Pi does.** Three non-interactive surfaces over one core: print
mode, **JSON event mode** and **RPC** with **33 commands**
(`src/main.ts:112-123` resolves the mode; `src/modes/rpc/rpc-types.ts:20-74`
declares the 33; `src/modes/rpc/rpc-mode.ts:394-680` dispatches them).
The RPC set includes `steer`, `follow_up`, `clear_queue`,
`export_html`, `fork`, `clone`, `get_tree` and `get_entries`
(`docs/rpc-commands.md`). The docs and the code agree on 33 exactly.

**What Wisp does.** `wisp exec` and `wisp queue run` print text. There is
no JSON event mode, no RPC surface, and no flag that would select one.
The only RPC in the tree is the **plugin** protocol
(`crates/cli/src/main.rs:456`) — that is Wisp speaking to its own
plugins, not an operator-facing surface. The `wisp-share` crate's
signed catalogs are a peer-to-peer file format, not a protocol.

**Landed, first slice.** The queue's event stream ships:
`wisp queue run --events <path>` writes one JSON object per record, one
line each, as the run journals it (`-` is stdout; the human report
moves to stderr so a pipe into `jq` sees NDJSON and nothing else). The
sink fires after the commit, so the stream is a view of the journal and
never a second truth; a refused run writes no stream at all. The
contract is in `docs/design/headless-queue-run-v0.md` ("The event
stream").

The **second slice** is the session's own journal: `wisp events --dir
<session-root>` projects it as NDJSON with a `sequence` per event,
pages the bounded replay, and takes `--after <sequence>` as the
resync point. It is the catch-up half — it reads and creates nothing,
and a supervisor polls it.

The **live half** ships too: `wisp events --follow` keeps reading and
prints what the journal gains, so a supervisor watches a session as it
runs. It tails the **journal**, not the spine: the spine is in-process,
so a separate `wisp events` cannot join it, and the journal file is the
only channel across the process boundary — and the truthful one, since
the follower prints the durable record and never a frame the writer
has not committed. Four rules make it a follower rather than a poll
loop: a **torn head is not a failure** (the writer's tail may still be
moving, so the follower waits for the repair); **nothing new means no
read** (the journal's *shape* — each segment's length and mtime — is
compared before every read, so an idle session costs a listing and a
stat per segment instead of a replay of its whole history, which is what
makes watching a hundred sessions affordable); a **root that has not
started yet is waited for**, the way `tail -f` waits for a file to
appear; and the **interrupt is the stop condition**, because the
stream has no "session ended" kind.

The **write side** ships now too: `wisp steer --dir <session-root>
--session <id> <message>` sends a message into a session that is
already running, which is the operator-facing half of Pi's RPC `steer`
and `follow_up` commands without a new protocol. The channel is an
**addressed, append-only inbox** in the session root (`<root>/steer.inbox`),
and the running session reads it while the turn runs: a message that
arrives mid-turn rides the follow-up chain's next model request, so the
model sees it while the turn is still working. The rules are the
inbox's own: an append is one whole line (two supervisors writing at
once produce two whole messages), a torn tail is not a message, and
**the journal is the receipt** — the delivery is recorded as a note
carrying the message's token, so a session that restarts does not
deliver the same message twice and a message it never delivered is
still owed. The inbox is core-managed: the quota ledger gives it a
category of its own, because a swept inbox is a lost instruction. The
contract is in `docs/design/steer-inbox-v0.md`.

What is left of G10 is then a **protocol**: Pi's 33-command JSON-lines RPC
over a session's stdin. The plugin protocol's own surface is unchanged, and
Wisp's answer is a file in the session root — offline, local, readable with
`cat`, with no wire format to keep in step with anything.

The **drive** half ships now too: `wisp cmd --dir <session-root> --session
<id> <command>` sends a *command* into a session that is already running.
The steer channel carries **prompts** and this one carries **commands**,
and they are separate files under separate schemas on purpose — a prompt
is data the model reads, a command is control the session executes, and
one must not be able to smuggle the other. A command is the session's own
command language, resolved through the registry and dispatched through the
same handler a typed line goes through; a command that needs a human (the
registry's approval seam) or that cannot be taken back (the registry's
destructive marker) is **refused by name**, because there is nobody at the
other end of the inbox to answer the question or undo it. The journal is
the receipt: every command leaves a note with its token and its outcome,
so a session that restarts does not run the same command twice. Commands
run **between turns** — on the fullscreen surface's idle tick, and at the
start of the next turn in any surface — and not while a turn is in flight,
because a turn owns the session's live state. The contract is in
`docs/design/command-inbox-v0.md`.

**The fix.** A JSON event stream over the same events the session
already produces, and then RPC on top of it. The journal is already the
durable record of every turn, so the events exist — they are simply
not published.

**Cost.** Medium-large, and it is the most enabling gap in the list:
it is what makes the others scriptable.

**The contract it breaks.** None — the line surface's *piped bytes*
are a contract (`docs/design/plain-cli-v0.md`), so the JSON mode must
be a separate surface, never a mode of the piped one.

**Proves it shipped.** A fixture runs a headless turn with the JSON
mode and asserts one event per stage — turn start, message, tool call,
tool result, turn end — with the same facts the journal holds.

---

### G11. No images

**What Pi does.** `ctrl+v` reads an image from the clipboard, writes it
to a temp file and inserts that path
(`src/modes/interactive/interactive-mode.ts:3109-3149`, binding
`src/core/keybindings.ts:75-78`); the terminal renders images inline
(`docs/settings.md:136-140`).

**What Wisp does.** Nothing. There is no image, PNG or clipboard-image
handling in `crates/cli/src` or `crates/tuilib/src`.

**The fix.** Attach an image to a turn — paste or `@file` — and let the
provider receive it as an image part.

**Cost.** Medium, and it needs a provider-side image shape that not
every provider has.

**The contract it breaks.** None, but a pasted image must be stored
under the session root with the journal's own atomic-write rules (temp
+ `rename`), never as a temp file that outlives the session.

**Proves it shipped.** A fixture attaches an image, asserts the
provider receives it as an image part, and asserts the stored file is
inside the session root and is gone when the session is removed.

---

### G12. No thinking levels

**What Pi does.** Seven levels — `off`, `minimal`, `low`, `medium`,
`high`, `xhigh`, `max` — default `medium`
(`src/core/defaults.ts:3-12`), cycled with `shift+tab`
(`src/core/keybindings.ts:33-36`,
`src/modes/interactive/interactive-mode.ts:4496`), with per-level token
budgets and per-model support.

**What Wisp does.** Nothing. There is no thinking-level or
reasoning-effort setting anywhere in `crates/`; the audit's F9 already
noted this while scoping a different fix.

**Landed (2026-11-02, M1 of `cli-parity-tasklist.md`).** `/thinking
[level]` sets one of Pi's seven levels for the live model's turns
(a bare `/thinking` advances to the next), the level rides the next
request — an effort name on the OpenAI shape, a thinking budget on
Anthropic and Gemini — and the status line names it until it is off
again. A level the model does not take is refused with the reason
(a static family table, exact-id and prefix matched, is the
authority — Pi's per-model map has no Wisp-side source yet), a
contributed provider refuses every level but off (the frozen
provider protocol carries no thinking field), and a model switch
the level does not survive drops it with a notice. Wisp defaults to
off where Pi defaults to medium, so contracted bytes keep until
the operator opts in.

**The fix.** A thinking level on the model, cycled by a chord, with
the level visible in the status strip.

**Cost.** Medium, and it waits on a model capability — not every
provider offers one.

**The contract it breaks.** None.

**Proves it shipped.** A fixture cycles the level and asserts the
provider request carries it, that the strip names it, and that a model
without the capability is refused the level rather than sent it.

---

### G13. The external editor

**What Pi does.** `ctrl+g` writes the draft to `prompt.md` in a temp
directory, stops the TUI, spawns `$VISUAL`/`$EDITOR` with the terminal
handed over, re-reads the file, and restarts
(`src/core/keybindings.ts:59-62`,
`src/modes/interactive/external-editor.ts:15-38`,
`src/modes/interactive/interactive-mode.ts:4565-4581`).

**What Wisp does.** `ctrl+g` is **reserved but not bound** — the
migration map reserves it for the external editor
(`crates/frontend/src/view.rs:91-93`), which is why `ctrl+t` was
chosen for the results chord instead (`view.rs:71-79`).

**The fix.** Bind `ctrl+g`: write the draft out, hand over the
terminal, read it back.

**Cost.** Small-to-medium, and the repo already has the design target
(T16 in `archive/tui/retirement-20261029/docs/design/pi-terminal-parity.md`).

**The contract it breaks.** None, provided the surface restores the
terminal exactly — and a failed editor must leave the draft untouched.

**Proves it shipped.** A fixture points the editor at a script that
rewrites the file, asserts the changed text returns to the draft, and
a second fixture points it at a failing script and asserts the draft
survives.

---

### G14. Export is JSONL only

**What Pi does.** `/export` writes a **self-contained HTML** file —
bundled template, CSS and highlighter
(`src/core/export-html/index.ts:238-282`) — or the raw JSONL when the
path ends in `.jsonl`
(`src/modes/interactive/interactive-mode.ts:6493-6509`).

**What Wisp does.** `/export` writes the journal as JSONL, atomically
(temp + rename) — which is the *better* half of Pi's pair, because it
is Wisp's own record rather than a rendering of it. There is no HTML:
`export_html` and `to_html` appear nowhere in `crates/`.

**The fix.** An HTML export that renders the journal — the same
rendering the terminal surface draws, in a page.

**Cost.** Small-to-medium, and it is mostly a renderer over facts the
export already carries.

**The contract it breaks.** None.

**Proves it shipped.** A fixture exports a session to HTML and asserts
the file is self-contained — no external stylesheet, no script — and
carries the turns, the tool calls and the approvals.

---

### G15. No settings surface

**What Pi does.** `/settings` opens a settings selector over the same
values the CLI flags set, with submenus for stepped and simple choices
(`src/modes/interactive/interactive-mode.ts:4878-4900`,
`src/modes/interactive/components/settings-selector.ts:468`, and
`settings-submenu.ts:31`/`:178`).

**What Wisp does.** The settings exist and are scattered: `styles.toml`,
`themes/`, `trust`, `credentials.env`, `history.txt` and the
`catalog-*.json` files all live in `~/.config/wisp/`, and three separate
commands — `/styles`, `/policy`, `/trust` — each edit one of them.
There is no `/settings` and no way to see the lot in one place.

**The fix.** A `/settings` surface that shows the effective settings
and lets the operator change the ones that are safe to change from a
session.

**Cost.** Medium.

**The contract it breaks.** None — but it must not become a way to
*write* anything a trust decision covers. `/policy` and `/trust` carry
their own trust markers, and a settings surface must not launder them.

**Proves it shipped.** A fixture asserts `/settings` shows the active
theme, the approval policy and the project trust, and that changing
the theme through it writes the same file `/styles` writes.

---

### G16. A new provider is a code change

**What Pi does.** An extension can register a provider at runtime —
`pi.registerProvider(name, config)`
(`src/core/extensions/types.ts:1858-1859`, implemented
`src/core/extensions/loader.ts:459-467`; the bundled llama extension
uses it, `src/extensions/llama/index.ts:44`). It can also register a
**virtual model** that routes each request to a physical model
(`src/core/extensions/types.ts:1911`, `docs/virtual-models.md:3-45`).

**What Wisp does.** `known_providers()` is a static list
(`crates/provider/src/shapes.rs:121`). A custom **OpenAI-compatible**
endpoint is already a login argument — `wisp login <provider>
[base-url]` — but a provider that needs its own request shape is a
change to `crates/provider`. The roadmap already wants this to be
a config change rather than a migration (EVE-54).

(**Landed 2026-11-02, M3:** the open catalog below closed — a
provider contribution may declare a static `models` array in its
manifest ABI block, read by `wisp models`, the model picker, and
`/model` validation without spawning the plugin; absent still
means the model id is the plugin's business.)

**The wire now carries the request.** A provider plugin is handed what
the model is asked — the model, the turns, the tools — and writes it
in **its own shape**, on its own wire: `provider/request` is a new
method on the provider protocol, the body is exact-keys and flat (each
value base64, so a plugin reads a request without a JSON library), and
the reply is `{"accepted":1}` or `{"accepted":0}`
(`docs/design/provider-subprocess-v0.md`). That is the seam the
request shape needed: the shape now travels with the plugin instead of
with a release, and no change to `crates/provider` was needed to
prove it.

**And the session drives it.** The turn path no longer knows about
adapters: it asks a `TurnSource` for a stream
(`crates/cli/src/turn.rs`), and an endpoint pushes while a
contributed provider is pulled — one polled event at a time
(`crates/cli/src/plugin_provider.rs`). The request crosses as the
neutral request; the plugin renders it; the plugin's whole tool call
crosses as one delta; an idle plugin is a heartbeat, so the operator's
stop key is never held behind it; a refusal is a refusal, not a
transport fault. The operator picks a contributed provider by name —
`/model <provider> <id>` — with no credential, because a contributed
provider is not an endpoint. The compaction summary follows the same
rule: it is written by the model that reads it back.

**The fix.** A provider contribution that a local plugin can supply,
so the request shape travels with the plugin rather than with a
release.

**What is still open.** A contributed provider has no **catalog**: the
model id is the plugin's business, so the endpoint paths (`wisp models`,
the model picker) describe endpoints only. The provider *protocol* is
frozen, so a plugin that wants a request shape the neutral request
cannot express (a multimodal turn, say) needs a post-v0 conversation.

**Cost.** Large — this is the roadmap's EVE-54, not a terminal-surface
task.

**The contract it breaks.** None, and the plugin ABI is the right
seam: the conformance rig already checks a contributed catalog. The
new method is additive, and an old plugin answers `-32601`, which the
driver reports as a refusal rather than a failure
(`docs/design/plugin-abi-stability-v0.md`).

**Proves it shipped.** A fixture contributes a provider with its own
request shape through the plugin path and asserts the request it puts
on the wire is that provider's shape — without a change to
`crates/provider`. That is
`a_contributed_provider_writes_the_request_in_its_own_shape`: the
host hands over a request, and the fixture writes it as `fixture-v1`
— with `turns` where the host has `messages` — and puts it on the
endpoint it was given; the test reads the bytes off that socket. Plus
`a_refused_request_is_refused_not_swallowed`: a provider that will not
take the request says so, and the caller learns before the turn
starts.

---

### G17. The context gauge does not colour as the context fills

**What Pi does.** The footer shows `used%/window` and the gauge turns
**red above 90%** and **yellow above 70%**
(`src/modes/interactive/components/footer.ts:198-212`). The footer also
carries four token counters — `↑input`, `↓output`, `R`cache-read,
`W`cache-write — a cache-hit-rate chip and a dollar cost
(`src/modes/interactive/components/footer.ts:181-196`).

**What Wisp does.** The gauge exists and is in Pi's shape: a percentage
of one decimal against the window
(`crates/frontend/src/view.rs`, `StripState::gauge`), and the
counters are there too. But the whole strip is painted with **one**
role — `status_strip` (`crates/tuilib/src/render.rs:1276`) — so the
gauge cannot change colour at a threshold.

The cache counters are a step further down, and the reason is not the
surface: **the numbers do not exist.** Wisp's `Usage` carries three
fields — `prompt_tokens`, `completion_tokens`, `total_tokens` — and no
cache field at all (`crates/provider/src/provider.rs:171-178`). The
Anthropic path reads `cache_creation_input_tokens` and
`cache_read_input_tokens` off the wire and **folds both into the prompt
count** (`crates/provider/src/shapes.rs:388-408`), so a cache read
is reported as if it were fresh prompt input. Pi's footer carries all
four counters plus a cache-hit-rate chip
(`src/modes/interactive/components/footer.ts:181-186`); Wisp can carry
none of them until the provider layer keeps the numbers apart.

**The fix.** A role for the gauge's threshold states, so the strip can
warn; and the cache counters, which means keeping the cache tokens
apart in `Usage` first.

**Cost.** Tiny for the colour; small for the counters, and the counter
half starts in the provider layer rather than in the terminal.

**The contract it breaks.** None. A new role is a new key in the theme
file, and the shipped themes carry one. Splitting the cache tokens out
of `prompt_tokens` changes what `↑` means, so it changes a number the
operator may already have read — that is a change to report, not a
silent one.

**Proves it shipped.** A fixture fills the context past 70% and past
90% and asserts the gauge's style changes at each threshold — and that
the monochrome theme still reads, because a threshold must never be
the only signal. A second fixture feeds a provider usage payload with
cache tokens and asserts the strip reports the cache read separately
from the prompt input.

---

## One local defect this pass found

Measuring Wisp against Pi turned up a bug that has nothing to do with
Pi: **`wisp chat --help` prints nothing and leaves a `--help` directory
in the working tree.**

The cause is in the argv plumbing. `resolve_argv` recognises `--help`
and `-h` only as the *first* token — that is how the global `wisp
--help` works (`crates/cli/src/command_registry.rs:437-444`). After
a command name, `--help` is just another positional, and `wisp chat`
takes its first positional as the **session root**
(`crates/cli/src/main.rs:122-128`). So the flag becomes a
directory name, the session scaffolding is written inside it, the loop
runs with no terminal and exits, and the operator is left with an
unexplained `--help` directory holding `goals/`, `segments/` and two
lock files.

Every argv command that takes a path positional has the same shape.
The fix belongs to the argv contract rather than to one command — a
leading dash in a path position is a flag, not a path — so it is
queued on its own (`queueOrder` 34) rather than folded into a
parity gap.

---

## Not gaps — divergent by policy, or already ahead

These are differences, not deficits. They are listed so nobody
"fixes" them by accident.

- **Hosted sharing.** Pi's `/share` uploads a secret GitHub gist
  (`src/modes/interactive/interactive-mode.ts` — the `/share` handler).
  Wisp ships signed local tool catalogs (`wisp-share`, `wisp share
  export|import|verify`) and no network distribution, ever
  (`AGENTS.md`).
- **A package manager.** Pi installs npm and git packages
  (`docs/packages.md`). Wisp has no registry, by policy.
- **MCP.** Pi 1.4.0 ships MCP as a bundled, replaceable built-in
  extension (`src/extensions/index.ts:13`,
  `src/extensions/mcp/index.ts:1260`), configured from
  `~/.pi/agent/mcp.json` and a trusted `.pi/mcp.json`
  (`docs/mcp.md:32`). Wisp has `wisp-mcp` and `/mcp` in core — **parity,
  not a gap**, and the "Pi has no MCP" line in the September record is
  retracted below.
- **Plan mode, sub-agents, to-dos, permission popups.** Pi omits all
  four; Wisp has the bounded fan-out (`wisp-fanout`), the goal ledger
  (`wisp-goals`), the approval prompt and the policy.
- **Hooks.** Wisp's `wisp-hooks` and `wisp-tasks` exist but the shipped
  binary does not dispatch them yet (roadmap EVE-65). A real gap, but
  an internal one, not a gap against Pi.
- **The approval prompt.** Ahead, as the audit found: Pi does not ask
  before a tool call.

## Not a gap against Pi — a gap against the field

**Shell completion script — shipped.** The argv spec was lifted out
of the hand-rolled parser into `crates/cli/src/argv_spec.rs`, and
`wisp completion <bash|zsh|fish>` generates the scripts from it (no
clap, no `clap_complete` — the spec is the registry's own). Since
2026-11-14 the session form `/completion <shell>` emits the same
script into the transcript, so the fullscreen surface reaches the
generator too. Codex (`codex completion zsh`) and Goose
(`goose completion bash`) ship the same capability; Pi does not.
This was the cheapest visible win in the field comparison, and it is
now closed.

## Record corrections

The comparison's rule: *"Where a row here and that record disagree,
the code decides and the record is corrected"* — so the corrections are
listed here rather than folded into the findings.

1. **Pi has MCP in 1.4.0.** `docs/research/cli-capability-comparison.md`
   lists Pi's MCP as "yes" and the audit's baseline reading of the
   older install says Pi deliberately omits it. Both are right about
   different installs. Against **1.4.0**, MCP ships as a bundled
   built-in extension (`src/extensions/index.ts:13`). The
   "intentionally does not include" sentence exists in **neither** the
   1.4.0 `docs/usage.md` nor anywhere in the 1.4.0 `docs/` tree.
2. **The rebindable-action count is 90, not 72.** The older reading
   counted 72 actions; 1.4.0 registers 47 `tui.*` and 43 `app.*`
   (`pi-tui src/keybindings.ts:71-210`,
   `src/core/keybindings.ts:25-171`). The gap G2 is therefore **wider**
   than the September record said, not narrower.
3. **The slash-command count has three answers.** 24 in code, 25
   documented (the extra is `/llama`, from the bundled extension), 27
   handled by the interactive mode if the three undocumented commands
   count. Any doc that says "Pi has N slash commands" must say which.
4. **`docs/research/cli-capability-comparison.md`'s compaction row does
   not exist.** That document compares the field and never mentions
   compaction; G5 is a gap the September pass did not see at all, and
   it is the one that can lose a session's meaning.
5. **The roadmap's Pi picture is a September picture.** It calls Pi
   "the orchestration bar" for subagents, skills, hooks and
   checkpoints — the harness-level comparison. 1.4.0 is materially
   larger on the *terminal* side (transcript search, 90 actions, MCP,
   four bundled extensions, virtual models, containerization), which is
   where this document sits.

## What the queue holds now

The nine frame findings from the TUI audit keep their place
(`queueOrder` 8–16). This document's seventeen gaps take
`queueOrder` 17–37 **in the scale ranking above**, not the ergonomic
one — so the queue's head is still the audit's F6, and the capability
work behind it now starts with the event stream, the worker's own
memory, and the fleet table. Three items the conversations added
(`N1`–`N3`) sit inside that block, and the local defect takes 37.

Every item carries a contract of the same shape the audit's items do:
an objective that says what the surface should do, and a verification
contract that says what proves it.

And the tasklist polices itself: `crates/cli/tests/pi_gap_claims.rs`
reads this document's own numbers — the registry's size, the three
surface counts and the names of the argv-only commands — and checks
them against the registry, so a command added and this document left
alone fails the suite rather than misleading an operator. The check
proves itself against a copy of the document carrying a number the
registry does not have.
