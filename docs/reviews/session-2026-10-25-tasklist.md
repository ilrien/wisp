# Session audit tasklist — pi-session Oct 25 → Nov 2

Source: `pi-session-2026-10-25T23-01-53-973Z_01a1754c-8eb5-743b-9508-20f197e4f6a8.html`
(96 MB, 15262 entries, 41 user turns, Oct 25 – Nov 2).

Method: HTML `session-data` JSON decoded to text, split into 8 chunks
(~1.16 MB each), each audited for TODOs / decisions / bugs / open
questions / commitments / files, then deduplicated into this list.
Work products: `/tmp/session-audit-01a19a36/` (`full.txt`, `chunks/`,
`index.json`, `extract.py`, draft `TASKLIST.md`).

## Worktree anchor (verified Nov 2, updated by execution goal)

- HEAD is `c667ecf3` (`d158be8a` landing + tasklist follow-up).
- The execution goal's work sits **uncommitted** (per the approved
  plan, commits stay the operator's call): flake fixes, defects 7–8,
  C1 fix, close-outs, P1s — see "Done in this goal" below.
- `.pi-glla/goals/` is empty; the phase-facts goal
  `20261029085158-21gn3s` is in `.pi-glla/archive/` (completed).

## P0 — genuinely remaining work

- [x] Land the 187-file uncommitted state — done as `d158be8a`
  (193 files; TUI cut + remainder in one landing commit).
- [x] `bash scripts/verify.sh` and `bash scripts/test-gates.sh` green
  on the landed state (7 gates PASS + 21 negative cases; first run
  hit the known wisp-fanout handoff-lock flake, clean on retry).
  Suite margin under load stays tight — headroom still wanted.
- [x] Defect 7: compaction usage now journalled. `CompactPolicy`
  returns `SummaryOutcome` (summary + usage) / `SummaryFailure`
  (reason + refused usage); `compact_range` journals usage-first;
  `ModelPolicy` accumulates `Chunk::Usage` priced like any round.
  Loop-level `BilledPolicy` + `RefusedPolicy` tests, ledger-None
  sibling assert, end-to-end session test with distinctive counters.
- [x] Defect 8: `[package.metadata.wisp] abi` is now a JSON string in
  the manifest `abi` field's shape, validated by the shared abi
  validator; explicit metadata wins over preserved manifest blocks.
  Fresh source trees derive enableable plugins. 4 deriver tests.
- [x] C1 blank line: ROOT-CAUSED and fixed. Every follow-up round
  opens its own assistant line (`session.rs:7977`); a round the
  model answers with silence leaves it empty, and `settled_reply`
  took the last line (blank) instead of the last thing said while
  the journal held round 0's text. Fix skips blank trailing lines
  (falling back to the last line, so all-silent turns are unchanged).
  3 view tests + end-to-end silent-follow-up session test.
- [ ] Decide the persistent free-model default (kilo-auto vs
  glyph cluster) after the harness proves it; wire only then.
  OPERATOR DECISION — not taken by this goal.
- [ ] Determine the free-tier 429 quota window length (no Retry-After;
  observed closed 24 min+, then reopened). OBSERVATIONAL — needs a
  live-window measurement run.
- [x] Capture-script guard follow-up: MOOT. All capture scripts
  (`scrollbar-capture.sh` + siblings) retired to
  `archive/tui/retirement-20261029/scripts/` with zero references
  from live scripts/docs.
- [x] Approval durability + schema versioning, answered from code:
  pending approvals are memory-only (`PendingTool`); only the
  DECISION journals (grants → call frames + output, denials → one
  approval record) — fail-closed, no phantom grants. Journal
  versioning is `SchemaVersion{major, minor}` with an explicit
  `accepts()` policy (V1 reads V0, otherwise same-major at
  reader-minor-or-below, all else refused) plus per-record schema
  tags (`wisp/<name>-v0`) and payload versions.
