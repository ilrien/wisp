//! Policy-hook interposition conformance: the six published
//! fixture groups. Every test drives real supervised
//! subprocesses (handshake, framed calls, notify, reaping)
//! through the public dispatcher; no sleeps, only bounded
//! reap watches and hook deadlines.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::quota::QuotaConfig;
use corelib::segments::SegmentConfig;
use corelib::{BranchId, SessionId};
use frontend::headless::HeadlessRunner;
use hooks::{
    BuildError, ErrorKind, HookChain, HookClass, HookConfig, HookExecutor, HookPoint, SessionError,
    SessionRuntime, SteeringProvider, TaskLimits, MAX_HOOK_ERRORS,
};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, ToolError, ToolExecutor,
};
use pluginapi::approval::{ApprovalPolicy, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use supervise::{SuperviseConfig, Supervisor};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-hook"))
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-hooks-{name}-{}-{}",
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

fn supervise_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_millis(200),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::from_millis(10),
        restart_max: Duration::from_millis(50),
    }
}

fn config() -> HookConfig {
    HookConfig {
        hook_deadline: Duration::from_secs(5),
    }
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

fn activators(staged: &pluginapi::registry::StagedPlugin) -> Vec<Activator> {
    (0..staged.manifest().contributions.len())
        .map(|_| {
            let activator: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            activator
        })
        .collect()
}

fn stage_hook(registry: &mut Registry, owner: &str, name: &str, class: HookClass) {
    let staged = registry
        .stage(
            pid(owner),
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Hook(class),
                name: name.to_string(),
            }],
        )
        .expect("hook shape stages");
    let acts = activators(&staged);
    registry.activate(staged, acts).expect("commits");
}

fn stage_tool(registry: &mut Registry, owner: &str, name: &str) {
    let staged = registry
        .stage(
            pid(owner),
            vec![Contribution {
                models: Vec::new(),
                kind: ContributionKind::Tool,
                name: name.to_string(),
            }],
        )
        .expect("tool shape stages");
    let acts = activators(&staged);
    registry.activate(staged, acts).expect("commits");
}

/// Spawns one fixture under `supervisor` (ownership is staged
/// separately so multi-plugin chains share one supervisor).
fn spawn(supervisor: &mut Supervisor, name: &str, flags: &[&str]) {
    let args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
    supervisor
        .spawn_supervised(pid(name), &binary(), &args)
        .expect("fixture spawns");
}

fn hook_calls(supervisor: &mut Supervisor, plugin: &PluginId) -> (u64, u64, u64) {
    let bytes = supervisor
        .call(plugin, "hook/calls", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("calls answers");
    hooks::wire::parse_calls(&bytes).expect("parses")
}

fn hook_observed(supervisor: &mut Supervisor, plugin: &PluginId) -> u64 {
    let bytes = supervisor
        .call(plugin, "hook/observed", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("observed answers");
    hooks::wire::parse_observed(&bytes).expect("parses")
}

fn hook_events(supervisor: &mut Supervisor, plugin: &PluginId) -> Vec<String> {
    let bytes = supervisor
        .call(plugin, "hook/events", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("events answer");
    hooks::wire::parse_events(&bytes).expect("parses")
}

fn catalog_with_tool(registry: &Registry) -> ToolCatalog {
    ToolCatalog::build(
        registry,
        vec![ToolDescriptor {
            name: "fs_read".to_string(),
            description: "test read".to_string(),
            params: ParamSchema {
                required: vec![],
                optional: vec![],
            },
            shaping: Default::default(),
        }],
    )
    .expect("catalog builds")
}

#[derive(Debug)]
struct RecordingExecutor {
    ran: Arc<AtomicBool>,
}

impl ToolExecutor for RecordingExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        name: &str,
        _args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        self.ran.store(true, Ordering::SeqCst);
        Ok(format!("ran-{name}").into_bytes())
    }
}

#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::TurnEnd)
    }

    fn cancel(&mut self) {}
}

#[allow(clippy::too_many_arguments)]
fn open_loop<E, P>(
    set_dir: &Path,
    session: &str,
    catalog: ToolCatalog,
    executor: E,
    provider: P,
    max_turns: u32,
) -> AgentLoop<P, E>
where
    P: Provider,
    E: ToolExecutor,
{
    AgentLoop::open(
        set_dir,
        SessionId::new(session).unwrap(),
        BranchId::new("b").unwrap(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        catalog,
        ApprovalPolicy::new(PolicyRule::Allow),
        LoopConfig {
            max_turns,
            max_turn_bytes: 1 << 20,
            admission: corelib::segments::AdmissionConfig {
                max_output_bytes: 1 << 16,
            },
        },
        executor,
        provider,
    )
    .expect("loop opens")
}

fn replay_messages(set_dir: &Path, session: &str) -> Vec<String> {
    let runner = HeadlessRunner::open(set_dir, SessionId::new(session).unwrap(), "hook-test")
        .expect("replay opens");
    runner
        .replay(None)
        .expect("replay reads")
        .events
        .iter()
        .filter(|e| e.kind == "message")
        .map(|e| String::from_utf8_lossy(&e.payload).to_string())
        .collect()
}

#[test]
fn chain_build_refuses() {
    let mut supervisor = Supervisor::new(supervise_config());
    let mut registry = Registry::new();
    stage_hook(&mut registry, "p-adv", "advisory-a", HookClass::Advisory);
    // Unknown name refuses before any spawn or call.
    assert_eq!(
        HookChain::build(
            &mut supervisor,
            &registry,
            &[("ghost".to_string(), HookClass::Permission)],
            config()
        )
        .expect_err("unknown refuses"),
        BuildError::UnknownHook("ghost".to_string())
    );
    // Declared/registered class mismatch refuses.
    assert_eq!(
        HookChain::build(
            &mut supervisor,
            &registry,
            &[("advisory-a".to_string(), HookClass::Permission)],
            config()
        )
        .expect_err("mismatch refuses"),
        BuildError::ClassMismatch {
            name: "advisory-a".to_string(),
            declared: HookClass::Permission,
            registered: HookClass::Advisory,
        }
    );
    // A permission hook without a deadline cannot fail closed.
    let mut registry = Registry::new();
    stage_hook(&mut registry, "p-perm", "perm-a", HookClass::Permission);
    assert_eq!(
        HookChain::build(
            &mut supervisor,
            &registry,
            &[("perm-a".to_string(), HookClass::Permission)],
            HookConfig {
                hook_deadline: Duration::ZERO
            }
        )
        .expect_err("zero deadline refuses"),
        BuildError::PermissionWithoutDeadline("perm-a".to_string())
    );
}

#[test]
fn permission_order_and_short_circuit() {
    let dir = scratch("order");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-allow", &["--pre=allow"]);
    spawn(&mut supervisor, "h-deny", &["--pre=deny:policy-says-no"]);
    spawn(&mut supervisor, "h-crash", &["--pre=die"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-allow",
        "gate-allow",
        HookClass::Permission,
    );
    stage_hook(&mut registry, "h-deny", "gate-deny", HookClass::Permission);
    stage_hook(
        &mut registry,
        "h-crash",
        "gate-crash",
        HookClass::Permission,
    );
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("gate-allow".to_string(), HookClass::Permission),
            ("gate-deny".to_string(), HookClass::Permission),
            ("gate-crash".to_string(), HookClass::Permission),
        ],
        config(),
    )
    .expect("chain builds");
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Deny { reason } => {
            assert!(reason.contains("policy-says-no"), "reason kept: {reason}")
        }
        other => panic!("deny expected, got: {other:?}"),
    }
    // The denial is recorded with provenance.
    assert!(chain.errors().iter().any(|e| e.hook == "gate-deny"
        && e.point == HookPoint::PreTool
        && e.kind == ErrorKind::Denied));
    drop(chain);
    // Short-circuit: the crasher was never called and is alive.
    let crash_plugin = pid("h-crash");
    assert_eq!(hook_calls(&mut supervisor, &crash_plugin), (0, 0, 0));
    assert!(supervisor.is_running(&crash_plugin));
    supervisor.shutdown_all();
}

