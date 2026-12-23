# Code Context

Read-only audit of `a8681d7f` (R3 goal ledger / `/goal` / durable checkpoints).
No repo file was modified. Nothing in `.pi-glla/audit-loop/findings.md` is re-reported.

### [HIGH] [FIX] Durable checkpoint publication is atomic per file, not per snapshot: a torn persist loads as a complete checkpoint and `/restore` deletes journal segments
- Location: crates/wisp-cli/src/session.rs:960-1001, crates/wisp-cli/src/session.rs:1058-1068, crates/wisp-cli/src/session.rs:911-940
- Evidence:
```rust
    let dir = checkpoint_store(root).join(name);
    if dir.exists() {
        std::fs::remove_dir_all(&dir)          // the previous good snapshot dies first
```
```rust
            if file_name.ends_with(".tmp") {     // the only torn-write detector
                broken = Some(format!("checkpoint {name:?} has a torn write; recreate it"));
```
- Why it matters: `/checkpoint` first destroys the old snapshot, then renames files in one at a time with no fsync of data or of the checkpoint dir. A crash (or a power loss, since nothing is synced) after `remove_dir_all` and between two renames leaves a directory holding a *prefix* of the snapshot and **no `.tmp` file**, so `load_checkpoints` accepts it as complete. `/restore name` then runs `restore_segments`, which deletes every segment not in that partial set — silently destroying turn history (an empty or prefix-only snapshot wipes the whole journal). The old snapshot is also unrecoverable, so this is data loss in both directions, and no test covers it: `torn_checkpoint_is_skipped_with_a_notice` (session.rs:5000) only plants a leftover `.tmp`.
- Suggested change: publish into a fresh `snap-*`-shaped directory and swap the name with one `rename` (or write `snapshot.json`/a manifest last and have `load_checkpoints` reject any dir whose file set does not match a recorded manifest), plus fsync each file and the checkpoint dir before the swap.

### [MEDIUM] [FIX] `GoalLedger::append` leaves its own `parent` stale when the writer already advanced, so one failed append wedges every later `/goal` mutation for the life of the session
- Location: crates/wisp-goals/src/lib.rs:337-361, crates/wisp-core/src/segments.rs:378-390, crates/wisp-core/src/segments.rs:470-492
- Evidence:
```rust
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(GoalError::Journal)?;
        self.writer.commit().map_err(GoalError::Journal)?;
        self.parent = Some(sequence);
```
- Why it matters: `SegmentSet::append` advances `written_high` *before* the quota `settle` (segments.rs:470-478, the `11e6741b` fix), and `expected_next()` is derived from `written_high`. So when `append` or `commit` fails after that point (quota settle failure, fsync error), the frame is already accounted/durable-in-file but `GoalLedger.parent` is not advanced; the next `/goal` computes the same sequence and the writer refuses with `JournalError::SequenceOrder` — permanently, with only the opaque "goal journal: …" banner. The in-memory goal then stops tracking what the journal already holds until a restart.
- Suggested change: derive the next sequence from `self.writer.high_water().or(self.parent)` (or advance `self.parent` whenever the writer reports a durable sequence) so the ledger can never disagree with the writer about ordering.

### [MEDIUM] [FIX] The goal journal is quota-free from its own accounting but its bytes are charged against the live journal's finite 64 MiB budget, and every `/goal` append re-walks the whole session root
- Location: crates/wisp-goals/src/lib.rs:55-59, crates/wisp-core/src/segments.rs:1167-1171, crates/wisp-core/src/quota.rs:191-196, crates/wisp-cli/src/session.rs:2235-2237
- Evidence:
```rust
    fn default() -> Self {
        Self { max_segment_bytes: 1 << 20, quota_bytes: u64::MAX }
```
- Why it matters: `create_or_recover_with_quota` sets the quota root to `dir.parent()`, i.e. the **session root**, so the goal ledger's `settle → refresh` performs a full recursive `stat` walk of `segments/`, `goals/`, and every `checkpoints/<name>/` snapshot on *each* `/goal` mutation, and its `u64::MAX` budget means `/goal report` can never be refused. Meanwhile the live journal's ledger walks the same root with `budget_bytes: 1 << 26`, so an unbounded goal stream (one full `current`+`next` record per report, no cap on report count) silently starves turn admissions with `QuotaExceeded` that the goal ledger itself never reports.
- Suggested change: give the goal journal a bounded `JournalConfig` (a real budget, and a root that is `goals/` rather than the session root), or cap the number of progress records retained per goal.