- [x] `EffectiveConfig` provider fields: NOTHING reads them. The only
  production `.resolve()` caller is `require_plugin` (reads
  `plugins_allow` only); live/Kilo wiring builds
  `eve_provider::ProviderConfig` from the credentials store. The
  base_url/model/key/timeout fields are validated but unconsumed —
  reserved surface, not a wiring gap. Left in place.
- [x] Fresh reviewer: ran a read-only reviewer over the goal's diff
  (replacing unrecoverable item 1): 10 APPROVE, 2 minor CONCERNs,
  no contract breaks — and all three follow-ups implemented
  (refused-usage preservation, fleet unit pin, payload parsing).

## P1 — valuable follow-ups (open)

- [x] Pi-gap triage: all 17 gaps rechecked, queue written to
  `docs/reviews/pi-gap-queue.md` (Q1–Q8: editor, search, keys,
  composer, images, host RPC, export formats, settings). DONE:
  G4/G5/G6/G7/G8/G10-events/G16. MOOT: G3 (TUI retired).
  UNVERIFIED: G17 colour behavior.
- [x] Auto-compaction threshold: DECIDED — no numeric threshold;
  `/compact` stays operator-invoked (reversible; revisit if a
  proposal with a trigger rule arrives).
- [x] `display_width` doc: confirmed stale (`wisp-tui` refs post-cut),
  fixed — plus siblings in `view.rs`/`themes.rs` repointed at the
  archive, and the vacuous `view_ownership` terminal-crate check
  repointed at `wisp-cli` with an existence guard.
- [ ] Confirm stale-binary vs different-wisp-on-PATH diagnosis the next
  time styling looks unchanged after a rebuild (process note).

## Done in this goal (uncommitted, verified per unit)

