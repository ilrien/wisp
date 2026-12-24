//! Usage ledger tests (EVE-55): every provider call journals
//! tokens, cost estimate, and latency as an `EventKind::Usage`
//! frame, and the codec round-trips hostile payloads. Codec tests
//! run inline; the journaling proof drives a scripted loop and
//! replays the session directory.

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, SegmentConfig};
use corelib::{EventKind, SessionId};
use looplib::{
    AgentLoop, CallUsage, ExecutorCtx, LoopConfig, Provider, ProviderEvent, ToolError,
    ToolExecutor, USAGE_SCHEMA_VERSION,
};
use pluginapi::approval::{ApprovalPolicy, PolicyRule, ToolCatalog};
use std::collections::VecDeque;
use std::path::PathBuf;

fn session() -> SessionId {
    SessionId::new("s-usage").unwrap()
}

fn branch() -> corelib::BranchId {
    corelib::BranchId::new("b").unwrap()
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

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "eve55-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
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
        latency_ms: 12,
        attempts: 1,
        pricing_version: 1,
        reported: true,
    }
}

/// Every usage frame currently durable, in order.
fn usage_frames(set_dir: &std::path::Path) -> Vec<CallUsage> {
    let mut found: Vec<CallUsage> = Vec::new();
    corelib::segments::replay_session_dir(set_dir, &session(), |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        if record.event().kind == EventKind::Usage {
            let payload = String::from_utf8_lossy(&record.event().payload);
            found.push(CallUsage::parse(&payload).expect("usage parses"));
        }
        true
    })
    .expect("replay works");
    found
}

/// A kill between turns must not re-bill what was already billed.
///
/// The follow-up contract says "every round already committed its text
/// turn and its `CallUsage` before the next round started, so an
/// interrupted line keeps the tokens it spent and **never bills them
/// twice**", and that a crashed-then-reopened line "replays without
/// duplicating tool results or losing the usage it journaled".
///
/// The transcript half of that has a fixture
/// (`kill_and_reopen_restores_transcript`); the billing half had none,
/// so the claim rested on the live-run count alone. Reopening runs
/// reconcile, and reconciliation is exactly where a second bill would be
/// minted — a `CallUsage` frame re-emitted for a call that already
/// committed one would inflate the ledger silently, and no live-run
/// fixture can see it because nothing reopens mid-life.
#[test]
fn reopening_a_session_never_bills_a_committed_turn_twice() {
    let dir = root("reopen-billing");
    let set_dir = dir.join("segments");
    // Two billed turns, committed, then the process "dies" (drop stands
    // in for the kill, as the transcript fixture does).
    {
        let mut agent_loop = AgentLoop::open(
            &set_dir,
            session(),
            branch(),
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: 1 << 26,
            },
            ToolCatalog::default(),
            ApprovalPolicy::new(PolicyRule::Allow),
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
                    ProviderEvent::Usage(billed("gpt-4o-mini", 10, 5, Some(4))),
                    ProviderEvent::TurnEnd,
                    ProviderEvent::TextChunk(b"second".to_vec()),
                    ProviderEvent::Usage(billed("gpt-4o-mini", 7, 3, Some(2))),
                    ProviderEvent::TurnEnd,
                    ProviderEvent::RunEnd,
                ]),
            },
        )
        .expect("loop opens");
        agent_loop.run(1).expect("run completes");
    }
    // The frames committed before the kill.
    let before = usage_frames(&set_dir);
    assert_eq!(before.len(), 2, "one frame per billed turn: {before:?}");
    let total_before: u64 = before.iter().map(|frame| frame.total_tokens).sum();

    // Reopen: the same journal, with reconciliation running.
    {
        let mut reopened = AgentLoop::open(
            &set_dir,
            session(),
            branch(),
            SegmentConfig {
                max_segment_bytes: 1 << 20,
            },
            QuotaConfig {
                budget_bytes: 1 << 26,
            },
            ToolCatalog::default(),
            ApprovalPolicy::new(PolicyRule::Allow),
            LoopConfig {
                max_turns: 8,
                max_turn_bytes: 1 << 20,
                admission: AdmissionConfig {
                    max_output_bytes: 1024,
                },
            },
            NullExecutor,
            QueuedProvider {
                // A reopened session that bills anything on its own is
                // the bug: this provider has nothing to say, so any new
                // frame is reconciliation minting a bill.
                events: VecDeque::new(),
            },
        )
        .expect("the session reopens");
        // Reconciliation is driven by `open` itself; holding the reopened
        // loop to the end of this block is the "process ran" part. Turn
        // numbering must resume *after* the committed history: a reopen
        // that restarted at 1 would re-run a billed turn under a
        // colliding number, which is the same double bill from the
        // other side.
        assert_eq!(
            reopened.next_turn(),
            3,
            "the reopened loop resumes after the two committed turns"
        );
    }

    let after = usage_frames(&set_dir);
    assert_eq!(
        after.len(),
        before.len(),
        "a reopen must not mint a second bill for a committed turn: {before:?} -> {after:?}"
    );
    assert_eq!(
        after.iter().map(|frame| frame.total_tokens).sum::<u64>(),
        total_before,
        "and the billed total is unchanged, not merely the count"
    );
    assert_eq!(
        after, before,
        "byte-for-byte the same frames, in the same order"
    );
}

