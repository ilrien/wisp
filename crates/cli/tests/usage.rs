//! `wisp usage` summary tests (EVE-55): a scripted session with
//! two billed turns replays through the real binary, and the
//! summary aggregates tokens, estimated cost, and latency.

use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, SegmentConfig};
use corelib::{BranchId, SessionId};
use looplib::{
    AgentLoop, CallUsage, ExecutorCtx, LoopConfig, Provider, ProviderEvent, ToolError, ToolExecutor,
};
use std::collections::VecDeque;
use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!("eve55-usage-{}-{id}", std::process::id()))
}

#[derive(Debug)]
struct QueuedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for QueuedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {}
}

#[derive(Debug)]
struct NullExecutor;

impl ToolExecutor for NullExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        _name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        Err(ToolError::Unavailable("no tools"))
    }
}

fn billed(model: &str, prompt: u64, completion: u64, cost: Option<u64>) -> CallUsage {
    CallUsage {
        via: None,
        model: model.to_string(),
        prompt_tokens: prompt,
        completion_tokens: completion,
        total_tokens: prompt + completion,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cost_usd_micro: cost,
        latency_ms: 40,
        attempts: 1,
        pricing_version: 1,
        reported: true,
    }
}

/// Two billed turns (one priced, one unpriced) aggregate through
/// the real `wisp usage` binary: tokens sum, cost sums the priced
/// turn only, the unpriced turn is counted, latency sums.
#[test]
fn usage_summarizes_billed_turns() {
    let dir = scratch();
    std::fs::create_dir_all(dir.join("segments")).expect("dirs");
    let mut cached = billed("claude-sonnet-4-5", 100, 50, Some(10));
    cached.cache_read_tokens = 600;
    cached.cache_write_tokens = 200;
    let mut agent_loop = AgentLoop::open(
        &dir.join("segments"),
        SessionId::new("chat").expect("static session id"),
        BranchId::new("b").expect("static branch"),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        pluginapi::approval::ToolCatalog::default(),
        pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow),
        LoopConfig {
            max_turns: 8,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        NullExecutor,
        QueuedProvider {
            events: VecDeque::from([
                ProviderEvent::TextChunk(b"first".to_vec()),
                ProviderEvent::Usage(billed("gpt-4o-mini", 1_000_000, 500_000, Some(450_000))),
                ProviderEvent::TurnEnd,
                ProviderEvent::TextChunk(b"second".to_vec()),
                ProviderEvent::Usage(billed("mystery-model", 7, 3, None)),
                ProviderEvent::TurnEnd,
                ProviderEvent::TextChunk(b"third".to_vec()),
                ProviderEvent::Usage(cached),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    let output = Command::new(wisp())
        .arg("usage")
        .arg(&dir)
        .output()
        .expect("usage runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("billed turns: 3"), "{stdout}");
    assert!(stdout.contains("prompt tokens: 1000107"), "{stdout}");
    assert!(stdout.contains("cache read tokens: 600"), "{stdout}");
    assert!(stdout.contains("cache write tokens: 200"), "{stdout}");
    assert!(stdout.contains("completion tokens: 500053"), "{stdout}");
    assert!(stdout.contains("total tokens: 1500160"), "{stdout}");
    assert!(stdout.contains("estimated cost: $0.450010"), "{stdout}");
    assert!(
        stdout.contains("unpriced turns (no estimate row): 1"),
        "{stdout}"
    );
    assert!(stdout.contains("provider latency ms: 120"), "{stdout}");
    assert!(
        stdout.contains("model gpt-4o-mini: 1 turn(s), 1500000 token(s)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("model mystery-model: 1 turn(s), 10 token(s)"),
        "{stdout}"
    );
    assert!(
        stdout.contains("model claude-sonnet-4-5: 1 turn(s), 150 token(s)"),
        "{stdout}"
    );
}

/// A corrupt usage record is skipped, counted, and never fatal.
///
/// The contract says a corrupt usage line "is skipped and counted by
/// the summary, never fatal", and nothing planted one: the fixtures
/// only ever wrote well-formed `CallUsage` frames, so the `skipped`
/// counter and the line that reports it were never exercised.
///
/// The count is the whole point. A ledger that skipped a bad frame and
/// stayed quiet would look complete while under-reporting spend, and
/// nothing in the output would say the number is partial. So the
/// fixture plants a frame the parser refuses, and requires the two good
/// turns to still sum *and* the corruption to be visible.
#[test]
fn a_corrupt_usage_record_is_skipped_counted_and_never_fatal() {
    let dir = scratch();
    std::fs::create_dir_all(dir.join("segments")).expect("dirs");
    let mut agent_loop = AgentLoop::open(
        &dir.join("segments"),
        SessionId::new("chat").expect("static session id"),
        BranchId::new("b").expect("static branch"),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        pluginapi::approval::ToolCatalog::default(),
        pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow),
        LoopConfig {
            max_turns: 8,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        NullExecutor,
        QueuedProvider {
            events: VecDeque::from([
                ProviderEvent::TextChunk(b"first".to_vec()),
                ProviderEvent::Usage(billed("gpt-4o-mini", 100, 50, Some(45))),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    // Plant one usage frame the parser must refuse: not a `CallUsage`
    // object at all, so this is a journaled fact of kind Usage whose
    // body the summary cannot read.
    {
        use corelib::segments::LockedSegmentWriter;
        use corelib::writer::WriteMode;
        use corelib::{encode_envelope, EventEnvelope, EventKind, PluginId, SchemaVersion};
        let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
            &dir.join("segments"),
            SessionId::new("chat").expect("static session id"),
            WriteMode::Strict,
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: 1 << 26,
            },
        )
        .expect("the raw writer reopens the same journal");
        let high_water = writer.high_water().expect("the run wrote records");
        let sequence = high_water.next().expect("the next sequence allocates");
        writer
            .append(
                encode_envelope(&EventEnvelope {
                    session: SessionId::new("chat").expect("static session id"),
                    branch: BranchId::new("b").expect("static branch"),
                    sequence,
                    parent: Some(high_water),
                    kind: EventKind::Usage,
                    call: None,
                    plugin: Some(PluginId::new("eve-usage-probe").expect("static id")),
                    schema: SchemaVersion::V0,
                    payload: b"{\"v\":1,\"model\":\"broken\"".to_vec(),
                })
                .as_bytes(),
            )
            .expect("the corrupt record lands");
        writer.commit().expect("the corrupt record commits");
        drop(writer);
    }

    let output = Command::new(wisp())
        .arg("usage")
        .arg(&dir)
        .output()
        .expect("usage runs");
    assert!(
        output.status.success(),
        "a corrupt record is never fatal: {output:?}"
    );
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(
        stdout.contains("billed turns: 1"),
        "the one good turn still sums: {stdout}"
    );
    assert!(
        stdout.contains("total tokens: 150"),
        "and its tokens are not lost to the bad frame: {stdout}"
    );
    assert!(
        stdout.contains("skipped corrupt usage records: 1"),
        "and the corruption is *counted*, so the operator can see the number is partial: {stdout}"
    );
}

/// An empty session reports zeros instead of failing: no billed
/// calls is a valid ledger, not an error.
#[test]
fn usage_on_empty_session_reports_zeros() {
    let dir = scratch();
    std::fs::create_dir_all(dir.join("segments")).expect("dirs");
    let output = Command::new(wisp())
        .arg("usage")
        .arg(&dir)
        .output()
        .expect("usage runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("billed turns: 0"), "{stdout}");
    assert!(stdout.contains("estimated cost: $0.000000"), "{stdout}");
}

/// An unreported usage record is reported as incomplete, never folded
/// into billed turns, token totals, unpriced counts, or cost.
#[test]
fn usage_summarizes_incomplete_turns_separately() {
    let dir = scratch();
    std::fs::create_dir_all(dir.join("segments")).expect("dirs");
    let mut incomplete = billed("mystery-model", 0, 0, None);
    incomplete.reported = false;
    incomplete.pricing_version = 0;
    let mut agent_loop = AgentLoop::open(
        &dir.join("segments"),
        SessionId::new("chat").expect("static session id"),
        BranchId::new("b").expect("static branch"),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        pluginapi::approval::ToolCatalog::default(),
        pluginapi::approval::ApprovalPolicy::new(pluginapi::approval::PolicyRule::Allow),
        LoopConfig {
            max_turns: 8,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        NullExecutor,
        QueuedProvider {
            events: VecDeque::from([
                ProviderEvent::TextChunk(b"billed".to_vec()),
                ProviderEvent::Usage(billed("gpt-4o-mini", 1_000_000, 500_000, Some(450_000))),
                ProviderEvent::TurnEnd,
                ProviderEvent::TextChunk(b"unknown".to_vec()),
                ProviderEvent::Usage(incomplete),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    let output = Command::new(wisp())
        .arg("usage")
        .arg(&dir)
        .output()
        .expect("usage runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("billed turns: 1"), "{stdout}");
    assert!(stdout.contains("prompt tokens: 1000000"), "{stdout}");
    assert!(stdout.contains("completion tokens: 500000"), "{stdout}");
    assert!(stdout.contains("total tokens: 1500000"), "{stdout}");
    assert!(stdout.contains("estimated cost: $0.450000"), "{stdout}");
    assert!(
        stdout.contains("incomplete usage turns: 1"),
        "the unknown round is visible, not zero: {stdout}"
    );
    assert!(
        !stdout.contains("unpriced turns"),
        "incomplete usage is not an unpriced priced round: {stdout}"
    );
    assert!(
        !stdout.contains("model mystery-model"),
        "an incomplete round does not claim tokens: {stdout}"
    );

    let state = Command::new(wisp())
        .arg("state")
        .arg(&dir)
        .output()
        .expect("state runs");
    assert!(state.status.success(), "state exit 0: {state:?}");
    let state_out = String::from_utf8(state.stdout).expect("utf8");
    assert!(state_out.contains("billed turns: 1"), "{state_out}");
    assert!(
        state_out.contains("incomplete usage turns: 1"),
        "{state_out}"
    );
}
