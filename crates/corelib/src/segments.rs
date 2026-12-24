//! Lossless segment rollover with incremental indexes and bounded replay.
//!
//! A segment set is a directory of dense `seg-{index:06}.wispj` journal files
//! sharing one session, format version, and writer metadata. Rollover seals
//! the active segment and creates the next before an append that would exceed
//! the configured size; frames are never split and history is never deleted.
//! Replay streams records across segments one bounded frame at a time and
//! opens segment files lazily, so early termination avoids further file I/O.
//! Reuses [`Journal`] framing/validation as the single source of truth rather
//! than duplicating the frame codec; early stop therefore takes effect
//! between segments (the in-progress segment drains, no further files open).

use crate::journal::{Journal, JournalError, ReplayItem};
use crate::lock::SessionLock;
use crate::quota::{QuotaConfig, QuotaLedger};
use crate::writer::{Ack, SessionWriter, WriteMode, WriterError};
use crate::{BranchId, CallId, EventEnvelope, EventKind, SchemaVersion, Sequence, SessionId};
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

/// Upper bound for a fresh segment header (magic, version, session ID up
/// to MAX_ID_LEN, v2 metadata): reservations must cover the worst case so
/// admission can never overshoot the budget. Actuals settle the difference.
const MAX_SEGMENT_HEADER_BYTES: u64 = 256;

/// Largest number of bytes an envelope adds around its base64 payload.
///
/// A settlement charges the FRAME — the envelope plus its payload —
/// so an admission that sized the output earmark on the payload alone
/// could refuse a frame it had already promised to hold: the frame
/// also carries the envelope's own bytes (ids, kind, sequence,
/// parent, plugin, schema). The bound covers the worst case: four
/// 128-byte ids, the longest kind tag, a parent, a sequence, and the
/// JSON punctuation.
const MAX_ENVELOPE_OVERHEAD_BYTES: u64 = 1024;

/// Floor for [`SegmentConfig::max_segment_bytes`]: room for a v2 header plus
/// a small test frame. A single frame larger than the configured maximum is
/// still admitted whole (into the current head when it is empty, otherwise
/// into a fresh segment — never split); the floor only rejects degenerate
/// configurations that cannot hold a header plus a minimal frame.
pub const MIN_SEGMENT_BYTES: u64 = 64;

/// Rollover size policy. Rollover happens before an append that would push
/// the active segment past `max_segment_bytes`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentConfig {
    pub max_segment_bytes: u64,
}

impl SegmentConfig {
    fn validate(self) -> Result<Self, WriterError> {
        if self.max_segment_bytes < MIN_SEGMENT_BYTES {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "max_segment_bytes too small",
            )));
        }
        Ok(self)
    }
}

/// Incremental index entry for one segment: boundary metadata only, never
/// retained envelopes. Built by bounded per-frame walks, never whole-file
/// string reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentSummary {
    /// 1-based dense file number (`seg-{index:06}.wispj`).
    pub index: u32,
    /// First sequence in the segment, or `None` for an empty head.
    pub base_sequence: Option<Sequence>,
    /// Number of records in the segment.
    pub count: u64,
    /// On-disk file length in bytes at index time.
    pub bytes: u64,
}

/// Outcome of one `reconcile_unknown_on_open` pass. Surfaced through
/// `SegmentSet::last_reconcile` so a caller can tell how many
/// crash-orphaned intents had their `Unknown` terminal re-emitted
/// and how many were held in-memory because the quota refused
/// further appends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ReconcileSummary {
    pub re_emitted: usize,
    pub refused: usize,
}

fn segment_path(dir: &Path, index: u32) -> PathBuf {
    dir.join(format!("seg-{index:06}.wispj"))
}

/// Creates a segment file exclusively and runs `init` against it. If
/// `init` fails, the orphan file is removed so a retry starts clean
/// instead of tripping "already exists". Safe: `create_new` plus the
/// session lock mean the file is ours alone. A removal failure keeps
/// the original error rather than masking it.
fn create_segment_guarded<T>(
    path: &Path,
    init: impl FnOnce(File) -> Result<T, WriterError>,
) -> Result<T, WriterError> {
    let storage = OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path)?;
    match init(storage) {
        Ok(value) => Ok(value),
        Err(error) => {
            let _ = fs::remove_file(path);
            Err(error)
        }
    }
}

/// Parses dense segment file numbers; anything else (lock/sidecar files,
/// stray entries) is not a segment.
fn parse_segment_index(name: &str) -> Option<u32> {
    let rest = name.strip_prefix("seg-")?.strip_suffix(".wispj")?;
    if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    rest.parse().ok()
}

/// Sorted dense segment indexes present in `dir`. Gaps refuse to open: a
/// missing segment is lost history, never a silent skip.
fn list_segments(dir: &Path) -> Result<Vec<u32>, WriterError> {
    let mut indexes = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        if let Some(name) = entry.file_name().to_str() {
            if let Some(index) = parse_segment_index(name) {
                indexes.push(index);
            }
        }
    }
    indexes.sort_unstable();
    if let Some(first) = indexes.first() {
        if *first != 1 {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "segment set must start at seg-000001",
            )));
        }
        for pair in indexes.windows(2) {
            if pair[1] != pair[0] + 1 {
                return Err(WriterError::Journal(JournalError::Corrupt(
                    "segment gap refuses open",
                )));
            }
        }
    }
    Ok(indexes)
}

/// The single session a segment directory journals into, if it is
/// already open. `None` means "no journal yet" — the caller should
/// pass its own default identity.
///
/// One session per root is the rule the writer enforces (a set-level
/// lock on `<dir>.lock` guards the directory, so two writers in one
/// root would fight), but `sessions_in_dir` does not assert it: an
/// older tool that copied a stranger's segment into the dir would
/// produce a list of more than one id. `existing_session_in_dir`
/// returns the first one and refuses the rest: a tool that wants the
/// list should call `sessions_in_dir`. The whole-set semantics live
/// in [`LockedSegmentWriter`].
pub fn existing_session_in_dir(dir: &Path) -> Option<SessionId> {
    let (sessions, _) = sessions_in_dir(dir);
    sessions.into_iter().next()
}

/// Read-only session listing over a segment directory (EVE-35
/// navigation). Reads segment headers only via [`Journal::peek_session`] —
/// no session lock, no quota ledger, no frame walk — returning distinct
/// session ids in sorted order. Segment files with unreadable headers and
/// foreign non-segment files are skipped with a count, never fatal and
/// never interpreted; `*.lock` sidecars and subdirectories are not files
/// of interest and are ignored silently. A missing directory lists as
/// empty with one skip rather than an error: there is simply nothing to
/// resume.
pub fn sessions_in_dir(dir: &Path) -> (Vec<SessionId>, u64) {
    let mut sessions: Vec<SessionId> = Vec::new();
    let mut skipped = 0u64;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return (sessions, 1),
    };
    for entry in entries {
        let Ok(entry) = entry else {
            skipped += 1;
            continue;
        };
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let is_segment = entry
            .file_name()
            .to_str()
            .is_some_and(|name| parse_segment_index(name).is_some());
        if !is_segment {
            let is_sidecar = entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.ends_with(".lock"));
            if !is_sidecar {
                skipped += 1;
            }
            continue;
        }
        match Journal::<File>::peek_session(&path) {
            Ok(session) => {
                if !sessions.contains(&session) {
                    sessions.push(session);
                }
            }
            Err(_) => skipped += 1,
        }
    }
    sessions.sort();
    (sessions, skipped)
}

