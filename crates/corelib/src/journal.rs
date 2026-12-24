//! Authoritative raw-byte journal. See `docs/design/session-journal-v0.md`
//! and `docs/design/session-writer-v0.md`. Generic adapters require explicit
//! exclusive ownership; the locked file facade lives in `writer.rs`.
use crate::envelope::MAX_ENVELOPE_BYTES;
use crate::{
    decode_envelope, DecodeError, EventEnvelope, EventKind, Sequence, SessionId, Spine, SpineError,
};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;

const MAGIC: &[u8; 4] = b"EVEJ";
/// Independent on-disk framing version (not the envelope schema).
pub const JOURNAL_FORMAT_VERSION: u32 = 1;
/// Explicit framing revision with length-delimited opaque header metadata.
pub const JOURNAL_EXTENDED_FORMAT_VERSION: u32 = 2;
/// Maximum metadata region, read exactly (never skipped with a seek).
pub const MAX_HEADER_EXTENSION_BYTES: usize = 4096;
/// Bounded sidecar evidence: 32-byte intent records, capped file size.
pub(crate) const MAX_RECOVERY_EVIDENCE_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
struct Header {
    session: SessionId,
    version: u32,
    extension: Vec<u8>,
}

/// Trusted durable storage adapter. Successful `sync_all` must make all prior
/// writes durable under the backend's documented filesystem assumptions.
/// Implementations must not permit independent concurrent writes.
pub trait JournalStorage: Read + Write + Seek {
    /// Flush durable storage, not just userspace buffers.
    fn sync_all(&mut self) -> io::Result<()>;
}
impl JournalStorage for File {
    fn sync_all(&mut self) -> io::Result<()> {
        File::sync_all(self)
    }
}

/// Journal errors never constitute success acknowledgements.
#[derive(Debug)]
pub enum JournalError {
    /// Physical storage failure; writer is poisoned after any attempted I/O.
    Io(io::Error),
    /// Envelope codec or schema validation failed.
    Envelope(DecodeError),
    /// Unsupported journal framing version.
    FormatVersion(u32),
    /// Invalid or incomplete file structure.
    Corrupt(&'static str),
    /// Record does not belong to this journal.
    ForeignSession,
    /// Sequence must be dense, session-wide and begin at one.
    SequenceOrder,
    /// No further sequence can be allocated.
    SequenceExhausted,
    /// Custom records require a plugin namespace/provenance identifier.
    MissingPlugin,
    /// Input outside the bounded envelope length.
    RecordSize,
    /// Creation requires an empty store and never overwrites history.
    NotEmpty,
    /// A torn final frame exists; run explicit recovery before opening.
    RecoveryPending,
    /// A prior storage failure makes this writer unsafe to continue.
    Poisoned,
}
impl std::fmt::Display for JournalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(e) => write!(f, "journal I/O: {e}"),
            Self::Envelope(e) => write!(f, "journal envelope: {e}"),
            Self::FormatVersion(v) => write!(f, "unsupported journal format {v}"),
            Self::Corrupt(reason) => write!(f, "corrupt journal: {reason}"),
            Self::ForeignSession => f.write_str("foreign journal session"),
            Self::SequenceOrder => f.write_str("non-dense journal sequence"),
            Self::SequenceExhausted => f.write_str("journal sequence exhausted"),
            Self::MissingPlugin => f.write_str("custom entry requires plugin provenance"),
            Self::RecordSize => f.write_str("journal record outside byte limit"),
            Self::NotEmpty => f.write_str("journal creation requires empty storage"),
            Self::RecoveryPending => {
                f.write_str("torn journal tail; explicit recovery required before open")
            }
            Self::Poisoned => f.write_str("journal writer poisoned; reopen/reconcile required"),
        }
    }
}
impl std::error::Error for JournalError {}
impl From<io::Error> for JournalError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}
impl From<DecodeError> for JournalError {
    fn from(value: DecodeError) -> Self {
        Self::Envelope(value)
    }
}

/// A validated record retaining its original serialization, not a re-encoding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct JournalRecord {
    raw: Vec<u8>,
    event: EventEnvelope,
}
impl JournalRecord {
    /// Exact original envelope bytes (including optional unknown metadata).
    pub fn raw_bytes(&self) -> &[u8] {
        &self.raw
    }
    /// Typed interpretation; modifying a clone cannot change stored bytes.
    pub fn event(&self) -> &EventEnvelope {
        &self.event
    }
}

