# Slash commands (EVE-56)

This file records the original EVE-56 navigation slice. Its fullscreen
palette and web/RPC interaction descriptions are historical design: the
web workbench stays retired, and the fullscreen surface was retired on
2026-10-29 and restored on 2026-11-12 (`docs/design/tui-return-v0.md`),
so a palette exists again in a later increment of that contract. Current
prompt behavior is specified in `docs/design/plain-cli-v0.md`; the typed
command registry remains the source of command names, surfaces, trust,
and destructive metadata.

Slash lines in the active line frontend dispatch to session commands;
anything else submits
a turn. Commands run through `handle_key`, the same function used by
headless and RPC input adapters (the retired workbench's web adapter
did too before `docs/design/web-retirement.md`). Tests type characters
plus Enter with a
no-op painter, while a separate pure-palette suite covers filtering,
wrapping, Escape, argument tails, exact-name precedence, and approval
priority.

## EVE-56 commands

- `/` alone lists help; interactive typing also opens the command
  palette. Unknown `/words` fail loudly in the error banner and journal
  nothing.
- `/model [provider] [id]` — no args: picker over every authed
  provider's cached catalog (current pair first, provider per row).
  With an id: switches the live provider's model for subsequent
  turns, session-only — a new session still offers the saved project
  default. With provider plus id: switches providers too (adapter
  rebuilt from stored credentials; still session-only). `/model save`
  records the live pair as the project default new sessions offer
  first; a startup default missing from the cached catalog falls back
  with a notice instead of applying silently.
  Against a non-empty cached catalog the id must be listed
  (refused otherwise, model unchanged); with no cached catalog any
  non-empty id is accepted as unverified. The switch journals a
  `switched model <from> -> <to>` turn of its own — `switched model
  <from> -> <provider>/<to>` across providers — shown back
  verbatim, so view and journal converge, and the next turn's
  provider call carries the new id — proven twice: the request
  body names it, and the usage record bills it (`wisp usage`
  shows it). Without a live provider it names `wisp login`.
- `/compact` — runs one compaction pass now (same mechanism as the
  per-turn pass) and reports summaries journaled, hook failures, or
  nothing-eligible. Chat configures a factual policy: a coverage
  ledger (event/byte counts), never model prose; original frames
  stay journaled.
- `/clear` — drops the model's conversation history in place: one
  `eve/session-clear-v0` marker is journaled and committed, and the
  next model request carries no earlier turns or compaction summaries.
  The session id, system prompt, tools, policy, goals, and the journal
  itself are unchanged; replay, `wisp events`, and `/export` still
  show everything.
- `/resume [id]` — bare form opens the project picker over saved
  sessions (current first, searchable by id or display name). Each row
  carries the session's display name, last recorded run outcome
  (`run open`, `awaiting input`, `run done`, or `run failed`), saved
  project folder and Git branch from `session.cache`, and activity age
  from the segment files. The outcome peeks the newest matching segment
  backwards without taking the lock or replaying whole histories, so
  long sessions and older sessions beyond the former picker replay
  budget still report their latest phase. With an id, jumps straight
  there, swapping the whole session
  onto the chosen root (a jump onto a locked session refuses and
  keeps the old session live). A jump to the live session rebuilds
  the view from the journaled transcript: assistant turns plus
  compaction summaries (turn markers skipped
  as bookkeeping, usage frames skipped as billing). Reports counts.
  User lines are journaled as user notes, and the notice reports
  how many were recovered on the rebuild.
- `/diff` — view-vs-journal divergence over assistant text in
  order: counts plus the first divergent excerpts (bounded).
  Converged after `/resume`; divergent after `/undo`. Both counts are
  named in the report, not just that a difference exists — a mismatch
  with no numbers says something is wrong without saying whether one
  line is missing or nine, which is the difference between a stale view
  and a broken journal (`a_length_mismatch_reports_both_sides_counts`).

  The excerpt bound and the two-report cap **are** checked
  (`a_diff_divergence_is_reported_through_the_excerpt_bound`,
  `a_diff_reports_at_most_two_divergences_then_elides`): the route is
  scripted turns plus a view-only `append_chunk` after each one, which
  diverges the view at equal counts where `/undo` would have produced
  a length mismatch instead.