/// The session a segment directory most recently wrote under: the one
/// whose newest segment file has the newest modification time.
///
/// `sessions_in_dir` answers "which sessions are here", sorted by
/// name. That is the wrong question for a caller that needs the
/// *live* one. A root reached by `/new` holds both `chat` (the session
/// before the switch) and `chat-1` (the one after it), and
/// lexicographic order puts `chat` first — so taking the first of the
/// sorted list names the stale id, and a fan-out journals its spawn
/// facts and every per-worker terminal under a session the root never
/// had. The audit's point is exactly that "first" is not "live".
///
/// A tie on modification time resolves to the later name, so the
/// answer is deterministic and consistent with `sessions_in_dir`'s
/// ordering. Returns `None` when the directory cannot be read or holds
/// no readable segment, letting the caller fall back to the id a fresh
/// open would use.
pub fn live_session_in_dir(dir: &Path) -> Option<SessionId> {
    use std::time::SystemTime;
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(_) => return None,
    };
    let mut best: Option<(SystemTime, SessionId)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            continue;
        }
        let is_segment = entry
            .file_name()
            .to_str()
            .is_some_and(|name| parse_segment_index(name).is_some());
        if !is_segment {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        let Ok(session) = Journal::<File>::peek_session(&path) else {
            continue;
        };
        let replace = match &best {
            None => true,
            Some((best_time, best_id)) => {
                modified > *best_time
                    || (modified == *best_time && session.as_str() > best_id.as_str())
            }
        };
        if replace {
            best = Some((modified, session));
        }
    }
    best.map(|(_, session)| session)
}

/// Host bound for one admitted call's output payload; must be > 0.
/// The output earmark covers this many bytes plus frame framing, so an
/// admitted call always has somewhere to put a maximal answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AdmissionConfig {
    pub max_output_bytes: u64,
}

/// Cap for a terminal-outcome reason: the terminal earmark stays small
/// and exact, and reasons past the cap are a caller bug refused loudly.
pub const MAX_TERMINAL_REASON_BYTES: usize = 256;
/// Worst-case terminal frame: discriminant, length prefix, max reason,
/// worst-case id lengths, envelope fields, and length framing, rounded up
/// with headroom (measured worst ~900 bytes with max-length ids).
const MAX_TERMINAL_FRAME_BYTES: u64 = 1024;

/// Terminal outcome journaled for an admitted call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutcome {
    Settled,
    Failed,
    Unknown,
}

impl CallOutcome {
    fn discriminant(self) -> u8 {
        match self {
            CallOutcome::Settled => 0,
            CallOutcome::Failed => 1,
            CallOutcome::Unknown => 2,
        }
    }
}

/// Reads the outcome discriminant from a core-built terminal frame
/// (`CallSettled` envelope, payload byte 1). Anything else — foreign
/// kind, missing call id, unknown discriminant — is `Corrupt`, never a
/// guessed outcome. Snapshot reduction uses this so the frame layout
/// stays owned by the admission module.
pub fn terminal_outcome(raw: &[u8]) -> Result<CallOutcome, WriterError> {
    let event = crate::decode_envelope(raw).map_err(JournalError::Envelope)?;
    if event.kind != EventKind::CallSettled || event.call.is_none() {
        return Err(WriterError::Journal(JournalError::Corrupt(
            "not a terminal outcome frame",
        )));
    }
    match event.payload.get(1) {
        Some(0) => Ok(CallOutcome::Settled),
        Some(1) => Ok(CallOutcome::Failed),
        Some(2) => Ok(CallOutcome::Unknown),
        _ => Err(WriterError::Journal(JournalError::Corrupt(
            "unknown call outcome discriminant",
        ))),
    }
}

/// Reservation token for one admitted call: the call id plus the earmark
/// each lifecycle step draws from. Earmarks are worst-case bounds, not
/// promises — settle consumes the earmark and charges rescanned actuals.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmittedCall {
    id: CallId,
    intent_earmark: u64,
    output_earmark: u64,
    terminal_earmark: u64,
}

impl AdmittedCall {
    pub fn id(&self) -> &CallId {
        &self.id
    }
    pub fn intent_earmark(&self) -> u64 {
        self.intent_earmark
    }
    pub fn output_earmark(&self) -> u64 {
        self.output_earmark
    }
    pub fn terminal_earmark(&self) -> u64 {
        self.terminal_earmark
    }
}

/// Lifecycle of one admission-table entry. Forward-only except into
/// `Unknown` from any pre-terminal state on journal failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CallState {
    Admitted,
    Dispatched,
    OutputSettled,
    Unknown,
}

/// Worst-case accounted growth of `bytes` appended to an existing file:
/// a 4 KiB boundary crossing can charge a whole fresh block.
fn round_earmark(bytes: u64) -> u64 {
    bytes
        .checked_next_multiple_of(crate::quota::ALLOCATION_UNIT)
        .unwrap_or(u64::MAX)
}

/// One segment file's on-disk shape: how long it is and when it last
/// changed.
///
/// Length alone is not a change detector: a torn tail is repaired by
/// truncation and the repaired file can be written back to the same
/// length, so the modification time is read as well. Together they
/// change whenever the writer appends, seals, rolls over, or repairs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentShape {
    /// 1-based dense file number (`seg-{index:06}.wispj`).
    pub index: u32,
    /// On-disk length in bytes.
    pub bytes: u64,
    /// Last modification time, when the filesystem reports one.
    pub modified: Option<std::time::SystemTime>,
}

/// The shape of a segment set: one entry per segment file, in index
/// order.
///
/// Reading the shape stats the files and never opens them, so a
/// follower can ask "has anything moved?" without paying for a replay.
/// That is what makes watching many sessions at once affordable: an
/// idle session costs one stat per segment rather than a full read of
/// its journal.
///
/// A directory that does not exist is an **empty shape**, not an
/// error: a root that has not run yet holds nothing, and a supervisor
/// may watch a root that starts later.
pub fn segment_set_shape(dir: &Path) -> Result<Vec<SegmentShape>, WriterError> {
    let mut shapes = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(shapes),
        Err(error) => return Err(WriterError::Io(error)),
    };
    for entry in entries {
        let entry = entry?;
        let file_name = entry.file_name();
        let Some(name) = file_name.to_str() else {
            continue;
        };
        let Some(index) = parse_segment_index(name) else {
            continue;
        };
        let metadata = entry.metadata()?;
        shapes.push(SegmentShape {
            index,
            bytes: metadata.len(),
            modified: metadata.modified().ok(),
        });
    }
    shapes.sort_by_key(|shape| shape.index);
    Ok(shapes)
}

/// Lock-free read-only replay of a session directory (EVE-20 frontend
/// reads). Dense-order validation is identical to writer open: gaps and
/// missing starts refuse; base-relative continuations thread across
/// files. Takes no session lock, keeps no quota ledger, reconciles
/// nothing — readers observe terminals exactly as journaled, and replay
/// never re-dispatches by construction (read-only visitor). Records
/// from another session fail loudly instead of leaking across. An
/// empty (not yet written) directory replays as empty history.
pub fn replay_session_dir(
    dir: &Path,
    session: &SessionId,
    mut visit: impl FnMut(ReplayItem<'_>) -> bool,
) -> Result<(), WriterError> {
    let indexes = list_segments(dir)?;
    let mut keep_going = true;
    let mut prev: Option<Sequence> = None;
    let mut foreign = false;
    let last = indexes.last().copied();
    for index in indexes {
        if !keep_going || foreign {
            break;
        }
        let path = segment_path(dir, index);
        let mut top: Option<Sequence> = None;
        // Torn-tail remediation differs by position (mirroring writer
        // open): a torn sealed segment is corruption — sealed history
        // must be whole — while a torn head may still move under its
        // writer, so readers retry after the writer repairs instead of
        // declaring the prefix dead.
        let torn_as_pending = |error: JournalError| {
            if last == Some(index) {
                match error {
                    JournalError::Corrupt("truncated frame/header") => {
                        WriterError::Journal(JournalError::RecoveryPending)
                    }
                    other => other.into(),
                }
            } else {
                error.into()
            }
        };
        Journal::replay_file_readonly(&path, prev, |item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.session != *session {
                    foreign = true;
                }
                top = Some(event.sequence);
            }
            if keep_going && !foreign {
                keep_going = visit(item);
            }
        })
        .map_err(torn_as_pending)?;
        if foreign {
            return Err(WriterError::Journal(JournalError::ForeignSession));
        }
        if top.is_some() {
            prev = top;
        }
    }
    Ok(())
}

