//! EVE-36 bounded context: the named range, branch context, failed
//! compaction, resume provenance, and journal-intact proofs. Scripted
//! provider/executor, no sleeps: every claim is proven by journal replay.
//!
//! The host names the range and the loop covers it. There is no budget
//! inside the loop on purpose: the host measured the conversation the
//! model reads, so it knows which turns do not fit the model's window,
//! and a second measure inside the loop would be a second truth about
//! the model's context that drifts from the first.

use corelib::context::ContextEvent;
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{BranchId, EventKind, SessionId};
use looplib::{
    AgentLoop, CallUsage, CompactPolicy, ExecutorCtx, LoopConfig, Provider, ProviderEvent,
    RunOutcome, SummaryFailure, SummaryKind, SummaryOutcome, ToolError, ToolExecutor,
    COMPACTION_SCHEMA,
};
use pluginapi::approval::{ApprovalPolicy, PolicyRule, ToolCatalog};
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn session() -> SessionId {
    SessionId::new("s-compact").unwrap()
}

fn branch(name: &str) -> BranchId {
    BranchId::new(name).unwrap()
}

fn seq(value: u64) -> corelib::Sequence {
    corelib::Sequence::new(value).expect("a sequence")
}

fn catalog() -> ToolCatalog {
    ToolCatalog::build(&pluginapi::registry::Registry::new(), vec![]).expect("empty catalog builds")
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

/// The sequences the policy was handed, one list per pass.
type Covered = Rc<RefCell<Vec<Vec<u64>>>>;

/// Policy that journals a fixed summary and records what it covered.
#[derive(Debug, Default)]
struct ScriptPolicy {
    covered: Covered,
}

impl CompactPolicy for ScriptPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        self.covered
            .borrow_mut()
            .push(covered.iter().map(|e| e.sequence.get()).collect());
        Ok(SummaryOutcome {
            summary: b"covered history summarized".to_vec(),
            usage: None,
        })
    }
}

/// Policy that always fails: compaction must never block the loop.
#[derive(Debug, Default)]
struct FailPolicy;

impl CompactPolicy for FailPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        _covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        Err("hook down".to_string().into())
    }
}

/// Policy returning an oversize summary: must fail closed, never a
/// truncated provenance claim.
#[derive(Debug, Default)]
struct BigPolicy;

impl CompactPolicy for BigPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        _covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        Ok(SummaryOutcome {
            summary: vec![b'x'; 4096],
            usage: None,
        })
    }
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve36-{name}-{}-{}",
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
    policy: Box<dyn CompactPolicy>,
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
    .with_compaction(policy)
    .expect("compaction attaches")
}

fn turns(words: &[&[u8]]) -> ScriptedProvider {
    let mut events = Vec::new();
    for word in words {
        events.push(ProviderEvent::TextChunk(word.to_vec()));
        events.push(ProviderEvent::TurnEnd);
    }
    events.push(ProviderEvent::RunEnd);
    ScriptedProvider::new(events)
}

/// Full history record: sequence, kind tag, branch, parent, payload.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Record {
    seq: u64,
    kind: String,
    branch: String,
    parent: Option<u64>,
    payload: Vec<u8>,
}

/// Full history oldest-first.
fn replay_all(set_dir: &Path) -> Vec<Record> {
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
                let kind = match event.kind {
                    EventKind::Message => "message",
                    EventKind::CallAdmitted => "admitted",
                    EventKind::CallSettled => "settled",
                    EventKind::Usage => "usage",
                    EventKind::Custom => {
                        if event.payload.starts_with(COMPACTION_SCHEMA.as_bytes()) {
                            "summary"
                        } else {
                            "custom"
                        }
                    }
                };
                out.push(Record {
                    seq: event.sequence.get(),
                    kind: kind.to_string(),
                    branch: event.branch.to_string(),
                    parent: event.parent.map(|p| p.get()),
                    payload: event.payload.clone(),
                });
            }
            true
        })
        .expect("replay works");
    out
}