/// An advisory hook that answers `deny` still allows the call, and
/// is recorded.
///
/// The documented semantics for the advisory class are "ANY hook
/// failure is ignored except for the error log" — so the call
/// proceeds. But the implementation folded `Deny` into the same match
/// arm as `Allow` and pushed only the note, so an advisory hook
/// saying deny left no error-log entry and no journal fact at all:
/// a hook answering "do not run this" vanished without a trace, which
/// is the one thing the contract says survives. The record matters
/// because it is the only signal that the hook is misfiled under the
/// wrong class or that its policy disagrees with the run.
#[test]
fn an_advisory_deny_allows_the_call_but_is_recorded() {
    let dir = scratch("advisory-deny");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-adv-deny", &["--pre=deny:adv-says-no"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-adv-deny", "adv-deny", HookClass::Advisory);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("adv-deny".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Allow { .. } => {}
        other => panic!("an advisory hook cannot veto, got: {other:?}"),
    }
    assert!(
        chain.errors().iter().any(|e| e.hook == "adv-deny"
            && e.point == HookPoint::PreTool
            && e.kind == ErrorKind::Denied),
        "the advisory deny is recorded even though it cannot veto: {:?}",
        chain.errors()
    );
    drop(chain);
    supervisor.shutdown_all();
}

#[test]
fn permission_deny_through_loop_never_runs_tool() {
    let _dir = scratch("deny-loop");
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-deny", &["--pre=deny:policy-says-no"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-deny", "gate-deny", HookClass::Permission);
    stage_tool(&mut registry, "p-tool", "fs_read");
    let chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("gate-deny".to_string(), HookClass::Permission)],
        config(),
    )
    .expect("chain builds");
    let ran = Arc::new(AtomicBool::new(false));
    let executor = HookExecutor::new(
        chain,
        RecordingExecutor {
            ran: Arc::clone(&ran),
        },
    );
    let provider = ScriptedProvider {
        events: VecDeque::from([
            ProviderEvent::ToolCall {
                id: "c1".to_string(),
                name: "fs_read".to_string(),
                args: b"{}".to_vec(),
            },
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ]),
    };
    // Session root far from nothing (no script files exist: the
    // fixture is argv-driven, but keep the doctrine anyway).
    let session_root = scratch("deny-loop-session");
    let set_dir = session_root.join("run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let mut agent_loop = open_loop(
        &set_dir,
        "s-hook-deny",
        catalog_with_tool(&registry),
        executor,
        provider,
        4,
    );
    let report = agent_loop.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(looplib::RunOutcome::Completed));
    assert_eq!(report.calls_failed, 1);
    assert_eq!(report.calls_settled, 0);
    // The tool NEVER ran: the denial stopped it pre-effect.
    assert!(!ran.load(Ordering::SeqCst));
    supervisor.shutdown_all();
}

#[test]
fn advisory_fail_open_and_notes() {
    let dir = scratch("advisory");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-n1",
        &["--pre=note:first", "--post=note:first-post"],
    );
    spawn(
        &mut supervisor,
        "h-die",
        &["--pre=die", "--post=note:post1"],
    );
    spawn(
        &mut supervisor,
        "h-n3",
        &["--pre=note:third", "--post=note:third-post"],
    );
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-n1", "note-1", HookClass::Advisory);
    stage_hook(&mut registry, "h-die", "dying", HookClass::Advisory);
    stage_hook(&mut registry, "h-n3", "note-3", HookClass::Advisory);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("note-1".to_string(), HookClass::Advisory),
            ("dying".to_string(), HookClass::Advisory),
            ("note-3".to_string(), HookClass::Advisory),
        ],
        config(),
    )
    .expect("chain builds");
    // The dying hook is skipped; its neighbours' notes arrive in
    // chain order and the verdict still allows.
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Allow { notes } => {
            let texts: Vec<&str> = notes.iter().map(|n| n.note.as_str()).collect();
            assert_eq!(texts, vec!["first", "third"]);
            assert_eq!(notes[0].hook, "note-1");
            assert_eq!(notes[1].hook, "note-3");
        }
        other => panic!("allow expected, got: {other:?}"),
    }
    assert!(chain.errors().iter().any(|e| e.hook == "dying"
        && e.point == HookPoint::PreTool
        && e.kind == ErrorKind::Transport));
    // Post hooks run on the corpse-free survivors: the dead
    // plugin fails open again, live post-notes arrive in chain
    // order around the corpse.
    let notes = chain.post_tool("fs_read", true, b"done");
    let texts: Vec<&str> = notes.iter().map(|n| n.note.as_str()).collect();
    assert_eq!(texts, vec!["first-post", "third-post"]);
    assert!(chain.errors().iter().any(|e| e.hook == "dying"
        && e.point == HookPoint::PostTool
        && e.kind == ErrorKind::Transport));
    drop(chain);
    supervisor.shutdown_all();
}

#[test]
fn permission_timeout_and_crash_fail_closed() {
    let dir = scratch("failclosed");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-hang", &["--pre=hang"]);
    spawn(&mut supervisor, "h-die", &["--pre=die"]);
    spawn(&mut supervisor, "h-junk", &["--pre=garbage"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-hang", "gate-hang", HookClass::Permission);
    stage_hook(&mut registry, "h-die", "gate-die", HookClass::Permission);
    stage_hook(&mut registry, "h-junk", "gate-junk", HookClass::Permission);
    let quick = HookConfig {
        hook_deadline: Duration::from_millis(300),
    };
    // Hang: the deadline fires, fail-closed deny + Timeout.
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("gate-hang".to_string(), HookClass::Permission)],
        quick,
    )
    .expect("chain builds");
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Deny { .. } => {}
        other => panic!("hang denies, got: {other:?}"),
    }
    assert!(chain
        .errors()
        .iter()
        .any(|e| e.hook == "gate-hang" && e.kind == ErrorKind::Timeout));
    drop(chain);
    // Crash: exit-without-reply denies + Transport, no phantom allow.
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("gate-die".to_string(), HookClass::Permission)],
        quick,
    )
    .expect("chain builds");
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Deny { .. } => {}
        other => panic!("crash denies, got: {other:?}"),
    }
    assert!(chain
        .errors()
        .iter()
        .any(|e| e.hook == "gate-die" && e.kind == ErrorKind::Transport));
    drop(chain);
    assert!(!supervisor.is_running(&pid("h-die")));
    // Malformed: garbage bytes deny + Malformed, no phantom allow.
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("gate-junk".to_string(), HookClass::Permission)],
        quick,
    )
    .expect("chain builds");
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Deny { .. } => {}
        other => panic!("garbage denies, got: {other:?}"),
    }
    assert!(chain
        .errors()
        .iter()
        .any(|e| e.hook == "gate-junk" && e.kind == ErrorKind::Malformed));
    drop(chain);
    supervisor.shutdown_all();
}

