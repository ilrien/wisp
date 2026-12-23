# DeepSeek Harness parity tasklist

Source: [deepseek-harness-2026-12-17.md](deepseek-harness-2026-12-17.md)

This queue adapts useful DeepSeek Harness patterns to Wisp’s local-first,
offline-capable contract. It does not copy the Cordis runtime or weaken Wisp’s
authority model. Work proceeds in order.

**Status:** reconciled 2026-12-19 against `f032a784`
(`web: a first run that says what to do`), then advanced by DSH-003 and DSH-015.
Every box below was checked against the tree, not against this document’s
memory. Eight boxes are satisfied and ticked with the `path:line` that satisfies
them; eleven remain open, each with the specific gap and the code that already
exists around it. `OPEN` means the ticket’s own check sentence is not yet met —
a partial build is still open work.

## P0 — inspectable runs

- [x] **DSH-001 Turn trace entry point** — Make every timeline marker open its
  own Activity view. Preserve the selected turn, scroll position and draft.
  Check: selecting a failed, waiting and completed marker opens the matching
  activity records after reload. The numbered prompt marker now scopes Activity
  to that turn’s bounded journal sequence range.
  Evidence: `dist/web/app.js:2127` sequence-range scoping ·
  `scripts/web-smoke.cjs:980` marker→Activity after reload ·
  `crates/cli/tests/web.rs:1833` trace replay for a selected turn.
- [ ] **DSH-002 Tool trace details** — Show tool name, start/end state, duration
  when recorded, bounded input, bounded output, approval receipt and failure
  category. Check: a held approval, successful shell call and provider failure
  remain distinguishable without reading raw JSON.
  *OPEN (partial).* The projection carries tool name, bounded arguments, a
  settlement outcome, the approval decision/detail and edit receipts — but it
  drops call facts, so duration and start/end state exist only in the live
  event stream, and `eve/provider-failure-v0` is never decoded, so a historical
  failure has no category.
  Evidence: `crates/cli/src/web/trace.rs:52` tool+settled · `:80` approval ·
  `:93` call facts dropped · `:95` edit receipts · `dist/web/app.js:1924`
  duration rendered for live facts only.
- [x] **DSH-003 Trace search and filtering** — Filter the selected turn’s
  trace by kind and by text. Check: a filter never crosses into another
  project, chat or session; hidden frames are counted on screen rather than
  silently dropped; an empty result names the turn it searched.
  Evidence: `crates/cli/src/web/trace.rs:31` parses the lens and refuses an
  unknown kind, `:47` matches the fact’s own fields (never the sequence
  number), `:81` counts hidden frames per turn, `:269` echoes `filtered` ·
  `dist/web/app.js:2118` `tracePanel` renders `#sequence · kind · detail` rows
  with a kind select, a text field and the hidden count (`:2174`), plus a
  `Clear filter` affordance when nothing matches (`:2166`) ·
  `crates/cli/tests/web.rs:1943` asserts filtered results, hidden counts,
  case-insensitive text, sequence visibility, 404 for another session or
  project and 400 for a kind the host cannot honour ·
  `scripts/web-smoke.cjs:554` drives the panel: all → kind → no-match → clear.
- [ ] **DSH-004 Recovery from trace** — Keep Restore prompt, Retry and branch
  actions attached to the selected failed turn. Check: retry preserves the
  original record and creates a new auditable turn.
  *OPEN (partial).* Restore/Retry/Branch exist, but on the transcript article
  and the whole-Activity failure banner — the selected-turn card has none of
  them, so a historical failed turn cannot be retried from its trace.
  Evidence: `dist/web/app.js:2164` restore gated on no selection · `:2554`
  Branch here · `:2559` Retry prompt (loads the composer, keeps the original
  record).
- [ ] **DSH-005 Trace browser contract** — Add browser smoke coverage for
  marker-to-Activity navigation, reload, pending approval, partial output and
  failed provider runs. Check: focus and unsent drafts survive polling.
  *OPEN (partial).* Marker navigation, reload, failed provider and draft/focus
  across polling are covered; the Activity panel’s own approval card and
  partial output are not.
  Evidence: `scripts/web-smoke.cjs:980` marker→Activity · `:537` reload · `:530`
  failed provider · `:853` draft+focus across poll · no partial-output step
  anywhere.

## P1 — reviewable changes

