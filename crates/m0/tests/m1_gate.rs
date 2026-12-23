//! M1 integration gate (EVE-30): a whole mocked coding session over
//! REAL supervised subprocess binaries (`wisp-fs`, `wisp-bash`,
//! `wisp-git`, `fixture-provider`, `fixture-hook`). The session reads
//! a fixture file, applies an approved edit, runs a harmless fixture
//! command, and inspects Git diff; a denied tool never dispatches, a
//! hook denial never touches the plugin, cancellation settles
//! durable, and headless/frontend transcripts agree.
//!
//! Sibling binaries resolve from the test executable's build
//! directory, so the gate requires a workspace build (`verify.sh`
//! always runs `cargo test --workspace`, which builds every bin
//! before any test runs). No sleeps; every wait is a supervisor
//! deadline or a bounded `yield_now` watch. Every repo is a temp dir
//! created with repo-local `-c` identity flags and a scrubbed git
//! environment, never `--global` (EVE-25 doctrine).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use corelib::ids::PluginId;
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{BranchId, SessionId};
use hooks::{HookChain, HookClass, HookConfig, HookExecutor};
use looplib::{AgentLoop, ExecutorCtx, LoopConfig, RunOutcome, ToolError, ToolExecutor};
use pluginapi::approval::{ApprovalDecision, ApprovalPolicy, PolicyRule, ToolCatalog};
use pluginapi::registry::{Activator, Contribution, ContributionKind, Disposable, Registry};
use providerhost::{wire, PollConfig, SubprocessProvider};
use supervise::{SuperviseConfig, Supervisor};

/// Sibling build-directory binary (workspace builds every bin before
/// running any test). Absolute by construction: `current_exe` is
/// absolute, so the supervisor's absolute-path rule holds.
fn sibling_bin(name: &str) -> PathBuf {
    // Shared resolver: builds the workspace bins once if the test package was
    // built alone, instead of asserting on whatever happened to be compiled.
    testsupport::binaries::sibling_bin(name)
}

fn pid(name: &str) -> PluginId {
    PluginId::new(name).unwrap()
}

/// Monotonic scratch-sequence: `SystemTime` alone can repeat across
/// threads when the clock granularity is coarse, so every `scratch`
/// dir carries pid + nanos + thread-id + an atomic counter. Uniqueness
/// is then structural, never timing-luck, even with all five gate
/// tests running in parallel.
static SCRATCH_SEQ: AtomicU64 = AtomicU64::new(0);

/// Serial gate for the five M1 tests: each spawns five supervised
/// subprocesses plus git children, so full parallel overlap is 25+
/// processes contending on handshake deadlines. Serializing
/// intra-file keeps each test's deadlines deterministic under
/// workspace-wide load; cross-suite parallelism is unchanged.
static GATE_SERIAL: Mutex<()> = Mutex::new(());

fn gate_guard() -> std::sync::MutexGuard<'static, ()> {
    GATE_SERIAL
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
}

