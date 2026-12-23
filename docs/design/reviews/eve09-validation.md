# EVE-09 verification checklist

Candidate, not audit approval. No Git repository/commit exists.

Context: mid-task the working tree contained an unfinished EVE-09 draft that
did not compile plus earlier unverified speculative edits. Recovery: EVE-08
`journal.rs` was restored from the session log replay and **verified
byte-identical to the archived `eve08-evidence/sha256.txt` hash**
(`e73777a8…3813`) before EVE-09 work resumed. The damaged draft writer/lock
were rewritten, not patched. Round-1 review returned **BLOCK (3 P1 + 2 P2)**;
all five findings were fixed and gates re-run (see `eve09-review.md`).
Round-2 review returned **BLOCK (1 P1 + 3 P2)** (see
`eve09-review-round2.md`); all four findings fixed below and gates re-run.

## Design decisions (final, post review round 1)

1. **Kernel mutex is the lock.** `fs2::try_lock_exclusive` on a persistent
   `<session>.lock` file. PID/boot_id/heartbeat are diagnostics written after
   acquisition; they can never grant or deny ownership. Lock file is never
   unlinked/renamed (split-brain hazard). Crash releases via descriptor close.
2. **Locked facade (review P1 fix).** `LockedSessionWriter::create_or_recover`
   acquires the kernel lock BEFORE opening/scanning/truncating the journal and
   retains it for the writer's lifetime; `lock()` exposes owner diagnostics.
   Generic `SessionWriter` keeps its explicit exclusive-ownership precondition.
   Second-writer integration test: refusal is typed `Lock(Held)` and the
   acknowledged prefix stays byte-identical; successor after release replays
   the exact dense history.
3. **Explicit v2 framing, no probing.** `JOURNAL_EXTENDED_FORMAT_VERSION=2`
   adds a length-delimited opaque metadata region (≤4096 bytes) to the header.
   v1 parses byte-identically to EVE-08 (literal-fixture test, single-byte
   reads). Writer metadata (17 bytes: mode tag + BE thresholds) validated on
   create AND reopen; unknown tag → `UnsupportedMode`, mismatch →
   `ModeMismatch`, wrong length/zero thresholds → `InvalidMetadata`.
4. **Un-fakeable acknowledgements (review P1 fix).** `Ack::Durable(receipt)`,
   `Ack::FlushedNotDurable(record)`, `Ack::GroupDurable(GroupReceipt)`.
   `GroupReceipt` has private fields, no public constructor, read-only
   accessors (`record()`, `through()`); a flushed record cannot be re-wrapped
   into durable acknowledgement (type-level proof, opaque to application code).
5. **Flush vs durable high-water.** Journal tracks `written_high_water`
   (frames appended+flushed) separately from `high_water` (fsynced). Relaxed
   thresholds sync on byte OR record threshold or explicit `commit()`; replay
   refuses while a commit is pending; fsync failure preserves the prior
   durable prefix byte-for-byte and poisons the writer (commit then refuses;
   reopen of surviving physical bytes reconciles complete unacknowledged
   frames by validate-and-sync, never auto-retry).
6. **Group commit with pre-validated bounds.** `append_group` checks all
   sequences/sizes before any I/O (≤1024 records, ≤16× max envelope bytes,
   checked-add accounting), writes all frames, then ONE sync acknowledges all.
   Counter overflow precommits instead of wrapping.
7. **Recovery refuses to guess + evidence-first (review P1/P2 fix).**
   `Journal::recover` validates existing sidecar evidence FIRST (magic,
   ordering, alignment, 64 KiB cap) — a partial or invalid sidecar refuses
   recovery even on a clean journal. Only a validated incomplete FINAL frame
   (clean EOF after a complete validated prefix) may be truncated. A 32-byte
   `EVERCV01` intent (retained | original | last complete, u64 BE each) is
   appended+fsynced to `<path>.recovery` with parent-dir sync BEFORE
   truncation; truncation is fsynced; `sync_file_and_namespace` (EVE-08 P1
   rule) runs before the writer is exposed.
8. **Recovery visible in every replay (review P1 fix).** Sidecar history is
   loaded at open (also by `reopen_file` on clean journals) and emitted by
   EVERY subsequent `replay` as `ReplayItem::RecoveredTail { dropped_bytes }`,
   positioned before the first post-repair record. Interruption regressions:
   crash between intent and truncation → retry appends a second complete
   intent (sidecar 64 B) and completes; crash after truncation before notice
   consumption → notice still visible on every later replay.
