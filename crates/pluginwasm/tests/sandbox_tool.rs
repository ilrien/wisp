//! EVE-68 gate: a WASM tool runs sandboxed behind the real loop
//! path. A scripted provider's `ToolCall` for a catalogued
//! `wasm/<plugin>/<method>` tool passes the approval gate, dispatches
//! through `WasmGuest`'s `ToolExecutor` impl into the component, and
//! settles durably — while denial never enters the guest and fuel
//! exhaustion fails the call instead of hanging. No sleeps, no
//! network; the guest component is built from source by `build.rs`.

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{EventKind, SessionId};
use looplib::{AgentLoop, LoopConfig, Provider, ProviderEvent, RunOutcome};
use pluginapi::approval::{ApprovalPolicy, ParamSchema, PolicyRule, ToolCatalog, ToolDescriptor};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use pluginwasm::{mapped_name, WasmGuest, WasmHost, WasmLimits};
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};

const GUEST: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/wisp-guest-fixture.wasm"));

fn grants(methods: &[&str]) -> HashSet<String> {
    methods.iter().map(|m| m.to_string()).collect()
}

fn session() -> SessionId {
    SessionId::new("s-wasm-tool").unwrap()
}

fn branch() -> corelib::BranchId {
    corelib::BranchId::new("b").unwrap()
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

/// Registry + catalog for one fixture plugin exporting `methods`
/// under `wasm/fx/<method>` mapped names with empty params schemas.
fn catalog(methods: &[&str]) -> ToolCatalog {
    use corelib::ids::PluginId;
    let mut registry = Registry::new();
    let contributions: Vec<Contribution> = methods
        .iter()
        .map(|m| Contribution {
            models: Vec::new(),
            kind: ContributionKind::Tool,
            name: mapped_name("fx", m),
        })
        .collect();
    let staged = registry
        .stage(PluginId::new("p-wasm").unwrap(), contributions)
        .expect("shapes are valid");
    let activators: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| {
            let activate: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            activate
        })
        .collect();
    registry.activate(staged, activators).expect("commits");
    ToolCatalog::build(
        &registry,
        methods
            .iter()
            .map(|m| ToolDescriptor {
                name: mapped_name("fx", m),
                description: format!("fixture {m}"),
                params: ParamSchema {
                    required: vec![],
                    optional: vec![],
                },
                shaping: Default::default(),
            })
            .collect(),
    )
    .expect("catalog builds")
}

/// Deterministic provider: queued events, no clock.
#[derive(Debug)]
struct ScriptedProvider {
    events: VecDeque<ProviderEvent>,
}

impl Provider for ScriptedProvider {
    fn poll(&mut self, _now_ms: u64) -> ProviderEvent {
        self.events.pop_front().unwrap_or(ProviderEvent::RunEnd)
    }

    fn cancel(&mut self) {}
}

fn tool_call(id: &str, method: &str) -> ProviderEvent {
    ProviderEvent::ToolCall {
        id: id.to_string(),
        name: mapped_name("fx", method),
        args: b"{}".to_vec(),
    }
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp68-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn open_loop<E>(
    set_dir: &Path,
    methods: &[&str],
    policy: ApprovalPolicy,
    executor: E,
    events: Vec<ProviderEvent>,
) -> AgentLoop<ScriptedProvider, E>
where
    E: looplib::ToolExecutor,
{
    AgentLoop::open(
        set_dir,
        session(),
        branch(),
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
        catalog(methods),
        policy,
        LoopConfig {
            max_turns: 16,
            max_turn_bytes: 1 << 20,
            admission: AdmissionConfig {
                max_output_bytes: 1024,
            },
        },
        executor,
        ScriptedProvider {
            events: events.into(),
        },
    )
    .expect("loop opens")
}

fn reopen(dir: &Path) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .expect("reopens")
    .0
}

/// (sequence, kind, call id, payload) over record frames.
fn replay_all(writer: &mut LockedSegmentWriter) -> Vec<(u64, String, Option<String>, Vec<u8>)> {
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
                    EventKind::Custom => "custom",
                };
                out.push((
                    event.sequence.get(),
                    kind.to_string(),
                    event.call.as_ref().map(|c| c.as_str().to_string()),
                    event.payload.clone(),
                ));
            }
            true
        })
        .expect("replay works");
    out
}

/// Proves dispatch reaches the sandbox: records the catalog name the
/// loop hands down, then delegates to the real guest (shared record
/// so the proof survives the loop owning the wrapper). `execute` is
/// the only path into the guest, so an empty record proves
/// never-entered.
struct LoggingGuest<'guest> {
    guest: WasmGuest<'guest>,
    seen: std::rc::Rc<std::cell::RefCell<Vec<String>>>,
}

impl looplib::ToolExecutor for LoggingGuest<'_> {
    fn execute(
        &mut self,
        ctx: &looplib::ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, looplib::ToolError> {
        self.seen.borrow_mut().push(name.to_string());
        self.guest.execute(ctx, name, args)
    }
}

fn settled_of(records: &[(u64, String, Option<String>, Vec<u8>)], call: &str) -> Vec<u8> {
    records
        .iter()
        .filter(|(_, k, c, _)| k == "settled" && c.as_deref() == Some(call))
        .map(|(_, _, _, payload)| payload[1])
        .collect()
}

