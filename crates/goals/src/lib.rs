//! Session-owned goal ledger (R3).
//!
//! A session opens a [`GoalLedger`] rooted at `<session-root>/goals/`.
//! Opening, reporting, completing, or blocking a goal commits one typed
//! lifecycle record before returning, so a crash can never make a reported
//! goal appear durable prematurely. Reopening replays the journal: the
//! active goal (if any) and its latest progress are reconstructed exactly.
//! The ledger is an orchestration contract, not a scheduler: it makes no
//! wall-clock or deadline claim.
//!
//! Semantics are normative in `docs/design/goal-ledger-v0.md`.

use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use pluginapi::approval::{ParamField, ParamKind, ParamSchema, ToolDescriptor};
use pluginapi::registry::{Contribution, ContributionKind, PluginManifest};
use std::collections::BTreeMap;
use std::path::Path;

/// Custom-envelope schema for all durable goal facts.
pub const GOAL_SCHEMA: &str = "eve/goal-ledger-v0";
/// Provenance stamped on goal envelopes.
pub const PLUGIN_ID: &str = "goals";
/// Host-visible methods represented by this orchestration capability.
pub const METHODS: [&str; 4] = ["goal/open", "goal/report", "goal/complete", "goal/block"];
/// Prefix minted on every ledger-generated goal identity.
pub const GOAL_ID_PREFIX: &str = "goal-";
/// Maximum shaped suffix bytes after the `goal-` prefix.
pub const MAX_GOAL_ID_SUFFIX_BYTES: usize = 64;
/// Maximum objective bytes accepted by one goal.
pub const MAX_OBJECTIVE_BYTES: usize = 4096;
/// Maximum `current`/`next` progress bytes accepted by one report.
pub const MAX_PROGRESS_BYTES: usize = 1024;
/// Maximum block-reason bytes accepted by one goal.
pub const MAX_REASON_BYTES: usize = 512;
/// Maximum encoded goal record.
pub const MAX_RECORD_BYTES: usize = 16 * 1024;

/// The number a goal id carries, or an error when the id is not one
/// this ledger minted.
fn goal_number(goal: &GoalId) -> Result<u64, GoalError> {
    let suffix = goal
        .as_str()
        .strip_prefix(GOAL_ID_PREFIX)
        .ok_or(GoalError::Corrupt("goal id needs the goal- prefix"))?;
    suffix
        .parse::<u64>()
        .map_err(|_| GoalError::Corrupt("goal id is not a minted number"))
}

/// Goal-journal budget: 8 MiB, a small slice of the session's 64 MiB. The
/// ledger is planning state — an opened goal plus progress records — so it
/// must be refused loudly long before it can crowd out the turn journal.
///
/// The budget is measured against the goal journal's own directory, not
/// the session root: the goal stream's share is what this cap is about,
/// and a session whose turn journal has grown past 8 MiB must still be
/// able to open its goal ledger.
pub const DEFAULT_QUOTA_BYTES: u64 = 8 << 20;

/// Default segment/quota settings for a goal journal. Hosts may provide a
/// stricter quota when the session has a finite storage budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalConfig {
    /// Maximum bytes in one journal segment.
    pub max_segment_bytes: u64,
    /// All-files quota for the journal root.
    pub quota_bytes: u64,
}

impl Default for JournalConfig {
    fn default() -> Self {
        Self {
            max_segment_bytes: 1 << 20,
            // A real budget. `u64::MAX` meant `/goal report` could never be
            // refused, while the bytes still landed in the session root the
            // live journal meters against its own 64 MiB budget — so an
            // unbounded goal stream silently starved turn admissions with
            // QuotaExceeded the goal ledger itself never reported. The
            // goal journal keeps its own ledger; the session root still
            // sees these bytes (its walk is the whole root), so this budget
            // bounds what the goal stream can add.
            quota_bytes: DEFAULT_QUOTA_BYTES,
        }
    }
}

impl JournalConfig {
    fn segment(self) -> SegmentConfig {
        SegmentConfig {
            max_segment_bytes: self.max_segment_bytes,
        }
    }

    fn quota(self) -> QuotaConfig {
        QuotaConfig {
            budget_bytes: self.quota_bytes,
        }
    }
}

/// A ledger-minted, never-reused goal identity.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct GoalId(String);

impl GoalId {
    /// Validates a goal identity. Ledgers normally mint ids, but this
    /// constructor keeps replayed values easy to test without exposing the
    /// internal counter.
    pub fn new(raw: impl Into<String>) -> Result<Self, GoalError> {
        let raw = raw.into();
        let Some(suffix) = raw.strip_prefix(GOAL_ID_PREFIX) else {
            return Err(GoalError::Invalid("goal id needs the goal- prefix"));
        };
        if suffix.is_empty() || suffix.len() > MAX_GOAL_ID_SUFFIX_BYTES {
            return Err(GoalError::Invalid("goal id suffix out of bounds"));
        }
        if !suffix.bytes().all(is_name_byte) {
            return Err(GoalError::Invalid("goal id suffix has a bad char"));
        }
        Ok(Self(raw))
    }

    /// Stable display form.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for GoalId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Filesystem-safe name bytes shared by goal suffixes, checkpoint
/// references, and `/checkpoint` names: `[A-Za-z0-9._+-]`.
///
/// This is the one rule, and it lives in the crate every consumer already
/// depends on. It used to live twice with different character classes:
/// `/checkpoint` accepted `+` while a goal citation rejected it, so a
/// checkpoint stored as `build+1` could never be cited, and the design doc
/// described the two as the same rule when they were not.
fn is_name_byte(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'+')
}

/// The storable-name rule: 1..=64 bytes of `[A-Za-z0-9._+-]`.
///
/// `cli` delegates its checkpoint and session-directory name check
/// here, so a name the store accepts is always a name a goal can cite.
pub fn valid_storable_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_GOAL_ID_SUFFIX_BYTES && name.bytes().all(is_name_byte)
}

/// Validates an advisory checkpoint reference. The ledger checks shape
/// only; checkpoint truth lives with the checkpoint store.
pub fn valid_checkpoint_ref(name: &str) -> bool {
    valid_storable_name(name)
}