/// Scans a session's segments from newest to oldest and returns the
/// last value `select` yields inside the newest segment that yields
/// any. Segments are read read-only without locks, and the walk stops
/// as soon as a matching segment is found, so a long or old history
/// costs one head segment rather than a full replay. A torn trailing
/// frame ends that segment's scan cleanly; other framing defects fail
/// so a caller treats the outcome as unknown rather than guessing.
pub fn newest_session_match<T>(
    dir: &Path,
    session: &SessionId,
    mut select: impl FnMut(&EventEnvelope) -> Option<T>,
) -> Result<Option<T>, WriterError> {
    let indexes = list_segments(dir)?;
    for index in indexes.into_iter().rev() {
        let path = segment_path(dir, index);
        let mut last = None;
        Journal::<File>::peek_frames(&path, |event| {
            if event.session == *session {
                if let Some(value) = select(event) {
                    last = Some(value);
                }
            }
        })?;
        if last.is_some() {
            return Ok(last);
        }
    }
    Ok(None)
}

/// File-backed lossless segment set. The active head stays open for appends;
/// sealed segments are reopened one at a time only for indexing and replay.
#[derive(Debug)]
pub struct SegmentSet {
    dir: PathBuf,
    session: SessionId,
    mode: WriteMode,
    config: SegmentConfig,
    summaries: Vec<SegmentSummary>,
    active: SessionWriter<File>,
    /// Outcome of the most recent `reconcile_unknown_on_open` pass:
    /// how many crash-orphaned intents had their `Unknown` terminal
    /// re-emitted to disk and how many were held in-memory because the
    /// quota refused further appends. `None` means the segment was
    /// freshly created and nothing was reconciled.
    last_reconcile: Option<ReconcileSummary>,
    /// Highest physically written sequence, including relaxed frames
    /// awaiting an explicit or threshold commit. Used for parent links;
    /// never exposed as durable high-water.
    ///
    /// Dense ordering does NOT read this copy: the owner writes its own
    /// frames straight to the journal, which advances
    /// `active.written_high_water()`, and `append`/`append_charged`
    /// advance this copy on the owner path too, so the two agree.
    /// (An earlier revision moved this copy only on the call paths,
    /// lagging behind a committed turn; do not reintroduce that.)
    /// Ordering reads the journal's mark (see
    /// `SegmentSet::expected_next`).
    written_high: Option<Sequence>,
    /// Session budget ledger: disk truth plus outstanding reservations.
    ledger: QuotaLedger,
    /// In-flight call admissions (EVE-12): lifecycle, reservation
    /// remainder, and branch for terminal records. Reservations evaporate
    /// on crash while written bytes survive; the open-time scan rebuilds
    /// intent-without-terminal calls as Unknown (remainder zero).
    calls: HashMap<CallId, (CallState, u64, BranchId)>,
}

impl SegmentSet {
    fn segment_len(&self, index: u32) -> Result<u64, WriterError> {
        Ok(fs::metadata(segment_path(&self.dir, index))?.len())
    }

    /// The sequence the journal will accept next.
    ///
    /// Read the *journal's* written mark, not the copy this set keeps. The
    /// owner's own frames go straight to the journal, which is what advances
    /// that mark; the copy tracks it on every append path now, but
    /// ordering still reads the journal's mark as the authority. An
    /// approval the operator had just granted failed with `turn failed:
    /// writer: non-dense journal sequence` when the copy lagged, and
    /// the approved call never ran.
    fn expected_next(&self) -> Result<Option<Sequence>, WriterError> {
        match self.active.written_high_water() {
            None => Ok(Some(Sequence::FIRST)),
            Some(high) => Ok(Some(
                high.next().map_err(|_| JournalError::SequenceExhausted)?,
            )),
        }
    }

    /// Highest durably acknowledged sequence across all segments.
    pub fn high_water(&self) -> Option<Sequence> {
        self.active.high_water()
    }

    /// Highest complete frame written, which can be ahead of
    /// [`SegmentSet::high_water`] while frames are uncommitted. A caller
    /// that allocates the next sequence must read this one: the durable mark
    /// only advances on a sync, so a frame appended and not yet settled would
    /// otherwise be handed the sequence the previous frame already used.
    pub fn written_high_water(&self) -> Option<Sequence> {
        self.active.written_high_water()
    }

    pub fn session(&self) -> &SessionId {
        &self.session
    }

    pub fn mode(&self) -> WriteMode {
        self.mode
    }

    pub fn config(&self) -> SegmentConfig {
        self.config
    }

    /// Incremental index snapshot (boundary metadata only).
    pub fn summaries(&self) -> &[SegmentSummary] {
        &self.summaries
    }

    /// Commits relaxed pending frames on the active head. Sealed segments are
    /// always committed before sealing, so replay never meets pending tails.
    pub fn commit(&mut self) -> Result<Option<Sequence>, WriterError> {
        self.active.commit()
    }