- [ ] **DSH-006 Per-turn file change set** — Record bounded file paths and
  change summaries for writes attributed to an Wisp run. Check: unrelated
  staged and unstaged changes remain separate.
  *OPEN (partial).* Verified `tool/edit` receipts are bounded per turn and are
  provably separate from unrelated worktree edits; writes made by any other
  tool are not captured, and the card states that limit rather than hiding it.
  Evidence: `crates/cli/src/web/trace.rs:95` receipt fields · `:9` 48 KiB /
  128-fact bound · `dist/web/app.js:2070` per-turn rows ·
  `crates/cli/tests/web.rs:1892` unrelated edits stay out.
- [ ] **DSH-007 Diff review** — Show a per-turn diff in the existing canvas with
  copy, open and safe apply or reject actions where the authority contract
  permits them. Check: a changed file can be reviewed without scanning tool
  output.
  *OPEN (partial).* Diffs render in the canvas with copy/open/download; there
  is no apply or reject, and no route that could carry one.
  Evidence: `dist/web/app.js:1835` Review diff → canvas · `:1783` canvas with
  copy/download · `crates/cli/src/web.rs:664` POST actions — no apply or
  revert.
- [ ] **DSH-008 Attribution truth** — Distinguish Wisp-authored,
  user-authored and unknown changes. Check: a user edit made during a run is
  never claimed as Wisp’s.
  *OPEN (partial).* A user edit is never claimed as Wisp’s — replay equality is
  asserted — but the vocabulary stops at “verified at replay” versus
  “all authors”, so a file written by both collapses into one bucket.
  Evidence: `dist/web/app.js:2083` excerpt/whole-file caveat · `:2087` “Other
  effects unknown” · `:2155` “all authors” · `crates/cli/tests/web.rs:1892`
  manual writes, `:1894` replay is identical.
- [x] **DSH-009 Reload and replay** — Reconstruct the same change set from the
  durable journal after a server restart. Check: missing or incomplete
  attribution is labeled explicitly.
  *DONE (bounded).* Replay across a real restart is asserted byte-equal, and
  incompleteness is labeled rather than guessed: truncation is flagged per
  turn and per response, and an empty turn says so.
  Evidence: `crates/cli/tests/web.rs:1894` restarts `wisp web` and compares ·
  `crates/cli/src/web/trace.rs:123` recovery/truncation flags ·
  `dist/web/app.js:2141` “ · truncated” · `:2163` no-recorded-activity line.
  Bound: the newest 16 turns, verified receipts only.

## P1 — capability discovery

- [ ] **DSH-010 Extension inventory shortcut** — Add an Extensions entry to the
  hub and Settings navigation. Show owner, contribution type, trust state and
  unavailable reason.
  *OPEN (partial).* Settings navigation has it and the panel already shows
  owner, kind, capability and the unavailable reason; the Wisp hub has no
  Extensions shortcut.
  Evidence: `dist/web/index.html:182` nav button · `dist/web/app.js:2370` panel
  · `:2377` trust header · `:2391` owner/kind/capability · `:2396` reason ·
  `:532` hub shortcuts lack it.
- [x] **DSH-011 Plugin contribution tests** — Extend the fixture with a panel,
  status item, prompt widget and unsupported contribution. Check: ungranted
  content stays inert and custom HTML is never executed.
  Evidence: `crates/cli/tests/fixtures/contrib.json` declares all four
  kinds once, and both consumers read that file — `scripts/web-smoke.cjs:16`
  copies it in, `crates/cli/tests/local_plugins.rs:481` embeds it — so the
  browser pass and the production-path test cannot drift onto different
  fixtures. The panel body is `<script>window.__eveXss=1</script>`;
  `scripts/web-smoke.cjs:995` asserts the global is undefined and `:996` that
  exactly one `<script>` element exists after render — the payload stayed
  text.
  `crates/cli/tests/local_plugins.rs:492` starts the web companion with
  that fixture and asserts the projection end to end over
  `GET /api/v0/extensions`: panel available with its body as text (`:583`),
  status-item available, prompt widget (the editor surface) unavailable with a
  reason naming `ui.prompt-widget` and an empty body (`:597`), unsupported
  `custom-html` refused (`:606`) — and `:495` parses the fixture as JSON and
  fails only if a declared kind is really absent, so a reformat is not a
  coverage change.
  `crates/cli/tests/web.rs:366` repeats the fixture over HTTP and `:567`
  asserts availability true/true/false/false;
  `crates/cli/src/web_state.rs:2457` ungranted widget unavailable · `:2458`
  reason names `ui.prompt-widget` · `:2459` body empty. `dist/web/app.js` has
  zero `innerHTML`.