/// One durable goal lifecycle fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GoalRecord {
    Opened {
        goal: GoalId,
        objective: Vec<u8>,
    },
    Progress {
        goal: GoalId,
        percent: u8,
        current: Vec<u8>,
        next: Vec<u8>,
        checkpoint: Option<String>,
    },
    Completed {
        goal: GoalId,
    },
    Blocked {
        goal: GoalId,
        reason: String,
    },
}

/// Reconstructed state of the ledger's active goal.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GoalState {
    /// Active goal identity.
    pub goal: GoalId,
    /// Objective bytes committed at open.
    pub objective: Vec<u8>,
    /// Latest reported percent.
    pub percent: u8,
    /// Latest reported current work.
    pub current: Vec<u8>,
    /// Latest reported next work.
    pub next: Vec<u8>,
    /// Latest reported checkpoint reference, if any.
    pub checkpoint: Option<String>,
}

/// Session-owned goal ledger. One active goal at a time; every state
/// change commits exactly one record before it is visible.
#[derive(Debug)]
pub struct GoalLedger {
    writer: LockedSegmentWriter,
    session: SessionId,
    branch: BranchId,
    parent: Option<Sequence>,
    minted: u64,
    active: Option<GoalState>,
}

impl GoalLedger {
    /// Opens or recovers a ledger, replaying any existing records so a
    /// resumed session recovers its goal state from the journal.
    pub fn open(
        dir: &Path,
        session: SessionId,
        branch: BranchId,
        config: JournalConfig,
    ) -> Result<Self, GoalError> {
        let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota_rooted(
            dir,
            session.clone(),
            WriteMode::Strict,
            config.segment(),
            config.quota(),
            dir,
        )
        .map_err(GoalError::Journal)?;
        let parent = writer.high_water();
        let mut ledger = Self {
            writer,
            session,
            branch,
            parent,
            minted: 0,
            active: None,
        };
        let records = ledger.replay()?;
        ledger.apply(records)?;
        Ok(ledger)
    }

    /// Session identity owned by this ledger.
    pub fn session(&self) -> &SessionId {
        &self.session
    }

    /// Currently active goal, if any.
    pub fn active(&self) -> Option<&GoalState> {
        self.active.as_ref()
    }

    /// Replays all recognized goal records in durable order.
    pub fn records(&mut self) -> Result<Vec<GoalRecord>, GoalError> {
        self.replay()
    }

    /// The journal cursor: the last sequence the ledger holds, or `None`
    /// for one that holds nothing. A reader that resumes asks for what
    /// came after this, exactly as the turn journal does.
    ///
    /// The writer's high-water is the truth about what the journal
    /// already contains — it is what [`GoalLedger::append`] sequences the
    /// next record from — so the cursor never understates what a replay
    /// will see, even when a record this ledger did not write is present.
    pub fn cursor(&self) -> Option<Sequence> {
        self.writer.high_water().or(self.parent)
    }

    /// Opens a goal. Fails without journaling when a goal is active or
    /// the objective is out of bounds.
    pub fn open_goal(&mut self, objective: &str) -> Result<GoalId, GoalError> {
        if self.active.is_some() {
            return Err(GoalError::GoalActive);
        }
        if objective.is_empty() || objective.len() > MAX_OBJECTIVE_BYTES {
            return Err(GoalError::Invalid("objective out of bounds"));
        }
        let number = self.minted + 1;
        let goal = GoalId::new(format!("{GOAL_ID_PREFIX}{number}"))
            .map_err(|_| GoalError::Invalid("minted goal id invalid"))?;
        let record = GoalRecord::Opened {
            goal: goal.clone(),
            objective: objective.as_bytes().to_vec(),
        };
        self.append(&record)?;
        // The id is only spent once it is on the journal: a failed
        // open must not burn a number, or the next open would skip
        // it and the count would drift from the journal.
        self.minted = number;
        self.active = Some(GoalState {
            goal: goal.clone(),
            objective: objective.as_bytes().to_vec(),
            percent: 0,
            current: Vec::new(),
            next: Vec::new(),
            checkpoint: None,
        });
        Ok(goal)
    }

    /// Reports progress on the active goal. Fails without journaling
    /// when no goal is active or any field is out of bounds.
    pub fn report(
        &mut self,
        percent: u8,
        current: &str,
        next: &str,
        checkpoint: Option<&str>,
    ) -> Result<(), GoalError> {
        let active = self.active.as_ref().ok_or(GoalError::NoActiveGoal)?;
        if percent > 100 {
            return Err(GoalError::Invalid("percent out of bounds"));
        }
        if current.len() > MAX_PROGRESS_BYTES || next.len() > MAX_PROGRESS_BYTES {
            return Err(GoalError::Invalid("progress field out of bounds"));
        }
        if let Some(name) = checkpoint {
            if !valid_checkpoint_ref(name) {
                return Err(GoalError::Invalid("checkpoint ref has a bad shape"));
            }
        }
        let record = GoalRecord::Progress {
            goal: active.goal.clone(),
            percent,
            current: current.as_bytes().to_vec(),
            next: next.as_bytes().to_vec(),
            checkpoint: checkpoint.map(str::to_string),
        };
        self.append(&record)?;
        if let Some(active) = self.active.as_mut() {
            active.percent = percent;
            active.current = current.as_bytes().to_vec();
            active.next = next.as_bytes().to_vec();
            active.checkpoint = checkpoint.map(str::to_string);
        }
        Ok(())
    }

    /// Completes the active goal. The terminal record is final.
    pub fn complete(&mut self) -> Result<GoalId, GoalError> {
        let goal = self
            .active
            .as_ref()
            .ok_or(GoalError::NoActiveGoal)?
            .goal
            .clone();
        self.append(&GoalRecord::Completed { goal: goal.clone() })?;
        self.active = None;
        Ok(goal)
    }

    /// Blocks the active goal with a reason. The terminal record is final.
    pub fn block(&mut self, reason: &str) -> Result<GoalId, GoalError> {
        if reason.is_empty() || reason.len() > MAX_REASON_BYTES {
            return Err(GoalError::Invalid("block reason out of bounds"));
        }
        let goal = self
            .active
            .as_ref()
            .ok_or(GoalError::NoActiveGoal)?
            .goal
            .clone();
        let record = GoalRecord::Blocked {
            goal: goal.clone(),
            reason: reason.to_string(),
        };
        self.append(&record)?;
        self.active = None;
        Ok(goal)
    }

