//! M2 alpha gate (EVE-38): a clean temporary profile completes the
//! documented local workflow end to end — install a fixture plugin,
//! configure the profile, run a mocked coding session that calls a
//! real MCP tool, resume the session, and replay it identically
//! through headless and frontend projections. Temp dirs only; no network,
//! no paid providers, no ambient execution. The fixture MCP server
//! is the `fixture-mcp` sibling binary (workspace builds every bin
//! before any test runs).

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use config::{Config, LayerKind};
use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{AdmissionConfig, LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{BranchId, EventKind, SessionId};
use install::{InstallOpts, InstallOutcome, Installer};
use looplib::{
    AgentLoop, ExecutorCtx, LoopConfig, Provider, ProviderEvent, RunOutcome, ToolError,
    ToolExecutor,
};
use mcps::{McpClient, McpConfig};
use pluginapi::approval::{ApprovalPolicy, PolicyRule, ToolCatalog};
use pluginapi::registry::{Activator, Disposable, Registry};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;

/// The M2 cases use the normal test harness, but this binary also
/// starts a real fixture-MCP child. A
/// `fork` performed by one test thread can inherit the Installer's
/// `flock` descriptor while another test is between `open` and its
/// first mutation. The child retains the inherited open-file
/// description until `exec`, so the next same-process acquisition sees
/// a spurious `Locked` even though the logical owner released it.
/// Serialize this gate (as M1 does) so the test fixture never forks
/// while an install-lock descriptor is live.
static GATE_SERIAL: Mutex<()> = Mutex::new(());

fn gate_guard() -> MutexGuard<'static, ()> {
    GATE_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn sibling_bin(name: &str) -> PathBuf {
    // Shared resolver: builds the workspace bins once if the test package was
    // built alone, instead of asserting on whatever happened to be compiled.
    testsupport::binaries::sibling_bin(name)
}

/// One clean temporary profile per gate test: installer store,
/// plugin source, config file, and session segments. Nothing is
/// shared between tests and nothing touches the real home.
fn profile(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-m2-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Fixture plugin source: one inert text file plus a matching
/// `wisp-plugin.json`. Installed and enabled, never executed — the
/// gate asserts lifecycle state, not plugin behavior.
fn plugin_source(root: &Path) -> PathBuf {
    let dir = root.join("src-alpha");
    std::fs::create_dir_all(dir.join("bin")).unwrap();
    let body = "alpha inert fixture\n";
    std::fs::write(dir.join("bin/tool"), body).unwrap();
    let manifest = format!(
        "{{\"name\":\"alpha\",\"version\":\"0.1.0\",\"entry\":\"bin/tool\",\"files\":[{{\"path\":\"bin/tool\",\"sha256\":\"{}\"}}]}}",
        sha256_hex(body.as_bytes())
    );
    std::fs::write(dir.join("wisp-plugin.json"), manifest).unwrap();
    dir
}

fn write_config(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// M2-A: install a local plugin into the clean profile, enable it,
/// and resolve a config that allowlists it. Done when lifecycle
/// state and effective config agree on the same plugin name.
#[test]
fn install_and_configure_clean_profile() {
    let _serial = gate_guard();
    let root = profile("install");
    let store = root.join("plugins");
    let (mut installer, _report) = Installer::open(&store).expect("store opens");
    let source = plugin_source(&root);
    assert_eq!(
        installer.install_local(
            "alpha",
            &source,
            &InstallOpts {
                replace: false,
                fail_after_files: None,
            }
        ),
        Ok(InstallOutcome::Installed {
            version: "0.1.0".to_string(),
        }),
        "local install completes"
    );
    installer.enable("alpha").expect("enable works");
    let status = installer.status("alpha").expect("status reads");
    assert_eq!(status.name, "alpha");
    assert!(status.enabled, "plugin enabled: {status:?}");

    let user = root.join("config-user");
    write_config(
        &user,
        "provider.model = mock-chat\nprovider.api_key_env = WISP_TEST_API_KEY\nplugins.allow = alpha\n",
    );
    let mut config = Config::default();
    config.load(&user, LayerKind::User).expect("config loads");
    config
        .require_plugin("alpha")
        .expect("allowlisted plugin required");
    let effective = config.resolve().expect("profile resolves");
    assert!(
        effective.plugins_allow.contains(&"alpha".to_string()),
        "effective config names the installed plugin"
    );
}

#[derive(Debug)]
struct NullHandle;
impl Disposable for NullHandle {
    fn describe(&self) -> String {
        "m2".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

fn mcp_config() -> McpConfig {
    McpConfig {
        handshake_deadline: Duration::from_secs(5),
        op_deadline: Duration::from_secs(5),
    }
}

/// Executor bridging one registry tool to the fixture MCP server.
/// Only the negotiated mapped name dispatches; anything else is
/// unavailable, never guessed.
struct McpExecutor {
    client: McpClient,
}

impl ToolExecutor for McpExecutor {
    fn execute(
        &mut self,
        _ctx: &ExecutorCtx,
        name: &str,
        args: &[u8],
    ) -> Result<Vec<u8>, ToolError> {
        let text =
            std::str::from_utf8(args).map_err(|_| ToolError::Failed(b"args not UTF-8".to_vec()))?;
        self.client
            .execute(name, text)
            .map_err(|e| ToolError::Failed(e.to_string().into_bytes()))
    }
}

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

fn loop_config() -> LoopConfig {
    LoopConfig {
        max_turns: 16,
        max_turn_bytes: 1 << 20,
        admission: AdmissionConfig {
            max_output_bytes: 1024,
        },
    }
}

/// Opens the gate loop: the `mcp/fx/echo` fixture tool registered
/// through the real MCP negotiation path, allowlisted by policy.
fn open_gate_loop(
    set_dir: &Path,
    session: SessionId,
    client: McpClient,
    provider: ScriptedProvider,
) -> AgentLoop<ScriptedProvider, McpExecutor> {
    let mut probe = client;
    let tools = probe.list_tools().expect("tools list");
    let echo = tools.iter().find(|t| t.name == "echo").expect("echo tool");
    let contribution = mcps::contribution("fx", echo);
    assert_eq!(contribution.name, "mcp/fx/echo");
    let descriptor = mcps::descriptor("fx", echo);
    let plugin_id = corelib::ids::PluginId::new("p-mcp").expect("static id");
    let mut registry = Registry::new();
    let staged = registry
        .stage(plugin_id, vec![contribution])
        .expect("shapes are valid");
    let activators: Vec<Activator> = vec![Box::new(move || {
        Ok(Box::new(NullHandle) as Box<dyn Disposable>)
    })];
    registry.activate(staged, activators).expect("commits");
    let catalog = ToolCatalog::build(&registry, vec![descriptor]).expect("catalog builds");
    std::fs::create_dir_all(set_dir).expect("session dir exists");
    AgentLoop::open(
        set_dir,
        session,
        BranchId::new("b").expect("static branch"),
        segment(),
        budget(),
        catalog,
        ApprovalPolicy::new(PolicyRule::Allow),
        loop_config(),
        McpExecutor { client: probe },
        provider,
    )
    .expect("loop opens")
}

fn spawn_fixture() -> McpClient {
    let bin = sibling_bin("fixture-mcp");
    let mut client = McpClient::spawn_stdio(
        "fx",
        bin.to_str().expect("utf8 fixture path"),
        &["good"],
        mcp_config(),
    )
    .expect("fixture spawns");
    client.negotiate().expect("handshake");
    client
}

fn session_script() -> ScriptedProvider {
    ScriptedProvider {
        events: [
            ProviderEvent::TextChunk(b"m2 alpha session".to_vec()),
            ProviderEvent::ToolCall {
                id: "call-1".to_string(),
                name: "mcp/fx/echo".to_string(),
                args: br#"{"text":"alpha-ok"}"#.to_vec(),
            },
            ProviderEvent::TurnEnd,
            ProviderEvent::RunEnd,
        ]
        .into_iter()
        .collect(),
    }
}

/// M2-B: a mocked coding session calls a REAL MCP tool through the
/// negotiated registry path, then the session resumes on reopen with
/// numbering continued and history dense.
#[test]
fn mocked_session_calls_mcp_tool_and_resumes() {
    let _serial = gate_guard();
    let root = profile("session");
    let set_dir = root.join("sessions/run.segments");
    let session = SessionId::new("s-m2").unwrap();

    let mut loopy = open_gate_loop(&set_dir, session.clone(), spawn_fixture(), session_script());
    let report = loopy.run(0).expect("run completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    assert_eq!(report.turns_completed, 1);
    assert_eq!(report.calls_settled, 1, "the MCP echo settles");
    drop(loopy);

    // Resume: reopen continues numbering on the same history.
    let mut resumed = open_gate_loop(
        &set_dir,
        session.clone(),
        spawn_fixture(),
        ScriptedProvider {
            events: [ProviderEvent::RunEnd].into_iter().collect(),
        },
    );
    assert_eq!(resumed.next_turn(), 2, "numbering resumes across restart");
    let report = resumed.run(0).expect("resume completes");
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    drop(resumed);

    let (mut writer, _notice) = LockedSegmentWriter::create_or_recover_with_quota(
        &set_dir,
        session,
        WriteMode::Strict,
        segment(),
        budget(),
    )
    .expect("reopens");
    let mut seqs = Vec::new();
    let mut settled_call = false;
    let mut durable_output = false;
    writer
        .replay(|item| {
            if let ReplayItem::Record(record) = item {
                let event = record.event();
                seqs.push(event.sequence.get());
                if event.kind == EventKind::CallSettled
                    && event.call.as_ref().is_some_and(|c| c.as_str() == "call-1")
                {
                    settled_call = true;
                }
                if event.kind == EventKind::Message && event.payload == b"alpha-ok".to_vec() {
                    durable_output = true;
                }
            }
            true
        })
        .expect("replay works");
    assert_eq!(seqs, vec![1, 2, 3, 4, 5], "dense across resume");
    assert!(settled_call, "the MCP call settled");
    assert!(durable_output, "the MCP tool output is durable history");
}

/// M2-C: headless replay and the frontend projection agree on the
/// resumed session: same text, same tool standing, same marker.
#[test]
fn headless_and_frontend_agree_on_alpha_session() {
    let _serial = gate_guard();
    use frontend::view::{SessionView as ChatView, ToolStatus};
    let root = profile("parity");
    let set_dir = root.join("sessions/run.segments");
    let session = SessionId::new("s-m2-parity").unwrap();

    let mut loopy = open_gate_loop(&set_dir, session.clone(), spawn_fixture(), session_script());
    loopy.run(0).expect("run completes");
    drop(loopy);

    let runner =
        frontend::headless::HeadlessRunner::open(&set_dir, session, "wisp-m2").expect("opens");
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
        if line.text.contains("m2 alpha session") {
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
    assert!(view.copy_text().contains("m2 alpha session"));
}