    /// Appends one envelope, rolling over first when the frame would exceed
    /// the active segment budget. Pre-validates session and dense order
    /// before any file creation, so rejected inputs leave no empty segments.
    pub fn append(&mut self, raw: &[u8]) -> Result<Ack, WriterError> {
        let event = crate::decode_envelope(raw).map_err(JournalError::Envelope)?;
        if event.session != self.session {
            return Err(WriterError::Journal(JournalError::ForeignSession));
        }
        if Some(event.sequence) != self.expected_next()? {
            return Err(WriterError::Journal(JournalError::SequenceOrder));
        }
        let head = *self
            .summaries
            .last()
            .expect("segment set always has a head");
        let active_len = self.segment_len(head.index)?;
        let need = u64::try_from(raw.len())
            .ok()
            .and_then(|n| n.checked_add(4))
            .ok_or(WriterError::Journal(JournalError::RecordSize))?;
        // Never roll over an empty head: the opener only accepts an empty
        // trailing segment, so sealing an empty head would brick the set.
        // An oversized first frame is admitted whole into the current head.
        let head_empty = head.count == 0;
        let will_roll = !head_empty
            && active_len
                .checked_add(need)
                .is_none_or(|end| end > self.config.max_segment_bytes);
        // Reserve the worst case before any I/O: the frame plus a fresh
        // segment header when rollover will trigger. The no-roll bound is
        // rounded up to the allocation unit: growing a file across a 4 KiB
        // boundary can add a whole block of accounted cost for a few real
        // bytes, so bare `need` would undershoot. Refusal leaves no files,
        // segments, or reservations behind; settle() replaces the estimate
        // with rescanned actuals.
        let reservation = if will_roll {
            need.saturating_add(crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES))
        } else {
            need.checked_next_multiple_of(crate::quota::ALLOCATION_UNIT)
                .unwrap_or(u64::MAX)
        };
        self.ledger.reserve(reservation)?;
        if will_roll {
            if let Err(error) = self.rollover() {
                self.ledger.release(reservation);
                return Err(error);
            }
        }
        let ack = match self.active.append(raw) {
            Ok(ack) => ack,
            Err(error) => {
                self.ledger.release(reservation);
                return Err(error);
            }
        };
        // The frame is durable now: advance the in-memory cursors
        // before settling accounting, so a settle failure reports
        // Err against truthful sequencing instead of leaving stale
        // cursors that would admit a duplicate retry.
        self.written_high = Some(event.sequence);
        let head = self.summaries.last_mut().expect("head after rollover");
        head.bytes = head
            .bytes
            .checked_add(need)
            .expect("append after budget check");
        head.count += 1;
        if head.base_sequence.is_none() {
            head.base_sequence = Some(event.sequence);
        }
        if let Err(error) = self.ledger.settle(reservation) {
            self.ledger.release(reservation);
            return Err(error);
        }
        Ok(ack)
    }

    /// Seals the active head at a durable boundary and opens the next index.
    /// The pending relaxed tail is committed first so the sealed file ends
    /// complete; header file-sync plus parent-dir sync mirror the EVE-08/09
    /// namespace rules before the new writer is exposed.
    fn rollover(&mut self) -> Result<(), WriterError> {
        self.active.commit()?;
        let next = self.summaries.last().expect("head").index + 1;
        let path = segment_path(&self.dir, next);
        if path.exists() {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "segment file already exists",
            )));
        }
        let orphan = crate::journal::load_evidence(&path)?;
        if !orphan.is_empty() {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "orphan recovery evidence with no journal",
            )));
        }
        let (active, bytes) = create_segment_guarded(&path, |storage| {
            // Read the *journal's* written mark, not this set's
            // `written_high` copy. The owner writes its own frames
            // straight to the journal, which is what advances
            // `active.written_high_water()`; this set's local copy
            // only moved on the call paths and lagged behind a
            // committed turn. Ordering reads the journal's mark
            // (see `SegmentSet::expected_next`); rollover must use
            // the same source so the new segment opens with a base
            // the journal actually accepts.
            let prev_high = self.active.written_high_water();
            let active = SessionWriter::create_continuing(
                storage,
                self.session.clone(),
                self.mode,
                prev_high,
            )?;
            crate::lock::sync_parent(&path)?;
            let bytes = fs::metadata(&path)?.len();
            Ok((active, bytes))
        })?;
        self.summaries.push(SegmentSummary {
            index: next,
            base_sequence: None,
            count: 0,
            bytes,
        });
        self.active = active;
        Ok(())
    }

    /// Streams records across segments in index order, one bounded frame at
    /// a time. Return `false` from `visit` to stop: no further segment files
    /// are opened (the in-progress segment drains without calling `visit`).
    /// Refuses while the active head holds uncommitted relaxed frames,
    /// matching [`Journal::replay`].
    pub fn replay(
        &mut self,
        mut visit: impl FnMut(ReplayItem<'_>) -> bool,
    ) -> Result<(), WriterError> {
        if self.active.written_high_water() != self.active.high_water() {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "commit pending frames before replay",
            )));
        }
        let head = self.summaries.last().expect("head").index;
        let mut keep_going = true;
        let mut prev: Option<Sequence> = None;
        for summary in self.summaries.clone() {
            if !keep_going {
                break;
            }
            let path = segment_path(&self.dir, summary.index);
            let mut top: Option<Sequence> = None;
            {
                let mut feed = |item: ReplayItem<'_>| {
                    if let ReplayItem::Record(record) = item {
                        top = Some(record.event().sequence);
                    }
                    if keep_going {
                        keep_going = visit(item);
                    }
                };
                if summary.index == head {
                    self.active.replay_continuing(prev, &mut feed)?;
                } else {
                    let mut journal = Journal::reopen_file_continuing(&path, prev)?;
                    journal.replay_continuing(prev, &mut feed)?;
                }
            }
            if top.is_some() {
                prev = top;
            }
        }
        Ok(())
    }

    // ---- Admission and settlement reservations (EVE-12) ----
    //
    // A side-effecting dispatch reserves intent/output/terminal capacity
    // before it runs and settles within that reservation when it
    // finishes. Charged appends draw from the call's own earmarks — never
    // from fresh budget — so an admitted call can always settle, while a
    // saturated session refuses new admissions before dispatch. Journal
    // failure under an admitted call marks it outcome-unknown; replay
    // never re-dispatches external effects (it takes a read-only visitor).

    /// Reserves worst-case capacity for one call before dispatch. Refuses
    /// with `QuotaExceeded` before any external effect when the accounted
    /// budget cannot hold intent plus output plus terminal earmarks. The
    /// branch is stored for core-built terminal records (including the
    /// outcome-unknown trace journaled when the journal fails).
    pub fn admit_call(
        &mut self,
        id: CallId,
        branch: BranchId,
        intent_frame_worst: u64,
        config: AdmissionConfig,
    ) -> Result<AdmittedCall, WriterError> {
        if config.max_output_bytes == 0 {
            return Err(WriterError::InvalidMetadata);
        }
        if self.calls.contains_key(&id) {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "duplicate call admission",
            )));
        }
        // The length prefix (4 bytes) rides inside the rounding, not
        // outside it: the settlement asks for `frame + 4`, so an
        // earmark rounded on the bare frame could refuse the very
        // frame it admitted whenever the frame length sat within 4
        // bytes of an allocation boundary.
        let intent_earmark = round_earmark(intent_frame_worst.saturating_add(4))
            .saturating_add(crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES));
        // Output can trigger rollover too: its earmark carries the same
        // fresh-header allowance, or an in-bound output would be refused.
        // The journaled frame carries the payload base64-encoded, so
        // the earmark must be sized on the ENCODED worst case
        // (4/3 expansion), not the raw bytes: sized on raw, outputs
        // near the cap needed more than the earmark and were refused
        // with RecordSize, journaling the call Unknown.
        let encoded_worst = config
            .max_output_bytes
            .saturating_add(2)
            .saturating_div(3)
            .saturating_mul(4);
        let output_earmark = round_earmark(
            encoded_worst
                .saturating_add(MAX_ENVELOPE_OVERHEAD_BYTES)
                .saturating_add(4),
        )
        .saturating_add(crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES));
        let terminal_earmark = round_earmark(MAX_TERMINAL_FRAME_BYTES.saturating_add(4))
            .saturating_add(crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES));
        let total = intent_earmark
            .saturating_add(output_earmark)
            .saturating_add(terminal_earmark);
        self.ledger.reserve(total)?;
        self.calls
            .insert(id.clone(), (CallState::Admitted, total, branch));
        Ok(AdmittedCall {
            id,
            intent_earmark,
            output_earmark,
            terminal_earmark,
        })
    }

    /// Journals the intent record for an admitted call, drawing from its
    /// intent earmark. An oversized intent aborts the admission (whole
    /// reservation released, entry dropped) with `RecordSize`; journal
    /// failure marks the call outcome-unknown and keeps the remainder
    /// reserved for owner reconciliation.
    pub fn dispatch_intent(
        &mut self,
        token: &AdmittedCall,
        raw: &[u8],
    ) -> Result<Ack, WriterError> {
        self.require_state(token, CallState::Admitted)?;
        match self.append_charged(&token.id, raw, token.intent_earmark) {
            Ok(ack) => {
                self.advance(token, CallState::Dispatched);
                Ok(ack)
            }
            Err(error)
                if is_owner_bug(&error)
                    || matches!(error, WriterError::Journal(JournalError::RecordSize)) =>
            {
                // Nothing journaled (validation precedes I/O): release the
                // whole admission instead of marking an un-dispatched
                // call unknown.
                self.drop_call(token);
                Err(error)
            }
            Err(error) => {
                self.mark_unknown(token);
                self.try_journal_unknown(&token.id, &error);
                Err(error)
            }
        }
    }

    /// Journals call output. Output past the reserved bound fails the
    /// call closed: `RecordSize`, nothing journaled, state unchanged (the
    /// owner then journals the failure via [`SegmentSet::fail_call`]).
    pub fn settle_output(&mut self, token: &AdmittedCall, raw: &[u8]) -> Result<Ack, WriterError> {
        self.require_state(token, CallState::Dispatched)?;
        match self.append_charged(&token.id, raw, token.output_earmark) {
            Ok(ack) => {
                self.advance(token, CallState::OutputSettled);
                Ok(ack)
            }
            Err(WriterError::Journal(JournalError::RecordSize)) => {
                // Oversize output journals nothing and keeps the entry: the
                // owner closes the call via fail_call.
                Err(WriterError::Journal(JournalError::RecordSize))
            }
            Err(error) if is_owner_bug(&error) => {
                // Output never journaled and the external call already ran:
                // release the admission for explicit owner handling.
                self.drop_call(token);
                Err(error)
            }
            Err(error) => {
                self.mark_unknown(token);
                self.try_journal_unknown(&token.id, &error);
                Err(error)
            }
        }
    }

    /// Journals the terminal outcome record built by core (call id plus
    /// outcome discriminant and bounded reason), drawing from the terminal
    /// earmark. Requires settled output; use [`SegmentSet::fail_call`]
    /// when no output was journaled.
    pub fn settle_terminal(
        &mut self,
        token: &AdmittedCall,
        branch: BranchId,
        outcome: CallOutcome,
        reason: &[u8],
    ) -> Result<Ack, WriterError> {
        self.require_state(token, CallState::OutputSettled)?;
        let raw = self.terminal_frame(&token.id, branch, outcome, reason)?;
        match self.append_charged(&token.id, &raw, token.terminal_earmark) {
            Ok(ack) => {
                self.settled(token);
                Ok(ack)
            }
            Err(error) => {
                self.mark_unknown(token);
                self.try_journal_unknown(&token.id, &error);
                Err(error)
            }
        }
    }

    /// Closes an admitted call whose output never journaled (oversize,
    /// dispatch failure): releases the output earmark unused, then journals
    /// a `Failed` terminal record from the terminal earmark.
    pub fn fail_call(
        &mut self,
        token: &AdmittedCall,
        branch: BranchId,
        reason: &[u8],
    ) -> Result<Ack, WriterError> {
        self.require_state(token, CallState::Dispatched)?;
        // Build (and validate) the terminal frame BEFORE releasing the
        // output earmark: a reason past the cap must leave every earmark
        // untouched so a retry cannot double-release the budget.
        let raw = self.terminal_frame(&token.id, branch, CallOutcome::Failed, reason)?;
        self.release_earmark(&token.id, token.output_earmark);
        match self.append_charged(&token.id, &raw, token.terminal_earmark) {
            Ok(ack) => {
                self.settled(token);
                Ok(ack)
            }
            Err(error) => {
                self.mark_unknown(token);
                self.try_journal_unknown(&token.id, &error);
                Err(error)
            }
        }
    }

    /// Cancels an admission before completion: releases every remaining
    /// earmark, journals nothing. Only pre-terminal states can abort.
    pub fn abort_call(&mut self, token: &AdmittedCall) -> Result<(), WriterError> {
        let state = self.call_state(token)?;
        match state {
            CallState::Admitted | CallState::Dispatched | CallState::OutputSettled => {
                self.drop_call(token);
                Ok(())
            }
            _ => Err(WriterError::Journal(JournalError::Corrupt(
                "admission state out of order",
            ))),
        }
    }

    /// Owner-declared outcome-unknown (cancellation path): the call left
    /// `Admitted`/`Dispatched` with its effects unobservable, so the
    /// owner flips it to `Unknown` without journaling anything yet.
    /// Follow with [`SegmentSet::settle_unknown`] to persist the
    /// `Unknown` terminal from the call's remainder. Already-`Unknown`
    /// is idempotent; settled output, terminal, or unknown ids are
    /// refused loudly.
    pub fn abandon_unknown(&mut self, id: &CallId) -> Result<(), WriterError> {
        match self.calls.get(id) {
            Some((CallState::Admitted | CallState::Dispatched | CallState::Unknown, _, _)) => {
                if let Some((state, _, _)) = self.calls.get_mut(id) {
                    *state = CallState::Unknown;
                }
                Ok(())
            }
            _ => Err(WriterError::Journal(JournalError::Corrupt(
                "admission state out of order",
            ))),
        }
    }

    /// Journals a durable `Unknown` terminal record for a table-unknown
    /// call once the journal is writable again (owner-driven recovery).
    /// Draws from the call's remaining reservation; the entry stays
    /// `Unknown` afterwards — the durable trace is not reconciliation —
    /// until [`SegmentSet::resolve_unknown`].
    pub fn settle_unknown(&mut self, id: &CallId, reason: &[u8]) -> Result<Ack, WriterError> {
        let (remaining, branch) = match self.calls.get(id) {
            Some((CallState::Unknown, remaining, branch)) => (*remaining, branch.clone()),
            _ => {
                return Err(WriterError::Journal(JournalError::Corrupt(
                    "admission state out of order",
                )))
            }
        };
        let raw = self.terminal_frame(id, branch, CallOutcome::Unknown, reason)?;
        self.append_charged(id, &raw, remaining)
    }

    /// Open-time reconciliation: scan the full history for `CallAdmitted`
    /// intents with no later `CallSettled` terminal. A reopened set has no
    /// live owner, so every such orphan is outcome-unknown by definition:
    /// it is exposed via [`SegmentSet::unknown_calls`] with a zero
    /// remainder (reservations evaporated with the crash), and a durable
    /// `Unknown` terminal is re-emitted through the normal quota-checked
    /// append path — in deterministic id order, stopping at the first
    /// refusal (an exhausted budget keeps the rest in-memory only). I/O,
    /// corruption, and lock failures are real journal faults and fail
    /// the open loudly instead of claiming a reconciled set. A reopen
    /// that finds intent plus terminal (settled, failed, or a
    /// previously re-emitted unknown) emits nothing.
    fn reconcile_unknown_on_open(&mut self) -> Result<(), WriterError> {
        use std::collections::{BTreeMap, BTreeSet};
        let mut intents: BTreeMap<CallId, BranchId> = BTreeMap::new();
        let mut terminals: BTreeSet<CallId> = BTreeSet::new();
        let mut re_emitted = 0usize;
        let mut refused = 0usize;
        self.replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                match event.kind {
                    EventKind::CallAdmitted => {
                        if let Some(id) = event.call.clone() {
                            intents.insert(id, event.branch.clone());
                        }
                    }
                    EventKind::CallSettled => {
                        if let Some(id) = event.call.clone() {
                            terminals.insert(id);
                        }
                    }
                    _ => {}
                }
            }
            true
        })?;
        for (id, branch) in &intents {
            if !terminals.contains(id) && !self.calls.contains_key(id) {
                self.calls
                    .insert(id.clone(), (CallState::Unknown, 0, branch.clone()));
            }
        }
        for id in self.unknown_calls() {
            let branch = match self.calls.get(&id) {
                Some((_, _, branch)) => branch.clone(),
                None => continue,
            };
            let raw = self.terminal_frame(
                &id,
                branch,
                CallOutcome::Unknown,
                b"recovered without terminal outcome",
            )?;
            match self.append(&raw) {
                Ok(_) => re_emitted += 1,
                Err(WriterError::QuotaExceeded { .. }) => {
                    refused += 1;
                    break;
                }
                Err(error) => return Err(error),
            }
        }
        self.last_reconcile = Some(ReconcileSummary {
            re_emitted,
            refused,
        });
        Ok(())
    }

    /// Outcome of the most recent reconcile pass, if any.
    pub fn last_reconcile(&self) -> Option<ReconcileSummary> {
        self.last_reconcile
    }

    /// Ids marked outcome-unknown by journal failure (peek; entries stay
    /// until [`SegmentSet::resolve_unknown`] releases them).
    /// Crash-orphaned intents reappear here after open (remainder zero).
    pub fn unknown_calls(&self) -> Vec<CallId> {
        let mut ids: Vec<CallId> = self
            .calls
            .iter()
            .filter(|(_, (state, _, _))| *state == CallState::Unknown)
            .map(|(id, _)| id.clone())
            .collect();
        ids.sort();
        ids
    }

    /// Releases the reservation remainder an unknown call still holds after
    /// the owner reconciled it externally. Unknown entries never settle.
    pub fn resolve_unknown(&mut self, id: &CallId) -> Result<(), WriterError> {
        match self.calls.remove(id) {
            Some((CallState::Unknown, remaining, _)) => {
                self.ledger.release(remaining);
                Ok(())
            }
            Some((state, remaining, branch)) => {
                // Wrong-state resolve keeps the entry and its remainder.
                self.calls.insert(id.clone(), (state, remaining, branch));
                Err(WriterError::Journal(JournalError::Corrupt(
                    "admission state out of order",
                )))
            }
            None => Err(WriterError::Journal(JournalError::Corrupt(
                "admission state out of order",
            ))),
        }
    }

    fn call_state(&self, token: &AdmittedCall) -> Result<CallState, WriterError> {
        self.calls
            .get(&token.id)
            .map(|(state, _, _)| *state)
            .ok_or(WriterError::Journal(JournalError::Corrupt(
                "unknown call admission",
            )))
    }

    fn require_state(&self, token: &AdmittedCall, want: CallState) -> Result<(), WriterError> {
        if self.call_state(token)? == want {
            Ok(())
        } else {
            Err(WriterError::Journal(JournalError::Corrupt(
                "admission state out of order",
            )))
        }
    }

    fn advance(&mut self, token: &AdmittedCall, next: CallState) {
        if let Some((state, _, _)) = self.calls.get_mut(&token.id) {
            *state = next;
        }
    }

    fn mark_unknown(&mut self, token: &AdmittedCall) {
        self.advance(token, CallState::Unknown);
    }

    /// Best-effort durable outcome-unknown trace: after a journal failure
    /// marks a call unknown, immediately try journaling an `Unknown`
    /// terminal record from the call's remaining reservation, using the
    /// stored branch and the truncated failure text. Success leaves the
    /// entry `Unknown` (trace journaled, effect still unreconciled);
    /// failure keeps the in-memory entry for later `settle_unknown`.
    /// Never recurses: this calls `append_charged` directly, whose own
    /// failures return without re-marking.
    fn try_journal_unknown(&mut self, id: &CallId, error: &WriterError) {
        let (remaining, branch) = match self.calls.get(id) {
            Some((CallState::Unknown, remaining, branch)) => (*remaining, branch.clone()),
            _ => return,
        };
        let text = error.to_string();
        let bytes = text.as_bytes();
        let reason = &bytes[..bytes.len().min(MAX_TERMINAL_REASON_BYTES)];
        let raw = match self.terminal_frame(id, branch, CallOutcome::Unknown, reason) {
            Ok(raw) => raw,
            Err(_) => return,
        };
        let _ = self.append_charged(id, &raw, remaining);
    }

    /// Consumes `earmark` from the call's remainder. The ledger settle
    /// inside `append_charged` already replaced the estimate with
    /// rescanned actuals.
    fn consume_earmark(&mut self, id: &CallId, earmark: u64) {
        if let Some((_, remaining, _)) = self.calls.get_mut(id) {
            *remaining = remaining.saturating_sub(earmark);
        }
    }

    fn release_earmark(&mut self, id: &CallId, earmark: u64) {
        self.ledger.release(earmark);
        self.consume_earmark(id, earmark);
    }

    fn settled(&mut self, token: &AdmittedCall) {
        self.calls.remove(&token.id);
    }

    fn drop_call(&mut self, token: &AdmittedCall) {
        if let Some((_, remaining, _)) = self.calls.remove(&token.id) {
            self.ledger.release(remaining);
        }
    }

    /// Builds the terminal outcome frame: a `CallSettled` envelope for the
    /// next dense sequence, carrying the outcome discriminant and bounded
    /// reason as payload. Reasons past the cap are a caller bug, refused
    /// before any I/O.
    fn terminal_frame(
        &self,
        id: &CallId,
        branch: BranchId,
        outcome: CallOutcome,
        reason: &[u8],
    ) -> Result<Vec<u8>, WriterError> {
        if reason.len() > MAX_TERMINAL_REASON_BYTES {
            return Err(WriterError::InvalidMetadata);
        }
        let sequence = self
            .expected_next()?
            .ok_or(WriterError::Journal(JournalError::SequenceExhausted))?;
        let mut payload = Vec::with_capacity(reason.len() + 4);
        payload.push(0);
        payload.push(outcome.discriminant());
        payload.push((reason.len() >> 8) as u8);
        payload.push((reason.len() & 0xff) as u8);
        payload.extend_from_slice(reason);
        let event = EventEnvelope {
            session: self.session.clone(),
            branch,
            sequence,
            parent: self.written_high,
            kind: EventKind::CallSettled,
            call: Some(id.clone()),
            plugin: None,
            schema: SchemaVersion::V0,
            payload,
        };
        Ok(crate::encode_envelope(&event).into_bytes())
    }

    /// Appends one envelope drawing from a call earmark instead of fresh
    /// budget: validates session and dense order, checks the rounded
    /// worst case (plus a fresh header when rollover will trigger) fits
    /// the earmark, then rolls over and appends. Oversize is `RecordSize`
    /// with no I/O and no state change; ledger corruption on settle fails
    /// closed with the scan error after releasing the earmark.
    fn append_charged(
        &mut self,
        id: &CallId,
        raw: &[u8],
        earmark: u64,
    ) -> Result<Ack, WriterError> {
        let event = crate::decode_envelope(raw).map_err(JournalError::Envelope)?;
        if event.session != self.session {
            return Err(WriterError::Journal(JournalError::ForeignSession));
        }
        if Some(event.sequence) != self.expected_next()? {
            return Err(WriterError::Journal(JournalError::SequenceOrder));
        }
        let head = *self
            .summaries
            .last()
            .expect("segment set always has a head");
        let active_len = self.segment_len(head.index)?;
        let need = u64::try_from(raw.len())
            .ok()
            .and_then(|n| n.checked_add(4))
            .ok_or(WriterError::Journal(JournalError::RecordSize))?;
        let head_empty = head.count == 0;
        let will_roll = !head_empty
            && active_len
                .checked_add(need)
                .is_none_or(|end| end > self.config.max_segment_bytes);
        let required = if will_roll {
            need.saturating_add(crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES))
        } else {
            round_earmark(need)
        };
        if required > earmark {
            return Err(WriterError::Journal(JournalError::RecordSize));
        }
        if will_roll {
            self.rollover()?;
        }
        let ack = self.active.append(raw)?;
        // The frame is durable now: advance the in-memory cursors
        // before settling accounting, so a settle failure reports
        // Err against truthful sequencing instead of leaving stale
        // cursors and summaries (mirrors `append`).
        self.written_high = Some(event.sequence);
        let head = self.summaries.last_mut().expect("head after rollover");
        head.bytes = head
            .bytes
            .checked_add(need)
            .expect("append after budget check");
        head.count += 1;
        if head.base_sequence.is_none() {
            head.base_sequence = Some(event.sequence);
        }
        if let Err(error) = self.ledger.settle(earmark) {
            // Settle observed ledger corruption: fail closed with the scan
            // error after releasing the earmark from both the ledger and
            // this call's remainder (spec: never re-reserved silently).
            self.ledger.release(earmark);
            self.consume_earmark(id, earmark);
            return Err(error);
        }
        self.consume_earmark(id, earmark);
        Ok(ack)
    }
}