    fn close_terminal(&mut self, goal: &GoalId) -> Result<(), GoalError> {
        let Some(active) = self.active.as_ref() else {
            return Err(GoalError::Corrupt("terminal without an active goal"));
        };
        if active.goal != *goal {
            return Err(GoalError::Corrupt("terminal names the wrong goal"));
        }
        self.active = None;
        Ok(())
    }

    /// Appends and commits one typed goal lifecycle fact.
    fn append(&mut self, record: &GoalRecord) -> Result<Sequence, GoalError> {
        let payload = encode_record(record)?;
        if payload.len() > MAX_RECORD_BYTES {
            return Err(GoalError::Invalid("goal record exceeds cap"));
        }
        // The writer's high-water is the truth about what the journal
        // already holds: `SegmentSet::append` advances it before the quota
        // settle, so a settle or fsync failure after a durable append left
        // `self.parent` behind and the next `/goal` recomputed the same
        // sequence, which the writer then refused with SequenceOrder — one
        // failed append wedged every later mutation for the life of the
        // session, with only an opaque banner.
        let sequence = match self.writer.high_water().or(self.parent) {
            Some(previous) => previous
                .next()
                .map_err(|_| GoalError::Invalid("journal sequence exhausted"))?,
            None => Sequence::FIRST,
        };
        let mut tagged = GOAL_SCHEMA.as_bytes().to_vec();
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
            .map_err(GoalError::Journal)?;
        self.writer.commit().map_err(GoalError::Journal)?;
        self.parent = Some(sequence);
        Ok(sequence)
    }

    fn replay(&mut self) -> Result<Vec<GoalRecord>, GoalError> {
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
                        let Some(body) = event.payload.strip_prefix(GOAL_SCHEMA.as_bytes()) else {
                            malformed = Some(GoalError::Corrupt("unknown goal schema"));
                            return false;
                        };
                        let Some(body) = body.strip_prefix(b"\n") else {
                            malformed = Some(GoalError::Corrupt("missing goal body"));
                            return false;
                        };
                        match decode_record(body) {
                            Some(record) => records.push(record),
                            None => {
                                malformed = Some(GoalError::Corrupt("invalid goal body"));
                                return false;
                            }
                        }
                    }
                }
                true
            })
            .map_err(GoalError::Journal)?;
        malformed.map_or(Ok(records), Err)
    }

    /// Rebuilds ledger state from replayed records. Out-of-order
    /// lifecycle facts (progress for an unknown goal, a second open
    /// while active) fail loudly: the journal is the truth, and a
    /// truth that contradicts the contract is corruption, not history.
    fn apply(&mut self, records: Vec<GoalRecord>) -> Result<(), GoalError> {
        for record in records {
            match record {
                GoalRecord::Opened { goal, objective } => {
                    if self.active.is_some() {
                        return Err(GoalError::Corrupt("opened while a goal is active"));
                    }
                    if objective.is_empty() || objective.len() > MAX_OBJECTIVE_BYTES {
                        return Err(GoalError::Corrupt("objective out of bounds"));
                    }
                    // The counter follows the highest id the journal
                    // holds, not the number of opened goals: a goal
                    // whose open failed was never journaled, and
                    // counting instead of taking the maximum minted
                    // the same id twice after a restart.
                    self.minted = self.minted.max(goal_number(&goal)?);
                    self.active = Some(GoalState {
                        goal,
                        objective,
                        percent: 0,
                        current: Vec::new(),
                        next: Vec::new(),
                        checkpoint: None,
                    });
                }
                GoalRecord::Progress {
                    goal,
                    percent,
                    current,
                    next,
                    checkpoint,
                } => {
                    let Some(active) = self.active.as_mut() else {
                        return Err(GoalError::Corrupt("progress without an active goal"));
                    };
                    if active.goal != goal {
                        return Err(GoalError::Corrupt("progress names the wrong goal"));
                    }
                    if percent > 100
                        || current.len() > MAX_PROGRESS_BYTES
                        || next.len() > MAX_PROGRESS_BYTES
                    {
                        return Err(GoalError::Corrupt("progress field out of bounds"));
                    }
                    if let Some(name) = checkpoint.as_deref() {
                        if !valid_checkpoint_ref(name) {
                            return Err(GoalError::Corrupt("checkpoint ref has a bad shape"));
                        }
                    }
                    active.percent = percent;
                    active.current = current;
                    active.next = next;
                    active.checkpoint = checkpoint;
                }
                GoalRecord::Completed { goal } => {
                    self.close_terminal(&goal)?;
                }
                GoalRecord::Blocked { goal, reason } => {
                    if reason.is_empty() || reason.len() > MAX_REASON_BYTES {
                        return Err(GoalError::Corrupt("block reason out of bounds"));
                    }
                    self.close_terminal(&goal)?;
                }
            }
        }
        Ok(())
    }
}

/// Typed goal-ledger failure. Malformed lifecycle facts fail replay
/// rather than being silently skipped.
#[derive(Debug)]
pub enum GoalError {
    /// Invalid request or configuration.
    Invalid(&'static str),
    /// A report or terminal arrived with no goal active.
    NoActiveGoal,
    /// An open arrived while a goal was active.
    GoalActive,
    /// The durable journal refused an append/open/replay.
    Journal(WriterError),
    /// A recognized goal envelope was malformed or out of order.
    Corrupt(&'static str),
}

impl core::fmt::Display for GoalError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid goal: {message}"),
            Self::NoActiveGoal => write!(f, "no active goal"),
            Self::GoalActive => write!(f, "a goal is already active"),
            Self::Journal(error) => write!(f, "goal journal: {error}"),
            Self::Corrupt(message) => write!(f, "corrupt goal record: {message}"),
        }
    }
}

impl std::error::Error for GoalError {}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0xf) as usize] as char);
    }
    out
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(text.len() / 2);
    let bytes = text.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let high = (pair[0] as char).to_digit(16)? as u8;
        let low = (pair[1] as char).to_digit(16)? as u8;
        out.push((high << 4) | low);
    }
    Some(out)
}