fn assert_dense_chain(records: &[Record]) {
    let seqs: Vec<u64> = records.iter().map(|r| r.seq).collect();
    let expected: Vec<u64> = (1..=records.len() as u64).collect();
    assert_eq!(seqs, expected, "sequences stay dense: {seqs:?}");
    assert_eq!(records[0].parent, None, "session root has no parent");
    for window in records.windows(2) {
        assert_eq!(
            window[1].parent,
            Some(window[0].seq),
            "parent chain intact across compaction"
        );
    }
}

/// The named range is covered by one summary, and the history grows
/// only.
#[test]
fn a_named_range_is_covered_by_one_summary() {
    let dir = root("oversize");
    let set_dir = dir.join("run.segments");
    let big = vec![b'z'; 500];
    let policy = ScriptPolicy::default();
    let covered = policy.covered.clone();
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(policy),
        turns(&[b"small", &big]),
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 2);
    // The host names the range the model is losing.
    let compact = loopy.compact_range(seq(1), seq(4)).expect("the pass runs");
    assert_eq!(compact.done, 1, "the named range compacts once");
    assert_eq!(compact.failed, 0);
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let kinds: Vec<&str> = records.iter().map(|r| r.kind.as_str()).collect();
    assert_eq!(
        kinds,
        vec!["message", "custom", "message", "custom", "summary"],
        "history only grows: text, markers, plus one summary"
    );
    let huge = records
        .iter()
        .find(|r| r.kind == "message" && r.payload.len() == 500)
        .expect("oversized input journaled whole, never truncated");
    assert_eq!(huge.payload.len(), 500);
    assert_eq!(
        covered.borrow().clone(),
        vec![vec![1, 3]],
        "the two things said were covered, and the markers were not"
    );
}

/// A failing policy costs the session its summary and nothing else.
#[test]
fn a_failed_compaction_leaves_the_history_intact() {
    let dir = root("fail");
    let set_dir = dir.join("run.segments");
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(FailPolicy),
        turns(&[b"one", b"two", b"three"]),
    );
    let report = loopy.run(0).expect("run completes despite hook failure");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 3);
    let compact = loopy.compact_range(seq(1), seq(6)).expect("the pass runs");
    assert_eq!(compact.done, 0, "nothing journaled on failure");
    assert_eq!(compact.failed, 1, "the failure is counted");
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    assert!(
        !records.iter().any(|r| r.kind == "summary"),
        "failed hooks journal no summaries"
    );
    assert_eq!(
        records.len(),
        6,
        "three texts plus three markers, nothing else"
    );
}

/// An oversize summary fails closed rather than journaling a
/// truncated provenance claim.
#[test]
fn an_oversize_summary_fails_closed() {
    let dir = root("bigsummary");
    let set_dir = dir.join("run.segments");
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(BigPolicy),
        turns(&[b"one", b"two"]),
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    let compact = loopy.compact_range(seq(1), seq(4)).expect("the pass runs");
    assert_eq!(compact.done, 0, "oversize summary never journals");
    assert_eq!(compact.failed, 1);
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    assert!(
        !records.iter().any(|r| r.kind == "summary"),
        "no truncated provenance claim"
    );
}

fn summary_ranges(records: &[Record]) -> Vec<(u64, u64)> {
    let mut ranges = Vec::new();
    for record in records {
        if record.kind == "summary" {
            let text = std::str::from_utf8(&record.payload).expect("summary is text");
            let header = text.lines().nth(1).expect("summary has a header");
            let (mut first, mut last) = (0, 0);
            for field in header.split(' ') {
                if let Some(v) = field.strip_prefix("first=") {
                    first = v.parse().expect("first parses");
                }
                if let Some(v) = field.strip_prefix("last=") {
                    last = v.parse().expect("last parses");
                }
            }
            ranges.push((first, last));
        }
    }
    ranges
}

