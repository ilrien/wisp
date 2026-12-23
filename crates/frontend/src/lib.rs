//! Public frontend host contract v0 (EVE-20): versioned handshake,
//! capabilities, and read-only session/resync paths for CLI and headless
//! consumers. RPC and TUI tags remain frozen for compatibility fixtures.
//! Transport-independent: no rendering library, no socket, no bytes on
//! the wire at v0.
//!
//! Frontends are readers. The host takes no session lock and journals
//! nothing; reading a session exposes its facts to the frontend
//! process, so this contract promises shape and order — never secrecy
//! from the reader, and never containment of anything the reader does.

use std::path::{Path, PathBuf};

use corelib::journal::{RecoveredTail, ReplayItem};
use corelib::resync::ResyncCursor;
use corelib::segments::replay_session_dir;

pub mod contrib;
/// The session event stream's wire form: one projected event per line
/// of JSON, for a consumer that is not the journal decoder.
pub mod events_json;
pub mod headless;
pub mod search;

/// The shared presentation-neutral view model: the session state every
/// surface draws from, and the state machine behind it.
///
/// It lives here rather than in a web crate because it is not a web
/// thing. The browser workbench was the first consumer and gave the
/// module its name, and then the terminal and the CLI started depending
/// on a crate called `wisp-web` for a model that has no transport, no
/// socket and no markup in it — so a terminal binary's dependency graph
/// claimed to reach the web. The frontend host contract is where
/// transport-independent state belongs: `frontend` already promises
/// "frontends are readers", and the view model is what every reader
/// projects into.
pub mod view;

/// Contract parameter types re-exported so independent frontends
/// depend on `frontend` alone: nothing here requires naming
/// `core` (or any rendering internals) to drive the contract.
/// These are the exact types the `Session` methods already take and
/// return; the re-export adds no new API surface.
pub use corelib::ids::PluginId;
pub use corelib::resync::{JoinReport, ResyncReducer};
pub use corelib::{EventEnvelope, EventKind, Sequence, SessionId, SpineEvent};

/// Host contract version. Handshakes match it exactly.
///
/// Version 2 introduced the `tui` frontend kind, which is retained for
/// compatibility only; no TUI renderer is active. The v1 tags (`rpc`,
/// `headless`) are unchanged and stay frozen: a v2 host still refuses a
/// v1 hello as `IncompatibleContract`, and a v1 frontend keeps working
/// against a v1-capable host. Adding a kind widens what a hello may say
/// without changing what an existing one means, so it is a version bump
/// rather than a silent extension.
pub const CONTRACT_VERSION: u32 = 2;
/// Upper bound on events per `replay` call; past it the result flags
/// `truncated` instead of growing without bound (viewport discipline).
pub const MAX_REPLAY_EVENTS: usize = 4096;

/// What kind of frontend is asking. Declared at handshake, echoed in
/// the grant, and attached to the session for the host log.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrontendKind {
    Rpc,
    Headless,
    /// Retired terminal frontend kind, retained byte-for-byte as a v2
    /// compatibility tag; no active renderer consumes it.
    Tui,
}

impl FrontendKind {
    /// Exact wire tag. Pinned by the schema test; a bump means a new
    /// contract version, never a silent rename.
    pub fn wire_tag(self) -> &'static str {
        match self {
            Self::Rpc => "rpc",
            Self::Headless => "headless",
            Self::Tui => "tui",
        }
    }

    /// Parses a peer-supplied tag. Anything else is refused visibly —
    /// never defaulted.
    pub fn parse(tag: &str) -> Result<Self, HostError> {
        match tag {
            "rpc" => Ok(Self::Rpc),
            "headless" => Ok(Self::Headless),
            "tui" => Ok(Self::Tui),
            _ => Err(HostError::UnknownKind(tag.to_string())),
        }
    }
}

/// What a frontend may ask the host to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Capability {
    History,
    LiveEvents,
    SessionInfo,
}