fn scratch(name: &str) -> PathBuf {
    let seq = SCRATCH_SEQ.fetch_add(1, Ordering::SeqCst);
    let root = std::env::temp_dir().join(format!(
        "wisp-m1-{name}-{}-{}-{:?}-{seq}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos(),
        std::thread::current().id(),
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn supervise_config() -> SuperviseConfig {
    SuperviseConfig {
        handshake_deadline: Duration::from_secs(5),
        shutdown_grace: Duration::from_secs(1),
        stderr_cap_bytes: 4096,
        max_restarts: 0,
        restart_base: Duration::ZERO,
        restart_max: Duration::ZERO,
    }
}

const CALL_DEADLINE: Duration = Duration::from_secs(15);

#[derive(Debug)]
struct NullHandle;
impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "m1".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn stage(registry: &mut Registry, owner: &str, kind: ContributionKind, names: &[&str]) {
    let staged = registry
        .stage(
            pid(owner),
            names
                .iter()
                .map(|name| Contribution {
                    models: Vec::new(),
                    kind,
                    name: name.to_string(),
                })
                .collect(),
        )
        .expect("shapes stage");
    let acts: Vec<Activator> = (0..staged.manifest().contributions.len())
        .map(|_| {
            let activator: Activator =
                Box::new(move || Ok(Box::new(NullHandle) as Box<dyn Disposable>));
            activator
        })
        .collect();
    registry.activate(staged, acts).expect("commits");
}

/// Test-harness git locator (the plugin itself takes an absolute
/// argv and never searches `PATH`).
fn git_binary() -> PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("git");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("no git on PATH for fixtures");
}

/// One fixture git command with repo-local identity baked into every
/// invocation and a scrubbed environment: no config file anywhere is
/// written, `--global` never appears, remotes never touched.
fn git_cmd(git: &Path, repo: &Path, args: &[&str]) {
    let status = std::process::Command::new(git)
        .args([
            "-c",
            "user.name=wisp-m1",
            "-c",
            "user.email=wisp-m1@example.com",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(args)
        .current_dir(repo)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .status()
        .expect("git spawns");
    assert!(status.success(), "git {args:?} works");
}

/// Temp repo with one committed fixture file.
fn init_repo(git: &Path, base: &Path) -> PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let status = std::process::Command::new(git)
        .args([
            "-c",
            "user.name=wisp-m1",
            "-c",
            "user.email=wisp-m1@example.com",
            "-c",
            "init.defaultBranch=main",
        ])
        .args(["init", &repo.to_string_lossy()])
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .status()
        .expect("git init spawns");
    assert!(status.success(), "git init works");
    std::fs::write(repo.join("note.txt"), "alpha\nbeta\ngamma\n").unwrap();
    git_cmd(git, &repo, &["add", "note.txt"]);
    git_cmd(git, &repo, &["commit", "-m", "base"]);
    repo
}

/// Executor dispatching to the REAL supervised tool plugins. The
/// invocation log records every dispatch: a denied tool must never
/// appear here.
#[derive(Debug)]
struct SessionExecutor {
    tools: Supervisor,
    routes: HashMap<String, PluginId>,
    log: Arc<Mutex<Vec<String>>>,
    cancel_on: Vec<String>,
}

impl ToolExecutor for SessionExecutor {
    fn execute(
        &mut self,
        ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        self.log.lock().expect("log").push(name.to_string());
        if self.cancel_on.iter().any(|n| n == name) {
            ctx.cancel();
        }
        let plugin = self
            .routes
            .get(name)
            .cloned()
            .ok_or(ToolError::Unavailable("unrouted tool"))?;
        match self.tools.call(&plugin, name, args, CALL_DEADLINE) {
            Ok(Ok(bytes)) => Ok(bytes),
            Ok(Err(failure)) => Err(ToolError::Failed(
                format!("{} {}", failure.code, failure.message).into_bytes(),
            )),
            Err(_) => Err(ToolError::Unavailable("tool transport failed")),
        }
    }
}

struct SessionWorld {
    tool_sup: Supervisor,
    hook_sup: Supervisor,
    hook_registry: Registry,
    prov_sup: Supervisor,
    prov_registry: Registry,
    tool_registry: Registry,
    log: Arc<Mutex<Vec<String>>>,
}

/// Spawns the three real tool plugins plus hook and provider
/// fixtures, each under its own supervisor (the provider driver and
/// the hook chain each hold `&mut` on theirs, so sharing one is
/// unborrowable by construction).
fn launch_world(
    base: &Path,
    repo: &Path,
    hook_flag: &str,
    script_lines: &[Vec<u8>],
) -> SessionWorld {
    let mut tool_sup = Supervisor::new(supervise_config());
    tool_sup
        .spawn(
            pid("p-fs"),
            &sibling_bin("wisp-fs"),
            &[repo.display().to_string()],
        )
        .expect("wisp-fs spawns");
    tool_sup
        .spawn(
            pid("p-bash"),
            &sibling_bin("wisp-bash"),
            &Vec::<String>::new(),
        )
        .expect("wisp-bash spawns");
    tool_sup
        .spawn(
            pid("p-git"),
            &sibling_bin("wisp-git"),
            &[git_binary().display().to_string()],
        )
        .expect("wisp-git spawns");

    let mut hook_sup = Supervisor::new(supervise_config());
    hook_sup
        .spawn(
            pid("p-hook"),
            &sibling_bin("fixture-hook"),
            &[hook_flag.to_string()],
        )
        .expect("hook spawns");
    let mut hook_registry = Registry::new();
    stage(
        &mut hook_registry,
        "p-hook",
        ContributionKind::Hook(HookClass::Permission),
        &["gate"],
    );

    let script_path = base.join("script.jsonl");
    let mut joined = Vec::new();
    for line in script_lines {
        joined.extend_from_slice(line);
        joined.push(b'\n');
    }
    std::fs::write(&script_path, joined).unwrap();
    let mut prov_sup = Supervisor::new(supervise_config());
    prov_sup
        .spawn_supervised(
            pid("p-provider"),
            &sibling_bin("fixture-provider"),
            &[script_path.to_string_lossy().to_string()],
        )
        .expect("provider spawns");
    let mut prov_registry = Registry::new();
    stage(
        &mut prov_registry,
        "p-provider",
        ContributionKind::Provider,
        &["scripted-provider"],
    );

    let mut tool_registry = Registry::new();
    stage(
        &mut tool_registry,
        "p-fs",
        ContributionKind::Tool,
        &["fs/read", "fs/list", "fs/write", "fs/edit"],
    );
    stage(
        &mut tool_registry,
        "p-bash",
        ContributionKind::Tool,
        &["bash/run"],
    );
    stage(
        &mut tool_registry,
        "p-git",
        ContributionKind::Tool,
        &["git/status", "git/diff", "git/log"],
    );

    SessionWorld {
        tool_sup,
        hook_sup,
        hook_registry,
        prov_sup,
        prov_registry,
        tool_registry,
        log: Arc::new(Mutex::new(Vec::new())),
    }
}

fn session_catalog(tool_registry: &Registry) -> ToolCatalog {
    let mut descriptors = fs::descriptors();
    descriptors.extend(bash::descriptors());
    descriptors.extend(git::descriptors());
    ToolCatalog::build(tool_registry, descriptors).expect("catalog builds")
}

/// Default-deny allowlist: exactly the session tools may run.
fn session_policy() -> ApprovalPolicy {
    ApprovalPolicy::new(PolicyRule::Deny)
        .with_rule("fs/read".to_string(), PolicyRule::Allow)
        .with_rule("fs/edit".to_string(), PolicyRule::Allow)
        .with_rule("bash/run".to_string(), PolicyRule::Allow)
        .with_rule("git/diff".to_string(), PolicyRule::Allow)
        .with_rule("git/status".to_string(), PolicyRule::Allow)
}

fn loop_config(max_turns: u32) -> LoopConfig {
    LoopConfig {
        max_turns,
        max_turn_bytes: 1 << 20,
        admission: AdmissionConfig {
            max_output_bytes: 1 << 16,
        },
    }
}

fn segment() -> SegmentConfig {
    SegmentConfig {
        max_segment_bytes: 1 << 20,
    }
}

fn budget() -> QuotaConfig {
    QuotaConfig {
        budget_bytes: 1 << 26,
    }
}

fn hook_config() -> HookConfig {
    HookConfig {
        hook_deadline: Duration::from_secs(5),
    }
}

fn poll_config() -> PollConfig {
    PollConfig {
        poll_deadline: Duration::from_secs(5),
        cancel_deadline: Duration::from_secs(5),
        max_idle_polls: 50,
        max_idle_wall: providerhost::DEFAULT_MAX_IDLE_WALL,
    }
}

/// Script-shape builders (NOT wire builders): the fixture reads
/// plain-string script lines and base64-encodes `data`/`args` onto
/// the wire itself. Using `wire::text_event` here would
/// double-encode and the gate would see base64, not JSON.
fn script_text(data: &str) -> Vec<u8> {
    format!("{{\"event\":\"text\",\"data\":{}}}", wire::esc(data)).into_bytes()
}

fn script_tool_call(id: &str, name: &str, args: &str) -> Vec<u8> {
    format!(
        "{{\"event\":\"tool_call\",\"id\":{},\"name\":{},\"args\":{}}}",
        wire::esc(id),
        wire::esc(name),
        wire::esc(args)
    )
    .into_bytes()
}

fn script_finish(reason: &str) -> Vec<u8> {
    format!("{{\"event\":\"finish\",\"reason\":{}}}", wire::esc(reason)).into_bytes()
}

fn script_usage(
    prompt: u64,
    completion: u64,
    total: u64,
    cache_read: u64,
    cache_write: u64,
) -> Vec<u8> {
    format!(
        "{{\"event\":\"usage\",\"prompt\":{prompt},\"completion\":{completion},\"total\":{total},\"cache_read\":{cache_read},\"cache_write\":{cache_write}}}"
    )
    .into_bytes()
}

fn script_run_end() -> Vec<u8> {
    "{\"event\":\"run_end\"}".as_bytes().to_vec()
}

fn coding_script(repo: &Path) -> Vec<Vec<u8>> {
    let r = repo.display().to_string();
    vec![
        script_text("m1 coding session"),
        script_tool_call(
            "call-1",
            "fs/read",
            &format!(r#"{{"path": "{r}/note.txt"}}"#),
        ),
        script_tool_call(
            "call-2",
            "fs/edit",
            &format!(r#"{{"path": "{r}/note.txt", "expected": "beta", "replacement": "BETA"}}"#),
        ),
        script_tool_call(
            "call-3",
            "bash/run",
            &format!(r#"{{"command": "echo m1-ok", "workdir": "{r}"}}"#),
        ),
        script_tool_call("call-4", "git/diff", &format!(r#"{{"repo": "{r}"}}"#)),
        script_tool_call(
            "call-5",
            "git/log",
            &format!(r#"{{"repo": "{r}", "limit": 5}}"#),
        ),
        script_usage(1, 1, 2, 0, 0),
        script_finish("stop"),
        script_run_end(),
    ]
}

fn hook_calls(hook_sup: &mut Supervisor) -> (u64, u64, u64) {
    let bytes = hook_sup
        .call(&pid("p-hook"), "hook/calls", b"{}", CALL_DEADLINE)
        .expect("hook alive")
        .expect("calls answers");
    hooks::wire::parse_calls(&bytes).expect("parses")
}

/// Payloads of call-output frames only: `Message` records that carry a
/// call id. An admission carries the call's arguments, so a check about
/// what a call *printed* must read the output frames, not every payload
/// — the command itself is a fact the journal keeps at admission.
fn replay_call_output_payloads(set_dir: &Path, session: &SessionId) -> Vec<Vec<u8>> {
    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session.clone(),
        WriteMode::Strict,
        segment(),
        budget(),
    )
    .expect("reopens");
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                if matches!(event.kind, corelib::EventKind::Message) && event.call.is_some() {
                    out.push(event.payload.clone());
                }
            }
            true
        })
        .expect("replay works");
    out
}

fn replay_payloads(set_dir: &Path, session: &SessionId) -> Vec<Vec<u8>> {
    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
        set_dir,
        session.clone(),
        WriteMode::Strict,
        segment(),
        budget(),
    )
    .expect("reopens");
    let mut out = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                out.push(record.event().payload.clone());
            }
            true
        })
        .expect("replay works");
    out
}

/// M1-A: the mocked coding session end to end. Read, approved edit,
/// harmless command, and diff all settle; the policy-denied `git/log`
/// settles denied with the plugin never touched and the denial in
/// the approval log; the allow-hook observes exactly the four
/// dispatches.
#[test]
fn coding_session_read_edit_command_diff() {
    let _serial = gate_guard();
    let base = scratch("session");
    let git = git_binary();
    let repo = init_repo(&git, &base);
    let set_dir = base.join("session/run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let session = SessionId::new("s-m1-session").unwrap();
    let mut world = launch_world(&base, &repo, "--pre=allow", &coding_script(&repo));

    let chain = HookChain::build(
        &mut world.hook_sup,
        &world.hook_registry,
        &[("gate".to_string(), HookClass::Permission)],
        hook_config(),
    )
    .expect("chain builds");
    let provider = SubprocessProvider::new(
        &mut world.prov_sup,
        &world.prov_registry,
        "scripted-provider",
        poll_config(),
    )
    .expect("provider resolves");
    let mut routes = HashMap::new();
    routes.insert("fs/read".to_string(), pid("p-fs"));
    routes.insert("fs/edit".to_string(), pid("p-fs"));
    routes.insert("bash/run".to_string(), pid("p-bash"));
    routes.insert("git/diff".to_string(), pid("p-git"));
    routes.insert("git/status".to_string(), pid("p-git"));
    let inner = SessionExecutor {
        tools: world.tool_sup,
        routes,
        log: world.log.clone(),
        cancel_on: vec![],
    };
    // Move the tool supervisor into the executor: from here only
    // the hook and provider supervisors stay directly reachable.
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session.clone(),
        BranchId::new("b").unwrap(),
        segment(),
        budget(),
        session_catalog(&world.tool_registry),
        session_policy(),
        loop_config(4),
        HookExecutor::new(chain, inner),
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 1);
    assert_eq!(report.calls_settled, 4);
    assert_eq!(report.calls_denied, 1);
    assert_eq!(report.calls_failed, 0);
    assert_eq!(report.calls_unknown, 0);

    // The denied tool never dispatched: the invocation log holds
    // exactly the four allowlisted calls, in script order.
    assert_eq!(
        *world.log.lock().expect("log"),
        vec![
            "fs/read".to_string(),
            "fs/edit".to_string(),
            "bash/run".to_string(),
            "git/diff".to_string(),
        ]
    );
    // The denial is in the approval audit trail, dense from seq 1.
    let approvals = agent_loop.approval_log();
    assert_eq!(approvals.len(), 5, "every call judged: {approvals:?}");
    for (index, record) in approvals.iter().enumerate() {
        assert_eq!(record.seq, index as u64 + 1, "seq stays dense");
    }
    let denied: Vec<_> = approvals
        .iter()
        .filter(|r| r.decision == ApprovalDecision::DeniedByPolicy)
        .collect();
    assert_eq!(denied.len(), 1, "one denial: {approvals:?}");
    assert_eq!(denied[0].tool, "git/log");
    drop(agent_loop);

    // Interposition observed every dispatch: the permission hook ran
    // pre four times. Post stays zero by construction: the chain has
    // no post hooks, so none are consulted.
    assert_eq!(hook_calls(&mut world.hook_sup), (4, 0, 0));

    // The edit landed byte-exact in the fixture file.
    let body = std::fs::read(repo.join("note.txt")).expect("fixture reads");
    assert_eq!(body, b"alpha\nBETA\ngamma\n");

    // The command output and the diff reached the journal as
    // settlement payloads.
    let payloads = replay_payloads(&set_dir, &session);
    let text = payloads
        .iter()
        .map(|p| String::from_utf8_lossy(p).into_owned())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(text.contains("m1-ok"), "command output journaled");
    assert!(text.contains("+BETA"), "diff output journaled");
}

/// M1-B: a hook denial never touches the plugin. Same session shape
/// with a `--pre=deny` permission hook and the REAL `wisp-fs` binary:
/// policy allows the read, the hook denies it, the call settles
/// failed, and the invocation log stays empty.
#[test]
fn hook_deny_never_touches_plugin() {
    let _serial = gate_guard();
    let base = scratch("deny");
    let git = git_binary();
    let repo = init_repo(&git, &base);
    let set_dir = base.join("session/run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let session = SessionId::new("s-m1-deny").unwrap();
    let r = repo.display().to_string();
    let script = vec![
        script_text("denied session"),
        script_tool_call(
            "call-1",
            "fs/read",
            &format!(r#"{{"path": "{r}/note.txt"}}"#),
        ),
        script_finish("stop"),
        script_run_end(),
    ];
    let mut world = launch_world(&base, &repo, "--pre=deny:session-frozen", &script);

    let chain = HookChain::build(
        &mut world.hook_sup,
        &world.hook_registry,
        &[("gate".to_string(), HookClass::Permission)],
        hook_config(),
    )
    .expect("chain builds");
    let provider = SubprocessProvider::new(
        &mut world.prov_sup,
        &world.prov_registry,
        "scripted-provider",
        poll_config(),
    )
    .expect("provider resolves");
    let mut routes = HashMap::new();
    routes.insert("fs/read".to_string(), pid("p-fs"));
    let inner = SessionExecutor {
        tools: world.tool_sup,
        routes,
        log: world.log.clone(),
        cancel_on: vec![],
    };
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session.clone(),
        BranchId::new("b").unwrap(),
        segment(),
        budget(),
        session_catalog(&world.tool_registry),
        session_policy(),
        loop_config(4),
        HookExecutor::new(chain, inner),
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.calls_settled, 0);
    assert_eq!(report.calls_failed, 1);
    // Policy allowed the read (it is allowlisted): the failure came
    // from the hook layer, and the plugin never ran.
    let approvals = agent_loop.approval_log();
    assert_eq!(approvals.len(), 1, "{approvals:?}");
    assert_eq!(approvals[0].tool, "fs/read");
    assert_eq!(approvals[0].decision, ApprovalDecision::AllowedByPolicy);
    assert!(
        world.log.lock().expect("log").is_empty(),
        "denied call never dispatched"
    );
    drop(agent_loop);
    // The denying hook was consulted once; nothing ran after it.
    assert_eq!(hook_calls(&mut world.hook_sup), (1, 0, 0));
}

/// M1-C: the shipping binaries pass the same conformance harness
/// third parties use — protocol, lifecycle, and one capability case
/// each — plus a provider walk. Deep matrices stay per-crate.
#[test]
fn tools_and_provider_pass_conformance() {
    let _serial = gate_guard();
    use conformance::{PluginTarget, ProviderCase, Suite, ToolCase, ToolExpect};
    let base = scratch("conform");

    let fs_root = base.join("fsroot");
    std::fs::create_dir_all(&fs_root).unwrap();
    std::fs::write(fs_root.join("val.txt"), "alpha\n").unwrap();
    let fs_target = PluginTarget::new(sibling_bin("wisp-fs"), vec![fs_root.display().to_string()]);
    let read_path = fs_root.join("val.txt").display().to_string();
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "fs/read".to_string(),
            params_json: format!(r#"{{"path": "{read_path}"}}"#),
            expect: ToolExpect::OkEquals(b"alpha\n".to_vec()),
        }])
        .run(&fs_target);
    assert_eq!(report.failed(), 0, "{}", report.render(&fs_target));

    let bash_target = PluginTarget::new(sibling_bin("wisp-bash"), vec![]);
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "bash/run".to_string(),
            params_json: r#"{"command": "echo hello"}"#.to_string(),
            expect: ToolExpect::OkEquals(b"hello\n".to_vec()),
        }])
        .run(&bash_target);
    assert_eq!(report.failed(), 0, "{}", report.render(&bash_target));

    // A missing directory is not a repo: the taxonomy must refuse it.
    let notrepo = base.join("notrepo");
    let git_target = PluginTarget::new(
        sibling_bin("wisp-git"),
        vec![git_binary().display().to_string()],
    );
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .tools(vec![ToolCase {
            method: "git/status".to_string(),
            params_json: format!(r#"{{"repo": "{}"}}"#, notrepo.display()),
            expect: ToolExpect::ErrCode {
                code: -32010,
                message_contains: "repo missing".to_string(),
            },
        }])
        .run(&git_target);
    assert_eq!(report.failed(), 0, "{}", report.render(&git_target));

    let script = base.join("script.jsonl");
    std::fs::write(
        &script,
        "{\"event\":\"text\",\"data\":\"hello\"}\n{\"event\":\"finish\",\"reason\":\"stop\"}\n",
    )
    .unwrap();
    let provider_target = PluginTarget::new(
        sibling_bin("fixture-provider"),
        vec![script.to_string_lossy().to_string()],
    );
    let report = Suite::new(Default::default())
        .protocol()
        .lifecycle()
        .providers(vec![ProviderCase {
            polls: 2,
            terminal_event: "finish".to_string(),
        }])
        .run(&provider_target);
    assert_eq!(report.failed(), 0, "{}", report.render(&provider_target));
}

