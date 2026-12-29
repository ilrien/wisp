//! Hooks v1 conformance (`docs/design/hooks-v1.md`): per-file event maps
//! with the `*` wildcard, channel-scoped declarations, declarative
//! discovery refusals, retire verdicts with a journaled cause and
//! in-flight handling, and negative fixtures keeping v0 fail-closed
//! permission pre-dispatch intact.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::segments::replay_session_dir;
use corelib::{BranchId, SessionId};
use hooks::{
    parse_declaration, read_retirements, BuildError, ChannelScope, EventMap, FactName, HookChain,
    HookClass, HookConfig, HookDeclaration, HookExecutor, HookFact, RetireJournal, Retirement,
    SessionError, SessionEvent, SessionRuntime, TaskLimits, TaskStatus,
};
use looplib::channel::{ChannelDecision, ChannelReply, ChannelTurn};
use looplib::{ExecutorCtx, ToolError, ToolExecutor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use supervise::{SuperviseConfig, Supervisor};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-hook"))
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-hooks-v1-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).expect("scratch root");
    root
}

fn pid(name: &str) -> PluginId {
    PluginId::new(name).expect("plugin id")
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

fn spawn(supervisor: &mut Supervisor, name: &str, flags: &[&str]) {
    let args: Vec<String> = flags.iter().map(|s| s.to_string()).collect();
    supervisor
        .spawn_supervised(pid(name), &binary(), &args)
        .expect("fixture spawns");
}

fn hook_events(supervisor: &mut Supervisor, plugin: &PluginId) -> Vec<String> {
    let bytes = supervisor
        .call(plugin, "hook/events", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("events answer");
    hooks::wire::parse_events(&bytes).expect("parses")
}

fn hook_calls(supervisor: &mut Supervisor, plugin: &PluginId) -> (u64, u64, u64) {
    let bytes = supervisor
        .call(plugin, "hook/calls", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("calls answer");
    hooks::wire::parse_calls(&bytes).expect("parses")
}

fn hook_observed(supervisor: &mut Supervisor, plugin: &PluginId) -> u64 {
    let bytes = supervisor
        .call(plugin, "hook/observed", b"{}", Duration::from_secs(5))
        .expect("plugin alive")
        .expect("observed answer");
    hooks::wire::parse_observed(&bytes).expect("parses")
}

fn declaration(name: &str, class: &str, events: &str, extra: &str) -> HookDeclaration {
    let text = format!("---\nname: {name}\nclass: {class}\nevents: {events}\n{extra}---\nNotes.\n");
    let path = PathBuf::from(format!("{name}.md"));
    parse_declaration(&path, &text).expect("declaration parses")
}

fn note_hooks(notes: &[hooks::HookNote]) -> Vec<&str> {
    notes.iter().map(|note| note.hook.as_str()).collect()
}

#[test]
fn event_maps_match_named_wildcard_and_skip_non_matching_facts() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-map-start", &["--session=note:start"]);
    spawn(&mut supervisor, "h-map-turn", &["--session=note:turn"]);
    spawn(&mut supervisor, "h-map-wild", &["--session=note:all"]);
    spawn(&mut supervisor, "h-map-off", &["--session=note:off"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-map-start",
        "map-start",
        HookClass::Advisory,
    );
    stage_hook(&mut registry, "h-map-turn", "map-turn", HookClass::Advisory);
    stage_hook(&mut registry, "h-map-wild", "map-wild", HookClass::Advisory);
    stage_hook(&mut registry, "h-map-off", "map-off", HookClass::Advisory);

    let declarations = vec![
        declaration(
            "map-start",
            "advisory",
            "session_started, turn_completed",
            "",
        ),
        declaration("map-turn", "advisory", "turn_started", ""),
        declaration("map-wild", "advisory", "\"*\"", ""),
        declaration("map-off", "advisory", "\"*\"", "enabled: false\n"),
    ];
    let mut chain = HookChain::build_declared(&mut supervisor, &registry, &declarations, config())
        .expect("declared chain builds");
    let session = SessionId::new("s-maps").expect("session id");

    let started = chain.session_event_outcome(&SessionEvent::Started {
        session: session.clone(),
    });
    assert_eq!(note_hooks(&started.notes), vec!["map-start", "map-wild"]);
    assert_eq!(started.retirement, None);

    let turn_started = chain.session_event_outcome(&SessionEvent::TurnStarted {
        session: session.clone(),
        turn: 1,
    });
    assert_eq!(
        note_hooks(&turn_started.notes),
        vec!["map-turn", "map-wild"]
    );

    let tool = chain.session_event_outcome(&SessionEvent::ToolCompleted {
        session: session.clone(),
        tool: "fs_read".to_string(),
        ok: true,
    });
    assert_eq!(note_hooks(&tool.notes), vec!["map-wild"]);

    let turn_completed = chain.session_event_outcome(&SessionEvent::TurnCompleted {
        session: session.clone(),
        turn: 1,
        outcome: "done".to_string(),
    });
    assert_eq!(
        note_hooks(&turn_completed.notes),
        vec!["map-start", "map-wild"]
    );

    let queue_fact = HookFact::new(FactName::QueueItemSettled, session.clone())
        .with_field("item", "i-1")
        .with_field("outcome", "completed");
    let queued = chain.fact(&queue_fact);
    assert_eq!(note_hooks(&queued.notes), vec!["map-wild"]);
    assert_eq!(queued.retirement, None);
    assert!(chain.errors().is_empty(), "{:?}", chain.errors());
    drop(chain);

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-map-start")),
        vec!["session_started", "turn_completed"]
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-map-turn")),
        vec!["turn_started"]
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-map-wild")),
        vec![
            "session_started",
            "turn_started",
            "tool_completed",
            "turn_completed",
            "queue_item_settled"
        ]
    );
    assert!(
        hook_events(&mut supervisor, &pid("h-map-off")).is_empty(),
        "a disabled declaration never enters the chain"
    );
    supervisor.shutdown_all();
}

#[test]
fn channel_scoped_hooks_fire_only_on_their_channel_facts() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-ch-slack", &["--session=ok"]);
    spawn(&mut supervisor, "h-ch-thread", &["--session=ok"]);
    spawn(&mut supervisor, "h-ch-any", &["--session=ok"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-ch-slack", "ch-slack", HookClass::Advisory);
    stage_hook(
        &mut registry,
        "h-ch-thread",
        "ch-thread",
        HookClass::Advisory,
    );
    stage_hook(&mut registry, "h-ch-any", "ch-any", HookClass::Advisory);

    let events = "channel_turn, channel_decision, channel_reply";
    let declarations = vec![
        declaration("ch-slack", "advisory", events, "channel: slack\n"),
        declaration("ch-thread", "advisory", events, "channel: slack:thread\n"),
        declaration(
            "ch-any",
            "advisory",
            "channel_turn, channel_decision, channel_reply, session_started",
            "",
        ),
    ];
    let mut chain = HookChain::build_declared(&mut supervisor, &registry, &declarations, config())
        .expect("declared chain builds");
    let session = "s-channel";

    let dm = ChannelTurn {
        conversation: "slack:dm:C1".to_string(),
        session_id: session.to_string(),
        receipt: "slack:E1".to_string(),
        prompt: "hi".to_string(),
    };
    let thread = ChannelTurn {
        conversation: "slack:thread:C1.2".to_string(),
        session_id: session.to_string(),
        receipt: "slack:E2".to_string(),
        prompt: "hi thread".to_string(),
    };
    let discord = ChannelTurn {
        conversation: "discord:dm:42".to_string(),
        session_id: session.to_string(),
        receipt: "discord:M1".to_string(),
        prompt: "hi discord".to_string(),
    };
    let decision = ChannelDecision {
        session_id: session.to_string(),
        qid: "q-1".to_string(),
        allow: true,
        answer: None,
        receipt: "slack:T1".to_string(),
    };
    let reply = ChannelReply {
        conversation: "discord:channel:7".to_string(),
        session_id: session.to_string(),
        route: "7".to_string(),
        text: "hello".to_string(),
    };

    let outcomes = [
        chain
            .fact(&HookFact::channel_turn(&dm).expect("dm"))
            .retirement,
        chain
            .fact(&HookFact::channel_turn(&thread).expect("thread"))
            .retirement,
        chain
            .fact(&HookFact::channel_turn(&discord).expect("discord"))
            .retirement,
        chain
            .fact(&HookFact::channel_decision(&decision, Some("slack:dm:C1")).expect("dm decision"))
            .retirement,
        chain
            .fact(
                &HookFact::channel_decision(&decision, Some("slack:thread:C1.2"))
                    .expect("thread decision"),
            )
            .retirement,
        chain
            .fact(&HookFact::channel_decision(&decision, None).expect("unscoped decision"))
            .retirement,
        chain
            .fact(&HookFact::channel_reply(&reply).expect("reply"))
            .retirement,
        chain
            .session_event_outcome(&SessionEvent::Started {
                session: SessionId::new(session).expect("session id"),
            })
            .retirement,
    ];
    assert!(outcomes.iter().all(Option::is_none));
    assert!(chain.errors().is_empty(), "{:?}", chain.errors());
    drop(chain);

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-ch-slack")),
        vec![
            "channel_turn",
            "channel_turn",
            "channel_decision",
            "channel_decision"
        ],
        "adapter scope sees Slack facts only, including threads"
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-ch-thread")),
        vec!["channel_turn", "channel_decision"],
        "scope binding sees only Slack thread facts"
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-ch-any")),
        vec![
            "channel_turn",
            "channel_turn",
            "channel_turn",
            "channel_decision",
            "channel_decision",
            "channel_decision",
            "channel_reply",
            "session_started"
        ],
        "an unscoped hook sees every channel fact and unscoped session facts"
    );
    supervisor.shutdown_all();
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

#[test]
fn composed_chain_orders_config_before_declarations_and_refuses_cross_source_duplicates() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-comp-config",
        &["--pre=note:config-first"],
    );
    spawn(&mut supervisor, "h-comp-decl", &["--pre=note:decl-second"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-comp-config",
        "config-hook",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-comp-decl",
        "declared-hook",
        HookClass::Advisory,
    );

    let declarations = vec![declaration("declared-hook", "advisory", "\"*\"", "")];
    let mut chain = HookChain::build_composed(
        &mut supervisor,
        &registry,
        &[("config-hook".to_string(), HookClass::Advisory)],
        &declarations,
        config(),
    )
    .expect("composed chain builds");
    let decision = chain.pre_tool("fs_read", b"{}");
    match decision {
        hooks::PreDecision::Allow { notes } => {
            assert_eq!(note_hooks(&notes), vec!["config-hook", "declared-hook"]);
        }
        other => panic!("advisory pre-tool must allow: {other:?}"),
    }
    drop(chain);

    let duplicate = HookChain::build_composed(
        &mut supervisor,
        &registry,
        &[("declared-hook".to_string(), HookClass::Advisory)],
        &declarations,
        config(),
    )
    .expect_err("a config and declaration share refuses");
    assert!(matches!(duplicate, BuildError::DuplicateHook(name) if name == "declared-hook"));

    let duplicate_decl = vec![
        declaration("declared-hook", "advisory", "\"*\"", ""),
        declaration("declared-hook", "advisory", "\"*\"", ""),
    ];
    let duplicate =
        HookChain::build_composed(&mut supervisor, &registry, &[], &duplicate_decl, config())
            .expect_err("duplicate declarations refuse in the composed builder");
    assert!(matches!(duplicate, BuildError::DuplicateHook(name) if name == "declared-hook"));
}

#[test]
fn permission_declarations_refuse_and_fail_closed_pre_dispatch_stays_intact() {
    // A declaration file cannot declare the permission class.
    let text = "---\nname: gate\nclass: permission\nevents: \"*\"\n---\n";
    let error = parse_declaration(Path::new("gate.md"), text).expect_err("permission refuses");
    assert!(error.to_string().contains("permission"), "{error}");

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-gate-v1", &["--pre=garbage"]);
    spawn(&mut supervisor, "h-audit-v1", &["--session=ok"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-gate-v1", "gate", HookClass::Permission);
    stage_hook(&mut registry, "h-audit-v1", "audit", HookClass::Advisory);

    let hand_built = HookDeclaration {
        name: "gate".to_string(),
        class: HookClass::Permission,
        events: EventMap::any(),
        channel: ChannelScope::Any,
        description: String::new(),
        enabled: true,
        body: String::new(),
        path: PathBuf::from("gate.md"),
    };
    let refused = HookChain::build_declared(
        &mut supervisor,
        &registry,
        std::slice::from_ref(&hand_built),
        config(),
    )
    .expect_err("a permission declaration refuses");
    assert!(matches!(refused, BuildError::EventMapPermission(name) if name == "gate"));

    let mismatched = HookDeclaration {
        class: HookClass::Advisory,
        ..hand_built.clone()
    };
    let refused = HookChain::build_declared(
        &mut supervisor,
        &registry,
        std::slice::from_ref(&mismatched),
        config(),
    )
    .expect_err("class mismatch refuses against the registry");
    assert!(matches!(refused, BuildError::ClassMismatch { .. }));

    let duplicate = vec![
        declaration("audit", "advisory", "\"*\"", ""),
        declaration("audit", "observer", "\"*\"", ""),
    ];
    let refused = HookChain::build_declared(&mut supervisor, &registry, &duplicate, config())
        .expect_err("duplicate declaration refuses");
    assert!(matches!(refused, BuildError::DuplicateHook(name) if name == "audit"));

    let unknown = vec![declaration("ghost", "advisory", "\"*\"", "")];
    let refused = HookChain::build_declared(&mut supervisor, &registry, &unknown, config())
        .expect_err("unknown hook refuses before any call");
    assert!(matches!(refused, BuildError::UnknownHook(name) if name == "ghost"));

    // A failing permission hook still denies fail-closed before dispatch
    // and the tool never runs; the advisory hook in the same chain cannot
    // turn the denial into an allow.
    let chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("gate".to_string(), HookClass::Permission),
            ("audit".to_string(), HookClass::Advisory),
        ],
        config(),
    )
    .expect("v0 chain builds");
    let ran = Arc::new(AtomicBool::new(false));
    let mut executor = HookExecutor::new(
        chain,
        RecordingExecutor {
            ran: Arc::clone(&ran),
        },
    );
    let outcome = executor.execute(&ExecutorCtx::for_tests(), "fs_read", b"{}");
    match outcome {
        Err(ToolError::Failed(bytes)) => {
            let text = String::from_utf8_lossy(&bytes);
            assert!(text.contains("hook denied:"), "{text}");
            assert!(
                text.contains("gate") && text.contains("failed closed"),
                "{text}"
            );
        }
        other => panic!("a failing permission hook must fail closed: {other:?}"),
    }
    assert!(!ran.load(Ordering::SeqCst), "the denied tool never ran");
    assert!(
        executor
            .chain()
            .errors()
            .iter()
            .any(|error| error.hook == "gate" && error.kind == hooks::ErrorKind::Malformed),
        "the permission failure is recorded: {:?}",
        executor.chain().errors()
    );
    drop(executor);

    // A fact dispatch reaches the advisory hook and never the permission
    // hook: permission admission remains pre-tool only.
    let mut facts_chain = HookChain::build(
        &mut supervisor,
        &registry,
        &[
            ("gate".to_string(), HookClass::Permission),
            ("audit".to_string(), HookClass::Advisory),
        ],
        config(),
    )
    .expect("fact chain builds");
    let outcome = facts_chain.session_event_outcome(&SessionEvent::Started {
        session: SessionId::new("s-failclosed").expect("session id"),
    });
    assert!(outcome.notes.is_empty());
    assert!(outcome.retirement.is_none());
    assert!(
        facts_chain.errors().is_empty(),
        "{:?}",
        facts_chain.errors()
    );
    drop(facts_chain);

    assert_eq!(
        hook_calls(&mut supervisor, &pid("h-gate-v1")),
        (1, 0, 0),
        "exactly the one pre-tool admission call"
    );
    assert_eq!(
        hook_observed(&mut supervisor, &pid("h-gate-v1")),
        0,
        "a permission hook receives no fact notifications"
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-audit-v1")),
        vec!["session_started"]
    );
    supervisor.shutdown_all();
}

#[test]
fn retire_verdict_ends_the_session_with_a_journaled_cause_and_cancels_tasks() {
    let root = scratch("retire");
    let segments = root.join("segments");
    let session = SessionId::new("s-retire").expect("session id");
    let journal = RetireJournal::open(
        &segments,
        session.clone(),
        BranchId::new("b").expect("branch id"),
    )
    .expect("retire journal opens");

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-retire-v1",
        &["--session=retire-on:tool_completed:policy violation"],
    );
    spawn(&mut supervisor, "h-retire-obs", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-retire-v1",
        "retire-hook",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-retire-obs",
        "retire-observer",
        HookClass::Observer,
    );
    let declarations = vec![
        declaration("retire-hook", "advisory", "\"*\"", ""),
        declaration("retire-observer", "observer", "\"*\"", ""),
    ];
    let mut runtime = SessionRuntime::new_declared(
        &mut supervisor,
        &registry,
        &declarations,
        config(),
        session.clone(),
        TaskLimits::default(),
    )
    .expect("runtime builds")
    .with_retire_journal(journal);

    runtime.start().expect("session starts");
    assert!(!runtime.is_retired());
    runtime.turn_started(1).expect("turn starts");
    let task = runtime
        .submit_task("parked", |ctx| {
            while !ctx.is_cancelled() {
                std::thread::yield_now();
            }
            Ok(b"stopped".to_vec())
        })
        .expect("task admitted");

    let notes = runtime
        .tool_completed("fs_read", true)
        .expect("the tool fact dispatches and returns the retire verdict");
    assert!(notes.is_empty(), "a retire verdict carries no note here");
    assert!(runtime.is_retired());
    let retirement = runtime.retirement().expect("retirement is recorded");
    assert_eq!(retirement.hook, "retire-hook");
    assert_eq!(retirement.cause(), "retire-hook");
    assert_eq!(retirement.reason.as_deref(), Some("policy violation"));
    assert_eq!(retirement.note, None);
    assert_eq!(retirement.event, FactName::ToolCompleted);

    assert_eq!(
        runtime
            .turn_started(2)
            .expect_err("no new turn after retire"),
        SessionError::Retired
    );
    assert_eq!(
        runtime
            .tool_completed("fs_read", true)
            .expect_err("no further tool facts after retire"),
        SessionError::Retired
    );
    assert_eq!(
        runtime
            .turn_completed(1, "completed")
            .expect_err("no further turn boundary after retire"),
        SessionError::Retired
    );
    assert_eq!(
        runtime
            .submit_task("late", |_ctx| Ok(Vec::new()))
            .expect_err("no new task after retire"),
        SessionError::Retired
    );
    let foreign_fact = HookFact::new(FactName::ChannelTurn, session.clone());
    assert_eq!(
        runtime
            .dispatch_fact(&foreign_fact)
            .expect_err("no further facts after retire"),
        SessionError::Retired
    );

    let reports = runtime
        .wait_for_tasks(Duration::from_secs(5))
        .expect("the parked task is cancelled cooperatively and reaped");
    assert_eq!(reports.len(), 1);
    assert_eq!(reports[0].id, task);
    assert_eq!(
        reports[0].status,
        TaskStatus::Cancelled,
        "retirement cancelled the active task"
    );
    assert!(runtime
        .finish("completed")
        .expect("finish succeeds")
        .is_empty());
    drop(runtime);

    let records = read_retirements(&segments, &session).expect("retire journal reads");
    assert_eq!(
        records,
        vec![Retirement {
            hook: "retire-hook".to_string(),
            reason: Some("policy violation".to_string()),
            note: None,
            event: FactName::ToolCompleted,
        }]
    );
    let mut saw_schema = false;
    replay_session_dir(&segments, &session, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            let event = record.event();
            if let Some(plugin) = &event.plugin {
                if plugin.as_str() == "hooks" {
                    let payload = String::from_utf8_lossy(&event.payload);
                    assert!(
                        payload.starts_with("eve/hook-retire-v0\n"),
                        "journaled schema tag: {payload}"
                    );
                    assert!(payload.contains("\"hook\":\"retire-hook\""), "{payload}");
                    saw_schema = true;
                }
            }
        }
        true
    })
    .expect("session journal replays");
    assert!(
        saw_schema,
        "the retirement cause is a durable journal frame"
    );

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-retire-v1")),
        vec![
            "session_started",
            "turn_started",
            "tool_completed",
            "session_finished"
        ],
        "no facts after retirement except the terminal session_finished"
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-retire-obs")),
        vec![
            "session_started",
            "turn_started",
            "tool_completed",
            "session_finished"
        ],
        "the reaped task's completion is not projected after retirement"
    );
    supervisor.shutdown_all();
}

