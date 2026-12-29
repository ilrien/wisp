//! Dynamic creator-owned schedules (`docs/design/dynamic-schedules-v0.md`):
//! the durable `eve/schedule-dynamic-v0` journal, validation and bounds,
//! the `ScheduleProvider` seam, and the `CreatorAccess` check seam.
//!
//! A dynamic schedule is a project-owned runtime declaration stored under
//! `<project>/.wisp-chat/schedules/dynamic/`. Writers hold the segment
//! lock only for one mutate-and-append operation; reads replay the journal
//! lock-free and never create it. Fire facts stay in the existing
//! `eve/schedule-fire-v0` journal and share the runner's defer-once
//! semantics (`schedules-v0.md`).

use crate::cron::Cron;
use crate::journal::FireOutcome;
use crate::payload;
use crate::runner::{parse_minute, UtcMinute};
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::{WriteMode, WriterError};
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Custom-envelope schema for every dynamic schedule fact.
pub const DYNAMIC_SCHEMA: &str = "eve/schedule-dynamic-v0";
/// Provenance stamped on dynamic schedule envelopes.
pub const DYNAMIC_PLUGIN_ID: &str = "schedules";
/// Directory name under `.wisp-chat/schedules/` holding the dynamic store.
pub const DYNAMIC_DIR_NAME: &str = "dynamic";
/// Fixed journal session id for the dynamic store.
pub const DYNAMIC_SESSION_ID: &str = "dynamic";
/// Fixed journal branch id for the dynamic store.
pub const DYNAMIC_BRANCH_ID: &str = "b";

/// Maximum live dynamic schedules per project (active + disabled).
pub const MAX_DYNAMIC_SCHEDULES: usize = 64;
/// Maximum schedule name length in bytes.
pub const MAX_NAME_BYTES: usize = 64;
/// Maximum creator identity length in bytes.
pub const MAX_CREATOR_BYTES: usize = 128;
/// Maximum stored payload length in bytes (JSON text).
pub const MAX_PAYLOAD_BYTES: usize = 8192;
/// Maximum `task` field length in bytes.
pub const MAX_TASK_BYTES: usize = 4096;
/// Maximum optional `context` field length in bytes.
pub const MAX_CONTEXT_BYTES: usize = 2048;
/// Bound for a trust-check reason in the journal.
pub const MAX_TRUST_REASON_BYTES: usize = 512;
/// The single-operator wisp creator identity recorded on every schedule.
pub const CREATOR_PROJECT_OWNER: &str = "project-owner";

const MAX_RECORD_BYTES: usize = 64 * 1024;
const MAX_SEGMENT_BYTES: u64 = 1 << 20;

/// The dynamic store directory for a project root.
pub fn dynamic_dir(project_dir: &Path) -> PathBuf {
    project_dir
        .join(crate::file::SCHEDULES_DIR)
        .join(DYNAMIC_DIR_NAME)
}

/// Why a dynamic store operation refused or failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicError {
    /// A field or payload failed validation.
    Invalid(String),
    /// A valid operation was refused (duplicate, bounds, missing, terminal).
    Refused(String),
    /// The durable journal contradicts itself or cannot be decoded.
    Corrupt(String),
    /// The underlying segment store failed to open/read/write.
    Store(String),
}

impl std::fmt::Display for DynamicError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(f, "invalid dynamic schedule: {message}"),
            Self::Refused(message) => write!(f, "dynamic schedule refused: {message}"),
            Self::Corrupt(message) => write!(f, "dynamic schedule journal corrupt: {message}"),
            Self::Store(message) => write!(f, "dynamic schedule store: {message}"),
        }
    }
}

impl std::error::Error for DynamicError {}

impl From<WriterError> for DynamicError {
    fn from(error: WriterError) -> Self {
        Self::Store(error.to_string())
    }
}

/// A dynamic schedule's timing: recurring cron or one absolute UTC minute.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicTiming {
    kind: TimingKind,
    expression: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum TimingKind {
    Cron(Cron),
    Once(UtcMinute),
}

impl DynamicTiming {
    /// Parses a recurring cron expression with the schedules-v0 grammar.
    pub fn parse_cron(expression: &str) -> Result<Self, DynamicError> {
        let cron = Cron::parse(expression)
            .map_err(|error| DynamicError::Invalid(format!("invalid cron: {error}")))?;
        Ok(Self {
            kind: TimingKind::Cron(cron),
            expression: expression.to_string(),
        })
    }

    /// Parses a one-time absolute UTC minute (`YYYY-MM-DDThh:mmZ`).
    pub fn parse_once(at: &str) -> Result<Self, DynamicError> {
        let minute = parse_minute(at).ok_or_else(|| {
            DynamicError::Invalid(format!(
                "invalid at minute {at:?}; expected canonical YYYY-MM-DDThh:mmZ"
            ))
        })?;
        Ok(Self {
            kind: TimingKind::Once(minute),
            expression: at.to_string(),
        })
    }