/// Typed replay notification of a durably recorded torn-tail repair.
/// Sidecar evidence is loaded at open and emitted by every subsequent
/// replay stream, so recovery is never silently forgotten.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveredTail {
    /// Bytes of the unfinished frame the recorded repair dropped.
    pub dropped_bytes: u32,
    /// Last complete sequence before the repaired tail, when one exists.
    /// This gives readers a stable cursor anchor for deduplicating a
    /// recovery notice across catch-up calls.
    pub last_complete: Option<Sequence>,
}

/// Visitor payload for `replay`: original records plus typed recovery notices.
#[derive(Debug)]
pub enum ReplayItem<'a> {
    Record(&'a JournalRecord),
    RecoveredTail(RecoveredTail),
}

/// Proof from this writer that append/flush/sync succeeded. No public constructor.
#[derive(Debug)]
pub struct DurableReceipt {
    record: JournalRecord,
}
impl DurableReceipt {
    /// The durably acknowledged record.
    pub fn record(&self) -> &JournalRecord {
        &self.record
    }
    /// Session-wide durable sequence.
    pub fn sequence(&self) -> Sequence {
        self.record.event.sequence
    }
}

/// A committed append cannot become a failed append merely due to live loss.
#[derive(Debug)]
pub struct PublishedReceipt {
    /// Durable acknowledgement, regardless of subsequent live delivery.
    pub durable: DurableReceipt,
    /// Bounded fan-out drop count, or a live-only error. Never retry append
    /// because this field is an error; recover from journal history instead.
    pub live: Result<usize, SpineError>,
}

/// Synchronous single-owner journal; retains only session and high-water
/// metadata between calls, not history or an unbounded branch index.
#[derive(Debug)]
pub struct Journal<S> {
    storage: S,
    session: SessionId,
    header: Header,
    high_water: Option<Sequence>,
    written_high_water: Option<Sequence>,
    /// Sidecar repair evidence loaded at open; emitted on every replay.
    recovery_history: Vec<RepairEvidence>,
    poisoned: bool,
}

fn checked_event(
    raw: &[u8],
    session: &SessionId,
    high: Option<Sequence>,
) -> Result<EventEnvelope, JournalError> {
    if raw.is_empty() || raw.len() > MAX_ENVELOPE_BYTES {
        return Err(JournalError::RecordSize);
    }
    let event = decode_envelope(raw)?;
    if &event.session != session {
        return Err(JournalError::ForeignSession);
    }
    let next = match high {
        None => Sequence::FIRST,
        Some(h) => h.next().map_err(|_| JournalError::SequenceExhausted)?,
    };
    if event.sequence != next {
        return Err(JournalError::SequenceOrder);
    }
    // Decoder verifies 0 < parent < sequence. Dense allocation guarantees
    // every such parent already exists in this session's durable prefix.
    if event.kind == EventKind::Custom && event.plugin.is_none() {
        return Err(JournalError::MissingPlugin);
    }
    Ok(event)
}

fn exact<S: Read>(storage: &mut S, bytes: &mut [u8]) -> Result<(), JournalError> {
    storage.read_exact(bytes).map_err(|e| {
        if e.kind() == io::ErrorKind::UnexpectedEof {
            JournalError::Corrupt("truncated frame/header")
        } else {
            JournalError::Io(e)
        }
    })
}