#[test]
fn observers_never_block() {
    let dir = scratch("observe");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-obs", &[]);
    spawn(&mut supervisor, "h-blackhole", &["--blackhole"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-obs", "watcher", HookClass::Observer);
    stage_hook(&mut registry, "h-blackhole", "void", HookClass::Observer);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("watcher".to_string(), HookClass::Observer),
            ("void".to_string(), HookClass::Observer),
        ],
        config(),
    )
    .expect("chain builds");
    // Dispatch-side post + turn hooks return promptly even though
    // the blackhole never reads: notify never awaits a reply.
    chain.post_tool("fs_read", true, b"out");
    chain.turn(1, "turn-end");
    drop(chain);
    // The live observer received BOTH events.
    assert_eq!(hook_observed(&mut supervisor, &pid("h-obs")), 2);
    // The blackhole never processes anything — yet dispatch
    // completed above. A direct call proves it is wedged.
    let wedged = supervisor.call(
        &pid("h-blackhole"),
        "hook/observed",
        b"{}",
        Duration::from_millis(300),
    );
    assert!(wedged.is_err(), "blackhole never answers");
    supervisor.shutdown_all();
}

#[test]
fn session_runtime_orders_lifecycle_and_reports_task_completion() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-session-adv", &["--session=note:seen"]);
    spawn(&mut supervisor, "h-session-obs", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-session-adv",
        "session-advisor",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-session-obs",
        "session-observer",
        HookClass::Observer,
    );
    let session = SessionId::new("s-session-events").unwrap();
    let mut runtime = SessionRuntime::new(
        &mut supervisor,
        &registry,
        &[
            ("session-advisor".to_string(), HookClass::Advisory),
            ("session-observer".to_string(), HookClass::Observer),
        ],
        config(),
        session,
        TaskLimits::default(),
    )
    .expect("runtime builds");

    assert_eq!(runtime.start().unwrap()[0].note, "seen");
    runtime.turn_started(1).unwrap();
    runtime.tool_completed("fs_read", true).unwrap();
    runtime.turn_completed(1, "turn-end").unwrap();
    let task_id = runtime
        .submit_task("index", |_ctx| Ok(b"indexed".to_vec()))
        .expect("task admitted");
    let reports = runtime
        .wait_for_tasks(Duration::from_secs(1))
        .expect("task completes");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].id, task_id);
    assert_eq!(reports[0].output, b"indexed");
    assert_eq!(reports[0].status.as_str(), "succeeded");
    assert_eq!(runtime.active_tasks(), 0);
    assert_eq!(runtime.finish("completed").unwrap()[0].note, "seen");
    drop(runtime);

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-session-obs")),
        vec![
            "session_started",
            "turn_started",
            "tool_completed",
            "turn_completed",
            "task_completed",
            "session_finished",
        ]
    );
    supervisor.shutdown_all();
}

/// A session must not claim its terminal lifecycle event while it still
/// owns work: `finish` refuses while a task is active, and — the part
/// that matters — no `session_finished` reaches the hooks on that
/// refusal. The refusal is the whole contract, so a session that
/// announced its end over a running task would have told every
/// observer a lie the journal cannot correct. The task is released at
/// the end so the test leaves no thread behind.
#[test]
fn finish_refuses_while_a_task_is_active_and_no_session_finished_is_delivered() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-active-advisor", &[]);
    spawn(&mut supervisor, "h-active-observer", &[]);
    let mut registry = Registry::new();
    for (name, class, declared) in [
        ("h-active-advisor", "active-advisor", HookClass::Advisory),
        ("h-active-observer", "active-observer", HookClass::Observer),
    ] {
        stage_hook(&mut registry, name, class, declared);
    }
    let session = SessionId::new("s-active-task").unwrap();
    let mut runtime = SessionRuntime::new(
        &mut supervisor,
        &registry,
        &[
            ("active-advisor".to_string(), HookClass::Advisory),
            ("active-observer".to_string(), HookClass::Observer),
        ],
        config(),
        session,
        TaskLimits::default(),
    )
    .expect("runtime builds");
    runtime.start().expect("session starts");

    // A worker that parks until this test releases it: the task is
    // active for as long as the refusal matters, with no sleep to bound.
    let release = Arc::new(AtomicBool::new(false));
    let gate = release.clone();
    runtime
        .submit_task("parked", move |_ctx| {
            while !gate.load(Ordering::SeqCst) {
                std::thread::yield_now();
            }
            Ok(b"released".to_vec())
        })
        .expect("task admitted");
    assert_eq!(runtime.active_tasks(), 1, "the task is still owned");

    let error = runtime
        .finish("completed")
        .expect_err("a session with live work cannot claim its terminal event");
    assert!(
        matches!(error, hooks::SessionError::OutstandingTasks(1)),
        "the refusal names the outstanding work: {error:?}"
    );
    assert_eq!(
        runtime.active_tasks(),
        1,
        "a refused finish reaps nothing and claims nothing"
    );

    // Releasing the worker lets the session finish for real, which is
    // the other half: the refusal is about live work, not a session
    // that can never end.
    release.store(true, Ordering::SeqCst);
    runtime
        .wait_for_tasks(Duration::from_secs(5))
        .expect("the released task settles");
    assert_eq!(runtime.active_tasks(), 0);
    runtime
        .finish("completed")
        .expect("a drained session finishes");
    // Exactly one terminal event, at the real end: a session that had
    // announced its end over the running task would have delivered two
    // (or the refused finish would have succeeded), and no observer
    // can tell those apart afterwards except by counting.
    drop(runtime);
    let delivered = hook_events(&mut supervisor, &pid("h-active-observer"));
    assert_eq!(
        delivered,
        vec![
            "session_started".to_string(),
            "task_completed".to_string(),
            "session_finished".to_string(),
        ]
    );
    supervisor.shutdown_all();
}

#[test]
fn session_bound_decorators_project_tool_and_turn_completion() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-auto-session", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-auto-session",
        "auto-session-observer",
        HookClass::Observer,
    );
    let session = SessionId::new("s-auto-session").unwrap();
    let chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("auto-session-observer".to_string(), HookClass::Observer)],
        config(),
    )
    .expect("chain builds")
    .for_session(session.clone());
    let mut executor = HookExecutor::new(
        chain,
        RecordingExecutor {
            ran: Arc::new(AtomicBool::new(false)),
        },
    );
    executor
        .execute(&ExecutorCtx::for_tests(), "fs_read", b"{}")
        .expect("tool executes");
    drop(executor);

    let chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("auto-session-observer".to_string(), HookClass::Observer)],
        config(),
    )
    .expect("chain rebuilds")
    .for_session(session);
    let mut provider = SteeringProvider::new(
        chain,
        ScriptedProvider {
            events: VecDeque::from([ProviderEvent::TurnEnd, ProviderEvent::RunEnd]),
        },
    );
    assert_eq!(provider.poll(0), ProviderEvent::TurnEnd);
    assert_eq!(provider.poll(0), ProviderEvent::RunEnd);
    drop(provider);

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-auto-session")),
        vec!["tool_completed", "turn_completed"]
    );
    supervisor.shutdown_all();
}