    /// `cron` or `once`.
    pub fn kind(&self) -> &'static str {
        match self.kind {
            TimingKind::Cron(_) => "cron",
            TimingKind::Once(_) => "once",
        }
    }

    /// The exact expression text (cron or at minute).
    pub fn expression(&self) -> &str {
        &self.expression
    }

    /// Whether this timing is due at `now` (UTC minute equality).
    pub fn matches(&self, now: UtcMinute) -> bool {
        match &self.kind {
            TimingKind::Cron(cron) => cron.matches(now.minute()),
            TimingKind::Once(minute) => minute.minute() == now.minute(),
        }
    }

    /// The next display time after `now` (for `list`), or `None` when the
    /// timing cannot fire again.
    pub fn next_after(&self, now: u64) -> Option<u64> {
        match &self.kind {
            TimingKind::Cron(cron) => cron.next_after(now),
            TimingKind::Once(minute) => {
                if minute.minute() >= now {
                    Some(minute.minute())
                } else {
                    None
                }
            }
        }
    }

    /// The one-time minute, when this is a one-time timing.
    pub fn once_minute(&self) -> Option<UtcMinute> {
        match self.kind {
            TimingKind::Once(minute) => Some(minute),
            TimingKind::Cron(_) => None,
        }
    }
}

/// One dynamic schedule's lifecycle state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicState {
    /// Live: eligible to fire when enabled and due.
    Active,
    /// A one-time schedule's fire settled; never fires again.
    Terminal {
        minute: String,
        outcome: FireOutcome,
    },
}

impl DynamicState {
    /// `active` or `terminal`.
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Terminal { .. } => "terminal",
        }
    }
}

/// One reduced dynamic schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicSchedule {
    pub name: String,
    pub timing: DynamicTiming,
    pub payload: String,
    pub creator: String,
    pub enabled: bool,
    pub state: DynamicState,
}

impl DynamicSchedule {
    /// True while the schedule is active (not terminalised).
    pub fn is_active(&self) -> bool {
        self.state == DynamicState::Active
    }

    /// The next display time from the current state, if any.
    pub fn next_after(&self, now: u64) -> Option<u64> {
        if !self.is_active() || !self.enabled {
            return None;
        }
        self.timing.next_after(now)
    }
}

/// A create request for a dynamic schedule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewDynamicSchedule {
    pub name: String,
    pub timing: DynamicTiming,
    pub payload: String,
    pub creator: String,
}

impl NewDynamicSchedule {
    pub fn new(
        name: impl Into<String>,
        timing: DynamicTiming,
        payload: impl Into<String>,
        creator: impl Into<String>,
    ) -> Self {
        Self {
            name: name.into(),
            timing,
            payload: payload.into(),
            creator: creator.into(),
        }
    }
}

/// An update patch: timing, payload, or both; `updater` becomes the
/// creator when the payload is replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DynamicPatch {
    pub timing: Option<DynamicTiming>,
    pub payload: Option<String>,
    pub updater: String,
}

impl DynamicPatch {
    pub fn new(updater: impl Into<String>) -> Self {
        Self {
            timing: None,
            payload: None,
            updater: updater.into(),
        }
    }

    pub fn with_timing(mut self, timing: DynamicTiming) -> Self {
        self.timing = Some(timing);
        self
    }

    pub fn with_payload(mut self, payload: impl Into<String>) -> Self {
        self.payload = Some(payload.into());
        self
    }
}

/// One creator access check outcome recorded for a fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustCheck {
    pub name: String,
    pub minute: String,
    pub creator: String,
    pub allowed: bool,
    pub reason: String,
}

/// The access gate's verdict for one dynamic fire.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustVerdict {
    pub allowed: bool,
    pub reason: String,
}

impl TrustVerdict {
    pub fn allowed(reason: impl Into<String>) -> Self {
        Self {
            allowed: true,
            reason: reason.into(),
        }
    }

    pub fn denied(reason: impl Into<String>) -> Self {
        Self {
            allowed: false,
            reason: reason.into(),
        }
    }
}

/// The creator access check seam: resolved at each dynamic fire.
pub trait CreatorAccess {
    fn check(&self, schedule: &DynamicSchedule) -> TrustVerdict;
}

/// One durable dynamic schedule fact.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DynamicRecord {
    Created {
        name: String,
        timing: DynamicTiming,
        payload: String,
        creator: String,
    },
    Updated {
        name: String,
        timing: DynamicTiming,
        payload: String,
        creator: String,
    },
    StateChanged {
        name: String,
        enabled: bool,
    },
    Removed {
        name: String,
    },
    Terminal {
        name: String,
        minute: String,
        outcome: FireOutcome,
    },
    TrustCheck {
        name: String,
        minute: String,
        creator: String,
        allowed: bool,
        reason: String,
    },
}

/// The swappable dynamic schedule backend used by the runner and the
/// creator surface.
pub trait ScheduleProvider: core::fmt::Debug {
    fn kind(&self) -> &'static str;
    fn list(&self) -> Result<Vec<DynamicSchedule>, DynamicError>;
    fn get(&self, name: &str) -> Result<Option<DynamicSchedule>, DynamicError>;
    fn create(&mut self, request: NewDynamicSchedule) -> Result<DynamicSchedule, DynamicError>;
    fn update(&mut self, name: &str, patch: DynamicPatch) -> Result<DynamicSchedule, DynamicError>;
    fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<DynamicSchedule, DynamicError>;
    fn remove(&mut self, name: &str) -> Result<DynamicSchedule, DynamicError>;
    fn record_trust_check(&mut self, check: &TrustCheck) -> Result<(), DynamicError>;
    fn terminalise(
        &mut self,
        name: &str,
        minute: &str,
        outcome: FireOutcome,
    ) -> Result<(), DynamicError>;
}