fn read_header<S: Read>(storage: &mut S) -> Result<Header, JournalError> {
    let mut magic = [0; 4];
    exact(storage, &mut magic)?;
    if &magic != MAGIC {
        return Err(JournalError::Corrupt("bad magic"));
    }
    let mut version = [0; 4];
    exact(storage, &mut version)?;
    let version = u32::from_be_bytes(version);
    if version != JOURNAL_FORMAT_VERSION && version != JOURNAL_EXTENDED_FORMAT_VERSION {
        return Err(JournalError::FormatVersion(version));
    }
    let mut length = [0; 2];
    exact(storage, &mut length)?;
    let length = u16::from_be_bytes(length) as usize;
    if length == 0 || length > crate::MAX_ID_LEN {
        return Err(JournalError::Corrupt("bad session length"));
    }
    let mut raw = vec![0; length];
    exact(storage, &mut raw)?;
    let id = std::str::from_utf8(&raw).map_err(|_| JournalError::Corrupt("non-UTF8 session"))?;
    let session = SessionId::new(id).map_err(|_| JournalError::Corrupt("invalid session"))?;
    let mut extension = Vec::new();
    if version == JOURNAL_EXTENDED_FORMAT_VERSION {
        let mut length = [0; 2];
        exact(storage, &mut length)?;
        let length = usize::from(u16::from_be_bytes(length));
        if length > MAX_HEADER_EXTENSION_BYTES {
            return Err(JournalError::Corrupt("extension region too large"));
        }
        extension.resize(length, 0);
        exact(storage, &mut extension)?;
    }
    Ok(Header {
        session,
        version,
        extension,
    })
}

fn next_record<S: Read>(
    storage: &mut S,
    session: &SessionId,
    high: Option<Sequence>,
) -> Result<Option<JournalRecord>, JournalError> {
    let mut length = [0; 4];
    // Distinguish clean EOF at a frame boundary from a torn length field.
    loop {
        match storage.read(&mut length[..1]) {
            Ok(0) => return Ok(None),
            Ok(_) => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e.into()),
        }
    }
    exact(storage, &mut length[1..])?;
    let length = u32::from_be_bytes(length) as usize;
    if length == 0 || length > MAX_ENVELOPE_BYTES {
        return Err(JournalError::RecordSize);
    }
    let mut raw = vec![0; length];
    exact(storage, &mut raw)?;
    let event = checked_event(&raw, session, high)?;
    Ok(Some(JournalRecord { raw, event }))
}

/// One durably recorded torn-tail repair, parsed from sidecar evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RepairEvidence {
    retained_bytes: u64,
    original_bytes: u64,
    last_complete: Option<Sequence>,
}

const EVIDENCE_MAGIC: &[u8; 8] = b"EVERCV01";
const EVIDENCE_LEN: usize = 32;
impl RepairEvidence {
    fn dropped_bytes(&self) -> Result<u32, JournalError> {
        u32::try_from(self.original_bytes - self.retained_bytes)
            .map_err(|_| JournalError::Corrupt("recovery evidence arithmetic"))
    }
    fn notice(&self) -> RecoveredTail {
        RecoveredTail {
            dropped_bytes: self.dropped_bytes().expect("validated at parse"),
            last_complete: self.last_complete,
        }
    }
}

fn parse_evidence(bytes: &[u8]) -> Result<Vec<RepairEvidence>, JournalError> {
    if !bytes.len().is_multiple_of(EVIDENCE_LEN) {
        return Err(JournalError::Corrupt(
            "partial recovery evidence; reconciliation required",
        ));
    }
    bytes
        .chunks_exact(EVIDENCE_LEN)
        .map(|record| {
            if &record[..8] != EVIDENCE_MAGIC {
                return Err(JournalError::Corrupt("recovery evidence magic"));
            }
            let retained = u64::from_be_bytes(record[8..16].try_into().expect("eight bytes"));
            let original = u64::from_be_bytes(record[16..24].try_into().expect("eight bytes"));
            let last = u64::from_be_bytes(record[24..32].try_into().expect("eight bytes"));
            if original < retained {
                return Err(JournalError::Corrupt("recovery evidence ordering"));
            }
            Ok(RepairEvidence {
                retained_bytes: retained,
                original_bytes: original,
                last_complete: Sequence::new(last).ok(),
            })
        })
        .collect()
}

