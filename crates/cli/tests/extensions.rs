//! Project extension bundles (`docs/design/extensions-v0.md`): the
//! inventory/scaffold surface, namespaced mounts across hooks, skills,
//! agents, schedules, and instructions, the collision refusal, and the
//! project trust gate, all through the shipped binary.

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
    let dir = std::env::temp_dir().join(format!(
        "wisp-extensions-it-{tag}-{}-{id}",
        std::process::id()
    ));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(project: &Path, relative: &str, text: &str) {
    let path = project.join(relative);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(path, text).unwrap();
}

fn run_cli(project: &Path, args: &[&str]) -> Output {
    Command::new(WISP_BIN)
        .current_dir(project)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", project)
        .stdin(Stdio::null())
        .output()
        .expect("wisp runs")
}

fn provision_crm(project: &Path) {
    write(
        project,
        ".wisp-chat/extensions/crm/extension.md",
        "---\nname: crm\ndescription: CRM helpers\n---\n",
    );
    write(
        project,
        ".wisp-chat/extensions/crm/skills/triage/SKILL.md",
        "---\nname: triage\ndescription: Triage a ticket\n---\nTriage carefully.\n",
    );
    write(
        project,
        ".wisp-chat/extensions/crm/agents/reviewer.md",
        "# reviewer\n> Reviews the CRM diff.\n---\nReview it.\n",
    );
    write(
        project,
        ".wisp-chat/extensions/crm/schedules/nightly.md",
        "---\nname: nightly\ncron: \"0 2 * * *\"\ndescription: Nightly sync\n---\nSync.\n",
    );
    write(
        project,
        ".wisp-chat/extensions/crm/instructions.md",
        "CRM-INSTRUCTION-MARKER\n",
    );
}

#[test]
fn extension_list_prints_prefixed_assets_and_reports_invalid_bundles() {
    let temp = scratch("list");
    provision_crm(&temp);
    write(
        &temp,
        ".wisp-chat/extensions/crm/hooks/audit.md",
        "---\nname: audit\nclass: advisory\nevents: \"*\"\ndescription: Audit trail\n---\n",
    );
    let listed = run_cli(
        &temp,
        &["extension", "list", temp.to_str().unwrap(), "--json"],
    );
    assert!(listed.status.success(), "{listed:?}");
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("\"name\":\"crm\""), "{stdout}");
    assert!(stdout.contains("\"hooks\":[\"crm__audit\"]"), "{stdout}");
    assert!(stdout.contains("\"skills\":[\"crm-triage\"]"), "{stdout}");
    assert!(
        stdout.contains("\"agents\":[\"crm__reviewer\"]"),
        "{stdout}"
    );
    assert!(
        stdout.contains("\"schedules\":[\"crm__nightly\"]"),
        "{stdout}"
    );
    assert!(stdout.contains("\"instructions\":true"), "{stdout}");

    let broken = scratch("list-invalid");
    write(
        &broken,
        ".wisp-chat/extensions/broken/extension.md",
        "---\nname: broken\n---\n",
    );
    let listed = run_cli(
        &broken,
        &["extension", "list", broken.to_str().unwrap(), "--json"],
    );
    assert_eq!(listed.status.code(), Some(1), "{listed:?}");
    let stdout = String::from_utf8_lossy(&listed.stdout);
    assert!(stdout.contains("\"invalid\":["), "{stdout}");
    assert!(
        stdout.contains("missing manifest field `description`"),
        "{stdout}"
    );
}

#[test]
fn extension_init_scaffolds_and_refuses_existing_directories() {
    let temp = scratch("init");
    let init = run_cli(&temp, &["extension", "init", "crm", temp.to_str().unwrap()]);
    assert!(init.status.success(), "{init:?}");
    assert!(temp
        .join(".wisp-chat/extensions/crm/extension.md")
        .is_file());
    assert!(temp.join(".wisp-chat/extensions/crm/hooks").is_dir());
    let again = run_cli(&temp, &["extension", "init", "crm", temp.to_str().unwrap()]);
    assert_eq!(again.status.code(), Some(2), "{again:?}");
    assert!(
        String::from_utf8_lossy(&again.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&again.stderr)
    );
    let listed = run_cli(&temp, &["extension", "list", temp.to_str().unwrap()]);
    assert!(listed.status.success(), "{listed:?}");
    assert!(String::from_utf8_lossy(&listed.stdout).contains("crm —"));
}