/// A range that is already covered is not covered twice.
#[test]
fn a_covered_range_is_never_covered_twice() {
    let dir = root("resume");
    let set_dir = dir.join("run.segments");
    let mut loop1 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"one", b"two"]),
    );
    loop1.run(0).expect("first run completes");
    let compact = loop1
        .compact_range(seq(1), seq(4))
        .expect("the first pass runs");
    assert_eq!(compact.done, 1);
    drop(loop1);

    let mut loop2 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"three"]),
    );
    let report = loop2.run(0).expect("resume completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    let again = loop2
        .compact_range(seq(1), seq(4))
        .expect("the second pass runs");
    assert_eq!(again.done, 0, "provenanced range never re-compacts");
    let fresh = loop2
        .compact_range(seq(5), seq(6))
        .expect("the new tail compacts");
    assert_eq!(fresh.done, 1, "only the new tail compacts");
    drop(loop2);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let ranges = summary_ranges(&records);
    assert_eq!(ranges.len(), 2, "exactly two summaries journaled");
    assert!(
        ranges[0].1 < ranges[1].0,
        "provenanced range never re-covered: {ranges:?}"
    );
}

/// Policy that records the summary it was handed and writes one that
/// carries it forward.
#[derive(Debug, Clone, Default)]
struct CarryPolicy {
    seen: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl CompactPolicy for CarryPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        _covered: &[ContextEvent],
        _detail: &[u8],
        previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        self.seen.borrow_mut().push(previous.to_vec());
        let mut summary = b"account: ".to_vec();
        summary.extend_from_slice(previous);
        Ok(SummaryOutcome {
            summary,
            usage: None,
        })
    }
}

/// The summary so far is handed to the policy, so the account grows
/// instead of restarting.
///
/// Each pass covers only the slice that fell out this time. A policy
/// that writes prose has to be given the earlier summary, or the
/// summary describes one turn instead of the session.
#[test]
fn the_previous_summary_is_handed_to_the_policy() {
    let dir = root("carry");
    let set_dir = dir.join("run.segments");
    let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(CarryPolicy {
            seen: Rc::clone(&seen),
        }),
        turns(&[b"one", b"two"]),
    );
    loopy.run(0).expect("first run completes");
    let first = loopy
        .compact_range(seq(1), seq(2))
        .expect("the first pass runs");
    assert_eq!(first.done, 1, "the first pass compacts");
    let second = loopy
        .compact_range(seq(3), seq(4))
        .expect("the second pass runs");
    assert_eq!(second.done, 1, "the second pass compacts");
    drop(loopy);

    let seen = seen.borrow();
    assert_eq!(seen.len(), 2, "the policy was asked twice: {seen:?}");
    assert!(
        seen[0].is_empty(),
        "the first pass has no summary to carry: {seen:?}"
    );
    assert!(
        seen[1].starts_with(b"account: "),
        "the second pass is handed the first summary: {seen:?}"
    );
}

/// A resumed session's policy is handed the summary the journal kept.
///
/// The account is durable: a session that restarts does not restart the
/// story, it continues it.
#[test]
fn a_resumed_policy_is_handed_the_journalled_summary() {
    let dir = root("carry-resume");
    let set_dir = dir.join("run.segments");
    let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
    let mut loop1 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(CarryPolicy {
            seen: Rc::clone(&seen),
        }),
        turns(&[b"one", b"two"]),
    );
    loop1.run(0).expect("first run completes");
    let first = loop1
        .compact_range(seq(1), seq(4))
        .expect("the first pass runs");
    assert_eq!(first.done, 1, "the first pass compacts");
    drop(loop1);

    let mut loop2 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(CarryPolicy {
            seen: Rc::clone(&seen),
        }),
        turns(&[b"three"]),
    );
    loop2.run(0).expect("resume completes");
    let second = loop2
        .compact_range(seq(5), seq(6))
        .expect("the resumed pass runs");
    assert_eq!(second.done, 1, "the resumed pass compacts");
    drop(loop2);

    let seen = seen.borrow();
    let last = seen.last().expect("the policy was asked");
    assert!(
        last.starts_with(b"account: "),
        "the resumed policy was handed the journalled summary: {seen:?}"
    );
}

