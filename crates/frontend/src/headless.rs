//! Headless reference consumer: the non-interactive frontend that
//! proves the host contract by driving it. It handshakes as Headless
//! and runs the identical `Session` methods (`info`, `replay`,
//! `catch_up`, `join_live`) as CLI consumers and compatibility tests —
//! parity is structural, not asserted folklore.

use std::path::Path;

use corelib::resync::{JoinReport, ResyncReducer};
use corelib::snapshots::SNAPSHOT_REDUCER_VERSION;
use corelib::{EventEnvelope, SessionId, SpineEvent};

use crate::{
    Capability, CatchUpReport, FrontendHello, FrontendKind, HostError, Negotiated, ReplayResult,
    Session, SessionInfo, CONTRACT_VERSION,
};

/// Transcript reducer: collects projected facts in consumed order.
/// Versioned for snapshot seeding compatibility (replay-only resync
/// ignores the version; the value keeps the seed path honest).
#[derive(Debug, Default)]
pub struct TranscriptReducer {
    /// `(sequence, kind tag, call, payload)` per folded event.
    pub transcript: Vec<(u64, &'static str, Option<String>, Vec<u8>)>,
}

impl ResyncReducer for TranscriptReducer {
    fn reducer_version() -> u32 {
        SNAPSHOT_REDUCER_VERSION
    }

    fn reduce(&mut self, event: &EventEnvelope) {
        let kind = match event.kind {
            corelib::EventKind::Message => "message",
            corelib::EventKind::CallAdmitted => "call-admitted",
            corelib::EventKind::CallSettled => "call-settled",
            corelib::EventKind::Usage => "usage",
            corelib::EventKind::Custom => "custom",
        };
        self.transcript.push((
            event.sequence.get(),
            kind,
            event.call.as_ref().map(|c| c.as_str().to_string()),
            event.payload.clone(),
        ));
    }
}

/// Headless session driver. Owns one host session; every method below
/// is a thin call into [`Session`], so the reference consumer can
/// never drift from the contract it demonstrates.
#[derive(Debug)]
pub struct HeadlessRunner {
    session: Session,
    negotiated: Negotiated,
}

impl HeadlessRunner {
    /// Opens a session directory and handshakes as Headless. Asks for
    /// history, live events, and info — the full reader set.
    pub fn open(dir: &Path, session: SessionId, name: &str) -> Result<Self, HostError> {
        let hello = FrontendHello {
            name: name.to_string(),
            kind: FrontendKind::Headless,
            contract_version: CONTRACT_VERSION,
            want: vec![
                Capability::History,
                Capability::LiveEvents,
                Capability::SessionInfo,
            ],
        };
        let (session, negotiated) = Session::handshake(dir, session, &hello)?;
        Ok(Self {
            session,
            negotiated,
        })
    }

    /// The handshake echo: exact version, Headless kind, full grant.
    pub fn negotiated(&self) -> &Negotiated {
        &self.negotiated
    }

    pub fn info(&self) -> Result<SessionInfo, HostError> {
        self.session.info()
    }

    pub fn replay(&self, after: Option<corelib::Sequence>) -> Result<ReplayResult, HostError> {
        self.session.replay(after)
    }

    pub fn catch_up(
        &mut self,
        reducer: &mut TranscriptReducer,
    ) -> Result<CatchUpReport, HostError> {
        self.session.catch_up(reducer)
    }

    pub fn join_live(
        &mut self,
        reducer: &mut TranscriptReducer,
        batch: &[SpineEvent],
    ) -> Result<JoinReport, HostError> {
        self.session.join_live(reducer, batch)
    }

    /// How far this runner has consumed.
    pub fn consumed(&self) -> Option<corelib::Sequence> {
        self.session.consumed()
    }
}
