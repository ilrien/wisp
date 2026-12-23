//! Independent fixture frontend (EVE-46): a minimal separate
//! frontend proving replacement at the contract seam.
//!
//! It consumes only public contracts — `frontend` (session
//! reads, UI contributions), `pluginapi` (approval
//! catalog/gate), `supervise` (structured cancellation) — and
//! names no `core` module, no `tui` item, and no rendering
//! library. Contract parameter types arrive via the `frontend`
//! re-export block, which exists precisely so an independent
//! frontend depends on the contract crate alone.
//!
//! It is deliberately not a second TUI: no pixels, no event loop,
//! no input handling. Replacement is proven by identical observable
//! outcomes from an independent implementation. See
//! `docs/design/fixture-frontend-v0.md`.

use std::collections::BTreeSet;
use std::path::Path;
use std::time::Duration;

use frontend::contrib::{ModeView, UiKind, UiRegistry, UiSpec};
use frontend::{
    Capability, CatchUpReport, EventEnvelope, EventKind, FrontendHello, FrontendKind, HostError,
    JoinReport, Negotiated, PluginId, ReplayResult, ResyncReducer, Sequence, Session, SessionId,
    SessionInfo, SpineEvent, CONTRACT_VERSION,
};
use pluginapi::approval::{ApprovalError, ApprovalGate, ApprovalGrant, ApprovalRequest, Approver};
use supervise::cancel::{CancelReport, CancelSession, WorkId, WorkOutcome};

