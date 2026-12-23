//! Explicit journal operations; no sleeps, real sessions or external effects.
use corelib::journal::{Journal, JournalError, JournalStorage, ReplayItem};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId, Spine, SpineEvent, SpineLimits, SubscriberLimits,
};
use std::cell::RefCell;
use std::io::{self, Cursor, Read, Seek, SeekFrom, Write};
use std::rc::Rc;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    PartialWrite,
    Flush,
    Sync,
    Read,
}
#[derive(Debug)]
struct State {
    fault: Fault,
    durable: Vec<u8>,
    syncs: usize,
    writes: usize,
}
#[derive(Debug)]
struct Storage {
    bytes: Cursor<Vec<u8>>,
    state: Rc<RefCell<State>>,
}
impl Storage {
    fn new() -> Self {
        Self {
            bytes: Cursor::new(vec![]),
            state: Rc::new(RefCell::new(State {
                fault: Fault::None,
                durable: vec![],
                syncs: 0,
                writes: 0,
            })),
        }
    }
}
fn failure() -> io::Error {
    io::Error::other("injected storage fault")
}
impl Read for Storage {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.state.borrow().fault == Fault::Read {
            return Err(failure());
        }
        self.bytes.read(buf)
    }
}
impl Write for Storage {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut state = self.state.borrow_mut();
        state.writes += 1;
        if state.fault == Fault::PartialWrite {
            // Physical prefix mutation followed by failure, not an atomic mock.
            self.bytes.write_all(&buf[..buf.len().min(2)])?;
            return Err(failure());
        }
        self.bytes.write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.state.borrow().fault == Fault::Flush {
            Err(failure())
        } else {
            Ok(())
        }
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
        if state.fault == Fault::Sync {
            return Err(failure());
        }
        state.syncs += 1;
        state.durable = self.bytes.get_ref().clone();
        Ok(())
    }
}
fn session() -> SessionId {
    SessionId::new("s").unwrap()
}
fn event(seq: u64, branch: &str, parent: Option<u64>) -> EventEnvelope {
    EventEnvelope {
        session: session(),
        branch: BranchId::new(branch).unwrap(),
        sequence: Sequence::new(seq).unwrap(),
        parent: parent.map(|n| Sequence::new(n).unwrap()),
        kind: EventKind::Custom,
        call: None,
        plugin: Some(PluginId::new("custom.ns").unwrap()),
        schema: SchemaVersion::V0,
        payload: (0..=255).collect(),
    }
}
fn raw(seq: u64, branch: &str, parent: Option<u64>) -> Vec<u8> {
    let encoded = encode_envelope(&event(seq, branch, parent));
    // Noncanonical whitespace and unknown metadata would be lost by re-encoding.
    format!(
        " \n{{\"extension\":{{\"version\":7,\"opaque\":[true,1.20e2]}}, {}",
        &encoded[1..]
    )
    .into_bytes()
}

#[test]
fn original_custom_bytes_branch_parent_and_dense_order_survive_reopen() {
    let storage = Storage::new();
    let state = storage.state.clone();
    let mut journal = Journal::create(storage, session()).unwrap();
    let records = [
        raw(1, "main", None),
        raw(2, "fork", Some(1)),
        raw(3, "main", Some(1)),
    ];
    for (index, bytes) in records.iter().enumerate() {
        let receipt = journal.append(bytes).unwrap();
        assert_eq!(receipt.sequence().get(), index as u64 + 1);
        assert_eq!(receipt.record().raw_bytes(), bytes);
        // Ack means physical sync happened, not just flush or memory admission.
        assert!(state.borrow().durable.ends_with(bytes));
        assert_eq!(state.borrow().syncs, index + 2);
    }
    let mut journal = Journal::reopen(journal.into_storage()).unwrap();
    assert_eq!(journal.high_water(), Some(Sequence::new(3).unwrap()));
    let mut seen = vec![];
    journal
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                seen.push((record.raw_bytes().to_vec(), record.event().clone()))
            }
        })
        .unwrap();
    assert_eq!(
        seen.iter().map(|r| r.0.clone()).collect::<Vec<_>>(),
        records
    );
    assert_eq!(seen[1].1.branch, BranchId::new("fork").unwrap());
    assert_eq!(seen[1].1.parent, Some(Sequence::FIRST));
    assert_eq!(seen[2].1.branch, BranchId::new("main").unwrap());
    assert_eq!(seen[0].1.payload, (0..=255).collect::<Vec<_>>());
    assert_eq!(seen[0].1.plugin, Some(PluginId::new("custom.ns").unwrap()));
    // Replay restores the append boundary; original history remains intact.
    journal.append(&raw(4, "fork", Some(2))).unwrap();
    let mut replayed = vec![];
    journal
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                replayed.push(r.event().sequence.get())
            }
        })
        .unwrap();
    assert_eq!(replayed, vec![1, 2, 3, 4]);
}