/// Validates a dynamic schedule name.
pub fn validate_name(name: &str) -> Result<(), DynamicError> {
    if name.is_empty() || name.len() > MAX_NAME_BYTES {
        return Err(DynamicError::Invalid(format!(
            "name must be 1..={MAX_NAME_BYTES} bytes"
        )));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'_'))
    {
        return Err(DynamicError::Invalid(format!(
            "name {name:?} has a character outside [A-Za-z0-9._-]"
        )));
    }
    Ok(())
}

/// Validates a creator identity (single-operator label in v0).
pub fn validate_creator(creator: &str) -> Result<(), DynamicError> {
    if creator.trim().is_empty() || creator.len() > MAX_CREATOR_BYTES {
        return Err(DynamicError::Invalid(format!(
            "creator must be 1..={MAX_CREATOR_BYTES} bytes"
        )));
    }
    if creator.chars().any(char::is_control) {
        return Err(DynamicError::Invalid(
            "creator contains a control character".to_string(),
        ));
    }
    Ok(())
}

/// Validates payload text against `wisp-dynamic-payload-v0`.
pub fn validate_dynamic_payload(payload_text: &str) -> Result<(), DynamicError> {
    payload::validate_payload(payload_text).map_err(DynamicError::Invalid)
}

/// Lock-free replay of the dynamic journal. A missing directory is an
/// empty store and creates nothing; a malformed record is corruption.
pub fn read_dynamic_records(dir: &Path) -> Result<Vec<DynamicRecord>, DynamicError> {
    if !dir.exists() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    let mut malformed: Option<&'static str> = None;
    corelib::segments::replay_session_dir(dir, &dynamic_session_id(), |item| {
        if let ReplayItem::Record(record) = item {
            let event = record.event();
            match take_dynamic_record(event) {
                None => {}
                Some(Ok(parsed)) => records.push(parsed),
                Some(Err(reason)) => {
                    malformed = Some(reason);
                    return false;
                }
            }
        }
        true
    })?;
    if let Some(reason) = malformed {
        return Err(DynamicError::Corrupt(reason.to_string()));
    }
    Ok(records)
}

/// Reduces records into the live schedule view in durable order.
pub fn reduce_records(
    records: &[DynamicRecord],
) -> Result<BTreeMap<String, DynamicSchedule>, DynamicError> {
    let mut state: BTreeMap<String, DynamicSchedule> = BTreeMap::new();
    for record in records {
        match record {
            DynamicRecord::Created {
                name,
                timing,
                payload,
                creator,
            } => {
                if let Some(existing) = state.get(name) {
                    if existing.is_active() {
                        return Err(DynamicError::Corrupt(format!(
                            "schedule {name:?} created twice while live"
                        )));
                    }
                }
                state.insert(
                    name.clone(),
                    DynamicSchedule {
                        name: name.clone(),
                        timing: timing.clone(),
                        payload: payload.clone(),
                        creator: creator.clone(),
                        enabled: true,
                        state: DynamicState::Active,
                    },
                );
            }
            DynamicRecord::Updated {
                name,
                timing,
                payload,
                creator,
            } => {
                let Some(entry) = state.get_mut(name) else {
                    return Err(DynamicError::Corrupt(format!(
                        "update for absent schedule {name:?}"
                    )));
                };
                if !entry.is_active() {
                    return Err(DynamicError::Corrupt(format!(
                        "update for terminal schedule {name:?}"
                    )));
                }
                entry.timing = timing.clone();
                entry.payload = payload.clone();
                entry.creator = creator.clone();
            }
            DynamicRecord::StateChanged { name, enabled } => {
                let Some(entry) = state.get_mut(name) else {
                    return Err(DynamicError::Corrupt(format!(
                        "state change for absent schedule {name:?}"
                    )));
                };
                if !entry.is_active() {
                    return Err(DynamicError::Corrupt(format!(
                        "state change for terminal schedule {name:?}"
                    )));
                }
                entry.enabled = *enabled;
            }
            DynamicRecord::Removed { name } => {
                if state.remove(name).is_none() {
                    return Err(DynamicError::Corrupt(format!(
                        "remove for absent schedule {name:?}"
                    )));
                }
            }
            DynamicRecord::Terminal {
                name,
                minute,
                outcome,
            } => {
                if let Some(entry) = state.get_mut(name) {
                    if entry.is_active() {
                        entry.state = DynamicState::Terminal {
                            minute: minute.clone(),
                            outcome: *outcome,
                        };
                    }
                }
            }
            DynamicRecord::TrustCheck { .. } => {}
        }
    }
    Ok(state)
}

/// The shipped `ScheduleProvider`: journals facts under
/// `<project>/.wisp-chat/schedules/dynamic/`.
#[derive(Debug, Clone)]
pub struct JournalScheduleProvider {
    dir: PathBuf,
}

impl JournalScheduleProvider {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn for_project(project_dir: &Path) -> Self {
        Self::new(dynamic_dir(project_dir))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    fn state(&self) -> Result<BTreeMap<String, DynamicSchedule>, DynamicError> {
        let records = read_dynamic_records(&self.dir)?;
        reduce_records(&records)
    }

    fn mutate<R>(
        &self,
        op: impl FnOnce(
            &BTreeMap<String, DynamicSchedule>,
        ) -> Result<(Option<DynamicRecord>, R), DynamicError>,
    ) -> Result<R, DynamicError> {
        let mut writer = open_writer(&self.dir)?;
        let records = replay_writer(&mut writer)?;
        let state = reduce_records(&records)?;
        let (record, result) = op(&state)?;
        if let Some(record) = record {
            append_to_writer(&mut writer, &record)?;
        }
        Ok(result)
    }
}

impl ScheduleProvider for JournalScheduleProvider {
    fn kind(&self) -> &'static str {
        "journal"
    }