### [MEDIUM] [FIX] [DECIDE] Restore-recovery moves the live root but leaves the goal ledger and the checkpoint store behind: state is left half-applied on two documented paths
- Location: crates/wisp-cli/src/session.rs:3925-3952, crates/wisp-cli/src/session.rs:2128-2190, crates/wisp-cli/src/session.rs:1358-1360
- Evidence:
```rust
                            Ok((fallback_root, loop_, fallback_queue)) => {
                                self.root = fallback_root;
```
- Why it matters: `self.goals` is a `GoalLedger` holding an open `LockedSegmentWriter` for the *old* root's `goals/`; after the fallback (or the park) path the live loop journals into a brand-new root, so every later `/goal` write lands in a directory the session no longer uses, and `open_restore_fallback` materializes only `segments/` — the durable checkpoint store is not carried over, so every previously durable checkpoint disappears after a restart at the recovery root with no notice. Separately, a *successful* restore rewinds only `segments/`, so a goal keeps progress (and a `checkpoint` reference) recorded after the restored point. Sides: goal progress is planning state that arguably should survive a restore and a recovery move (cost: the goal journal and the turn journal can disagree and nothing bounds the divergence); or goals/checkpoints are session state and must follow the root (cost: an extra open+replay of the goals journal on both restore-recovery paths, and a restore that no longer silently discards goal progress).
- Suggested change: either reopen the ledger and reload `load_checkpoints` whenever `self.root` changes, or state in `docs/design/goal-ledger-v0.md` that goals and checkpoints are pinned to the opening root and are not rewound or migrated by `/restore`.

