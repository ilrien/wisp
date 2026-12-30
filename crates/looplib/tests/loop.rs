//! Core agent loop: deterministic multi-turn runs, tool-error
//! settlement, cancellation to durable Unknown, restart numbering,
//! quota halt, and output bounds. No sleeps, no wall clock: the
//! scripted provider and executor answer from queues, and ordering is
//! proven by journal replay.

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{EventKind, SessionId};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunFact, RunOutcome, SessionPhase,
    ToolError, ToolExecutor, TURN_MARKER_SCHEMA,
};
use pluginapi::approval::{
    ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

fn session() -> SessionId {
    SessionId::new("s-loop").unwrap()
}

fn branch() -> corelib::BranchId {
    corelib::BranchId::new("b").unwrap()
}

#[derive(Debug)]
struct NullHandle;
impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "null".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn activate_ok() -> Activator {
    Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>))
}

fn registered(owner: &str, tools: &[&str]) -> Registry {
    use corelib::ids::PluginId;
    let mut registry = Registry::new();
    let contributions: Vec<Contribution> = tools
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: name.to_string(),
        })
        .collect();
    let staged = registry
        .stage(PluginId::new(owner).unwrap(), contributions)
        .expect("shapes are valid");
    let activators: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| activate_ok())
        .collect();
    registry.activate(staged, activators).expect("commits");
    registry
}

fn field(name: &str, kind: ParamKind) -> ParamField {
    ParamField {
        name: name.to_string(),
        kind,
    }
}

fn catalog() -> ToolCatalog {
    let registry = registered("p-tools", &["tool/read", "tool/write"]);
    ToolCatalog::build(
        &registry,
        vec![
            ToolDescriptor {
                name: "tool/read".to_string(),
                description: "reads".to_string(),
                params: ParamSchema {
                    required: vec![field("path", ParamKind::String)],
                    optional: vec![field("limit", ParamKind::Integer)],
                },
                shaping: Default::default(),
            },
            ToolDescriptor {
                name: "tool/write".to_string(),
                description: "writes".to_string(),
                params: ParamSchema {
                    required: vec![field("path", ParamKind::String)],
                    optional: vec![],
                },
                shaping: Default::default(),
            },
        ],
    )
    .expect("catalog builds")
}

fn allow_all() -> ApprovalPolicy {
    ApprovalPolicy::new(PolicyRule::Allow)
}

/// Deterministic provider: queued events, poll counter, no clock.
#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
    polls: usize,
    cancelled: bool,
}

impl ScriptedProvider {
    fn new(events: Vec<ProviderEvent>) -> Self {
        Self {
            events: events.into(),
            polls: 0,
            cancelled: false,
        }
    }
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.polls += 1;
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {
        self.cancelled = true;
    }
}

/// A provider whose queue outlives a run.
///
/// A fork happens *between* turns, so the turns on either side of it
/// need separate runs, and the queue has to survive the first one: a
/// provider that only answers once cannot show what a fork does to the
/// turn after it.
#[derive(Debug, Clone)]
struct SharedProvider {
    events: Arc<Mutex<VecDeque<ProviderEvent>>>,
}

impl SharedProvider {
    fn new() -> Self {
        Self {
            events: Arc::new(Mutex::new(VecDeque::new())),
        }
    }

    /// Queues the events the next run will answer with.
    fn push(&self, events: Vec<ProviderEvent>) {
        self.events.lock().expect("queue").extend(events);
    }
}

impl Provider for SharedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events
            .lock()
            .expect("queue")
            .pop_front()
            .unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {}
}

/// Deterministic executor: per-tool scripted outputs; optionally
/// cancels the loop when the named tool runs.
#[derive(Debug)]
struct ScriptedExecutor {
    outputs: HashMap<String, Result<Vec<u8>, ToolError>>,
    cancel_on: Vec<String>,
    calls: Vec<String>,
}

impl ScriptedExecutor {
    fn succeed(tools: &[&str], output: &[u8]) -> Self {
        Self {
            outputs: tools
                .iter()
                .map(|t| (t.to_string(), Ok(output.to_vec())))
                .collect(),
            cancel_on: vec![],
            calls: vec![],
        }
    }
}

