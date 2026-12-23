# BLOCKERS

## Review

- **Finding: P1 — Session locking is not integrated with session writing or recovery.**
  `SessionWriter` owns only a journal, mode and counters; its constructors neither acquire nor retain a `SessionLock` (`crates/corelib/src/writer.rs:101–131`). `Journal::recover` opens and truncates a pathname without acquiring a lock (`crates/corelib/src/journal.rs:521–550`). An exhaustive `SessionLock` search found acquisition calls only in lock unit tests.
  Consequently, two independently opened `SessionWriter<File>` handles can both reopen the same prefix and acknowledge conflicting next records; the second can overwrite the first writer’s acknowledged bytes. A separately held kernel lock does not prevent these APIs from operating.
  **Smallest fix:** add a locked file facade that acquires the canonical companion lock before opening/scanning the journal and retains it throughout writing/recovery. Preserve explicit exclusive-ownership preconditions for low-level adapters. Its create/reopen paths must also sync the journal namespace. Add a second-*writer* integration test that verifies the acknowledged prefix, not just lock acquisition refusal.

- **Finding: P1 — `GroupDurable` can be fabricated from a flush-only result.**
  Unlike `DurableReceipt`, `Ack::GroupDurable` exposes directly constructible `record` and `through` fields (`crates/corelib/src/writer.rs:90–99`; compare `crates/corelib/src/journal.rs:110–123`).
  A caller can extract the record from `FlushedNotDurable`, obtain its sequence, and construct `GroupDurable` without any sync. This contradicts the explicit “un-fakeable” acknowledgement claim in `docs/design/reviews/eve09-validation.md:25–28`.
  **Smallest fix:** carry a group receipt with private fields and read-only accessors, constructed only after successful sync. Add an external compile-fail test showing that a flushed record cannot become a durable acknowledgement.

- **Finding: P1 — Recovery evidence disappears from the replay API after repair.**
  Recovery writes only a sidecar and returns a notice for the current torn tail (`crates/corelib/src/journal.rs:521–554`). Replay reads only journal records (`:448–479`); no `RecoveredTail` stream notification or sidecar-reading API exists. After truncation followed by a process exit before the returned notice is consumed, subsequent recovery returns `None` and replay gives no recovery notification.
  This contradicts the normative requirement that recovery remain visible in every subsequent replay (`docs/design/session-writer-v0.md:74–79`). The current test explicitly expects only the original record and then no second notice (`crates/corelib/tests/recovery.rs:48–63`).
  **Smallest fix:** persist and expose recovery notifications through replay, either using the specified journal marker or a formally revised sidecar-backed replay contract. Test interruption after truncation but before reopen/notification delivery.

- **Finding: P2 — Recovery intent validation is bypassed on a clean journal.**
  The sidecar is opened and checked only inside `if let Some(notice)` (`crates/corelib/src/journal.rs:523–540`). A complete journal plus a partial `.recovery` file is therefore accepted by `recover`; `reopen_file` also ignores the sidecar (`:591–593`). Existing records are checked only for total length divisible by 32, not magic or field validity.
  This falls short of the stated partial-intent reconciliation barrier (`docs/design/reviews/eve09-validation.md:40–41`).
  **Smallest fix:** validate existing recovery evidence before exposing a recovered file writer, even when scanning finds no torn frame; validate complete records structurally. Add clean-prefix/partial-sidecar and aligned-invalid-sidecar fixtures.

- **Finding: P2 — The normative specification and implementation describe incompatible protocols.**
  `docs/design/session-writer-v0.md:12–46` prescribes `create_new`, PID/boot conjunction takeover and path unlink on Drop; production code uses a persistent kernel-locked inode (`crates/corelib/src/lock.rs:91–130`). The specification’s nine-byte mode extension (`docs/design/session-writer-v0.md:60–66`) also differs from explicit v2 framing with 17-byte mode metadata (`crates/corelib/src/writer.rs:54–86`).
  **Smallest fix:** formally reconcile the normative document with the approved kernel-lock/v2 design. Do **not** restore PID-based takeover or unlink-on-Drop merely to match the stale text. The separate replay-contract failure above still requires resolution.

## Non-blocking notes

- **Correct — No live-lock theft found inside `SessionLock`.** Ownership is granted only by `try_lock_exclusive`; PID, boot and heartbeat do not override it (`crates/corelib/src/lock.rs:108–117`). Renewal failure retains the descriptor and poisons metadata renewal (`:141–151`). There is no production unlink/rename or custom Drop. Corrupt metadata fails closed after kernel acquisition; it cannot steal a live lock.

- **Correct — Sync precedes genuine writer-issued durable results.** Flush-only append advances only written high-water; sync failure leaves durable high-water unchanged and poisons the writer (`crates/corelib/src/journal.rs:362–397`). Group input is bounded and sequence-validated before writes, with one subsequent sync (`:400–429`). Replay rejects pending frames (`:448–456`).

- **Correct — Framing is probe-free and bounded.** Version explicitly selects extension parsing; v1 consumes no metadata bytes, and v2 rejects extensions above 4096 bytes before allocation (`crates/corelib/src/journal.rs:183–222`). Writer metadata enforces exact length, supported tags and nonzero relaxed thresholds (`crates/corelib/src/writer.rs:54–86`).

- **Correct — Recovery orders evidence before destructive I/O.** Read-only planning rejects malformed complete frames; intent write, file sync and directory sync precede truncation (`crates/corelib/src/journal.rs:492–550`). No acknowledged-prefix truncation flaw was found under the exclusive-ownership precondition.

- **Test honesty:** the lock test really launches a subprocess and exits without destructors (`crates/corelib/src/lock.rs:216–235`). Recovery really sweeps every nonempty partial final-frame cut and deterministically blocks intent creation with a directory collision (`crates/corelib/tests/recovery.rs:34–64,94–103`). Writer fsync-failure tests distinguish durable and physical bytes (`crates/corelib/tests/writer.rs:216–254`).
  However, these do not test a crashed *session writer*, interruption between intent/truncation/reopen, or replay refusal while pending. The interrupted-before-truncation path appends another intent on retry; the existing idempotence test covers only completed repair.

- **Evidence limits:** both gate logs report five passing gates and 81 passing tests. Review was read-only; no commands or hash verification were executed. The supervisor should rerun `bash scripts/verify.sh` and, from `docs/design/reviews/eve09-evidence`, `sha256sum -c sha256.txt` after fixes. No exact diff was supplied; findings concern the named current implementation.

- **Fixed:** none; review-only.
- **Merge verdict: BLOCK.** The three P1 findings prevent EVE-09 completion.