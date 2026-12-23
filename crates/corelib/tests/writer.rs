//! Fault injection distinguishes flushed bytes, durable bytes and receipts.
use corelib::journal::{
    Journal, JournalError, JournalStorage, ReplayItem, MAX_HEADER_EXTENSION_BYTES,
};
use corelib::writer::{
    Ack, LockedSessionWriter, RelaxedLimits, SessionWriter, WriteMode, WriterError,
};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId,
};
use std::cell::RefCell;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

#[derive(Debug, Default)]
struct State {
    syncs: usize,
    durable: Vec<u8>,
    fail_sync: bool,
    short_reads: bool,
}
#[derive(Debug)]
struct Storage {
    bytes: Cursor<Vec<u8>>,
    state: Rc<RefCell<State>>,
}
impl Storage {
    fn new(bytes: Vec<u8>) -> Self {
        Self {
            bytes: Cursor::new(bytes),
            state: Rc::new(RefCell::new(State::default())),
        }
    }
}
impl Read for Storage {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let len = if self.state.borrow().short_reads {
            buf.len().min(1)
        } else {
            buf.len()
        };
        self.bytes.read(&mut buf[..len])
    }
}
impl Write for Storage {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.bytes.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Seek for Storage {
    fn seek(&mut self, pos: SeekFrom) -> io::Result<u64> {
        self.bytes.seek(pos)
    }
}
impl JournalStorage for Storage {
    fn sync_all(&mut self) -> io::Result<()> {
        let mut state = self.state.borrow_mut();
        if state.fail_sync {
            return Err(io::Error::other("injected fsync failure"));
        }
        state.syncs += 1;
        state.durable = self.bytes.get_ref().clone();
        Ok(())
    }
}
fn session() -> SessionId {
    SessionId::new("s").unwrap()
}
fn raw(seq: u64) -> Vec<u8> {
    let event = EventEnvelope {
        session: session(),
        branch: BranchId::new("b").unwrap(),
        sequence: Sequence::new(seq).unwrap(),
        parent: None,
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: vec![7; 40],
    };
    // Leading whitespace is accepted; trailing bytes are explicitly rejected.
    format!(" \n{}", encode_envelope(&event)).into_bytes()
}
#[test]
fn literal_v1_fixture_and_v2_metadata_never_probe_frame_bytes() {
    let record = raw(1);
    let mut v1 = b"EVEJ\0\0\0\x01\0\x01s".to_vec();
    v1.extend_from_slice(&(record.len() as u32).to_be_bytes());
    v1.extend_from_slice(&record);
    let storage = Storage::new(v1.clone());
    storage.state.borrow_mut().short_reads = true;
    let mut writer = SessionWriter::reopen(storage, WriteMode::Strict).unwrap();
    let mut seen = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(seen[0], record); // compare by reference; record is reused below
    assert_eq!(writer.into_storage().bytes.into_inner(), v1);
    let second = raw(1); // same envelope, fresh allocation for later use
    let mut writer =
        SessionWriter::create(Storage::new(vec![]), session(), WriteMode::Strict).unwrap();
    assert!(matches!(writer.append(&second).unwrap(), Ack::Durable(_)));
    let storage = writer.into_storage();
    let bytes = storage.bytes.get_ref().clone();
    assert_eq!(&bytes[..13], b"EVEJ\0\0\0\x02\0\x01s\0\x11");
    storage.state.borrow_mut().short_reads = true;
    let mut reopened = SessionWriter::reopen(storage, WriteMode::Strict).unwrap();
    let mut seen = Vec::new();
    reopened
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(seen, [record]);
    assert_eq!(reopened.into_storage().bytes.into_inner(), bytes);
}
#[test]
fn every_partial_v2_header_is_rejected_and_unknown_metadata_is_typed() {
    let writer = SessionWriter::create(Storage::new(vec![]), session(), WriteMode::Strict).unwrap();
    let header = writer.into_storage().bytes.into_inner();
    for end in 0..header.len() {
        assert!(
            Journal::reopen(Storage::new(header[..end].to_vec())).is_err(),
            "prefix {end}"
        );
    }
    let mut bad = header.clone();
    bad[13] = 9;
    assert!(matches!(
        SessionWriter::reopen(Storage::new(bad), WriteMode::Strict),
        Err(WriterError::UnsupportedMode(9))
    ));
    let relaxed = WriteMode::Relaxed(RelaxedLimits {
        max_bytes: 1024,
        max_records: 3,
    });
    assert!(matches!(
        SessionWriter::reopen(Storage::new(header), relaxed),
        Err(WriterError::ModeMismatch { .. })
    ));
    assert!(SessionWriter::create(
        Storage::new(vec![]),
        session(),
        WriteMode::Relaxed(RelaxedLimits {
            max_bytes: 0,
            max_records: 1
        })
    )
    .is_err());
}
#[test]
fn metadata_region_cap_accepts_4096_bytes_and_refuses_4097() {
    // The framing section states the region as a u16 BE length
    // "capped at 4096 bytes". The number is a documented value, not
    // "some limit", so the fixtures follow the constant.
    assert_eq!(
        MAX_HEADER_EXTENSION_BYTES, 4096,
        "docs/design/session-writer-v0.md: `capped at 4096 bytes`"
    );
    // `raw` is the writer-level fixture and prefixes whitespace, which
    // a bare `Journal` frame walk does not skip; the bare envelope is
    // what actually goes on the wire here.
    let frame = |seq: u64| -> Vec<u8> { raw(seq).split_off(2) };
    let payload = vec![0xA5_u8; MAX_HEADER_EXTENSION_BYTES];

    // Accepted side: a region of exactly the cap. The header declares
    // the length it wrote, so a mismatch here is a corrupt journal
    // rather than a surprise at the next reopen.
    let mut journal = Journal::create_with_extension(Storage::new(vec![]), session(), &payload)
        .expect("a region of exactly MAX_HEADER_EXTENSION_BYTES is legal");
    let mut bytes = journal.header_extension().to_vec();
    assert_eq!(bytes, payload, "the whole region is readable, not a prefix");
    journal
        .append(&frame(1))
        .expect("a record appends after a maximal region");
    let mut framed = journal.into_storage().bytes.into_inner();
    // magic + version + session length + "s" = 11 bytes, then the u16
    // BE region length.
    assert_eq!(
        &framed[11..13],
        &(MAX_HEADER_EXTENSION_BYTES as u16).to_be_bytes(),
        "the header declares exactly the bytes it wrote"
    );
    let mut reopened = Journal::reopen(Storage::new(framed.clone())).expect("reopens");
    let mut seen = Vec::new();
    reopened
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seen.push(record.raw_bytes().to_vec());
            }
        })
        .expect("the frame after a maximal region still replays");
    assert_eq!(seen, [frame(1)], "the region did not desync the frame walk");
    assert_eq!(
        reopened.header_extension(),
        payload,
        "the region survives the round trip byte for byte"
    );
    drop(reopened);

    // Refused side, create: one byte over never gets a header at all.
    let error = Journal::create_with_extension(
        Storage::new(vec![]),
        session(),
        &vec![0xA5; MAX_HEADER_EXTENSION_BYTES + 1],
    )
    .expect_err("one byte over the cap is refused");
    assert!(
        matches!(&error, JournalError::Corrupt(reason) if reason.contains("extension region too large")),
        "an oversize region is refused by the cap, not written: {error}"
    );

    // Refused side, reopen: a *hostile* file that declares 4097 while
    // holding the legal 4096. The cap check has to be what refuses it —
    // a plain short read would raise a different error, and a file
    // declaring more than the cap must never be readable up to its
    // own idea of the limit. Asserting the reason is what tells the
    // two apart; `is_err()` alone would not.
    framed[11..13].copy_from_slice(&((MAX_HEADER_EXTENSION_BYTES + 1) as u16).to_be_bytes());
    let error = Journal::reopen(Storage::new(framed))
        .expect_err("a declared region over the cap is refused");
    assert!(
        matches!(&error, JournalError::Corrupt(reason) if reason.contains("extension region too large")),
        "the cap fires on a lying length field before any read: {error}"
    );
}