/// Owner bugs fail validation before any I/O: envelope codec, session,
/// dense-order, or plugin-provenance violations. Oversize (`RecordSize`)
/// is classified by each path (intent aborts, output keeps the entry for
/// `fail_call`).
fn is_owner_bug(error: &WriterError) -> bool {
    matches!(
        error,
        WriterError::Journal(
            JournalError::Envelope(_)
                | JournalError::ForeignSession
                | JournalError::SequenceOrder
                | JournalError::MissingPlugin
        )
    )
}

/// Session segment writer guarded by a set-level kernel lock
/// (`<dir>.lock` sibling). Acquired before any segment is opened, scanned, or
/// created and retained for the facade lifetime; stale owner metadata never
/// grants ownership.
#[derive(Debug)]
pub struct LockedSegmentWriter {
    lock: SessionLock,
    set: SegmentSet,
}

impl LockedSegmentWriter {
    /// Sibling lock path for a segment directory: `<dir>.lock`.
    pub fn lock_path(dir: &Path) -> PathBuf {
        let mut os = dir.as_os_str().to_os_string();
        os.push(".lock");
        PathBuf::from(os)
    }

    /// Acquires the set lock, then opens (recovering the torn head tail when
    /// present) or creates the segment set. A non-empty orphan sidecar for a
    /// would-be first segment refuses creation. Quota root is the parent of
    /// the segment directory (hosts place one session per root); without a
    /// parent the segment directory itself is scanned. Unlimited budget:
    /// every admission is still scanned, but never refused.
    pub fn create_or_recover(
        dir: &Path,
        session: SessionId,
        mode: WriteMode,
        config: SegmentConfig,
    ) -> Result<(Self, Option<crate::journal::RecoveryNotice>), WriterError> {
        Self::create_or_recover_with_quota(
            dir,
            session,
            mode,
            config,
            QuotaConfig {
                budget_bytes: u64::MAX,
            },
        )
    }

