//! Hook receipt conformance (`docs/design/hook-receipts-v0.md`): every
//! invocation path writes one ordered receipt fact; a deny verdict keeps
//! its text and fail-closed posture; a retire verdict records its cause;
//! observers are receipted; bounds, cap, and write-failure policy hold;
//! and receipts change no verdict.

use std::path::PathBuf;
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::{BranchId, SessionId};
use hooks::{
    parse_declaration, read_receipts, HookChain, HookClass, HookConfig, HookDeclaration, HookFact,
    HookReceipt, ReceiptJournal, ReceiptKind, ReceiptOutcome, ReceiptSink, SessionEvent,
    MAX_HOOK_TEXT_CHARS, MAX_RECEIPT_BYTES,
};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use supervise::{SuperviseConfig, Supervisor};

fn binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fixture-hook"))
}

fn scratch(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-hooks-receipts-{name}-{}-{}",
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

fn declaration(name: &str, class: &str, events: &str, extra: &str) -> HookDeclaration {
    let text = format!("---\nname: {name}\nclass: {class}\nevents: {events}\n{extra}---\nNotes.\n");
    let path = PathBuf::from(format!("{name}.md"));
    parse_declaration(&path, &text).expect("declaration parses")
}

fn journal(root: &std::path::Path, session: &SessionId) -> ReceiptJournal {
    ReceiptJournal::open(
        &root.join(hooks::HOOK_RECEIPTS_DIR),
        session.clone(),
        BranchId::new("b").expect("branch id"),
    )
    .expect("receipt journal opens")
}

fn receipts(root: &std::path::Path, session: &SessionId) -> Vec<hooks::ReceiptRecord> {
    read_receipts(&root.join(hooks::HOOK_RECEIPTS_DIR), session).expect("receipts read")
}

#[test]
fn pre_tool_writes_ordered_allow_and_deny_receipts_with_verdict_text() {
    let root = scratch("pre");
    let session = SessionId::new("s-pre").expect("session id");
    let mut journal = journal(&root, &session);

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-pre-gate", &["--pre=allow"]);
    spawn(&mut supervisor, "h-pre-adv", &["--pre=note:advisory pre"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-pre-gate", "gate", HookClass::Permission);
    stage_hook(&mut registry, "h-pre-adv", "adv", HookClass::Advisory);
    let hooks = vec![
        ("gate".to_string(), HookClass::Permission),
        ("adv".to_string(), HookClass::Advisory),
    ];
    let mut chain = HookChain::build(&mut supervisor, &registry, &hooks, config())
        .expect("chain builds")
        .with_receipts(&mut journal);
    let decision = chain.pre_tool("fs_read", b"{}");
    assert!(matches!(decision, hooks::PreDecision::Allow { .. }));
    drop(chain);

    let records = receipts(&root, &session);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].sequence, corelib::Sequence::FIRST);
    assert_eq!(records[0].receipt.hook, "gate");
    assert_eq!(records[0].receipt.kind, ReceiptKind::PreTool);
    assert_eq!(records[0].receipt.fact, "pre_tool");
    assert_eq!(records[0].receipt.outcome, ReceiptOutcome::Allow);
    assert_eq!(records[0].receipt.order, 0);
    assert_eq!(records[1].receipt.hook, "adv");
    assert_eq!(records[1].receipt.outcome, ReceiptOutcome::Allow);
    assert_eq!(records[1].receipt.order, 1);
    assert_eq!(records[1].receipt.text, "advisory pre");

    // A deny verdict: the receipt preserves the bounded reason and the
    // fail-closed decision is unchanged.
    spawn(&mut supervisor, "h-pre-deny", &["--pre=deny:no writes"]);
    stage_hook(
        &mut registry,
        "h-pre-deny",
        "deny-gate",
        HookClass::Permission,
    );
    let deny_hooks = vec![("deny-gate".to_string(), HookClass::Permission)];
    let mut chain = HookChain::build(&mut supervisor, &registry, &deny_hooks, config())
        .expect("chain builds")
        .with_receipts(&mut journal);
    match chain.pre_tool("fs_write", b"{}") {
        hooks::PreDecision::Deny { reason } => assert_eq!(reason, "no writes"),
        other => panic!("expected deny, got {other:?}"),
    }
    drop(chain);
    let records = receipts(&root, &session);
    assert_eq!(records.len(), 3, "{records:?}");
    let deny = &records[2].receipt;
    assert_eq!(deny.hook, "deny-gate");
    assert_eq!(deny.outcome, ReceiptOutcome::Deny);
    assert_eq!(deny.text, "no writes");
    assert_eq!(deny.order, 0);
    supervisor.shutdown_all();
}

#[test]
fn post_tool_turn_and_observe_paths_are_receipted() {
    let root = scratch("paths");
    let session = SessionId::new("s-paths").expect("session id");
    let mut journal = journal(&root, &session);

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-post-adv", &["--post=note:post ok"]);
    spawn(&mut supervisor, "h-turn-stop", &["--turn=stop"]);
    spawn(&mut supervisor, "h-observe", &[]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-post-adv", "post-adv", HookClass::Advisory);
    stage_hook(
        &mut registry,
        "h-turn-stop",
        "turn-adv",
        HookClass::Advisory,
    );
    stage_hook(&mut registry, "h-observe", "obs", HookClass::Observer);
    let hooks = vec![
        ("post-adv".to_string(), HookClass::Advisory),
        ("turn-adv".to_string(), HookClass::Advisory),
        ("obs".to_string(), HookClass::Observer),
    ];
    let mut chain = HookChain::build(&mut supervisor, &registry, &hooks, config())
        .expect("chain builds")
        .with_receipts(&mut journal);
    let notes = chain.post_tool("fs_read", true, b"ok");
    assert_eq!(notes.len(), 1);
    let steer = chain.turn(1, "turn-end");
    assert!(matches!(steer, hooks::Steer::Stop));
    drop(chain);

    let records = receipts(&root, &session);
    let shape: Vec<(String, ReceiptKind, String, ReceiptOutcome, u32)> = records
        .iter()
        .map(|record| {
            (
                record.receipt.hook.clone(),
                record.receipt.kind,
                record.receipt.fact.clone(),
                record.receipt.outcome,
                record.receipt.order,
            )
        })
        .collect();
    // The class-based points are not event-map filtered: both advisory
    // hooks are invoked at post-tool and at the turn boundary, and the
    // observers are notified after them in chain order.
    assert_eq!(
        shape,
        vec![
            (
                "post-adv".to_string(),
                ReceiptKind::PostTool,
                "post_tool".to_string(),
                ReceiptOutcome::Allow,
                0
            ),
            (
                "turn-adv".to_string(),
                ReceiptKind::PostTool,
                "post_tool".to_string(),
                ReceiptOutcome::Allow,
                1
            ),
            (
                "obs".to_string(),
                ReceiptKind::Observe,
                "post_tool".to_string(),
                ReceiptOutcome::ObserveNoop,
                2
            ),
            (
                "post-adv".to_string(),
                ReceiptKind::Turn,
                "turn".to_string(),
                ReceiptOutcome::Allow,
                0
            ),
            (
                "turn-adv".to_string(),
                ReceiptKind::Turn,
                "turn".to_string(),
                ReceiptOutcome::Deny,
                1
            ),
            (
                "obs".to_string(),
                ReceiptKind::Observe,
                "turn".to_string(),
                ReceiptOutcome::ObserveNoop,
                2
            ),
        ],
        "{records:?}"
    );
    assert_eq!(records[0].receipt.text, "post ok");
    assert_eq!(records[4].receipt.text, "stop");
    // Dense receipt-journal sequence across dispatches.
    for (index, record) in records.iter().enumerate() {
        assert_eq!(record.sequence.get(), index as u64 + 1);
    }
    supervisor.shutdown_all();
}

#[test]
fn retire_verdict_receipts_the_cause_and_observer_notification() {
    let root = scratch("retire");
    let session = SessionId::new("s-receipt-retire").expect("session id");
    let mut journal = journal(&root, &session);

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-retire-r",
        &["--session=retire-on:tool_completed:policy violation"],
    );
    spawn(&mut supervisor, "h-retire-o", &[]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-retire-r",
        "retire-hook",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-retire-o",
        "retire-observer",
        HookClass::Observer,
    );
    let declarations = vec![
        declaration("retire-hook", "advisory", "\"*\"", ""),
        declaration("retire-observer", "observer", "\"*\"", ""),
    ];
    let mut chain = HookChain::build_declared(&mut supervisor, &registry, &declarations, config())
        .expect("chain builds")
        .for_session(session.clone())
        .with_receipts(&mut journal);
    let outcome = chain.session_event_outcome(&SessionEvent::ToolCompleted {
        session: session.clone(),
        tool: "fs_read".to_string(),
        ok: true,
    });
    let retirement = outcome.retirement.expect("retire verdict latched");
    assert_eq!(retirement.reason.as_deref(), Some("policy violation"));
    drop(chain);

    let records = receipts(&root, &session);
    assert_eq!(records.len(), 2, "{records:?}");
    assert_eq!(records[0].receipt.hook, "retire-hook");
    assert_eq!(records[0].receipt.kind, ReceiptKind::Session);
    assert_eq!(records[0].receipt.fact, "tool_completed");
    assert_eq!(records[0].receipt.outcome, ReceiptOutcome::Retire);
    assert_eq!(records[0].receipt.text, "policy violation");
    assert_eq!(records[0].receipt.order, 0);
    assert_eq!(records[1].receipt.hook, "retire-observer");
    assert_eq!(records[1].receipt.kind, ReceiptKind::Observe);
    assert_eq!(records[1].receipt.outcome, ReceiptOutcome::ObserveNoop);
    assert_eq!(records[1].receipt.order, 1);
    supervisor.shutdown_all();
}

#[test]
fn fact_dispatch_receipts_the_fact_name_and_scope() {
    let root = scratch("fact");
    let session = SessionId::new("s-receipt-fact").expect("session id");
    let mut journal = journal(&root, &session);

    let mut supervisor = Supervisor::new(supervise_config());
    spawn(&mut supervisor, "h-fact-a", &["--session=note:fact seen"]);
    let mut registry = Registry::new();
    stage_hook(&mut registry, "h-fact-a", "fact-hook", HookClass::Advisory);
    let declarations = vec![declaration(
        "fact-hook",
        "advisory",
        "\"*\"",
        "channel: *\n",
    )];
    let mut chain = HookChain::build_declared(&mut supervisor, &registry, &declarations, config())
        .expect("chain builds")
        .with_receipts(&mut journal);
    let fact = HookFact::new(hooks::FactName::ChannelTurn, session.clone())
        .with_channel("slack:dm:C1")
        .with_field("receipt", "r1");
    let outcome = chain.fact(&fact);
    assert_eq!(outcome.notes.len(), 1);
    drop(chain);

    let records = receipts(&root, &session);
    assert_eq!(records.len(), 1, "{records:?}");
    assert_eq!(records[0].receipt.fact, "channel_turn");
    assert_eq!(records[0].receipt.scope, "*");
    assert_eq!(records[0].receipt.outcome, ReceiptOutcome::Allow);
    assert_eq!(records[0].receipt.text, "fact seen");
    supervisor.shutdown_all();
}

#[test]
fn receipt_text_is_bounded_and_payload_stays_under_the_size_cap() {
    let root = scratch("bounds");
    let session = SessionId::new("s-receipt-bounds").expect("session id");
    let long = "x".repeat(MAX_HOOK_TEXT_CHARS + 100);
    let receipt = HookReceipt::new(
        "h".to_string(),
        ReceiptKind::PreTool,
        "pre_tool",
        "*",
        ReceiptOutcome::Deny,
        0,
        &long,
    );
    assert_eq!(receipt.text.chars().count(), MAX_HOOK_TEXT_CHARS);
    let payload = hooks::wire::receipt_payload(&receipt);
    assert!(payload.len() <= MAX_RECEIPT_BYTES, "{}", payload.len());

    let mut journal = journal(&root, &session);
    journal.append(&receipt).expect("bounded receipt appends");
    let records = receipts(&root, &session);
    assert_eq!(records.len(), 1);
    assert_eq!(records[0].receipt.text.chars().count(), MAX_HOOK_TEXT_CHARS);
}

struct FailingSink;
impl ReceiptSink for FailingSink {
    fn append_receipt(&mut self, _receipt: &HookReceipt) -> Result<corelib::Sequence, String> {
        Err("disk full".to_string())
    }
}

#[test]
fn session_cap_refuses_and_permission_receipt_failure_fails_closed() {
    let root = scratch("cap");
    let session = SessionId::new("s-receipt-cap").expect("session id");
    let mut journal = ReceiptJournal::open_with_cap(
        &root.join(hooks::HOOK_RECEIPTS_DIR),
        session.clone(),
        BranchId::new("b").expect("branch id"),
        1,
    )
    .expect("journal opens");
    let first = HookReceipt::new(
        "a".to_string(),
        ReceiptKind::Turn,
        "turn",
        "*",
        ReceiptOutcome::Allow,
        0,
        "",
    );
    journal.append(&first).expect("first receipt fits");
    let second = first.clone();
    assert!(journal.append(&second).is_err(), "cap refuses the next");
    assert_eq!(journal.count(), 1);
    drop(journal);
    let reread = ReceiptJournal::open_with_cap(
        &root.join(hooks::HOOK_RECEIPTS_DIR),
        session.clone(),
        BranchId::new("b").expect("branch id"),
        1,
    )
    .expect("reopen counts existing receipts");
    assert_eq!(reread.count(), 1);
    drop(reread);

    // Advisory path: a failing receipt sink is recorded and fail-open
    // behaviour is unchanged.
    let mut supervisor = Supervisor::new(supervise_config());
    spawn(
        &mut supervisor,
        "h-advisory-fail",
        &["--pre=note:still open"],
    );
    spawn(&mut supervisor, "h-gate-fail", &["--pre=allow"]);
    let mut registry = Registry::new();
    stage_hook(
        &mut registry,
        "h-advisory-fail",
        "adv-fail",
        HookClass::Advisory,
    );
    stage_hook(
        &mut registry,
        "h-gate-fail",
        "gate-fail",
        HookClass::Permission,
    );
    let mut sink = FailingSink;
    let advisory = vec![("adv-fail".to_string(), HookClass::Advisory)];
    let mut chain = HookChain::build(&mut supervisor, &registry, &advisory, config())
        .expect("chain builds")
        .with_receipts(&mut sink);
    let decision = chain.pre_tool("fs_read", b"{}");
    assert!(matches!(decision, hooks::PreDecision::Allow { .. }));
    assert_eq!(chain.receipt_failures().len(), 1);
    assert!(chain.receipt_failures()[0].contains("disk full"));
    drop(chain);

    // Permission path: the same write failure fails closed pre-dispatch.
    let gate = vec![("gate-fail".to_string(), HookClass::Permission)];
    let mut chain = HookChain::build(&mut supervisor, &registry, &gate, config())
        .expect("chain builds")
        .with_receipts(&mut sink);
    match chain.pre_tool("fs_read", b"{}") {
        hooks::PreDecision::Deny { reason } => {
            assert!(reason.contains("receipt failed closed"), "{reason}");
        }
        other => panic!("expected fail-closed deny, got {other:?}"),
    }
    assert_eq!(chain.receipt_failures().len(), 1);
    supervisor.shutdown_all();
}

#[test]
fn receipt_payload_round_trips_and_refuses_bad_shapes() {
    let receipt = HookReceipt::new(
        "audit".to_string(),
        ReceiptKind::Session,
        "turn_completed",
        "slack:thread",
        ReceiptOutcome::Retire,
        3,
        "why",
    );
    let payload = hooks::wire::receipt_payload(&receipt);
    assert_eq!(hooks::wire::parse_receipt_payload(&payload), Ok(receipt));
    for bad in [
        r#"{"v":2,"hook":"a","kind":"turn","fact":"turn","scope":"*","outcome":"allow","order":0,"text":""}"#,
        r#"{"v":1,"hook":"","kind":"turn","fact":"turn","scope":"*","outcome":"allow","order":0,"text":""}"#,
        r#"{"v":1,"hook":"a","kind":"bogus","fact":"turn","scope":"*","outcome":"allow","order":0,"text":""}"#,
        r#"{"v":1,"hook":"a","kind":"turn","fact":"turn","scope":"*","outcome":"bogus","order":0,"text":""}"#,
        r#"{"v":1,"hook":"a","kind":"turn","fact":"turn","scope":"*","outcome":"allow","order":0}"#,
    ] {
        assert!(
            hooks::wire::parse_receipt_payload(bad.as_bytes()).is_err(),
            "{bad}"
        );
    }
}