/// Every `Usage` event journals exactly one usage frame with the
/// billed facts, inside the turn's commit.
#[test]
fn usage_events_journal_billed_facts() {
    let dir = root("journal");
    let set_dir = dir.join("segments");
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        ToolCatalog::default(),
        ApprovalPolicy::new(PolicyRule::Allow),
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
                ProviderEvent::TextChunk(b"hi".to_vec()),
                ProviderEvent::Usage(billed("gpt-4o-mini", 10, 5, Some(4))),
                ProviderEvent::TurnEnd,
                ProviderEvent::Usage(billed("mystery-model", 3, 1, None)),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    let mut found: Vec<CallUsage> = Vec::new();
    corelib::segments::replay_session_dir(&set_dir, &session(), |item| {
        let ReplayItem::Record(record) = item else {
            return true;
        };
        if record.event().kind == EventKind::Usage {
            let payload = String::from_utf8_lossy(&record.event().payload);
            found.push(CallUsage::parse(&payload).expect("usage parses"));
        }
        true
    })
    .expect("replay works");
    assert_eq!(found.len(), 2, "one frame per billed call: {found:?}");
    assert_eq!(found[0].model, "gpt-4o-mini");
    assert_eq!(found[0].prompt_tokens, 10);
    assert_eq!(found[0].completion_tokens, 5);
    assert_eq!(found[0].total_tokens, 15);
    assert_eq!(found[0].cost_usd_micro, Some(4));
    assert_eq!(found[1].model, "mystery-model");
    assert_eq!(found[1].cost_usd_micro, None, "unpriced journals null");
}

/// A usage-only turn (no text) still closes: the record marks the
/// turn dirty so `RunEnd` commits a turn marker for it.
#[test]
fn usage_only_turn_still_closes() {
    let dir = root("usage-only");
    let set_dir = dir.join("segments");
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        ToolCatalog::default(),
        ApprovalPolicy::new(PolicyRule::Allow),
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
                ProviderEvent::Usage(billed("gpt-4o", 7, 7, Some(100))),
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    let report = agent_loop.run(1).expect("run completes");
    assert_eq!(report.turns_completed, 1, "usage-only turn commits");
}

/// Codec round-trips the hostile model id and the null cost.
#[test]
fn codec_roundtrips_hostile_model_and_null_cost() {
    let record = billed("weird\"model\\with\nnewline☃", 1, 2, None);
    let encoded = record.encode();
    assert!(!encoded.contains('\n'), "one line: {encoded:?}");
    let parsed = CallUsage::parse(&encoded).expect("round-trips");
    assert_eq!(parsed, record);
}

/// The parser refuses version drift, garbage, truncation, and
/// overflowing counters instead of inventing a record.
#[test]
fn codec_refuses_garbage_and_drift() {
    assert!(CallUsage::parse("not json").is_none());
    assert!(CallUsage::parse("").is_none());
    let record = billed("gpt-4o", 1, 1, Some(1));
    let encoded = record.encode();
    // Truncated mid-model.
    assert!(CallUsage::parse(&encoded[..20]).is_none());
    // Wrong schema version.
    let tag = format!("\"v\":{USAGE_SCHEMA_VERSION}");
    let drifted = encoded.replacen(&tag, &format!("\"v\":{}", USAGE_SCHEMA_VERSION + 1), 1);
    assert!(CallUsage::parse(&drifted).is_none());
    // Counter overflowing u32 must not truncate into a record.
    assert!(
        CallUsage::parse(&encoded.replacen("\"attempts\":1", "\"attempts\":99999999999", 1))
            .is_none()
    );
    // Missing cost field is not a record.
    assert!(CallUsage::parse(&encoded.replacen(",\"cost_usd_micro\":1", "", 1)).is_none());
    // Schema version constant matches the encoded tag.
    assert!(encoded.starts_with(&format!("{{\"v\":{USAGE_SCHEMA_VERSION}")));
}

