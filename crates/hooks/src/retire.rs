//! Session retirement records (`docs/design/hooks-v1.md`): the durable
//! cause a hook's retire verdict leaves in the session journal.
//!
//! One record is one `EventKind::Custom` envelope with schema
//! `eve/hook-retire-v0` and plugin provenance `hooks`, written through
//! the same locked segment-writer discipline as the queue, goal, and
//! schedule journals. The cause is the hook name plus its bounded reason;
//! the triggering fact and the optional note travel with it.

use std::path::Path;

use corelib::segments::{replay_session_dir, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};

use crate::fact::FactName;
use crate::wire;

/// Custom-envelope schema for a hook retirement record.
pub const RETIRE_SCHEMA: &str = "eve/hook-retire-v0";
/// Plugin provenance stamped on retirement envelopes.
pub const RETIRE_PLUGIN: &str = "hooks";
/// Payload version of the retirement record.
pub const RETIRE_VERSION: u64 = 1;

/// One hook retirement verdict: which hook retired the session, why, the
/// optional note, and the fact that triggered it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Retirement {
    /// Subscription name that returned the retire verdict: the cause's
    /// `hook` identity.
    pub hook: String,
    /// Bounded reason text, when the hook supplied one.
    pub reason: Option<String>,
    /// Bounded optional note from the same reply.
    pub note: Option<String>,
    /// The fact whose dispatch produced the verdict.
    pub event: FactName,
}

impl Retirement {
    /// Builds a retirement, sanitising the free-text fields with the v0
    /// hook-text policy (ASCII graphics and space only, capped at
    /// `MAX_HOOK_TEXT_CHARS`).
    pub fn new(
        hook: String,
        reason: Option<String>,
        note: Option<String>,
        event: FactName,
    ) -> Self {
        Self {
            hook,
            reason: reason.map(|text| crate::head(&text)),
            note: note.map(|text| crate::head(&text)),
            event,
        }
    }

    /// The cause identity: the hook that retired the session.
    pub fn cause(&self) -> &str {
        &self.hook
    }
}

/// One session's retirement journal: a locked writer over the session's
/// `segments/` directory.
#[derive(Debug)]
pub struct RetireJournal {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
}

impl RetireJournal {
    /// Opens (or creates) the session journal directory for writing.
    /// A second writer against the same directory is refused by the
    /// segment lock, like every other Wisp journal.
    pub fn open(dir: &Path, session: SessionId, branch: BranchId) -> Result<Self, String> {
        std::fs::create_dir_all(dir)
            .map_err(|error| format!("retire journal: create {}: {error}", dir.display()))?;
        let (writer, _) = LockedSegmentWriter::create_or_recover(
            dir,
            session.clone(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
        )
        .map_err(|error| format!("retire journal: {error}"))?;
        let parent = writer.high_water();
        Ok(Self {
            writer,
            session,
            branch,
            parent,
        })
    }

    /// Appends and commits one retirement cause, returning its sequence.
    pub fn append(&mut self, retirement: &Retirement) -> Result<Sequence, String> {
        let record = Retirement::new(
            retirement.hook.clone(),
            retirement.reason.clone(),
            retirement.note.clone(),
            retirement.event,
        );
        if record.hook.is_empty() || record.hook.len() > crate::MAX_SESSION_FIELD_BYTES {
            return Err("retire journal: hook name is empty or outside its bound".to_string());
        }
        let payload = wire::retire_payload(&record);
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| "retire journal: sequence exhausted".to_string())?,
            None => Sequence::FIRST,
        };
        let mut tagged = RETIRE_SCHEMA.as_bytes().to_vec();
        tagged.push(b'\n');
        tagged.extend_from_slice(&payload);
        let event = EventEnvelope {
            session: self.session.clone(),
            branch: self.branch.clone(),
            sequence,
            parent: self.parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(RETIRE_PLUGIN).expect("static retire plugin id")),
            schema: SchemaVersion::V0,
            payload: tagged,
        };
        self.writer
            .append(encode_envelope(&event).as_bytes())
            .map_err(|error| format!("retire journal: {error}"))?;
        self.writer
            .commit()
            .map_err(|error| format!("retire journal: {error}"))?;
        self.parent = Some(sequence);
        Ok(sequence)
    }
}

/// Lock-free replay of a session journal's retirement records. Malformed
/// retirement records are an error, never read as empty.
pub fn read_retirements(dir: &Path, session: &SessionId) -> Result<Vec<Retirement>, String> {
    let mut records = Vec::new();
    let mut malformed: Option<String> = None;
    replay_session_dir(dir, session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            if event.kind == EventKind::Custom
                && event
                    .plugin
                    .as_ref()
                    .is_some_and(|id| id.as_str() == RETIRE_PLUGIN)
            {
                let Some(body) = event.payload.strip_prefix(RETIRE_SCHEMA.as_bytes()) else {
                    malformed = Some("retire journal: unknown retire schema".to_string());
                    return false;
                };
                let Some(body) = body.strip_prefix(b"\n") else {
                    malformed = Some("retire journal: missing retire body".to_string());
                    return false;
                };
                match wire::parse_retire_payload(body) {
                    Ok(record) => records.push(record),
                    Err(reason) => {
                        malformed = Some(format!("retire journal: {reason}"));
                        return false;
                    }
                }
            }
        }
        true
    })
    .map_err(|error| format!("retire journal: {error}"))?;
    if let Some(reason) = malformed {
        return Err(reason);
    }
    Ok(records)
}
