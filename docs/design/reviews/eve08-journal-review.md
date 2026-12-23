## Review

Independent read-only EVE-08 acceptance rehearsal of the named source, tests, contracts, architecture persistence section, and evidence files. No Git baseline was available. No files were changed; no tests, commands, or checksum verification were run.

- **Correct — typed, versioned, raw-byte persistence:** `crates/corelib/src/journal.rs:174–220` validates the header and bounded length frames. Records retain their original bytes rather than re-encoding decoded envelopes (`journal.rs:85–97,286–295`). The round-trip test exercises leading/internal whitespace, unknown metadata, all payload byte values, provenance, branch, parent, and order (`crates/corelib/tests/journal.rs:106–156`).

- **Correct — sequence and parent invariants:** `journal.rs:136–160` requires dense, session-wide allocation beginning at one and custom plugin provenance. The codec rejects zero or non-earlier parents (`crates/corelib/src/envelope.rs:532–533,587–590`); therefore an accepted parent exists in the dense same-session prefix. Sequence advancement is checked, not wrapping (`crates/corelib/src/versioning.rs:36–41`). Full branch-head policy is explicitly deferred (`docs/design/session-journal-v0.md:28–33`).

- **Correct — append acknowledgement and fan-out order:** `journal.rs:282–311` validates before storage mutation, poisons before the first write, flushes and syncs before advancing high-water or constructing a receipt, and only then publishes. Live errors remain separate from durable success. Failure tests assert no receipt, unchanged durable high-water, no live delivery, and continued poisoning (`crates/corelib/tests/journal.rs:208–248`).

- **Correct — fail-closed replay and bounded streaming:** `journal.rs:198–220,246–254,317–339` reads one bounded frame at a time, rejects incomplete/invalid histories, and checks replay against durable high-water. Replay errors or callback unwinding leave the writer poisoned by construction. A complete unacknowledged tail is validated and synced on reopen rather than automatically retried (`crates/corelib/tests/journal.rs:280–293`).

- **Correct — scoped claims:** Exclusive ownership and honest storage-adapter durability are explicit preconditions. Locking, torn-frame repair, quota/rollover, full branch policy, and journal-to-live resynchronization are not claimed implemented (`docs/design/session-journal-v0.md:3–7,21–24,69–75`; `docs/design/reviews/eve08-validation.md:27–37`). Length framing preserves codec-accepted whitespace; the codec still intentionally rejects trailing whitespace (`envelope.rs:577–580`; `docs/design/core-contracts.md:51–57`).

### Finding: P1 — Reopen can acknowledge a journal whose directory entry was never durably established

**Location:** `crates/corelib/src/journal.rs:351–362`.

**Evidence:** `create_file` creates and syncs the file/header before attempting parent-directory sync. If opening or syncing that directory fails, it returns an error but leaves a complete, valid file. `reopen_file` subsequently performs only `Self::reopen`, which validates and syncs the file itself (`journal.rs:246–254`); it never syncs the parent directory. Subsequent appends can therefore return durable receipts without resolving the failed namespace durability step.

**Source-derived reproduction — unexecuted:**
1. In an existing durable directory, create a new journal; file/header sync succeeds, but parent-directory sync fails.
2. Retain the valid file and reopen it through `reopen_file`, as the API permits.
3. Append successfully.
4. Under filesystem semantics requiring directory sync for a newly created filename, the receipt does not establish that the journal remains reachable after a crash.

This does not require a concurrent writer, malicious adapter, or torn-tail repair. It is a valid-file lifecycle gap in the durability acknowledgement contract. The real-file test covers successful creation and reopen, but not this failed-creation path (`crates/corelib/tests/journal.rs:361–393`).

**Smallest fix:** Sync the parent directory before `reopen_file` returns a usable journal, propagating failure without exposing the writer. Reuse the creation-path parent resolution and add deterministic coverage for reopening after failed namespace sync.

### Evidence assessment

Both supplied logs record all five gates passing. The traced log identifies the exact per-gate commands:
- fmt: `docs/design/reviews/eve08-evidence/gates-traced.log:19–21`
- check: `:30–33`
- clippy with `-D warnings`: `:42–45`
- workspace tests: `:54–216`
- MSRV 1.75.0 check: `:225–228`

The recorded nonzero test totals sum to **69**, including **eight journal tests** (`gates-traced.log:101–113`). The self-check hypothesis of a currently failing Clippy gate is not supported: both final logs show PASS; the validation document describes the earlier warning as fixed.

`sha256.txt` lists current-state provenance, not historical proof. I inspected the manifest but did **not** recompute hashes or verify that the logged runs correspond to the currently read bytes. Fresh gate execution and `sha256sum -c docs/design/reviews/eve08-evidence/sha256.txt` remain supervisor-side verification steps.

- **Fixed:** None; read-only review.
- **Merge verdict: BLOCK** pending the namespace-durability correction. The remaining inspected EVE-08 acceptance behavior is supported by source and supplied evidence.

## BLOCKERS

- **P1:** `reopen_file` must establish parent-directory durability before allowing successful append acknowledgements after an incomplete creation lifecycle (`crates/corelib/src/journal.rs:351–362`).