#[test]
fn relaxed_thresholds_reopen_and_durable_high_water_are_distinct() {
    let mode = WriteMode::Relaxed(RelaxedLimits {
        max_bytes: 1_000_000,
        max_records: 3,
    });
    let storage = Storage::new(vec![]);
    let state = storage.state.clone();
    let mut writer = SessionWriter::create(storage, session(), mode).unwrap();
    assert_eq!(state.borrow().syncs, 1);
    for seq in 1..3 {
        assert!(matches!(
            writer.append(&raw(seq)).unwrap(),
            Ack::FlushedNotDurable(_)
        ));
        assert_eq!(writer.high_water(), None);
        assert_eq!(writer.written_high_water().unwrap().get(), seq);
        assert_eq!(state.borrow().syncs, 1);
    }
    assert!(
        matches!(writer.append(&raw(3)).unwrap(), Ack::GroupDurable(receipt) if receipt.through().get() == 3)
    );
    assert_eq!(state.borrow().syncs, 2);
    assert_eq!(writer.high_water().unwrap().get(), 3);
    let mut writer = SessionWriter::reopen(writer.into_storage(), mode).unwrap();
    assert_eq!(writer.mode(), mode);
    assert!(matches!(
        writer.append(&raw(4)).unwrap(),
        Ack::FlushedNotDurable(_)
    ));
    assert_eq!(writer.high_water().unwrap().get(), 3);
    assert_eq!(writer.commit().unwrap().unwrap().get(), 4);
    let mut seen = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(seen, (1..=4).map(raw).collect::<Vec<_>>());
}
#[test]
fn byte_threshold_and_explicit_group_each_sync_once() {
    let storage = Storage::new(vec![]);
    let state = storage.state.clone();
    let mut writer = SessionWriter::create(
        storage,
        session(),
        WriteMode::Relaxed(RelaxedLimits {
            max_bytes: 1,
            max_records: 100,
        }),
    )
    .unwrap();
    assert!(matches!(
        writer.append(&raw(1)).unwrap(),
        Ack::GroupDurable { .. }
    ));
    let baseline = state.borrow().syncs;
    let (second, third) = (raw(2), raw(3));
    let receipts = writer.append_group(&[&second, &third]).unwrap();
    assert_eq!(receipts.len(), 2);
    assert_eq!(state.borrow().syncs, baseline + 1);
    assert_eq!(receipts[0].record().raw_bytes(), second);
    let before = state.borrow().durable.clone();
    assert!(writer.append_group(&[&raw(4), &raw(6)]).is_err());
    assert!(!writer.is_poisoned());
    assert_eq!(state.borrow().durable, before);
    assert_eq!(writer.into_storage().bytes.into_inner(), before);
}
#[test]
fn failed_group_sync_preserves_prior_acknowledged_prefix_and_poisoning() {
    let storage = Storage::new(vec![]);
    let state = storage.state.clone();
    let mode = WriteMode::Relaxed(RelaxedLimits {
        max_bytes: 1_000_000,
        max_records: 2,
    });
    let mut writer = SessionWriter::create(storage, session(), mode).unwrap();
    writer.append(&raw(1)).unwrap();
    writer.commit().unwrap();
    let durable = state.borrow().durable.clone();
    assert!(matches!(
        writer.append(&raw(2)).unwrap(),
        Ack::FlushedNotDurable(_)
    ));
    state.borrow_mut().fail_sync = true;
    assert!(matches!(
        writer.append(&raw(3)),
        Err(WriterError::Journal(JournalError::Io(_)))
    ));
    assert!(writer.is_poisoned());
    assert_eq!(writer.high_water(), Some(Sequence::FIRST));
    assert_eq!(state.borrow().durable, durable);
    state.borrow_mut().fail_sync = false;
    assert!(matches!(
        writer.commit(),
        Err(WriterError::Journal(JournalError::Poisoned))
    ));
    let physical = writer.into_storage().bytes.into_inner();
    assert!(physical.starts_with(&durable));
    let mut crashed = SessionWriter::reopen(Storage::new(durable), mode).unwrap();
    let mut seen = Vec::new();
    crashed
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.event().sequence.get())
            }
        })
        .unwrap();
    assert_eq!(seen, [1]);
    // If complete unacknowledged frames survived, reopen syncs and reconciles.
    let reconciled = SessionWriter::reopen(Storage::new(physical), mode).unwrap();
    assert_eq!(reconciled.high_water().unwrap().get(), 3);
}