impl ToolExecutor for ScriptedExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        self.calls.push(name.to_string());
        if self.cancel_on.contains(&name.to_string()) {
            ctx.cancel();
        }
        self.outputs
            .remove(name)
            .unwrap_or(Err(ToolError::Unavailable("not scripted")))
    }
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve19-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open_loop<P, E>(
    set_dir: &Path,
    budget: u64,
    config: LoopConfig,
    policy: ApprovalPolicy,
    executor: E,
    provider: P,
) -> AgentLoop<P, E>
where
    P: Provider,
    E: ToolExecutor,
{
    AgentLoop::open(
        set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: budget,
        },
        catalog(),
        policy,
        config,
        executor,
        provider,
    )
    .expect("loop opens")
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

fn read_args(tool: &str) -> Vec<u8> {
    format!(r#"{{"path": "{tool}-file"}}"#).into_bytes()
}

/// Reopens the journal read path after the loop drops: single-writer
/// released, history intact.
fn reopen(dir: &Path, budget: u64) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: budget,
        },
    )
    .expect("reopens")
    .0
}

fn replay_all(writer: &mut LockedSegmentWriter) -> Vec<(u64, String, Option<String>, Vec<u8>)> {
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                let kind = match event.kind {
                    EventKind::Message => "message",
                    EventKind::CallAdmitted => "admitted",
                    EventKind::CallSettled => "settled",
                    EventKind::Usage => "usage",
                    EventKind::Custom => "custom",
                };
                out.push((
                    event.sequence.get(),
                    kind.to_string(),
                    event.call.as_ref().map(|c| c.as_str().to_string()),
                    event.payload.clone(),
                ));
            }
            true
        })
        .expect("replay works");
    out
}

/// The markers' turn-and-outcome words, with the parent each one
/// names checked against the journal.
///
/// The first marker of a journal is a root, and in a linear journal
/// every later marker points at the marker before it. A fork's marker
/// points somewhere else, and that is the fork fixture's business.
#[test]
fn session_phase_facts_are_versioned_committed_and_ordered() {
    let dir = root("session-phase");
    let set_dir = dir.join("session.segments");
    let mut agent = open_loop(
        &set_dir,
        1 << 20,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&[], b"unused"),
        ScriptedProvider::new(Vec::new()),
    );
    let phases = [
        SessionPhase::Running,
        SessionPhase::WaitingForHuman,
        SessionPhase::Done,
        SessionPhase::Failed,
    ];
    for phase in phases {
        agent
            .append_session_phase(phase)
            .expect("the phase commits before returning");
    }
    drop(agent);

    let mut writer = reopen(&set_dir, 1 << 20);
    let records = replay_all(&mut writer);
    let observed: Vec<(u64, SessionPhase)> = records
        .iter()
        .filter_map(|(sequence, kind, _, payload)| {
            if kind == "custom" {
                SessionPhase::parse_payload(payload).map(|phase| (*sequence, phase))
            } else {
                None
            }
        })
        .collect();
    assert_eq!(
        observed,
        phases
            .iter()
            .enumerate()
            .map(|(index, phase)| (index as u64 + 1, *phase))
            .collect::<Vec<_>>(),
        "versioned phase facts keep their durable journal order"
    );
}

fn markers_with_parents(records: &[(u64, String, Option<String>, Vec<u8>)]) -> Vec<String> {
    let marker_seqs: Vec<u64> = records
        .iter()
        .filter(|(_, kind, _, payload)| {
            kind == "custom" && payload.starts_with(TURN_MARKER_SCHEMA.as_bytes())
        })
        .map(|(seq, _, _, _)| *seq)
        .collect();
    marker_bodies(records)
        .iter()
        .enumerate()
        .map(|(index, body)| {
            let (head, parent) = body.rsplit_once(" parent=").expect("a parent is named");
            let expected = match index {
                0 => "root".to_string(),
                _ => marker_seqs[index - 1].to_string(),
            };
            assert_eq!(parent, expected, "the marker names its parent: {body}");
            head.to_string()
        })
        .collect()
}

