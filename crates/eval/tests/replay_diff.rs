//! Replay-diff evals (advanced A2): a recorded session journal is
//! replayed through the current loop and its normalized projection is
//! diffed against the recorded one. Offline throughout; the session is
//! recorded with a scripted provider and a deterministic executor.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use corelib::ids::PluginId;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, SegmentConfig};
use corelib::{BranchId, CallId, EventEnvelope, EventKind, SchemaVersion, SessionId};
use eval::{replay_diff, DiffError, DiffVerdict, ExpectEvent, TracedEvent};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, ToolError, ToolExecutor,
};
use pluginapi::approval::{ApprovalPolicy, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};

static SEQ: AtomicU64 = AtomicU64::new(0);

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "eve-replay-diff-{}-{}-{}",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::SeqCst),
        name
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

#[derive(Debug)]
struct NullHandle;

impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "replay-diff-fixture".to_string()
    }

    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn catalog(tools: &[String]) -> ToolCatalog {
    let mut registry = Registry::new();
    let contributions: Vec<Contribution> = tools
        .iter()
        .map(|name| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: name.clone(),
        })
        .collect();
    let staged = registry
        .stage(
            PluginId::new("replay-diff-fixture").expect("plugin id"),
            contributions,
        )
        .expect("stage");
    let activators: Vec<Activator> = tools
        .iter()
        .map(|_| {
            let maker: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            maker
        })
        .collect();
    registry.activate(staged, activators).expect("activate");
    let descriptors: Vec<ToolDescriptor> = tools
        .iter()
        .map(|name| ToolDescriptor {
            name: name.clone(),
            description: "replay-diff fixture tool".to_string(),
            params: ParamSchema::default(),
            shaping: Default::default(),
        })
        .collect();
    ToolCatalog::build(&registry, descriptors).expect("catalog")
}

#[derive(Debug)]
struct AppendExecutor;

impl ToolExecutor for AppendExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        let call = ctx
            .call()
            .map(|call| call.as_str().to_string())
            .unwrap_or_default();
        Ok(format!("{name}:{call}").into_bytes())
    }
}

#[derive(Debug)]
struct Queue {
    events: VecDeque<ProviderEvent>,
}

impl Provider for Queue {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {
        self.events.clear();
    }
}

fn two_call_script() -> Vec<ProviderEvent> {
    vec![
        ProviderEvent::TextChunk(b"working on it".to_vec()),
        ProviderEvent::ToolCall {
            id: "call-1".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::TextChunk(b"middle".to_vec()),
        ProviderEvent::ToolCall {
            id: "call-2".to_string(),
            name: "echo".to_string(),
            args: b"{}".to_vec(),
        },
        ProviderEvent::TurnEnd,
        ProviderEvent::TextChunk(b"done".to_vec()),
        ProviderEvent::RunEnd,
    ]
}

/// Records one real session journal with a scripted provider and the
/// deterministic executor, returning the segments directory.
fn record_session(dir: &Path, session: &str, events: Vec<ProviderEvent>) -> PathBuf {
    let segments = dir.join("segments");
    std::fs::create_dir_all(&segments).expect("segments dir");
    let sid = SessionId::new(session).expect("session id");
    let branch = BranchId::new("b").expect("branch");
    let mut agent_loop = AgentLoop::open(
        &segments,
        sid,
        branch,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        catalog(&["echo".to_string()]),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 16,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        AppendExecutor,
        Queue {
            events: events.into(),
        },
    )
    .expect("records a session");
    let report = agent_loop.run(0).expect("scripted run completes");
    assert_eq!(
        report.calls_settled, 2,
        "both calls settle in the recording"
    );
    segments
}

/// Copies a segments directory so a test can alter the copy without
/// touching the recording it started from.
fn copy_segments(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).expect("copy destination");
    for entry in std::fs::read_dir(from).expect("segments readable") {
        let entry = entry.expect("segment entry");
        let name = entry.file_name();
        std::fs::copy(entry.path(), to.join(name)).expect("segment copied");
    }
}