#[test]
fn schedules_list_and_chat_agents_and_docs_show_prefixed_extension_assets() {
    let temp = scratch("mount");
    let project = temp.join("project");
    let home = temp.join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    provision_crm(&project);

    let schedules = run_cli(
        &project,
        &["schedules", "list", project.to_str().unwrap(), "--json"],
    );
    assert!(schedules.status.success(), "{schedules:?}");
    let stdout = String::from_utf8_lossy(&schedules.stdout);
    assert!(stdout.contains("crm__nightly"), "{stdout}");

    let session_root = temp.join("sess");
    let mut child = Command::new(WISP_BIN)
        .args(["chat", session_root.to_str().unwrap()])
        .current_dir(&project)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", &home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp chat runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"/agents\n/docs\n/quit\n")
        .expect("lines write");
    let output = child.wait_with_output().expect("wisp waits");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "status={:?}: {stderr}",
        output.status
    );
    assert!(stdout.contains("crm__reviewer"), "{stdout}");
    assert!(stdout.contains("crm__instructions"), "{stdout}");
    assert!(stderr.contains("extensions: mounted crm"), "{stderr}");
}

#[test]
fn untrusted_projects_skip_extension_mounts_with_one_notice() {
    let temp = scratch("untrusted");
    let project = temp.join("project");
    let home = temp.join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    provision_crm(&project);
    let key = fs::canonicalize(&project).unwrap().display().to_string();
    fs::write(home.join("trust.json"), format!("{key} = never\n")).unwrap();
    let session_root = temp.join("sess");
    let mut child = Command::new(WISP_BIN)
        .args(["chat", session_root.to_str().unwrap()])
        .current_dir(&project)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", &home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp chat runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(b"/agents\n/docs\n/quit\n")
        .expect("lines write");
    let output = child.wait_with_output().expect("wisp waits");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("extensions: project extensions skipped: project untrusted"),
        "{stderr}"
    );
    assert!(!stderr.contains("extensions: mounted"), "{stderr}");
    assert!(!stdout.contains("crm__reviewer"), "{stdout}");
    assert!(!stdout.contains("crm__instructions"), "{stdout}");
}

#[test]
fn a_prefixed_name_collision_with_the_project_refuses_the_session() {
    let temp = scratch("collision");
    let project = temp.join("project");
    let home = temp.join("home");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    provision_crm(&project);
    write(
        &project,
        ".wisp-chat/skills/crm-triage/SKILL.md",
        "---\nname: crm-triage\ndescription: Project triage\n---\nProject triage.\n",
    );
    let key = fs::canonicalize(&project).unwrap().display().to_string();
    fs::write(home.join("trust.json"), format!("{key} = always\n")).unwrap();
    let child = Command::new(WISP_BIN)
        .args(["chat", temp.join("sess").to_str().unwrap()])
        .current_dir(&project)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", &home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("wisp chat runs");
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(!child.status.success(), "{child:?}");
    assert!(stderr.contains("extensions refused:"), "{stderr}");
    assert!(stderr.contains("crm-triage"), "{stderr}");
    assert!(stderr.contains("collides with"), "{stderr}");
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

fn install_hook_plugin(store: &Path, source_root: &Path, name: &str, hook: &str, pre: &str) {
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
        "{{\"name\":{},\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}],\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"hook\",\"name\":{}}}],\"tools\":[],\"args\":[{}]}}}}",
        json_string(name),
        hash,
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

#[test]
fn a_prefixed_extension_hook_fires_and_is_receipted() {
    let env = hook_env("hook");
    install_hook_plugin(
        &env.store,
        &env.sources,
        "auditor",
        "crm__audit",
        "audit-veto",
    );
    write_config(
        &env.config,
        &format!(
            "plugins.dir = {}\nplugins.allow = auditor\n",
            env.store.display()
        ),
    );
    write(
        &env.project,
        ".wisp-chat/extensions/crm/extension.md",
        "---\nname: crm\ndescription: CRM helpers\n---\n",
    );
    write(
        &env.project,
        ".wisp-chat/extensions/crm/hooks/audit.md",
        "---\nname: audit\nclass: advisory\nevents: \"*\"\ndescription: Audit trail\n---\n",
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
        stderr.contains("hooks: declared hooks loaded: crm__audit"),
        "{stderr}"
    );
    assert!(stderr.contains("extensions: mounted crm"), "{stderr}");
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
            "crm__audit kind=pre_tool fact=pre_tool scope=* outcome=deny order=0 text=audit-veto"
        ),
        "{receipt_text}"
    );
}
