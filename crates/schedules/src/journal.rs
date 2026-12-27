//! The fire journal (`docs/design/schedules-v0.md`): one locked segment
//! writer, `eve/schedule-fire-v0` custom envelopes, one start and exactly
//! one terminal per fire.
//!
//! A [`FireJournal`] holds its journal for its lifetime, so a second
//! writer against the same journal is refused by the segment lock rather
//! than interleaving records. Every state change commits its record
//! before it is visible.

use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Custom-envelope schema for every fire fact.
pub const FIRE_SCHEMA: &str = "eve/schedule-fire-v0";
/// Provenance stamped on fire envelopes.
pub const PLUGIN_ID: &str = "schedules";
/// Directory under a session root that holds one journal per schedules run.
pub const SCHEDULES_DIR: &str = "schedules";

const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_REASON_BYTES: usize = 512;

/// How one fire ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FireOutcome {
    Completed,
    Failed,
    Unknown,
}

impl FireOutcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Unknown => "unknown",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// One fire's identity: which schedule, which minute.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Fire {
    pub name: String,
    pub minute: String,
}

impl Fire {
    pub fn new(name: impl Into<String>, minute: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            minute: minute.into(),
        }
    }
}

/// One durable fire fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FireRecord {
    FireDue {
        name: String,
        minute: String,
    },
    FireStarted {
        name: String,
        minute: String,
        from: Option<u64>,
    },
    FireSettled {
        name: String,
        minute: String,
        outcome: FireOutcome,
        reason: String,
        bytes: u64,
        to: Option<u64>,
    },
    FireDeferred {
        name: String,
        minute: String,
    },
    FireCoalesced {
        name: String,
        minute: String,
        into: String,
    },
}

