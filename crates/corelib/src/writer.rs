//! Explicit durability metadata and bounded group commit over the journal.
//! Generic storage must be exclusively owned; [`LockedSessionWriter`] is the
//! file facade that acquires and retains the kernel session lock.
use crate::journal::{
    Journal, JournalError, JournalRecord, JournalStorage, RecoveryNotice, ReplayItem,
};
use crate::lock::SessionLock;
use crate::{Sequence, SessionId};
use std::path::{Path, PathBuf};

/// On-disk durability policy. Both relaxed thresholds are persisted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WriteMode {
    Strict,
    Relaxed(RelaxedLimits),
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RelaxedLimits {
    pub max_bytes: u64,
    pub max_records: u64,
}
#[derive(Debug)]
pub enum WriterError {
    Journal(JournalError),
    /// Filesystem error outside the journal abstraction (e.g. creation).
    Io(std::io::Error),
    UnsupportedMode(u8),
    InvalidMetadata,
    Lock(crate::lock::LockError),
    ModeMismatch {
        persisted: WriteMode,
        requested: WriteMode,
    },
    /// Budget refusal: counted usage plus reservations plus `requested`
    /// would exceed the session budget. Raised before any I/O.
    QuotaExceeded {
        requested: u64,
        available: u64,
    },
}
impl From<JournalError> for WriterError {
    fn from(error: JournalError) -> Self {
        Self::Journal(error)
    }
}
impl std::fmt::Display for WriterError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Journal(e) => write!(f, "writer: {e}"),
            Self::Io(e) => write!(f, "writer filesystem: {e}"),
            Self::UnsupportedMode(tag) => write!(f, "unsupported durability mode {tag}"),
            Self::InvalidMetadata => f.write_str("invalid durability metadata"),
            Self::Lock(e) => write!(f, "writer: {e}"),
            Self::ModeMismatch {
                persisted,
                requested,
            } => write!(f, "persisted {persisted:?}, requested {requested:?}"),
            Self::QuotaExceeded {
                requested,
                available,
            } => write!(
                f,
                "storage_quota_exceeded: requested {requested} with {available} available"
            ),
        }
    }
}
impl std::error::Error for WriterError {}
impl From<std::io::Error> for WriterError {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error)
    }
}
impl From<crate::lock::LockError> for WriterError {
    fn from(error: crate::lock::LockError) -> Self {
        Self::Lock(error)
    }
}

fn encode_mode(mode: WriteMode) -> Result<[u8; 17], WriterError> {
    let mut bytes = [0; 17];
    if let WriteMode::Relaxed(limits) = mode {
        if limits.max_bytes == 0 || limits.max_records == 0 {
            return Err(WriterError::InvalidMetadata);
        }
        bytes[0] = 1;
        bytes[1..9].copy_from_slice(&limits.max_bytes.to_be_bytes());
        bytes[9..17].copy_from_slice(&limits.max_records.to_be_bytes());
    }
    Ok(bytes)
}
fn decode_mode(journal: &Journal<impl JournalStorage>) -> Result<WriteMode, WriterError> {
    if journal.format_version() == 1 {
        return Ok(WriteMode::Strict);
    }
    let bytes = journal.header_extension();
    if bytes.len() != 17 {
        return Err(WriterError::InvalidMetadata);
    }
    let max_bytes = u64::from_be_bytes(bytes[1..9].try_into().expect("eight bytes"));
    let max_records = u64::from_be_bytes(bytes[9..17].try_into().expect("eight bytes"));
    match bytes[0] {
        0 if max_bytes == 0 && max_records == 0 => Ok(WriteMode::Strict),
        0 => Err(WriterError::InvalidMetadata),
        1 if max_bytes > 0 && max_records > 0 => Ok(WriteMode::Relaxed(RelaxedLimits {
            max_bytes,
            max_records,
        })),
        1 => Err(WriterError::InvalidMetadata),
        tag => Err(WriterError::UnsupportedMode(tag)),
    }
}

/// An append result does not let a flush-only record masquerade as durable.
#[derive(Debug)]
pub enum Ack {
    Durable(crate::journal::DurableReceipt),
    FlushedNotDurable(JournalRecord),
    /// A threshold sync committed this record and every earlier flushed frame.
    GroupDurable(GroupReceipt),
}

