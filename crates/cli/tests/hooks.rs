//! Hook dispatch (EVE-65, S2): a configured permission hook answers a
//! tool call, and the journal shows the hook's authorship.
//!
//! Full-stack through the production path: a hook plugin is installed
//! with the python hook fixture as its binary, `hooks.gate/no =
//! permission` is configured, a mock provider emits an `fs/read`
//! call, and `wisp exec` runs the turn. The hook denies; the settle
//! carries the hook's verdict text; the export proves it is journaled.

use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use install::{InstallOpts, Installer};

const WISP_BIN: &str = env!("CARGO_BIN_EXE_wisp");
const HOOK_FIXTURE: &str = include_str!("fixtures/abi-hook.py");
const PROCESS_TIMEOUT: Duration = Duration::from_secs(60);
const SERVER_DEADLINE: Duration = Duration::from_secs(90);

fn scratch(tag: &str) -> PathBuf {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!("wisp-s2-hooks-{tag}-{}-{id}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

fn write_config(path: &Path, text: &str) {
    fs::write(path, text).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

/// Installs a hook plugin served by the python fixture: the script
/// is the member binary, the manifest contributes one permission
/// hook, and the member args drive the fixture's verdict.
fn install_hook_plugin(store: &Path, source_root: &Path, name: &str, hook: &str, pre: &str) {
    install_hook_plugin_kind(store, source_root, name, "hook:permission", hook, pre);
}

fn install_hook_plugin_kind(
    store: &Path,
    source_root: &Path,
    name: &str,
    kind: &str,
    hook: &str,
    pre: &str,
) {
    let source = source_root.join(name);
    fs::create_dir_all(source.join("bin")).unwrap();
    fs::write(source.join("bin/plugin"), HOOK_FIXTURE).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(source.join("bin/plugin"), fs::Permissions::from_mode(0o755)).unwrap();
    }
    let hash = install::sha256_hex(&source.join("bin/plugin")).unwrap();
    let manifest = format!(
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}],\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":{},\"name\":{}}}],\"tools\":[],\"args\":[{}]}}}}",
        json_string(name),
        hash,
        json_string(kind),
        json_string(hook),
        json_string(pre),
    );
    fs::write(source.join("wisp-plugin.json"), manifest).unwrap();
    let (mut installer, _) = Installer::open(store).unwrap();
    installer
        .install_local(name, &source, &InstallOpts::default())
        .unwrap();
    installer.enable(name).unwrap();
}

fn start_provider(
    responses: Vec<String>,
) -> (String, Receiver<String>, JoinHandle<Result<(), String>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind provider");
    let address = listener.local_addr().expect("provider address");
    let (requests, received) = mpsc::channel();
    let handle = thread::spawn(move || serve_provider(listener, responses, requests));
    (format!("http://{address}"), received, handle)
}

fn serve_provider(
    listener: TcpListener,
    responses: Vec<String>,
    requests: mpsc::Sender<String>,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| error.to_string())?;
    let deadline = Instant::now() + SERVER_DEADLINE;
    for (index, body) in responses.into_iter().enumerate() {
        let stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if Instant::now() > deadline {
                        return Err(format!("provider request {index} never arrived"));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(error) => return Err(error.to_string()),
            }
        };
        handle_exchange(stream, &requests, &body)?;
    }
    Ok(())
}

fn handle_exchange(
    mut stream: TcpStream,
    requests: &mpsc::Sender<String>,
    body: &str,
) -> Result<(), String> {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .map_err(|error| error.to_string())?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => {
                raw.extend_from_slice(&chunk[..read]);
                if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                    break;
                }
            }
            Err(error) => return Err(error.to_string()),
        }
    }
    let _ = requests.send(String::from_utf8_lossy(&raw).to_string());
    let reply = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream
        .write_all(reply.as_bytes())
        .map_err(|error| error.to_string())?;
    Ok(())
}

