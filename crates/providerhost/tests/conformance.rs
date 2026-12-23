//! Provider-over-subprocess conformance: the six published
//! fixtures. Every test drives a real supervised subprocess
//! (handshake, framed calls, notify, reaping) through the public
//! driver; no sleeps, only bounded reap watches.

use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::quota::QuotaConfig;
use corelib::segments::SegmentConfig;
use corelib::{BranchId, SessionId};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, ToolError, ToolExecutor,
};
use pluginapi::approval::{ApprovalPolicy, PolicyRule, ToolCatalog};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use providerhost::wire;
use providerhost::{DriverError, PollConfig, ResolveError, SubprocessProvider, TurnOutcome};
use supervise::{SuperviseConfig, Supervisor};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-provider"))
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-provider-host-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn pid(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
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

/// Spawns the fixture with `flags` as argv, registers `name` as a
/// committed `Provider` contribution, and returns the live pieces.
/// The driver is built per-test (it borrows the supervisor).
fn launch(
    dir: &Path,
    name: &str,
    script: &[String],
    flags: &[String],
) -> (Supervisor, Registry, PluginId) {
    let script_path = dir.join("script.jsonl");
    std::fs::write(&script_path, script.join("\n")).unwrap();
    let mut supervisor = Supervisor::new(SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::from_millis(10),
        restart_max: Duration::from_millis(50),
    });
    let plugin = pid(name);
    let mut args = vec![script_path.to_string_lossy().to_string()];
    args.extend(flags.iter().cloned());
    supervisor
        .spawn_supervised(plugin.clone(), &binary(), &args)
        .expect("fixture spawns");
    let registry = registered(name);
    (supervisor, registry, plugin)
}

fn registered(owner: &str) -> Registry {
    let mut registry = Registry::new();
    let staged = registry
        .stage(
            pid(owner),
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Provider,
                name: "scripted-provider".to_string(),
            }],
        )
        .expect("provider shape stages");
    let activators: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| {
            let activator: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            activator
        })
        .collect();
    registry.activate(staged, activators).expect("commits");
    registry
}

fn config() -> PollConfig {
    PollConfig {
        poll_deadline: Duration::from_secs(5),
        cancel_deadline: Duration::from_secs(5),
        max_idle_polls: 50,
        max_idle_wall: providerhost::DEFAULT_MAX_IDLE_WALL,
    }
}

fn text_line(body: &str) -> String {
    format!("{{\"event\":\"text\",\"data\":{body:?}}}")
}

#[test]
fn unregistered_provider_refuses_before_spawn() {
    let mut supervisor = Supervisor::new(SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::from_millis(10),
        restart_max: Duration::from_millis(50),
    });
    let registry = Registry::new();
    let error = SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
        .expect_err("no contribution refuses");
    assert_eq!(
        error,
        ResolveError::UnknownProvider("scripted-provider".to_string())
    );
}

#[test]
fn a_driver_bound_to_a_known_plugin_needs_no_registry() {
    let dir = scratch("known-plugin");
    let script = vec![
        text_line("hello"),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
    ];
    let (mut supervisor, _registry, plugin) = launch(&dir, "p-known", &script, &[]);
    // The plugin is known: the registry that resolved the name is not
    // needed to drive it, which is what lets a caller that already
    // resolved the provider keep driving it.
    let mut provider = SubprocessProvider::for_plugin(&mut supervisor, plugin, config());
    assert_eq!(
        provider.poll(3),
        ProviderEvent::TextChunk(b"hello".to_vec())
    );
    assert_eq!(provider.poll(4), ProviderEvent::TurnEnd);
}

#[test]
fn one_poll_reports_an_idle_turn_without_ending_it() {
    let dir = scratch("idle-poll");
    let script = vec![text_line("hello")];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-idle", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    // The script is spent: the plugin has nothing to say, and says so
    // by being idle. One round trip is one answer, and an idle answer
    // is not an ending — the caller decides how long to wait.
    assert_eq!(
        provider.poll_event(4),
        Ok(Some(ProviderEvent::TextChunk(b"hello".to_vec()))),
        "the first answer is the script's line"
    );
    assert_eq!(
        provider.poll_event(5),
        Ok(None),
        "an idle plugin ends no turn"
    );
    assert_eq!(
        provider.turn_outcome(),
        TurnOutcome::Pending,
        "and the turn is still live"
    );
}