fn marker_bodies(records: &[(u64, String, Option<String>, Vec<u8>)]) -> Vec<String> {
    records
        .iter()
        .filter(|(_, kind, _, _)| kind == "custom")
        .map(|(_, _, _, payload)| {
            let body = payload
                .strip_prefix(TURN_MARKER_SCHEMA.as_bytes())
                .and_then(|b| b.strip_prefix(b"\n"))
                .expect("marker schema prefix");
            String::from_utf8(body.to_vec()).expect("marker is text")
        })
        .collect()
}

#[test]
fn multi_turn_run_settles_text_and_tool_calls_durably() {
    let dir = root("multi");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::TextChunk(b"hello".to_vec()),
        ProviderEvent::ToolCall {
            id: "c-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::TextChunk(b"bye".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read"], b"data"),
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 2);
    assert_eq!(report.calls_settled, 1);
    drop(loopy);

    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    // Dense from 1: text, intent, output, terminal, marker, text, marker.
    let seqs: Vec<u64> = records.iter().map(|(s, _, _, _)| *s).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4, 5, 6, 7]);
    let kinds: Vec<&str> = records.iter().map(|(_, k, _, _)| k.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["message", "admitted", "message", "settled", "custom", "message", "custom"]
    );
    assert_eq!(
        markers_with_parents(&records),
        vec![
            "turn=1 outcome=completed".to_string(),
            "turn=2 outcome=completed".to_string()
        ]
    );
}