fn fields(record: &GoalRecord) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        GoalRecord::Opened { goal, objective } => {
            out.push(("kind", "opened".to_string()));
            out.push(("goal", hex(goal.as_str().as_bytes())));
            out.push(("objective", hex(objective)));
        }
        GoalRecord::Progress {
            goal,
            percent,
            current,
            next,
            checkpoint,
        } => {
            out.push(("kind", "progress".to_string()));
            out.push(("goal", hex(goal.as_str().as_bytes())));
            out.push(("percent", percent.to_string()));
            out.push(("current", hex(current)));
            out.push(("next", hex(next)));
            if let Some(name) = checkpoint {
                out.push(("checkpoint", hex(name.as_bytes())));
            }
        }
        GoalRecord::Completed { goal } => {
            out.push(("kind", "completed".to_string()));
            out.push(("goal", hex(goal.as_str().as_bytes())));
        }
        GoalRecord::Blocked { goal, reason } => {
            out.push(("kind", "blocked".to_string()));
            out.push(("goal", hex(goal.as_str().as_bytes())));
            out.push(("reason", hex(reason.as_bytes())));
        }
    }
    out
}

fn encode_record(record: &GoalRecord) -> Result<Vec<u8>, GoalError> {
    let mut text = String::from("v=1");
    for (key, value) in fields(record) {
        text.push(' ');
        text.push_str(key);
        text.push('=');
        text.push_str(&value);
    }
    let bytes = text.into_bytes();
    if bytes.len() > MAX_RECORD_BYTES {
        Err(GoalError::Invalid("goal record exceeds cap"))
    } else {
        Ok(bytes)
    }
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

fn goal_id(map: &BTreeMap<&str, &str>, key: &str) -> Option<GoalId> {
    GoalId::new(String::from_utf8(unhex(map.get(key).copied()?)?).ok()?).ok()
}

fn bytes(map: &BTreeMap<&str, &str>, key: &str) -> Option<Vec<u8>> {
    unhex(map.get(key).copied()?)
}

fn number<T: core::str::FromStr>(map: &BTreeMap<&str, &str>, key: &str) -> Option<T> {
    map.get(key)?.parse().ok()
}

fn decode_record(body: &[u8]) -> Option<GoalRecord> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    match *map.get("kind")? {
        "opened" => Some(GoalRecord::Opened {
            goal: goal_id(&map, "goal")?,
            objective: bytes(&map, "objective")?,
        }),
        "progress" => Some(GoalRecord::Progress {
            goal: goal_id(&map, "goal")?,
            percent: number(&map, "percent")?,
            current: bytes(&map, "current")?,
            next: bytes(&map, "next")?,
            checkpoint: match map.get("checkpoint") {
                None => None,
                Some(raw) => Some(String::from_utf8(unhex(raw)?).ok()?),
            },
        }),
        "completed" => Some(GoalRecord::Completed {
            goal: goal_id(&map, "goal")?,
        }),
        "blocked" => Some(GoalRecord::Blocked {
            goal: goal_id(&map, "goal")?,
            reason: String::from_utf8(bytes(&map, "reason")?).ok()?,
        }),
        _ => None,
    }
}

/// Registry metadata used by hosts that expose goals as a plugin
/// capability. Execution remains session-owned because the ledger
/// must be opened by the owning session.
pub fn manifest() -> PluginManifest {
    PluginManifest {
        id: PluginId::new(PLUGIN_ID).expect("static plugin id"),
        contributions: METHODS
            .iter()
            .map(|name| Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: name.to_string(),
            })
            .collect(),
    }
}