/// M1-D: cancellation mid-session is durable. The command call is
/// cancelled in-band: the run reports `Cancelled`, reopen shows dense
/// history with no phantom facts, and a resumed run dispatches only
/// its own calls.
#[test]
fn cancel_settles_durable_unknown() {
    let _serial = gate_guard();
    let base = scratch("cancel");
    let git = git_binary();
    let repo = init_repo(&git, &base);
    let set_dir = base.join("session/run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let session = SessionId::new("s-m1-cancel").unwrap();
    let r = repo.display().to_string();
    let script = vec![
        script_text("cancelled session"),
        script_tool_call(
            "call-1",
            "fs/read",
            &format!(r#"{{"path": "{r}/note.txt"}}"#),
        ),
        script_tool_call(
            "call-2",
            "bash/run",
            &format!(r#"{{"command": "echo never-observed", "workdir": "{r}"}}"#),
        ),
        script_finish("stop"),
        script_run_end(),
    ];
    let mut world = launch_world(&base, &repo, "--pre=allow", &script);
    let chain = HookChain::build(
        &mut world.hook_sup,
        &world.hook_registry,
        &[("gate".to_string(), HookClass::Permission)],
        hook_config(),
    )
    .expect("chain builds");
    let provider = SubprocessProvider::new(
        &mut world.prov_sup,
        &world.prov_registry,
        "scripted-provider",
        poll_config(),
    )
    .expect("provider resolves");
    let mut routes = HashMap::new();
    routes.insert("fs/read".to_string(), pid("p-fs"));
    routes.insert("bash/run".to_string(), pid("p-bash"));
    let inner = SessionExecutor {
        tools: world.tool_sup,
        routes,
        log: world.log.clone(),
        cancel_on: vec!["bash/run".to_string()],
    };
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session.clone(),
        BranchId::new("b").unwrap(),
        segment(),
        budget(),
        session_catalog(&world.tool_registry),
        session_policy(),
        loop_config(4),
        HookExecutor::new(chain, inner),
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Cancelled));
    assert_eq!(report.calls_settled, 1, "the read settled first");
    assert_eq!(
        report.calls_unknown, 1,
        "the cancelled command settles durable-unknown"
    );
    drop(agent_loop);

    // Reopen: dense history, high-water matches, no phantom facts.
    let payloads = replay_call_output_payloads(&set_dir, &session);
    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session.clone(),
        WriteMode::Strict,
        segment(),
        budget(),
    )
    .expect("reopens");
    let mut sequences = Vec::new();
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                sequences.push(record.event().sequence.get());
            }
            true
        })
        .expect("replay works");
    for (index, sequence) in sequences.iter().enumerate() {
        assert_eq!(*sequence, index as u64 + 1, "history stays dense");
    }
    let high = writer.high_water().expect("high-water set");
    assert_eq!(high.get(), sequences.len() as u64);
    assert!(
        !payloads
            .iter()
            .any(|p| String::from_utf8_lossy(p).contains("never-observed")),
        "cancelled output never journaled"
    );
}

