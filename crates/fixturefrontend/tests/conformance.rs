//! EVE-46 gate: one conformance suite, two independent frontends.
//! Every scenario runs against the default reference UI
//! (`HeadlessRunner`) and the fixture frontend (`FixtureFrontend`)
//! and asserts identical observable outcomes. Session control,
//! approval negotiation, cancellation, and lag/resync all pass on
//! both — replacement is proven at the contract seam.
//!
//! Journal setup below is test scaffolding (the same split
//! `host.rs` uses); the fixture library itself never names
//! `core`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::time::Duration;

use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId as CorePluginId, Sequence,
    SessionId,
};
use fixturefrontend::{FixtureFrontend, ScriptedApprover};
use frontend::contrib::{ModeView, UiKind, UiSpec};
use frontend::headless::{HeadlessRunner, TranscriptReducer};
use frontend::{
    CatchUpReport, FrontendKind, HostError, JoinReport, PluginId, ReplayResult, SessionInfo,
    SpineEvent, CONTRACT_VERSION,
};
use pluginapi::approval::{
    ApprovalDecision, ApprovalError, ApprovalGate, ApprovalPolicy, ParamField, ParamKind,
    ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use supervise::cancel::{CancelReport, CancelSession, WorkOutcome};
use supervise::{SuperviseConfig, Supervisor};

type Transcript = Vec<(u64, &'static str, Option<String>, Vec<u8>)>;

fn session() -> SessionId {
    SessionId::new("s-conform").unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve46-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn writer(set_dir: &Path) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .expect("writer opens")
    .0
}

fn envelope(seq: u64, text: &str) -> EventEnvelope {
    EventEnvelope {
        session: session(),
        branch: branch(),
        sequence: Sequence::new(seq).unwrap(),
        parent: if seq > 1 {
            Some(Sequence::new(seq - 1).unwrap())
        } else {
            None
        },
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: corelib::SchemaVersion::V0,
        payload: text.as_bytes().to_vec(),
    }
}

fn journal_message(writer: &mut LockedSegmentWriter, seq: u64, text: &str) -> EventEnvelope {
    let event = envelope(seq, text);
    writer
        .append(&encode_envelope(&event).into_bytes())
        .expect("append works");
    event
}

/// One conformance driver: the contract surface both frontends must
/// satisfy identically.
trait Driver {
    fn kind(&self) -> FrontendKind;
    fn version(&self) -> u32;
    fn info(&self) -> Result<SessionInfo, HostError>;
    fn replay(&self, after: Option<Sequence>) -> Result<ReplayResult, HostError>;
    fn catch_up(&mut self) -> Result<(CatchUpReport, Transcript), HostError>;
    fn join_live(&mut self, batch: &[SpineEvent]) -> Result<JoinReport, HostError>;
    fn consumed(&self) -> Option<Sequence>;
}

struct HeadlessDriver {
    runner: HeadlessRunner,
    transcript: TranscriptReducer,
}

impl HeadlessDriver {
    fn open(set_dir: &Path) -> Self {
        Self {
            runner: HeadlessRunner::open(set_dir, session(), "conform-headless")
                .expect("headless opens"),
            transcript: TranscriptReducer::default(),
        }
    }
}

impl HeadlessDriver {
    fn trigger_cancel(
        &self,
        session: &CancelSession,
        drain: Duration,
    ) -> supervise::cancel::CancelReport {
        session.cancel(drain)
    }

    fn observe_pending(&self, session: &CancelSession) -> (usize, usize) {
        session.pending()
    }

    fn observe_outcome(
        &self,
        session: &CancelSession,
        work: supervise::cancel::WorkId,
    ) -> Option<WorkOutcome> {
        session.outcome(work)
    }
}

impl Driver for HeadlessDriver {
    fn kind(&self) -> FrontendKind {
        self.runner.negotiated().kind
    }
    fn version(&self) -> u32 {
        self.runner.negotiated().contract_version
    }
    fn info(&self) -> Result<SessionInfo, HostError> {
        self.runner.info()
    }
    fn replay(&self, after: Option<Sequence>) -> Result<ReplayResult, HostError> {
        self.runner.replay(after)
    }
    fn catch_up(&mut self) -> Result<(CatchUpReport, Transcript), HostError> {
        let report = self.runner.catch_up(&mut self.transcript)?;
        Ok((report, self.transcript.transcript.clone()))
    }
    fn join_live(&mut self, batch: &[SpineEvent]) -> Result<JoinReport, HostError> {
        self.runner.join_live(&mut self.transcript, batch)
    }
    fn consumed(&self) -> Option<Sequence> {
        self.runner.consumed()
    }
}

struct FixtureDriver {
    frontend: FixtureFrontend,
}

impl FixtureDriver {
    fn open(set_dir: &Path) -> Self {
        Self::open_as(FrontendKind::Rpc, set_dir)
    }

    /// A fixture peer that declares `kind`. The driver is otherwise
    /// identical — same reducer, same registry, same contract calls —
    /// so a difference in the facts it reads is a difference in the
    /// contract, not in the implementation.
    fn open_as(kind: FrontendKind, set_dir: &Path) -> Self {
        Self {
            frontend: FixtureFrontend::open_as(
                kind,
                set_dir,
                session(),
                "conform-fixture",
                BTreeSet::from([PluginId::new("plug").unwrap()]),
            )
            .expect("fixture opens"),
        }
    }
}

impl Driver for FixtureDriver {
    fn kind(&self) -> FrontendKind {
        self.frontend.negotiated().kind
    }
    fn version(&self) -> u32 {
        self.frontend.negotiated().contract_version
    }
    fn info(&self) -> Result<SessionInfo, HostError> {
        self.frontend.info()
    }
    fn replay(&self, after: Option<Sequence>) -> Result<ReplayResult, HostError> {
        self.frontend.replay(after)
    }
    fn catch_up(&mut self) -> Result<(CatchUpReport, Transcript), HostError> {
        self.frontend.catch_up()
    }
    fn join_live(&mut self, batch: &[SpineEvent]) -> Result<JoinReport, HostError> {
        self.frontend.join_live(batch)
    }
    fn consumed(&self) -> Option<Sequence> {
        self.frontend.consumed()
    }
}

/// Shared session-control check: handshake echo, high-water, bounded
/// replay, catch-up, one live batch. Returns the transcript for
/// cross-driver equality.
fn check_control(driver: &mut impl Driver, expect_kind: FrontendKind) -> Transcript {
    assert_eq!(driver.kind(), expect_kind);
    assert_eq!(driver.version(), CONTRACT_VERSION, "version echoed");
    let info = driver.info().expect("info works");
    assert_eq!(info.high_water, Some(6));
    let replay = driver.replay(None).expect("replay works");
    assert!(!replay.truncated);
    assert_eq!(replay.events.len(), 6);
    let (report, rows) = driver.catch_up().expect("catch-up works");
    assert_eq!((report.applied, report.high_water), (6, Some(6)));
    assert_eq!(driver.consumed().map(|s| s.get()), Some(6));
    assert_eq!(rows.len(), 6);
    rows
}

#[test]
fn session_control_conformance() {
    let dir = root("control");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    for seq in 1..=6 {
        journal_message(&mut w, seq, &format!("m{seq}"));
    }
    w.commit().unwrap();

    let mut headless = HeadlessDriver::open(&set_dir);
    let mut fixture = FixtureDriver::open(&set_dir);
    // The terminal surface is driven through the same checks. The kind
    // is the only thing that differs, so the transcripts must not.
    let mut tui = FixtureDriver::open_as(FrontendKind::Tui, &set_dir);
    let headless_rows = check_control(&mut headless, FrontendKind::Headless);
    let fixture_rows = check_control(&mut fixture, FrontendKind::Rpc);
    let tui_rows = check_control(&mut tui, FrontendKind::Tui);
    // Different kinds, different implementations — identical facts.
    assert_eq!(headless_rows, fixture_rows);
    assert_eq!(
        tui_rows, fixture_rows,
        "a terminal peer reads exactly what an Rpc peer reads"
    );

    // One live batch lands identically on both.
    let live = envelope(7, "m7");
    let batch = vec![SpineEvent::Event(live)];
    let j1 = headless.join_live(&batch).expect("headless live");
    let j2 = fixture.join_live(&batch).expect("fixture live");
    assert_eq!((j1.applied, j2.applied), (1, 1));
    assert_eq!(headless.consumed().map(|s| s.get()), Some(7));
    assert_eq!(fixture.consumed().map(|s| s.get()), Some(7));
    drop(w);
}

#[derive(Debug)]
struct NoopResource;
impl Disposable for NoopResource {
    fn describe(&self) -> String {
        "test resource".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn boxed_activator() -> Activator {
    Box::new(|| Ok(Box::new(NoopResource) as Box<dyn Disposable>))
}

fn catalog() -> ToolCatalog {
    let mut registry = Registry::new();
    let id = CorePluginId::new("plug").unwrap();
    let staged = registry
        .stage(
            id,
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/echo".to_string(),
            }],
        )
        .expect("stage works");
    registry
        .activate(staged, vec![boxed_activator()])
        .expect("activate works");
    ToolCatalog::build(
        &registry,
        vec![ToolDescriptor {
            name: "tool/echo".to_string(),
            description: "echo".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "text".to_string(),
                    kind: ParamKind::String,
                }],
                optional: Vec::new(),
            },
            shaping: Default::default(),
        }],
    )
    .expect("catalog builds")
}