/// A drained driver answers the poll instead of talking to the plugin
/// again.
///
/// `poll` refuses to touch a drained driver — our own cancel, a seen
/// `run_end`, or a latched failure — and resets the per-turn outcome
/// when the next turn starts. `poll_event` did neither: a caller that
/// drives the turn itself could poll a cancelled plugin again, and the
/// previous turn's `Complete` could mask the next turn's failure,
/// which is exactly what the per-turn outcome exists to prevent.
#[test]
fn a_drained_driver_answers_poll_event_without_touching_the_plugin() {
    let dir = scratch("drained-poll-event");
    let script = vec![text_line("hello"), "{\"event\":\"run_end\"}".to_string()];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-drained", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(
        provider.poll_event(3),
        Ok(Some(ProviderEvent::TextChunk(b"hello".to_vec()))),
        "the first answer is the script's line"
    );
    assert_eq!(
        provider.poll_event(4),
        Ok(Some(ProviderEvent::RunEnd)),
        "the run ends"
    );
    // The driver is drained now: further polls answer the drain
    // instead of issuing another round trip to a plugin whose run is
    // over.
    assert_eq!(
        provider.poll_event(5),
        Ok(Some(ProviderEvent::TurnEnd)),
        "a drained driver answers the drain"
    );
}

#[test]
fn streams_scripted_turn() {
    let dir = scratch("stream");
    let script = vec![
        text_line("hello "),
        text_line("world"),
        "{\"event\":\"tool_call\",\"id\":\"c1\",\"name\":\"fs_read\",\"args\":\"{}\"}".to_string(),
        "{\"event\":\"usage\",\"prompt\":3,\"completion\":5,\"total\":8,\"cache_read\":2,\"cache_write\":1}".to_string(),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
        "{\"event\":\"run_end\"}".to_string(),
    ];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-stream", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(
        provider.poll(7),
        ProviderEvent::TextChunk(b"hello ".to_vec())
    );
    assert_eq!(
        provider.poll(8),
        ProviderEvent::TextChunk(b"world".to_vec())
    );
    assert_eq!(
        provider.poll(9),
        ProviderEvent::ToolCall {
            id: "c1".to_string(),
            name: "fs_read".to_string(),
            args: b"{}".to_vec(),
        }
    );
    // Usage is transparent: the next poll skips it to the finish.
    assert_eq!(provider.poll(10), ProviderEvent::TurnEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    assert_eq!(
        provider.usage(),
        providerhost::UsageCounters {
            prompt: 3,
            completion: 5,
            total: 8,
            cache_read: 2,
            cache_write: 1,
        }
    );
    assert_eq!(
        provider.last_finish(),
        Some(providerhost::wire::FinishReason::Stop)
    );
    assert!(provider.take_error().is_none());
    // The stream stays open past a bare finish: the next poll
    // reaches the plugin and returns the run end.
    assert_eq!(provider.poll(11), ProviderEvent::RunEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    // After `run_end` the driver drains without plugin calls.
    assert_eq!(provider.poll(12), ProviderEvent::TurnEnd);
    supervisor.shutdown_all();
}

#[test]
fn provider_drives_agent_loop_unchanged() {
    let plug_dir = scratch("loop-plug");
    let script = vec![
        text_line("done"),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
        "{\"event\":\"run_end\"}".to_string(),
    ];
    let (mut supervisor, registry, _plugin) = launch(&plug_dir, "p-loop", &script, &[]);
    let provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    struct NullExecutor;
    impl ToolExecutor for NullExecutor {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            panic!("no tools in this script, called {name}")
        }
    }
    // The quota ledger scans the PARENT of the segments dir, so
    // the session root lives in its own scratch dir, far from the
    // plugin script file.
    let session_root = scratch("loop-session");
    let set_dir = session_root.join("run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        SessionId::new("s-provider-loop").unwrap(),
        BranchId::new("b").unwrap(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        ToolCatalog::build(&Registry::new(), vec![]).expect("empty catalog"),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 4,
            max_turn_bytes: 1 << 20,
            admission: corelib::segments::AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        NullExecutor,
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(looplib::RunOutcome::Completed));
    assert_eq!(report.turns_completed, 1);
    supervisor.shutdown_all();
}

#[test]
fn mid_stream_cancel_ends_turn_cancelled() {
    let dir = scratch("cancel");
    let script = vec![
        text_line("a"),
        text_line("b"),
        text_line("c-never"),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
    ];
    let (mut supervisor, registry, plugin) = launch(&dir, "p-cancel", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"a".to_vec()));
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"b".to_vec()));
    provider.cancel();
    // Drain: nothing further leaks after cancel.
    for _ in 0..4 {
        assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    }
    assert_eq!(provider.turn_outcome(), TurnOutcome::Cancelled);
    assert!(provider.take_error().is_none());
    drop(provider);
    // The plugin observed BOTH channels: the notify (FIFO before
    // the call on the shared pipe) and the deterministic call.
    let ack = supervisor
        .call(&plugin, "provider/cancel", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("cancel acks");
    assert_eq!(ack, b"{\"cancelled\":true}");
    // And the stream itself latched cancelled.
    let next = supervisor
        .call(
            &plugin,
            "provider/poll",
            b"{\"now_ms\":1}",
            Duration::from_secs(5),
        )
        .expect("plugin alive")
        .expect("poll answers");
    assert_eq!(
        wire::parse_event(&next).expect("parses"),
        wire::WireEvent::Finish(wire::FinishReason::Cancelled)
    );
    supervisor.shutdown_all();
}

