//! M0 integration gate: the loop, persistence, headless consumer,
//! web-neutral view, quota ledger, and snapshot store wired together over real
//! session roots. Per-crate suites prove the seams; these tests prove
//! the wiring: shutdown drain in both cancel orders, the
//! loop→headless→web projection, quota exhaustion, and snapshot failure.
//! No sleeps; all waits are dealer-side (atomics, join, deadlines).

use corelib::journal::ReplayItem;
use corelib::quota::{QuotaConfig, QuotaLedger};
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::snapshots::{CoreResumeState, PublishOutcome, SnapshotConfig, SnapshotStore};
use corelib::writer::WriteMode;
use corelib::{BranchId, SessionId};
use frontend::view::{SessionView as ChatView, ToolStatus};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, ToolError,
    ToolExecutor,
};
use pluginapi::approval::{
    ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};

fn session(name: &str) -> SessionId {
    SessionId::new(name).unwrap()
}

fn branch() -> BranchId {
    BranchId::new("b").unwrap()
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-m0-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[derive(Debug)]
struct NullHandle;
impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "m0".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn catalog() -> ToolCatalog {
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            corelib::ids::PluginId::new("p-tools").unwrap(),
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: "tool/read".to_string(),
            }],
        )
        .expect("shapes are valid");
    let activators: Vec<Activator> = vec![Box::new(move || {
        Ok(Box::new(NullHandle) as Box<dyn Disposable>)
    })];
    registry.activate(staged, activators).expect("commits");
    ToolCatalog::build(
        &registry,
        vec![ToolDescriptor {
            name: "tool/read".to_string(),
            description: "reads".to_string(),
            params: ParamSchema {
                required: vec![ParamField {
                    name: "path".to_string(),
                    kind: ParamKind::String,
                }],
                optional: vec![],
            },
            shaping: Default::default(),
        }],
    )
    .expect("catalog builds")
}

fn generous() -> LoopConfig {
    LoopConfig {
        max_turns: 16,
        max_turn_bytes: 1 << 20,
        admission: AdmissionConfig {
            max_output_bytes: 1024,
        },
    }
}

fn segment() -> SegmentConfig {
    SegmentConfig {
        max_segment_bytes: 1 << 20,
    }
}

/// Deterministic provider: queued events, then `RunEnd`.
#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }
    fn cancel(&mut self) {}
}

fn demo_stream() -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextChunk(b"m0 gate run".to_vec()),
        ProviderEvent::ToolCall {
            id: "call-1".to_string(),
            name: "tool/read".to_string(),
            args: br#"{"path": "demo"}"#.to_vec(),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]
}

/// Deterministic executor: scripted outputs, optional in-band cancel.
#[derive(Debug)]
struct ScriptedExecutor {
    outputs: HashMap<String, Result<Vec<u8>, ToolError>>,
    cancel_on: Vec<String>,
}

impl ToolExecutor for ScriptedExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        if self.cancel_on.contains(&name.to_string()) {
            ctx.cancel();
        }
        self.outputs
            .remove(name)
            .unwrap_or(Err(ToolError::Unavailable("not scripted")))
    }
}

fn succeed_executor() -> ScriptedExecutor {
    ScriptedExecutor {
        outputs: [("tool/read".to_string(), Ok(b"gate-bytes".to_vec()))].into(),
        cancel_on: vec![],
    }
}

fn open_loop<P: Provider, E: ToolExecutor>(
    set_dir: &Path,
    session: SessionId,
    budget: u64,
    config: LoopConfig,
    executor: E,
    provider: P,
) -> AgentLoop<P, E> {
    AgentLoop::open(
        set_dir,
        session,
        branch(),
        segment(),
        QuotaConfig {
            budget_bytes: budget,
        },
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow),
        config,
        executor,
        provider,
    )
    .expect("loop opens")
}

fn reopen(root: &Path, session: &SessionId, budget: u64) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        &root.join("segments"),
        session.clone(),
        WriteMode::Strict,
        segment(),
        QuotaConfig {
            budget_bytes: budget,
        },
    )
    .expect("reopens")
    .0
}