/// One malformed provider call id fails that call, not the whole
/// turn: the id cannot name a journal frame, so the call settles
/// failed in the report and the run still closes Completed.
/// (Before, the invalid id halted the run as a writer error with
/// no terminal frame.)
#[test]
fn a_malformed_provider_call_id_fails_one_call_and_the_turn_continues() {
    let dir = root("badid");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "x".repeat(129),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::ToolCall {
            id: "c-2".to_string(),
            name: "tool/write".to_string(),
            args: read_args("b"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read", "tool/write"], b"wrote"),
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!((report.calls_failed, report.calls_settled), (1, 1));
    drop(loopy);

    // The malformed id cannot be a journal call key, but the failed
    // call still leaves a durable record: a run fact naming the raw
    // id, the tool, and the reason.
    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let mut found_fact = false;
    let mut found_settle = false;
    for (_, kind, _call, payload) in &records {
        if kind == "custom" && payload.starts_with(b"eve/run-fact-v0\n") {
            let body = &payload[b"eve/run-fact-v0\n".len()..];
            let fact =
                RunFact::parse(std::str::from_utf8(body).expect("fact text")).expect("parses");
            match fact {
                RunFact::Call {
                    call,
                    tool,
                    status,
                    reason,
                    ..
                } => {
                    if call.starts_with("xxx") && tool == "tool/read" {
                        assert_eq!(status, "failed");
                        assert_eq!(reason, "malformed call id");
                        found_fact = true;
                    }
                }
                RunFact::Approval { .. } => {}
            }
        }
        if kind == "settled" {
            found_settle = true;
        }
    }
    assert!(
        found_fact,
        "the rejected call's fact reaches the journal: {records:?}"
    );
    assert!(found_settle, "the valid call still settles: {records:?}");
}

#[test]
fn tool_error_closes_call_failed_and_turn_continues() {
    let dir = root("toolerr");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "c-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::ToolCall {
            id: "c-2".to_string(),
            name: "tool/write".to_string(),
            args: read_args("b"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut executor = ScriptedExecutor::succeed(&["tool/write"], b"wrote");
    executor.outputs.insert(
        "tool/read".to_string(),
        Err(ToolError::FailedWithOutput {
            reason: b"disk spat it out".to_vec(),
            output: b"checked the drive".to_vec(),
        }),
    );
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        executor,
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!((report.calls_failed, report.calls_settled), (1, 1));
    drop(loopy);

    // Both calls terminally closed: admitted×2, settled×2, Failed
    // discriminant (1) on c-1, Settled (0) on c-2.
    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let failed_output = records.iter().position(|(_, kind, call, payload)| {
        kind == "message" && call.as_deref() == Some("c-1") && payload == b"checked the drive"
    });
    let failed_settle = records.iter().position(|(_, kind, call, payload)| {
        kind == "settled"
            && call.as_deref() == Some("c-1")
            && payload.ends_with(b"disk spat it out")
    });
    assert!(failed_output.unwrap() < failed_settle.unwrap());
    let terminals: Vec<(String, u8)> = records
        .iter()
        .filter(|(_, k, _, _)| k == "settled")
        .map(|(_, _, call, payload)| (call.clone().unwrap(), payload[1]))
        .collect();
    assert_eq!(
        terminals,
        vec![("c-1".to_string(), 1), ("c-2".to_string(), 0)]
    );
}

#[test]
fn denied_and_schema_rejected_calls_journal_nothing() {
    let dir = root("denied");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "c-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::ToolCall {
            id: "c-2".to_string(),
            name: "tool/write".to_string(),
            args: br#"{"path": 7}"#.to_vec(),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let policy = ApprovalPolicy::new(PolicyRule::Deny);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        policy,
        ScriptedExecutor::succeed(&["tool/read", "tool/write"], b"x"),
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    // c-1 denied by policy, c-2 rejected by schema before policy.
    assert_eq!(report.calls_denied, 2);
    assert_eq!(report.calls_settled, 0);
    drop(loopy);

    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    // Only the turn marker: no intent, output, or terminal frames.
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].1, "custom");
}

#[test]
fn cancel_mid_call_settles_durable_unknown() {
    let dir = root("cancel");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "c-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut executor = ScriptedExecutor::succeed(&["tool/read"], b"too late");
    executor.cancel_on.push("tool/read".to_string());
    let cancel = Arc::new(AtomicBool::new(false));
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        executor,
        provider,
    )
    .with_shared_cancellation(Arc::clone(&cancel));
    let report = loopy.run(0).expect("run stops");
    assert!(
        cancel.load(Ordering::SeqCst),
        "executor shares the host latch"
    );
    assert_eq!(report.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(report.calls_unknown, 1);
    assert_eq!(report.turns_completed, 1);
    drop(loopy);

    // Durable Unknown terminal (discriminant 2), then a cancelled
    // marker: no phantom success anywhere.
    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let kinds: Vec<&str> = records.iter().map(|(_, k, _, _)| k.as_str()).collect();
    assert_eq!(kinds, vec!["admitted", "settled", "custom"]);
    assert_eq!(records[1].3[1], 2, "unknown discriminant");
    assert_eq!(records[1].3[4..], b"cancelled"[..]);
    assert_eq!(
        markers_with_parents(&records),
        vec!["turn=1 outcome=cancelled".to_string()]
    );
}

#[test]
fn cancel_before_run_never_polls_provider() {
    let dir = root("prepoll");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![ProviderEvent::RunEnd]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&[], b""),
        provider,
    );
    // Persistence is already open (constructor recovered); cancelling
    // now must stop the run before the first poll.
    loopy.cancel();
    loopy.cancel();
    let report = loopy.run(0).expect("cancel is terminal");
    assert_eq!(report.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(report.turns_completed, 0);
    drop(loopy);

    let writer = reopen(&set_dir, budget);
    assert!(writer.high_water().is_none(), "nothing journaled");
}