- [x] **DSH-012 Plugin lifecycle contract** — Document discovery, enablement,
  trust, removal and reload behavior. Check: no UI implies installation,
  registry, remote publishing or sandboxing that Wisp does not provide.
  Evidence: install-level steps, each with its command and its refusal, at
  `docs/design/plugin-loadout-v0.md:97` (discover · enable · disable ·
  replace · upgrade · rollback · refuse) with the store layout and the two
  honest limits at `:114`; the author-facing twin is
  `docs/community/plugin-guide.md:125`, and its quoted frames/limits/codes
  stay byte-exact (`cargo test -p wisp-community --test guide`, 4 passed) ·
  activation-level contract (discover → list/status → explicit enable →
  allowlist → preflight → transactional activation) at
  `docs/design/pi-command-platform-v0.md:506`, `:520`, `:540`, `:589` ·
  enable is gated by the user allowlist and a static ABI-v0 descriptor
  (`crates/cli/src/main.rs:1716`, `:1727`) · rollback is library-only and
  one generation (`crates/install/src/lib.rs:2224`), unavailable without
  a retained backup (`:181`) · ambient authority, no certification, no
  sandbox claim: `docs/community/plugin-guide.md:55`,
  `docs/design/plugin-loadout-v0.md:114`, `:140` ·
  `dist/web/app.js:2364` “There is no sandbox and no telemetry”.

## P2 — workflow depth

- [ ] **DSH-013 Background task records** — Model a durable task with owner,
  prompt, schedule or trigger, current state and last result. Check: a task
  never runs after disablement and its output links back to a journal.
  *OPEN (partial).* A durable per-chat task record exists with prompt, trigger,
  state, evidence and history, rebuilt and repaired on reload — but it has no
  owner field, no schedule beyond the parent turn, and no disablement, so “never
  runs after disablement” cannot be tested. Recurring automation is
  deliberately deferred.
  Evidence: `crates/cli/src/web/board.rs:24` task fields · `:121`
  append-only, fsynced, 4 MiB cap · `:137` mode 0600 · `:138` `O_NOFOLLOW` ·
  `:195` reload repair, orphans lose their worker rather than a trusted PID ·
  `docs/design/meta-harness-v0.md:53` the deferral.
- [ ] **DSH-014 Task controls** — Add pause, resume, run now and cancel with
  truthful state transitions. Check: controls remain safe across reload.
  *OPEN (partial).* Start, stop, resume and retry ship, fenced by
  revision+attempt, and reload recovery never resumes on a stale PID. Two
  controls are missing outright: pause anywhere, and run-now for a task that is
  not already queued.
  Evidence: `crates/cli/src/web/board.rs:480` start · `:489` resume · `:201`
  “Lost worker supervision” · `:523` stale action refused ·
  `dist/web/app.js:2215` controls · no task-pause action in board, web_state,
  queue or goals — the sole `pause` in the web layer is a comment about a
  paused approval (`crates/cli/src/web/trace.rs:134`).
- [x] **DSH-015 Session and file mentions** — `@` in the web composer offers
  project files and the project's other chats, inserts an explicit reference
  on pick, and refuses a reference it cannot resolve. Check: references
  resolve within the selected project, a picked file reaches the turn, and an
  unknown one is a message rather than a guess.
  Evidence: `crates/cli/src/web/mentions.rs:114` offers only names
  `complete::mention_survives_submit` accepts (in root, not secret-shaped, a
  regular file, not gitignored), `:181` offers the project's other chats by
  the resolver's own shape, most recently written first (`:219`) · every
  candidate carries the spelling the grammar accepts
  (`crates/cli/src/session.rs:19433` `mention_form` round-trips each form
  through `mention_tokens`, so a spaced path is quoted and a name no form can
  express is dropped rather than offered) · `crates/cli/src/session.rs:19379`
  the tokenizer gained the quoted spelling `@"docs dir/guide.md"`, so the
  spaced names a real tree holds are referenceable at all · `:19080`
  `chat_reference` turns a session directory into a `<chat>` pointer rather
  than a transcript, so `@dir` still refuses an ordinary directory · the
  composer opens the picker on `@`, narrows as you type, reads a quoted token
  to its closing quote, and inserts the server's spelling
  (`dist/web/app.js:3118`, `:3192`), and a refused reference shows the
  host's message alone instead of the generic resend hint (`:3338`) ·
  `crates/cli/src/web.rs:1487` pre-flights the same resolver, so an
  unknown token is a 422 naming it with no run started ·
  `crates/cli/tests/web.rs:2111` asserts both sources, query narrowing,
  the current chat not offered to itself, 422 for `@missing.txt` and
  `@.wisp-chat-nope`, the file block in the journaled reply, the chat pointer,
  and the spaced case end to end (offered → its `mention` is the quoted form →
  that exact text is a 202 with `<file path="docs dir/guide.md">`) ·
  `scripts/web-smoke.cjs:729` drives the same path in the browser: `@` → both
  groups → narrow → pick → send → resolved block, a spaced pick that inserts
  `@"docs dir/guide.md"` and resolves, then a refused reference that keeps the
  prompt.
  Still terminal-only: images (`@shot.png`) ride the terminal's part path;
  the web composer has no attachment route for them.