/// Rewrites every envelope in every segment of `segments` through
/// `mutate`, preserving framing, sequence numbers, and headers.
fn rewrite_segments(segments: &Path, mut mutate: impl FnMut(&mut EventEnvelope)) {
    for entry in std::fs::read_dir(segments).expect("segments readable") {
        let entry = entry.expect("segment entry");
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("seg-") || !name.ends_with(".wispj") {
            continue;
        }
        let bytes = std::fs::read(&path).expect("segment bytes");
        assert_eq!(&bytes[..4], b"EVEJ", "segment header magic");
        let version = u32::from_be_bytes(bytes[4..8].try_into().expect("version"));
        let session_len =
            u16::from_be_bytes(bytes[8..10].try_into().expect("session len")) as usize;
        let mut cursor = 10 + session_len;
        if version == 2 {
            let extension_len =
                u16::from_be_bytes(bytes[cursor..cursor + 2].try_into().expect("ext len")) as usize;
            cursor += 2 + extension_len;
        }
        let mut out = bytes[..cursor].to_vec();
        while cursor < bytes.len() {
            let len = u32::from_be_bytes(bytes[cursor..cursor + 4].try_into().expect("frame len"))
                as usize;
            cursor += 4;
            let raw = &bytes[cursor..cursor + len];
            cursor += len;
            let mut envelope = corelib::decode_envelope(raw).expect("envelope decodes");
            mutate(&mut envelope);
            let encoded = corelib::encode_envelope(&envelope).into_bytes();
            out.extend_from_slice(&(encoded.len() as u32).to_be_bytes());
            out.extend_from_slice(&encoded);
        }
        std::fs::write(&path, out).expect("segment rewritten");
    }
}

#[test]
fn a_recorded_session_replays_identically_through_the_current_loop() {
    let dir = scratch("identical");
    let segments = record_session(&dir, "rec-1", two_call_script());
    let replay_scratch = scratch("identical-replay");
    let report = replay_diff(&replay_scratch, &segments, "rec-1", None).expect("diff runs");
    assert!(
        report.identical(),
        "the recorded session replays identically: {}",
        eval::render_diff_text(&report)
    );
    assert_eq!(report.verdict, DiffVerdict::Identical);
    assert_eq!(report.expected_events, report.observed_events);
    assert!(report.expected_events >= 14, "all three turns project");
    assert_eq!(report.divergence_count, 0);
    assert_eq!(report.normalization, 1);
    assert_eq!(report.recorded_schema, SchemaVersion::V0.to_string());
    let text = eval::render_diff_text(&report);
    assert!(
        text.starts_with("MATCH session=rec-1 turn=- normalization=1"),
        "{text}"
    );
    let json = eval::render_diff_json(&report);
    assert!(json.contains("\"schema\":\"eve/replay-diff-v0\""), "{json}");
    assert!(json.contains("\"verdict\":\"identical\""), "{json}");
    assert!(json.contains("\"divergences\":[]"), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&replay_scratch);
}

#[test]
fn a_turn_slice_diffs_only_that_turn() {
    let dir = scratch("turn");
    let segments = record_session(&dir, "rec-2", two_call_script());
    let replay_scratch = scratch("turn-replay");
    let report = replay_diff(&replay_scratch, &segments, "rec-2", Some(2)).expect("turn diff runs");
    assert!(
        report.identical(),
        "turn 2 replays identically: {}",
        eval::render_diff_text(&report)
    );
    // Text, admit, output, settled, turn, outcome, counts: only turn 2.
    assert_eq!(report.expected_events, 7);
    assert_eq!(report.turn, Some(2));

    let missing = replay_diff(&scratch("turn-missing"), &segments, "rec-2", Some(9));
    assert!(matches!(missing, Err(DiffError::MissingTurn { turn: 9 })));
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&replay_scratch);
}

#[test]
fn an_altered_expectation_diverges_at_the_right_frame() {
    let dir = scratch("diverged");
    let recorded = record_session(&dir, "rec-3", two_call_script());
    let doctored = dir.join("doctored");
    copy_segments(&recorded, &doctored);
    // Break the first settlement's call id: the recorded projection now
    // interns a new call at that settlement while the replay settles the
    // admitted call under its own id.
    let mut changed = false;
    rewrite_segments(&doctored, |envelope| {
        if !changed && envelope.kind == EventKind::CallSettled {
            envelope.call = Some(CallId::new("call-9").expect("call id"));
            changed = true;
        }
    });
    assert!(changed, "one settlement was altered");
    let replay_scratch = scratch("diverged-replay");
    let report = replay_diff(&replay_scratch, &doctored, "rec-3", None).expect("diff runs");
    assert_eq!(report.verdict, DiffVerdict::Diverged);
    assert!(!report.identical());
    assert!(report.divergence_count >= 1);
    let first = &report.divergences[0];
    assert_eq!(first.at, 3, "first divergence is the first settlement");
    assert_eq!(
        first.expected,
        Some(TracedEvent {
            event: ExpectEvent::Settled {
                call: 1,
                discriminant: 0,
            },
            sequence: Some(4),
            frame: "call_settled",
        })
    );
    assert_eq!(
        first.observed,
        Some(TracedEvent {
            event: ExpectEvent::Settled {
                call: 0,
                discriminant: 0,
            },
            sequence: Some(4),
            frame: "call_settled",
        })
    );
    let text = eval::render_diff_text(&report);
    assert!(text.starts_with("MISMATCH session=rec-3"), "{text}");
    assert!(text.contains("at 3: expected"), "{text}");
    assert!(text.contains("call_settled @ sequence 4"), "{text}");
    let json = eval::render_diff_json(&report);
    assert!(json.contains("\"verdict\":\"diverged\""), "{json}");
    assert!(json.contains("\"at\":3"), "{json}");
    assert!(json.contains("\"frame\":\"call_settled\""), "{json}");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&replay_scratch);
}