impl FireRecord {
    fn kind(&self) -> &'static str {
        match self {
            Self::FireDue { .. } => "fire-due",
            Self::FireStarted { .. } => "fire-started",
            Self::FireSettled { .. } => "fire-settled",
            Self::FireDeferred { .. } => "fire-deferred",
            Self::FireCoalesced { .. } => "fire-coalesced",
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if text.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes: Vec<u8> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<_>>()?;
    out.extend(bytes);
    Some(out)
}

fn text_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<String> {
    Some(String::from_utf8(unhex(map.get(key).copied()?)?).ok()?)
}

fn number(map: &BTreeMap<&str, &str>, key: &str) -> Option<u64> {
    map.get(key)?.parse().ok()
}

fn cursor_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<Option<u64>> {
    match *map.get(key)? {
        "none" => Some(None),
        raw => Some(Some(raw.parse().ok()?)),
    }
}

fn fields(record: &FireRecord) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        FireRecord::FireDue { name, minute } => {
            out.push(("kind", "fire-due".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
        }
        FireRecord::FireStarted { name, minute, from } => {
            out.push(("kind", "fire-started".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
            out.push((
                "from",
                from.map_or_else(|| "none".to_string(), |sequence| sequence.to_string()),
            ));
        }
        FireRecord::FireSettled {
            name,
            minute,
            outcome,
            reason,
            bytes,
            to,
        } => {
            out.push(("kind", "fire-settled".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
            out.push(("outcome", outcome.as_str().to_string()));
            out.push(("reason", hex(reason.as_bytes())));
            out.push(("bytes", bytes.to_string()));
            out.push((
                "to",
                to.map_or_else(|| "none".to_string(), |sequence| sequence.to_string()),
            ));
        }
        FireRecord::FireDeferred { name, minute } => {
            out.push(("kind", "fire-deferred".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
        }
        FireRecord::FireCoalesced { name, minute, into } => {
            out.push(("kind", "fire-coalesced".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
            out.push(("into", hex(into.as_bytes())));
        }
    }
    out
}

fn encode_record(record: &FireRecord) -> Option<Vec<u8>> {
    let mut text = String::from("v=1");
    for (key, value) in fields(record) {
        text.push(' ');
        text.push_str(key);
        text.push('=');
        text.push_str(&value);
    }
    let bytes = text.into_bytes();
    if bytes.len() > MAX_RECORD_BYTES {
        return None;
    }
    Some(bytes)
}

fn parse_map(body: &[u8]) -> Option<BTreeMap<&str, &str>> {
    let text = core::str::from_utf8(body).ok()?;
    let mut map = BTreeMap::new();
    for field in text.split_whitespace() {
        let (key, value) = field.split_once('=')?;
        if map.insert(key, value).is_some() {
            return None;
        }
    }
    Some(map)
}

fn decode_record(body: &[u8]) -> Option<FireRecord> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    let name = || -> Option<String> { Some(String::from_utf8(unhex(map.get("name")?)?).ok()?) };
    let minute = || -> Option<String> { Some(map.get("minute")?.to_string()) };
    match *map.get("kind")? {
        "fire-due" => Some(FireRecord::FireDue {
            name: name()?,
            minute: minute()?,
        }),
        "fire-started" => Some(FireRecord::FireStarted {
            name: name()?,
            minute: minute()?,
            from: cursor_field(&map, "from")?,
        }),
        "fire-settled" => Some(FireRecord::FireSettled {
            name: name()?,
            minute: minute()?,
            outcome: FireOutcome::parse(map.get("outcome")?)?,
            reason: text_field(&map, "reason")?,
            bytes: number(&map, "bytes")?,
            to: cursor_field(&map, "to")?,
        }),
        "fire-deferred" => Some(FireRecord::FireDeferred {
            name: name()?,
            minute: minute()?,
        }),
        "fire-coalesced" => Some(FireRecord::FireCoalesced {
            name: name()?,
            minute: minute()?,
            into: text_field(&map, "into")?,
        }),
        _ => None,
    }
}

/// Truncates journal text at a char boundary.
fn bound_text(text: &str, cap: usize) -> String {
    if text.len() <= cap {
        return text.to_string();
    }
    let mut end = cap;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

/// The journal directory for a schedules run under a session root.
pub fn journal_dir(root: &Path, name: &str) -> PathBuf {
    root.join(SCHEDULES_DIR).join(name)
}

/// Everything that can go wrong while writing or reading a fire journal.
#[derive(Debug)]
pub enum FireError {
    Invalid(&'static str),
    Journal(WriterError),
    Corrupt(&'static str),
}

impl std::fmt::Display for FireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid fire journal: {message}"),
            Self::Journal(error) => write!(f, "fire journal refused: {error}"),
            Self::Corrupt(message) => write!(f, "fire journal corrupt: {message}"),
        }
    }
}

impl std::error::Error for FireError {}

/// The journal of one schedules run, held for its lifetime.
#[derive(Debug)]
pub struct FireJournal {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
}

impl FireJournal {
    /// Opens or recovers the journal under `dir`.
    pub fn open(dir: &Path, session: SessionId, branch: BranchId) -> Result<Self, FireError> {
        std::fs::create_dir_all(dir).map_err(|error| {
            FireError::Journal(WriterError::Io(std::io::Error::other(error.to_string())))
        })?;
        let (writer, _) = LockedSegmentWriter::create_or_recover(
            dir,
            session.clone(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
        )
        .map_err(FireError::Journal)?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
        })
    }

    /// Replays every recognized fire record in durable order.
    pub fn records(&mut self) -> Result<Vec<FireRecord>, FireError> {
        self.replay()
    }

    /// Appends and commits one fire fact.
    pub fn append(&mut self, record: &FireRecord) -> Result<Sequence, FireError> {
        let payload = encode_record(record).ok_or(FireError::Invalid("fire record exceeds cap"))?;
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| FireError::Invalid("journal sequence exhausted"))?,
            None => Sequence::FIRST,
        };
        let mut tagged = FIRE_SCHEMA.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(&payload);
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(PLUGIN_ID).expect("static plugin id")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(FireError::Journal)?;
        self.writer.commit().map_err(FireError::Journal)?;
        self.parent = Some(sequence);
        Ok(sequence)
    }

    fn replay(&mut self) -> Result<Vec<FireRecord>, FireError> {
        let mut records = Vec::new();
        let mut malformed = None;
        self.writer
            .replay(|item| {
                if let corelib::journal::ReplayItem::Record(record) = item {
                    let event = record.event();
                    if event.kind == EventKind::Custom
                        && event
                            .plugin
                            .as_ref()
                            .is_some_and(|id| id.as_str() == PLUGIN_ID)
                    {
                        let Some(body) = event.payload.strip_prefix(FIRE_SCHEMA.as_bytes()) else {
                            malformed = Some(FireError::Corrupt("unknown fire schema"));
                            return false;
                        };
                        let Some(body) = body.strip_prefix(b"\n") else {
                            malformed = Some(FireError::Corrupt("missing fire body"));
                            return false;
                        };
                        match decode_record(body) {
                            Some(record) => records.push(record),
                            None => {
                                malformed = Some(FireError::Corrupt("invalid fire body"));
                                return false;
                            }
                        }
                    }
                }
                true
            })
            .map_err(FireError::Journal)?;
        malformed.map_or(Ok(records), Err)
    }
}

/// Lock-free replay of a fire journal for a reader.
pub fn read_journal(dir: &Path, session: &SessionId) -> Result<Vec<FireRecord>, FireError> {
    let mut records = Vec::new();
    let mut malformed: Option<FireError> = None;
    corelib::segments::replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            if event.kind == EventKind::Custom
                && event
                    .plugin
                    .as_ref()
                    .is_some_and(|id| id.as_str() == PLUGIN_ID)
            {
                let Some(body) = event.payload.strip_prefix(FIRE_SCHEMA.as_bytes()) else {
                    malformed = Some(FireError::Corrupt("unknown fire schema"));
                    return false;
                };
                let Some(body) = body.strip_prefix(b"\n") else {
                    malformed = Some(FireError::Corrupt("missing fire body"));
                    return false;
                };
                match decode_record(body) {
                    Some(record) => records.push(record),
                    None => {
                        malformed = Some(FireError::Corrupt("invalid fire body"));
                        return false;
                    }
                }
            }
        }
        true
    })
    .map_err(FireError::Journal)?;
    if let Some(error) = malformed {
        return Err(error);
    }
    Ok(records)
}

/// Bounds a terminal's reason text at a char boundary.
pub fn bound_reason(text: &str) -> String {
    bound_text(text, MAX_REASON_BYTES)
}