#[test]
fn restart_replays_markers_and_resumes_numbering() {
    let dir = root("restart");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let first = ScriptedProvider::new(vec![
        ProviderEvent::TextChunk(b"one".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::TextChunk(b"two".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let config = LoopConfig {
        max_turns: 1,
        ..generous()
    };
    let mut loop1 = open_loop(
        &set_dir,
        budget,
        config,
        allow_all(),
        ScriptedExecutor::succeed(&[], b""),
        first,
    );
    let report = loop1.run(0).expect("first run stops at limit");
    assert_eq!(report.outcome, Some(RunOutcome::TurnLimit));
    assert_eq!(report.turns_completed, 1);

    // Single-writer: a second opener fails loudly while loop1 lives.
    let second = AgentLoop::open(
        &set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: budget,
        },
        catalog(),
        allow_all(),
        generous(),
        ScriptedExecutor::succeed(&[], b""),
        ScriptedProvider::new(vec![]),
    );
    assert!(second.is_err(), "second writer refused");
    drop(loop1);

    // Reopen replays before polling: numbering resumes at turn 2.
    let resume = ScriptedProvider::new(vec![
        ProviderEvent::TextChunk(b"three".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loop2 = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&[], b""),
        resume,
    );
    assert_eq!(loop2.next_turn(), 2, "replay-before-poll numbering");
    let report = loop2.run(0).expect("resume completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    drop(loop2);

    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    assert_eq!(
        markers_with_parents(&records),
        vec![
            "turn=1 outcome=completed".to_string(),
            "turn=2 outcome=completed".to_string()
        ]
    );
    // text, marker, resumed text, resumed marker: dense across restart.
    let seqs: Vec<u64> = records.iter().map(|(s, _, _, _)| *s).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4]);
}

#[test]
fn output_bound_drops_chunk_whole_and_closes_turn() {
    let dir = root("bound");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let config = LoopConfig {
        max_turn_bytes: 10,
        ..generous()
    };
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::TextChunk(b"12345".to_vec()),
        ProviderEvent::TextChunk(b"67890".to_vec()),
        ProviderEvent::TextChunk(b"EXTRA".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        config,
        allow_all(),
        ScriptedExecutor::succeed(&[], b""),
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 2);
    drop(loopy);

    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let text: Vec<u8> = records
        .iter()
        .filter(|(_, k, c, _)| k == "message" && c.is_none())
        .flat_map(|(_, _, _, p)| p.clone())
        .collect();
    assert_eq!(text, b"1234567890", "only in-bound chunks journaled");
    assert_eq!(
        markers_with_parents(&records),
        vec![
            "turn=1 outcome=output-bound".to_string(),
            "turn=2 outcome=completed".to_string()
        ]
    );
}

#[test]
fn quota_exhaustion_halts_run_without_admitting() {
    let dir = root("quota");
    let set_dir = dir.join("run.segments");
    // Measure creation cost, then reopen with room for a marker (~4KiB
    // accounted) but not for a full call earmark (~25KiB): the
    // admission refuses before any external effect.
    let probe = reopen(&set_dir, 1 << 20);
    let creation_total = probe.quota_total();
    drop(probe);
    let budget = creation_total + 8 * 1024;
    assert!(budget < 1 << 20);

    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "c-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read"], b"data"),
        provider,
    );
    let report = loopy.run(0).expect("halt is a report, not an error");
    assert_eq!(report.outcome, Some(RunOutcome::QuotaExhausted));
    assert_eq!(report.calls_settled, 0);
    drop(loopy);

    // The refused call journaled nothing: no admitted frames, and the
    // executor never ran (open-loop proof via the report is backed by
    // the journal carrying no intent).
    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    assert!(
        records.iter().all(|(_, k, _, _)| k != "admitted"),
        "no intent journaled: {records:?}"
    );
}