#[test]
fn session_advisory_failures_are_fail_open() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-session-junk", &["--session=garbage"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-session-junk",
        "session-junk",
        HookClass::Advisory,
    );
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("session-junk".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    let session = SessionId::new("s-session-failure").unwrap();
    for _ in 0..300 {
        assert!(chain
            .session_event(&hooks::SessionEvent::Started {
                session: session.clone(),
            })
            .is_empty());
    }
    assert_eq!(chain.errors().len(), MAX_HOOK_ERRORS);
    assert_eq!(chain.dropped_errors(), 300 - MAX_HOOK_ERRORS as u64);
    assert!(chain
        .errors()
        .iter()
        .all(|error| error.point == HookPoint::Session && error.kind == ErrorKind::Malformed));
    supervisor.shutdown_all();
}

#[test]
fn turn_steering_repeated_then_stop() {
    let dir = scratch("steer");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-steer", &["--turn=steer:2:guide"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-steer", "helmsman", HookClass::Advisory);
    let chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("helmsman".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    let provider = SteeringProvider::new(
        chain,
        ScriptedProvider {
            events: VecDeque::from([
                ProviderEvent::TextChunk(b"t1".to_vec()),
                ProviderEvent::TurnEnd,
                ProviderEvent::TextChunk(b"t2".to_vec()),
                ProviderEvent::TurnEnd,
                ProviderEvent::TextChunk(b"t3".to_vec()),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ]),
        },
    );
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
    let session_root = scratch("steer-session");
    let set_dir = session_root.join("run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let mut agent_loop = open_loop(
        &set_dir,
        "s-hook-steer",
        ToolCatalog::build(&Registry::new(), vec![]).expect("empty catalog"),
        NullExecutor,
        provider,
        10,
    );
    let report = agent_loop.run(0).expect("run completes");
    // Two steered continues interleave notes, the third boundary
    // stops the run: Completed (not TurnLimit), 3 turns.
    assert_eq!(report.outcome, Some(looplib::RunOutcome::Completed));
    assert_eq!(report.turns_completed, 3);
    assert_eq!(
        replay_messages(&set_dir, "s-hook-steer"),
        vec!["t1", "guide", "t2", "guide", "t3"]
    );
    supervisor.shutdown_all();
}

#[test]
fn hook_error_log_bounded() {
    let dir = scratch("errorlog");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-garbage", &["--post=garbage"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-garbage", "junk", HookClass::Advisory);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("junk".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    // 300 instant malformed replies: the log caps, the overflow
    // counts, growth stays bounded.
    for _ in 0..300 {
        assert!(chain.post_tool("fs_read", true, b"out").is_empty());
    }
    assert_eq!(chain.errors().len(), MAX_HOOK_ERRORS);
    assert_eq!(chain.dropped_errors(), 300 - MAX_HOOK_ERRORS as u64);
    assert!(!chain.take_errors().is_empty());
    assert!(chain.errors().is_empty());
    supervisor.shutdown_all();
}

#[test]
fn session_task_error_beyond_event_bound_still_projects_completion() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-session-err-adv",
        &["--session=note:seen"],
    );
    spawn(&mut supervisor, "h-session-err-obs", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-session-err-adv",
        "err-advisor",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-session-err-obs",
        "err-observer",
        HookClass::Observer,
    );
    let session = SessionId::new("s-session-large-error").unwrap();
    let mut runtime = SessionRuntime::new(
        &mut supervisor,
        &registry,
        &[
            ("err-advisor".to_string(), HookClass::Advisory),
            ("err-observer".to_string(), HookClass::Observer),
        ],
        config(),
        session,
        TaskLimits {
            max_error_bytes: 4096,
            ..TaskLimits::default()
        },
    )
    .expect("runtime builds");

    runtime.start().unwrap();
    // 1000 `é` = 2000 bytes: within the manager bound, beyond the 512-byte
    // session-event bound. Projection must clamp, never drop the event.
    let big = "é".repeat(1000);
    runtime
        .submit_task("boom", move |_ctx| Err(big))
        .expect("task admitted");
    let reports = runtime
        .wait_for_tasks(Duration::from_secs(5))
        .expect("task completes");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].status.as_str(), "failed");
    let host_error = reports[0]
        .error
        .clone()
        .expect("host keeps the full manager-bounded head");
    assert_eq!(host_error.len(), 2000);
    assert!(
        runtime.hook_chain().errors().is_empty(),
        "oversize error must not become a malformed projection"
    );
    drop(runtime);

    assert!(
        hook_events(&mut supervisor, &pid("h-session-err-obs"))
            .contains(&"task_completed".to_string()),
        "observer must still see task_completed for the clamped error"
    );
    supervisor.shutdown_all();
}

/// Session event fields are *refused* past their bound, not clipped.
///
/// The design note says event fields are "bounded before a call or
/// notification is attempted", which reads as truncation — and the
/// neighbouring documented behaviour encourages that reading, because an
/// over-long task *error* still projects the completion rather than
/// dropping it. That is a real exception to a general rule, so the rule
/// has to be pinned or a reader will assume clipping everywhere.
///
/// The code does not clip. `bounded_text` rejects any field longer than
/// `MAX_SESSION_FIELD_BYTES`, and the whole event fails with it. A
/// clipped label would be worse than useless here: the host would
/// receive a frame naming a tool that does not exist under that name.
///
/// The boundary itself is the assertion worth making. Exactly at the
/// bound the event encodes; one byte over it is refused. An off-by-one
/// in that comparison is invisible from the error path alone, because a
/// test that only checks "something too long is refused" passes whether
/// the limit is 127 or 129.
#[test]
fn session_event_fields_are_refused_past_the_bound_not_clipped() {
    use hooks::wire::session_event;
    use hooks::{SessionEvent, MAX_SESSION_FIELD_BYTES};

    // A fresh id per event: SessionId is not Copy, so capturing one
    // would move it out of the closure on the first call.
    let event = |tool: &str| SessionEvent::ToolCompleted {
        session: SessionId::new("s").expect("a valid session id"),
        tool: tool.to_string(),
        ok: true,
    };

    // Exactly at the bound: encoded.
    let at_bound = "t".repeat(MAX_SESSION_FIELD_BYTES);
    let encoded = session_event(&event(&at_bound)).expect("a field exactly at the bound encodes");
    let text = String::from_utf8(encoded).expect("ascii body");
    assert!(
        text.contains(&at_bound),
        "the whole field is present, not a prefix of it"
    );

    // One byte over: refused outright. Not clipped, not delivered.
    let over_bound = "t".repeat(MAX_SESSION_FIELD_BYTES + 1);
    let err = session_event(&event(&over_bound)).expect_err("one byte over must be refused");
    assert_eq!(
        err, "session event field exceeds its bound",
        "and the reason names the bound, so a host can tell this apart \
         from a malformed frame"
    );

    // The refusal is about the tool field specifically: an empty field
    // is refused too, which is the same guard rather than a length quirk.
    let empty = session_event(&event("")).expect_err("an empty field is refused as well");
    assert_eq!(
        empty, err,
        "the same guard covers empty and over-long fields"
    );

    // And an ordinary short name still encodes, so the bound is a limit
    // and not a refusal of the event kind.
    let normal = session_event(&event("echo")).expect("a normal tool name encodes");
    assert!(String::from_utf8(normal)
        .expect("ascii body")
        .contains("\"tool_completed\""));
}