/// M1-E: headless and the frontend projection agree on the session journal. The same
/// replayed events drive the transport-neutral view;
/// session text, tool activity, and the turn marker all surface in
/// both projections.
#[test]
fn headless_and_frontend_agree() {
    let _serial = gate_guard();
    use frontend::view::{SessionView as ChatView, ToolStatus};
    let base = scratch("parity");
    let git = git_binary();
    let repo = init_repo(&git, &base);
    let set_dir = base.join("session/run.segments");
    std::fs::create_dir_all(&set_dir).unwrap();
    let session = SessionId::new("s-m1-parity").unwrap();
    let r = repo.display().to_string();
    let script = vec![
        script_text("m1 parity session"),
        script_tool_call(
            "call-1",
            "fs/read",
            &format!(r#"{{"path": "{r}/note.txt"}}"#),
        ),
        script_finish("stop"),
        script_run_end(),
    ];
    let mut world = launch_world(&base, &repo, "--pre=allow", &script);
    let chain = HookChain::build(
        &mut world.hook_sup,
        &world.hook_registry,
        &[("gate".to_string(), HookClass::Permission)],
        hook_config(),
    )
    .expect("chain builds");
    let provider = SubprocessProvider::new(
        &mut world.prov_sup,
        &world.prov_registry,
        "scripted-provider",
        poll_config(),
    )
    .expect("provider resolves");
    let mut routes = HashMap::new();
    routes.insert("fs/read".to_string(), pid("p-fs"));
    let inner = SessionExecutor {
        tools: world.tool_sup,
        routes,
        log: world.log.clone(),
        cancel_on: vec![],
    };
    let mut agent_loop = AgentLoop::open(
        &set_dir,
        session.clone(),
        BranchId::new("b").unwrap(),
        segment(),
        budget(),
        session_catalog(&world.tool_registry),
        session_policy(),
        loop_config(4),
        HookExecutor::new(chain, inner),
        provider,
    )
    .expect("loop opens");
    let report = agent_loop.run(0).expect("run returns");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    drop(agent_loop);

    let runner =
        frontend::headless::HeadlessRunner::open(&set_dir, session, "wisp-m1").expect("opens");
    let replay = runner.replay(None).expect("replay works");
    assert!(!replay.truncated);
    let mut view = ChatView::new();
    for event in &replay.events {
        view.apply_event(event);
    }
    let mut seen_text = false;
    let mut seen_tool = false;
    let mut seen_marker = false;
    for line in view.lines() {
        if line.text.contains("m1 parity session") {
            seen_text = true;
        }
        if line.text.contains("custom: ") {
            seen_marker = true;
        }
    }
    for tool in view.tools() {
        if tool.name == "call-1" && tool.status == ToolStatus::Done {
            seen_tool = true;
        }
    }
    assert!(
        seen_text && seen_tool && seen_marker,
        "view projects all kinds"
    );

    // The same durable events project into the transport-neutral view.
    assert!(view.copy_text().contains("m1 parity session"));
}