9. **Spec reconciled (review P2 fix).** `docs/design/session-writer-v0.md`
   rewritten: persistent kernel-locked inode (no PID-conjunction takeover, no
   unlink-on-Drop), explicit v2 length-delimited metadata (not a 9-byte
   extension), sidecar-backed replay contract (not a u32::MAX sentinel record).
   Guarantees preserved: heartbeat never authorizes theft; recovery marker
   visible in every replay; torn data never replayed/re-encoded/ignored.

## Round-2 fixes (post `eve09-review-round2.md` BLOCK)

10. **P1 — facade create shares the namespace rule.**
    `LockedSessionWriter::create_or_recover` new-file branch syncs the
    journal parent directory (`lock::sync_parent`) after the header
    file-sync and before exposing the writer, matching `create_file` /
    `sync_file_and_namespace`. Lock-acquisition parent sync runs before the
    journal dirent exists and cannot cover it; the added call closes the
    first-`Ack::Durable`-on-fresh-file crash window (EVE-08 namespace rule).
11. **P2a — evidence-first on create.** New-file branch validates the sidecar
    via `load_evidence` first; a partial/invalid sidecar refuses, and a
    non-empty orphan intent refuses with `Corrupt("orphan recovery evidence
    with no journal")` without creating the journal (no phantom tails).
    `load_evidence` / `RepairEvidence` are now `pub(crate)` for the facade.
12. **P2b — opacity without trybuild (documented deferral).** `GroupReceipt`
    privacy (`private fields + pub(crate) ctor`) is the type-system guarantee;
    no `trybuild` gate is added because it would pull heavy transitive deps
    incompatible with the offline locked + MSRV 1.75 gates. The existing
    opacity tests plus the commented E0603/E0422 snippet remain the proof,
    now explicitly documented as intentional.
13. **P2c — interleaved replay order tested.** New recovery test appends a
    post-repair record and asserts the exact stream order
    `Record(1), RecoveredTail(10), Record(2)` — tail before the first
    post-repair record — instead of collecting records/notices separately.
    Spec now states the interleaved order plus the create-time namespace rule.

## Test evidence (89 workspace tests, 0 failures; all five gates PASS)

| Area | Tests | What proves |
|---|---|---|
| lock unit (src/lock.rs) | 5 | second-writer refusal with verbatim owner; stale PID/boot identity cannot override live kernel lock; corrupt metadata bounded read + preserved byte-for-byte; child process exit releases lock without unlink (real subprocess); heartbeat round-trips exactly |
| writer integration (tests/writer.rs) | 10 | literal v1 fixture replays under single-byte reads (no probe); v2 header byte layout asserted; every partial v2 header rejected; unknown tag typed; ModeMismatch; relaxed thresholds reopen+enforced, durable vs written high-water distinct; byte threshold + explicit group sync counts; gap rejected without poison; **fsync failure after flush preserves prior durable prefix byte-identically, poisons writer, commit refuses, reopen reconciles**; **locked facade second-writer refusal preserves acknowledged prefix; successor replays dense history**; **facade refuses partial/aligned-invalid sidecars on a clean journal**; **create refuses orphan/partial sidecar without creating the journal; clean create appends durably and replays**; GroupReceipt opacity (only obtainable via append; read-only accessors; no-trybuild deferral documented) |
| recovery integration (tests/recovery.rs) | 5 | torn-final-frame sweep over every cut (truncation to acknowledged prefix, byte-identical file, intent appended, idempotent re-recover, dense resume); corrupt complete frames + failed intent creation refuse without truncation; **interruption between intent and truncation retries with full evidence (sidecar grows to 2 aligned records)**; **interruption between truncation and notice consumption keeps the repair visible in every subsequent replay**; **interleaved order Record(1), Tail, Record(2) with post-repair append** |
| journal (EVE-08 semantics) | 8 | unchanged incl. poison-on-fault, no-reopen-repair, real-file round-trip |
| spine/contracts/envelope/ids (+ wisp-plugin-api, fixtures) | 61 | untouched regressions |

## Evidence

- Gates: `docs/design/reviews/eve09-evidence/gates.log` (PASS×5)
- Traced: `docs/design/reviews/eve09-evidence/gates-traced.log`
- Checksums: `docs/design/reviews/eve09-evidence/sha256.txt` (17 entries, `sha256sum -c` 17/17 OK)
- Review round 1: `docs/design/reviews/eve09-review.md` (BLOCK → all findings fixed)
- Review round 2: `docs/design/reviews/eve09-review-round2.md` (BLOCK P1+P2s → all fixed above)
- Review round 3: `docs/design/reviews/eve09-review-round3.md` (OK, no blockers; P1 create namespace sync, P2a orphan-on-create, P2b no-trybuild deferral, P2c order all verified)