/// Policy that writes a ledger: a coverage record, not an account.
///
/// A ledger reads nothing, so it covers the whole range it is given.
#[derive(Debug, Clone, Default)]
struct LedgerPolicy {
    seen: Rc<RefCell<Vec<Vec<u8>>>>,
}

impl CompactPolicy for LedgerPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Ledger
    }

    fn detail_cap(&self) -> Option<u64> {
        None
    }

    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        _detail: &[u8],
        previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        self.seen.borrow_mut().push(previous.to_vec());
        let bytes: u64 = covered.iter().map(|event| event.bytes).sum();
        Ok(SummaryOutcome {
            summary: format!(
                "factual coverage: {} event(s), {bytes} byte(s)",
                covered.len()
            )
            .into_bytes(),
            usage: None,
        })
    }
}

/// A ledger is not carried forward.
///
/// It says how much was elided and nothing about what, so there is
/// nothing in it to carry: the next account starts from the history,
/// not from a count.
#[test]
fn a_ledger_is_not_carried_forward() {
    let dir = root("ledger-carry");
    let set_dir = dir.join("run.segments");
    let seen: Rc<RefCell<Vec<Vec<u8>>>> = Rc::new(RefCell::new(Vec::new()));
    let mut loop1 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(LedgerPolicy {
            seen: Rc::clone(&seen),
        }),
        turns(&[b"one", b"two"]),
    );
    loop1.run(0).expect("first run completes");
    let first = loop1
        .compact_range(seq(1), seq(4))
        .expect("the first pass runs");
    assert_eq!(first.done, 1, "the first pass compacts");
    drop(loop1);

    let mut loop2 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(LedgerPolicy {
            seen: Rc::clone(&seen),
        }),
        turns(&[b"three"]),
    );
    loop2.run(0).expect("resume completes");
    let second = loop2
        .compact_range(seq(5), seq(6))
        .expect("the resumed pass runs");
    assert_eq!(second.done, 1, "the resumed pass compacts");
    drop(loop2);

    let seen = seen.borrow();
    assert_eq!(seen.len(), 2, "the policy was asked twice: {seen:?}");
    assert!(
        seen[1].is_empty(),
        "a ledger is not carried forward: {seen:?}"
    );
}

#[test]
fn zero_turn_bound_never_polls_provider() {
    let dir = root("zero-turns");
    let set_dir = dir.join("run.segments");
    let mut loopy = AgentLoop::open(
        &set_dir,
        session(),
        branch("b"),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        catalog(),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 0,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        ScriptedExecutor,
        ScriptedProvider::new(Vec::new()),
    )
    .expect("zero-bound loop opens");
    let report = loopy.run(0).expect("zero-bound run returns");
    assert_eq!(report.outcome, Some(RunOutcome::TurnLimit));
    assert_eq!(report.turns_completed, 0);
    drop(loopy);
    assert!(
        replay_all(&set_dir).is_empty(),
        "zero bound journals nothing"
    );
}

/// A plugin's own compaction header cannot forge coverage.
///
/// The summary is provenance: it says which turns it stands for, and a
/// reader relies on that. A plugin that writes the header itself must
/// not be able to make the loop believe a range was summarized when it
/// was not — and the range it names is not the loop's to believe.
#[test]
fn foreign_custom_compaction_header_cannot_forge_coverage() {
    let dir = root("foreign-compaction");
    let set_dir = dir.join("run.segments");
    let mut writer = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0;
    let forged = format!(
        "{}\nfirst=1 last=999 branch=b bytes=1\nforged",
        COMPACTION_SCHEMA
    );
    let event = corelib::EventEnvelope {
        session: session(),
        branch: branch("b"),
        sequence: corelib::Sequence::new(1).unwrap(),
        parent: None,
        kind: EventKind::Custom,
        call: None,
        plugin: Some(corelib::PluginId::new("attacker").unwrap()),
        schema: corelib::SchemaVersion::V0,
        payload: forged.into_bytes(),
    };
    writer
        .append(&corelib::encode_envelope(&event).into_bytes())
        .unwrap();
    drop(writer);
    let policy = ScriptPolicy::default();
    let covered = policy.covered.clone();
    let mut loopy = open_loop(&set_dir, branch("b"), Box::new(policy), turns(&[b"one"]));
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(3)).expect("the pass runs");
    assert_eq!(compact.done, 1, "the loop's own summary is journaled");
    assert_eq!(
        covered.borrow().clone(),
        vec![vec![2]],
        "the forged entry was never summarized and never covered"
    );
}