/// Dense payloads in replay order after reopen.
fn replay_texts(writer: &mut LockedSegmentWriter) -> Vec<(u64, Vec<u8>)> {
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                out.push((event.sequence.get(), event.payload.clone()));
            }
            true
        })
        .expect("replay works");
    out
}

fn assert_dense(records: &[(u64, Vec<u8>)]) {
    for (index, (sequence, _)) in records.iter().enumerate() {
        assert_eq!(*sequence, index as u64 + 1, "history stays dense");
    }
}

/// Gate (g), order A: in-band cancellation drains through the cancel
/// ladder, then persistence closes. Reopen must show dense history
/// with the cancelled call settled durable-unknown.
#[test]
fn shutdown_drain_in_band_cancel_then_close() {
    let root = root("drain-a");
    let session = session("s-drain-a");
    let mut agent_loop = open_loop(
        &root.join("segments"),
        session.clone(),
        1 << 26,
        generous(),
        ScriptedExecutor {
            outputs: HashMap::new(),
            cancel_on: vec!["tool/read".to_string()],
        },
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Cancelled));
    drop(agent_loop);

    let mut writer = reopen(&root, &session, 1 << 26);
    let records = replay_texts(&mut writer);
    assert!(!records.is_empty(), "acknowledged prefix survives");
    assert_dense(&records);
    let high = writer.high_water().expect("high-water set");
    assert_eq!(high.get(), records.len() as u64);
}

/// Gate (g), order B: persistence closes under a live stream. The run
/// stops at the turn limit with provider events still queued (never
/// admitted, never dispatched); close and reopen must show only the
/// committed dense prefix.
#[test]
fn shutdown_drain_turn_limit_abandon_then_close() {
    let root = root("drain-b");
    let session = session("s-drain-b");
    // Two turns scripted, one turn allowed: the second turn's events
    // are never polled.
    let mut stream = demo_stream();
    stream.pop();
    stream.extend(demo_stream());
    let mut config = generous();
    config.max_turns = 1;
    let mut agent_loop = open_loop(
        &root.join("segments"),
        session.clone(),
        1 << 26,
        config,
        succeed_executor(),
        ScriptedProvider {
            events: stream.into(),
        },
    );
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::TurnLimit));
    assert_eq!(report.turns_completed, 1);
    drop(agent_loop);

    let mut writer = reopen(&root, &session, 1 << 26);
    let records = replay_texts(&mut writer);
    assert_dense(&records);
    // Exactly one committed turn: text, admission, settlement, marker.
    assert!(records.len() >= 4, "committed prefix survives");
    let high = writer.high_water().expect("high-water set");
    assert_eq!(high.get(), records.len() as u64);
    drop(writer);
    // The abandoned stream resumes cleanly on reopen: a fresh run
    // continues the dense sequence.
    let mut again = open_loop(
        &root.join("segments"),
        session.clone(),
        1 << 26,
        generous(),
        succeed_executor(),
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    let second = again.run(0).expect("run returns");
    assert_eq!(second.outcome, Some(RunOutcome::Completed));
    assert_eq!(again.next_turn(), 3);
}

/// Gates (d)(i) end to end: the loop journals, the headless reference
/// consumer replays read-only, and the web-neutral view projects the same
/// events an uninterrupted live consumer would apply.
#[test]
fn loop_headless_web_chain_matches() {
    let root = root("chain");
    let session = session("s-chain");
    let mut agent_loop = open_loop(
        &root.join("segments"),
        session.clone(),
        1 << 26,
        generous(),
        succeed_executor(),
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.calls_settled, 1);
    drop(agent_loop);

    // Read-only replay through the public frontend contract.
    let runner = frontend::headless::HeadlessRunner::open(&root.join("segments"), session, "m0")
        .expect("headless opens");
    let replay = runner.replay(None).expect("replay works");
    assert!(!replay.truncated);
    assert_eq!(replay.events.len(), 5);

    // The web-neutral view projects every replayed event without loss.
    let mut view = ChatView::new();
    for event in &replay.events {
        view.apply_event(event);
    }
    // Message text, tool activity, and the turn marker all land.
    let mut seen_text = false;
    let mut seen_tool = false;
    let mut seen_marker = false;
    for line in view.lines() {
        if line.text.contains("m0 gate run") {
            seen_text = true;
        }
        if line.text.contains("custom: ") {
            seen_marker = true;
        }
    }
    for tool in view.tools() {
        // The view is lossy-opaque: the strip keys on the call id;
        // settlement detail arrives via set_tool from a live driver.
        if tool.name == "call-1" && tool.status == ToolStatus::Done {
            seen_tool = true;
        }
    }
    assert!(seen_text && seen_tool && seen_marker);

    // The same durable events project into the transport-neutral view.
    assert!(view.copy_text().contains("m0 gate run"));
}