fn policy() -> ApprovalPolicy {
    ApprovalPolicy::new(PolicyRule::Ask)
}

#[test]
fn approval_negotiation_conformance() {
    let dir = root("approval");
    let set_dir = dir.join("s.segments");
    std::fs::create_dir_all(&set_dir).unwrap();

    // The fixture frontend answers through a scripted approver: an
    // approve records AllowedByAsk with a grant, a refuse records
    // DeniedByAsk, and the grant sticks for the session.
    let mut fixture = FixtureDriver::open(&set_dir);
    let mut gate = ApprovalGate::new(catalog(), policy());
    gate.set_approver(Box::new(ScriptedApprover::new(vec![true, false])));
    fixture.frontend.install_gate(gate);
    let grant = fixture
        .frontend
        .check_approval("tool/echo", b"{\"text\":\"hi\"}")
        .expect("approved");
    assert_eq!(grant.tool, "tool/echo");
    // Session approval: no second prompt, no approver call.
    let grant2 = fixture
        .frontend
        .check_approval("tool/echo", b"{\"text\":\"again\"}")
        .expect("session grant");
    assert_eq!(grant, grant2);
    assert_eq!(fixture.frontend.approval_log_len(), 2);

    // The headless reference denies Ask tools loudly: explicit
    // absence of a decider, never silent approval.
    let _headless = HeadlessDriver::open(&set_dir);
    let mut headless_gate = ApprovalGate::headless(catalog(), policy());
    let err = headless_gate
        .check("tool/echo", b"{\"text\":\"hi\"}")
        .unwrap_err();
    assert!(
        matches!(
            err,
            ApprovalError::Denied {
                decision: ApprovalDecision::DeniedHeadless,
                ..
            }
        ),
        "headless denies loudly: {err:?}"
    );

    // A refusing approver denies by name on the fixture side.
    let mut refusing = FixtureDriver::open(&set_dir);
    let mut gate = ApprovalGate::new(catalog(), policy());
    gate.set_approver(Box::new(ScriptedApprover::new(vec![false])));
    refusing.frontend.install_gate(gate);
    let err = refusing
        .frontend
        .check_approval("tool/echo", b"{\"text\":\"hi\"}")
        .unwrap_err();
    assert!(
        matches!(
            err,
            ApprovalError::Denied {
                decision: ApprovalDecision::DeniedByAsk,
                ..
            }
        ),
        "refusal denies by name: {err:?}"
    );
    // Unknown tools stay unknown on both gates.
    assert!(matches!(
        headless_gate.check("tool/nope", b"{}").unwrap_err(),
        ApprovalError::UnknownTool { .. }
    ));
}