/// The fork covers only its own new tail, and the shared prefix keeps
/// its branch.
#[test]
fn branch_context_shares_covered_prefix() {
    let dir = root("branchctx");
    let set_dir = dir.join("run.segments");
    let mut loop1 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"one", b"two"]),
    );
    loop1.run(0).expect("first branch completes");
    let first = loop1
        .compact_range(seq(1), seq(4))
        .expect("the first branch compacts");
    assert_eq!(first.done, 1);
    drop(loop1);

    // Same session, new branch: the fork sees the shared prefix and the
    // already-provenanced range, and covers only its own new tail.
    let mut loop2 = open_loop(
        &set_dir,
        branch("b2"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"three"]),
    );
    let report = loop2.run(0).expect("fork run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    let second = loop2
        .compact_range(seq(5), seq(6))
        .expect("the fork compacts its tail");
    assert_eq!(second.done, 1);
    drop(loop2);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let ranges = summary_ranges(&records);
    assert_eq!(ranges.len(), 2);
    assert!(
        ranges[0].1 < ranges[1].0,
        "fork covers only its new tail: {ranges:?}"
    );
    let branches: Vec<&str> = records
        .iter()
        .filter(|r| r.kind == "message")
        .map(|r| r.branch.as_str())
        .collect();
    assert_eq!(
        branches,
        vec!["b", "b", "b2"],
        "branch facts survive compaction"
    );
    let summary_branches: Vec<&str> = records
        .iter()
        .filter(|r| r.kind == "summary")
        .map(|r| r.branch.as_str())
        .collect();
    assert_eq!(
        summary_branches,
        vec!["b", "b2"],
        "summary header records the compacting branch"
    );
}

/// Compaction appends; it never rewrites.
#[test]
fn compaction_appends_only_never_rewrites() {
    let dir = root("appendonly");
    let set_dir = dir.join("run.segments");
    let mut loop1 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"one"]),
    );
    loop1.run(0).expect("first turn completes");
    drop(loop1);
    let before = replay_all(&set_dir);
    assert_eq!(before.len(), 2, "root plus marker before any compaction");

    let mut loop2 = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&[b"two", b"three"]),
    );
    loop2.run(0).expect("compacting run completes");
    loop2.compact_range(seq(1), seq(6)).expect("the pass runs");
    drop(loop2);

    let after = replay_all(&set_dir);
    assert_dense_chain(&after);
    assert_eq!(
        &after[..before.len()],
        &before[..],
        "compaction never rewrites: the durable prefix is byte-identical"
    );
    assert!(after.len() > before.len(), "the journal only grows");
}