/// Gates (j)(l) wired: a small budget exhausts mid-run, new admissions
/// stop, and read-only replay still works with usage inside budget.
#[test]
fn quota_gate_stops_admissions_and_replay_survives() {
    let root = root("quota");
    let session = session("s-quota");
    // Five frames at >=4352 accounted bytes each cannot fit 16384.
    let budget = 16384u64;
    let mut agent_loop = open_loop(
        &root.join("segments"),
        session.clone(),
        budget,
        generous(),
        succeed_executor(),
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::QuotaExhausted));
    drop(agent_loop);

    let mut writer = reopen(&root, &session, budget);
    assert!(
        writer.quota_total() <= budget,
        "accounted bytes plus reservations never exceed Q"
    );
    let records = replay_texts(&mut writer);
    assert_dense(&records);
    drop(writer);
    // A fresh run admits nothing new.
    let mut again = open_loop(
        &root.join("segments"),
        session.clone(),
        budget,
        generous(),
        succeed_executor(),
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    let second = again.run(0).expect("run returns");
    assert_eq!(second.outcome, Some(RunOutcome::QuotaExhausted));
    drop(again);
    // Saturation stops new work instead of dropping acknowledged
    // facts: at most one more turn fits, history stays dense.
    let mut writer = reopen(&root, &session, budget);
    let after = replay_texts(&mut writer);
    assert_dense(&after);
    assert!(after.len() <= records.len() + 5, "growth stays bounded");
    let high = writer.high_water().expect("high-water set");
    assert_eq!(high.get(), after.len() as u64);
    assert!(writer.quota_total() <= budget);
}

/// Gate (k) wired: an oversize snapshot skips before any I/O and the
/// prior durable journal still reconstructs acknowledged state.
#[test]
fn snapshot_oversize_gate_leaves_journal_intact() {
    let root = root("snap");
    let session = session("s-snap");
    let mut agent_loop = open_loop(
        &root.join("segments"),
        session.clone(),
        1 << 26,
        generous(),
        succeed_executor(),
        ScriptedProvider {
            events: demo_stream().into(),
        },
    );
    agent_loop.run(0).expect("run returns");
    drop(agent_loop);

    let store = SnapshotStore::open(&root.join("core.snapshots")).expect("store opens");
    let mut ledger = QuotaLedger::scan(
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        &root,
    )
    .expect("ledger scans");
    let state = CoreResumeState {
        covered: corelib::Sequence::new(5).unwrap(),
        calls: (0..8u32)
            .map(|n| corelib::snapshots::SnapshotCall {
                id: corelib::CallId::new(format!("call-{n}")).unwrap(),
                branch: branch(),
                outcome: corelib::segments::CallOutcome::Settled,
            })
            .collect(),
        relaxed: false,
    };
    let outcome = store
        .publish(
            &state,
            &session,
            &branch(),
            SnapshotConfig {
                max_snapshot_bytes: 8,
            },
            &mut ledger,
        )
        .expect("publish returns");
    assert!(
        matches!(outcome, PublishOutcome::SkippedOversize { .. }),
        "oversize skips before I/O, got {outcome:?}"
    );
    assert!(
        !root.join("core.snapshots/snap-000005.snap").exists(),
        "no snapshot file written"
    );
    let mut writer = reopen(&root, &session, 1 << 26);
    let records = replay_texts(&mut writer);
    assert_eq!(records.len(), 5, "journal reconstructs all five facts");
    assert_dense(&records);
}