fn supervise_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_millis(300),
        shutdown_grace: Duration::from_millis(200),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

fn child_bin() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-child"))
}

fn plugin_id() -> CorePluginId {
    CorePluginId::new("plug").unwrap()
}

#[test]
fn cancellation_conformance() {
    let dir = root("cancel");
    let set_dir = dir.join("s.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let headless = HeadlessDriver::open(&set_dir);
    let fixture = FixtureDriver::open(&set_dir);

    // Admitting to an unknown plugin is refused before any child.
    let session = CancelSession::new(Supervisor::new(supervise_config()));
    let err = session
        .admit(plugin_id(), "m".to_string(), Vec::new())
        .unwrap_err();
    assert!(
        matches!(err, supervise::cancel::CancelError::UnknownPlugin { .. }),
        "unknown plugin refused: {err:?}"
    );

    // Idle cancel is empty and idempotent, observed identically.
    let first = fixture
        .frontend
        .trigger_cancel(&session, Duration::from_millis(50));
    assert_eq!(first.settled_unstarted, 0);
    assert!(first.signalled.is_empty() && first.drained == 0);
    let second = session.cancel(Duration::from_millis(50));
    assert_eq!(second, CancelReport::default());
    assert_eq!(headless.observe_pending(&session), (0, 0));

    // A queued unit settles as never-started: known-absent effects,
    // identical report and outcome on both drivers. (A fresh session:
    // the idle cancel above closed the first one's admissions.)
    let session = CancelSession::new(Supervisor::new(supervise_config()));
    session
        .supervisor()
        .lock()
        .unwrap()
        .spawn(plugin_id(), &child_bin(), &[])
        .expect("child spawns");
    let work = session
        .admit(plugin_id(), "tool/echo".to_string(), Vec::new())
        .expect("admit works");
    assert_eq!(fixture.frontend.observe_pending(&session), (1, 0));
    let report = fixture
        .frontend
        .trigger_cancel(&session, Duration::from_millis(50));
    assert_eq!(report.settled_unstarted, 1);
    let expected = Some(WorkOutcome::CancelledBeforeStart);
    assert_eq!(fixture.frontend.observe_outcome(&session, work), expected);
    assert_eq!(headless.observe_outcome(&session, work), expected);

    // In-flight without a worker thread: claim, then cancel signals
    // the parked child and settles unknown after the bounded drain.
    let session2 = CancelSession::new(Supervisor::new(supervise_config()));
    session2
        .supervisor()
        .lock()
        .unwrap()
        .spawn(plugin_id(), &child_bin(), &[])
        .expect("child spawns");
    let work2 = session2
        .admit(plugin_id(), "tool/echo".to_string(), Vec::new())
        .expect("admit works");
    let claimed = session2.claim().expect("claim works");
    assert_eq!(fixture.frontend.observe_pending(&session2), (0, 1));
    let report2 = headless.trigger_cancel(&session2, Duration::from_millis(100));
    assert_eq!(report2.signalled, vec![work2]);
    let outcome = fixture.frontend.observe_outcome(&session2, work2);
    assert!(
        matches!(outcome, Some(WorkOutcome::UnknownAfterCancel { .. })),
        "parked child settles unknown: {outcome:?}"
    );
    assert_eq!(headless.observe_outcome(&session2, work2), outcome);
    drop(claimed);

    session.supervisor().lock().unwrap().shutdown_all();
    session2.supervisor().lock().unwrap().shutdown_all();
    let _ = (headless, fixture);
}

/// An independent frontend renders host UI contributions, and the
/// headless surface loses them explicitly.
///
/// The fixture has carried a full contribution path -- register, then
/// project through `ModeView` -- since it was written, and the design
/// doc says the fixture "renders UI contributions through the Rpc
/// projection". Nothing drove it: the four conformance scenarios cover
/// session reads, approval, cancellation, and lag/resync, and none
/// mentions contributions. So the one surface whose whole point is
/// *replacement* -- a third-party frontend standing in for the host's
/// own -- had no evidence, and a regression in the projection would
/// have passed the suite that is supposed to prove replacement.
///
/// The mode-dependent half is the point as much as the rows: an Rpc
/// frontend gets rows, a headless one gets `ModeView::Null`. That is
/// "explicit absence, never silent undefined", and it is asserted here
/// rather than assumed.
#[test]
fn ui_contribution_projection_conformance() {
    let dir = root("contrib");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    journal_message(&mut w, 1, "a turn so the session is not empty");
    w.commit().unwrap();

    let owner = corelib::ids::PluginId::new("ui-owner").unwrap();
    let mut members = std::collections::BTreeSet::new();
    members.insert(owner.clone());
    let mut frontend =
        FixtureFrontend::open(&set_dir, session(), "conform-contrib", members.clone())
            .expect("the fixture frontend opens");
    frontend
        .contrib_register(
            owner.clone(),
            "panel.inspect",
            UiKind::Panel,
            UiSpec {
                title: "Inspect".to_string(),
                body: b"inspect the tree".to_vec(),
            },
        )
        .expect("a member plugin registers a panel");

    // The Rpc projection: rows, in registration order, owned by the
    // registering plugin -- not a widget handle the host kept.
    match frontend.contrib_view() {
        ModeView::Rows(rows) => {
            assert_eq!(rows.len(), 1, "the registered contribution is projected");
            assert_eq!(rows[0].name, "panel.inspect");
            assert_eq!(rows[0].owner, owner);
        }
        other => panic!("an Rpc frontend must see rows, got {other:?}"),
    }

    // The projection follows the negotiated kind, not a hardcoded one.
    // A terminal peer runs the same registry and must reach the same
    // view through its own declared kind: if `contrib_view` still said
    // `Rpc` internally, a Tui frontend would be handed rows by a path
    // that claims to be a different surface, and the kind it
    // negotiated would quietly stop affecting anything.
    let mut tui_frontend = FixtureFrontend::open_as(
        FrontendKind::Tui,
        &set_dir,
        session(),
        "conform-tui",
        members.clone(),
    )
    .expect("a terminal peer opens the same way");
    assert_eq!(
        tui_frontend.negotiated().kind,
        FrontendKind::Tui,
        "the terminal peer really did negotiate as a terminal"
    );
    // Each frontend owns its own registry, so the terminal peer gets the
    // same contribution registered rather than inheriting the Rpc
    // peer's -- otherwise this would compare an empty registry against
    // a populated one and prove nothing.
    tui_frontend
        .contrib_register(
            owner.clone(),
            "panel.inspect",
            UiKind::Panel,
            UiSpec {
                title: "Inspect".to_string(),
                body: b"inspect the tree".to_vec(),
            },
        )
        .expect("the terminal peer registers the same contribution");
    assert_eq!(
        tui_frontend.contrib_view(),
        frontend.contrib_view(),
        "the same contributions project identically for a terminal peer"
    );

    // A non-member plugin cannot smuggle a contribution in: the
    // registry is bound to the member set, so this is refused rather
    // than projected and later "fixed" by a host that trusted it.
    let stranger = corelib::ids::PluginId::new("ui-stranger").unwrap();
    assert!(
        frontend
            .contrib_register(
                stranger,
                "panel.sneaky",
                UiKind::Panel,
                UiSpec {
                    title: "Sneaky".to_string(),
                    body: Vec::new(),
                },
            )
            .is_err(),
        "a plugin outside the member set cannot contribute UI"
    );
    match frontend.contrib_view() {
        ModeView::Rows(rows) => assert_eq!(rows.len(), 1, "the refused contribution is absent"),
        other => panic!("unexpected projection: {other:?}"),
    }

    // The headless surface loses contributions *explicitly*: the same
    // registry rendered as Headless is Null, not an empty row list that
    // reads like "there is nothing here".
    let mut headless_registry =
        frontend::contrib::UiRegistry::new(|id: &corelib::ids::PluginId| id.as_str() == "ui-owner");
    headless_registry
        .register(
            owner.clone(),
            "panel.inspect",
            UiKind::Panel,
            UiSpec {
                title: "Inspect".to_string(),
                body: b"inspect the tree".to_vec(),
            },
        )
        .expect("the same registration succeeds");
    assert_eq!(
        headless_registry.render(FrontendKind::Headless),
        ModeView::Null,
        "headless is explicit absence, not an empty projection"
    );
    assert!(
        matches!(
            headless_registry.render(FrontendKind::Rpc),
            ModeView::Rows(_)
        ),
        "while the same registry projects rows for an Rpc peer"
    );
    // The frozen TUI compatibility kind projects rows too: only the
    // headless kind has explicit absence. Asserted from a frontend
    // fixture's side here and from the registry's side in `mode_behavior`.
    assert!(
        matches!(
            headless_registry.render(FrontendKind::Tui),
            ModeView::Rows(_)
        ),
        "the TUI compatibility kind projects rows; absence is headless-only"
    );
    assert_eq!(
        headless_registry.render(FrontendKind::Tui),
        headless_registry.render(FrontendKind::Rpc),
        "the TUI compatibility projection matches Rpc byte-for-byte"
    );
    assert_eq!(
        frontend.contrib_view().version(),
        headless_registry.render(FrontendKind::Rpc).version(),
        "both frontends read the same schema version, so they can be replaced"
    );
}

#[test]
fn lag_resync_conformance() {
    let dir = root("lag");
    let set_dir = dir.join("s.segments");
    let mut w = writer(&set_dir);
    for seq in 1..=5 {
        journal_message(&mut w, seq, &format!("m{seq}"));
    }
    w.commit().unwrap();

    // Both readers lag behind the writer, then reconstruct.
    let mut headless = HeadlessDriver::open(&set_dir);
    let mut fixture = FixtureDriver::open(&set_dir);
    let (_, headless_rows) = headless.catch_up().expect("headless catches up");
    assert_eq!(headless_rows.len(), 5);
    // The writer advances while the fixture lags.
    for seq in 6..=8 {
        journal_message(&mut w, seq, &format!("m{seq}"));
    }
    w.commit().unwrap();
    let (report, fixture_rows) = fixture.catch_up().expect("fixture catches up");
    assert_eq!((report.applied, report.high_water), (8, Some(8)));
    let seqs: Vec<u64> = fixture_rows.iter().map(|(s, _, _, _)| *s).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 7, 8]);

    // A gapped live batch surfaces the resync refusal identically.
    let gapped = vec![SpineEvent::Lagged {
        dropped: 2,
        first_dropped: 9,
        last_dropped: 10,
    }];
    let h = headless.join_live(&gapped).expect("headless marks gap");
    let f = fixture.join_live(&gapped).expect("fixture marks gap");
    assert!(h.gap && f.gap);
    assert_eq!((h.applied, f.applied), (0, 0));

    // Convergence: the writer journals the dropped facts, both
    // readers fold them, transcripts agree byte-for-byte.
    for seq in 9..=10 {
        journal_message(&mut w, seq, &format!("m{seq}"));
    }
    w.commit().unwrap();
    let (_, headless_full) = headless.catch_up().expect("headless converges");
    let (_, fixture_full) = fixture.catch_up().expect("fixture converges");
    assert_eq!(headless_full, fixture_full);
    let seqs: Vec<u64> = fixture_full.iter().map(|(s, _, _, _)| *s).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    drop(w);
}