/// Loads and structurally validates sidecar evidence at open time. A missing
/// sidecar is clean history; a partial or invalid record refuses the open.
pub(crate) fn load_evidence(path: &Path) -> Result<Vec<RepairEvidence>, JournalError> {
    let mut sidecar = path.as_os_str().to_os_string();
    sidecar.push(".recovery");
    let sidecar = std::path::PathBuf::from(sidecar);
    match File::open(&sidecar) {
        Ok(mut file) => {
            let mut bytes = Vec::new();
            (&mut file)
                .take(MAX_RECOVERY_EVIDENCE_BYTES as u64 + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() > MAX_RECOVERY_EVIDENCE_BYTES {
                return Err(JournalError::Corrupt("recovery evidence too large"));
            }
            parse_evidence(&bytes)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.into()),
    }
}

impl<S: JournalStorage> Journal<S> {
    /// Creates a journal in empty, exclusively owned storage. The caller is
    /// responsible for durable namespace creation for non-file adapters.
    pub fn create(storage: S, session: SessionId) -> Result<Self, JournalError> {
        Self::create_header(storage, session, JOURNAL_FORMAT_VERSION, &[], None)
    }

    /// Creates explicit v2 framing without changing the v1 byte layout.
    pub fn create_with_extension(
        storage: S,
        session: SessionId,
        extension: &[u8],
    ) -> Result<Self, JournalError> {
        Self::create_header(
            storage,
            session,
            JOURNAL_EXTENDED_FORMAT_VERSION,
            extension,
            None,
        )
    }

    /// Creates a journal whose first expected record continues `prev_high`
    /// (segment rollover): intra-file density is still enforced, only the
    /// starting point moves. Refuses a terminal predecessor. Open paths are
    /// unaffected: reopened history derives high-water from the frames.
    pub fn create_continuing_with_extension(
        storage: S,
        session: SessionId,
        extension: &[u8],
        prev_high: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        if prev_high.is_some_and(|high| high.is_terminal()) {
            return Err(JournalError::SequenceExhausted);
        }
        Self::create_header(
            storage,
            session,
            JOURNAL_EXTENDED_FORMAT_VERSION,
            extension,
            prev_high,
        )
    }

    fn create_header(
        mut storage: S,
        session: SessionId,
        version: u32,
        extension: &[u8],
        base: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        if extension.len() > MAX_HEADER_EXTENSION_BYTES {
            return Err(JournalError::Corrupt("extension region too large"));
        }
        if storage.seek(SeekFrom::End(0))? != 0 {
            return Err(JournalError::NotEmpty);
        }
        storage.write_all(MAGIC)?;
        storage.write_all(&version.to_be_bytes())?;
        storage.write_all(&(session.as_str().len() as u16).to_be_bytes())?;
        storage.write_all(session.as_str().as_bytes())?;
        if version == JOURNAL_EXTENDED_FORMAT_VERSION {
            storage.write_all(&(extension.len() as u16).to_be_bytes())?;
            storage.write_all(extension)?;
        }
        storage.flush()?;
        storage.sync_all()?;
        Ok(Self {
            storage,
            header: Header {
                session: session.clone(),
                version,
                extension: extension.to_vec(),
            },
            session,
            high_water: base,
            written_high_water: base,
            recovery_history: Vec::new(),
            poisoned: false,
        })
    }

    /// Strictly reopens a complete valid journal; does not repair/truncate.
    /// Syncs the physical prefix before exposing it as durable high-water.
    pub fn reopen(storage: S) -> Result<Self, JournalError> {
        Self::reopen_continuing(storage, None)
    }

    /// Reopens a continuation segment: the first expected record continues
    /// `prev_high` instead of starting at 1. Intra-file density is still
    /// enforced from that base. Refuses a terminal predecessor.
    pub fn reopen_continuing(
        storage: S,
        prev_high: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        Self::reopen_continuing_inner(storage, prev_high, true)
    }

    /// Reopens and scans without flushing or syncing. This is the
    /// read-only path used by frontend replay; callers must provide a
    /// storage adapter that has exclusive read ownership.
    fn reopen_continuing_readonly(
        storage: S,
        prev_high: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        Self::reopen_continuing_inner(storage, prev_high, false)
    }

    fn reopen_continuing_inner(
        mut storage: S,
        prev_high: Option<Sequence>,
        sync: bool,
    ) -> Result<Self, JournalError> {
        if prev_high.is_some_and(|high| high.is_terminal()) {
            return Err(JournalError::SequenceExhausted);
        }
        storage.seek(SeekFrom::Start(0))?;
        let header = read_header(&mut storage)?;
        let session = header.session.clone();
        let mut high_water = prev_high;
        while let Some(record) = next_record(&mut storage, &session, high_water)? {
            high_water = Some(record.event.sequence);
        }
        if sync {
            storage.flush()?;
            storage.sync_all()?;
        }
        Ok(Self {
            storage,
            session,
            header,
            high_water,
            written_high_water: high_water,
            recovery_history: Vec::new(),
            poisoned: false,
        })
    }

    /// Opaque v2 metadata, or empty for v1. Parsing never guesses from frames.
    pub fn header_extension(&self) -> &[u8] {
        &self.header.extension
    }
    /// On-disk framing revision.
    pub fn format_version(&self) -> u32 {
        self.header.version
    }
    /// Highest complete frame written; not a durability acknowledgement.
    pub fn written_high_water(&self) -> Option<Sequence> {
        self.written_high_water
    }
    /// Session ownership from the on-disk header.
    pub fn session(&self) -> &SessionId {
        &self.session
    }
    /// Highest durably acknowledged (or validated+synced on reopen) sequence.
    pub fn high_water(&self) -> Option<Sequence> {
        self.high_water
    }
    /// No further operations are allowed after uncertain physical I/O.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    /// Consumes the writer. Access does not imply durable acknowledgement;
    /// callers retain exclusive ownership and must reconcile uncertain tails.
    pub fn into_storage(self) -> S {
        self.storage
    }

    /// Validates borrowed input before I/O; returns only after durable sync.
    pub fn append(&mut self, raw: &[u8]) -> Result<DurableReceipt, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let record = self.append_flushed(raw)?;
        self.sync_pending()?;
        Ok(DurableReceipt { record })
    }

    /// Writer-internal flush-only append; never constructs a durable receipt.
    pub(crate) fn append_flushed(&mut self, raw: &[u8]) -> Result<JournalRecord, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        let event = checked_event(raw, &self.session, self.written_high_water)?;
        let record = JournalRecord {
            raw: raw.to_vec(),
            event,
        };
        // Poison before the first I/O, also keeping the writer fail-closed if
        // a trusted adapter unwinds during append. No rollback of uncertain data.
        self.poisoned = true;
        self.storage.write_all(&(raw.len() as u32).to_be_bytes())?;
        self.storage.write_all(raw)?;
        self.storage.flush()?;
        self.written_high_water = Some(record.event.sequence);
        self.poisoned = false;
        Ok(record)
    }

    /// One sync covers all successfully flushed frames. Failure retains the
    /// prior durable high-water and poisons the writer even after an unwind.
    pub(crate) fn sync_pending(&mut self) -> Result<Option<Sequence>, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        self.poisoned = true;
        self.storage.flush()?;
        self.storage.sync_all()?;
        self.high_water = self.written_high_water;
        self.poisoned = false;
        Ok(self.high_water)
    }

    /// Validate a bounded group before any I/O, then acknowledge after one sync.
    pub fn append_group(&mut self, raws: &[&[u8]]) -> Result<Vec<DurableReceipt>, JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        if raws.len() > 1024 {
            return Err(JournalError::RecordSize);
        }
        let mut high = self.written_high_water;
        let mut bytes = 0usize;
        for raw in raws {
            bytes = bytes
                .checked_add(raw.len())
                .ok_or(JournalError::RecordSize)?;
            if bytes > 16 * MAX_ENVELOPE_BYTES {
                return Err(JournalError::RecordSize);
            }
            high = Some(checked_event(raw, &self.session, high)?.sequence);
        }
        if raws.is_empty() {
            return Ok(Vec::new());
        }
        let mut records = Vec::with_capacity(raws.len());
        for raw in raws {
            records.push(self.append_flushed(raw)?);
        }
        self.sync_pending()?;
        Ok(records
            .into_iter()
            .map(|record| DurableReceipt { record })
            .collect())
    }

    /// Commits before live fan-out; live errors never erase the durable receipt.
    pub fn append_and_publish(
        &mut self,
        raw: &[u8],
        spine: &mut Spine,
    ) -> Result<PublishedReceipt, JournalError> {
        let durable = self.append(raw)?;
        let live = spine.publish(durable.record.event());
        Ok(PublishedReceipt { durable, live })
    }

    /// Streams original records through the current durable high-water.
    /// On read error or callback panic the writer remains poisoned; consumed
    /// callback records are not success acknowledgements for new appends.
    /// Streams original records through the current durable high-water and
    /// emits every recorded torn-tail repair as a typed notice, positioned
    /// before the first post-repair record. Recovery is therefore visible in
    /// EVERY subsequent replay, never silently forgotten. On read error or
    /// callback panic the writer remains poisoned; consumed callback records
    /// are not success acknowledgements for new appends.
    pub fn replay(&mut self, visit: impl FnMut(ReplayItem<'_>)) -> Result<(), JournalError> {
        self.replay_continuing(None, visit)
    }

    /// Base-relative replay for continuation segments: the first expected
    /// record continues `prev_high`. Visitor protocol and tail visibility
    /// are otherwise identical.
    pub fn replay_continuing(
        &mut self,
        prev_high: Option<Sequence>,
        mut visit: impl FnMut(ReplayItem<'_>),
    ) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        // Replay is a durable-prefix operation, not an implicit relaxed commit.
        if self.written_high_water != self.high_water {
            return Err(JournalError::Corrupt("commit pending frames before replay"));
        }
        self.poisoned = true;
        self.storage.seek(SeekFrom::Start(0))?;
        let header = read_header(&mut self.storage)?;
        if header.session != self.session {
            return Err(JournalError::ForeignSession);
        }
        if header != self.header {
            return Err(JournalError::Corrupt("journal header changed"));
        }
        let mut history = 0usize;
        let mut seen = prev_high;
        loop {
            let offset = self.storage.stream_position()?;
            while history < self.recovery_history.len()
                && self.recovery_history[history].retained_bytes <= offset
            {
                visit(ReplayItem::RecoveredTail(
                    self.recovery_history[history].notice(),
                ));
                history += 1;
            }
            match next_record(&mut self.storage, &self.session, seen)? {
                Some(record) => {
                    if Some(record.event.sequence) > self.high_water {
                        return Err(JournalError::Corrupt("prefix grew outside owner"));
                    }
                    seen = Some(record.event.sequence);
                    visit(ReplayItem::Record(&record));
                }
                None => break,
            }
        }
        while history < self.recovery_history.len() {
            visit(ReplayItem::RecoveredTail(
                self.recovery_history[history].notice(),
            ));
            history += 1;
        }
        if seen != self.high_water {
            return Err(JournalError::Corrupt("durable prefix changed"));
        }
        // Reading leaves the cursor at the next append boundary.
        self.poisoned = false;
        Ok(())
    }
}