/// Durable acknowledgement of a threshold-synced record. Private fields and
/// no public constructor: a flush-only record can never be re-wrapped into
/// this type by application code (compile-fail regression in `tests/writer.rs`).
#[derive(Debug)]
pub struct GroupReceipt {
    record: JournalRecord,
    through: Sequence,
}
impl GroupReceipt {
    pub(crate) fn new(record: JournalRecord, through: Sequence) -> Self {
        Self { record, through }
    }
    /// The record whose append triggered the threshold sync.
    pub fn record(&self) -> &JournalRecord {
        &self.record
    }
    /// Highest sequence the same sync made durable (this record included).
    pub fn through(&self) -> Sequence {
        self.through
    }
}
#[derive(Debug)]
pub struct SessionWriter<S> {
    journal: Journal<S>,
    mode: WriteMode,
    pending_bytes: u64,
    pending_records: u64,
}
impl<S: JournalStorage> SessionWriter<S> {
    /// Creates v2 metadata atomically with the new journal header; never edits
    /// an existing header or overwrites existing history.
    pub fn create(storage: S, session: SessionId, mode: WriteMode) -> Result<Self, WriterError> {
        let metadata = encode_mode(mode)?;
        let journal = Journal::create_with_extension(storage, session, &metadata)?;
        Self::new(journal, mode)
    }
    /// Creates the next segment's writer: identical v2 metadata, but the
    /// first expected record continues `prev_high` instead of starting at 1.
    pub fn create_continuing(
        storage: S,
        session: SessionId,
        mode: WriteMode,
        prev_high: Option<Sequence>,
    ) -> Result<Self, WriterError> {
        let metadata = encode_mode(mode)?;
        let journal =
            Journal::create_continuing_with_extension(storage, session, &metadata, prev_high)?;
        Self::new(journal, mode)
    }
    pub fn reopen(storage: S, requested: WriteMode) -> Result<Self, WriterError> {
        Self::new(Journal::reopen(storage)?, requested)
    }
    pub fn new(journal: Journal<S>, requested: WriteMode) -> Result<Self, WriterError> {
        let persisted = decode_mode(&journal)?;
        if persisted != requested {
            return Err(WriterError::ModeMismatch {
                persisted,
                requested,
            });
        }
        Ok(Self {
            journal,
            mode: persisted,
            pending_bytes: 0,
            pending_records: 0,
        })
    }
    pub fn mode(&self) -> WriteMode {
        self.mode
    }
    pub fn is_poisoned(&self) -> bool {
        self.journal.is_poisoned()
    }
    /// Durable high-water only; unsynced frames are reported separately.
    pub fn high_water(&self) -> Option<Sequence> {
        self.journal.high_water()
    }
    pub fn written_high_water(&self) -> Option<Sequence> {
        self.journal.written_high_water()
    }
    pub fn append(&mut self, raw: &[u8]) -> Result<Ack, WriterError> {
        match self.mode {
            WriteMode::Strict => Ok(Ack::Durable(self.journal.append(raw)?)),
            WriteMode::Relaxed(limits) => {
                // Precommit before a counter would overflow; never wrap.
                let need = u64::try_from(raw.len())
                    .ok()
                    .and_then(|n| n.checked_add(4))
                    .ok_or(WriterError::InvalidMetadata)?;
                if self.pending_bytes.checked_add(need).is_none()
                    || self.pending_records == u64::MAX
                {
                    self.commit()?;
                }
                let record = self.journal.append_flushed(raw)?;
                self.pending_bytes += need;
                self.pending_records += 1;
                if self.pending_bytes >= limits.max_bytes
                    || self.pending_records >= limits.max_records
                {
                    let through = self
                        .commit()?
                        .expect("sync follows a just-appended flushed record");
                    Ok(Ack::GroupDurable(GroupReceipt::new(record, through)))
                } else {
                    Ok(Ack::FlushedNotDurable(record))
                }
            }
        }
    }
    pub fn commit(&mut self) -> Result<Option<Sequence>, WriterError> {
        let through = self.journal.sync_pending()?;
        self.pending_bytes = 0;
        self.pending_records = 0;
        Ok(through)
    }
    /// Explicit group commit is durable regardless of the default mode.
    pub fn append_group(
        &mut self,
        raws: &[&[u8]],
    ) -> Result<Vec<crate::journal::DurableReceipt>, WriterError> {
        let receipts = self.journal.append_group(raws)?;
        if !raws.is_empty() {
            self.pending_bytes = 0;
            self.pending_records = 0;
        }
        Ok(receipts)
    }
    pub fn replay(&mut self, visit: impl FnMut(ReplayItem<'_>)) -> Result<(), WriterError> {
        Ok(self.journal.replay(visit)?)
    }
    /// Base-relative replay for a continuation segment head: the first
    /// expected record continues `prev_high`.
    pub fn replay_continuing(
        &mut self,
        prev_high: Option<Sequence>,
        visit: impl FnMut(ReplayItem<'_>),
    ) -> Result<(), WriterError> {
        Ok(self.journal.replay_continuing(prev_high, visit)?)
    }
    /// Consuming this handle is not a commit. Reopen reconciles physical tails.
    pub fn into_storage(self) -> S {
        self.journal.into_storage()
    }
}

/// Session writer over the canonical `<path>` journal guarded by the kernel
/// `<path>.lock` mutex. The lock is acquired before the journal is opened or
/// scanned and retained for the facade's lifetime; stale owner metadata never
/// grants or denies ownership. Drop releases the kernel lock by closing the
/// descriptor; the persistent lock inode and its diagnostics remain.
#[derive(Debug)]
pub struct LockedSessionWriter {
    lock: SessionLock,
    writer: SessionWriter<std::fs::File>,
}
impl LockedSessionWriter {
    /// Canonical lock path for a journal path: `<path>.lock`.
    pub fn lock_path(path: &Path) -> PathBuf {
        let mut os = path.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }
    /// Acquires the kernel lock, then recovers a torn tail if any (writing
    /// durable sidecar evidence before truncation), then opens the writer.
    /// New journals are created with explicit v2 writer metadata; existing
    /// journals must carry metadata matching `mode` exactly.
    pub fn create_or_recover(
        path: &Path,
        session: SessionId,
        mode: WriteMode,
    ) -> Result<(Self, Option<RecoveryNotice>), WriterError> {
        let lock = SessionLock::acquire(Self::lock_path(path))?;
        if path.exists() {
            let (journal, notice) = Journal::recover(path)?;
            let writer = SessionWriter::new(journal, mode)?;
            return Ok((Self { lock, writer }, notice));
        }
        // New-file branch shares the evidence-first + namespace rules:
        // an orphan sidecar refuses creation (no phantom tails), and the
        // parent-directory entry is synced after the header before any
        // durable acknowledgement can be issued (EVE-08 namespace rule).
        let orphan = crate::journal::load_evidence(path)?;
        if !orphan.is_empty() {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "orphan recovery evidence with no journal",
            )));
        }
        let storage = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        let writer = SessionWriter::create(storage, session, mode)?;
        crate::lock::sync_parent(path)?;
        Ok((Self { lock, writer }, None))
    }
    /// The retained session lock (owner record, replaced-owner diagnostics).
    pub fn lock(&self) -> &SessionLock {
        &self.lock
    }
    /// Persisted durability mode.
    pub fn mode(&self) -> WriteMode {
        self.writer.mode()
    }
    /// Durable high-water.
    pub fn high_water(&self) -> Option<Sequence> {
        self.writer.high_water()
    }
    pub fn append(&mut self, raw: &[u8]) -> Result<Ack, WriterError> {
        self.writer.append(raw)
    }
    pub fn commit(&mut self) -> Result<Option<Sequence>, WriterError> {
        self.writer.commit()
    }
    pub fn append_group(
        &mut self,
        raws: &[&[u8]],
    ) -> Result<Vec<crate::journal::DurableReceipt>, WriterError> {
        self.writer.append_group(raws)
    }
    pub fn replay(&mut self, visit: impl FnMut(ReplayItem<'_>)) -> Result<(), WriterError> {
        self.writer.replay(visit)
    }
}