#[test]
fn transport_death_ends_turn_unknown() {
    let dir = scratch("death");
    let script = vec![
        text_line("a"),
        text_line("b"),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
    ];
    let (mut supervisor, registry, plugin) =
        launch(&dir, "p-death", &script, &["die-after=2".to_string()]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"a".to_vec()));
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"b".to_vec()));
    // The transport death is a failed turn — never a `TurnEnd` the
    // loop would journal `Completed`.
    assert!(matches!(
        provider.poll(0),
        ProviderEvent::TurnFailed(ref reason) if reason.contains("ExitedDuringCall")
    ));
    assert_eq!(provider.turn_outcome(), TurnOutcome::Unknown);
    let error = provider.take_error().expect("death latches");
    match error {
        // Genuine exit(1)-without-reply: stdout EOF maps to
        // ExitedDuringCall, pinned exactly (no disjunction).
        DriverError::Transport(head) => assert!(
            head.contains("ExitedDuringCall"),
            "death surfaces, got: {head}"
        ),
        other => panic!("death is transport, got: {other}"),
    }
    // No phantom finish: the driver holds no terminal reason.
    assert_eq!(provider.last_finish(), None);
    assert!(!supervisor.is_running(&plugin));
    supervisor.shutdown_all();
}

#[test]
fn exhaustion_without_finish_is_unknown() {
    let dir = scratch("exhaust");
    let script = vec![text_line("only")];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-exhaust", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"only".to_vec()));
    // The idle budget (50) burns with no sleeps: scripted idles
    // answer instantly, then the liveness bound fires.
    assert_eq!(
        provider.poll(0),
        ProviderEvent::TurnFailed("provider stalled on idle".to_string())
    );
    assert_eq!(provider.turn_outcome(), TurnOutcome::Unknown);
    assert_eq!(provider.take_error(), Some(DriverError::Stalled));
    supervisor.shutdown_all();
}