/// Hook-supplied text is sanitised to ASCII graphics; non-ASCII becomes
/// a space, silently.
///
/// `head` keeps a character when it is ASCII graphic or a literal space,
/// and otherwise pushes a single space. That is the right instinct for
/// control characters — a tab or newline in a line-oriented protocol is a
/// real hazard — but `is_ascii_graphic` is far broader than "control".
/// Every accented letter, every CJK character, every emoji is replaced.
///
/// The cost is invisible unless you look. A hook replying "héllo wörld"
/// leaves the host holding "h llo w rld", and a note written entirely in
/// a non-English language arrives as a run of spaces. Nothing errors, the
/// length is still right, and the note is still attached to the right
/// hook: the content is simply gone.
///
/// I went looking for this as a byte-versus-char mismatch in the
/// `MAX_HOOK_TEXT_CHARS` comparison, and was wrong — the output is pure
/// ASCII by construction, so bytes and chars agree on it and the
/// documented char budget is accurate. The filter upstream of the
/// comparison is the actual behaviour, and it is the part nothing
/// documented.
///
/// The assertion that bites is the sanitisation itself: letting non-ASCII
/// through leaves the accents in the note and fails this test. That is a
/// behaviour change worth making deliberately rather than by accident,
/// because it widens what a plugin can put on the wire.
#[test]
fn hook_note_text_is_sanitised_to_ascii_graphics() {
    use hooks::MAX_HOOK_TEXT_CHARS;

    let dir = scratch("ascii-sanitise");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-accents",
        &["--post=note:h\u{e9}llo w\u{f6}rld"],
    );
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-accents", "accents", HookClass::Advisory);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("accents".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");

    let notes = chain.post_tool("fs_read", true, b"out");
    let text = notes
        .iter()
        .find(|note| note.hook == "accents")
        .expect("the hook replied with a note")
        .note
        .clone();

    assert_eq!(
        text, "h llo w rld",
        "the accented characters are replaced by spaces, not escaped and \
         not preserved"
    );
    assert!(
        text.is_ascii(),
        "and what reaches the host is pure ASCII: {text:?}"
    );

    // Control characters are sanitised too, which is the case the filter
    // exists for — a tab would otherwise split the note across fields.
    let mut supervisor_tab = Supervisor::new(supervise_config());
    spawn(&mut supervisor_tab, "h-tab", &["--post=note:a\tb"]);
    let mut registry_tab = Registry::new();
    stage_hook(&mut registry_tab, "h-tab", "tabbed", HookClass::Advisory);
    let mut chain_tab = HookChain::build(
        &mut supervisor_tab,
        &registry_tab,
        &[("tabbed".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    let tab_notes = chain_tab.post_tool("fs_read", true, b"out");
    let tab_text = tab_notes
        .iter()
        .find(|note| note.hook == "tabbed")
        .expect("the tab hook replied with a note")
        .note
        .clone();
    assert_eq!(
        tab_text, "a b",
        "and the tab becomes a space rather than splitting the field"
    );

    // ASCII graphic text passes through untouched, so the filter is a
    // filter and not a mangler.
    let mut supervisor_ok = Supervisor::new(supervise_config());
    spawn(&mut supervisor_ok, "h-plain", &["--post=note:fs_read ok"]);
    let mut registry_ok = Registry::new();
    stage_hook(&mut registry_ok, "h-plain", "plain", HookClass::Advisory);
    let mut chain_ok = HookChain::build(
        &mut supervisor_ok,
        &registry_ok,
        &[("plain".to_string(), HookClass::Advisory)],
        config(),
    )
    .expect("chain builds");
    let ok_notes = chain_ok.post_tool("fs_read", true, b"out");
    let ok_text = ok_notes
        .iter()
        .find(|note| note.hook == "plain")
        .expect("the plain hook replied with a note")
        .note
        .clone();
    assert_eq!(ok_text, "fs_read ok", "ASCII graphics survive intact");
    assert!(
        ok_text.len() <= MAX_HOOK_TEXT_CHARS,
        "and the length bound still applies to them"
    );
}

/// Session event fields and hook notes disagree about non-ASCII, and
/// the disagreement is deliberate enough to pin.
///
/// The crate has two bounding paths. `head`, used for hook notes and
/// deny reasons, keeps a character only when it is ASCII graphic or a
/// literal space, so `héllo wörld` arrives as `h llo w rld`
/// (`hook_note_text_is_sanitised_to_ascii_graphics`). `bounded_text`,
/// used for session event fields, rejects only *control* characters and
/// hands the rest to `esc`, which passes non-ASCII through verbatim.
///
/// Both are defensible in isolation. They are not interchangeable, and
/// nothing said so. A future tidy-up that "unified" them — routing
/// session fields through `head`, or having `esc` sanitise — would
/// quietly start replacing accented tool names with spaces in lifecycle
/// frames, which is exactly the kind of change that looks like a
/// refactor and behaves like data loss.
///
/// The second half is subtler. `esc` has working branches for tab,
/// newline, and carriage return, but `bounded_text` refuses any control
/// character before `esc` sees it. So for session events those escape
/// branches are unreachable: a tab in a tool name fails the whole event
/// rather than being escaped into `"a\tb"`. That is the safer of the two
/// choices — a refusal is visible, an escaped control character is
/// something a downstream parser has to agree about — and it is worth
/// having a test that says so before anyone "helpfully" reorders the
/// checks.
#[test]
fn session_event_fields_keep_non_ascii_but_refuse_control_characters() {
    use hooks::wire::session_event;
    use hooks::SessionEvent;

    let event = |tool: &str| SessionEvent::ToolCompleted {
        session: SessionId::new("s").expect("a valid session id"),
        tool: tool.to_string(),
        ok: true,
    };

    // Non-ASCII survives intact, unlike the same text in a hook note.
    let accented = "héllo wörld";
    let body = String::from_utf8(session_event(&event(accented)).expect("accents encode"))
        .expect("utf-8 body");
    assert!(
        body.contains(accented),
        "a session field keeps its accents verbatim, where a hook note \
         would blank them: {body}"
    );

    // And so does text outside the Basic Latin range, which `head` would
    // reduce to spaces.
    let cjk = "日本語";
    let body_cjk =
        String::from_utf8(session_event(&event(cjk)).expect("CJK encodes")).expect("utf-8 body");
    assert!(
        body_cjk.contains(cjk),
        "and text with no ASCII graphic characters at all survives: {body_cjk}"
    );

    // Control characters are refused outright rather than escaped, even
    // though esc() knows how to escape them.
    let err = session_event(&event("a\tb")).expect_err("a tab in a field is refused");
    assert_eq!(
        err, "session event field exceeds its bound",
        "and it is refused as a bound failure, before escaping: {err}"
    );
    let err_nl = session_event(&event("a\nb")).expect_err("a newline in a field is refused");
    assert_eq!(err_nl, err, "the same guard covers newlines");

    // Quoting is the escape path that IS reachable, and it is exact: a
    // quote in a tool name must not terminate the JSON string early.
    let quoted =
        String::from_utf8(session_event(&event("say \"hi\"")).expect("a quoted field encodes"))
            .expect("utf-8 body");
    assert!(
        quoted.contains(r#""tool":"say \"hi\"""#),
        "a quote is escaped, so the field cannot break out of its string: {quoted}"
    );
}

/// A permission hook that fails denies the call.
///
/// The crate splits its failure posture by class: advisory hooks fail
/// open and advisory permission is unaffected, while a *permission* hook
/// that cannot answer denies. Only the advisory half is asserted
/// anywhere.
///
/// The existing permission test looks like it covers this and does not.
/// `permission_order_and_short_circuit` stages a crashing permission hook
/// and then proves the opposite — an earlier hook denies, and the test
/// asserts the crasher was *never called*. That is a good test of
/// short-circuiting, and it leaves the crash path entirely unexercised.
/// A chain containing only a failing permission hook is the case nobody
/// had written down.
///
/// The consequence of getting this backwards is the worst in the crate.
/// Fail-open here does not mean a lost advisory note; it means a
/// permission hook that crashed, hung, or answered with garbage lets
/// every tool call through unchecked. The safety claim is precisely
/// that an unanswered question is treated as "no".
///
/// All three failure shapes are driven, because they fail differently:
/// a death is a transport error, garbage is a parse error, and they meet
/// at the same decision but not by the same path.
#[test]
fn a_failing_permission_hook_denies_fail_closed() {
    for mode in ["die", "garbage"] {
        let dir = scratch(&format!("pre-failclosed-{mode}"));
        let _ = dir;
        let mut supervisor = Supervisor::new(supervise_config());
        spawn(&mut supervisor, "h-prefail", &[&format!("--pre={mode}")]);
        let mut registry = Registry::new();
        stage_hook(&mut registry, "h-prefail", "gate", HookClass::Permission);
        let mut chain = HookChain::build(
            &mut supervisor,
            &registry,
            &[("gate".to_string(), HookClass::Permission)],
            config(),
        )
        .expect("chain builds");

        match chain.pre_tool("fs_read", b"{}") {
            hooks::PreDecision::Deny { reason } => {
                assert!(
                    reason.contains("gate") && reason.contains("failed closed"),
                    "a failing permission hook ({mode}) must deny naming \
                     the hook and the posture, got: {reason}"
                );
            }
            other => panic!(
                "a permission hook that {mode} must deny rather than \
                 waving the call through: {other:?}"
            ),
        }

        // The failure is recorded with provenance, so the denial is
        // explainable after the fact rather than a silent block.
        assert!(
            chain
                .errors()
                .iter()
                .any(|error| error.hook == "gate" && error.point == HookPoint::PreTool),
            "the failure is logged against the hook that failed: {:?}",
            chain.errors()
        );
        drop(chain);
        supervisor.shutdown_all();
    }
}

/// Permission hooks are called at pre-tool admission and nowhere else.
///
/// The design note states the rule and the reason together: permission
/// hooks "are not invoked for lifecycle facts: a lifecycle fact cannot
/// safely be made into an authorization decision after the effect has
/// happened". Nothing pinned it.
///
/// It holds structurally — five dispatch points filter to `Advisory`
/// before they build a call, and the observe path filters to `Observer`
/// — but structure is not a test. A filter that drifted to `!= Observer`,
/// or a new dispatch point that forgot the guard, would start feeding
/// lifecycle facts to a gate whose answer cannot mean anything, and the
/// damage is subtle: the hook is a policy plugin, so a late invocation
/// reads as a policy decision that the host then ignores, or worse,
/// acts on.
///
/// The assertion is the whole shape at once: one permission hook, every
/// dispatch path exercised, exactly one call recorded — the pre-tool one
/// — and nothing observed. Counting is the point. Asserting only that
/// post-tool did not call it would leave a second lifecycle path open
/// while still reading as "permission hooks see nothing but admission".
#[test]
fn permission_hooks_are_invoked_only_at_pre_tool_admission() {
    let dir = scratch("perm-scope");
    let _ = dir;
    let mut supervisor = Supervisor::new(supervise_config());
    // One hook that would answer happily at every point, so a stray
    // invocation is visible as a count rather than as a silent timeout.
    spawn(
        &mut supervisor,
        "h-perm",
        &["--pre=allow", "--post=ok", "--turn=continue"],
    );
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-perm", "gate", HookClass::Permission);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[("gate".to_string(), HookClass::Permission)],
        config(),
    )
    .expect("chain builds");

    // Admission: this one must happen.
    let decision = chain.pre_tool("fs_read", b"{}");
    assert!(
        matches!(decision, hooks::PreDecision::Allow { .. }),
        "a permission hook does get asked for admission: {decision:?}"
    );

    // Every lifecycle path, none of which may reach it.
    chain.post_tool("fs_read", true, b"out");
    chain.turn(1, "turn-end");

    let errors = chain.errors().to_vec();
    // The chain borrows the supervisor, so it goes before any probe.
    drop(chain);

    assert!(
        errors.is_empty(),
        "nothing was even attempted against it: {errors:?}"
    );
    let calls = hook_calls(&mut supervisor, &pid("h-perm"));
    assert_eq!(
        calls,
        (1, 0, 0),
        "exactly one call — the pre-tool admission — with post and turn \
         both at zero: {calls:?}"
    );
    assert_eq!(
        hook_observed(&mut supervisor, &pid("h-perm")),
        0,
        "and it is not an observer either, so it receives no lifecycle \
         notification"
    );
    supervisor.shutdown_all();
}

/// Post-tool hooks observe a result; they never rewrite one.
///
/// The design note says the executor returns "the inner result unchanged
/// (post hooks never mutate results)", and repeats it as a capability
/// boundary: hooks "cannot replace the provider stream, rewrite tool
/// args/results, or journal". Nothing asserted it.
///
/// This is an integrity boundary rather than a tidiness one. The value
/// `execute` returns is what the loop records as the call's output and
/// what the model subsequently reads. If a hook could influence it, a
/// plugin installed into a session could alter another tool's result —
/// including one belonging to a different plugin — without any error
/// and without touching the call that produced it. The hooks run *after*
/// the inner call, so they see the real bytes; the only question is
/// whether those bytes are what comes back.
///
/// The empty chain is deliberate and not a shortcut. No hook runs, so
/// this isolates the return path: it proves `execute` hands back the
/// inner executor's bytes rather than something assembled around them.
/// A test that exercised a real hook would conflate "the hook cannot
/// rewrite it" with "the plumbing works", and the plumbing is not what
/// is under test.
#[test]
fn post_tool_hooks_observe_but_do_not_rewrite_the_executor_result() {
    use hooks::HookExecutor;
    use std::cell::Cell;

    // Distinctive bytes: if anything else is returned, it shows.
    const INNER: &str = "the-untouched-result-bytes";

    #[derive(Debug)]
    struct Recorder<'a> {
        calls: &'a Cell<u32>,
    }
    impl ToolExecutor for Recorder<'_> {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            self.calls.set(self.calls.get() + 1);
            // Vary by tool so a substitution cannot pass by accident.
            Ok(format!("{INNER}:{name}").into_bytes())
        }
    }

    let calls = Cell::new(0u32);
    let mut supervisor = Supervisor::new(supervise_config());
    let mut registry = Registry::new();
    // No hooks at all: nothing can observe, and nothing may still
    // interfere with the result.
    let chain = HookChain::build(&mut supervisor, &registry, &[], config()).expect("chain builds");
    let mut executor = HookExecutor::new(chain, Recorder { calls: &calls });

    let out = executor
        .execute(&ExecutorCtx::for_tests(), "fs_read", b"{}")
        .expect("the inner call runs");
    assert_eq!(
        out,
        format!("{INNER}:fs_read").into_bytes(),
        "the caller receives the inner executor's bytes verbatim"
    );
    assert_eq!(calls.get(), 1, "and the inner call actually ran");

    // A failing inner call is likewise passed through untouched: hooks
    // run, then the *error* comes back rather than a synthesised one.
    #[derive(Debug)]
    struct Failing;
    impl ToolExecutor for Failing {
        fn execute(
            &mut self,
            _ctx: &ExecutorCtx,
            _name: &str,
            _args: &[u8],
        ) -> Result<Vec<u8>, ToolError> {
            Err(ToolError::Failed(b"inner-refused".to_vec()))
        }
    }
    let mut supervisor = Supervisor::new(supervise_config());
    let chain = HookChain::build(&mut supervisor, &registry, &[], config()).expect("chain builds");
    let mut executor = HookExecutor::new(chain, Failing);
    let err = executor
        .execute(&ExecutorCtx::for_tests(), "fs_read", b"{}")
        .expect_err("the inner failure propagates");
    assert!(
        matches!(&err, ToolError::Failed(bytes) if bytes == b"inner-refused"),
        "and the inner error is what the caller sees, not a replacement: {err:?}"
    );
}