/// A fork moves the session's tip: the turn after the fork descends
/// from the fork point, and the path the session left keeps its own
/// turn.
///
/// The journal is not rewritten. A branch keeps the abandoned path
/// rather than replacing it, so the tree the markers describe has two
/// branches and the one that was left is still reachable.
#[test]
fn a_fork_makes_the_next_turn_descend_from_an_earlier_marker() {
    let dir = root("fork");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = SharedProvider::new();
    provider.push(vec![
        ProviderEvent::TextChunk(b"one".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::TextChunk(b"two".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read"], b"data"),
        provider.clone(),
    );
    let report = loopy.run(0).expect("the first run completes");
    assert_eq!(report.turns_completed, 2, "two turns so far");

    let markers = loopy.turn_markers().expect("the markers read");
    assert_eq!(markers.len(), 2, "two markers: {markers:?}");
    assert_eq!(markers[0].parent, None, "the first turn is a root");
    assert_eq!(
        markers[1].parent,
        Some(markers[0].at),
        "the second turn descends from the first: {markers:?}"
    );
    let first = markers[0].at;

    // Fork from the first turn: the turn that follows descends from
    // it, and the turn that was on the path stays in the journal.
    loopy.fork_from(first).expect("the fork is taken");
    provider.push(vec![
        ProviderEvent::TextChunk(b"three".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let report = loopy.run(0).expect("the second run completes");
    assert_eq!(report.turns_completed, 1, "the fork's turn ran: {report:?}");

    let markers = loopy.turn_markers().expect("the markers read");
    assert_eq!(markers.len(), 3, "three markers: {markers:?}");
    assert_eq!(
        markers[2].parent,
        Some(first),
        "the turn after the fork descends from the fork point: {markers:?}"
    );
    assert_eq!(markers[2].turn, 3, "the turn keeps its own number");

    let tree = looplib::TurnTree::build(markers.clone());
    assert_eq!(
        tree.path_to(markers[2].at).len(),
        2,
        "the fork's path runs root to tip: {:?}",
        tree.path_to(markers[2].at)
    );
    assert_eq!(
        tree.path_to(markers[1].at).len(),
        2,
        "the abandoned path is still reachable: {:?}",
        tree.path_to(markers[1].at)
    );
    assert_eq!(
        tree.abandoned_by(markers[1].at, Some(markers[2].at)).len(),
        1,
        "forking back abandons the fork's own turn"
    );
}

/// A fork from a frame that is not a turn is refused.
///
/// A fork moves the session's tip to a *turn*: a frame that is not one
/// would put the branch somewhere the tree cannot describe, so the
/// refusal is by name rather than a shrug.
#[test]
fn a_fork_from_a_frame_that_is_not_a_turn_is_refused() {
    let dir = root("forknote");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = SharedProvider::new();
    provider.push(vec![
        ProviderEvent::TextChunk(b"one".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read"], b"data"),
        provider.clone(),
    );
    loopy.run(0).expect("the run completes");
    loopy
        .append_note(b"a note, not a turn")
        .expect("the note lands");
    let note_at = loopy.high_water().expect("the note has a sequence");
    let error = loopy
        .fork_from(note_at)
        .expect_err("a note is not a turn marker");
    assert!(
        matches!(error, looplib::ForkError::NotATurn(_)),
        "the refusal names the reason: {error:?}"
    );
    assert_eq!(
        loopy.turn_markers().expect("the markers read").len(),
        1,
        "the refused fork moved nothing"
    );
}

/// The summary of an abandoned branch is journalled where a reader
/// will find it.
///
/// The summary is the branch's own record of what it was doing. It is
/// a frame in the journal, not a line of the transcript, because the
/// transcript is what the session shows and the journal is what is
/// kept.
#[test]
fn the_summary_of_an_abandoned_branch_is_journalled() {
    let dir = root("abandoned");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = SharedProvider::new();
    provider.push(vec![
        ProviderEvent::TextChunk(b"one".to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read"], b"data"),
        provider.clone(),
    );
    loopy.run(0).expect("the run completes");
    loopy
        .append_abandoned_summary(
            "turns=1..1 count=1",
            b"turn 1 completed; you: the first line",
        )
        .expect("the summary lands");
    drop(loopy);

    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let summaries: Vec<String> = records
        .iter()
        .filter(|(_, kind, _, payload)| {
            kind == "custom" && payload.starts_with(looplib::ABANDONED_SCHEMA.as_bytes())
        })
        .map(|(_, _, _, payload)| {
            let body = payload
                .strip_prefix(looplib::ABANDONED_SCHEMA.as_bytes())
                .and_then(|body| body.strip_prefix(b"\n"))
                .expect("the schema prefix");
            String::from_utf8(body.to_vec()).expect("the summary is text")
        })
        .collect();
    assert_eq!(
        summaries,
        vec!["turns=1..1 count=1\nturn 1 completed; you: the first line".to_string()],
        "the summary says what the branch was doing: {summaries:?}"
    );
}

/// A malformed provider call id fails that call, not the whole turn —
/// even when the provider's arguments are large enough that the run
/// fact recording the failure would overflow its cap. The fact cuts
/// the arguments at a marked boundary instead of refusing to be
/// written, so the run still closes Completed and the valid call
/// still settles.
#[test]
fn a_malformed_provider_call_id_with_huge_arguments_fails_one_call() {
    let dir = root("badid-big");
    let set_dir = dir.join("run.segments");
    let budget = 1 << 20;
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            // A control byte in the id, the name and the arguments: a
            // control byte escapes to six bytes, so the bound has to
            // be measured on the escaped width or the fact overflows
            // the cap and aborts the run.
            // The same mix in all three fields: a control byte
            // escapes to six bytes and an emoji to four, so a width
            // table that counts either of them short overflows the
            // cap and the run fact cannot be written.
            id: "🙂\u{8}".repeat(4096),
            name: "🙂\u{8}".repeat(4096),
            args: "🙂\u{8}".repeat(4096).into_bytes(),
        },
        ProviderEvent::ToolCall {
            id: "c-2".to_string(),
            name: "tool/write".to_string(),
            args: read_args("b"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        budget,
        generous(),
        allow_all(),
        ScriptedExecutor::succeed(&["tool/read", "tool/write"], b"wrote"),
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!((report.calls_failed, report.calls_settled), (1, 1));
    drop(loopy);
    // The failed call's fact reaches the journal, with the arguments
    // cut at a marked boundary rather than dropped.
    let mut writer = reopen(&set_dir, budget);
    let records = replay_all(&mut writer);
    let mut found_fact = false;
    for (_, kind, _, payload) in &records {
        if kind == "custom" && payload.starts_with(b"eve/run-fact-v0\n") {
            let body = &payload[b"eve/run-fact-v0\n".len()..];
            let fact =
                RunFact::parse(std::str::from_utf8(body).expect("fact text")).expect("parses");
            if let RunFact::Call {
                call,
                tool,
                status,
                reason,
                arguments,
                ..
            } = fact
            {
                if call.starts_with('🙂') && tool.starts_with('🙂') {
                    assert_eq!(status, "failed");
                    assert_eq!(reason, "malformed call id");
                    assert!(
                        arguments.ends_with("...[cut]"),
                        "the arguments are cut at a marked boundary: {arguments}"
                    );
                    found_fact = true;
                }
            }
        }
    }
    assert!(
        found_fact,
        "the rejected call's fact reaches the journal: {records:?}"
    );
}

#[derive(Debug)]
struct CtxRecordingExecutor {
    seen: Arc<Mutex<Vec<Option<looplib::SessionContext>>>>,
}

impl ToolExecutor for CtxRecordingExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        _name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        self.seen
            .lock()
            .expect("record lock")
            .push(ctx.session().cloned());
        Ok(b"ok".to_vec())
    }
}

#[test]
fn dispatched_executor_ctx_carries_session_context_and_state_fact_round_trips() {
    let dir = root("state-context");
    let set_dir = dir.join("session.segments");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let provider = ScriptedProvider::new(vec![
        ProviderEvent::ToolCall {
            id: "call-1".to_string(),
            name: "tool/read".to_string(),
            args: read_args("a"),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ]);
    let mut loopy = open_loop(
        &set_dir,
        1 << 20,
        generous(),
        allow_all(),
        CtxRecordingExecutor {
            seen: Arc::clone(&seen),
        },
        provider,
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    let recorded = seen.lock().expect("record lock").clone();
    assert_eq!(recorded.len(), 1);
    let context = recorded[0]
        .clone()
        .expect("loop dispatch carries session context");
    assert_eq!(context.session, session());
    assert_eq!(context.branch, branch());
    assert_eq!(context.turn, 1);
    assert!(ExecutorCtx::for_tests().session().is_none());
    let fact = "{\"slot\":\"progress\",\"revision\":1,\"value\":{\"step\":1}}";
    loopy
        .append_state_set(fact.as_bytes())
        .expect("state fact commits");
    drop(loopy);
    let mut writer = reopen(&set_dir, 1 << 20);
    let records = replay_all(&mut writer);
    let found = records.iter().any(|(_, kind, _, payload)| {
        kind == "custom"
            && payload.as_slice() == format!("{}\n{fact}", looplib::STATE_SET_SCHEMA).as_bytes()
    });
    assert!(
        found,
        "state-set fact is journaled under its schema: {records:?}"
    );
}