/// Wall-clock companion to the idle-count budget: with a zero
/// wall the first idle stalls even though the count budget (50)
/// is nowhere near burned. Deterministic by construction — no
/// sleeps, no timing: `elapsed() >= ZERO` is always true, and the
/// scripted idles answer instantly, so the stall lands on the
/// first idle either way. Guards the shape where every idle burns
/// a full `poll_deadline` round-trip with no time dimension.
#[test]
fn idle_wall_budget_stalls_before_the_count_budget() {
    let dir = scratch("wall");
    let script = vec![text_line("only")];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-wall", &script, &[]);
    let mut provider = SubprocessProvider::new(
        &mut supervisor,
        &registry,
        "scripted-provider",
        PollConfig {
            max_idle_polls: u32::MAX,
            max_idle_wall: Duration::ZERO,
            ..config()
        },
    )
    .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"only".to_vec()));
    assert_eq!(
        provider.poll(0),
        ProviderEvent::TurnFailed("provider stalled on idle".to_string())
    );
    assert_eq!(provider.turn_outcome(), TurnOutcome::Unknown);
    assert_eq!(provider.take_error(), Some(DriverError::Stalled));
    supervisor.shutdown_all();
}

/// A contributed provider writes the request in its own shape.
///
/// The host says what the model is asked — the model, the turns, the
/// tools — and the plugin writes it the way its own endpoint wants it.
/// That is the seam a provider contribution needs: without it, a
/// provider whose endpoint wants its own request shape would need a
/// change to `crates/provider`, and a fleet of workers running
/// different harnesses could not each bring its own.
#[test]
fn a_contributed_provider_writes_the_request_in_its_own_shape() {
    let dir = scratch("shape");
    // The provider's own wire: a local endpoint that stands in for the
    // endpoint the contributed provider talks to.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("the endpoint binds");
    let endpoint = listener.local_addr().expect("the endpoint has an address");
    let script = vec![text_line("only")];
    let flags = vec![format!("endpoint={endpoint}")];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-shape", &script, &flags);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");

    let request = wire::Request {
        model: "fixture-model".to_string(),
        messages: vec![
            wire::RequestMessage {
                role: "user".to_string(),
                content: "the first question".to_string(),
                tool_call_id: None,
            },
            wire::RequestMessage {
                role: "tool".to_string(),
                content: "the tool said this".to_string(),
                tool_call_id: Some("call-1".to_string()),
            },
        ],
        tools: vec![wire::RequestTool {
            name: "read".to_string(),
            description: "read a file".to_string(),
            schema: "{\"type\":\"object\"}".to_string(),
        }],
    };
    provider
        .send_request(&request)
        .expect("the plugin takes the request");

    // What the plugin put on its own wire.
    let (mut stream, _) = listener.accept().expect("the provider connects");
    let mut wire_bytes = Vec::new();
    stream
        .read_to_end(&mut wire_bytes)
        .expect("the wire is read");
    let text = String::from_utf8_lossy(&wire_bytes);
    assert!(
        text.contains("\"fixture-v1\""),
        "the request is the provider's own shape: {text}"
    );
    assert!(
        text.contains("the first question") && text.contains("the tool said this"),
        "and it carries what the model is asked: {text}"
    );
    assert!(
        text.contains("read") && text.contains("the tool said this"),
        "the tool the model may call is in it: {text}"
    );
    assert!(
        text.contains("\"turns\"") && !text.contains("\"messages\""),
        "and it is the provider's shape, not the host's: {text}"
    );
    supervisor.shutdown_all();
}

/// The request never reaches the wire when the plugin refuses it.
///
/// A provider that cannot answer says so, and the caller learns that
/// before the turn starts rather than after it produced nothing.
#[test]
fn a_refused_request_is_refused_not_swallowed() {
    let dir = scratch("refused");
    let script = vec![text_line("only")];
    // The fixture has no endpoint, so it has nowhere to put a request.
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-refused", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    let error = provider
        .send_request(&wire::Request::default())
        .expect_err("the refusal is refused, not swallowed");
    assert!(
        matches!(error, DriverError::Plugin { .. }),
        "the refusal is the plugin's own: {error:?}"
    );
    supervisor.shutdown_all();
}