#[test]
fn an_altered_terminal_marker_diverges_at_the_derived_outcome() {
    let dir = scratch("outcome");
    let recorded = record_session(&dir, "rec-4", two_call_script());
    let doctored = dir.join("doctored");
    copy_segments(&recorded, &doctored);
    let mut changed = false;
    rewrite_segments(&doctored, |envelope| {
        if !changed && envelope.kind == EventKind::Custom {
            let text = String::from_utf8_lossy(&envelope.payload).to_string();
            if text.starts_with("eve/loop-turn-v0\n") && text.contains("turn=3") {
                envelope.payload = text
                    .replace("outcome=completed", "outcome=quota-halted")
                    .into_bytes();
                changed = true;
            }
        }
    });
    assert!(changed, "the terminal marker was altered");
    let replay_scratch = scratch("outcome-replay");
    let report = replay_diff(&replay_scratch, &doctored, "rec-4", None).expect("diff runs");
    assert_eq!(report.verdict, DiffVerdict::Diverged);
    let outcome = report
        .divergences
        .iter()
        .find(|divergence| {
            divergence
                .expected
                .as_ref()
                .is_some_and(|traced| traced.frame == "outcome")
        })
        .expect("an outcome divergence is reported");
    assert_eq!(
        outcome.expected.as_ref().map(|traced| &traced.event),
        Some(&ExpectEvent::Outcome(4))
    );
    assert_eq!(
        outcome.observed.as_ref().map(|traced| &traced.event),
        Some(&ExpectEvent::Outcome(1))
    );
    assert_eq!(outcome.expected.as_ref().and_then(|t| t.sequence), None);
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&replay_scratch);
}

#[test]
fn missing_sessions_bad_args_and_unreadable_journals_report_cleanly() {
    let dir = scratch("errors");
    let replay_scratch = scratch("errors-replay");

    // Missing segments directory.
    let missing = replay_diff(&replay_scratch, &dir.join("nope"), "s", None);
    assert!(matches!(missing, Err(DiffError::Journal(_))), "{missing:?}");

    // A directory with no segments has nothing to diff.
    let empty = dir.join("empty");
    std::fs::create_dir_all(&empty).expect("empty dir");
    let nothing = replay_diff(&replay_scratch, &empty, "s", None);
    assert!(matches!(nothing, Err(DiffError::NoTurns)), "{nothing:?}");

    // Invalid session id.
    let bad = replay_diff(&replay_scratch, &empty, "bad\"id", None);
    assert!(matches!(bad, Err(DiffError::BadSession(_))), "{bad:?}");

    // A journal recorded under a schema the normalization cannot read
    // refuses cleanly instead of comparing under a guess.
    let recorded = record_session(&dir, "rec-5", two_call_script());
    let doctored = dir.join("future-schema");
    copy_segments(&recorded, &doctored);
    let mut changed = false;
    rewrite_segments(&doctored, |envelope| {
        if !changed {
            envelope.schema = SchemaVersion { major: 2, minor: 0 };
            changed = true;
        }
    });
    assert!(changed);
    let future = replay_diff(&replay_scratch, &doctored, "rec-5", None);
    assert!(future.is_err(), "a future schema is refused: {future:?}");
    let detail = match &future {
        Err(error) => error.to_string(),
        Ok(_) => String::new(),
    };
    assert!(
        detail.contains("schema") || detail.contains("journal"),
        "the refusal names the unreadable schema: {detail}"
    );
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&replay_scratch);
}