    fn list(&self) -> Result<Vec<DynamicSchedule>, DynamicError> {
        Ok(self.state()?.into_values().collect())
    }

    fn get(&self, name: &str) -> Result<Option<DynamicSchedule>, DynamicError> {
        Ok(self.state()?.get(name).cloned())
    }

    fn create(&mut self, request: NewDynamicSchedule) -> Result<DynamicSchedule, DynamicError> {
        validate_name(&request.name)?;
        validate_dynamic_payload(&request.payload)?;
        validate_creator(&request.creator)?;
        let timing = request.timing.clone();
        self.mutate(move |state| {
            if let Some(existing) = state.get(&request.name) {
                if existing.is_active() {
                    return Err(DynamicError::Refused(format!(
                        "dynamic schedule {:?} already exists",
                        request.name
                    )));
                }
            }
            let live = state.values().filter(|entry| entry.is_active()).count();
            if live >= MAX_DYNAMIC_SCHEDULES {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule limit reached ({MAX_DYNAMIC_SCHEDULES} live schedules)"
                )));
            }
            let created = DynamicSchedule {
                name: request.name.clone(),
                timing: timing.clone(),
                payload: request.payload.clone(),
                creator: request.creator.clone(),
                enabled: true,
                state: DynamicState::Active,
            };
            let record = DynamicRecord::Created {
                name: request.name.clone(),
                timing,
                payload: request.payload,
                creator: request.creator,
            };
            Ok((Some(record), created))
        })
    }

    fn update(&mut self, name: &str, patch: DynamicPatch) -> Result<DynamicSchedule, DynamicError> {
        if patch.timing.is_none() && patch.payload.is_none() {
            return Err(DynamicError::Invalid(
                "update requires a timing, a payload, or both".to_string(),
            ));
        }
        if let Some(payload) = &patch.payload {
            validate_dynamic_payload(payload)?;
            validate_creator(&patch.updater)?;
        }
        let name = name.to_string();
        self.mutate(move |state| {
            let Some(existing) = state.get(&name) else {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} not found"
                )));
            };
            if !existing.is_active() {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} is terminal"
                )));
            }
            let timing = patch
                .timing
                .clone()
                .unwrap_or_else(|| existing.timing.clone());
            let (payload, creator) = match &patch.payload {
                Some(payload) => (payload.clone(), patch.updater.clone()),
                None => (existing.payload.clone(), existing.creator.clone()),
            };
            let updated = DynamicSchedule {
                name: existing.name.clone(),
                timing: timing.clone(),
                payload: payload.clone(),
                creator: creator.clone(),
                enabled: existing.enabled,
                state: DynamicState::Active,
            };
            let record = DynamicRecord::Updated {
                name: existing.name.clone(),
                timing,
                payload,
                creator,
            };
            Ok((Some(record), updated))
        })
    }

    fn set_enabled(&mut self, name: &str, enabled: bool) -> Result<DynamicSchedule, DynamicError> {
        let name = name.to_string();
        self.mutate(move |state| {
            let Some(existing) = state.get(&name) else {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} not found"
                )));
            };
            if !existing.is_active() {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} is terminal"
                )));
            }
            let mut updated = existing.clone();
            updated.enabled = enabled;
            let record = if existing.enabled == enabled {
                None
            } else {
                Some(DynamicRecord::StateChanged {
                    name: existing.name.clone(),
                    enabled,
                })
            };
            Ok((record, updated))
        })
    }

    fn remove(&mut self, name: &str) -> Result<DynamicSchedule, DynamicError> {
        let name = name.to_string();
        self.mutate(move |state| {
            let Some(existing) = state.get(&name) else {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} not found"
                )));
            };
            let removed = existing.clone();
            let record = DynamicRecord::Removed {
                name: existing.name.clone(),
            };
            Ok((Some(record), removed))
        })
    }

    fn record_trust_check(&mut self, check: &TrustCheck) -> Result<(), DynamicError> {
        if check.minute.is_empty() {
            return Err(DynamicError::Invalid(
                "trust check minute must not be empty".to_string(),
            ));
        }
        validate_creator(&check.creator)?;
        let reason = bound_text(&check.reason, MAX_TRUST_REASON_BYTES);
        let record = DynamicRecord::TrustCheck {
            name: check.name.clone(),
            minute: check.minute.clone(),
            creator: check.creator.clone(),
            allowed: check.allowed,
            reason,
        };
        self.mutate(move |_| Ok((Some(record), ())))
    }

    fn terminalise(
        &mut self,
        name: &str,
        minute: &str,
        outcome: FireOutcome,
    ) -> Result<(), DynamicError> {
        if minute.is_empty() {
            return Err(DynamicError::Invalid(
                "terminal minute must not be empty".to_string(),
            ));
        }
        let name = name.to_string();
        let minute = minute.to_string();
        self.mutate(move |state| {
            let Some(existing) = state.get(&name) else {
                return Ok((None, ()));
            };
            if !existing.is_active() {
                return Ok((None, ()));
            }
            if existing.timing.once_minute().is_none() {
                return Err(DynamicError::Refused(format!(
                    "dynamic schedule {name:?} is recurring and cannot be terminalised"
                )));
            }
            let record = DynamicRecord::Terminal {
                name,
                minute,
                outcome,
            };
            Ok((Some(record), ()))
        })
    }
}