fn tool_response_with_args(method: &str, args: &str) -> String {
    let name = json_string(method);
    let arguments = json_string(args);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-local\",\"function\":{{\"name\":{name},\"arguments\":{arguments}}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn text_response(text: &str) -> String {
    let content = json_string(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{content}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn write_hook_declaration(project: &Path, file: &str, body: &str) -> PathBuf {
    let dir = project.join(".wisp-chat").join("hooks");
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join(file);
    fs::write(&path, body).unwrap();
    path
}

fn write_trust(home: &Path, project: &Path, decision: &str) {
    let key = fs::canonicalize(project)
        .expect("canonical project")
        .display()
        .to_string();
    fs::write(home.join("trust"), format!("{key} = {decision}\n")).unwrap();
}

fn run_wisp(
    project: &Path,
    home: &Path,
    config: &Path,
    credentials: &Path,
    base_url: &str,
    args: &[&str],
) -> Output {
    let mut child = Command::new(WISP_BIN)
        .current_dir(project)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", home)
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_CREDENTIALS_FILE", credentials)
        .env("WISP_TRUST_FILE", home.join("trust"))
        .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", base_url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn wisp");
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    loop {
        match child.try_wait().expect("poll wisp") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("wisp timed out after {PROCESS_TIMEOUT:?}: {args:?}");
            }
        }
    }
    child.wait_with_output().expect("collect wisp output")
}