/// Validated final incomplete-frame boundary. Constructed only by scanning.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RecoveryNotice {
    pub retained_bytes: u64,
    pub original_bytes: u64,
    pub last_complete: Option<Sequence>,
}

/// Read-only recovery planning. Invalid complete records, invalid lengths,
/// partial headers and I/O errors are never classified as torn final frames.
pub(crate) fn plan_recovery_continuing(
    storage: &mut File,
    prev_high: Option<Sequence>,
) -> Result<Option<RecoveryNotice>, JournalError> {
    storage.seek(SeekFrom::Start(0))?;
    let header = read_header(storage)?;
    let mut high = prev_high;
    loop {
        let start = storage.stream_position()?;
        match next_record(storage, &header.session, high) {
            Ok(Some(record)) => high = Some(record.event.sequence),
            Ok(None) => return Ok(None),
            Err(JournalError::Corrupt("truncated frame/header")) => {
                let end = storage.seek(SeekFrom::End(0))?;
                return Ok(Some(RecoveryNotice {
                    retained_bytes: start,
                    original_bytes: end,
                    last_complete: high,
                }));
            }
            Err(e) => return Err(e),
        }
    }
}

impl Journal<File> {
    /// Recovers a torn final frame under the caller's exclusive ownership.
    /// Before truncation, append and sync a recovery intent in `<path>.recovery`
    /// and sync its parent directory. Thus interruption cannot silently erase
    /// evidence. Complete invalid frames and malformed headers are not repaired.
    /// An intent records an attempted repair, not proof it finished; reopening
    /// always validates and syncs the actual surviving journal again.
    pub fn recover(path: &Path) -> Result<(Self, Option<RecoveryNotice>), JournalError> {
        Self::recover_continuing(path, None)
    }