impl Capability {
    /// Every capability the host offers at this contract version.
    /// The handshake grants the intersection of `want` with this
    /// list — never `want` raw — so a capability added later stays
    /// denied until it is deliberately offered here. All three v0
    /// capabilities are read-only session projections (the design
    /// claims no containment over them), so the intersection grants
    /// everything asked today; the list is the extension point, not
    /// today's restriction.
    const OFFERED: [Capability; 3] = [
        Capability::History,
        Capability::LiveEvents,
        Capability::SessionInfo,
    ];
    /// Exact wire tag, pinned by the schema test.
    pub fn wire_tag(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::LiveEvents => "live-events",
            Self::SessionInfo => "session-info",
        }
    }

    /// Parses a peer-supplied tag. Anything else is refused visibly.
    pub fn parse(tag: &str) -> Result<Self, HostError> {
        match tag {
            "history" => Ok(Self::History),
            "live-events" => Ok(Self::LiveEvents),
            "session-info" => Ok(Self::SessionInfo),
            _ => Err(HostError::UnknownCapability(tag.to_string())),
        }
    }
}

/// Versioned hello. `want` lists capability tags; unknown tags fail
/// the handshake before any session state is touched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendHello {
    pub name: String,
    pub kind: FrontendKind,
    pub contract_version: u32,
    pub want: Vec<Capability>,
}

/// Successful handshake: the exact version echoed, the kind echoed,
/// and exactly the requested capabilities the host supports (all of
/// them at v0 — an empty `want` grants nothing, and every later call
/// then fails `MissingCapability` instead of succeeding empty).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Negotiated {
    pub contract_version: u32,
    pub kind: FrontendKind,
    pub granted: Vec<Capability>,
}

/// Every way the host can refuse. Fail-visible by construction: no
/// silent empty success, no defaulted kinds, no assumed versions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostError {
    IncompatibleContract {
        have: u32,
        want: u32,
    },
    UnknownKind(String),
    UnknownCapability(String),
    InvalidHello(&'static str),
    MissingCapability(Capability),
    /// I/O, missing directory, or an unreadable segment file.
    StorageUnavailable,
    /// Gap, foreign session, torn sealed tail, or undecodable frame.
    HistoryCorrupt(&'static str),
    /// Torn head tail awaiting writer recovery; retry after the writer
    /// repairs, never read a prefix that may still move.
    RecoveryPending,
}

impl core::fmt::Display for HostError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::IncompatibleContract { have, want } => {
                write!(f, "frontend contract {want} != host {have}")
            }
            Self::UnknownKind(tag) => write!(f, "unknown frontend kind {tag:?}"),
            Self::UnknownCapability(tag) => write!(f, "unknown capability {tag:?}"),
            Self::InvalidHello(reason) => write!(f, "invalid hello: {reason}"),
            Self::MissingCapability(cap) => {
                write!(f, "capability {:?} was not granted", cap)
            }
            Self::StorageUnavailable => write!(f, "session storage unreadable"),
            Self::HistoryCorrupt(reason) => write!(f, "session history corrupt: {reason}"),
            Self::RecoveryPending => write!(f, "head torn tail awaits writer recovery"),
        }
    }
}

impl std::error::Error for HostError {}

/// One durable fact projected for frontends. `kind` is exactly one of
/// `"message" | "call-admitted" | "call-settled" | "usage" |
/// `"custom" | "recovered-tail"` — pinned by the schema test.
/// Scripted bytes can
/// never elect `custom` or `recovered-tail`: the tag comes from the
/// journaled envelope kind, and recovery notices are host-synthesized.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontendEvent {
    /// Journal sequence; `0` only for host-synthesized recovery
    /// notices, which are not journal facts.
    pub sequence: u64,
    pub kind: &'static str,
    pub call: Option<String>,
    pub payload: Vec<u8>,
}

fn recovery_notice_visible(after: Option<Sequence>, notice: &RecoveredTail) -> bool {
    let after_n = after.map(|sequence| sequence.get()).unwrap_or(0);
    match notice.last_complete {
        Some(last_complete) => after_n <= last_complete.get(),
        None => after_n == 0,
    }
}

fn project(event: &EventEnvelope) -> FrontendEvent {
    let kind = match event.kind {
        EventKind::Message => "message",
        EventKind::CallAdmitted => "call-admitted",
        EventKind::CallSettled => "call-settled",
        EventKind::Usage => "usage",
        EventKind::Custom => "custom",
    };
    FrontendEvent {
        sequence: event.sequence.get(),
        kind,
        call: event.call.as_ref().map(|c| c.as_str().to_string()),
        payload: event.payload.clone(),
    }
}