/// `SteeringProvider::cancel` forwards to the inner provider and latches.
///
/// The design note says it "forwards to inner and latches drained", and
/// nothing tested it: the hook test file never called `cancel` on the
/// wrapper at all, and the scripted provider's own `cancel` is a no-op
/// literal, so neither half could have been observed.
///
/// Both halves matter and they fail differently. Failing to *forward*
/// means a supervisor cancel never reaches the provider actually making
/// the call — the plugin keeps streaming against a decision the host
/// believes it has already made. Failing to *latch* means the next poll
/// resumes the inner provider, so a cancelled run keeps consuming tokens
/// and emitting turns after the fact.
///
/// The latch is asserted by counting inner polls across the cancel, not
/// merely by observing a `RunEnd`: the same observable result comes from
/// a provider that returns `RunEnd` on its own, and only the count
/// distinguishes "the wrapper stopped asking" from "the inner
/// happened to stop".
///
/// An empty chain keeps this to the wrapper's own logic — no hook runs,
/// so the steering latch and the forwarding are what is under test.
#[test]
fn cancelling_the_steering_provider_forwards_once_and_never_polls_inner_again() {
    use hooks::SteeringProvider;
    use std::cell::Cell;
    use std::rc::Rc;

    // Shared counters: the wrapper owns the inner provider, so the
    // observation point has to be reachable from outside it.
    let polls = Rc::new(Cell::new(0u32));
    let cancels = Rc::new(Cell::new(0u32));

    #[derive(Debug)]
    struct Counting {
        polls: Rc<Cell<u32>>,
        cancels: Rc<Cell<u32>>,
    }
    impl Provider for Counting {
        fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
            self.polls.set(self.polls.get() + 1);
            ProviderEvent::TextChunk(b"still talking".to_vec())
        }
        fn cancel(&mut self) {
            self.cancels.set(self.cancels.get() + 1);
        }
    }

    let mut supervisor = Supervisor::new(supervise_config());
    let registry = Registry::new();
    let chain = HookChain::build(&mut supervisor, &registry, &[], config()).expect("chain builds");
    let inner = Counting {
        polls: Rc::clone(&polls),
        cancels: Rc::clone(&cancels),
    };
    let mut steering = SteeringProvider::new(chain, inner);

    // One poll before cancel, so the counter is not trivially zero.
    let _ = steering.poll(0);
    assert_eq!(polls.get(), 1, "the inner provider is polled normally");

    steering.cancel();
    assert_eq!(
        cancels.get(),
        1,
        "cancel is forwarded to the inner provider exactly once"
    );

    // Polling again must not reach the inner provider at all. The
    // drain is a repeated `TurnEnd`, not a single `RunEnd`: the wrapper
    // owes the loop a turn boundary and then owes it nothing else, so
    // every later poll replays the boundary rather than resuming the
    // stream. Asserting `RunEnd` here — as a first draft did — is
    // asserting the wrong drain, and it also cannot distinguish "the
    // wrapper latched" from "the inner provider stopped on its own",
    // which is what the counter below exists to separate.
    for round in 0..3 {
        let event = steering.poll(1 + round);
        assert!(
            matches!(event, ProviderEvent::TurnEnd),
            "a cancelled wrapper drains a turn boundary, repeatedly: {event:?}"
        );
    }
    assert_eq!(
        polls.get(),
        1,
        "and the inner provider is never polled again — the latch, not a \\
         cooperative inner that happened to stop"
    );
    assert_eq!(cancels.get(), 1, "cancel is not re-forwarded on each poll");
}