/// v1 lines (before `via`) still parse, with `via: None`: old
/// journals keep their usage. v2 round-trips a routed call.
#[test]
fn codec_reads_v1_and_roundtrips_via() {
    let v1 = "{\"v\":1,\"model\":\"gpt-4o\",\"prompt\":1,\"completion\":1,\"total\":2,\"cost_usd_micro\":1,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}";
    let parsed = CallUsage::parse(v1).expect("v1 parses");
    assert_eq!(parsed.model, "gpt-4o");
    assert_eq!(parsed.via, None, "v1 predates via");
    let mut routed = billed("claude-haiku-4-5", 3, 4, Some(9));
    routed.via = Some("auto".to_string());
    let encoded = routed.encode();
    assert!(
        encoded.contains("\"via\":\"auto\""),
        "via encodes: {encoded}"
    );
    assert_eq!(CallUsage::parse(&encoded).expect("v2 round-trips"), routed);
}

/// v3 round-trips the cache split, and v1/v2 lines (before the
/// split) parse with zero cache: old journals keep their usage,
/// and their folded prompt counts stay untouched.
#[test]
fn codec_roundtrips_cache_and_reads_pre_split_lines_as_zero() {
    let mut cached = billed("claude-sonnet-4-5", 10, 4, Some(9));
    cached.cache_read_tokens = 30;
    cached.cache_write_tokens = 20;
    let encoded = cached.encode();
    assert_eq!(CallUsage::parse(&encoded).expect("v3 round-trips"), cached);
    let v2 = "{\"v\":2,\"model\":\"claude-sonnet-4-5\",\"via\":null,\"prompt\":60,\"completion\":4,\"total\":64,\"cost_usd_micro\":9,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}";
    let parsed = CallUsage::parse(v2).expect("v2 parses");
    assert_eq!(parsed.prompt_tokens, 60, "the folded count stays as-is");
    assert_eq!(parsed.cache_read_tokens, 0, "v2 predates the split");
    assert_eq!(parsed.cache_write_tokens, 0, "v2 predates the split");
    let v1 = "{\"v\":1,\"model\":\"gpt-4o\",\"prompt\":1,\"completion\":1,\"total\":2,\"cost_usd_micro\":1,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}";
    let parsed = CallUsage::parse(v1).expect("v1 parses");
    assert_eq!(parsed.cache_read_tokens, 0, "v1 predates the split");
    assert_eq!(parsed.cache_write_tokens, 0, "v1 predates the split");
}

/// v4 records carry the `reported` flag explicitly; incomplete usage
/// round-trips without becoming a zero-billed turn, and pre-v4 lines
/// parse as reported so old journals keep their usage.
#[test]
fn codec_roundtrips_incomplete_usage_and_reads_pre_v4_as_reported() {
    let mut incomplete = billed("mystery-model", 0, 0, None);
    incomplete.reported = false;
    incomplete.pricing_version = 0;
    incomplete.latency_ms = 900;
    let encoded = incomplete.encode();
    assert!(
        encoded.contains("\"reported\":false"),
        "v4 encodes the flag: {encoded}"
    );
    assert_eq!(CallUsage::parse(&encoded).expect("round-trips"), incomplete);
    let mut reported = billed("mystery-model", 3, 4, None);
    reported.reported = true;
    assert_eq!(
        CallUsage::parse(&reported.encode()).expect("reported round-trips"),
        reported
    );
    for legacy in [
        "{\"v\":1,\"model\":\"gpt-4o\",\"prompt\":1,\"completion\":1,\"total\":2,\"cost_usd_micro\":1,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}",
        "{\"v\":2,\"model\":\"gpt-4o\",\"via\":null,\"prompt\":1,\"completion\":1,\"total\":2,\"cost_usd_micro\":1,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}",
        "{\"v\":3,\"model\":\"gpt-4o\",\"via\":null,\"prompt\":1,\"completion\":1,\"total\":2,\"cache_read\":0,\"cache_write\":0,\"cost_usd_micro\":1,\"latency_ms\":12,\"attempts\":1,\"pricing_v\":1}",
    ] {
        let parsed = CallUsage::parse(legacy).expect("legacy usage parses");
        assert!(parsed.reported, "pre-v4 lines are reported: {legacy}");
    }
    assert!(
        CallUsage::parse(&encoded.replacen(",\"reported\":false", "", 1)).is_none(),
        "a v4 line without the flag is refused, not guessed"
    );
    assert!(
        CallUsage::parse(&encoded.replacen("\"reported\":false", "\"reported\":falsex", 1))
            .is_none(),
        "a junk suffix on the flag is refused"
    );
}