    /// Base-relative recovery for a continuation segment head: planning,
    /// repair, and revalidation all continue `prev_high`.
    pub fn recover_continuing(
        path: &Path,
        prev_high: Option<Sequence>,
    ) -> Result<(Self, Option<RecoveryNotice>), JournalError> {
        // Validate existing evidence FIRST: a partial or invalid sidecar
        // refuses recovery even on a clean journal (no silent barrier bypass).
        let existing = load_evidence(path)?;
        let mut storage = OpenOptions::new().read(true).write(true).open(path)?;
        let notice = plan_recovery_continuing(&mut storage, prev_high)?;
        let mut history = existing;
        if let Some(notice) = notice {
            let mut marker_path = path.as_os_str().to_os_string();
            marker_path.push(".recovery");
            let marker_path = std::path::PathBuf::from(marker_path);
            if history.len() * EVIDENCE_LEN + EVIDENCE_LEN > MAX_RECOVERY_EVIDENCE_BYTES {
                return Err(JournalError::Corrupt("recovery evidence cap reached"));
            }
            let mut markers = OpenOptions::new()
                .create(true)
                .append(true)
                .read(true)
                .open(&marker_path)?;
            if markers.metadata()?.len() % EVIDENCE_LEN as u64 != 0 {
                return Err(JournalError::Corrupt(
                    "partial recovery intent; reconciliation required",
                ));
            }
            let mut marker = [0; EVIDENCE_LEN];
            marker[..8].copy_from_slice(EVIDENCE_MAGIC);
            marker[8..16].copy_from_slice(&notice.retained_bytes.to_be_bytes());
            marker[16..24].copy_from_slice(&notice.original_bytes.to_be_bytes());
            marker[24..32]
                .copy_from_slice(&notice.last_complete.map_or(0, Sequence::get).to_be_bytes());
            markers.write_all(&marker)?;
            markers.flush()?;
            markers.sync_all()?;
            crate::lock::sync_parent(&marker_path)?;
            storage.set_len(notice.retained_bytes)?;
            storage.sync_all()?;
            history.push(RepairEvidence {
                retained_bytes: notice.retained_bytes,
                original_bytes: notice.original_bytes,
                last_complete: notice.last_complete,
            });
        }
        let mut journal = Self::sync_file_and_namespace_continuing(path, storage, prev_high)?;
        journal.recovery_history = history;
        Ok((journal, notice))
    }