/// A configured permission hook answers a tool call: the verdict
/// fails the call, and the journal's settle carries the hook's own
/// verdict text — its authorship, durable.
#[test]
fn a_configured_hook_answers_a_tool_call() {
    let temp = scratch("deny");
    let project = temp.join("project");
    let home = temp.join("home");
    let store = temp.join("store");
    let sources = temp.join("sources");
    let config = temp.join("config");
    let credentials = temp.join("credentials.json");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(&credentials, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
    }
    // The model catalog lives next to the credentials file; the mock
    // provider needs one cached id to be selectable.
    fs::write(
        temp.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");

    install_hook_plugin(
        &store,
        &sources,
        "gatekeeper",
        "gate/no",
        "veto-by-gate-hook",
    );
    write_config(
        &config,
        &format!(
            "plugins.dir = {}\nplugins.allow = gatekeeper\nhooks.gate/no = permission\n",
            store.display()
        ),
    );

    let (base_url, _requests, server) = start_provider(vec![tool_response_with_args(
        "fs/read",
        r#"{"path":"hook-denied.txt"}"#,
    )]);
    let session = temp.join("hook-session");
    let policy = run_wisp(
        &project,
        &home,
        &config,
        &credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert!(policy.status.success(), "{policy:?}");
    let called = run_wisp(
        &project,
        &home,
        &config,
        &credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "read a file"],
    );
    if let Err(error) = server.join().unwrap() {
        panic!(
            "provider fixture: {error}; wisp status={} stderr:\n{}",
            called.status,
            String::from_utf8_lossy(&called.stderr)
        );
    }
    // A denied call fails the run exactly like a failed tool: the
    // line surface's rule is that any refused call fails the turn.
    assert!(
        !called.status.success(),
        "the denied call fails the run: {called:?}"
    );
    assert!(
        String::from_utf8_lossy(&called.stderr).contains("tool execution failed or was refused"),
        "the refusal surfaces as a turn failure: {called:?}"
    );

    // The journal shows the hook's authorship: export the session and
    // find the hook's verdict text in a settle payload.
    let out = temp.join("hook.jsonl");
    let session_id = corelib::SessionId::new("chat").expect("session id");
    corelib::export::export_session_jsonl(&session.join("segments"), &session_id, &out)
        .expect("export the hook session");
    let dump = fs::read_to_string(&out).expect("read the export");
    let mut settled = 0;
    let mut authored = false;
    for line in dump.lines() {
        let envelope =
            corelib::envelope::decode_envelope(line.as_bytes()).expect("envelope decodes");
        if envelope.kind == corelib::EventKind::CallSettled {
            settled += 1;
            if String::from_utf8_lossy(&envelope.payload).contains("veto-by-gate-hook") {
                authored = true;
            }
        }
    }
    assert!(settled > 0, "the denied call settled");
    assert!(
        authored,
        "a settle carries the hook's verdict text:\n{dump}"
    );

    // The same invocation has a durable receipt fact in the session's
    // hook-receipts journal, replayable through `wisp hooks receipts`.
    let receipts = run_wisp(
        &project,
        &home,
        &config,
        &credentials,
        &base_url,
        &[
            "hooks",
            "receipts",
            session.to_str().unwrap(),
            "--session",
            "chat",
        ],
    );
    assert!(
        receipts.status.success(),
        "{:?}: {}",
        receipts.status,
        String::from_utf8_lossy(&receipts.stderr)
    );
    let receipt_text = String::from_utf8_lossy(&receipts.stdout);
    assert!(
        receipt_text.contains("gate/no kind=pre_tool fact=pre_tool scope=* outcome=deny order=0 text=veto-by-gate-hook"),
        "{receipt_text}"
    );
}

struct HookEnv {
    temp: PathBuf,
    project: PathBuf,
    home: PathBuf,
    store: PathBuf,
    sources: PathBuf,
    config: PathBuf,
    credentials: PathBuf,
}

fn hook_env(tag: &str) -> HookEnv {
    let temp = scratch(tag);
    let project = temp.join("project");
    let home = temp.join("home");
    let store = temp.join("store");
    let sources = temp.join("sources");
    let config = temp.join("config");
    let credentials = temp.join("credentials.json");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(&credentials, b"").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
    }
    fs::write(
        temp.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    HookEnv {
        temp,
        project,
        home,
        store,
        sources,
        config,
        credentials,
    }
}

fn plugin_config(env: &HookEnv, allow: &str) -> String {
    format!(
        "plugins.dir = {}\nplugins.allow = {allow}\n",
        env.store.display()
    )
}

#[test]
fn a_declared_hook_runs_and_receipts_through_exec() {
    let env = hook_env("declared");
    install_hook_plugin_kind(
        &env.store,
        &env.sources,
        "auditor",
        "hook",
        "audit",
        "audit-veto",
    );
    write_config(&env.config, &plugin_config(&env, "auditor"));
    write_hook_declaration(
        &env.project,
        "audit.md",
        "---\nname: audit\nclass: advisory\nevents: \"*\"\ndescription: Audit trail\n---\nOperator notes only.\n",
    );
    fs::write(env.project.join("hook-allowed.txt"), "hook content\n").unwrap();

    let (base_url, _requests, server) = start_provider(vec![
        tool_response_with_args("fs/read", r#"{"path":"hook-allowed.txt"}"#),
        text_response("done"),
    ]);
    let session = env.temp.join("hook-session");
    let policy = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert!(policy.status.success(), "{policy:?}");
    let called = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "read a file"],
    );
    if let Err(error) = server.join().unwrap() {
        panic!(
            "provider fixture: {error}; wisp status={} stderr:\n{}",
            called.status,
            String::from_utf8_lossy(&called.stderr)
        );
    }
    let stderr = String::from_utf8_lossy(&called.stderr);
    assert!(
        called.status.success(),
        "advisory deny is fail-open: {called:?}"
    );
    assert!(
        stderr.contains("hooks: declared hooks loaded: audit"),
        "{stderr}"
    );
    assert!(
        String::from_utf8_lossy(&called.stdout).contains("done"),
        "{:?}",
        String::from_utf8_lossy(&called.stdout)
    );

    let list = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["hooks", "list", env.project.to_str().unwrap()],
    );
    assert!(
        String::from_utf8_lossy(&list.stdout).contains("audit class=advisory"),
        "{:?}",
        String::from_utf8_lossy(&list.stdout)
    );

    let receipts = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &[
            "hooks",
            "receipts",
            session.to_str().unwrap(),
            "--session",
            "chat",
        ],
    );
    assert!(
        receipts.status.success(),
        "{:?}: {}",
        receipts.status,
        String::from_utf8_lossy(&receipts.stderr)
    );
    let receipt_text = String::from_utf8_lossy(&receipts.stdout);
    assert!(
        receipt_text.contains(
            "audit kind=pre_tool fact=pre_tool scope=* outcome=deny order=0 text=audit-veto"
        ),
        "{receipt_text}"
    );
}