#[test]
fn retire_on_a_channel_fact_short_circuits_later_hooks_and_keeps_observers() {
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-retire-chan",
        &["--session=retire-on:channel_turn:blocked channel"],
    );
    spawn(&mut supervisor, "h-after-chan", &["--session=ok"]);
    spawn(&mut supervisor, "h-obs-chan", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-retire-chan",
        "retire-chan",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-after-chan",
        "after-chan",
        HookClass::Advisory,
    );
    stage_hook(&mut registry, "h-obs-chan", "obs-chan", HookClass::Observer);
    let declarations = vec![
        declaration(
            "retire-chan",
            "advisory",
            "channel_turn",
            "channel: slack\n",
        ),
        declaration("after-chan", "advisory", "channel_turn", ""),
        declaration("obs-chan", "observer", "channel_turn", ""),
    ];
    let mut chain = HookChain::build_declared(&mut supervisor, &registry, &declarations, config())
        .expect("chain builds")
        .for_session(SessionId::new("s-chan-retire").expect("session id"));
    let turn = ChannelTurn {
        conversation: "slack:dm:C9".to_string(),
        session_id: "s-chan-retire".to_string(),
        receipt: "slack:E9".to_string(),
        prompt: "hello".to_string(),
    };
    let outcome = chain.fact(&HookFact::channel_turn(&turn).expect("turn fact"));
    let retirement = outcome.retirement.expect("retire verdict");
    assert_eq!(retirement.hook, "retire-chan");
    assert_eq!(retirement.reason.as_deref(), Some("blocked channel"));
    assert_eq!(retirement.event, FactName::ChannelTurn);
    assert_eq!(chain.retirement(), Some(&retirement));
    drop(chain);

    assert_eq!(
        hook_events(&mut supervisor, &pid("h-retire-chan")),
        vec!["channel_turn"]
    );
    assert!(
        hook_events(&mut supervisor, &pid("h-after-chan")).is_empty(),
        "the first retire verdict short-circuits later advisory hooks"
    );
    assert_eq!(
        hook_events(&mut supervisor, &pid("h-obs-chan")),
        vec!["channel_turn"],
        "observers of the triggering fact are still notified"
    );
    supervisor.shutdown_all();
}
