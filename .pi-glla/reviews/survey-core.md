## Findings (5)
### [HIGH] [FIX] Quota settlement failure after a successful segment append leaves the in-memory cursor stale
- Location: crates/wisp-core/src/segments.rs:448-464; same pattern at :1037-1051
- Evidence:
  ```
  if let Err(error) = self.ledger.settle(reservation) {
      self.ledger.release(reservation);
      return Err(error);
  }
  self.written_high = Some(event.sequence);
  match &ack {
      Ack::Durable(receipt) => self.high = Some(receipt.sequence()),
      Ack::GroupDurable(receipt) => self.high = Some(receipt.through()),
      Ack::FlushedNotDurable(_) => {}
  }
  ```
- Why it matters: `active.append` can already have made a strict append durable (or a relaxed frame physical), but a fallible quota refresh returns `Err` before `SegmentSet` updates `written_high`, `high`, or summaries. The next append reuses stale sequencing and can fail with `SequenceOrder`; callers also see failure for a committed write.
- Suggested change: update/validate segment state before the fallible settlement, or classify post-append settlement failure as poisoned/reconciliation-required and preserve the physical commit instead of releasing and returning an ordinary append failure.

### [HIGH] [FIX] Segment creation failures strand a newly-created file outside the in-memory set
- Location: crates/wisp-core/src/segments.rs:485-507, :509-515; first segment at :1204-1212
- Evidence:
  ```
  let storage = OpenOptions::new()
      .read(true)
      .write(true)
      .create_new(true)
      .open(&path)?;
  let active = SessionWriter::create_continuing(
  ```
  and the next rollover attempt refuses the same path with:
  ```
  if path.exists() {
      return Err(WriterError::Journal(JournalError::Corrupt(
          "segment file already exists",
      )));
  }
  ```
- Why it matters: if header creation, sync, metadata, or the subsequent setup fails after `create_new`, the file remains but `self.summaries`/`self.active` still describe the old head. A retry refuses the existing path; a crash can leave a partial segment that blocks reopen. The same orphan-file window exists for first-segment creation.
- Suggested change: remove a file created by the failed operation (with parent sync), or stage the segment under a unique temporary name and atomically install it only after complete setup.

### [HIGH] [FIX] `ResyncCursor::catch_up` advances across missing replay sequences
- Location: crates/wisp-core/src/resync.rs:104-115
- Evidence:
  ```
  for event in replayed {
      if event.session != self.session {
          return Err(ResyncError::ForeignSession);
      }
      let above = self.consumed.is_none_or(|at| event.sequence > at);
      let within = durable_high.is_none_or(|high| event.sequence <= high);
      if above && within {
          reducer.reduce(&event);
          self.consumed = Some(event.sequence);
          applied += 1;
      }
  }
  ```
- Why it matters: the public `replayed` iterator is not checked for density. A stream containing sequence 1 then 3 reduces 3 and sets `consumed = 3`; sequence 2 is then permanently skipped. This is a replay-side counterpart to the already-fixed live-gap path.
- Suggested change: require the next contiguous sequence (or return an explicit gap/error) before reducing and advancing; do not trust an arbitrary filtered iterator.

### [MEDIUM] [FIX] Open-time unknown reconciliation swallows every append failure
- Location: crates/wisp-core/src/segments.rs:827-842
- Evidence:
  ```
  if self.append(&raw).is_err() {
      break;
  }
  ```
  followed by:
  ```
  Ok(())
  ```
- Why it matters: quota refusal may be an intentional best-effort case, but I/O errors, sequence errors, corruption, and poisoned storage are also converted into a successful open. The orphan remains without a durable Unknown terminal while the caller receives no recovery error.
- Suggested change: suppress only `QuotaExceeded` (with explicit pending/recovery status) and propagate all other errors, or return a typed partial-reconciliation result.

### [MEDIUM] [FIX] Session-state save can report failure after replacing the state file
- Location: crates/wisp-core/src/session_state.rs:320-331
- Evidence:
  ```
  fs::rename(&tmp, &path).map_err(|error| SessionStateError::Io(error.to_string()))?;
  File::open(&parent)
      .and_then(|dir| dir.sync_all())
      .map_err(|error| SessionStateError::Io(error.to_string()))
  ```
- Why it matters: if directory sync fails after `rename`, the new state is already visible but `save` returns `Err`; cleanup only attempts the now-missing scratch. Callers can retry or roll back based on a false failure, while crash durability is uncertain.
- Suggested change: return a distinct committed-but-not-durable result, or provide a recoverable publication protocol; never present a post-rename failure as an unchanged save.

## Checked and found clean
- `crates/wisp-core/src/journal.rs:179-203` validates session, dense next sequence, and custom provenance before accepting a frame.
- `crates/wisp-core/src/journal.rs:738-779` validates recovery evidence before truncation, syncs the intent and parent, then reopens/reconciles.
- `crates/wisp-core/src/segments.rs:416-441` prevalidates append inputs and reserves quota before rollover or frame I/O.
- `crates/wisp-core/src/snapshots.rs:262-321` reserves before O_EXCL scratch creation, fsyncs, read-back verifies, and renames atomically.
- `crates/wisp-loop/src/lib.rs:671-683` journals the turn marker and commits before counting a turn complete.
- `crates/wisp-core/src/resync.rs:125-158` stops applying live events after a `Lagged` marker; the separate replay gap is Finding 3.

## BLOCKERS
No source blocker. Per instruction, no tests or builds were run; dynamic fault-injection behavior remains unexecuted.

```acceptance-report
{
  "criteriaSatisfied": [{"id":"criterion-1","status":"satisfied","evidence":"Five source-verified scoped findings and clean-invariant checks are reported."}],
  "changedFiles": ["/home/dev/Dev/wisp/.pi-glla/reviews/survey-core.md"],
  "testsAddedOrUpdated": [],
  "commandsRun": [{"command":"read-only source inspection (find/grep/nl)","result":"passed","summary":"Inspected wisp-core journal, segments, snapshots, quota, resync, session_state, and wisp-loop."},{"command":"cargo test/build","result":"not-run","summary":"Explicitly prohibited by the read-only recon task."}],
  "validationOutput": ["All finding locations and quoted lines were read during this run; no test claims are made."],
  "residualRisks": ["Filesystem and storage fault paths were not dynamically exercised because builds/tests were prohibited."],
  "noStagedFiles": true,
  "diffSummary": "Read-only audit report; no production source changes.",
  "reviewFindings": ["5 new scoped findings; no duplicate ledger entries intentionally re-reported."],
  "manualNotes": "Investigation stopped at the requested time limit; areas not reached were broader cross-crate integration behavior outside wisp-core/wisp-loop.",
  "notes": "The pre-existing modified audit ledger was not edited."
}
```