/// One folded transcript row: `(sequence, kind tag, call, payload)`.
/// Named so the `catch_up` surface never inlines the tuple
/// (`clippy::type_complexity`).
pub type FixtureRow = (u64, &'static str, Option<String>, Vec<u8>);

/// Independent transcript projection: one row per folded event.
/// Built separately from the headless reducer (payload lengths are
/// folded beside full bytes so both shape and content compare).
#[derive(Debug, Default)]
pub struct FixtureTranscript {
    /// `(sequence, kind tag, call, payload)` per folded event.
    pub rows: Vec<FixtureRow>,
}

impl ResyncReducer for FixtureTranscript {
    fn reducer_version() -> u32 {
        1
    }

    fn reduce(&mut self, event: &EventEnvelope) {
        let kind = match event.kind {
            EventKind::Message => "message",
            EventKind::CallAdmitted => "call-admitted",
            EventKind::CallSettled => "call-settled",
            EventKind::Usage => "usage",
            EventKind::Custom => "custom",
        };
        self.rows.push((
            event.sequence.get(),
            kind,
            event.call.as_ref().map(|c| c.as_str().to_string()),
            event.payload.clone(),
        ));
    }
}

/// Scripted decider for `Ask`-ruled tools: answers from a queue so
/// approve/refuse sequences are deterministic. Records every
/// request it saw for assertions.
#[derive(Debug, Default)]
pub struct ScriptedApprover {
    answers: std::collections::VecDeque<bool>,
    pub seen: Vec<String>,
}

impl ScriptedApprover {
    pub fn new(answers: Vec<bool>) -> Self {
        Self {
            answers: answers.into(),
            seen: Vec::new(),
        }
    }
}

impl Approver for ScriptedApprover {
    fn decide(&mut self, request: &ApprovalRequest<'_>) -> Result<bool, String> {
        self.seen.push(request.tool.to_string());
        self.answers
            .pop_front()
            .ok_or_else(|| "scripted approver out of answers".to_string())
    }
}

/// The fixture frontend: a session driver with its own
/// reducer, its own UI registry view, a scripted approval gate, and
/// cancellation observation — every surface through public
/// contracts only. The kind is a handshake parameter, not a fixed
/// property: the conformance suite drives Rpc and Tui peers through the
/// same contract and compares the facts they read.
pub struct FixtureFrontend {
    session: Session,
    negotiated: Negotiated,
    transcript: FixtureTranscript,
    ui: UiRegistry<'static>,
    gate: Option<ApprovalGate>,
}

impl FixtureFrontend {
    /// Opens a session directory and handshakes as Rpc with the full
    /// reader set. The membership set backs UI-contribution
    /// ownership checks.
    pub fn open(
        dir: &Path,
        session: SessionId,
        name: &str,
        members: BTreeSet<PluginId>,
    ) -> Result<Self, HostError> {
        Self::open_as(FrontendKind::Rpc, dir, session, name, members)
    }

    /// The same handshake, as an explicitly chosen kind. `open` is this
    /// with `Rpc`; a terminal peer is the same driver asked for
    /// `FrontendKind::Tui`, which is what makes the conformance
    /// comparison between them meaningful — one implementation, two
    /// declared kinds, identical contract facts.
    pub fn open_as(
        kind: FrontendKind,
        dir: &Path,
        session: SessionId,
        name: &str,
        members: BTreeSet<PluginId>,
    ) -> Result<Self, HostError> {
        let hello = FrontendHello {
            name: name.to_string(),
            kind,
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
            transcript: FixtureTranscript::default(),
            ui: UiRegistry::new(move |id| members.contains(id)),
            gate: None,
        })
    }

    /// The handshake echo: exact version, the kind asked for, full
    /// grant.
    pub fn negotiated(&self) -> &Negotiated {
        &self.negotiated
    }

    pub fn info(&self) -> Result<SessionInfo, HostError> {
        self.session.info()
    }

    pub fn replay(&self, after: Option<Sequence>) -> Result<ReplayResult, HostError> {
        self.session.replay(after)
    }

    /// Folds durable history through the fixture's own reducer and
    /// returns the report plus a snapshot of the transcript rows.
    pub fn catch_up(&mut self) -> Result<(CatchUpReport, Vec<FixtureRow>), HostError> {
        let report = self.session.catch_up(&mut self.transcript)?;
        Ok((report, self.transcript.rows.clone()))
    }

    pub fn join_live(&mut self, batch: &[SpineEvent]) -> Result<JoinReport, HostError> {
        self.session.join_live(&mut self.transcript, batch)
    }

    /// How far this frontend has consumed.
    pub fn consumed(&self) -> Option<Sequence> {
        self.session.consumed()
    }

    /// Registers one UI contribution owned by a member plugin.
    pub fn contrib_register(
        &mut self,
        plugin: PluginId,
        name: &str,
        kind: UiKind,
        spec: UiSpec,
    ) -> Result<(), frontend::contrib::UiError> {
        self.ui.register(plugin, name, kind, spec)
    }

    /// The host-owned projection for the kind this frontend actually
    /// negotiated. Rendering a hardcoded `Rpc` here would make the
    /// projection a claim about the driver rather than about the
    /// session: a terminal peer would be handed rows through a path
    /// that says "rpc" and the kind it declared would quietly stop
    /// mattering.
    pub fn contrib_view(&self) -> ModeView {
        self.ui.render(self.negotiated.kind)
    }

    /// Installs the approval gate this frontend answers through.
    pub fn install_gate(&mut self, gate: ApprovalGate) {
        self.gate = Some(gate);
    }

    /// Resolves one tool call through the installed gate.
    pub fn check_approval(
        &mut self,
        tool: &str,
        args: &[u8],
    ) -> Result<ApprovalGrant, ApprovalError> {
        self.gate
            .as_mut()
            .expect("gate installed before approval checks")
            .check(tool, args)
    }

    /// Approval audit log length (the gate persists nothing itself;
    /// the owner drains this into the journal).
    pub fn approval_log_len(&self) -> usize {
        self.gate
            .as_ref()
            .expect("gate installed before approval checks")
            .log()
            .len()
    }

    /// Triggers the cancel ladder on an observed session.
    pub fn trigger_cancel(&self, session: &CancelSession, drain: Duration) -> CancelReport {
        session.cancel(drain)
    }

    /// Currently `(queued, in-flight)` depth of an observed session.
    pub fn observe_pending(&self, session: &CancelSession) -> (usize, usize) {
        session.pending()
    }

    /// Recorded outcome of a settled unit, if any.
    pub fn observe_outcome(&self, session: &CancelSession, work: WorkId) -> Option<WorkOutcome> {
        session.outcome(work)
    }
}

impl core::fmt::Debug for FixtureFrontend {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("FixtureFrontend")
            .field("negotiated", &self.negotiated)
            .field("transcript_rows", &self.transcript.rows.len())
            .field("ui", &self.ui)
            .field("has_gate", &self.gate.is_some())
            .finish()
    }
}