    /// Creation and reopen paths share this namespace rule: the journal is
    /// only usable for durable acknowledgements once the file itself AND its
    /// parent-directory entry are synced. Otherwise a crashed process could
    /// leave acknowledgements for a filename the directory no longer names.
    fn sync_file_and_namespace_continuing(
        path: &Path,
        storage: File,
        prev_high: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        let journal = Self::reopen_continuing(storage, prev_high)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        File::open(parent)?.sync_all()?;
        Ok(journal)
    }

    /// Creates a new file only; syncs both file header and parent directory.
    /// Caller supplies a trusted path (session IDs are not safe paths).
    pub fn create_file(path: &Path, session: SessionId) -> Result<Self, JournalError> {
        let storage = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(path)?;
        let journal = Self::create(storage, session)?;
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        File::open(parent)?.sync_all()?;
        Ok(journal)
    }
    /// Opens an existing exclusively owned file, without create or truncation.
    /// The parent-directory entry is synced before the writer is exposed, so
    /// an incompletely-registered creation lifecycle cannot later yield
    /// durable receipts for a file the namespace may not survive a crash.
    pub fn reopen_file(path: &Path) -> Result<Self, JournalError> {
        Self::reopen_file_continuing(path, None)
    }

    /// Read-only replay of a file that may still be growing under its
    /// writer. Unlike [`Self::replay_continuing`], the validated
    /// high-water is not an ownership ceiling: a lock-free reader can
    /// observe complete frames appended between the validation scan and
    /// this replay, and that is concurrent growth, not corruption.
    /// Framing and dense ordering are still checked record by record.
    fn replay_readonly(
        &mut self,
        prev_high: Option<Sequence>,
        mut visit: impl FnMut(ReplayItem<'_>),
    ) -> Result<(), JournalError> {
        if self.poisoned {
            return Err(JournalError::Poisoned);
        }
        self.poisoned = true;
        self.storage.seek(SeekFrom::Start(0))?;
        let header = read_header(&mut self.storage)?;
        if header.session != self.session {
            return Err(JournalError::ForeignSession);
        }
        if header != self.header {
            return Err(JournalError::Corrupt("journal header changed"));
        }
        let mut history = 0usize;
        let mut seen = prev_high;
        loop {
            let offset = self.storage.stream_position()?;
            while history < self.recovery_history.len()
                && self.recovery_history[history].retained_bytes <= offset
            {
                visit(ReplayItem::RecoveredTail(
                    self.recovery_history[history].notice(),
                ));
                history += 1;
            }
            match next_record(&mut self.storage, &self.session, seen)? {
                Some(record) => {
                    seen = Some(record.event.sequence);
                    visit(ReplayItem::Record(&record));
                }
                None => break,
            }
        }
        while history < self.recovery_history.len() {
            visit(ReplayItem::RecoveredTail(
                self.recovery_history[history].notice(),
            ));
            history += 1;
        }
        self.poisoned = false;
        Ok(())
    }

    /// Replays a journal file through a read-only descriptor. It does not
    /// open for write, repair, flush, or sync; recovery evidence is read and
    /// emitted but never altered.
    pub fn replay_file_readonly(
        path: &Path,
        prev_high: Option<Sequence>,
        visit: impl FnMut(ReplayItem<'_>),
    ) -> Result<(), JournalError> {
        let history = load_evidence(path)?;
        let storage = File::open(path)?;
        let mut journal = Self::reopen_continuing_readonly(storage, prev_high)?;
        journal.recovery_history = history;
        journal.replay_readonly(prev_high, visit)
    }

    /// Reads only a journal file's header session (EVE-35 navigation
    /// listing). Read-only descriptor, no session lock, no repair, no
    /// frame walk: torn tails and bad frames do not matter here because
    /// the header is a fixed prefix the writer syncs at creation.
    pub fn peek_session(path: &Path) -> Result<SessionId, JournalError> {
        let mut storage = File::open(path).map_err(JournalError::Io)?;
        Ok(read_header(&mut storage)?.session)
    }

    /// Visits complete decodable envelopes in one segment file without
    /// opening writable, taking a lock, repairing, or enforcing dense
    /// sequence continuity across frames or segments. A torn final
    /// frame ends the walk cleanly; framing defects before the tail are
    /// errors. Listing peeks (saved-session outcomes) read one segment
    /// this way instead of replaying a whole history.
    pub fn peek_frames(
        path: &Path,
        mut visit: impl FnMut(&EventEnvelope),
    ) -> Result<(), JournalError> {
        let mut storage = File::open(path).map_err(JournalError::Io)?;
        let header = read_header(&mut storage)?;
        loop {
            let mut length = [0u8; 4];
            match storage.read(&mut length[..1]) {
                Ok(0) => return Ok(()),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(error.into()),
            }
            if let Err(error) = exact(&mut storage, &mut length[1..]) {
                if matches!(error, JournalError::Corrupt("truncated frame/header")) {
                    return Ok(());
                }
                return Err(error);
            }
            let length = u32::from_be_bytes(length) as usize;
            if length == 0 || length > MAX_ENVELOPE_BYTES {
                return Err(JournalError::RecordSize);
            }
            let mut raw = vec![0; length];
            if let Err(error) = exact(&mut storage, &mut raw) {
                if matches!(error, JournalError::Corrupt("truncated frame/header")) {
                    return Ok(());
                }
                return Err(error);
            }
            let event = crate::decode_envelope(&raw)?;
            if event.session != header.session {
                return Err(JournalError::ForeignSession);
            }
            visit(&event);
        }
    }

    /// Base-relative open for a continuation segment: evidence validation,
    /// namespace sync, and frame validation all continue `prev_high`.
    pub fn reopen_file_continuing(
        path: &Path,
        prev_high: Option<Sequence>,
    ) -> Result<Self, JournalError> {
        // Evidence is validated at open, torn tail or not: a partial or
        // invalid intent record refuses the open (manual reconciliation).
        let history = load_evidence(path)?;
        let storage = OpenOptions::new().read(true).write(true).open(path)?;
        let mut journal = Self::sync_file_and_namespace_continuing(path, storage, prev_high)?;
        journal.recovery_history = history;
        Ok(journal)
    }
}