/// The grant rule: what the host gives is what was asked intersected
/// with what the host offers. A want the host does not offer is
/// dropped, not failed — the echoed grant tells the client exactly
/// what it got, and every later ungranted call fails `MissingCapability`
/// instead of succeeding empty.
fn grant_for(want: &[Capability], offered: &[Capability]) -> Vec<Capability> {
    want.iter()
        .copied()
        .filter(|cap| offered.contains(cap))
        .collect()
}

/// Session identity plus the durable high-water mark.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInfo {
    pub session: SessionId,
    pub high_water: Option<u64>,
}

/// Bounded replay result. Past the cap the host stops and flags
/// `truncated` — viewports re-request with `after`, never assume the
/// tail they hold is the end.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplayResult {
    pub events: Vec<FrontendEvent>,
    pub truncated: bool,
    /// Recovery notices observed while projecting this replay page.
    /// The anchor is the last complete sequence before the repaired
    /// tail, when one exists; callers can use it to deduplicate pages.
    pub recovery_notices: Vec<RecoveredTail>,
}

/// Catch-up report: durable events folded plus the new top.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatchUpReport {
    pub applied: usize,
    pub high_water: Option<u64>,
    /// Recovery notices observed for the first time during this catch-up.
    /// They are host facts rather than journal records, so they are kept
    /// out of the reducer and cursor.
    pub recovery_notices: Vec<RecoveredTail>,
}

/// Read-only session handle. Owns the resync cursor; every consumer —
/// CLI, headless, and compatibility tests — drives the same `catch_up` /
/// `join_live` paths through its own reducer.
#[derive(Debug)]
pub struct Session {
    dir: PathBuf,
    session: SessionId,
    kind: FrontendKind,
    granted: Vec<Capability>,
    cursor: ResyncCursor,
    seen_recovery: Vec<RecoveredTail>,
}

impl Session {
    /// Validates the hello (name rule, exact version) and records the
    /// grant. Touches no session state: storage failures surface on
    /// first read, not here.
    pub fn handshake(
        dir: &Path,
        session: SessionId,
        hello: &FrontendHello,
    ) -> Result<(Self, Negotiated), HostError> {
        if hello.name.is_empty() || hello.name.len() > 128 {
            return Err(HostError::InvalidHello("name must be 1-128 bytes"));
        }
        if hello.contract_version != CONTRACT_VERSION {
            return Err(HostError::IncompatibleContract {
                have: CONTRACT_VERSION,
                want: hello.contract_version,
            });
        }
        // The grant is the host's offer intersected with the ask —
        // a client cannot grant itself a capability the host does
        // not offer (see `Capability::OFFERED` and `grant_for`).
        let granted = grant_for(&hello.want, &Capability::OFFERED);
        let grant = Negotiated {
            contract_version: CONTRACT_VERSION,
            kind: hello.kind,
            granted: granted.clone(),
        };
        let handle = Self {
            dir: dir.to_path_buf(),
            session: session.clone(),
            kind: hello.kind,
            granted,
            cursor: ResyncCursor::new(session),
            seen_recovery: Vec::new(),
        };
        Ok((handle, grant))
    }

    /// The negotiated frontend kind, for host logs and per-kind
    /// compatibility obligations (verbatim version errors for RPC, no
    /// input blocking for headless).
    pub fn kind(&self) -> FrontendKind {
        self.kind
    }

    /// How far this handle has consumed (cursor top, not just reads).
    pub fn consumed(&self) -> Option<Sequence> {
        self.cursor.consumed()
    }

    fn require(&self, cap: Capability) -> Result<(), HostError> {
        if self.granted.contains(&cap) {
            Ok(())
        } else {
            Err(HostError::MissingCapability(cap))
        }
    }

    /// Session identity plus durable high-water. Lock-free scan that
    /// tracks only the top sequence — no event allocation.
    pub fn info(&self) -> Result<SessionInfo, HostError> {
        self.require(Capability::SessionInfo)?;
        let mut top: Option<Sequence> = None;
        replay_session_dir(&self.dir, &self.session, |item| {
            if let ReplayItem::Record(record) = item {
                top = Some(record.event().sequence);
            }
            true
        })
        .map_err(map_storage)?;
        Ok(SessionInfo {
            session: self.session.clone(),
            high_water: top.map(|s| s.get()),
        })
    }

