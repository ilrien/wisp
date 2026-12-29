# Project docs context (EVE-61; Unit 8 discovery)

`AGENTS.md` (Codex convention), `CLAUDE.md` (Claude Code
convention), then Wisp-native `WISP.md`, resolved against the working
dir at session open — never the session root, which holds the
journal the loop writer guards against foreign files.

Discovery is read-only and zero-migration: rival files load
natively but are never executed, rewritten, or converted. The
canonical reader is `eve_config::discover::discover_project_docs`;
the session delegates to it so headless and web/RPC projections agree. Foreign
docs (`AGENTS.md`, `CLAUDE.md`) carry `foreign: true` — untrusted
input until project trust allows them (Unit 9 seam, and it holds
across refreshes as the reload rule below requires); only `WISP.md`
is first-party content.

## Contract

- All three files are optional; absence is explicit (`project docs:
  none`), never an error.
- Load order is fixed: `AGENTS.md` first, `CLAUDE.md` second,
  `WISP.md` third; each becomes one fenced `<doc name="...">` block
  inside a single `<project-docs>` prefix on every provider-bound
  turn. **The echo fallback quotes the request, not the context.**
  This doc previously said the echo "quotes its context verbatim",
  and that put the envelope in the operator's transcript: `<project-docs>`,
  `<doc name="...">` and `</doc>` are wire syntax for the provider, and
  the project they carry came back wrapped in them. Worse, the echo is
  journalled as the turn's answer, so a session resumed after an
  unlogged turn replayed a project's whole `AGENTS.md` at the operator
  as markup they never typed. The docs still reach the provider in
  full — the prefix is unchanged, and the budgets below apply to it —
  and `/docs` still names the live set; the transcript is a
  conversation, not an inventory of what Wisp put in the request. **The
  replay strips the envelope out of an older journal too**, so a
  session recorded before the fix does not open on a wall of a
  project's `AGENTS.md`: the journal keeps its bytes (the record is
  the record) and the transcript shows the conversation.
- Budgets: 16 KiB per file (`DOC_FILE_MAX`) with a
  `[... truncated to 16 KiB]` marker; 48 KiB total
  (`DOC_TOTAL_MAX`). **Three full files do *not* fit exactly** — this
  doc previously said they did. That was arithmetic over content
  alone: the joined prefix also carries the `<project-docs>` wrapper,
  one `<doc name="...">` tag per file, and the closing tags. Three
  docs at exactly `DOC_FILE_MAX` produce a 49191-byte prefix against
  the 49152-byte budget, so the last document is cut and
  `[... project docs truncated to 48 KiB]` is appended. The total cap
  is enforced in the session layer, not by
  `discover_project_docs`, which caps per file only.
  `three_full_project_docs_overflow_the_total_budget` pins the
  overflow, the marker, and that three small docs still fit whole and
  unmarked; `project_docs_budgets_and_absence` covers the per-file
  marker and absence as an explicit "project docs: none" rather than
  an error. Loading into a provider-bound turn is
  `project_docs_load_into_context`.
- Directories, symlinks, unreadable files, and NUL-containing
  (binary) files skip silently: docs are ambient context, so a
  weird file must never block chat the way a bad `@mention`
  blocks its turn. Symlinks refuse because a linked doc could
  smuggle outside bytes into context.
- Reload on change is a per-submit poll, not a background watcher:
  each submit compares size + mtime against the loaded set,
  re-reads what moved, and announces `project docs reloaded:
  <names>` (vanished files named too)
  (`project_docs_reload_on_change`). **The refresh honours the trust
  decision, not just the open**: with trust `never`, a foreign doc the
  repo edits afterwards stays out, and a foreign file the repo invents
  afterwards never enters — while the first-party `WISP.md` keeps
  reloading, because the filter is "not foreign", not "nothing"
  (`distrust_keeps_edited_and_new_foreign_docs_out_across_refreshes`).
  Without that, `/trust never` would be a snapshot rather than a
  decision. No threads, no
  dependencies, exactly testable.
- Provenance: the open-time `project docs: ...` system line and
  the `/docs` command (names, byte sizes, truncation flags) always
  show the live set.

## Deferred

- Recursive discovery (`AGENTS.md` per subdirectory), glob
  includes, and watcher-based instant reload: the single-dir poll
  covers v0; deeper trees arrive with sandbox scoping.

## Extension instructions

Extension bundles (`docs/design/extensions-v0.md`) may carry an
`instructions.md` fragment; it loads as a foreign project doc named
`<extension>__instructions` in the same `<project-docs>` prefix and obeys
the same project trust gate and caps as the project's own docs.