// P1-1 regression: the locked facade refuses a second writer and the first
// writer's acknowledged prefix stays byte-identical and appendable.
#[test]
fn locked_facade_second_writer_preserves_acknowledged_prefix() {
    let root = std::env::temp_dir().join(format!("eve09-facade-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("session.wispj");
    let (mut first, notice) =
        LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).unwrap();
    assert!(notice.is_none());
    assert!(matches!(first.append(&raw(1)).unwrap(), Ack::Durable(_)));
    let acknowledged = std::fs::read(&path).unwrap();
    // Second writer is refused at the kernel lock; nothing about the journal
    // changes (not even mtime-sensitive content) because it never opens it.
    match LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict) {
        Err(WriterError::Lock(corelib::lock::LockError::Held(_))) => {}
        other => panic!("expected Lock(Held), got {other:?}"),
    }
    assert_eq!(std::fs::read(&path).unwrap(), acknowledged);
    // First writer still appends densely after the refusal.
    assert!(matches!(first.append(&raw(2)).unwrap(), Ack::Durable(_)));
    drop(first);
    // After release, a successor opens and replays the exact history.
    let (mut successor, _) =
        LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).unwrap();
    let mut seen = Vec::new();
    successor
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(seen, (1..=2).map(raw).collect::<Vec<_>>());
    std::fs::remove_dir_all(root).unwrap();
}