Flakes (see plan's time-box rule; unreproduced items stay open):

- fanout handoff-lock: FIXED. Reproduced authentically in the gate
  run (`Held` by sibling pid at `fanout.rs:228`); fix routes both
  post-run reopens through bounded `Held`-retry mirroring the
  file's own `retry_while_held` precedent, plus a deterministic
  same-process regression test. Verified: 19/19 focused, 18
  parallel binary runs, full workspace suite, clippy/fmt clean.
- goals quarantine: HARDENED (unreproduced). The one bare `run()`
  among `run_stable()`s now retries own-pid lock contention like
  every sibling verb — matches the session's lock-contention note
  and the fanout mechanism class.
- fleet queued-row: HARDENED (unreproduced). Proven by code reading
  that the all-`Queued` first poll asserts a scheduling outcome
  (async mpsc rows vs worker startup; the file's own sibling test
  already forbids mid-run count assertions). Expectation
  restructured to deterministic properties (4 rows, never failed,
  queued rows carry no counts) + a load-independent unit pin of
  the queued mapping.
- bash cancel/reap: DIAGNOSTIC ADDED, still open (18 parallel runs
  clean). Ruled out: pid recycling (4M pid space), stale pid.txt
  (unique workspaces), pgid race (pre-exec `setpgid` + pid.txt
  ordering). Join-elapsed anchor added so the next occurrence
  separates slow round-trip from surviving grandchild.
- sigint: OPEN, unreproduced (12 parallel runs clean). Echo-in-
  startup theory disproven (`echo:` only comes from turn replies).
- events follower: OPEN. Verified robust by reading: replays from
  start, waits for missing roots, self-heals torn heads. Next step
  needs the stderr from a failed run (the test already captures it).

Defects, C1, close-outs, P1s: see the checked items above.

## Done in worktree (verified present, unlanded)

TUI retirement + YOLO (goal `20261029085158-21gn3s`, archived):

- [x] TUI cut: `wisp tui` removed, crate archived with `PROVENANCE.md`,
  `FrontendKind::Tui` v2 contract preserved, docs/gates retired.
- [x] YOLO by default with exact-name hard deny on both shells
  (`crates/cli/src/session.rs`: `hard_deny_tools`,
  `read_hard_deny_tools`; `policy.deny_tools` additive-only).
- [x] Hard deny covers `!command` and `wisp exec` shells too.
- [x] Durable phase facts: `eve/session-phase-v0` schema + producer
  (`crates/looplib/src/lib.rs`: `SESSION_PHASE_SCHEMA`,
  `append_session_phase`) wired to RUNNING/WAITING/DONE/FAILED
  journals (`session.rs`: `journal_session_phase`); EventKind set and
  frontend contract v2 stayed FROZEN; event reader read-only.
- [x] Ledger gate requires ≥1 recognisable cited path
  (`scripts/check-ledger-attribution.sh`); 12 legacy entries amended.
- [x] Refused turns journal billed usage; `Refused` carries usage;
  `QueueProvider::cancel` no longer latches RunEnd.
- [x] Command count recount 57 → 56 across docs.

Security / correctness fixes (all present in worktree):

- [x] `git/diff` textconv RCE blocked via `--no-textconv`
  (`crates/git/src/lib.rs:746`).
- [x] Atomic replace masks privilege bits (setuid commentary + handling
  in `crates/fs/src/lib.rs`).
- [x] `tool/` blind spot closed: `tool/shell` classified as execution,
  other `tool/<name>` by method
  (`crates/pluginapi/src/approval.rs`).
- [x] Skill run-target intermediate-symlink containment
  (`crates/skills/src/script.rs` runtime check).
- [x] Advisory Deny no longer silently folded to Allow
  (`crates/hooks/src/lib.rs` advisory chain).
- [x] share-trust UTF-8 boundary panic fixed (byte-safe hex parse,
  `crates/config/src/share_trust.rs`).
- [x] Unreadable enabled set keeps plugins fenced instead of unfencing
  all (`crates/install/src/lib.rs`).
- [x] Restore-failure marker no longer bricks sessions.
- [x] `wrap_text` narrow-width infinite loop fixed
  (`crates/frontend/src/view.rs:883`).
- [x] Reserved executor row consumption (two calls, one row).
- [x] EPIPE means child exited (stdin-ignoring children succeed,
  `crates/skills/src/script.rs`).
- [x] Crash-orphaned calls split from real cancellations
  (`crates/looplib/src/lib.rs`, `session.rs` reconciler).
- [x] MCP description truncation against the byte cap
  (`MAX_MCP_LINE_BYTES`, `MAX_RESULT_BYTES`).
- [x] `wisp exec --sandbox` root no longer swallowed as prompt text.
- [x] Wide-glyph card rows use `display_width`, not `chars().count()`;
  `ESC[1~` tilde leak fixed; suggestion menu width capped.
- [x] `fsync` (`sync_all`) in secret/config stores
  (`crates/config/src/trust.rs`, `credentials.rs`, 0600 atomic).
- [x] FIFO hang fixed: picker + resolver refuse non-inlineable content
  with regression tests (`session.rs` FIFO guards).
- [x] `/resume` no-result-recorded + `resume --headless` live-journal
  rejection fixed (run's own tail events compared).
- [x] `tool_ok` decodes the outcome byte; harness self-test rejects
  Failed/Unknown (`scripts/kilo-free-check.sh`).
- [x] `ensure_loadout_binaries` stale-binary skip + mtime rebuild guard
  (`loadout.rs`, `local_plugins.rs`).
- [x] Git ahead/behind real parsing; `token_clean` redacts
  provider-echoed credentials; Anthropic usage deltas as increments.
- [x] Supervisor `Drop` reaps (group-kill-and-blocking-reap).
- [x] Home-dir writes bounded: `last-model-*` retention; PTY isolation
  at the `run_surface` choke point; tests out of real HOME.

CLI / UX (all present in worktree):

- [x] Static run report: `report.rs` + `/report` per run-report-v0.
- [x] F9 (border live state), F11 (fullscreen-only OSC133 zones),
  F12a/b (scrollbar marker, regular raw mode) landed with goldens —
  then retired with the TUI cut (artifacts under `archive/`).
- [x] GitHub-inspired dark semantic palette, teal primary accent
  (`dist/themes/default.toml`: `card_*` roles); only default theme
  declares card roles, others inherit.
- [x] `/mo` + finite-choice args open titled menus; footer follows the
  pick; `/fork` turn completion from the same journal as `/tree`.
- [x] Composer readline word motions and kills (`plain.rs`).
- [x] @-mention file picker (G7) mirroring resolver refusals
  (secrets, dirs, binaries, out-of-root) with regression tests.
- [x] Relative fs paths accepted; `wisp-git` repo optional, defaults
  to cwd (`check_repo`).
- [x] `/styles reset` verb removed (was offered, unhandled); `/styles`
  switch writes for real.
- [x] Captures regenerated; scripts resolve tmux via PATH, fail closed,
  kill only their own session.
- [x] Kilo-free harness `scripts/kilo-free-check.sh`: 9-scenario matrix
  (S1 fs/read+write+edit, S2 trunk diffs, S3 exact tool/shell denial,
  S5, R1 exact turn accounting, R2 reopen comparison, C1 compaction,
  M1 full sweep), 429 fast-fail/SKIP + bounded quota wait, MISS
  retried ≤3 / FAIL never, fs outside-root hint predicate hardened
  (`crates/fs/src/lib.rs:82`).
- [x] Plugin guide §4 matches the shipped conformance contract.

## Open questions (carried forward)

- Suite margin vs the 600 s cap stays tight under load — needs headroom
  or a longer-term timing budget.
- Soak/storage policy (zero iterations exits 1; verdict gates on
  independent on-disk byte scan) — confirm it matches current intent.
- Observation policy: report missing measurements instead of
  fabricated zeros — kept as convention.

## Decisions log (from the session)

- Bare `wisp` is plain CLI; TUI fully cut (`wisp tui` unknown command).
- YOLO default minus exact-name hard-deny set on both shells.

> **Amendment (2026-11-12):** both decisions above were reversed. The
> fullscreen surface returned under
> [`../design/tui-return-v0.md`](../design/tui-return-v0.md) — a bare `wisp`
> on a terminal opens it and `wisp tui` opens it by name — and the shipped
> deny list is now **empty**: `tool/shell` and `bash/run` are ordinary
> catalog entries, and every restriction is the operator's own
> `policy.deny_tools` (see
> [`../design/safety-yolo-v0.md`](../design/safety-yolo-v0.md)). The body
> above is left as written so the record stays dated.
- Pretty full-auto UX lives in the promoted line loop; orchestrators
  consume durable phase facts via `wisp events`.
- Phase facts are loop-owned custom journal records; EventKind set +
  frontend contract v2 FROZEN.
- Refused turns journal billed usage.
- Harness: fixed scenario matrix run twice; C1 asserts the journal
  (stdout blank is a recorded quirk); R1 chain contiguity + byte-prefix
  proof; plugins rebuilt on source mtime.
- Display-branch hint fix: clone reason, settle consumes.

## Coverage gaps in this audit

- 14 image blocks were placeholders in the extraction; all 10 user
  screenshots still exist under `~/Pictures/Screenshots/` and the 4
  `/tmp` derivatives are reproducible from recorded PIL crops.
- Long tool-result/thinking blocks were capped during extraction; exact
  omitted text lives only in `/tmp/session-audit-01a19a36/full.txt`
  (ephemeral) or the source HTML.
- Auditor-5 mid-range lines covered via regex scans, not sequential
  reads; auditor-7 lost some windows to output bounds; goal-event
  bodies truncate at 1500 chars in the export.
- Named unrecoverable item: reviewer finding 1 of 2 (see P0).