fn dynamic_session_id() -> SessionId {
    SessionId::new(DYNAMIC_SESSION_ID).expect("static dynamic session id")
}

fn dynamic_branch_id() -> BranchId {
    BranchId::new(DYNAMIC_BRANCH_ID).expect("static dynamic branch id")
}

fn dynamic_plugin_id() -> PluginId {
    PluginId::new(DYNAMIC_PLUGIN_ID).expect("static dynamic plugin id")
}

fn open_writer(dir: &Path) -> Result<LockedSegmentWriter, DynamicError> {
    std::fs::create_dir_all(dir)
        .map_err(|error| DynamicError::Store(format!("create {}: {error}", dir.display())))?;
    let (writer, _) = LockedSegmentWriter::create_or_recover_with_quota_rooted(
        dir,
        dynamic_session_id(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: MAX_SEGMENT_BYTES,
        },
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
        dir,
    )?;
    Ok(writer)
}

fn replay_writer(writer: &mut LockedSegmentWriter) -> Result<Vec<DynamicRecord>, DynamicError> {
    let mut records = Vec::new();
    let mut malformed: Option<&'static str> = None;
    writer.replay(|item| {
        if let ReplayItem::Record(record) = item {
            let event = record.event();
            match take_dynamic_record(event) {
                None => {}
                Some(Ok(parsed)) => records.push(parsed),
                Some(Err(reason)) => {
                    malformed = Some(reason);
                    return false;
                }
            }
        }
        true
    })?;
    if let Some(reason) = malformed {
        return Err(DynamicError::Corrupt(reason.to_string()));
    }
    Ok(records)
}

fn take_dynamic_record(event: &EventEnvelope) -> Option<Result<DynamicRecord, &'static str>> {
    if event.kind != EventKind::Custom {
        return None;
    }
    if !event
        .plugin
        .as_ref()
        .is_some_and(|id| id.as_str() == DYNAMIC_PLUGIN_ID)
    {
        return None;
    }
    let Some(body) = event.payload.strip_prefix(DYNAMIC_SCHEMA.as_bytes()) else {
        return Some(Err("unknown dynamic schema"));
    };
    let Some(body) = body.strip_prefix(b"\n") else {
        return Some(Err("missing dynamic body"));
    };
    Some(decode_record(body).ok_or("invalid dynamic body"))
}

fn append_to_writer(
    writer: &mut LockedSegmentWriter,
    record: &DynamicRecord,
) -> Result<(), DynamicError> {
    let payload = encode_record(record)
        .ok_or_else(|| DynamicError::Invalid("dynamic record exceeds cap".to_string()))?;
    let parent = writer.high_water();
    let sequence = match parent {
        Some(previous) => previous
            .next()
            .map_err(|_| DynamicError::Store("journal sequence exhausted".to_string()))?,
        None => Sequence::FIRST,
    };
    let mut tagged = DYNAMIC_SCHEMA.as_bytes().to_vec();
    tagged.push(b'\n');
    tagged.extend_from_slice(&payload);
    let event = EventEnvelope {
        session: dynamic_session_id(),
        branch: dynamic_branch_id(),
        sequence,
        parent,
        kind: EventKind::Custom,
        call: None,
        plugin: Some(dynamic_plugin_id()),
        schema: SchemaVersion::V0,
        payload: tagged,
    };
    writer.append(encode_envelope(&event).as_bytes())?;
    writer.commit()?;
    Ok(())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    let bytes: Vec<u8> = text
        .as_bytes()
        .chunks(2)
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect::<Option<_>>()?;
    Some(bytes)
}

fn text_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<String> {
    String::from_utf8(unhex(map.get(key).copied()?)?).ok()
}