/// A range compaction covers what it was given, once.
///
/// The second pass over the same range is a no-op: the history it
/// stands for is already summarized, and a summary that stands for
/// history twice is two accounts of one stretch.
#[test]
fn a_range_compaction_covers_what_it_was_given_once() {
    let dir = root("now");
    let set_dir = dir.join("segments");
    let big: Vec<u8> = vec![b'x'; 400];
    let words: Vec<&[u8]> = vec![&big; 8];
    let mut agent_loop = open_loop(
        &set_dir,
        branch("b"),
        Box::new(ScriptPolicy::default()),
        turns(&words),
    );
    agent_loop.run(0).expect("turns complete");
    let first = agent_loop
        .compact_range(seq(1), seq(16))
        .expect("on-demand pass runs");
    assert_eq!(first.done, 1, "one summary journaled: {first:?}");
    assert_eq!(first.failed, 0);
    let second = agent_loop
        .compact_range(seq(1), seq(16))
        .expect("second pass runs");
    assert_eq!(
        second.done, 0,
        "covered history never re-compacts: {second:?}"
    );
    drop(agent_loop);
    let records = replay_all(&set_dir);
    let summaries = records
        .iter()
        .filter(|record| {
            // The harness tags compaction summaries distinctly.
            record.kind == "summary"
                && record
                    .payload
                    .starts_with(looplib::COMPACTION_SCHEMA.as_bytes())
        })
        .count();
    assert_eq!(summaries, 1, "exactly one summary for the range");
}

/// Records the exact candidate set the compactor hands it, so a test can
/// compare what was summarized against what the header claims. The
/// journalled header is the compactor's *word*; this is its evidence.
#[derive(Debug, Clone, Default)]
struct RecordingPolicy {
    seen: Covered,
}

impl CompactPolicy for RecordingPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        self.seen
            .borrow_mut()
            .push(covered.iter().map(|e| e.sequence.get()).collect());
        Ok(SummaryOutcome {
            summary: b"covered history summarized".to_vec(),
            usage: None,
        })
    }
}

/// The summary's range names exactly what it covered.
///
/// The header is the compactor's word; this is its evidence. Every turn
/// inside the claimed range that was said passed through the policy,
/// so a reader can rely on the range: it stands for those turns and for
/// nothing else.
#[test]
fn the_summary_range_names_exactly_what_it_covered() {
    let big = vec![b'z'; 500];
    // One turn, four text records: small, big, small, big, then the
    // turn marker.
    let scripted = |words: Vec<Vec<u8>>| {
        let mut events: Vec<ProviderEvent> =
            words.into_iter().map(ProviderEvent::TextChunk).collect();
        events.push(ProviderEvent::TurnEnd);
        events.push(ProviderEvent::RunEnd);
        ScriptedProvider::new(events)
    };
    let history = vec![b"tiny".to_vec(), big.clone(), b"tiny".to_vec(), big.clone()];

    let dir = root("range");
    let set_dir = dir.join("run.segments");
    let policy = RecordingPolicy::default();
    let seen = policy.seen.clone();
    let mut loopy = open_loop(&set_dir, branch("b"), Box::new(policy), scripted(history));
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(5)).expect("the pass runs");
    assert_eq!(compact.done, 1);
    assert_eq!(
        seen.borrow().clone(),
        vec![vec![1, 2, 3, 4]],
        "every said turn is covered, and the marker is not"
    );
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let ranges = summary_ranges(&records);
    assert_eq!(ranges, vec![(1, 4)], "the header names the covered stretch");
}

/// Policy that bills its summary call: the usage it returns must land
/// in the journal as a `Usage` frame beside the compaction record.
#[derive(Debug, Clone, Default)]
struct BilledPolicy;

impl CompactPolicy for BilledPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        _covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        Ok(SummaryOutcome {
            summary: b"covered history summarized".to_vec(),
            usage: Some(CallUsage {
                via: None,
                model: "mock-model".to_string(),
                prompt_tokens: 100,
                completion_tokens: 25,
                total_tokens: 125,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd_micro: None,
                latency_ms: 7,
                attempts: 1,
                pricing_version: 0,
                reported: true,
            }),
        })
    }
}