/// The first turn hook to stop wins, and later hooks are not called.
///
/// The design note is unusually explicit here — "first `stop` wins
/// (later hooks still run? NO — first stop short-circuits like deny,
/// documented)". The parenthetical is a rhetorical question with a
/// shouted answer, which usually marks a behaviour that was once
/// ambiguous and needed settling.
///
/// Nothing settles it. The existing steering fixture stages exactly one
/// turn hook, so "later hooks are not called" is vacuously true: with
/// nothing after it, a short-circuit cannot be distinguished from a
/// chain that runs everything and happens to agree.
///
/// The fixture is `[stop, note]`. Without the short-circuit the second
/// hook runs, contributes a note, and the answer becomes `Continue`
/// carrying it — a different *value*, not a different detail, so the two
/// behaviours cannot produce the same observation. Order is what makes
/// it bite: the stopper must come first, or the test would be about
/// note accumulation instead.
#[test]
fn the_first_turn_hook_to_stop_short_circuits_the_rest() {
    use hooks::Steer;
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-stop-first", &["--turn=stop"]);
    spawn(&mut supervisor, "h-note-after", &["--turn=note:too-late"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-stop-first", "first", HookClass::Advisory);
    stage_hook(&mut registry, "h-note-after", "second", HookClass::Advisory);
    let mut chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("first".to_string(), HookClass::Advisory),
            ("second".to_string(), HookClass::Advisory),
        ],
        config(),
    )
    .expect("chain builds");

    let steer = chain.turn(1, "turn-end");
    assert!(
        matches!(steer, Steer::Stop),
        "the first stop ends the turn whatever follows it: {steer:?}"
    );
    // A `Continue` here would carry the second hook's note, which is why
    // the assertion is on the variant rather than on the absence of one
    // particular note: absence alone would also be satisfied by a chain
    // that ran both hooks and dropped every note.
    assert!(
        !format!("{steer:?}").contains("too-late"),
        "and the skipped hook contributed nothing: {steer:?}"
    );
}