fn bool_field(map: &BTreeMap<&str, &str>, key: &str) -> Option<bool> {
    match *map.get(key)? {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

fn fields(record: &DynamicRecord) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match record {
        DynamicRecord::Created {
            name,
            timing,
            payload,
            creator,
        } => {
            out.push(("kind", "schedule-created".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("timing", timing.kind().to_string()));
            out.push(("expression", hex(timing.expression().as_bytes())));
            out.push(("payload", hex(payload.as_bytes())));
            out.push(("creator", hex(creator.as_bytes())));
        }
        DynamicRecord::Updated {
            name,
            timing,
            payload,
            creator,
        } => {
            out.push(("kind", "schedule-updated".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("timing", timing.kind().to_string()));
            out.push(("expression", hex(timing.expression().as_bytes())));
            out.push(("payload", hex(payload.as_bytes())));
            out.push(("creator", hex(creator.as_bytes())));
        }
        DynamicRecord::StateChanged { name, enabled } => {
            out.push(("kind", "schedule-state".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("enabled", enabled.to_string()));
        }
        DynamicRecord::Removed { name } => {
            out.push(("kind", "schedule-removed".to_string()));
            out.push(("name", hex(name.as_bytes())));
        }
        DynamicRecord::Terminal {
            name,
            minute,
            outcome,
        } => {
            out.push(("kind", "schedule-terminal".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
            out.push(("outcome", outcome.as_str().to_string()));
        }
        DynamicRecord::TrustCheck {
            name,
            minute,
            creator,
            allowed,
            reason,
        } => {
            out.push(("kind", "trust-check".to_string()));
            out.push(("name", hex(name.as_bytes())));
            out.push(("minute", minute.clone()));
            out.push(("creator", hex(creator.as_bytes())));
            out.push(("allowed", allowed.to_string()));
            out.push(("reason", hex(reason.as_bytes())));
        }
    }
    out
}

fn encode_record(record: &DynamicRecord) -> Option<Vec<u8>> {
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

fn decode_timing(map: &BTreeMap<&str, &str>) -> Option<DynamicTiming> {
    let expression = text_field(map, "expression")?;
    match *map.get("timing")? {
        "cron" => DynamicTiming::parse_cron(&expression).ok(),
        "once" => DynamicTiming::parse_once(&expression).ok(),
        _ => None,
    }
}

fn decode_record(body: &[u8]) -> Option<DynamicRecord> {
    let map = parse_map(body)?;
    if map.get("v")? != &"1" {
        return None;
    }
    let name = || -> Option<String> { text_field(&map, "name") };
    match *map.get("kind")? {
        "schedule-created" => Some(DynamicRecord::Created {
            name: name()?,
            timing: decode_timing(&map)?,
            payload: text_field(&map, "payload")?,
            creator: text_field(&map, "creator")?,
        }),
        "schedule-updated" => Some(DynamicRecord::Updated {
            name: name()?,
            timing: decode_timing(&map)?,
            payload: text_field(&map, "payload")?,
            creator: text_field(&map, "creator")?,
        }),
        "schedule-state" => Some(DynamicRecord::StateChanged {
            name: name()?,
            enabled: bool_field(&map, "enabled")?,
        }),
        "schedule-removed" => Some(DynamicRecord::Removed { name: name()? }),
        "schedule-terminal" => Some(DynamicRecord::Terminal {
            name: name()?,
            minute: map.get("minute").map(|value| (*value).to_string())?,
            outcome: FireOutcome::parse(map.get("outcome")?)?,
        }),
        "trust-check" => Some(DynamicRecord::TrustCheck {
            name: name()?,
            minute: map.get("minute").map(|value| (*value).to_string())?,
            creator: text_field(&map, "creator")?,
            allowed: bool_field(&map, "allowed")?,
            reason: text_field(&map, "reason")?,
        }),
        _ => None,
    }
}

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

/// Encodes one record exactly as the journal stores it (for tests of the
/// codec and corruption paths).
pub fn encode_dynamic_record(record: &DynamicRecord) -> Option<Vec<u8>> {
    encode_record(record)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::FireOutcome;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "wisp-dynamic-store-{name}-{}-{}",
            std::process::id(),
            unique()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn unique() -> u64 {
        use std::sync::atomic::{AtomicU64, Ordering};
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        COUNTER.fetch_add(1, Ordering::Relaxed)
    }

    fn provider(name: &str) -> (JournalScheduleProvider, PathBuf) {
        let root = scratch(name);
        let dir = root
            .join("project")
            .join(crate::file::SCHEDULES_DIR)
            .join(DYNAMIC_DIR_NAME);
        (JournalScheduleProvider::new(dir.clone()), dir)
    }

    fn create(
        provider: &mut JournalScheduleProvider,
        name: &str,
        timing: DynamicTiming,
        payload: &str,
    ) -> Result<DynamicSchedule, DynamicError> {
        provider.create(NewDynamicSchedule::new(
            name,
            timing,
            payload,
            CREATOR_PROJECT_OWNER,
        ))
    }

    #[test]
    fn create_list_get_disable_enable_update_remove_round_trip() {
        let (mut store, dir) = provider("lifecycle");
        assert!(store.list().expect("empty list").is_empty());
        assert!(!dir.exists(), "read-only list creates nothing");

        let cron = DynamicTiming::parse_cron("*/5 * * * *").expect("cron parses");
        let created = create(&mut store, "digest", cron, "{\"task\":\"Summarize\"}")
            .expect("create succeeds");
        assert_eq!(created.name, "digest");
        assert_eq!(created.creator, CREATOR_PROJECT_OWNER);
        assert!(created.enabled);
        assert_eq!(created.state, DynamicState::Active);
        assert!(dir.exists(), "create materialises the store");

        let listed = store.list().expect("list");
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].name, "digest");
        assert_eq!(listed[0].creator, CREATOR_PROJECT_OWNER);
        assert_eq!(listed[0].timing.expression(), "*/5 * * * *");
        assert_eq!(
            store.get("digest").expect("get").map(|entry| entry.payload),
            Some("{\"task\":\"Summarize\"}".to_string())
        );
        assert!(store.get("missing").expect("get").is_none());

        let disabled = store.set_enabled("digest", false).expect("disable");
        assert!(!disabled.enabled);
        let again = store
            .set_enabled("digest", false)
            .expect("idempotent disable");
        assert!(!again.enabled);
        let enabled = store.set_enabled("digest", true).expect("enable");
        assert!(enabled.enabled);

        let updated = store
            .update(
                "digest",
                DynamicPatch::new(CREATOR_PROJECT_OWNER)
                    .with_timing(DynamicTiming::parse_cron("0 3 * * *").expect("cron"))
                    .with_payload("{\"task\":\"Updated\",\"context\":\"ctx\"}"),
            )
            .expect("update");
        assert_eq!(updated.timing.expression(), "0 3 * * *");
        assert_eq!(
            updated.payload,
            "{\"task\":\"Updated\",\"context\":\"ctx\"}"
        );
        assert_eq!(updated.creator, CREATOR_PROJECT_OWNER);

        let removed = store.remove("digest").expect("remove");
        assert_eq!(removed.name, "digest");
        assert!(store.get("digest").expect("get").is_none());
        assert!(store.list().expect("list").is_empty());
        let missing = store.remove("digest").expect_err("absent remove refuses");
        assert!(matches!(missing, DynamicError::Refused(_)));
        assert_eq!(store.kind(), "journal");
    }

    #[test]
    fn invalid_create_requests_refuse_before_journaling() {
        let (mut store, dir) = provider("invalid");
        let cron = DynamicTiming::parse_cron("* * * * *").expect("cron");
        assert!(create(&mut store, "", cron.clone(), "{\"task\":\"x\"}").is_err());
        assert!(create(&mut store, "bad name", cron.clone(), "{\"task\":\"x\"}").is_err());
        assert!(create(&mut store, "big", cron.clone(), "{\"task\":1}").is_err());
        let mut bad_creator =
            NewDynamicSchedule::new("creator", cron.clone(), "{\"task\":\"x\"}", "bad\ncreator");
        bad_creator.creator = "bad\ncreator".to_string();
        assert!(store.create(bad_creator).is_err());
        assert!(!dir.exists(), "refused creates journal nothing");
        assert!(DynamicTiming::parse_cron("0 24 * * *").is_err());
        assert!(DynamicTiming::parse_once("2026-02-30T10:00Z").is_err());
        assert!(DynamicTiming::parse_once("2026-12-29T4:00Z").is_err());
        assert!(DynamicTiming::parse_once("2026-12-29T10:00:00Z").is_err());
        assert!(DynamicTiming::parse_once("2026-12-29T10:00Z").is_ok());
    }

    #[test]
    fn duplicate_static_refusal_and_bounds_are_enforced() {
        let (mut store, _dir) = provider("bounds");
        let cron = DynamicTiming::parse_cron("* * * * *").expect("cron");
        create(&mut store, "one", cron.clone(), "{\"task\":\"x\"}").expect("first");
        let duplicate = create(&mut store, "one", cron.clone(), "{\"task\":\"y\"}")
            .expect_err("duplicate refuses");
        assert!(matches!(duplicate, DynamicError::Refused(_)));
        for index in 1..MAX_DYNAMIC_SCHEDULES {
            create(
                &mut store,
                &format!("s{index}"),
                cron.clone(),
                "{\"task\":\"x\"}",
            )
            .expect("within bound");
        }
        let over = create(&mut store, "over", cron, "{\"task\":\"x\"}").expect_err("bound refuses");
        assert!(over.to_string().contains("limit"), "{over}");
        assert_eq!(store.list().expect("list").len(), MAX_DYNAMIC_SCHEDULES);
    }

    #[test]
    fn update_and_state_rules_preserve_creator_and_enabled() {
        let (mut store, _dir) = provider("update");
        let cron = DynamicTiming::parse_cron("* * * * *").expect("cron");
        create(&mut store, "s", cron, "{\"task\":\"a\"}").expect("create");
        store.set_enabled("s", false).expect("disable");
        let timing_only = store
            .update(
                "s",
                DynamicPatch::new("other-creator")
                    .with_timing(DynamicTiming::parse_cron("0 1 * * *").expect("cron")),
            )
            .expect("timing update");
        assert!(!timing_only.enabled, "update preserves disabled state");
        assert_eq!(timing_only.creator, CREATOR_PROJECT_OWNER);
        assert_eq!(timing_only.payload, "{\"task\":\"a\"}");
        let payload_only = store
            .update(
                "s",
                DynamicPatch::new("other-creator").with_payload("{\"task\":\"b\"}"),
            )
            .expect("payload update");
        assert_eq!(payload_only.creator, "other-creator");
        assert_eq!(payload_only.payload, "{\"task\":\"b\"}");
        let no_change = store
            .update("s", DynamicPatch::new(CREATOR_PROJECT_OWNER))
            .expect_err("empty update refuses");
        assert!(matches!(no_change, DynamicError::Invalid(_)));
        let bad_payload = store
            .update(
                "s",
                DynamicPatch::new(CREATOR_PROJECT_OWNER).with_payload("{\"task\":\"\"}"),
            )
            .expect_err("bad payload refuses");
        assert!(matches!(bad_payload, DynamicError::Invalid(_)));
        let missing = store
            .update(
                "nope",
                DynamicPatch::new(CREATOR_PROJECT_OWNER).with_payload("{\"task\":\"b\"}"),
            )
            .expect_err("missing refuses");
        assert!(matches!(missing, DynamicError::Refused(_)));
    }

    #[test]
    fn terminal_one_time_schedule_refuses_update_and_state_changes() {
        let (mut store, _dir) = provider("terminal");
        let at = DynamicTiming::parse_once("2026-12-29T10:00Z").expect("once");
        create(&mut store, "once", at, "{\"task\":\"x\"}").expect("create");
        store
            .terminalise("once", "2026-12-29T10:00Z", FireOutcome::Completed)
            .expect("terminalise");
        let entry = store.get("once").expect("get").expect("present");
        assert_eq!(entry.state.as_str(), "terminal");
        assert!(!entry.is_active());
        assert_eq!(
            entry.timing.once_minute().map(UtcMinute::minute),
            Some(UtcMinute::from_parts(2026, 12, 29, 10, 0).minute())
        );
        let update = store
            .update(
                "once",
                DynamicPatch::new(CREATOR_PROJECT_OWNER).with_payload("{\"task\":\"y\"}"),
            )
            .expect_err("terminal update refuses");
        assert!(matches!(update, DynamicError::Refused(_)));
        assert!(store.set_enabled("once", true).is_err());
        store
            .terminalise("once", "2026-12-29T10:00Z", FireOutcome::Completed)
            .expect("terminalise is idempotent");
        store.remove("once").expect("terminal entry removable");
        assert!(store.get("once").expect("get").is_none());
    }

    #[test]
    fn trust_check_fact_is_recorded_and_bounded() {
        let (mut store, dir) = provider("trust");
        let cron = DynamicTiming::parse_cron("* * * * *").expect("cron");
        create(&mut store, "s", cron, "{\"task\":\"x\"}").expect("create");
        store
            .record_trust_check(&TrustCheck {
                name: "s".to_string(),
                minute: "2026-12-29T10:00Z".to_string(),
                creator: CREATOR_PROJECT_OWNER.to_string(),
                allowed: false,
                reason: "x".repeat(MAX_TRUST_REASON_BYTES + 50),
            })
            .expect("record trust check");
        let records = read_dynamic_records(&dir).expect("read records");
        assert!(records.iter().any(|record| matches!(
            record,
            DynamicRecord::TrustCheck {
                name,
                minute,
                allowed: false,
                reason,
                ..
            } if name == "s" && minute == "2026-12-29T10:00Z" && reason.len() <= MAX_TRUST_REASON_BYTES
        )));
    }

    #[test]
    fn corrupt_journal_refuses_reads_and_mutations() {
        let (mut store, dir) = provider("corrupt");
        let cron = DynamicTiming::parse_cron("* * * * *").expect("cron");
        create(&mut store, "s", cron, "{\"task\":\"x\"}").expect("create");
        drop(store);
        {
            let mut writer = open_writer(&dir).expect("open writer");
            let parent = writer.high_water();
            let sequence = match parent {
                Some(previous) => previous.next().expect("sequence"),
                None => Sequence::FIRST,
            };
            let event = EventEnvelope {
                session: dynamic_session_id(),
                branch: dynamic_branch_id(),
                sequence,
                parent,
                kind: EventKind::Custom,
                call: None,
                plugin: Some(dynamic_plugin_id()),
                schema: SchemaVersion::V0,
                payload: format!("{DYNAMIC_SCHEMA}\nv=1 kind=bogus").into_bytes(),
            };
            writer
                .append(encode_envelope(&event).as_bytes())
                .expect("bad record appends");
            writer.commit().expect("bad record commits");
        }
        let error = read_dynamic_records(&dir).expect_err("corrupt replay refuses");
        assert!(matches!(error, DynamicError::Corrupt(_)), "{error}");
        let mut store = JournalScheduleProvider::new(dir);
        assert!(store.list().is_err());
        assert!(store
            .create(NewDynamicSchedule::new(
                "other",
                DynamicTiming::parse_cron("* * * * *").expect("cron"),
                "{\"task\":\"y\"}",
                CREATOR_PROJECT_OWNER
            ))
            .is_err());
    }

    #[test]
    fn recreate_after_terminal_or_remove_is_allowed() {
        let (mut store, _dir) = provider("recreate");
        let at = DynamicTiming::parse_once("2026-12-29T10:00Z").expect("once");
        create(&mut store, "once", at.clone(), "{\"task\":\"first\"}").expect("create");
        store
            .terminalise("once", "2026-12-29T10:00Z", FireOutcome::Completed)
            .expect("terminalise");
        let second = create(&mut store, "once", at, "{\"task\":\"second\"}").expect("recreate");
        assert!(second.is_active());
        assert_eq!(second.payload, "{\"task\":\"second\"}");
        store.remove("once").expect("remove");
        let third = create(
            &mut store,
            "once",
            DynamicTiming::parse_cron("* * * * *").expect("cron"),
            "{\"task\":\"third\"}",
        )
        .expect("recreate after remove");
        assert!(third.is_active());
    }

    #[test]
    fn record_codec_round_trips_every_fact() {
        let cron = DynamicTiming::parse_cron("*/5 * * * *").expect("cron");
        let once = DynamicTiming::parse_once("2026-12-29T10:00Z").expect("once");
        for record in [
            DynamicRecord::Created {
                name: "s".to_string(),
                timing: cron.clone(),
                payload: "{\"task\":\"x\"}".to_string(),
                creator: CREATOR_PROJECT_OWNER.to_string(),
            },
            DynamicRecord::Updated {
                name: "s".to_string(),
                timing: once.clone(),
                payload: "{\"task\":\"y\"}".to_string(),
                creator: "c".to_string(),
            },
            DynamicRecord::StateChanged {
                name: "s".to_string(),
                enabled: false,
            },
            DynamicRecord::Removed {
                name: "s".to_string(),
            },
            DynamicRecord::Terminal {
                name: "s".to_string(),
                minute: "2026-12-29T10:00Z".to_string(),
                outcome: FireOutcome::Unknown,
            },
            DynamicRecord::TrustCheck {
                name: "s".to_string(),
                minute: "2026-12-29T10:00Z".to_string(),
                creator: CREATOR_PROJECT_OWNER.to_string(),
                allowed: true,
                reason: "project trusted".to_string(),
            },
        ] {
            let encoded = encode_dynamic_record(&record).expect("encodes");
            let decoded = decode_record(&encoded).expect("decodes");
            assert_eq!(decoded, record);
        }
    }
}