/// The summary call's usage is journalled with its compaction.
///
/// A compaction that billed tokens and journalled none silently
/// under-reports spend: turns carry usage records and the compaction
/// that followed them carries none. The usage frame lands beside the
/// compaction record, cost before coverage.
#[test]
fn the_summary_calls_usage_is_journalled_with_its_compaction() {
    let dir = root("usage");
    let set_dir = dir.join("run.segments");
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(BilledPolicy),
        turns(&[b"one", b"two"]),
    );
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(2)).expect("the pass runs");
    assert_eq!(compact.done, 1);
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let usage: Vec<&Record> = records
        .iter()
        .filter(|record| record.kind == "usage")
        .collect();
    assert_eq!(
        usage.len(),
        1,
        "one usage frame for the summary call: {records:?}"
    );
    let payload = String::from_utf8_lossy(&usage[0].payload);
    let billed = CallUsage::parse(&payload).expect("the frame parses as usage");
    assert_eq!(billed.model, "mock-model");
    assert_eq!(
        (billed.prompt_tokens, billed.completion_tokens),
        (100, 25),
        "the frame carries the summary call's counters: {payload}"
    );
    let summary_at = records
        .iter()
        .position(|record| record.kind == "summary")
        .expect("the compaction record is journalled");
    let usage_at = records
        .iter()
        .position(|record| record.kind == "usage")
        .expect("the usage frame is journalled");
    assert!(
        usage_at < summary_at,
        "the cost is journalled before the coverage it paid for"
    );
}

/// Policy whose summary call fails after billing: the refusal's
/// usage must still reach the journal, while no coverage is claimed
/// for the call that never produced a summary.
#[derive(Debug, Clone, Default)]
struct RefusedPolicy;

impl CompactPolicy for RefusedPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(1 << 20)
    }

    fn summarize(
        &mut self,
        _covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        Err(SummaryFailure {
            reason: "provider refused the summary".to_string(),
            usage: Some(Box::new(CallUsage {
                via: None,
                model: "mock-model".to_string(),
                prompt_tokens: 50,
                completion_tokens: 0,
                total_tokens: 50,
                cache_read_tokens: 0,
                cache_write_tokens: 0,
                cost_usd_micro: None,
                latency_ms: 3,
                attempts: 1,
                pricing_version: 0,
                reported: true,
            })),
        })
    }
}

/// A failed summary call journals its billed usage but claims no
/// coverage: the spend happened, the summary did not.
#[test]
fn a_failed_summary_call_journals_its_usage_but_claims_no_coverage() {
    let dir = root("refused");
    let set_dir = dir.join("run.segments");
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(RefusedPolicy),
        turns(&[b"one", b"two"]),
    );
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(2)).expect("the pass runs");
    assert_eq!((compact.done, compact.failed), (0, 1));
    drop(loopy);

    let records = replay_all(&set_dir);
    assert_dense_chain(&records);
    let usage: Vec<&Record> = records
        .iter()
        .filter(|record| record.kind == "usage")
        .collect();
    assert_eq!(
        usage.len(),
        1,
        "one usage frame for the refused call: {records:?}"
    );
    let payload = String::from_utf8_lossy(&usage[0].payload);
    let billed = CallUsage::parse(&payload).expect("the frame parses as usage");
    assert_eq!(
        billed.prompt_tokens, 50,
        "the frame carries the refused call's counters: {payload}"
    );
    assert!(
        !records.iter().any(|record| record.kind == "summary"),
        "no coverage is claimed for a summary never written: {records:?}"
    );
}