    /// Durable events above `after`, projected and bounded. Stateless:
    /// advances no cursor (that is `catch_up`'s job).
    pub fn replay(&self, after: Option<Sequence>) -> Result<ReplayResult, HostError> {
        self.require(Capability::History)?;
        let mut events = Vec::new();
        let mut recovery_notices = Vec::new();
        let mut truncated = false;
        let after_n = after.map(|s| s.get()).unwrap_or(0);
        replay_session_dir(&self.dir, &self.session, |item| {
            match item {
                ReplayItem::Record(record) => {
                    let event = record.event();
                    if event.sequence.get() > after_n {
                        if events.len() >= MAX_REPLAY_EVENTS {
                            truncated = true;
                            return false;
                        }
                        events.push(project(event));
                    }
                }
                ReplayItem::RecoveredTail(tail) => {
                    if !recovery_notice_visible(after, &tail) {
                        return true;
                    }
                    recovery_notices.push(tail);
                    if !truncated && events.len() < MAX_REPLAY_EVENTS {
                        events.push(FrontendEvent {
                            sequence: 0,
                            kind: "recovered-tail",
                            call: None,
                            payload: format!("dropped={}", tail.dropped_bytes).into_bytes(),
                        });
                    } else {
                        // A notice dropped at the cap is still information
                        // lost: flag it rather than implying completeness.
                        truncated = true;
                    }
                }
            }
            true
        })
        .map_err(map_storage)?;
        Ok(ReplayResult {
            events,
            truncated,
            recovery_notices,
        })
    }

    /// Folds durable history through the consumer's reducer exactly
    /// once per sequence (EVE-14 cursor semantics) and advances the
    /// cursor to the durable top.
    ///
    /// Events fold one at a time, exactly as `Cursor::catch_up`
    /// folds a replay list: the previous implementation collected
    /// the whole history into `replayed` first, so a long session
    /// was fully materialized in memory before the first fold —
    /// while `replay()` already caps its result at
    /// [`MAX_REPLAY_EVENTS`]. Folding per event bounds memory to
    /// one event with identical semantics: the per-event fold takes
    /// the same gap/foreign-session checks the cursor always did.
    pub fn catch_up<R: ResyncReducer>(
        &mut self,
        reducer: &mut R,
    ) -> Result<CatchUpReport, HostError> {
        self.require(Capability::History)?;
        let mut applied: usize = 0;
        let mut high: Option<Sequence> = None;
        let mut notices = Vec::new();
        let mut fold_error: Option<HostError> = None;
        let dir = &self.dir;
        let session = &self.session;
        let cursor = &mut self.cursor;
        replay_session_dir(dir, session, |item| match item {
            ReplayItem::Record(record) => {
                let event = record.event().clone();
                match cursor
                    .catch_up(
                        reducer,
                        std::iter::once(event.clone()),
                        Some(event.sequence),
                    )
                    .map_err(|error| match error {
                        corelib::resync::ResyncError::ForeignSession => {
                            HostError::HistoryCorrupt("foreign session in history")
                        }
                        corelib::resync::ResyncError::Gap { .. } => {
                            HostError::HistoryCorrupt("gap in replayed history")
                        }
                    }) {
                    Ok(n) => {
                        applied += n;
                        high = Some(event.sequence);
                        true
                    }
                    Err(error) => {
                        fold_error = Some(error);
                        false
                    }
                }
            }
            ReplayItem::RecoveredTail(tail) => {
                notices.push(tail);
                true
            }
        })
        .map_err(map_storage)?;
        if let Some(error) = fold_error {
            return Err(error);
        }
        let recovery_notices = notices
            .into_iter()
            .filter(|notice| !self.seen_recovery.iter().any(|seen| seen == notice))
            .collect::<Vec<_>>();
        self.seen_recovery.extend(recovery_notices.iter().copied());
        Ok(CatchUpReport {
            applied,
            high_water: high.map(|s| s.get()),
            recovery_notices,
        })
    }