/// A run that ends at `RunEnd` without an explicit `TurnEnd` still
/// commits its usage and text.
///
/// Every usage fixture in this file ends each turn with an explicit
/// `ProviderEvent::TurnEnd`. That means the implicit flush at `RunEnd` —
/// `if turn_dirty { self.end_turn(..) }` — was never exercised for
/// journaling, and it is the path a real streaming run takes: a provider
/// that ends the stream at `RunEnd` rather than closing each turn
/// explicitly is ordinary, not exotic.
///
/// The consequence of losing it is silent and expensive. Text chunks and
/// usage frames are appended to the writer's buffer as they arrive;
/// durability comes from `writer.commit()` inside `end_turn`. With no
/// `TurnEnd` and no implicit flush, the loop returns with a completed
/// report while the frames it appended are still uncommitted — so the run
/// reports what it did and the journal does not contain it. Billing
/// entries vanish with no error anywhere.
///
/// This is also the other half of the atomicity claim. "A crash before
/// commit loses at most the in-flight turn" holds because usage and text
/// commit together in `end_turn`; this asserts that the commit actually
/// happens for a turn whose boundary arrived as `RunEnd`.
#[test]
fn a_run_ending_at_run_end_commits_its_usage_without_an_explicit_turn_end() {
    let dir = root("runend-flush");
    let set_dir = dir.join("set");
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 26,
        },
        ToolCatalog::default(),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 8,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        NullExecutor,
        QueuedProvider {
            // Text and usage, then straight to RunEnd: no TurnEnd at all.
            events: VecDeque::from([
                ProviderEvent::TextChunk(b"streamed".to_vec()),
                ProviderEvent::Usage(billed("gpt-4o-mini", 11, 4, Some(3))),
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    let report = agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    assert_eq!(
        report.turns_completed, 1,
        "the turn completed, so it is billable work rather than an \
         abandoned tail"
    );

    // The live report and the journal must agree. A flush regression
    // shows up here and nowhere else: the report is built from the
    // provider events regardless of what reached the writer.
    let durable = usage_frames(&set_dir);
    assert_eq!(
        durable.len(),
        1,
        "and the usage frame is durable, not still sitting in the \\
         uncommitted buffer: {durable:?}"
    );
    assert_eq!(
        durable[0].prompt_tokens, 11,
        "with the tokens the report claimed: {durable:?}"
    );
}

/// The hand-rolled field readers must fail a frame that is not
/// exactly the encoder's object: a torn tail (no closing brace),
/// trailing bytes after the object, and a number with junk after
/// its digits all used to parse, taking a torn or tampered value
/// as billed truth. The round-trip of a model that itself
/// contains a field needle stays exact (esc defeats the needle).
#[test]
fn usage_and_run_fact_parsers_fail_torn_or_junky_frames() {
    use looplib::{CallUsage, RunFact};
    let base = CallUsage {
        model: "m".to_string(),
        via: None,
        prompt_tokens: 10,
        completion_tokens: 20,
        total_tokens: 30,
        cache_read_tokens: 1,
        cache_write_tokens: 2,
        cost_usd_micro: None,
        latency_ms: 5,
        attempts: 1,
        pricing_version: 7,
        reported: true,
    };
    let enc = base.encode();
    assert!(
        CallUsage::parse(&enc).is_some(),
        "the encoder's own line parses"
    );
    let torn = enc.trim_end_matches('}');
    assert!(CallUsage::parse(torn).is_none(), "a torn tail is not usage");
    assert!(
        CallUsage::parse(&format!("{enc} junk")).is_none(),
        "trailing bytes fail"
    );
    let junknum = enc.replace("\"prompt\":10", "\"prompt\":10x");
    assert!(
        CallUsage::parse(&junknum).is_none(),
        "a junk suffix fails the number"
    );
    let nuljunk = enc.replace("\"via\":null", "\"via\":nullx");
    assert!(CallUsage::parse(&nuljunk).is_none(), "nullx is not null");
    let mut evil = base.clone();
    evil.model = "x\",\"prompt\":999,".to_string();
    let back = CallUsage::parse(&evil.encode()).expect("the evil model round-trips");
    assert_eq!(back.model, evil.model);
    assert_eq!(
        back.prompt_tokens, 10,
        "the needle inside the model is inert"
    );

    let fact = RunFact::Call {
        call: "c1".to_string(),
        tool: "t".to_string(),
        subject: "s".to_string(),
        arguments: "a".to_string(),
        status: "done".to_string(),
        took_ms: 3,
        reason: "r".to_string(),
    };
    let enc = fact.encode().expect("encodes");
    assert!(RunFact::parse(&enc).is_some());
    assert!(
        RunFact::parse(enc.trim_end_matches('}')).is_none(),
        "a torn fact fails"
    );
    assert!(
        RunFact::parse(&format!("{enc} junk")).is_none(),
        "a junky fact fails"
    );
    let junknum = enc.replace("\"took_ms\":3", "\"took_ms\":3x");
    assert!(RunFact::parse(&junknum).is_none(), "a junky took_ms fails");
}