/// The mapped catalog name dispatches into the sandbox: the approved
/// echo call settles with the guest's own bytes, journaled durably.
#[test]
fn wasm_tool_runs_sandboxed() {
    let dir = root("runs");
    let set_dir = dir.join("run.segments");
    let host = WasmHost::new(GUEST, WasmLimits::default(), grants(&["echo"])).expect("loads");
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut loopy = open_loop(
        &set_dir,
        &["echo"],
        ApprovalPolicy::new(PolicyRule::Allow),
        LoggingGuest {
            guest: host.spawn().expect("spawns"),
            seen: seen.clone(),
        },
        vec![
            tool_call("c-1", "echo"),
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ],
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!((report.calls_settled, report.calls_failed), (1, 0));
    // Dispatch reached the sandbox under the mapped catalog name,
    // and the settled bytes below are the delegate's own return.
    assert_eq!(seen.borrow().as_slice(), &[mapped_name("fx", "echo")]);
    drop(loopy);

    let mut writer = reopen(&set_dir);
    let records = replay_all(&mut writer);
    assert_eq!(settled_of(&records, "c-1"), vec![0], "Settled discriminant");
    // The output frame payload is the guest's return bytes verbatim
    // (`output_frame` stores them unmodified), so exact equality pins
    // the settled result to the sandbox output.
    let outputs: Vec<&[u8]> = records
        .iter()
        .filter(|(_, k, c, _)| k == "message" && c.as_deref() == Some("c-1"))
        .map(|(_, _, _, payload)| payload.as_slice())
        .collect();
    assert_eq!(outputs.as_slice(), &[b"{}".as_slice()]);
}

/// Denial never enters the guest: the policy-denied call counts
/// denied, journals nothing terminal, and the executing guest's
/// executor is never invoked (the only path into the sandbox).
#[test]
fn wasm_denial_never_enters_guest() {
    let dir = root("denied");
    let set_dir = dir.join("run.segments");
    let host = WasmHost::new(GUEST, WasmLimits::default(), grants(&["echo"])).expect("loads");
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let mut loopy = open_loop(
        &set_dir,
        &["echo"],
        ApprovalPolicy::new(PolicyRule::Deny),
        LoggingGuest {
            guest: host.spawn().expect("spawns"),
            seen: seen.clone(),
        },
        vec![
            tool_call("c-1", "echo"),
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ],
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.calls_denied, 1);
    assert!(
        seen.borrow().is_empty(),
        "denied call never reached the sandbox executor"
    );
    drop(loopy);

    let mut writer = reopen(&set_dir);
    let records = replay_all(&mut writer);
    assert!(
        settled_of(&records, "c-1").is_empty(),
        "denied call journals no terminal"
    );
}

/// Fuel exhaustion fails the call instead of hanging: the trapped
/// echo closes Failed with its report, durably journaled.
#[test]
fn wasm_fuel_exhaustion_fails_call() {
    let dir = root("fuel");
    let set_dir = dir.join("run.segments");
    // Probed: echo traps at fuel 1000, succeeds at 5000 (toolchain
    // pinned: rust 1.97.1, wasmtime =48.0.2).
    let host = WasmHost::new(
        GUEST,
        WasmLimits {
            fuel_per_call: 1000,
            ..WasmLimits::default()
        },
        grants(&["echo"]),
    )
    .expect("loads");
    let mut loopy = open_loop(
        &set_dir,
        &["echo"],
        ApprovalPolicy::new(PolicyRule::Allow),
        host.spawn().expect("loop guest spawns"),
        vec![
            tool_call("c-1", "echo"),
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ],
    );
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!((report.calls_failed, report.calls_settled), (1, 0));
    drop(loopy);

    let mut writer = reopen(&set_dir);
    let records = replay_all(&mut writer);
    assert_eq!(settled_of(&records, "c-1"), vec![1], "Failed discriminant");
}

/// Cancel during a blocking guest call traps into a call failure:
/// no sleep, no timing assumption — the hammer holds the epoch
/// deadline until dispatch returns, so every interleaving traps.
#[test]
fn wasm_cancel_during_block_fails_call() {
    let dir = root("cancel");
    let set_dir = dir.join("run.segments");
    // Unbounded fuel: the only trap that can fire is the epoch
    // deadline, so the outcome is deterministically a failure.
    let host = WasmHost::new(
        GUEST,
        WasmLimits {
            fuel_per_call: u64::MAX,
            epoch_ticks: 1,
            ..WasmLimits::default()
        },
        grants(&["block"]),
    )
    .expect("loads");
    let guest = host.spawn().expect("spawns");
    let canceller = guest.canceller();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let done_writer = done.clone();
    std::thread::scope(|scope| {
        scope.spawn(move || {
            while !done.load(std::sync::atomic::Ordering::SeqCst) {
                canceller.cancel();
            }
        });
        let mut loopy = open_loop(
            &set_dir,
            &["block"],
            ApprovalPolicy::new(PolicyRule::Allow),
            guest,
            vec![
                tool_call("c-1", "block"),
                ProviderEvent::TurnEnd,
                ProviderEvent::RunEnd,
            ],
        );
        let report = loopy.run(0).expect("run completes");
        assert_eq!(report.outcome, Some(RunOutcome::Completed));
        assert_eq!((report.calls_failed, report.calls_settled), (1, 0));
        done_writer.store(true, std::sync::atomic::Ordering::SeqCst);
    });

    let mut writer = reopen(&set_dir);
    let records = replay_all(&mut writer);
    assert_eq!(settled_of(&records, "c-1"), vec![1], "Failed discriminant");
}