    /// Folds one live batch (spine events plus gap/close markers)
    /// through the same cursor and reducer.
    pub fn join_live<R: ResyncReducer>(
        &mut self,
        reducer: &mut R,
        batch: &[SpineEvent],
    ) -> Result<corelib::resync::JoinReport, HostError> {
        self.require(Capability::LiveEvents)?;
        self.cursor
            .join_live(reducer, batch)
            .map_err(|_| HostError::HistoryCorrupt("foreign session in live batch"))
    }
}

/// Storage failures stay fail-visible: I/O and torn-head recovery
/// surface as themselves; ordering/corruption evidence keeps its
/// message; nothing becomes a silent empty read.
fn map_storage(error: corelib::writer::WriterError) -> HostError {
    use corelib::journal::JournalError;
    use corelib::writer::WriterError;
    match error {
        WriterError::Journal(JournalError::Io(_)) => HostError::StorageUnavailable,
        WriterError::Journal(JournalError::RecoveryPending) => HostError::RecoveryPending,
        WriterError::Journal(JournalError::Corrupt(reason)) => HostError::HistoryCorrupt(reason),
        WriterError::Journal(JournalError::ForeignSession) => {
            HostError::HistoryCorrupt("foreign session in history")
        }
        WriterError::Journal(JournalError::Poisoned) => {
            HostError::HistoryCorrupt("journal poisoned")
        }
        WriterError::Journal(JournalError::SequenceOrder) => {
            HostError::HistoryCorrupt("history order broken")
        }
        WriterError::Journal(JournalError::SequenceExhausted) => {
            HostError::HistoryCorrupt("sequence exhausted")
        }
        WriterError::Journal(JournalError::MissingPlugin) => {
            HostError::HistoryCorrupt("custom entry without provenance")
        }
        WriterError::Journal(JournalError::RecordSize) => {
            HostError::HistoryCorrupt("frame over bound")
        }
        WriterError::Journal(JournalError::Envelope(_)) => {
            HostError::HistoryCorrupt("undecodable frame")
        }
        WriterError::Journal(JournalError::FormatVersion(_)) => {
            HostError::HistoryCorrupt("unrecognized record version")
        }
        WriterError::Journal(JournalError::NotEmpty) => {
            HostError::HistoryCorrupt("unexpected existing history")
        }
        WriterError::QuotaExceeded { .. } => HostError::StorageUnavailable,
        WriterError::Io(_) => HostError::StorageUnavailable,
        WriterError::InvalidMetadata => HostError::HistoryCorrupt("invalid metadata"),
        WriterError::Lock(_) => HostError::StorageUnavailable,
        WriterError::UnsupportedMode(_) => HostError::HistoryCorrupt("unsupported mode"),
        WriterError::ModeMismatch { .. } => HostError::HistoryCorrupt("mode mismatch"),
    }
}

/// Negotiation-rule tests live with the rule: the integration suite
/// can only ask for capabilities that exist (all offered), so only a
/// unit test with a narrowed offer proves the intersection drops what
/// the host does not offer instead of echoing the ask.
#[cfg(test)]
mod negotiation_tests {
    use super::*;

    #[test]
    fn grant_is_want_intersect_offer() {
        use Capability::*;
        let all = [History, LiveEvents, SessionInfo];
        // Full offer echoes the ask, order and duplicates preserved.
        assert_eq!(
            grant_for(&[History, History, SessionInfo], &all),
            vec![History, History, SessionInfo]
        );
        // A narrowed offer drops what the host withholds.
        assert_eq!(
            grant_for(&[History, LiveEvents, SessionInfo], &[History, SessionInfo]),
            vec![History, SessionInfo]
        );
        // Nothing offered, nothing granted; nothing asked, nothing granted.
        assert!(grant_for(&all, &[]).is_empty());
        assert!(grant_for(&[], &all).is_empty());
    }

    #[test]
    fn host_offer_lists_every_v0_capability() {
        // The offer is total today: every capability the protocol can
        // name is deliberately offered, so the intersection changes
        // nothing at v0. A new variant must consciously join (or stay
        // out of) this list — the narrowed case above proves staying
        // out means denied.
        for cap in [
            Capability::History,
            Capability::LiveEvents,
            Capability::SessionInfo,
        ] {
            assert!(
                Capability::OFFERED.contains(&cap),
                "{cap:?} has no offer decision"
            );
        }
    }
}