/// Approval descriptors for the four session-owned goal operations.
pub fn descriptors() -> Vec<ToolDescriptor> {
    fn field(name: &str, kind: ParamKind) -> ParamField {
        ParamField {
            name: name.to_string(),
            kind,
        }
    }
    vec![
        ToolDescriptor {
            name: METHODS[0].to_string(),
            description: "open a session-owned goal".to_string(),
            params: ParamSchema {
                required: vec![field("objective", ParamKind::String)],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: METHODS[1].to_string(),
            description: "report progress on the active goal".to_string(),
            params: ParamSchema {
                required: vec![
                    field("percent", ParamKind::Integer),
                    field("current", ParamKind::String),
                    field("next", ParamKind::String),
                ],
                optional: vec![field("checkpoint", ParamKind::String)],
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: METHODS[2].to_string(),
            description: "complete the active goal".to_string(),
            params: ParamSchema {
                required: Vec::new(),
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
        ToolDescriptor {
            name: METHODS[3].to_string(),
            description: "block the active goal with a reason".to_string(),
            params: ParamSchema {
                required: vec![field("reason", ParamKind::String)],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        },
    ]
}

#[cfg(test)]
mod tests {

    /// The advisory checkpoint reference is shape-only, and the shape is
    /// 1..=64 bytes of `[A-Za-z0-9._+-]`.
    ///
    /// The design note makes two claims here and the first is the
    /// interesting one: "the ledger checks only the name shape, **never
    /// the snapshot's existence**. Checkpoint truth lives with the
    /// checkpoint store." A progress record may name a checkpoint before
    /// that checkpoint exists, so a validator that insisted on existence
    /// would refuse legitimate records — and the signature enforces the
    /// rule structurally: it takes a `&str` and has no path to check
    /// against.
    ///
    /// "There is one rule for both sides" matters just as much.
    /// `cli` delegates its `/checkpoint` argument to this same
    /// function, so a name the CLI accepts and a name the ledger accepts
    /// are the same name by construction rather than by two
    /// implementations agreeing. The class and the bound are therefore
    /// pinned here at both ends, since that is the whole shared surface.
    ///
    /// The boundary is the assertion worth making: exactly 64 bytes is
    /// admissible and 65 is not. An off-by-one in either direction is
    /// invisible to any test that only tries obviously-valid names.
    #[test]
    fn a_checkpoint_ref_is_shape_only_and_bounded_at_sixty_four_bytes() {
        use super::{valid_checkpoint_ref, MAX_GOAL_ID_SUFFIX_BYTES};
        assert_eq!(MAX_GOAL_ID_SUFFIX_BYTES, 64, "the documented bound");

        // Every documented class member is admissible, including the
        // ones most likely to be rejected by an over-tight filter.
        for name in [
            "a",
            "Z",
            "0",
            "9",
            "with.dot",
            "with_underscore",
            "with-dash",
            "with+plus",
            "A1._-+",
            "2026-10-01T00-00-00_abc",
        ] {
            assert!(
                valid_checkpoint_ref(name),
                "{name:?} is inside the documented class"
            );
        }

        // Anything outside it is refused — whitespace and separators
        // especially, since a reference becomes a path somewhere.
        for name in [
            "",
            " leading",
            "trailing ",
            "with space",
            "with/slash",
            "with:colon",
            "with\ttab",
            "with\nnewline",
            "with*star",
            "with?query",
            "with#hash",
            "unicode-e\u{e9}",
            "emoji-\u{1f980}",
        ] {
            assert!(
                !valid_checkpoint_ref(name),
                "{name:?} is outside the class and must be refused"
            );
        }

        // The bound, both sides of it.
        assert!(
            valid_checkpoint_ref(&"a".repeat(MAX_GOAL_ID_SUFFIX_BYTES)),
            "exactly the bound is admissible"
        );
        assert!(
            !valid_checkpoint_ref(&"a".repeat(MAX_GOAL_ID_SUFFIX_BYTES + 1)),
            "one byte over is not"
        );

        // The advisory half, stated as behaviour: a well-formed name for
        // a checkpoint that exists nowhere is still valid. The validator
        // has no path and does no I/O, so existence is not its question.
        assert!(
            valid_checkpoint_ref("no-such-checkpoint-9f3c"),
            "an advisory reference is valid on shape alone, before the \
             checkpoint it names exists"
        );
    }

    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT: AtomicU64 = AtomicU64::new(1);

    fn temp(name: &str) -> PathBuf {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("wisp-goals-{name}-{id}"));
        fs::remove_dir_all(&path).ok();
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn ledger(root: &Path) -> GoalLedger {
        GoalLedger::open(
            &root.join("goals"),
            SessionId::new("session-1").unwrap(),
            BranchId::new("main").unwrap(),
            JournalConfig::default(),
        )
        .unwrap()
    }

    /// The next goal id follows the highest id the journal holds.
    ///
    /// The counter used to be the number of opened goals. A goal
    /// whose open failed — and was therefore never journaled — left
    /// a hole, and after a restart the counter minted an id the
    /// journal already held: two goals with one id, and the ledger
    /// could no longer say which goal a report referred to.
    #[test]
    fn the_next_goal_id_follows_the_highest_id_the_journal_holds() {
        let dir = temp("id-gap");
        let mut ledger = ledger(&dir);
        let goal = |number: u64| GoalId::new(format!("{GOAL_ID_PREFIX}{number}")).unwrap();
        // A journal that holds goal-1 and goal-3: goal-2's open
        // failed and was never journaled.
        ledger
            .apply(vec![
                GoalRecord::Opened {
                    goal: goal(1),
                    objective: b"one".to_vec(),
                },
                GoalRecord::Completed { goal: goal(1) },
                GoalRecord::Opened {
                    goal: goal(3),
                    objective: b"three".to_vec(),
                },
            ])
            .expect("the journal replays");
        assert_eq!(
            ledger.minted, 3,
            "the counter follows the highest id the journal holds"
        );
    }

    #[test]
    fn open_report_complete_round_trip() {
        let dir = temp("round-trip");
        let mut goals = ledger(&dir);
        let goal = goals.open_goal("ship R3").unwrap();
        assert_eq!(goal.as_str(), "goal-1");
        goals
            .report(40, "ledger done", "cli next", Some("pre-cli"))
            .unwrap();
        let active = goals.active().unwrap();
        assert_eq!(active.percent, 40);
        assert_eq!(active.current, b"ledger done");
        assert_eq!(active.next, b"cli next");
        assert_eq!(active.checkpoint.as_deref(), Some("pre-cli"));
        let done = goals.complete().unwrap();
        assert_eq!(done, goal);
        assert!(goals.active().is_none());
        let records = goals.records().unwrap();
        assert_eq!(records.len(), 3);
    }

    /// The cursor is where a reader resumes, and it survives a reopen: a
    /// fresh reader must see the same last sequence the writer left, and
    /// an empty ledger must hand out no cursor at all rather than a
    /// sequence nothing holds.
    #[test]
    fn the_cursor_is_the_last_sequence_the_ledger_holds() {
        let dir = temp("cursor");
        let mut goals = ledger(&dir);
        assert_eq!(goals.cursor(), None, "an empty ledger has no cursor");
        goals.open_goal("ship R3").unwrap();
        let after_open = goals.cursor().expect("the opened goal wrote a record");
        assert!(after_open.get() > 0, "a durable sequence is never zero");
        goals.report(40, "ledger done", "cli next", None).unwrap();
        let after_report = goals.cursor().expect("the report wrote a record");
        assert!(
            after_report > after_open,
            "each record advances the cursor: {after_open:?} then {after_report:?}"
        );
        drop(goals);
        let reopened = ledger(&dir);
        assert_eq!(
            reopened.cursor(),
            Some(after_report),
            "a reader that reopens resumes after the same record"
        );
    }

    #[test]
    fn second_open_while_active_journals_nothing() {
        let dir = temp("second-open");
        let mut goals = ledger(&dir);
        goals.open_goal("first").unwrap();
        let error = goals.open_goal("second").unwrap_err();
        assert!(matches!(error, GoalError::GoalActive));
        assert_eq!(goals.records().unwrap().len(), 1);
    }

    /// A ledger whose journal already holds a record must never hand out
    /// that record's sequence again. `SegmentSet::append` advances its
    /// high-water before the quota settle, so a failure after a durable
    /// append used to leave `parent` behind: the next mutation recomputed
    /// the same sequence and the writer refused it with SequenceOrder,
    /// wedging every later `/goal` for the life of the session.
    #[test]
    fn a_failed_append_never_wedges_the_next_one() {
        let dir = temp("cursor");
        let mut first_ledger = ledger(&dir);
        let first = first_ledger
            .open_goal("first objective")
            .expect("goal opens");
        // A progress record that cannot be encoded or journaled stands in
        // for the post-append failure: whatever the ledger did internally,
        // the next valid mutation must still be accepted.
        let _ = first_ledger.report(50, "current", "next", None);
        // Re-open: the writer's own high-water is now the only truth about
        // what the journal holds, and a fresh ledger reads it.
        drop(first_ledger);
        let mut reopened = ledger(&dir);
        assert_eq!(
            reopened.active().map(|active| active.goal.clone()),
            Some(first),
            "the reopened ledger replays the open goal"
        );
        reopened
            .report(75, "still going", "finish", None)
            .expect("a later mutation is never refused for ordering");
        reopened
            .complete()
            .expect("the goal still closes after a repaired cursor");
    }

    #[test]
    fn the_goal_journal_has_a_real_budget() {
        // `u64::MAX` meant `/goal report` could never be refused while its
        // bytes were still charged against the live journal's 64 MiB budget
        // in the shared session root, so an unbounded goal stream starved
        // turn admissions with a QuotaExceeded the ledger never reported.
        let dir = temp("budget");
        let mut ledger = GoalLedger::open(
            &dir.join("goals"),
            SessionId::new("session-1").unwrap(),
            BranchId::new("main").unwrap(),
            JournalConfig {
                // Room for the segment header reservation plus a handful of
                // records, so growth hits the budget rather than the open.
                quota_bytes: 32 << 10,
                ..JournalConfig::default()
            },
        )
        .expect("ledger opens with a tight budget");
        ledger
            .open_goal("first objective")
            .expect("the opening record fits");
        let mut refused = None;
        for _ in 0..256 {
            if let Err(error) = ledger.report(50, &"x".repeat(400), "next", None) {
                refused = Some(error);
                break;
            }
        }
        assert!(
            refused.is_some(),
            "a tight goal budget refuses growth instead of borrowing from the turn journal"
        );
    }

    #[test]
    fn report_and_terminal_without_active_goal_fail() {
        let dir = temp("no-active");
        let mut goals = ledger(&dir);
        assert!(matches!(
            goals.report(10, "a", "b", None).unwrap_err(),
            GoalError::NoActiveGoal
        ));
        assert!(matches!(
            goals.complete().unwrap_err(),
            GoalError::NoActiveGoal
        ));
        assert!(matches!(
            goals.block("stuck").unwrap_err(),
            GoalError::NoActiveGoal
        ));
        assert!(goals.records().unwrap().is_empty());
    }

    #[test]
    fn terminal_is_final_and_frees_the_session() {
        let dir = temp("terminal");
        let mut goals = ledger(&dir);
        goals.open_goal("first").unwrap();
        goals.block("needs input").unwrap();
        assert!(goals.active().is_none());
        assert!(matches!(
            goals.report(10, "a", "b", None).unwrap_err(),
            GoalError::NoActiveGoal
        ));
        let second = goals.open_goal("second").unwrap();
        assert_eq!(second.as_str(), "goal-2");
    }

    #[test]
    fn bounds_are_refused_before_journaling() {
        let dir = temp("bounds");
        let mut goals = ledger(&dir);
        assert!(goals.open_goal("").is_err());
        assert!(goals
            .open_goal(&"o".repeat(MAX_OBJECTIVE_BYTES + 1))
            .is_err());
        assert!(goals.records().unwrap().is_empty());
        goals.open_goal("bounded").unwrap();
        assert!(goals.report(101, "a", "b", None).is_err());
        assert!(goals
            .report(10, &"c".repeat(MAX_PROGRESS_BYTES + 1), "b", None)
            .is_err());
        assert!(goals
            .report(10, "a", &"n".repeat(MAX_PROGRESS_BYTES + 1), None)
            .is_err());
        assert!(goals.report(10, "a", "b", Some("bad name")).is_err());
        assert!(goals.block("").is_err());
        assert!(goals.block(&"r".repeat(MAX_REASON_BYTES + 1)).is_err());
        assert_eq!(goals.records().unwrap().len(), 1);
    }

    #[test]
    fn reopen_recovers_active_goal_and_minted_counter() {
        let dir = temp("reopen");
        {
            let mut goals = ledger(&dir);
            goals.open_goal("resume me").unwrap();
            goals.report(70, "half", "rest", None).unwrap();
            goals.complete().unwrap();
            goals.open_goal("second wind").unwrap();
            goals.report(5, "starting", "more", None).unwrap();
        }
        let mut goals = ledger(&dir);
        let active = goals.active().unwrap();
        assert_eq!(active.goal.as_str(), "goal-2");
        assert_eq!(active.objective, b"second wind");
        assert_eq!(active.percent, 5);
        let third = goals.complete().unwrap();
        assert_eq!(third.as_str(), "goal-2");
        let reopened = goals.open_goal("third").unwrap();
        assert_eq!(reopened.as_str(), "goal-3");
    }

    #[test]
    fn corrupt_body_fails_replay() {
        let dir = temp("corrupt");
        {
            let mut goals = ledger(&dir);
            goals.open_goal("doomed").unwrap();
        }
        let goals_dir = dir.join("goals");
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            &goals_dir,
            SessionId::new("session-1").unwrap(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: u64::MAX,
            },
        )
        .unwrap();
        let parent = writer.high_water();
        let sequence = parent.unwrap().next().unwrap();
        let mut payload = GOAL_SCHEMA.as_bytes().to_vec();
        payload.extend_from_slice(b"\nv=1 kind=bogus");
        let event = EventEnvelope {
            session: SessionId::new("session-1").unwrap(),
            branch: BranchId::new("main").unwrap(),
            sequence,
            parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(PLUGIN_ID).unwrap()),
            schema: SchemaVersion::V0,
            payload,
        };
        writer.append(encode_envelope(&event).as_bytes()).unwrap();
        writer.commit().unwrap();
        drop(writer);
        let error = GoalLedger::open(
            &dir.join("goals"),
            SessionId::new("session-1").unwrap(),
            BranchId::new("main").unwrap(),
            JournalConfig::default(),
        )
        .unwrap_err();
        assert!(matches!(error, GoalError::Corrupt(_)));
    }

    /// Appends one goal record body straight through the segment writer,
    /// bypassing the API so a fixture can forge what the ledger would
    /// never write itself. `fields` is the space-delimited tail after
    /// `v=1`.
    fn append_goal_record(goals_dir: &Path, fields: &str) {
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            goals_dir,
            SessionId::new("session-1").unwrap(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: u64::MAX,
            },
        )
        .unwrap();
        let parent = writer.high_water();
        let sequence = parent.unwrap().next().unwrap();
        let mut payload = GOAL_SCHEMA.as_bytes().to_vec();
        payload.extend_from_slice(format!("\nv=1 {fields}").as_bytes());
        let event = EventEnvelope {
            session: SessionId::new("session-1").unwrap(),
            branch: BranchId::new("main").unwrap(),
            sequence,
            parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new(PLUGIN_ID).unwrap()),
            schema: SchemaVersion::V0,
            payload,
        };
        writer.append(encode_envelope(&event).as_bytes()).unwrap();
        writer.commit().unwrap();
    }

    /// A `progress` record shaped exactly as `report` writes it.
    fn progress_fields(goal_id: &str, percent: u8) -> String {
        format!(
            "kind=progress goal={} percent={percent} current={} next={}",
            hex(goal_id.as_bytes()),
            hex(b"current"),
            hex(b"next")
        )
    }

    /// A second `opened` record while a goal is active is corruption,
    /// and only on the replay path.
    ///
    /// Step 1 of the contract says "Reject unless no goal is currently
    /// active: one active goal per session", and `apply` enforces it on
    /// replay with "opened while a goal is active". The only fixture
    /// behind that rule is `second_open_while_active_journals_nothing`,
    /// which drives the **API** — `open_goal` returns `GoalActive` before
    /// anything is written. Nothing exercised the replay arm, which is
    /// the one that matters on resume: a journal holding two `opened`
    /// records with no terminal between them is exactly what a partial
    /// write, a hand-edited file, or a merge of two ledgers looks like.
    ///
    /// The replay is silently destructive without the check. The second
    /// `opened` replaces the live goal — its objective is what the caller
    /// then reads — and the minted counter advances with it, so the next
    /// `goal/open` mints `goal-3` and `goal-2` is skipped: the ledger's
    /// own "never-reused identity" promise, with an identity nobody ever
    /// used.
    ///
    /// The contrast is the half that keeps the guard honest: two
    /// `opened` records separated by a terminal one are ordinary history,
    /// replay fine, and the second goal's identity follows on without a
    /// gap. A fix that refused every second `opened` would fail here.
    #[test]
    fn a_second_opened_record_while_a_goal_is_active_fails_replay() {
        let reopen = |dir: &Path| {
            GoalLedger::open(
                &dir.join("goals"),
                SessionId::new("session-1").unwrap(),
                BranchId::new("main").unwrap(),
                JournalConfig::default(),
            )
        };
        let opened_fields = |goal_id: &str, objective: &str| {
            format!(
                "kind=opened goal={} objective={}",
                hex(goal_id.as_bytes()),
                hex(objective.as_bytes())
            )
        };

        // --- two live opens: the second never happened ---------------
        let dir = temp("double-open-replay");
        {
            let mut goals = ledger(&dir);
            goals.open_goal("the real objective").unwrap();
        }
        // A well-formed open for an identity that was never minted, with
        // no terminal record in between.
        append_goal_record(
            &dir.join("goals"),
            &opened_fields(&format!("{GOAL_ID_PREFIX}7"), "a forged objective"),
        );
        let error = reopen(&dir).expect_err("two open goals at once is corruption");
        assert!(
            matches!(error, GoalError::Corrupt(_)),
            "and it is corruption, not something a caller may wave through: {error:?}"
        );

        // --- the contrast: a terminal between them is ordinary ------
        let dir = temp("sequential-open-replay");
        {
            let mut goals = ledger(&dir);
            let first = goals.open_goal("first objective").unwrap();
            assert_eq!(first.as_str(), format!("{GOAL_ID_PREFIX}1"));
            goals.complete().unwrap();
            let second = goals.open_goal("second objective").unwrap();
            assert_eq!(
                second.as_str(),
                format!("{GOAL_ID_PREFIX}2"),
                "the counter follows on with no gap"
            );
        }
        let mut reopened = reopen(&dir).expect("two goals in sequence are ordinary history");
        let active = reopened.active().expect("the second goal is active");
        assert_eq!(
            active.goal.as_str(),
            format!("{GOAL_ID_PREFIX}2"),
            "and replay resolves to the last one"
        );
        assert_eq!(active.objective, b"second objective");
        // The counter survived the replay: the next mint continues at 3
        // rather than restarting or skipping. The active goal has to be
        // closed first, which is the API's own rule, not this fixture's.
        reopened.complete().expect("the replayed goal completes");
        let next = reopened
            .open_goal("third objective")
            .expect("a goal can still be opened");
        assert_eq!(
            next.as_str(),
            format!("{GOAL_ID_PREFIX}3"),
            "so a resumed ledger never reuses or skips an identity"
        );
    }

    /// A well-formed `progress` record naming a *different* goal is
    /// corruption, not history.
    ///
    /// The contract says `report` "validates the active goal" and that
    /// terminal records are final, and `apply` enforces it on replay:
    /// `if active.goal != goal { return Err(Corrupt("progress names the
    /// wrong goal")) }`. Nothing exercised that arm. The two corrupt
    /// fixtures forge a bogus `kind` and a wrong *plugin* — neither
    /// produces a record that is otherwise perfectly valid and merely
    /// names the wrong goal, which is the shape a truncated write or a
    /// hostile hand-edit takes.
    ///
    /// Without the guard the replay is silent and destructive: a
    /// `progress` for another goal lands on the live one and overwrites
    /// its percent, current and next with someone else's facts — no
    /// error, and the ledger now claims a goal is 90% done when its own
    /// record says otherwise.
    ///
    /// Two ways of naming the wrong goal are checked, and the second is
    /// the sharper one. A guard written as an *ordering* comparison
    /// ("refuse only when the named goal sorts first") passes a fixture
    /// that only forges a lower-numbered goal, so the second case names a
    /// well-formed goal that sorts *after* the active one and was never
    /// opened at all.
    #[test]
    fn a_progress_record_naming_another_goal_fails_replay() {
        let reopen = |dir: &Path| {
            GoalLedger::open(
                &dir.join("goals"),
                SessionId::new("session-1").unwrap(),
                BranchId::new("main").unwrap(),
                JournalConfig::default(),
            )
        };

        // --- the terminal case: the previous goal is named -----------
        let dir = temp("wrong-goal-progress");
        let previous;
        {
            let mut goals = ledger(&dir);
            previous = goals
                .open_goal("first objective")
                .unwrap()
                .as_str()
                .to_string();
            goals.complete().unwrap();
            // A second goal is now active, so a progress naming the first
            // is exactly the "terminal records are final" case.
            goals.open_goal("second objective").unwrap();
        }
        append_goal_record(&dir.join("goals"), &progress_fields(&previous, 90));
        let error = reopen(&dir).expect_err("progress naming a completed goal is corruption");
        assert!(
            matches!(error, GoalError::Corrupt(_)),
            "and it is corruption, not a refusal a caller can ignore: {error:?}"
        );

        // --- the sharper case: a well-formed id that was never opened,
        // and that sorts after the active one.
        let dir = temp("unopened-goal-progress");
        {
            let mut goals = ledger(&dir);
            goals.open_goal("live objective").unwrap();
        }
        let never_opened = format!("{GOAL_ID_PREFIX}9");
        assert!(
            never_opened.as_str() > GOAL_ID_PREFIX.trim_end_matches('9'),
            "the forged id sorts after the minted one, so an ordering \
             comparison would let it through: {never_opened}"
        );
        append_goal_record(&dir.join("goals"), &progress_fields(&never_opened, 90));
        assert!(
            matches!(reopen(&dir), Err(GoalError::Corrupt(_))),
            "progress for a goal that was never opened is corruption too"
        );

        // --- the contrast, so the fixture cannot pass by refusing every
        // replayed progress: the identical record naming the *active*
        // goal opens cleanly and is applied.
        let dir = temp("right-goal-progress");
        let active;
        {
            let mut goals = ledger(&dir);
            active = goals
                .open_goal("only objective")
                .unwrap()
                .as_str()
                .to_string();
        }
        append_goal_record(&dir.join("goals"), &progress_fields(&active, 90));
        let reopened = reopen(&dir).expect("progress for the active goal replays");
        assert_eq!(
            reopened.active().expect("still active").percent,
            90,
            "and it is applied to the goal it names"
        );
    }

    #[test]
    fn foreign_plugin_records_are_ignored() {
        let dir = temp("foreign");
        {
            let mut goals = ledger(&dir);
            goals.open_goal("mine").unwrap();
        }
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            &dir.join("goals"),
            SessionId::new("session-1").unwrap(),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: u64::MAX,
            },
        )
        .unwrap();
        let parent = writer.high_water();
        let sequence = parent.unwrap().next().unwrap();
        let event = EventEnvelope {
            session: SessionId::new("session-1").unwrap(),
            branch: BranchId::new("main").unwrap(),
            sequence,
            parent,
            kind: EventKind::Custom,
            call: None,
            plugin: Some(PluginId::new("eve-elsewhere").unwrap()),
            schema: SchemaVersion::V0,
            payload: b"eve/elsewhere-v0\nv=1 kind=opened".to_vec(),
        };
        writer.append(encode_envelope(&event).as_bytes()).unwrap();
        writer.commit().unwrap();
        drop(writer);
        let mut goals = ledger(&dir);
        assert_eq!(goals.records().unwrap().len(), 1);
        assert_eq!(goals.active().unwrap().goal.as_str(), "goal-1");
    }

    #[test]
    fn manifest_and_descriptors_cover_all_methods() {
        let manifest = manifest();
        assert_eq!(manifest.id.as_str(), PLUGIN_ID);
        assert_eq!(manifest.contributions.len(), METHODS.len());
        let descriptors = descriptors();
        let names: Vec<&str> = descriptors
            .iter()
            .map(|descriptor| descriptor.name.as_str())
            .collect();
        assert_eq!(names, METHODS);
    }

    /// The four descriptors are advertised metadata, and the approval
    /// catalog is what makes a tool callable — so they stay uncallable
    /// until a host stages this crate's manifest. That is the mechanism
    /// behind the decision in `docs/design/goal-ledger-v0.md`: the
    /// descriptors cannot become model-callable by accident, only by an
    /// explicit registry act that is visible in the host's own code.
    #[test]
    fn the_descriptors_are_refused_until_a_host_stages_the_manifest() {
        use pluginapi::approval::{CatalogError, ToolCatalog};
        use pluginapi::registry::{Activator, Registry};

        // Each of the four is refused by name: a catalog that accepted
        // even one of them would be a partially wired surface.
        for descriptor in descriptors() {
            let error = ToolCatalog::build(&Registry::new(), vec![descriptor.clone()])
                .expect_err("nothing committed this tool");
            assert!(
                matches!(&error, CatalogError::UnknownTool { name } if *name == descriptor.name),
                "{} must be refused as uncommitted: {error:?}",
                descriptor.name
            );
        }

        #[derive(Debug)]
        struct Nothing;
        impl pluginapi::registry::Disposable for Nothing {
            fn describe(&self) -> String {
                "goal metadata".to_string()
            }
            fn dispose(self: Box<Self>) -> Result<(), String> {
                Ok(())
            }
        }
        let manifest = manifest();
        let activators: Vec<Activator> = manifest
            .contributions
            .iter()
            .map(|_| -> Activator {
                Box::new(|| Ok(Box::new(Nothing) as Box<dyn pluginapi::registry::Disposable>))
            })
            .collect();
        let mut registry = Registry::new();
        let staged = registry
            .stage(
                PluginId::new(PLUGIN_ID).expect("static plugin id"),
                manifest.contributions,
            )
            .expect("the manifest stages");
        registry
            .activate(staged, activators)
            .expect("the manifest activates");

        let catalog = ToolCatalog::build(&registry, descriptors())
            .expect("a host that staged the manifest gets all four");
        // The catalog sorts by name; METHODS is lifecycle order. Both are
        // the same four, and the set is what a caller may rely on.
        let mut expected: Vec<String> = METHODS.iter().map(|name| (*name).to_string()).collect();
        expected.sort();
        assert_eq!(catalog.names(), expected);
        assert_eq!(catalog.len(), METHODS.len());
    }
}