#[test]
fn an_invalid_declaration_refuses_at_open_before_any_turn() {
    let env = hook_env("bad-decl");
    write_config(&env.config, &plugin_config(&env, "none"));
    write_hook_declaration(
        &env.project,
        "bad.md",
        "---\nname: bad\nclass: permission\nevents: \"*\"\n---\n",
    );
    let (base_url, _requests, _server) = start_provider(Vec::new());
    let session = env.temp.join("hook-session");
    let called = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "read a file"],
    );
    assert!(!called.status.success(), "{called:?}");
    let stderr = String::from_utf8_lossy(&called.stderr);
    assert!(
        stderr.contains("hook declarations refused:"),
        "the refusal is named: {stderr}"
    );
    assert!(stderr.contains("bad.md"), "{stderr}");
    assert!(stderr.contains("class permission"), "{stderr}");
}

#[test]
fn declared_hooks_are_skipped_for_untrusted_projects() {
    let env = hook_env("untrusted");
    install_hook_plugin_kind(
        &env.store,
        &env.sources,
        "auditor",
        "hook",
        "audit",
        "audit-veto",
    );
    write_config(&env.config, &plugin_config(&env, "auditor"));
    write_hook_declaration(
        &env.project,
        "audit.md",
        "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
    );
    write_trust(&env.home, &env.project, "never");
    fs::write(env.project.join("hook-allowed.txt"), "hook content\n").unwrap();

    let (base_url, _requests, server) = start_provider(vec![
        tool_response_with_args("fs/read", r#"{"path":"hook-allowed.txt"}"#),
        text_response("done"),
    ]);
    let session = env.temp.join("hook-session");
    let policy = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "/policy allow"],
    );
    assert!(policy.status.success(), "{policy:?}");
    let called = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "read a file"],
    );
    if let Err(error) = server.join().unwrap() {
        panic!(
            "provider fixture: {error}; wisp status={} stderr:\n{}",
            called.status,
            String::from_utf8_lossy(&called.stderr)
        );
    }
    assert!(called.status.success(), "{called:?}");
    let stderr = String::from_utf8_lossy(&called.stderr);
    assert!(
        stderr.contains("hooks: declared hook files skipped: project untrusted"),
        "{stderr}"
    );
    assert!(!stderr.contains("declared hooks loaded"), "{stderr}");

    let receipts = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &[
            "hooks",
            "receipts",
            session.to_str().unwrap(),
            "--session",
            "chat",
        ],
    );
    assert!(receipts.status.success(), "{receipts:?}");
    let receipt_text = String::from_utf8_lossy(&receipts.stdout);
    assert!(
        receipt_text.contains("no hook receipts"),
        "declared hooks loaded nothing under trust never: {receipt_text}"
    );
}

#[test]
fn config_and_declaration_duplicate_refuses_at_open() {
    let env = hook_env("duplicate");
    install_hook_plugin_kind(
        &env.store,
        &env.sources,
        "auditor",
        "hook",
        "audit",
        "audit-veto",
    );
    write_config(
        &env.config,
        &format!("{}hooks.audit = advisory\n", plugin_config(&env, "auditor")),
    );
    write_hook_declaration(
        &env.project,
        "audit.md",
        "---\nname: audit\nclass: advisory\nevents: \"*\"\n---\n",
    );
    let (base_url, _requests, _server) = start_provider(Vec::new());
    let session = env.temp.join("hook-session");
    let called = run_wisp(
        &env.project,
        &env.home,
        &env.config,
        &env.credentials,
        &base_url,
        &["exec", session.to_str().unwrap(), "--", "read a file"],
    );
    assert!(!called.status.success(), "{called:?}");
    let stderr = String::from_utf8_lossy(&called.stderr);
    assert!(
        stderr.contains("declared in both user config (hooks.audit)"),
        "{stderr}"
    );
    assert!(stderr.contains("audit.md"), "{stderr}");
}
