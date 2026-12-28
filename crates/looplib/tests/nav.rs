//! EVE-35 session navigation: restart parentage and branch fork ancestry.
//! Scripted provider/executor, no sleeps, no wall clock: ordering and
//! ancestry are proven by journal replay after each reopen.

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::AdmissionConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{BranchId, EventKind, SessionId};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, ToolError,
    ToolExecutor,
};
use pluginapi::approval::{
    ApprovalPolicy, ParamField, ParamKind, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

fn session() -> SessionId {
    SessionId::new("s-nav").unwrap()
}

fn branch(name: &str) -> BranchId {
    BranchId::new(name).unwrap()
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

#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl ScriptedProvider {
    fn new(events: Vec<ProviderEvent>) -> Self {
        Self {
            events: events.into(),
        }
    }
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {}
}

#[derive(Debug)]
struct ScriptedExecutor;
impl ToolExecutor for ScriptedExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        _name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        Err(ToolError::Unavailable("not scripted"))
    }
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve35-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open_loop(
    set_dir: &Path,
    branch: BranchId,
    provider: ScriptedProvider,
) -> AgentLoop<ScriptedProvider, ScriptedExecutor> {
    AgentLoop::open(
        set_dir,
        session(),
        branch,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 16,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        ScriptedExecutor,
        provider,
    )
    .expect("loop opens")
}

fn one_turn(word: &[u8]) -> ScriptedProvider {
    ScriptedProvider::new(vec![
        ProviderEvent::TextChunk(word.to_vec()),
        ProviderEvent::TurnEnd,
        ProviderEvent::RunEnd,
    ])
}

/// (sequence, branch, parent) across the whole session history.
fn ancestry(set_dir: &Path) -> Vec<(u64, String, Option<u64>)> {
    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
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
    .expect("reopens");
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if event.kind == EventKind::Message || event.kind == EventKind::Custom {
                    out.push((
                        event.sequence.get(),
                        event.branch.to_string(),
                        event.parent.map(|p| p.get()),
                    ));
                }
            }
            true
        })
        .expect("replay works");
    out
}

#[test]
fn restart_parents_second_run_onto_first_tail() {
    let dir = root("restart-parent");
    let set_dir = dir.join("run.segments");
    let mut loop1 = open_loop(&set_dir, branch("b"), one_turn(b"one"));
    let report = loop1.run(0).expect("first run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    drop(loop1);

    let mut loop2 = open_loop(&set_dir, branch("b"), one_turn(b"two"));
    assert_eq!(loop2.next_turn(), 2, "numbering resumes across restart");
    let report = loop2.run(0).expect("resume completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    drop(loop2);

    let chain = ancestry(&set_dir);
    assert_eq!(chain.len(), 4, "text+marker per run: {chain:?}");
    let seqs: Vec<u64> = chain.iter().map(|(s, _, _)| *s).collect();
    assert_eq!(seqs, vec![1, 2, 3, 4], "dense across restart");
    assert_eq!(chain[0].2, None, "session root has no parent");
    for window in chain.windows(2) {
        assert_eq!(
            window[1].2,
            Some(window[0].0),
            "every event parents onto its predecessor"
        );
    }
}

#[test]
fn fork_branch_roots_onto_old_tail() {
    let dir = root("fork");
    let set_dir = dir.join("run.segments");
    let mut loop1 = open_loop(&set_dir, branch("b"), one_turn(b"one"));
    loop1.run(0).expect("first run completes");
    drop(loop1);

    // Same session, new branch id: the documented v0 fork pattern.
    let mut loop2 = open_loop(&set_dir, branch("b2"), one_turn(b"two"));
    assert_eq!(
        loop2.next_turn(),
        2,
        "turns are session-wide, not per-branch"
    );
    loop2.run(0).expect("fork run completes");
    drop(loop2);

    let chain = ancestry(&set_dir);
    assert_eq!(chain.len(), 4, "text+marker per branch: {chain:?}");
    let seqs: Vec<u64> = chain.iter().map(|(s, _, _)| *s).collect();
    assert_eq!(
        seqs,
        vec![1, 2, 3, 4],
        "sequence is session-wide across branches"
    );
    let branches: Vec<&str> = chain.iter().map(|(_, b, _)| b.as_str()).collect();
    assert_eq!(branches, vec!["b", "b", "b2", "b2"]);
    assert_eq!(
        chain[2].2,
        Some(2),
        "new branch roots onto the old branch tail"
    );
}