- `/undo` — reverts the view to before the last user line.
  View-only by design: the journal is append-only truth, so the
  notice names `/resume` (restore) and `/diff` (show the gap).
- `/share export <file> --key <priv> [--days N] | import <file> |
  verify <file>` — export signs the shareable slice of the live
  catalog (loadout tools only — host shell/edit and connected MCP
  tools are session-local and never travel), import verifies an
  envelope against the local share-trust keys and stages it into
  the gated catalog, verify reports without staging. Staging
  changes the catalog, so import reopens the loop on the untouched
  journal; a refused import stages nothing. A staged peer tool with
  no local implementation is offered but refused by name at
execution — approval is not executability
  (`share_import_stages_verified_tools_and_refuses_the_rest`).
- `/mcp connect -- <binary> [args...] | list | disconnect <server>` —
  connect negotiates a stdio MCP server and stages its tools into
  the gated catalog (model-callable under the same approval policy),
  list names the staged `mcp/<server>/<tool>` entries, disconnect
  unstages. Staging changes the catalog, so connect and disconnect
  reopen the loop on the untouched journal; a refused connect
  changes nothing (`mcp_connect_call_and_disconnect_drive_fixture_mcp`,
  `mcp_connect_refuses_loudly`).
- `/copy` — hand the last assistant message to the copy seam
  (`corelib::copy_seam::copy_to_clipboard`). On a real terminal
  the seam returns an OSC 52 `c` payload; the CLI writes
  `ESC ] 5 2 ; c ; <base64> ST` to stdout so the terminal
  emulator copies the answer into the system clipboard. On a
  pipe (or any non-tty stdout) the seam returns the text with no
  escape, and the CLI pushes a `copy: returned (N bytes)` line
  to the transcript. The seam is the single point that decides
  whether to emit OSC 52; the library has no system-clipboard
  dependency, no `clipboard`/`arboard`/`x11-clipboard`/
  `wl-clipboard` import, and no transitive clipboard crate in
  `Cargo.lock`. The end-to-end pty proof lives in
  `crates/corelib/tests/copy_seam_pty.rs`.
