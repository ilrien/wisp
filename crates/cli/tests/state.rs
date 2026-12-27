//! `wisp state` tests (C9): a scripted session replays through the
//! real binary, and the state answers the supervisor's questions —
//! which session, which pair, what spend, how full the context is.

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

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    std::env::temp_dir().join(format!("wisp-c9-state-{tag}-{}-{id}", std::process::id()))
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

/// The project tag `recall_model` keys the last-model memory on:
/// alphanumerics of the canonical root (last 56) plus the root
/// string's length. Mirrored here so the fixture stages the file
/// the binary reads.
fn project_tag(root: &std::path::Path) -> String {
    let abs = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let text = abs.to_string_lossy();
    let kept: String = text.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    let tail = if kept.len() > 56 {
        kept[kept.len() - 56..].to_string()
    } else {
        kept
    };
    format!("{tail}-{}", text.len())
}

/// `wisp state` reports the session, the recalled pair, the spend,
/// and the context fill: one billed turn of 800 tokens against a
/// 1000-token window reads 80.0%, and every settled fact shows.
#[test]
fn state_reports_session_pair_spend_and_context_fill() {
    let home = scratch("home");
    let dir = scratch("root");
    std::fs::create_dir_all(&home).expect("home");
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
                ProviderEvent::Usage(billed("glm-5", 800, 50, Some(100))),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    // The recalled pair and the window it fills against.
    std::fs::write(
        home.join(format!("last-model--{}.json", project_tag(&dir))),
        r#"{"provider":"zai","model":"glm-5"}"#,
    )
    .expect("last-model writes");
    std::fs::write(
        home.join("pricing-zai.json"),
        r#"{"source":"fixture","fetched_at":1,"rates":{},"windows":{"glm-5":1000}}"#,
    )
    .expect("overlay writes");

    let output = Command::new(wisp())
        .arg("state")
        .arg(&dir)
        .env(
            config::credentials::CREDENTIALS_FILE_ENV,
            home.join("credentials.env"),
        )
        .output()
        .expect("state runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("session: chat"), "{stdout}");
    assert!(stdout.contains("live: zai/glm-5"), "{stdout}");
    assert!(stdout.contains("billed turns: 1"), "{stdout}");
    assert!(stdout.contains("prompt tokens: 800"), "{stdout}");
    assert!(
        stdout.contains("context: 80.0% of 1000 window (800 tokens)"),
        "{stdout}"
    );
}

/// Without a recalled pair there is no window to fill against: the
/// spend still reports, the context line stays silent, and the live
/// line says `none` rather than guessing.
#[test]
fn state_without_a_pair_reports_spend_and_no_context() {
    let home = scratch("home");
    let dir = scratch("root");
    std::fs::create_dir_all(&home).expect("home");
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
                ProviderEvent::Usage(billed("glm-5", 800, 50, Some(100))),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    )
    .expect("loop opens");
    agent_loop.run(1).expect("run completes");
    drop(agent_loop);

    let output = Command::new(wisp())
        .arg("state")
        .arg(&dir)
        .env(
            config::credentials::CREDENTIALS_FILE_ENV,
            home.join("credentials.env"),
        )
        .output()
        .expect("state runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("live: none"), "{stdout}");
    assert!(stdout.contains("billed turns: 1"), "{stdout}");
    assert!(
        !stdout.contains("context:"),
        "no pair means no percentage: {stdout}"
    );
}