    /// Budget-enforcing creation/open: admissions reserve against `quota`
    /// and fail with `QuotaExceeded` before any I/O once the accounted
    /// budget would break. Replay and inspection stay available past
    /// exhaustion. Lock acquisition precedes quota (safety first); the lock
    /// file's own bytes are accounted in the opening scan.
    pub fn create_or_recover_with_quota(
        dir: &Path,
        session: SessionId,
        mode: WriteMode,
        config: SegmentConfig,
        quota: QuotaConfig,
    ) -> Result<(Self, Option<crate::journal::RecoveryNotice>), WriterError> {
        let quota_root = dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| dir.to_path_buf());
        Self::create_or_recover_with_quota_rooted(dir, session, mode, config, quota, &quota_root)
    }

    /// Budget-enforcing creation/open whose budget is measured
    /// against `quota_root` rather than the journal's parent.
    ///
    /// A session journal shares one budget with the queues, the
    /// checkpoints and the goals beside it, so its parent is the
    /// right root. A journal that owns its own budget needs this: the
    /// goal ledger's 8 MiB is the goal stream's share, and measuring
    /// it against the whole session root spent it on the turn journal
    /// instead, so every goal command failed once the session passed
    /// 8 MiB while the goal journal was still empty.
    pub fn create_or_recover_with_quota_rooted(
        dir: &Path,
        session: SessionId,
        mode: WriteMode,
        config: SegmentConfig,
        quota: QuotaConfig,
        quota_root: &Path,
    ) -> Result<(Self, Option<crate::journal::RecoveryNotice>), WriterError> {
        let config = config.validate()?;
        let lock = SessionLock::acquire(Self::lock_path(dir))?;
        // The journal directory exists before the scan: the scan
        // reads the root it is pointed at, and a root that is not
        // there yet is not an empty root, it is an unreadable one.
        if !dir.exists() {
            fs::create_dir_all(dir)?;
            crate::lock::sync_parent(dir)?;
        }
        let quota_root = quota_root.to_path_buf();
        let mut ledger = QuotaLedger::scan(quota, &quota_root)?;
        let indexes = list_segments(dir)?;
        if indexes.is_empty() {
            // Reserve the fresh header before writing anything admittable.
            // The lock file is already on disk (acquired before the scan),
            // so it is counted in usage, not reserved again.
            let reservation = crate::quota::accounted_len(MAX_SEGMENT_HEADER_BYTES);
            ledger.reserve(reservation)?;
            let created = Self::create_first(dir, session.clone(), mode);
            let (active, bytes) = match created {
                Ok(parts) => parts,
                Err(error) => {
                    ledger.release(reservation);
                    return Err(error);
                }
            };
            let mut set = SegmentSet {
                dir: dir.to_path_buf(),
                session,
                mode,
                config,
                summaries: vec![SegmentSummary {
                    index: 1,
                    base_sequence: None,
                    count: 0,
                    bytes,
                }],
                last_reconcile: None,
                active,
                written_high: None,
                ledger,
                calls: HashMap::new(),
            };
            // Settle the creation reservation against rescanned actuals.
            if let Err(error) = set.ledger.settle(reservation) {
                set.ledger.release(reservation);
                return Err(error);
            }
            return Ok((Self { lock, set }, None));
        }
        Self::open_locked(lock, dir, mode, config, indexes, ledger)
    }

    /// Creates the first segment file and returns its writer plus header
    /// length. The caller owns quota settlement; failures here leave the
    /// reservation releasable and any partial files counted by rescan.
    fn create_first(
        dir: &Path,
        session: SessionId,
        mode: WriteMode,
    ) -> Result<(SessionWriter<File>, u64), WriterError> {
        let first = segment_path(dir, 1);
        let orphan = crate::journal::load_evidence(&first)?;
        if !orphan.is_empty() {
            return Err(WriterError::Journal(JournalError::Corrupt(
                "orphan recovery evidence with no journal",
            )));
        }
        let (active, bytes) = create_segment_guarded(&first, |storage| {
            let active = SessionWriter::create(storage, session.clone(), mode)?;
            crate::lock::sync_parent(&first)?;
            let bytes = fs::metadata(&first)?.len();
            Ok((active, bytes))
        })?;
        Ok((active, bytes))
    }

    fn open_locked(
        lock: SessionLock,
        dir: &Path,
        mode: WriteMode,
        config: SegmentConfig,
        indexes: Vec<u32>,
        ledger: QuotaLedger,
    ) -> Result<(Self, Option<crate::journal::RecoveryNotice>), WriterError> {
        // Single pass: open each segment once (recovering only the head),
        // cross-check session/version/metadata, then derive the boundary
        // summary with one bounded replay per segment (no whole-history
        // retention, one bounded frame at a time).
        let mut reference: Option<(u32, Vec<u8>, SessionId)> = None;
        let mut checked: Vec<SegmentSummary> = Vec::with_capacity(indexes.len());
        let mut head_notice = None;
        let mut head: Option<SessionWriter<File>> = None;
        // Running predecessor top: the base every open/replay continues.
        let mut high: Option<Sequence> = None;
        let last = *indexes.last().expect("non-empty index list");
        for (position, index) in indexes.iter().enumerate() {
            let path = segment_path(dir, *index);
            // Base-relative open: continuation segments continue the
            // predecessor top, so intra-file density is checked from the
            // true base rather than from 1.
            let prev = high;
            let mut journal = if *index == last {
                let (journal, notice) = Journal::recover_continuing(&path, prev)?;
                head_notice = notice;
                journal
            } else {
                Journal::reopen_file_continuing(&path, prev).map_err(|e| match e {
                    JournalError::Corrupt("truncated frame/header") => {
                        WriterError::Journal(JournalError::RecoveryPending)
                    }
                    other => other.into(),
                })?
            };
            let seen = reference.get_or_insert_with(|| {
                (
                    journal.format_version(),
                    journal.header_extension().to_vec(),
                    journal.session().clone(),
                )
            });
            if journal.session() != &seen.2 {
                return Err(WriterError::Journal(JournalError::ForeignSession));
            }
            if journal.format_version() != seen.0 {
                return Err(WriterError::Journal(JournalError::FormatVersion(
                    journal.format_version(),
                )));
            }
            if journal.header_extension() != seen.1 {
                return Err(WriterError::Journal(JournalError::Corrupt(
                    "segment writer metadata mismatch",
                )));
            }
            let mut base: Option<Sequence> = None;
            let mut count = 0u64;
            let mut top: Option<Sequence> = None;
            journal.replay_continuing(prev, |item| {
                if let ReplayItem::Record(record) = item {
                    let seq = record.event().sequence;
                    if base.is_none() {
                        base = Some(seq);
                    }
                    count += 1;
                    top = Some(seq);
                }
            })?;
            // Only the head may be empty: the base-relative open above
            // already proved dense continuation for non-empty segments.
            if base.is_none() && position + 1 != indexes.len() {
                return Err(WriterError::Journal(JournalError::SequenceOrder));
            }
            if top.is_some() {
                high = top;
            }
            let bytes = fs::metadata(&path)?.len();
            checked.push(SegmentSummary {
                index: *index,
                base_sequence: base,
                count,
                bytes,
            });
            if *index == last {
                let writer = SessionWriter::new(journal, mode)?;
                head = Some(writer);
            }
        }
        let mut set = SegmentSet {
            dir: dir.to_path_buf(),
            session: reference.expect("reference").2,
            mode,
            config,
            summaries: checked,
            active: head.expect("head writer"),
            last_reconcile: None,
            written_high: high,
            ledger,
            calls: HashMap::new(),
        };
        // Crash-orphaned intents (admitted but never terminally settled
        // before the drop) have no live owner, so they reopen as Unknown
        // with a best-effort durable Unknown terminal re-emit.
        set.reconcile_unknown_on_open()?;
        Ok((Self { lock, set }, head_notice))
    }

    pub fn lock(&self) -> &SessionLock {
        &self.lock
    }

    pub fn mode(&self) -> WriteMode {
        self.set.mode()
    }

    pub fn high_water(&self) -> Option<Sequence> {
        self.set.high_water()
    }

    /// See [`SegmentSet::written_high_water`]: the written mark leads the
    /// durable one between an append and its sync.
    pub fn written_high_water(&self) -> Option<Sequence> {
        self.set.written_high_water()
    }

    pub fn summaries(&self) -> &[SegmentSummary] {
        self.set.summaries()
    }

    /// Accounted bytes on disk by category (crash leftovers included).
    pub fn quota_usage(&self) -> crate::quota::CategoryUsage {
        self.set.ledger.usage()
    }

    /// Disk usage plus outstanding reservations.
    pub fn quota_total(&self) -> u64 {
        self.set.ledger.total()
    }

    /// Budget remaining for new reservations.
    pub fn quota_available(&self) -> u64 {
        self.set.ledger.available()
    }

    pub fn append(&mut self, raw: &[u8]) -> Result<Ack, WriterError> {
        self.set.append(raw)
    }

    pub fn commit(&mut self) -> Result<Option<Sequence>, WriterError> {
        self.set.commit()
    }

    pub fn replay(&mut self, visit: impl FnMut(ReplayItem<'_>) -> bool) -> Result<(), WriterError> {
        self.set.replay(visit)
    }

    /// Reserves intent/output/terminal capacity for one call before
    /// dispatch; refuses with `QuotaExceeded` before any external effect
    /// at saturation.
    pub fn admit_call(
        &mut self,
        id: CallId,
        branch: BranchId,
        intent_frame_worst: u64,
        config: AdmissionConfig,
    ) -> Result<AdmittedCall, WriterError> {
        self.set.admit_call(id, branch, intent_frame_worst, config)
    }

    pub fn dispatch_intent(
        &mut self,
        token: &AdmittedCall,
        raw: &[u8],
    ) -> Result<Ack, WriterError> {
        self.set.dispatch_intent(token, raw)
    }

    pub fn settle_output(&mut self, token: &AdmittedCall, raw: &[u8]) -> Result<Ack, WriterError> {
        self.set.settle_output(token, raw)
    }

    pub fn settle_terminal(
        &mut self,
        token: &AdmittedCall,
        branch: BranchId,
        outcome: CallOutcome,
        reason: &[u8],
    ) -> Result<Ack, WriterError> {
        self.set.settle_terminal(token, branch, outcome, reason)
    }

    pub fn fail_call(
        &mut self,
        token: &AdmittedCall,
        branch: BranchId,
        reason: &[u8],
    ) -> Result<Ack, WriterError> {
        self.set.fail_call(token, branch, reason)
    }

    pub fn abort_call(&mut self, token: &AdmittedCall) -> Result<(), WriterError> {
        self.set.abort_call(token)
    }

    /// Owner-declared outcome-unknown (cancellation path); persists via
    /// [`LockedSegmentWriter::settle_unknown`].
    pub fn abandon_unknown(&mut self, id: &CallId) -> Result<(), WriterError> {
        self.set.abandon_unknown(id)
    }

    /// Journals a durable `Unknown` terminal for a table-unknown call
    /// once the journal is writable again; the entry stays unknown until
    /// [`LockedSegmentWriter::resolve_unknown`].
    pub fn settle_unknown(&mut self, id: &CallId, reason: &[u8]) -> Result<Ack, WriterError> {
        self.set.settle_unknown(id, reason)
    }

    /// Calls marked outcome-unknown by journal failure; resolve with
    /// [`LockedSegmentWriter::resolve_unknown`] after reconciling.
    pub fn unknown_calls(&self) -> Vec<CallId> {
        self.set.unknown_calls()
    }

    pub fn resolve_unknown(&mut self, id: &CallId) -> Result<(), WriterError> {
        self.set.resolve_unknown(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "wisp-segments-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("test root");
        root
    }

    /// A failed segment init leaves no orphan: the path is removed
    /// so a retry starts clean instead of tripping "already exists".
    #[test]
    fn failed_segment_init_leaves_no_orphan() {
        let root = temp_root("orphan");
        let path = segment_path(&root, 7);
        let result: Result<(), WriterError> = create_segment_guarded(&path, |_storage| {
            Err(WriterError::Journal(JournalError::Corrupt("injected")))
        });
        assert!(result.is_err(), "the injected failure surfaces");
        assert!(!path.exists(), "orphan removed so retry starts clean");
        let retry: Result<u32, WriterError> = create_segment_guarded(&path, |_storage| Ok(41));
        assert_eq!(retry.expect("retry succeeds"), 41);
        assert!(path.exists(), "retry creates the file");
        let _ = std::fs::remove_dir_all(&root);
    }
}