#[test]
fn validation_rejections_do_not_write_acknowledge_or_poison() {
    let storage = Storage::new();
    let state = storage.state.clone();
    let mut journal = Journal::create(storage, session()).unwrap();
    let baseline = state.borrow().writes;
    assert!(matches!(
        journal.append(&raw(2, "main", None)),
        Err(JournalError::SequenceOrder)
    ));
    let mut wrong = event(1, "main", None);
    wrong.session = SessionId::new("other").unwrap();
    assert!(matches!(
        journal.append(encode_envelope(&wrong).as_bytes()),
        Err(JournalError::ForeignSession)
    ));
    wrong = event(1, "main", Some(1));
    assert!(matches!(
        journal.append(encode_envelope(&wrong).as_bytes()),
        Err(JournalError::Envelope(_))
    ));
    wrong = event(1, "main", None);
    wrong.plugin = None;
    assert!(matches!(
        journal.append(encode_envelope(&wrong).as_bytes()),
        Err(JournalError::MissingPlugin)
    ));
    assert!(matches!(
        journal.append(b"broken"),
        Err(JournalError::Envelope(_))
    ));
    assert!(matches!(
        journal.append(&vec![b' '; 1_048_577]),
        Err(JournalError::RecordSize)
    ));
    assert!(matches!(journal.append(b""), Err(JournalError::RecordSize)));
    assert_eq!(state.borrow().writes, baseline);
    assert_eq!(journal.high_water(), None);
    assert!(!journal.is_poisoned());
    assert_eq!(
        journal.append(&raw(1, "main", None)).unwrap().sequence(),
        Sequence::FIRST
    );
    assert!(matches!(
        journal.append(&raw(1, "main", None)),
        Err(JournalError::SequenceOrder)
    ));
}

#[test]
fn write_flush_sync_failures_never_ack_or_publish_and_poison_writer() {
    for fault in [Fault::PartialWrite, Fault::Flush, Fault::Sync] {
        let storage = Storage::new();
        let state = storage.state.clone();
        let mut journal = Journal::create(storage, session()).unwrap();
        journal.append(&raw(1, "main", None)).unwrap();
        let durable_prefix = state.borrow().durable.clone();
        let mut spine = Spine::new(session(), SpineLimits::default());
        let token = spine
            .subscribe(SubscriberLimits {
                max_messages: 8,
                max_bytes: 4096,
            })
            .unwrap();
        state.borrow_mut().fault = fault;
        assert!(matches!(
            journal.append_and_publish(&raw(2, "fork", Some(1)), &mut spine),
            Err(JournalError::Io(_))
        ));
        assert!(journal.is_poisoned());
        assert_eq!(journal.high_water(), Some(Sequence::FIRST));
        assert_eq!(spine.high_water(), None);
        assert!(spine.drain(&token).unwrap().0.is_empty());
        assert_eq!(state.borrow().durable, durable_prefix);
        state.borrow_mut().fault = Fault::None;
        assert!(matches!(
            journal.append(&raw(2, "main", Some(1))),
            Err(JournalError::Poisoned)
        ));
        // A crash model retains only the prior synced prefix, never the failed ack.
        let mut storage = journal.into_storage();
        assert!(storage.bytes.get_ref().starts_with(&durable_prefix));
        storage.bytes = Cursor::new(durable_prefix);
        let mut recovered = Journal::reopen(storage).unwrap();
        let mut sequences = vec![];
        recovered
            .replay(|item| {
                if let ReplayItem::Record(r) = item {
                    sequences.push(r.event().sequence.get())
                }
            })
            .unwrap();
        assert_eq!(sequences, vec![1]);
    }
}

#[test]
fn successful_sync_precedes_live_delivery_and_live_failure_keeps_receipt() {
    let storage = Storage::new();
    let state = storage.state.clone();
    let mut journal = Journal::create(storage, session()).unwrap();
    let mut spine = Spine::new(session(), SpineLimits::default());
    let token = spine
        .subscribe(SubscriberLimits {
            max_messages: 8,
            max_bytes: 4096,
        })
        .unwrap();
    let bytes = raw(1, "main", None);
    let result = journal.append_and_publish(&bytes, &mut spine).unwrap();
    assert_eq!(result.live, Ok(0));
    assert!(state.borrow().durable.ends_with(&bytes));
    assert_eq!(
        spine.drain(&token).unwrap().0,
        vec![SpineEvent::Event(event(1, "main", None))]
    );
    spine.close();
    let result = journal
        .append_and_publish(&raw(2, "main", Some(1)), &mut spine)
        .unwrap();
    assert_eq!(result.durable.sequence().get(), 2);
    assert_eq!(result.live, Err(corelib::SpineError::Closed));
    assert_eq!(journal.high_water().unwrap().get(), 2);
}