- `/export [path]` — walk the journal and write it as JSONL
  via `corelib::export::export_session_jsonl`. The target may
  never be inside the session root. `quota::classify` refuses to
  open a session whose root holds a name it does not recognize
  (`Corrupt("foreign file in session root")"), and that refusal is
  the pinned design, while the budget is an admission rule and never
  a read rule — so an export that lands in the root is both
  unaccounted and fatal: the command succeeds and the next open
  fails, with no in-product repair. The target therefore resolves
  *outside* the root, and a path that canonicalizes into it is
  refused with the reason and the way out rather than silently
  relocated. With no argument the target defaults to
  `<session_root>.export.jsonl` — the root's own name in the root's
  parent directory, which is the project directory holding
  `.wisp-chat`, and named after the root so two sessions sharing a
  parent cannot collide on one bare name. An explicit path is
  resolved the way `/import` resolves its input: absolute operands
  verbatim, relative ones joined onto the root (which is always
  refused, there being no safe path under the root), with the
  parent canonicalized before the leaf is re-joined so a symlink
  planted as the output directory cannot smuggle a file in. The
  exporter
  refuses a second call to the same path
  (`ExportError::TargetExists`), writes to a sibling temp file
  with `create_new` (O_EXCL), and renames atomically on
  success; a panic-safe `TempGuard` removes the temp on every
  error path so no `.<name>.tmp.*` file is left behind — and
  because that sibling shares the target's parent, an interrupted
  export leaves no foreign name in the root either. The
  record count in the report equals the journal's
  (`count_records` is the canary). The exporter never
  re-encodes — each line is the journal's raw envelope bytes
  plus a newline — so a future re-import round-trips unknown
  fields. The library has no temp-file, swap, or staging
  dependency; the temp lives next to the target, in the
  process's own filesystem, and is removed by the guard on
  every exit path.
- `/report` — print a static report of the settled run: the header,
  the transcript, one row per settled call with its measured `Took`
  duration, and the spend. The renderer reads settled facts, never a
  clock (`crates/cli/src/report.rs`), and the output is plain
  text with no escape sequences, so it is safe on a pipe — the
  pretty print for the operator who never opens the fullscreen
  surface.
- `/reload` — re-read `styles.toml` and the project
  context docs loaded at startup and post one reporting
  line summarizing what changed. The session is inert: the
  work happens in the driver, which polls
  `take_driver_command` on the next loop turn; the session
  sets `driver_command = Some("reload")` and lets the
  driver do the rest. The driver composes a single
  `reload: …; project docs: …` line — the styles re-parse
  reports a `reloaded N role(s) from <path>` (or `keeping
  current styles` on a parse error, or `defaults kept` if
  the file is gone), the project docs re-read reports
  `no changes` or the comma-separated list of names that
  drifted. The driver also updates the live `Roles`, so
  the next frame repaints with the new role table; the
  test fixture locks the contract that the file is
  re-parsed and applied, not merely re-stated.
  - The help line states the limitation: subprocess ABI
    v0 provides no plugin hot reload. Tools and loadouts
    stay frozen for the lifetime of the session; a plugin
    that needs a fresh image has to be re-activated
    through the loadout channel, not a `/reload` shortcut.
    The `/reload` summary text is the single line the
    registry carries, and a regression in that line is
    the regression the test guards.
  - A read-only styles file is honoured: the parsing
    is the same `apply_styles_text` path the
    `styles reload` driver command uses, so the failure
    modes match (parse error → `keeping current styles`;
    missing file → `defaults kept`).
- `/hotkeys` — list the keyboard shortcuts currently
  bound, distinguishing terminal-owned (driver-only:
  `Ctrl+C`, `Ctrl+D`, and the topmost-overlay `Esc`
  close) from modal-owned (the session routes the key
  to whatever modal is on top: help, diff, palette, a
  pending tool approval, a pending import prompt). One
  line per bound key, in three sections: terminal-owned
  chords, surface keys, modal-owned bindings. When a
  modal is open, the surface section is replaced by a
  modal-specific listing and the modal's bindings are
  marked with `[OPEN]` or `[PENDING]` so the operator
  can read the listing and know which keys are live.
  The function is `pub fn hotkeys(&self) -> Vec<String>`
  on `ChatSession`, so a test fixture can assert the
  listing's shape without parsing free-form text.
- `/tree` — the session's turns as a tree. Every turn marker names
  the turn it descends from, so the turns of a session are a tree even
  though the journal is linear. One row per turn, oldest first: the
  turn's number, how it ended, the turn it descends from, and two
  marks — `current` for the turn the session continues on,
  `abandoned` for a turn that is not on that path. The view is
  bounded: the newest fifty rows, and the count of what was left out
  is said out loud. A truncated view that does not say it is truncated
  is a lie. (`docs/design/session-branch-v0.md`.)
- `/fork <turn>` — continue the session from an earlier turn. The
  session's tip moves to the named turn, so the next turn descends
  from it, and **nothing is rewritten**: the path the session leaves
  keeps its own turns in the journal, so the original path is still
  reachable and the tree can describe both branches. Forking back
  abandons what came after; forking *into* an abandoned branch
  resumes it. The branch that is left is summarised — the model
  writes the narrative, with the ledger underneath when it writes
  none — and the summary rides the next turn's provider context, so
  the model knows what the session walked away from. A turn number
  that is not a turn is refused by name.
  (`docs/design/session-branch-v0.md`.)
- `/clone <path>` — duplicate the session root into a fresh
  directory. Segments, goals, and assets travel; the supervisor
  channels, the lock, and the checkpoints stay behind; the target
  must not exist, and a failed clone removes its partial copy. The
  copy opens normally and continues from the shared tip.
  (`docs/design/session-branch-v0.md`.)
- `/import <path>` — read a JSONL file inside the session
  root and replace the visible transcript with its lines,
  but only after the operator confirms with `y`. Three
  contract clauses:
  - **Outside is rejected**. The session root and the
    candidate are both canonicalized; if the canonical
    target does not start with the canonical root, the
    command shows an `escapes the session root` banner and
    sets no state. The same `canonicalize + starts_with`
    pattern lives in `resolve_workspace_edit`; the import
    is the only call site that needs the foreign-file
    refusal in the slash surface.
  - **Replacement is gated by `y`**. The moment the path
    resolves, `pending_import` is set and the view shows
    the existing permission prompt shape (`y allow / n
    deny`). The keyboard routes `y`/`n` to the import
    answer before any overlay or composer. The file is not
    read into the view until `y`; an unrelated keypress
    leaves the prompt open.
  - **Cancel leaves the view untouched**. `n` clears the
    slot, clears `view.permission()`, and shows
    `cancelled import: …`; the transcript carries the
    banner and nothing else. The commit branch clears the
    transcript before pushing the imported lines so the
    operator sees exactly what landed, plus a
    `import: loaded N line(s) from <path>` report line.
    The path is read again from disk at commit time, so a
    swap between the prompt and the answer is a real race
    the user would observe; the canonicalize at resolve
    time is the only path guarantee.

## Boundaries

- The command metadata markers shown by `/help` are discoverability, not
  an alternate enforcement path; existing approval policy remains
  authoritative.

  Calling them discoverability is only coherent if every entry carries
  them, and that was asserted for exactly one command while roughly
  thirty are rendered. All of them are checked now
  (`every_listed_command_carries_its_discoverability_markers`): every
  listed command has a surface and trust marker, every marker block
  closes so a description cannot swallow it, and `destructive` appears
  on some commands and not others — which is what makes it a marker
  rather than decoration. The listing is a single multi-line string, so
  it is split before counting; a whole-string `contains` would pass on
  the first command and say nothing about the rest.
- Slash lines never submit turns and never journal text of their own.
- `/compact` summaries and `/clear` markers cover history for
  context selection; they do not delete or replace journaled frames.
- Journaling user lines (so `/resume` restores both sides) and
  mid-session model switching with catalog refresh are EVE-67 and
  EVE-60 scope respectively.

## The surfaces, decided

A command is either typed in a session or run at a shell, and the
registry says which (`surface`). Twenty-six of the eighty are
argv-only, and every one of them now carries a **recorded decision**:
why it cannot be typed in a session, and where the same thing lives.
The decisions are one table —
`ARGV_ONLY_DECISIONS` in `crates/cli/src/command_registry.rs` —
and the session's refusal *is* that decision, so an operator who
types `/queue` inside a session is told that a queue run drives
sessions headless with no human in the loop, and that `wisp queue
status` is where to look, rather than being told only that the
command is unavailable.

A fixture pins the table against the registry's own surface tags, in
both directions: a command promoted to the session surface without
losing its entry, and an entry left behind for a command that is no
longer argv-only, both fail the suite.

The decisions are not one kind of decision:

- **Category errors.** `/run`, `/worker`, `/exec`, `/queue`,
  `/fleet`, `/events`, `/steer`, `/cmd`, `/worktree`, `/replay` and `/eval`
  drive *another* session or journal. Typing them inside a live one
  would drive the session that is watching it.
- **An in-session form already exists.** `/goals` beside `/goal`,
  `/models` beside `/model`, `/list` beside `/resume`: the session's
  form acts on the session it is in, and the shell form does what
  the session's cannot — the goal ledger's repair path, a named
  provider's catalogue, an arbitrary segments directory.
- **The shell's business outright.** `/auth`, `/logout`, `/skills`
  and `/plugin`: a credential store, an install, an approval.
- **The surfaces themselves.** `/chat` and `/tui` *are* the surfaces,
  `/web` and `/serve` are local services started at a shell, and
  `/version` is on the start card.

One command was **promoted** rather than excused: `/usage` is
`argv+session`, because the shell form reads any session root's
ledger and the session form reads *this* session's own — the one the
operator is looking at when they ask what it has cost.

The proofs are `every_argv_only_command_says_why_it_cannot_be_typed_in_a_session`,
`a_session_refusal_carries_the_command_s_decision` and
`every_both_surface_command_resolves_in_a_session`, all in
`crates/cli/src/command_registry.rs`.