## Meta-harness direction

Wisp should remain a free-flow coding harness by default, not force a separate
plan mode before editing. The power-user profile stays YOLO/allow-explicit for
new chats. Planning, task lists, review gates and subagent orchestration are
optional controls layered over the same journal, not competing chat modes.

- [ ] **META-001 Optional task board** — Add a durable task list that can be
  created from a prompt, edited by the user, updated by Wisp or subagents, and
  linked to journal turns. Check: a user can chat normally, then promote a
  request into tasks without losing the free-flow transcript.
  *OPEN (partial).* Creation from a linked prompt, the state machine, review
  and journal linkage all ship, and the transcript is never rewritten because
  tasks live in their own child root. Missing: the user cannot edit a task
  after creation, and Wisp or a subagent has no tool surface to create or update
  one.
  Evidence: `crates/cli/src/web/board.rs:457` create with parent-turn check
  · `:479` action match accepts no edit · `dist/web/app.js:2304` create form
  with a linked prompt · `:2202` state machine.
- [ ] **META-002 Goal/subagent supervision** — Expose goals, workers, approvals,
  retries and completion evidence in one supervisor view. Check: a user can
  inspect or stop a worker, resume it, and see the exact journal evidence behind
  its status.
  *OPEN (partial).* One panel already combines tasks and fan-out workers with
  state, retries, evidence sequence and history. Missing: goals do not appear in
  the browser at all, approvals live in a separate panel, and worker cards are
  read-only — no stop, resume, or jump to the evidence behind a status.
  Evidence: `crates/cli/src/web.rs:1118` board route returns tasks and
  `eve_fanout::read_workers` · `dist/web/app.js:2287` panel · `:2179` evidence
  and history · `:2333` read-only worker cards · zero `goal` occurrences in
  `dist/web/` and `crates/cli/src/web*`.
- [x] **META-003 Optional review gate** — Offer review/checklist mode only when
  requested or configured. Check: YOLO free-flow remains unchanged, while a
  selected task can require tests, diff review or approval before completion.
  Evidence: `crates/cli/src/web/board.rs:460` gate validated at create
  (`none|human|tests|diff`) · `:627` a `none` gate settles straight to accepted
  · `:510` approve requires the matching evidence sequence and a still-present
  parent turn · `crates/cli/src/web_state.rs:1778` YOLO default unchanged ·
  `crates/cli/tests/web.rs:2074` and `scripts/web-smoke.cjs:555` cover the
  gated path.
- [x] **META-004 Default-mode wizard truthfulness** — New profiles start in YOLO;
  Ask and Deny are explicit setup choices. Existing sessions retain their own
  policy and the UI must distinguish profile default from session policy. The
  browser policy panel now labels both values explicitly.
  Evidence: `crates/cli/src/web_state.rs:1778` new profiles default to
  `allow-explicit` · `dist/web/app.js:2116` policy card labels “Profile default:
  … · Current session: …” · `:2101` switching to Ask or Deny stops the run and
  previews the next policy.

## Exit criteria

- All P0 items pass browser smoke and Rust web integration coverage.
- P1 diff views preserve staged and unstaged Git state in a fixture.
- Plugin tests verify inert ungranted contributions.
- P2 work ships only with a durable local contract and recovery tests.