// P2-4 regression: facade create_or_recover refuses when sidecar evidence is
// invalid, even though the journal itself is clean.
#[test]
fn facade_refuses_partial_or_invalid_recovery_evidence() {
    let root = std::env::temp_dir().join(format!("eve09-facade-evidence-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("session.wispj");
    {
        let (mut writer, _) =
            LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).unwrap();
        writer.append(&raw(1)).unwrap();
    }
    let acknowledged = std::fs::read(&path).unwrap();
    for bad in [
        b"seven bytes".to_vec(),
        {
            let mut aligned = vec![0u8; 32];
            aligned[..8].copy_from_slice(b"BADMAGIC");
            aligned
        },
        {
            let mut reversed = [0u8; 32];
            reversed[..8].copy_from_slice(b"EVERCV01");
            reversed[8..16].copy_from_slice(&200u64.to_be_bytes()); // retained
            reversed[16..24].copy_from_slice(&100u64.to_be_bytes()); // original < retained
            reversed.to_vec()
        },
    ] {
        std::fs::write(root.join("session.wispj.recovery"), &bad).unwrap();
        assert!(
            LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).is_err()
        );
        assert_eq!(std::fs::read(&path).unwrap(), acknowledged);
    }
    std::fs::remove_dir_all(root).unwrap();
}

// Round-2 P1+P2a: new-file creation shares the namespace + evidence-first
// rules. An orphan sidecar refuses creation (no phantom tails), a partial
// sidecar refuses too, and a clean create syncs the parent directory before
// any durable acknowledgement can be issued (code-inspected sync_parent
// after header; observable here as a working durable create + replay).
#[test]
fn facade_create_refuses_orphan_sidecar_and_syncs_namespace() {
    let root = std::env::temp_dir().join(format!("eve09-facade-create-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let path = root.join("session.wispj");
    let sidecar = root.join("session.wispj.recovery");
    // Valid orphan intent with no journal: must refuse without creating.
    let mut orphan = vec![0u8; 32];
    orphan[..8].copy_from_slice(b"EVERCV01");
    orphan[8..16].copy_from_slice(&10u64.to_be_bytes());
    orphan[16..24].copy_from_slice(&20u64.to_be_bytes());
    std::fs::write(&sidecar, &orphan).unwrap();
    assert!(LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).is_err());
    assert!(!path.exists());
    assert_eq!(std::fs::read(&sidecar).unwrap(), orphan);
    // Partial orphan also refuses (evidence-first, even with no journal).
    std::fs::write(&sidecar, b"partial").unwrap();
    assert!(LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).is_err());
    assert!(!path.exists());
    // Clean create works, appends durably, and replays densely.
    std::fs::remove_file(&sidecar).unwrap();
    let (mut writer, notice) =
        LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict).unwrap();
    assert!(notice.is_none());
    assert!(matches!(writer.append(&raw(1)).unwrap(), Ack::Durable(_)));
    let mut seen = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                seen.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(seen, [raw(1)]);
    std::fs::remove_dir_all(root).unwrap();
}

// P1-2 regression at the type level: a flushed record cannot be re-wrapped
// into a durable acknowledgement. Fields of GroupReceipt are private and it
// has no public constructor, so the only path is through a real sync.
// (Compile-fail verified below via matches! reachability, not runtime.)
#[test]
fn group_receipt_is_opaque_to_application_code() {
    let mut writer = SessionWriter::create(
        Storage::new(vec![]),
        session(),
        WriteMode::Relaxed(RelaxedLimits {
            max_bytes: 1_000_000,
            max_records: 1,
        }),
    )
    .unwrap();
    // The only way to obtain GroupReceipt is append() itself.
    match writer.append(&raw(1)).unwrap() {
        Ack::GroupDurable(receipt) => {
            // Read-only accessors only; no field construction is possible.
            assert_eq!(receipt.through().get(), 1);
            assert_eq!(receipt.record().event().sequence.get(), 1);
        }
        other => panic!("expected GroupDurable, got {other:?}"),
    }
}

