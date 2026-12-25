# The gap to the field — a tasklist

**Status:** 2026-11-16, against Wisp revision `fd46e183` (the
login-picker increment; the tree additionally carries the uncommitted
mention-picker pins — session tests and prose only, no product line
before `session.rs:29139` moves). The field is the four harnesses the
operator actually runs, at the versions installed on this machine:

| Harness | Version | Wisp last measured |
|---|---|---|
| Pi (`@earendil-works/pi-coding-agent`) | 1.5.2 | 1.4.0 (`pi-gap-tasklist.md`) |
| OpenCode | 2.3.0 | never fully (`cli-capability-comparison.md` left most cells `—`) |
| Claude Code | 2.1.322 | never fully (comparison cells only) |
| Codex CLI | 0.160.0 | never fully (comparison cells only) |

The question that opened this record is the operator's: *"we dont
have all hooked up that we have in pi code righ?"* — then the same
for OpenCode, Claude, and Codex. The answer is no, and this record
ranks what is missing the way the surface record did: by how often
an operator meets the gap, weighted by how cheap the fix is.

## Worktree status, 2026-11-27

The field comparison below records the original survey at `fd46e183`.
The current Wisp implementation and evidence are listed here.

| Gap | Current behavior and evidence |
|---|---|
| F1 · Word motion | Fullscreen word motion and caret-local editing pass the driver and real-terminal fixtures. [PTY suite](../../crates/cli/tests/pty_surface.rs) |
| F2 · Kills and undo | The fullscreen composer supports word and draft kills, a kill ring, yank, and undo. The editor PTY fixture also exercises undo on a multiline draft. [Fullscreen driver](../../crates/cli/src/tui.rs) |
| F3 · Keybindings | The config carries both `line.*` and `tui.*` actions. `/reload` refreshes the table and `/hotkeys` reports the resolved bindings. [Keybindings](../../crates/cli/src/keybindings.rs) |
| F4 · Images | A file attachment reaches the provider and lands as a replayable journal fact. Kitty displays PNG inline. xterm draws the fallback row. Fullscreen Ctrl+V stages clipboard PNG on Linux. [Terminal evidence](../audit-2026-11-26.md#implementation-progress) |
| F5 · Masked login | The fullscreen keyboard belongs to the masked prompt until submit or cancel. PTY tests check masking and cancellation. [PTY suite](../../crates/cli/tests/pty_surface.rs) |
| F6 · Named agents | Selecting a trusted project brief adds it to the input and records the agent in the turn marker. A configured allowlist limits tool offers and dispatch and is recorded alongside the turn. Completed fan-out workers can be reviewed in a fresh context. [Session fixtures](../../crates/cli/src/session.rs) |
| F7 · Headless controls | Strict admission reserves a bounded canonical Anthropic API-key route and records its tariff snapshot; other provider routes refuse before dispatch. `--stop-after-budget-usd` checks estimated spend between requests, and an NDJSON receipt carries the run's journal range. Outstanding paid or legacy strict reservations block capped runs on replay. [Exec fixtures](../../crates/cli/tests/exec.rs) · [Paid reservations](../design/paid-reservations-v0.md) |
| F8 · Commands | `/init`, `/redo` and `/doctor` run through the shared session registry. [Session fixtures](../../crates/cli/src/session.rs) |
| F9 · Project memory | Trusted sessions share bounded journaled facts with serialized updates and durable forget. [Memory store fixtures](../../crates/cli/src/memory.rs) |

## The method

- **Wisp's side is this tree at `fd46e183`.** Every "Wisp does X"
  cites a file and line a reader can open. Where the uncommitted
  mention-picker increment is the evidence, it says so.
- **The field's side is the installed binary, watched.** `--help`
  output, shipped docs and dist sources where they exist
  (Pi ships both), shell-observable behavior, and binary strings
  where nothing else answers. Claude and Codex are closed-source,
  so their claims are marked *observed on the installed binary* —
  a `--help` sentence or a strings hit, never a source line.
  OpenCode's TUI command names come from binary strings matched
  against its documented command pages; the count is "about
  twenty", not an exact registry read.
- **Deliberate non-gaps are named, not queued.** A hosted
  marketplace, network distribution, hosted sharing and cloud
  sessions, IDE extensions, and sandbox claims without a design
  stay out per the roadmap's standing non-goals. They appear in
  the verdict so the record is complete, and nowhere else.

## The verdict, by region

| Region | Where Wisp stands against the field |
|---|---|
| Commands | **Ahead on count, behind on names.** 69 registry entries cover nearly every field slash; `/agents`, `/init`, `/redo`, `/doctor`, `/review`, `/keymap` and `/rewind`-by-name have no Wisp spelling. |
| Keys | **Behind all four.** Pi names 90 rebindable actions, OpenCode remaps via `tui.json`, Claude has `/keybindings`, Codex `/keymap`. Wisp's table is 23 `line.*` actions; the fullscreen driver hardcodes every chord. |
| Composer | **Behind Pi and Claude.** Their editors move by word, kill to a ring, yank, undo, and mark pastes. Wisp's line editor does; the fullscreen draft moves one char at a time. |
| Images | **Behind all four.** The field pastes/attaches and displays; Wisp carries image parts to the provider with nothing drawn. |
| Login | **Behind all four.** In-app dialogs and OAuth flows; Wisp has shell key entry plus the new TUI picker, no masked TUI read. |
| Sessions | **Ahead on durability.** Everybody forks, clones and resumes; only Wisp replays and audits from an append-only journal. |
| Subagents | **Different shapes.** Named in-session agents (OpenCode, Claude, Codex) vs Wisp's fan-out, queue and fleet. Wisp alone runs bounded fleets with telemetry. |
| Headless | **Rough parity, thinner controls.** Everybody has the one-shot and the stream; Wisp lacks spend caps and structured output. |
| Approvals | **Behind on granularity.** Exact-name allow/ask/deny vs argument patterns (Claude) and sandbox modes (Codex). |
| Sandboxing | **Behind, honestly.** Real sandboxes ship in Claude and Codex; Wisp claims none and designs none yet. |
| Providers | **Behind on breadth.** 651 models (OpenCode) and OAuth-covered vendors (Pi) vs 22 named providers plus contributed shapes. |
| LSP | **Behind OpenCode and Claude.** Wisp's item is still backlog (EVE-86). |
| Memory | **Behind on persistence.** Branch summaries are session-local; Claude and Codex keep cross-session memory. |
| Sharing/cloud | **Absent by policy.** Hosted links, cloud sessions, IDE apps — the offline-first thesis. Not queued. |

## The ranked gaps

### F1 — The fullscreen draft moves one character at a time

**What the operator meets:** every line they type. `Alt+Left`
should cross a word; it moves one character. `Alt+B` should do
the same; it types `b`.

**Evidence:** the driver's key map is total and modifier-blind on
these arms (`crates/cli/src/tui.rs:67-117`): `KeyCode::Left`
maps to `InputKey::Left` with no modifier guard, so `Alt+Left`
is one char left; `KeyCode::Char(b)` with Alt falls into the
`if !control` arm, so `Alt+B` inserts `b`. `Ctrl+Left/Right`,
`Alt+F`, `Ctrl+W/U/K/Y` match nothing and hit `_ => None` — the
key is dropped. The view moves the caret one char per press
(`crates/frontend/src/view.rs:2743-2747`). The line editor
already owns the semantics this needs — `word_start` /
`word_end`, `move_word_back` / `move_word_forward`
(`crates/cli/src/plain.rs:793-828`) — and Pi's set is the
reference: `alt+left`, `ctrl+left`, `alt+b`, `alt+right`,
`ctrl+right`, `alt+f` (G1's citations stand).

**Fix:** word-wise motion on the fullscreen draft, following the
S5/S6 precedent (hardcoded chords, named later by F3):
`Alt+Left/Right`, `Ctrl+Left/Right` and `Alt+B/F` cross words
with the line editor's word rule; the `Char` arm stops swallowing
`Alt+letter`. Insert and backspace honor the caret as part of
the same increment — `insert_char` appends and `backspace` pops
from the end today (`view.rs:2468`, `:2624`), so a moved caret
without them is a lie the next keystroke exposes.

**Cost:** small-to-medium. Two view motions, caret-honoring
insert and backspace, six driver arms, and the `Alt+letter`
guard. No widget, no protocol.

**Proof it ships:** a session test types a three-word draft and
asserts `Alt+Left` crosses one word, `Alt+F` crosses one forward,
and `Alt+B` moves rather than inserts; typing after a move
inserts at the caret and backspace deletes before it; a driver
test pins the chord mapping including the `Alt+letter` guard.

**Pins repaired, not deleted:** the T05 navigation table's
newline case (`every_contract_key_maps_to_a_view_action_and_a_
redraw_answer`, `wisp-frontend/tests/palette.rs`) asserted the
old append — after `Left, Shift+Enter`, the typed `X` landed at
the draft's end. Its intent (the break lands where the caret
was, and the rest is typed after the break) now holds
literally: the `X` lands right after the break. The expectation
moved from `ru\nnX` to `ru\nXn`, and the intent sentence gained
the F1 clause. A pasted-line perf guard rides with the fix:
append-path insert/backspace do no rebuild, after the first
cut turned the 260 KiB budget test quadratic (718s, back to
4s).

**Shipped.** `WordLeft`/`WordRight` (`view.rs`), six driver
chords, caret-honoring insert/backspace with append-path fast
paths, and the `Alt+letter` guard. Covered by three session
tests and the driver chord test.

### F2 — The fullscreen draft has no kills, no ring, no undo

**What the operator meets:** every correction. `Ctrl+W` should
kill a word, `Ctrl+Y` bring it back, `Ctrl+-` undo the kill —
all dropped by the driver today (F1's `_ => None` arm).

**Evidence:** the line editor owns the full set — `kill_word_back`
/ `kill_word_forward`, a `kill_ring` with cap, `yank`
(`crates/cli/src/plain.rs:643`, `:834-917`), snapshot undo
beside them — and the fullscreen view owns none of it: no ring,
no yank, no undo stack in `crates/frontend/src/view.rs`.
Pi's reference is `ctrl+w` / `alt+backspace`, `alt+d`,
`ctrl+u`, `ctrl+k`, yank `ctrl+y` with `alt+y` pop, and snapshot
undo on `ctrl+-` (G1's citations stand). Bracketed paste is
explicitly *not* this item: a paste inserts as typed with no
marker, which loses nothing — a marker is polish, and polish
without a misbehavior behind it does not queue.

**Fix:** the kill set on the fullscreen draft with the line
editor's semantics (consecutive kills accumulate, the ring is
capped, undo is a snapshot): `Ctrl+W`, `Alt+D`, `Ctrl+U`,
`Ctrl+K`, `Ctrl+Y`, `Alt+Y`, `Ctrl+-`. Hardcoded chords per the
S-precedent; F3 names them.

**Cost:** medium. Composer state in the view, seven driver arms.

**Proof it ships:** a drive-by fixture — `Alt+Left` crosses a
word, `Ctrl+W` kills it, `Ctrl+Y` brings it back, `Alt+Y`
brings back the one before that, `Ctrl+-` undoes the kill —
driven through the keystroke seam with the draft asserted after
every step (G1's proof shape, on this surface).

**Shipped.** Seven `InputKey` variants with the line editor's
ring/undo semantics verbatim (accumulating capped ring,
snapshot undo, `Ctrl+U`-kills-draft, newline-eating `Ctrl+K`),
seven driver chords, no-ops pinned. Covered by four session
tests and the driver chord test.

### F3 — The fullscreen key set is fixed

**What the operator meets:** any chord they want changed. Pi
reads `~/.pi/agent/keybindings.json` over 90 named actions (47
`tui.*` + 43 `app.*`, re-verified on the installed 1.5.2 dist);
Claude has `/keybindings` (observed on the installed 2.1.322
binary); Codex has `/keymap` (75 hits on the installed 0.160.0
binary); OpenCode remaps through `tui.json` (`keybind*` present
in the installed 2.3.0 binary).

**Evidence:** Wisp's table is 23 `line.*` actions with the file,
the disable convention, `/reload` and `/hotkeys`
(`crates/cli/src/keybindings.rs`, 607 lines; G2 "Shipped
(C4, line surface only)"). The fullscreen driver maps every
chord in match arms (`crates/cli/src/tui.rs:71-90`), so a
rebind is a recompile and `/hotkeys` prints no fullscreen map.

**Fix:** a `tui.*` named-action table over the chords that
exist — including F1's and F2's, which land here already named
in behavior and are renamed, not rebuilt — read from the same
`keybindings.json` with Pi's conventions (`[]` disables,
`/reload` re-reads, conflicts refuse loudly), and `/hotkeys`
printing the resolved map for both surfaces.

**Cost:** medium. A table, the dispatch that reads it, the
printable inventory. The line table is the template.

**Proof it ships:** a fixture writes a `keybindings.json` that
rebinds one fullscreen chord and disables another, then drives
the session and asserts the rebind took effect and the disabled
action does not fire; `/hotkeys` names the resolved key (G2's
proof shape, on this surface).

**Shipped.** One file, two namespaces: 27 `tui.*` actions
(the 27th, `tui.attach-image`, arrived with F4)
(`keybindings.rs`, `TuiAction`) resolve through the same
loader, with conflicts refusing per surface — a single flat
table cannot work, because both surfaces legitimately bind
Tab, arrows, and the kill chords, so cross-surface sharing is
allowed (one process runs one surface) and same-surface
collisions refuse. The driver consults the session's table on
every keypress, including mid-turn; structural keys (submit,
cancel, EOF, plus Esc) bypass it. Two unguarded-arm warts fell
out along the way: `Alt+Enter` is the newline's second
spelling now (it used to submit), matching the line surface,
and `Alt+Down` is dropped (it used to act as `Down`).
Covered by the rebind/disable driver fixture, the `/hotkeys`
reload fixture, the `tui.*` loader tests, and the repaired
hotkeys listing test (the retired-words list lost "composer"
and "scroll the transcript", which name fullscreen rows now).

### F4 — Images are carried, never drawn

**What the operator meets:** any vision turn. `@pic.png` reaches
the model, but the transcript shows no trace of the picture and
there is no paste or attach path — the spec's last planned
absence (`tui-return-v0.md`, "in this order").

**Evidence:** the engine half ships — `image_media_type`,
`ImageMention`, `store_attached_images`
(`crates/cli/src/session.rs:16305-16573`), refused for
text-only models, pinned by `an_image_mention_reaches_the_
provider_as_a_part_and_lands_under_the_root` and
`an_image_mention_to_a_text_only_model_refuses_with_nothing_
stored`. The renderer has no image code (verified by search over
`crates/tuilib/src/render.rs`), the driver names no paste, and
`/image` is generation (`/image <model> <prompt…>`,
`session.rs:11204`), not input. The field pastes (`ctrl+v`),
resizes, and draws inline (Kitty/Sixel-class protocols).

**Fix:** the image row through the provider input-limits path
(the spec's constraint, not a second image stack): an attached
image draws a bounded row in the transcript, and a paste/attach
chord feeds the existing mention machinery.

**Cost:** medium. A row, a chord, a size cap. The provider half
already exists.

**Proof it ships:** a fixture attaches a PNG and asserts the
request carries an image part, the journal records the
attachment under the size caps, and a real frame draws the
image row (G11's proof shape plus the draw).

**Shipped.** The attach path is the `@` picker, which lists
images under the resolver's image rules (in-root regular file,
not secret, within the per-image cap, FIFOs and escapes
refused), plus an `Alt+A` chord (`tui.attach-image`) that
inserts the mark. Two budget truths fell out: images used to
count against the 64 KiB *text* aggregate, which refused every
real picture, so they keep their own 8 MiB total beside the
per-image 8 MiB cap — and the journal fact references the
stored asset (`eve/image-attached-v0`), because the 1 MiB
envelope cap cannot hold bytes. Display is Kitty graphics with
a text fallback: the renderer sites placements over reserved
spacer rows (atomic blocks, scroll-counted like transcript
rows), the driver transmits once per id and reconciles per
frame, detection is off-unless-proven with an
`EVE_INLINE_IMAGES` override. Only PNG transmits — the wire
takes PNG bytes untouched and this tree ships no decoder, so
JPEG, GIF and WebP draw text rows. Covered by picker, budget,
dimension, fact-roundtrip, render, driver-escape and
attach-chord tests plus the attach/journal/replay end-to-end.

### F5 — The masked key prompt is still on the wrong surface

**What the operator meets:** first login. `/login` now opens
the provider picker (fd46e183: `open_provider_picker`,
`select_provider` at `session.rs:13107`, `:13175`), but key
entry stays in a shell — the increment deliberately kept it
there, because the TUI composer journals and recalls everything
typed into it.

**Evidence:** G3's decline text is gone, replaced by the picker;
the boundary comment stands (`session.rs:9905-9917`: the TUI
"never submits [the key] as a turn … everything typed into it
— masked stdin entry"). Pi opens an auth-type selector with an
in-app dialog, Claude `/login` and Codex `login` likewise keep
the operator where they are (all observed on the installed
binaries).

**Fix:** one masked read on the fullscreen surface, writing no
bytes to the transcript or the journal, and the `/login`
handler stops declining. The picker stays the front door; this
is the room behind it.

**Cost:** small-to-medium. The surface already owns a raw-mode
editor; it needs one masked read.

**Proof it ships:** G3's proof, unchanged — a fixture drives
`/login` on the fullscreen surface, types a key, and asserts
the key is stored, the draft is not echoed, and the transcript
carries no trace of it.

**Shipped.** `/login <provider>` opens a masked prompt that
reads the key into a secret buffer — never the composer, so no
journal, recall, completion, undo ring, or transcript line ever
sees a byte; the composer shows bullets, all other chords stay
dead, and the buffer drops on every exit path. Submit stores
and attaches at once (the shell round-trip and the pending
choice are gone); cancel wipes and keeps context; the
always-quit chords abort the read instead of leaving, like the
line login. A name with no endpoint on file and none built in
keeps the shell command, which alone takes a base URL.
Covered by the store-and-no-trace fixture (transcript,
journal bytes, history recall, and replay all asserted clean),
cancel, empty-key, unknown-endpoint, loop-closing, and
bullet-render tests; the two shell-message pins moved to the
new contract.

### F6 — No named agent in the session

**What the operator meets:** any turn they want run as someone
else. OpenCode selects agents in-session (`opencode debug agents`
lists `build` plus custom ones on the installed 2.3.0); Claude
takes `--agent` / `--agents` (observed on 2.1.322 `--help`);
Codex names `/agents` (observed on the 0.160.0 binary). Wisp
starts workers from briefs (`wisp fanout`, `wisp fleet run`) but
a turn in the session runs as nobody in particular.

**Evidence:** the registry names no `Agents` command (verified
by search — the `CommandId` list runs `Answer` to `Worktree`
with no `Agents`, `Init`, `Redo` or `Doctor`); the loadouts are
plugin profiles (`default`, `coding`), not worker identities.

**Fix:** a named worker the session can run a turn under —
selection by slash, identity carried into the journal. The
shape (a loadout with a brief, a fan-out of one) is the
implementer's design decision; the proof is not.

**Cost:** medium-large. Selection, identity, journaling.

**Proof it ships:** a fixture selects a named agent, runs a
turn, and asserts the turn's journal records ran under that
identity — and that an unknown name refuses before anything
runs.

**Shipped.** Agents are markdown briefs under
`.wisp-chat/agents/` (or `EVE_CHAT_AGENTS_DIR`), discovered like
the command contributions; `/agents` lists, selects, and clears
(the 70th registry entry, session surface). The selected
brief leads every request as the first system message with its
bytes priced out of history's room first, and the turn marker
carries an optional `agent=<name>` field — additive like the
parent pointer, so old journals read unselected and a malformed
annotation voids the field, never the turn. Selection is
session memory: resumed sessions reselect. No tool profile
travels with the name yet; that is a later item, not this one.
Covered by discovery/validation, marker roundtrip, brief-first
wire, unknown-refusal, clear, and room-accounting tests.

### F7 — The headless run has no spend cap and one output shape

**What the operator meets:** any unattended run. Claude's `-p`
takes `--max-budget-usd`, `--output-format json|stream-json`
and `--json-schema` (observed on 2.1.322 `--help`); OpenCode's
`run` takes `--format json` (observed on 2.3.0 `--help`).

**Evidence:** `wisp exec` prints one settled result and exits
with a failure status (`plain-cli-v0.md:108-111`); the NDJSON
stream is a separate command (`wisp events`), and no spend cap
exists anywhere in `wisp-cli` or `wisp-provider` (verified by
search). The ledger measures everything (`wisp usage`) but
restrains nothing.

**Fix:** a spend cap the headless run refuses past, and a
machine-readable output shape for `wisp exec` — the receipt, not
a second truth. This is also the scale-first item in this
queue: a hundred unattended workers want budgets.

**Cost:** medium. A cap check against the ledger, a `--format`
that reuses the event grammar.

**Proof it ships:** a fixture runs `exec` against a priced
mock past the cap and asserts the run stops with the spend
named; a second asserts `--format json` emits the receipt the
event grammar already defines.

**Implemented in the worktree.** `--max-budget-usd` covers explicit
demo turns and reserves only a bounded canonical Anthropic API-key
route with a recorded tariff snapshot; other provider routes refuse
before dispatch. `--stop-after-budget-usd` checks estimated spend
between requests. One request can exceed the threshold. Capped requests
use one attempt. `--format json` emits the run's bounded journal range
as NDJSON. [Wisp headless spend contract](../design/plain-cli-v0.md#headless-spend-controls) ·
[Paid reservations](../design/paid-reservations-v0.md)

### F8 — Small command gaps: `/init`, `/redo`, `/doctor`

**What the operator meets:** rarely, which is why this is one
item and not three. `/init` scaffolds a project's agent files
(Claude, Codex, OpenCode all name it — observed on all three
installed binaries); `/redo` re-runs the undone turn (Codex
names it); `/doctor` diagnoses the installation (Claude and
Codex both ship it as command and slash).

**Evidence:** none of the three names exists in Wisp's registry
(verified by search). `/undo` and `/restore` ship
(`session.rs:9881`, `:9868`); `/clone` duplicates the root;
starter templates exist but no command scaffolds them into a
project. Deliberately declined here, with reasons: `/bug`
(uploads to someone else's tracker — no Wisp equivalent should
phone home) and hosted `/share` (the non-goal).

**Fix:** three small session commands — `/init` writes the
starter set into the project (refusing before it overwrites),
`/redo` re-runs the turn `/undo` took back, `/doctor` reports
config, auth presence (never secrets), and runtime health.

**Cost:** small. Three handlers, three fixtures.

**Proof it ships:** a fixture runs each in a scratch project
and asserts the scaffolded files, the re-run turn, and the
health report — and that `/init` refuses on a non-empty
target rather than overwriting.

**Shipped.** `/init` writes the conventions stub plus an
example reviewer agent, `create_new` per file (existing files
kept byte-identical, every kept/written file named); `/redo`
restores from a capped view stack that splices the tail back
at its index with its results, cleared by any new user line;
`/doctor` reports version, roots, config validity, provider
names (never secrets), trust, policy, loadout, and selection —
all local, no network. Entries 71–73 (session surface).
Covered by scaffold/keep, redo/clear, and secrets-free health
fixtures.

### F9 — Memory ends at the session boundary

**What the operator meets:** the second session on one
project. Claude keeps memory (`/memory`, `file-history`,
observed on 2.1.322); Codex keeps `memories.sqlite` (observed
in `~/.codex/`). Wisp's branch summaries ride the next turn and
die with the session.

**Evidence:** no cross-session memory store exists in the tree
(verified by search); what persists across sessions is project
docs (read-only) and the journal itself, which no command
summarizes across sessions.

**Fix:** a project-scoped memory the session reads on open and
writes on close — facts, not transcripts — with an explicit
command to inspect and forget. Append-only underneath, like
everything durable here.

**Cost:** medium. A store, a read/write path, the inspect
command.

**Proof it ships:** a fixture writes a fact in one session,
opens a second on the same project, and asserts the fact is
offered; a forget command removes it and the removal persists.

**Implemented in the worktree.** `/remember` commits a fact immediately.
`/memory` refreshes the project log, and `/memory forget` commits a
tombstone. Tests cover independent sessions, interrupted records and
trust transitions. [Memory contract](../design/plain-cli-v0.md#project-memory-and-named-agents)

### F10 — No web search on any surface

**What the operator meets:** any question about the world
outside the project. Codex ships a `web_search` tool behind
`--search` (observed on 0.160.0 `--help`).

**Evidence:** Wisp's `Web` command is the retired workbench
(`command_registry.rs:1469-1473`, `[session-root] [--port]`),
and G4 records `/web` as retired. No fetch or search tool
exists in the default loadout.

**Fix:** an explicit, Ask-gated web-search command — fetched
on demand, quoted with provenance, never a background fetch.
The offline-first thesis constrains the default (off unless
asked), not the capability: the provider calls already leave
the machine.

**Cost:** small-to-medium, plus a policy decision this record
does not make: what may be fetched unattended, and what the
spend says about it.

**Proof it ships:** a fixture runs the command against a local
script server and asserts the quoted answer with its source —
and that a second run without approval asks rather than
fetching.

## Owned elsewhere (not queued)

- **OAuth and non-Bearer provider rows** (Azure, Bedrock,
  Vertex, subscription flows) — EVE-54's named follow-ups in
  the roadmap; each is its own credential design, not a row.
- **LSP/DAP tools** — EVE-86, backlog until designed with
  conformance.
- **Fresh-context review as a command** — the roadmap's Phase 3
  orchestration; the fan-out machinery it needs is built, the
  command is not.
- **Approval argument patterns** (`Bash(git *)`-style) and a
  real sandbox — need a design each; the YOLO posture doc owns
  the question.
- **Hosted surfaces, registries, cloud, IDE apps** — standing
  non-goals, recorded in the verdict and left there.

## Boundaries

- The journal remains the append-only audit substrate. F6's
  identity and F9's memory are facts in it, never rewrites.
- The line CLI's byte contract
  ([`plain-cli-v0.md`](../design/plain-cli-v0.md)) is unchanged.
- No protocol v0 changes, no new engines where machinery
  exists: F1/F2 wire the line editor's semantics, F3 the
  keybindings template, F4 the mention machinery.
- New pins are made true, never deleted; the return-contract
  gate stays green throughout.

## Queue mapping

| Item | Gap | One-line contract |
|---|---|---|
| 1 | this record | the doc exists, every Wisp claim cites a real file:line, gates green, no code changes |
| 2 | record hygiene | the comparison's input-experience rows and the pi-gap-queue statuses say what ships; pins re-run |
| 3 | F1 | the draft edits where the caret is: word motion, insert/backspace at caret |
| 4 | F2 | kills, kill ring and undo on the fullscreen draft |
| 5 | F3 | `tui.*` table, same file and conventions, both maps printed |
| 6 | F4 | the image row is drawn; paste/attach feeds the mention path |
| 7 | F5 | masked key entry on the fullscreen surface, nothing journaled |
| 8 | F6 | a named agent runs a turn; the journal says who |
| 9 | F7 | spend caps restrain, `--format` emits the receipt |
| 10 | F8 | `/init`, `/redo`, `/doctor` ship; `/bug` and hosted share stay declined |
| 11 | F9 | memory crosses sessions; forget persists |
| 12 | F10 | Ask-gated web search with quoted provenance |