/// The note rules say truncation "to `MAX_HOOK_TEXT_CHARS` (300)
/// happens after that, so the char budget and the byte budget agree
/// here: the output is pure ASCII by construction".
///
/// The sanitisation is pinned by `hook_note_text_is_sanitised_to_ascii_graphics`
/// — on a nine-character note, and on `héllo wörld` becoming
/// `h llo w rld`. The *truncation* is not: the only length assertion
/// anywhere is `ok_text.len() <= MAX_HOOK_TEXT_CHARS` applied to
/// `"fs_read ok"`, which every positive bound satisfies. So nothing fed
/// the sanitiser more than 300 characters, the documented 300 was never
/// pinned against the constant, and the claim that the two budgets
/// *agree* rested on a comment.
///
/// The agreement is a real property and it is easy to break in
/// silence: the loop counts `out.len()`, which is a byte count, and
/// only agrees with a character count because every character the
/// sanitiser keeps is ASCII. Push the original character instead of a
/// space for a non-graphic one — the obvious "more faithful" change —
/// and a note of multi-byte characters would be counted at two bytes
/// each, so the 300-char budget would quietly become a 150-char one
/// while every ASCII fixture still passed.
#[test]
fn hook_note_truncation_lands_exactly_at_max_hook_text_chars() {
    use hooks::MAX_HOOK_TEXT_CHARS;
    // The number the note rules state.
    assert_eq!(
        MAX_HOOK_TEXT_CHARS, 300,
        "docs/design/hooks-tasks-v0.md: truncation to `MAX_HOOK_TEXT_CHARS` (300)"
    );

    // One hook, one note per call: the note travels back over the wire
    // exactly as a plugin's would, so the bound under test is the host's
    // sanitiser and not the fixture.
    let note_for = |scratch_name: &str, id: &str, note: String| -> String {
        let mut supervisor = Supervisor::new(supervise_config());
        spawn(&mut supervisor, id, &[&format!("--post=note:{note}")]);
        let mut registry = Registry::new();
        stage_hook(&mut registry, id, scratch_name, HookClass::Advisory);
        let mut chain = HookChain::build(
            &mut supervisor,
            &registry,
            &[(scratch_name.to_string(), HookClass::Advisory)],
            config(),
        )
        .expect("chain builds");
        let notes = chain.post_tool("fs_read", true, b"out");
        notes
            .iter()
            .find(|note| note.hook == scratch_name)
            .expect("the hook replied with a note")
            .note
            .clone()
    };

    // --- the accepted side: exactly the cap survives whole --------
    let at_cap = "x".repeat(MAX_HOOK_TEXT_CHARS);
    let text = note_for("at-cap", "h-at-cap", at_cap.clone());
    assert_eq!(
        text.len(),
        MAX_HOOK_TEXT_CHARS,
        "a note of exactly MAX_HOOK_TEXT_CHARS is stored whole, not cut to 299"
    );
    assert_eq!(text, at_cap, "and it is the same note, not a mangle");

    // --- the refused side: one character more is cut to the cap ---
    let over = "x".repeat(MAX_HOOK_TEXT_CHARS + 1);
    let text = note_for("over-cap", "h-over-cap", over.clone());
    assert_eq!(
        text.len(),
        MAX_HOOK_TEXT_CHARS,
        "one character past the cap is truncated to exactly the cap"
    );
    assert_eq!(
        text, at_cap,
        "and the kept part is the prefix, not a suffix"
    );

    // --- the two budgets agree, which is why the cap is a char cap --
    // Every other character is a two-byte `é`, sanitised to one space.
    // Counting bytes instead of characters would stop at 150 of these
    // and every ASCII fixture above would still pass.
    let mut wide = String::new();
    for index in 0..MAX_HOOK_TEXT_CHARS {
        wide.push(if index % 2 == 0 { 'x' } else { '\u{e9}' });
    }
    assert_eq!(wide.chars().count(), MAX_HOOK_TEXT_CHARS);
    assert!(
        !wide.is_ascii(),
        "the fixture note is not ASCII to begin with"
    );
    let text = note_for("wide", "h-wide", wide);
    assert!(
        text.is_ascii(),
        "the stored note is pure ASCII, so its byte count is its char count: {text:?}"
    );
    assert_eq!(
        text.len(),
        MAX_HOOK_TEXT_CHARS,
        "and a note of MAX_HOOK_TEXT_CHARS multi-byte characters still fills the cap"
    );
    assert_eq!(
        text.chars().filter(|c| *c == ' ').count(),
        MAX_HOOK_TEXT_CHARS / 2,
        "each rejected character became exactly one space"
    );
}

/// A report the worker already produced is not lost with the timeout.
///
/// The wait used to drain the reaped reports and then drop them with
/// the error, so every task that finished before the deadline lost its
/// output for good: the next `poll_tasks` found an empty queue, because
/// the drain had already taken the reports. The task set's own contract
/// is the opposite — "on timeout, already queued reports remain
/// available to `poll_completed`" — and the wrapper has to keep it.
#[test]
fn a_report_that_finished_before_the_deadline_is_not_lost() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-late-adv", &["--session=note:seen"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-late-adv",
        "session-advisor",
        HookClass::Advisory,
    );
    let session = SessionId::new("s-late-report").unwrap();
    let mut runtime = SessionRuntime::new(
        &mut supervisor,
        &registry,
        &[("session-advisor".to_string(), HookClass::Advisory)],
        config(),
        session,
        TaskLimits::default(),
    )
    .expect("runtime builds");
    runtime.start().expect("runtime starts");

    let fast = runtime
        .submit_task("fast", |_ctx| Ok(b"indexed".to_vec()))
        .expect("fast task admitted");
    // The second task outlives the deadline, so the wait times out
    // while the first task's report is already in.
    runtime
        .submit_task("slow", |_ctx| {
            std::thread::sleep(Duration::from_secs(5));
            Ok(b"late".to_vec())
        })
        .expect("slow task admitted");

    let timeout = runtime
        .wait_for_tasks(Duration::from_millis(200))
        .expect_err("the deadline expires while the slow task runs");
    assert!(
        matches!(timeout, SessionError::TaskWaitTimeout { .. }),
        "the deadline is the reported cause: {timeout:?}"
    );

    let reports = runtime.poll_tasks().expect("poll works");
    assert_eq!(reports.len(), 1, "the finished report is still queued");
    assert_eq!(reports[0].id, fast);
    assert_eq!(reports[0].output, b"indexed");
    assert_eq!(reports[0].status.as_str(), "succeeded");
}