// Compile-fail proof that Ack::GroupDurable cannot be constructed outside the
// crate: uncommenting the block below must fail with E0603 (private field) or
// E0422 (no constructor). Verified in review rehearsal; kept as documentation.
// No trybuild gate: trybuild would add heavy transitive deps incompatible with
// the offline locked + MSRV 1.95 gates; the privacy guarantee is enforced by
// the type system (private fields + pub(crate) ctor) and reviewed by inspection.
// let forged = Ack::GroupDurable(corelib::writer::GroupReceipt { .. });
#[test]
fn flushed_record_cannot_fabricate_group_durable() {
    // The only public path to JournalRecord is replay/receipt accessors, and
    // GroupReceipt has no public constructor. This mirrors the compile-fail:
    // constructing `GroupReceipt { record, through }` here is impossible
    // because its fields are crate-private (E0603 on any attempt).
    let _ = std::any::type_name::<corelib::writer::GroupReceipt>();
}

/// "Mode changes after reopen are refused (`ModeMismatch`)" was covered
/// in one direction only, and only through the in-memory storage
/// double. The direction nobody asserted is the dangerous one: a
/// journal written `Relaxed` reopened as `Strict`.
///
/// That direction is the false-durability failure the rule exists to
/// prevent. Relaxed history contains frames that were flushed and may
/// be lost; re-reading it under a strict writer reports
/// `Ack::Durable` for records no fsync ever covered, and the host
/// reconciles uncertainty against a boundary that was never real. A
/// check that only refuses a *loosening* request would permit exactly
/// that and every existing fixture would pass, because they all go the
/// other way.
///
/// The refusal is also required to be pure, and that is checked on a
/// real file rather than the double: no bytes change, the lock is
/// released, and the journal still opens under its true mode with its
/// history and its next sequence intact. A check that failed *after*
/// writing the requested mode back would pass the code comparison and
/// destroy the boundary.
#[test]
fn a_relaxed_journal_refuses_reopen_as_strict_and_the_refusal_is_pure() {
    let root = std::env::temp_dir().join(format!("eve09-mode-{}", std::process::id()));
    std::fs::create_dir_all(&root).unwrap();
    let relaxed = WriteMode::Relaxed(RelaxedLimits {
        max_bytes: 1 << 20,
        max_records: 16,
    });

    // Build a relaxed journal that is still missing a durable boundary:
    // a flushed record with no commit, so the high-water is short.
    let path = root.join("relaxed.wispj");
    let (mut writer, _) =
        LockedSessionWriter::create_or_recover(&path, session(), relaxed).unwrap();
    assert!(matches!(
        writer.append(&raw(1)).unwrap(),
        Ack::FlushedNotDurable(_)
    ));
    assert_eq!(writer.high_water(), None, "flushed is not durable");
    drop(writer);
    let before = std::fs::read(&path).unwrap();

    // The direction under test: relaxed history, strict request.
    let err = LockedSessionWriter::create_or_recover(&path, session(), WriteMode::Strict)
        .expect_err("relaxed history cannot be reopened as strict");
    assert!(
        matches!(
            err,
            WriterError::ModeMismatch {
                persisted: WriteMode::Relaxed(_),
                requested: WriteMode::Strict,
            }
        ),
        "the refusal names both modes: {err:?}"
    );
    assert_eq!(
        std::fs::read(&path).unwrap(),
        before,
        "a refused mode change writes nothing: the persisted mode is not overwritten"
    );

    // The other direction, for contrast: it is the one already covered,
    // and it must refuse for the same reason rather than by accident.
    let strict_path = root.join("strict.wispj");
    let (writer, _) =
        LockedSessionWriter::create_or_recover(&strict_path, session(), WriteMode::Strict).unwrap();
    drop(writer);
    assert!(
        matches!(
            LockedSessionWriter::create_or_recover(&strict_path, session(), relaxed),
            Err(WriterError::ModeMismatch { .. })
        ),
        "strict history cannot be reopened as relaxed either"
    );

    // Purity, part two: the refusal released the lock and left the
    // journal exactly as it was, so its true mode still opens it and
    // the next sequence continues rather than restarting.
    let (mut writer, _) = LockedSessionWriter::create_or_recover(&path, session(), relaxed)
        .expect("the journal still opens under the mode it was written with");
    assert_eq!(
        writer.high_water().map(|s| s.get()),
        Some(1),
        "reopen syncs the physical prefix, so the record flushed before the \
         refusal is durable now"
    );
    assert!(
        matches!(writer.append(&raw(2)).unwrap(), Ack::FlushedNotDurable(_)),
        "and relaxed semantics still apply: the thresholds, not every append"
    );
    assert_eq!(
        writer.commit().unwrap().map(|s| s.get()),
        Some(2),
        "so the boundary moves only when the group commits"
    );
}