#[test]
fn finish_and_usage_reported() {
    let dir = scratch("usage");
    let script = vec![
        "{\"event\":\"usage\",\"prompt\":1,\"completion\":2,\"total\":3,\"cache_read\":4,\"cache_write\":5}".to_string(),
        "{\"event\":\"usage\",\"prompt\":10,\"completion\":20,\"total\":30,\"cache_read\":6,\"cache_write\":7}".to_string(),
        "{\"event\":\"finish\",\"reason\":\"length\"}".to_string(),
    ];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-usage", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    assert_eq!(
        provider.usage(),
        providerhost::UsageCounters {
            prompt: 11,
            completion: 22,
            total: 33,
            cache_read: 10,
            cache_write: 12,
        }
    );
    assert_eq!(provider.last_finish(), Some(wire::FinishReason::Length));
    supervisor.shutdown_all();
}

#[test]
fn backpressure_bounds_host_memory() {
    let dir = scratch("backpressure");
    let mut script: Vec<String> = (0..200).map(|i| text_line(&format!("e-{i}"))).collect();
    script.push("{\"event\":\"finish\",\"reason\":\"tool_calls\"}".to_string());
    let (mut supervisor, registry, plugin) = launch(&dir, "p-back", &script, &[]);
    {
        let mut provider =
            SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
                .expect("registered");
        // Five pulls consume exactly five events; the host holds at
        // most one event at a time (pull, never push).
        for i in 0..5 {
            assert_eq!(
                provider.poll(0),
                ProviderEvent::TextChunk(format!("e-{i}").into_bytes())
            );
        }
    }
    // A fresh driver resumes the same stream (driver holds no
    // stream state); the rest drains intact, in order, no loss.
    assert!(supervisor.is_running(&plugin));
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    let mut rest = 0;
    for _ in 0..300 {
        match provider.poll(0) {
            ProviderEvent::TextChunk(_) => rest += 1,
            ProviderEvent::TurnEnd => break,
            other => panic!("unexpected event: {other:?}"),
        }
    }
    assert_eq!(rest, 195);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    assert_eq!(provider.last_finish(), Some(wire::FinishReason::ToolCalls));
    supervisor.shutdown_all();
}

#[test]
fn oversize_event_refuses_without_phantom_finish() {
    let dir = scratch("oversize");
    let (mut supervisor, registry, plugin) = launch(
        &dir,
        "p-big",
        &["{\"event\":\"idle\"}".to_string()],
        &["big".to_string()],
    );
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert!(matches!(
        provider.poll(0),
        ProviderEvent::TurnFailed(ref reason) if reason.contains("CallOutputLimit")
    ));
    assert_eq!(provider.turn_outcome(), TurnOutcome::Unknown);
    let error = provider.take_error().expect("budget latches");
    match error {
        DriverError::Transport(head) => assert!(
            head.contains("CallOutputLimit"),
            "budget refusal surfaces, got: {head}"
        ),
        other => panic!("oversize is transport, got: {other}"),
    }
    assert_eq!(provider.last_finish(), None);
    // The over-budget child is gone; the supervisor stays healthy.
    assert!(!supervisor.is_running(&plugin));
    supervisor.shutdown_all();
}

#[test]
fn provider_sent_finish_cancelled_is_complete() {
    // Cancelled-exclusivity, converse: a provider-sent
    // `finish/cancelled` with NO driver cancel() is a clean
    // Complete (the provider ended the turn itself).
    let dir = scratch("self-cancel");
    let script = vec![
        text_line("a"),
        "{\"event\":\"finish\",\"reason\":\"cancelled\"}".to_string(),
    ];
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-selfcancel", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"a".to_vec()));
    assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    assert_eq!(provider.last_finish(), Some(wire::FinishReason::Cancelled));
    assert!(provider.take_error().is_none());
    supervisor.shutdown_all();
}