#[test]
fn complete_unacknowledged_tail_is_reconciled_not_auto_retried() {
    let storage = Storage::new();
    let state = storage.state.clone();
    let mut journal = Journal::create(storage, session()).unwrap();
    state.borrow_mut().fault = Fault::Sync;
    assert!(journal.append(&raw(1, "main", None)).is_err());
    state.borrow_mut().fault = Fault::None;
    let mut reopened = Journal::reopen(journal.into_storage()).unwrap();
    assert_eq!(reopened.high_water(), Some(Sequence::FIRST));
    assert!(matches!(
        reopened.append(&raw(1, "main", None)),
        Err(JournalError::SequenceOrder)
    ));
}

#[test]
fn malformed_versions_lengths_tails_and_order_refuse_reopen_without_repair() {
    let journal = Journal::create(Storage::new(), session()).unwrap();
    let header = journal.into_storage().bytes.into_inner();
    let first = raw(1, "main", None);
    let mut valid = header.clone();
    valid.extend_from_slice(&(first.len() as u32).to_be_bytes());
    valid.extend_from_slice(&first);
    for end in 0..valid.len() {
        if end == header.len() {
            continue;
        } // Header-only journal is valid.
        let mut storage = Storage::new();
        storage.bytes = Cursor::new(valid[..end].to_vec());
        assert!(Journal::reopen(storage).is_err(), "truncated at {end}");
    }
    for bad in [0u32, 1_048_577] {
        let mut storage = Storage::new();
        let mut bytes = header.clone();
        bytes.extend_from_slice(&bad.to_be_bytes());
        storage.bytes = Cursor::new(bytes);
        assert!(matches!(
            Journal::reopen(storage),
            Err(JournalError::RecordSize)
        ));
    }
    let mut storage = Storage::new();
    let mut bytes = valid.clone();
    bytes[7] = 3; // v2 is now explicit; v3 remains unsupported.
    storage.bytes = Cursor::new(bytes);
    assert!(matches!(
        Journal::reopen(storage),
        Err(JournalError::FormatVersion(3))
    ));
    let mut storage = Storage::new();
    let mut bytes = valid;
    bytes.extend_from_slice(&(first.len() as u32).to_be_bytes());
    bytes.extend_from_slice(&first);
    storage.bytes = Cursor::new(bytes);
    assert!(matches!(
        Journal::reopen(storage),
        Err(JournalError::SequenceOrder)
    ));
}

#[test]
fn create_refuses_existing_history_and_replay_io_failure_poisoning_is_explicit() {
    let mut storage = Storage::new();
    storage.bytes = Cursor::new(b"existing".to_vec());
    assert!(matches!(
        Journal::create(storage, session()),
        Err(JournalError::NotEmpty)
    ));
    let storage = Storage::new();
    let state = storage.state.clone();
    let mut journal = Journal::create(storage, session()).unwrap();
    journal.append(&raw(1, "main", None)).unwrap();
    state.borrow_mut().fault = Fault::Read;
    assert!(matches!(
        journal.replay(|_| panic!("must not visit")),
        Err(JournalError::Io(_))
    ));
    assert!(journal.is_poisoned());
}

#[test]
fn real_file_round_trip_reopen_and_create_new_preserve_original_bytes() {
    // Private fixture directory; only these files are removed by this test.
    let root = std::env::temp_dir().join(format!("eve08-journal-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    struct Cleanup(std::path::PathBuf);
    impl Drop for Cleanup {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    let _cleanup = Cleanup(root.clone());
    let path = root.join("session.wispj");
    let records = [raw(1, "main", None), raw(2, "branch", Some(1))];
    {
        let mut journal = Journal::create_file(&path, session()).unwrap();
        for record in &records {
            journal.append(record).unwrap();
        }
    }
    let original_file = std::fs::read(&path).unwrap();
    assert!(Journal::create_file(&path, session()).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), original_file);
    // Reopen also syncs the directory entry (reviewer P1: an earlier failed
    // create must not yield append acknowledgements for an unregistered
    // namespace entry). Reopening an existing file is the deterministic
    // stand-in for that failed-creation lifecycle.
    let mut journal = Journal::reopen_file(&path).unwrap();
    let mut replayed = vec![];
    journal
        .replay(|item| {
            if let ReplayItem::Record(r) = item {
                replayed.push(r.raw_bytes().to_vec())
            }
        })
        .unwrap();
    assert_eq!(replayed, records);
    drop(journal);
    assert_eq!(std::fs::read(&path).unwrap(), original_file);
}