### [LOW] [FIX] The ledger's checkpoint-ref rule and `/checkpoint`'s name rule disagree, and the design doc asserts they are the same rule
- Location: crates/wisp-goals/src/lib.rs:114-121, crates/wisp-cli/src/session.rs:869-874, crates/wisp-cli/src/session.rs:3788-3790, docs/design/goal-ledger-v0.md:36-38
- Evidence:
```rust
    && name.bytes().all(is_name_byte)          // wisp-goals: A-Za-z0-9 . _ -
```
```rust
            .all(|char| char.is_ascii_alphanumeric() || matches!(char, '.' | '_' | '-' | '+'))
```
- Why it matters: `valid_checkpoint_name` also accepts `+` (and `/checkpoint`'s own error text claims it does not), so a checkpoint stored as `build+1` can never be cited by `/goal report … :: build+1`; the doc's "the same 1..=64 `[A-Za-z0-9._-]` rule as `/checkpoint`" is wrong in both directions.
- Suggested change: share one validator between the two modules and let the doc quote the shared rule.

### [LOW] [DECIDE] A corrupt goal ledger bricks session open with no in-product recovery, and `/restore` cannot reach it
- Location: crates/wisp-cli/src/session.rs:1459-1465, crates/wisp-goals/src/lib.rs:365-403
- Evidence:
```rust
        .map_err(|error| format!("goal ledger open failed: {error}"))?;
```
- Why it matters: the fail-closed direction is right, but a single malformed `wisp-goals` envelope (the code itself anticipates "a hand-edited journal") makes the whole session unopenable, and the only cure is hand-deleting `<root>/goals/`, because `restore_segments` never touches it. Sides: fail closed and let the user repair the dir by hand (cost: an unopenable session with no documented repair step); quarantine-and-continue with a loud notice (cost: a corrupt ledger silently stops governing the goal, which is the fail-open the doc forbids).
- Suggested change: add one documented repair/quarantine path (e.g. `wisp goal reset` that renames `goals/` aside) so fail-closed is recoverable.

### [LOW] The advertised host approval surface is unwired: nothing registers `goal/open|report|complete|block`
- Location: crates/wisp-goals/src/lib.rs:657-680, crates/wisp-goals/src/lib.rs:683-742
- Evidence:
```rust
pub fn manifest() -> PluginManifest {          // only caller: the crate's own test
```
- Why it matters: `METHODS`, `manifest()`, and `descriptors()` have no consumer anywhere in the workspace (grep for `eve_goals` finds only `GoalLedger` use in `session.rs`), so the four `goal/*` tools are not callable by a model and the contributions can never reach an approval catalog; only `manifest_and_descriptors_cover_all_methods` (lib.rs:875) exercises them.
- Suggested change: either register the four contributions in the session's tool catalog or drop the unused host metadata until a host consumes it.

# Architecture

`wisp-goals` is a thin typed layer over `wisp-core`'s `LockedSegmentWriter`: `GoalLedger::open`
(session.rs:1459, dir `<root>/goals`, `JournalConfig::default()` = 1 MiB segments, `u64::MAX`
quota) takes the sibling lock `<root>/goals.lock`, reads `high_water()` into `parent`, then
`replay()`s every `EventKind::Custom` envelope with plugin `wisp-goals` and schema
`eve/goal-ledger-v0`, hex-decoding the space-delimited body and `apply()`ing lifecycle facts
(`Opened`/`Progress`/`Completed`/`Blocked`). Mutations validate, encode, `append` + `commit`,
then flip `self.active`; ids are minted from a replay-rebuilt `minted` counter. Replay is
fail-closed: any recognized-but-malformed or out-of-order record aborts the open with
`GoalError::Corrupt`, and a corrupt ledger makes `ChatSession::open` fail. CLI dispatch is
`resolve_session` (exact first-token match, so no `/goalkeeper` prefix confusion) →
`CommandId::Goal` → `cmd_goal`, which splits `report` on `::`, and `main.rs:236` makes
`wisp goal` report Unavailable like every other session command. The checkpoint store
(`session.rs:944-1080`) is a sibling surface: `snapshot_segments` copies `root/segments/*`
into `root/checkpoints/<name>/` per file with `create_new` + rename, `load_checkpoints` reads
them back at open (skipping torn ones with a notice), and `cmd_restore` writes them back and
removes postdating segments while the goal journal is untouched.

# Start Here

`crates/wisp-cli/src/session.rs:960` (`persist_checkpoint`) for the highest-severity defect: the
snapshot-level atomicity hole and its data-loss consequence on `/restore`. Then
`crates/wisp-goals/src/lib.rs:332` (`GoalLedger::append`) for the writer/ledger cursor
disagreement.

## BLOCKERS
(none) — no build/gate/security blocker found by static reading. Not inspected: no
`cargo build/test/clippy` was run (per instructions), so gate *execution* is unverified;
`scripts/verify.sh` and `scripts/test-gates.sh` behavior for this commit was not observed.
```acceptance-report
{
  "criteriaSatisfied": [
    {
      "id": "criterion-1",
      "status": "satisfied",
      "evidence": "7 findings with exact path:line citations and quoted snippets, ordered strongest-first, no overlap with .pi-glla/audit-loop/findings.md; residual risks listed below"
    }
  ],
  "changedFiles": [],
  "testsAddedOrUpdated": [],
  "commandsRun": [
    {
      "command": "git show a8681d7f --stat",
      "result": "passed",
      "summary": "11 files, 1544 insertions; wisp-goals/src/lib.rs 932 new lines, session.rs +491"
    },
    {
      "command": "read .pi-glla/audit-loop/findings.md",
      "result": "passed",
      "summary": "121 lines, all entries checked; none re-reported"
    },
    {
      "command": "static reads/greps of wisp-goals/src/lib.rs, wisp-cli/src/session.rs, wisp-core/src/{segments,quota}.rs, command_registry.rs, docs/design/goal-ledger-v0.md",
      "result": "passed",
      "summary": "no cargo build/test/clippy run, per instructions"
    }
  ],
  "validationOutput": [
    "GoalLedger::append (lib.rs:357-361) advances self.parent only after writer.append+commit both succeed, while SegmentSet::append advances written_high before quota settle (segments.rs:470-478).",
    "create_or_recover_with_quota sets quota_root = dir.parent() (segments.rs:1167-1171) = session root for root/goals; QuotaLedger::settle -> refresh -> recursive walk (quota.rs:191-196, 140-168).",
    "persist_checkpoint does remove_dir_all(dir) then per-file create_new+rename with no fsync (session.rs:970-996); load_checkpoints only detects a leftover .tmp (session.rs:1061).",
    "restore-recovery assigns self.root = fallback_root / park without touching self.goals or self.checkpoints (session.rs:3925-3952); open_restore_fallback materializes only root/segments (session.rs:2161-2180).",
    "valid_checkpoint_name allows '+' (session.rs:869-874); valid_checkpoint_ref does not (wisp-goals/src/lib.rs:119-121); doc asserts they are the same rule.",
    "grep for eve_goals across the workspace: only session.rs GoalLedger use; manifest()/descriptors() have no external caller."
  ],
  "residualRisks": [
    "The checkpoint torn-write finding's worst case (a crash right after remove_dir_all leaves an empty dir) could not be exercised without a fault-injectable fs layer; reasoning is from the code path, not a run.",
    "The GoalLedger.append wedge depends on a post-append writer failure (quota settle or fsync) that is not injectable in-process; no test exercises it.",
    "Perf claim in finding 3 (full session-root stat walk per /goal mutation) is derived from quota.rs refresh; not measured.",
    "Scope was limited to the named files; wisp-cli/src/web.rs and wisp-cli/src/main.rs goal surface interactions beyond the Unavailable arm were not reviewed.",
    "Read-only: no files in /home/dev/Dev/wisp were created or modified."
  ],
  "noStagedFiles": true,
  "diffSummary": "No repository diff produced (read-only audit); only the report artifact was written outside the repo.",
  "reviewFindings": [
    "HIGH: crates/wisp-cli/src/session.rs:960-1001 - snapshot publication is per-file atomic, not per-snapshot; a torn persist without a leftover .tmp loads as complete and /restore deletes journal segments",
    "MEDIUM: crates/wisp-goals/src/lib.rs:337-361 - stale self.parent after a failed append permanently wedges later /goal mutations with SequenceOrder",
    "MEDIUM: crates/wisp-goals/src/lib.rs:55-59 - u64::MAX goal quota over the session-root quota walk: unbounded goal journal charged against the live 64 MiB budget, full-root stat walk per mutation",
    "MEDIUM: crates/wisp-cli/src/session.rs:3925-3952 - restore-recovery moves self.root but leaves the goal ledger and checkpoint store behind; successful restore does not rewind goal state",
    "LOW: crates/wisp-goals/src/lib.rs:114-121 - checkpoint-ref rule drops '+' that /checkpoint accepts, contradicting the design doc",
    "LOW: crates/wisp-cli/src/session.rs:1459-1465 - a corrupt goal ledger bricks session open with no in-product recovery",
    "LOW: crates/wisp-goals/src/lib.rs:657-742 - manifest()/descriptors()/METHODS have no host consumer (dead approval surface)",
    "no blockers"
  ],
  "manualNotes": "Audited static only; 25 tool calls, inside the 35 budget. The highest-value item is the checkpoint atomicity hole: it is new code in this commit (the hunk at session.rs:944 adds persist_checkpoint/load_checkpoints) and the design doc's claim 'a crash leaves the previous snapshot or nothing, never a torn mix' is false for a multi-segment journal, because the previous snapshot is removed first and torn detection only looks for a leftover .tmp file. findings.md was read first and nothing already listed there is re-reported."
}
```