#[test]
fn usage_frames_do_not_burn_idle_budget() {
    // 60 productive usage frames under an idle budget of 50 must
    // NOT stall: only idle/empty frames burn the budget.
    let dir = scratch("usage-idle");
    let mut script: Vec<String> = (0..60)
        .map(|i| format!("{{\"event\":\"usage\",\"prompt\":{i},\"completion\":1,\"total\":1,\"cache_read\":1,\"cache_write\":1}}"))
        .collect();
    script.push("{\"event\":\"finish\",\"reason\":\"stop\"}".to_string());
    let (mut supervisor, registry, _plugin) = launch(&dir, "p-usageidle", &script, &[]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    assert_eq!(
        provider.usage(),
        providerhost::UsageCounters {
            prompt: (0..60).sum(),
            completion: 60,
            total: 60,
            cache_read: 60,
            cache_write: 60,
        }
    );
    supervisor.shutdown_all();
}

#[test]
fn driver_usage_counters_become_no_ledger_frames() {
    // The ledger boundary says the driver "does not synthesize ledger
    // facts" from plugin counters: it accumulates them, and stops
    // there. `finish_and_usage_reported` proved the accumulation and
    // `usage_frames_do_not_burn_idle_budget` proved the liveness, but
    // both drove the driver directly, so neither could see what the
    // *loop* writes. The tempting regression is to synthesize a
    // `CallUsage` at `finish` and feed it upstream as
    // `ProviderEvent::Usage` — the counters are already in hand, and
    // the wire's missing model id is exactly the field a caller would
    // paper over with a placeholder. That would fabricate a billed
    // turn out of thin air.
    //
    // So: drive a scripted turn that reports real counters *and*
    // real text through the whole loop, then read the journal. The
    // text must be there (the fixture really ran) and no `Usage`
    // frame may be (the driver invents nothing).
    let plug_dir = scratch("usage-noledger-plug");
    let script = vec![
        r#"{"event":"usage","prompt":11,"completion":22,"total":33,"cache_read":7,"cache_write":9}"#.to_string(),
        text_line("billed-ish"),
        r#"{"event":"usage","prompt":1,"completion":2,"total":3,"cache_read":6,"cache_write":8}"#.to_string(),
        r#"{"event":"finish","reason":"stop"}"#.to_string(),
        r#"{"event":"run_end"}"#.to_string(),
    ];
    let (mut supervisor, registry, _plugin) = launch(&plug_dir, "p-noledger", &script, &[]);
    let provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    struct NullExecutor;
    impl ToolExecutor for NullExecutor {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            panic!("no tools in this script, called {name}")
        }
    }
    let session_root = scratch("usage-noledger-session");
    let set_dir = session_root.join("run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let session = SessionId::new("s-provider-usage-noledger").unwrap();
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session.clone(),
        BranchId::new("b").unwrap(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        ToolCatalog::build(&Registry::new(), vec![]).expect("empty catalog"),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 4,
            max_turn_bytes: 1 << 20,
            admission: corelib::segments::AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        NullExecutor,
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(looplib::RunOutcome::Completed));
    assert_eq!(report.turns_completed, 1);
    drop(agent_loop);
    supervisor.shutdown_all();

    let mut usage_frames = 0usize;
    let mut saw_text = false;
    corelib::segments::replay_session_dir(&set_dir, &session, |item| {
        let corelib::journal::ReplayItem::Record(record) = item else {
            return true;
        };
        match record.event().kind {
            corelib::EventKind::Usage => usage_frames += 1,
            corelib::EventKind::Message => {
                saw_text = true;
            }
            _ => {}
        }
        true
    })
    .expect("replay works");
    assert!(
        saw_text,
        "the scripted turn really ran: the journal must hold its text"
    );
    assert_eq!(
        usage_frames, 0,
        "driver counters must not become CallUsage frames: the poll wire carries no model id \
         or pricing version, so the driver has no honest ledger fact to build"
    );
}

#[test]
fn second_turn_failure_reports_unknown() {
    // Per-turn outcome: a clean first turn must not mask a
    // second turn's transport death.
    let dir = scratch("second-death");
    let script = vec![
        text_line("a"),
        "{\"event\":\"finish\",\"reason\":\"stop\"}".to_string(),
    ];
    let (mut supervisor, registry, plugin) =
        launch(&dir, "p-seconddeath", &script, &["die-after=2".to_string()]);
    let mut provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    assert_eq!(provider.poll(0), ProviderEvent::TextChunk(b"a".to_vec()));
    assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    assert_eq!(provider.turn_outcome(), TurnOutcome::Complete);
    // The next poll starts a new turn (outcome resets), then the
    // plugin dies mid-turn: Unknown with a latched error, read as
    // a failed turn, never a completed one.
    assert!(matches!(
        provider.poll(0),
        ProviderEvent::TurnFailed(ref reason) if reason.contains("ExitedDuringCall")
    ));
    assert_eq!(provider.turn_outcome(), TurnOutcome::Unknown);
    assert!(provider.take_error().is_some());
    // The last seen finish is still the first turn's.
    assert_eq!(provider.last_finish(), Some(wire::FinishReason::Stop));
    assert!(!supervisor.is_running(&plugin));
    supervisor.shutdown_all();
}

#[test]
fn provider_death_through_loop_journals_failed_and_stops() {
    // A provider death is journaled as a `Failed` turn and ends
    // the run — honest at the loop layer without consulting the
    // driver's `take_error()` side-channel. Before the error
    // channel, a driver-failure `TurnEnd` was indistinguishable
    // from a clean one, so the failed turns journaled as
    // `Completed` and the drained `TurnEnd`s repeated until
    // `TurnLimit`.
    let plug_dir = scratch("loop-death-plug");
    let script = vec![text_line("x")];
    let (mut supervisor, registry, _plugin) = launch(
        &plug_dir,
        "p-loopdeath",
        &script,
        &["die-after=1".to_string()],
    );
    let provider =
        SubprocessProvider::new(&mut supervisor, &registry, "scripted-provider", config())
            .expect("registered");
    struct NullExecutor;
    impl ToolExecutor for NullExecutor {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            panic!("no tools in this script, called {name}")
        }
    }
    let session_root = scratch("loop-death-session");
    let set_dir = session_root.join("run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        SessionId::new("s-provider-loop-death").unwrap(),
        BranchId::new("b").unwrap(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        ToolCatalog::build(&Registry::new(), vec![]).expect("empty catalog"),
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns: 3,
            max_turn_bytes: 1 << 20,
            admission: corelib::segments::AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        NullExecutor,
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run completes");
    // The failure ends the run immediately: one journaled `Failed`
    // turn, never the old completed-turn churn to the turn limit.
    assert_eq!(report.outcome, Some(looplib::RunOutcome::Failed));
    assert_eq!(report.turns_completed, 1);
    let mut markers = agent_loop.turn_markers().expect("markers replay");
    assert_eq!(markers.len(), 1, "markers: {markers:?}");
    assert_eq!(
        markers.remove(0).outcome,
        looplib::TurnOutcome::Failed,
        "the failed turn journals `failed`, not `completed`"
    );
    supervisor.shutdown_all();
}

/// The shared conformance suite runs the scripted fixture:
/// protocol + clean shutdown + a two-poll walk ending in
/// `finish`. Driver semantics stay in the tests above; the
/// suite pins the wire the driver depends on.
#[test]
fn shared_conformance_suite() {
    use conformance::{PluginTarget, ProviderCase, Suite};
    let dir = std::env::temp_dir().join(format!(
        "wisp-conform-suite-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    let script = dir.join("script.jsonl");
    std::fs::write(
        &script,
        "{\"event\":\"text\",\"data\":\"hello\"}\n{\"event\":\"finish\",\"reason\":\"stop\"}\n",
    )
    .unwrap();
    let target = PluginTarget::new(
        PathBuf::from(env!("CARGO_BIN_EXE_fixture-provider")),
        vec![script.to_string_lossy().to_string()],
    );
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .providers(vec![ProviderCase {
            polls: 2,
            terminal_event: "finish".to_string(),
        }])
        .run(&target);
    assert_eq!(report.failed(), 0, "{}", report.render(&target));
}