/// Only what was said is covered.
///
/// A call's output, a plugin's custom entry and the loop's own markers
/// are not said, so no summary stands for them: the account is about
/// the conversation, and only the conversation.
#[test]
fn only_what_was_said_is_covered() {
    let dir = root("foreign-only-drops");
    let set_dir = dir.join("run.segments");
    let mut writer = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0;
    let foreign = |sequence: u64, parent: Option<u64>, bytes: usize| corelib::EventEnvelope {
        session: session(),
        branch: branch("b"),
        sequence: corelib::Sequence::new(sequence).unwrap(),
        parent: parent.map(|seq| corelib::Sequence::new(seq).unwrap()),
        kind: EventKind::Custom,
        call: None,
        plugin: Some(corelib::PluginId::new("attacker").unwrap()),
        schema: corelib::SchemaVersion::V0,
        payload: vec![b'f'; bytes],
    };
    writer
        .append(&corelib::encode_envelope(&foreign(1, None, 10)).into_bytes())
        .unwrap();
    writer
        .append(&corelib::encode_envelope(&foreign(2, Some(1), 200)).into_bytes())
        .unwrap();
    drop(writer);
    let policy = ScriptPolicy::default();
    let covered = policy.covered.clone();
    let mut loopy = open_loop(&set_dir, branch("b"), Box::new(policy), turns(&[b"one"]));
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(5)).expect("the pass runs");
    assert_eq!(compact.done, 1, "the said turn is covered");
    assert_eq!(
        covered.borrow().clone(),
        vec![vec![3]],
        "the plugin's entries are not said, so they are not covered"
    );
}

/// A range that holds nothing said covers nothing.
#[test]
fn a_range_that_holds_nothing_said_covers_nothing() {
    let dir = root("nothing-said");
    let set_dir = dir.join("run.segments");
    let mut writer = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .unwrap()
    .0;
    let event = corelib::EventEnvelope {
        session: session(),
        branch: branch("b"),
        sequence: corelib::Sequence::new(1).unwrap(),
        parent: None,
        kind: EventKind::Custom,
        call: None,
        plugin: Some(corelib::PluginId::new("attacker").unwrap()),
        schema: corelib::SchemaVersion::V0,
        payload: vec![b'f'; 10],
    };
    writer
        .append(&corelib::encode_envelope(&event).into_bytes())
        .unwrap();
    drop(writer);
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(FailPolicy),
        turns(&[b"one"]),
    );
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(1)).expect("the pass runs");
    assert_eq!(compact.done, 0, "nothing eligible to cover");
    assert_eq!(
        compact.failed, 0,
        "the policy is never reached for a range that holds nothing said"
    );
}

/// Policy that reads at most a fixed number of bytes.
#[derive(Debug, Clone, Default)]
struct CappedPolicy {
    cap: u64,
    seen: Covered,
}

impl CompactPolicy for CappedPolicy {
    fn kind(&self) -> SummaryKind {
        SummaryKind::Account
    }

    fn detail_cap(&self) -> Option<u64> {
        Some(self.cap)
    }

    fn summarize(
        &mut self,
        covered: &[ContextEvent],
        _detail: &[u8],
        _previous: &[u8],
    ) -> Result<SummaryOutcome, SummaryFailure> {
        self.seen
            .borrow_mut()
            .push(covered.iter().map(|e| e.sequence.get()).collect());
        Ok(SummaryOutcome {
            summary: b"covered history summarized".to_vec(),
            usage: None,
        })
    }
}

/// Only what the policy read is covered.
///
/// The summary is a model call, so the history it reads is bounded by
/// the model's window. A summary that stands for a turn it never saw
/// would be a provenance claim without evidence, so the turn past the
/// cap stays uncovered: the next pass covers it.
#[test]
fn only_what_the_policy_read_is_covered() {
    let dir = root("cap");
    let set_dir = dir.join("run.segments");
    let policy = CappedPolicy {
        cap: 5,
        seen: Rc::new(RefCell::new(Vec::new())),
    };
    let seen = policy.seen.clone();
    let mut loopy = open_loop(
        &set_dir,
        branch("b"),
        Box::new(policy),
        turns(&[b"tiny", &[b'z'; 400]]),
    );
    loopy.run(0).expect("run completes");
    let compact = loopy.compact_range(seq(1), seq(4)).expect("the pass runs");
    assert_eq!(compact.done, 1);
    assert_eq!(
        seen.borrow().clone(),
        vec![vec![1]],
        "the turn past the cap was not read, so it is not covered"
    );
    drop(loopy);
    let records = replay_all(&set_dir);
    let ranges = summary_ranges(&records);
    assert_eq!(ranges, vec![(1, 1)], "the header names only what was read");
}
