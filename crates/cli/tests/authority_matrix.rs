//! RD-27 authority matrix at the CLI boundary: one trust decision
//! governs every project resource an entry point can discover or
//! dispatch, table-driven over fresh / trusted / forgotten / reopened
//! states, and every supported entry point checks policy before it
//! calls a tool.
//!
//! Resources: instructions (AGENTS.md / CLAUDE.md / WISP.md via
//! `/docs`), contributed commands under `.wisp-chat/commands`, agents
//! under `.wisp-chat/agents`, memory under `.wisp-chat/memory`, and the
//! external `WISP_CHAT_*_DIR` override directories. Plugins answer to
//! the user-layer allowlist, not project trust.

use std::io::{BufRead, Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let attempt = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wisp-authority-{tag}-{}-{attempt}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        Scratch { dir }
    }
    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One piped chat run against a session root: the lines, then the
/// combined output.
fn chat(root: &Path, cwd: &Path, home: &Path, lines: &str) -> (Option<i32>, String, String) {
    let creds = home.join("credentials.env");
    let trust = home.join("trust.json");
    let mut child = Command::new(wisp())
        .args(["chat", root.to_str().expect("root")])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("WISP_CREDENTIALS_FILE", &creds)
        .env("WISP_TRUST_FILE", &trust)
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
        .write_all(lines.as_bytes())
        .expect("lines write");
    let output = child.wait_with_output().expect("wisp waits");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

fn trust_store(home: &Path, project: &Path, decision: Option<&str>) {
    let path = home.join("trust.json");
    let key = std::fs::canonicalize(project)
        .expect("project canonical")
        .display()
        .to_string();
    match decision {
        Some(word) => std::fs::write(&path, format!("{key} = {word}\n")).expect("trust writes"),
        None => {
            let _ = std::fs::remove_file(&path);
        }
    }
}

/// A project carrying every repo-local resource, each with its own
/// marker: foreign docs, first-party doc, contributed command, agent
/// brief, and memory fact.
fn provisioned_project(dir: &Path) -> PathBuf {
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    std::fs::write(
        project.join("AGENTS.md"),
        "PROJECT-INSTRUCTION-MARKER tabs\n",
    )
    .expect("doc");
    std::fs::write(project.join("CLAUDE.md"), "claude rules\n").expect("doc");
    std::fs::write(project.join("WISP.md"), "WISP-FIRST-PARTY-MARKER\n").expect("doc");
    let commands = project.join(".wisp-chat").join("commands");
    std::fs::create_dir_all(&commands).expect("commands dir");
    std::fs::write(
        commands.join("review.md"),
        "# review\n> Review the diff.\n---\nLook at {args}.\n",
    )
    .expect("command asset");
    let agents = project.join(".wisp-chat").join("agents");
    std::fs::create_dir_all(&agents).expect("agents dir");
    std::fs::write(
        agents.join("reviewer.md"),
        "# reviewer\n> Reviews.\n---\nAGENT-BRIEF-MARKER: review carefully.\n",
    )
    .expect("agent brief");
    let memory = project.join(".wisp-chat").join("memory");
    std::fs::create_dir_all(&memory).expect("memory dir");
    std::fs::write(
        memory.join("facts.log"),
        "{\"seq\":1,\"op\":\"add\",\"fact\":\"MEMORY-FACT-MARKER journal is truth\"}\n",
    )
    .expect("facts log");
    project
}

#[test]
fn fresh_trusted_forgotten_and_reopened_projects_gate_every_resource() {
    let scratch = Scratch::new("table");
    let dir = scratch.path();
    let project = provisioned_project(dir);
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");

    // Fresh (undecided): foreign docs load with the hint, every
    // resource is discoverable.
    trust_store(&home, &project, None);
    let (_, out, _) = chat(
        &root,
        &project,
        &home,
        "/docs\n/help\n/agents\n/memory\n/quit\n",
    );
    assert!(out.contains("AGENTS.md"), "fresh keeps foreign docs: {out}");
    assert!(out.contains("CLAUDE.md"), "{out}");
    assert!(out.contains("WISP.md"), "{out}");
    assert!(
        out.contains("/commands/review <args>"),
        "contrib row in help: {out}"
    );
    assert!(out.contains("reviewer"), "agent listed: {out}");
    assert!(out.contains("MEMORY-FACT-MARKER"), "memory read: {out}");

    // Trusted (always): the same load, quieter.
    trust_store(&home, &project, Some("always"));
    let (_, out, _) = chat(
        &root,
        &project,
        &home,
        "/docs\n/help\n/agents\n/memory\n/quit\n",
    );
    assert!(
        out.contains("AGENTS.md"),
        "always keeps foreign docs: {out}"
    );
    assert!(out.contains("WISP.md"), "{out}");
    assert!(out.contains("/commands/review <args>"), "{out}");
    assert!(out.contains("reviewer"), "{out}");
    assert!(out.contains("MEMORY-FACT-MARKER"), "{out}");

    // Untrusted (never): foreign docs dropped, resources disabled
    // everywhere they surface, each refusal named.
    trust_store(&home, &project, Some("never"));
    let (_, out, err) = chat(
        &root,
        &project,
        &home,
        "/docs\n/status\n/help\n/agents\n/memory\n/quit\n",
    );
    let text = format!("{out}{err}");
    assert!(
        !text.contains("AGENTS.md ("),
        "foreign docs dropped: {text}"
    );
    assert!(!text.contains("CLAUDE.md ("), "{text}");
    assert!(
        text.contains("project docs: none"),
        "the untrusted project loads no docs: {text}"
    );
    assert!(
        text.contains("project untrusted (foreign docs skipped)"),
        "the untrusted standing is named: {text}"
    );
    assert!(
        !text.contains("/commands/review"),
        "contrib rows cleared: {text}"
    );
    assert!(text.contains("agents disabled"), "{text}");
    assert!(text.contains("memory stays unread"), "{text}");

    // Forgotten: the undecided load returns.
    trust_store(&home, &project, None);
    let (_, out, _) = chat(
        &root,
        &project,
        &home,
        "/docs\n/help\n/agents\n/memory\n/quit\n",
    );
    assert!(out.contains("AGENTS.md"), "forget restores: {out}");
    assert!(out.contains("/commands/review <args>"), "{out}");
    assert!(out.contains("reviewer"), "{out}");
    assert!(out.contains("MEMORY-FACT-MARKER"), "{out}");

    // Reopened after never: the stored decision still governs the next
    // process, and `/trust always` brings every resource back together.
    trust_store(&home, &project, Some("never"));
    let (_, out, err) = chat(
        &root,
        &project,
        &home,
        "/trust always\n/trust\n/docs\n/help\n/agents\n/memory\n/quit\n",
    );
    let text = format!("{out}{err}");
    assert!(text.contains("trusted (always)"), "{text}");
    assert!(
        text.contains("AGENTS.md ("),
        "always after reopen loads foreign docs: {text}"
    );
    assert!(text.contains("/commands/review <args>"), "{text}");
    assert!(text.contains("reviewer"), "{text}");
    assert!(text.contains("MEMORY-FACT-MARKER"), "{text}");
}

/// The external `WISP_CHAT_*_DIR` override directories are operator-named
/// scopes that follow the same trust decision as the repo-local ones:
/// `/trust never` disables them everywhere they surface, and the owner
/// label is the override directory's base name.
#[test]
fn external_resource_dirs_follow_the_same_trust_decision() {
    let scratch = Scratch::new("external");
    let dir = scratch.path();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");

    let ext_commands = dir.join("ext-commands");
    std::fs::create_dir_all(&ext_commands).expect("dir");
    std::fs::write(
        ext_commands.join("review.md"),
        "# review\n> Review the diff.\n---\nLook at {args}.\n",
    )
    .expect("asset");
    let ext_agents = dir.join("ext-agents");
    std::fs::create_dir_all(&ext_agents).expect("dir");
    std::fs::write(
        ext_agents.join("outsider.md"),
        "# outsider\n> Reviews.\n---\nEXTERNAL-AGENT-MARKER.\n",
    )
    .expect("brief");
    let ext_memory = dir.join("ext-memory");
    std::fs::create_dir_all(&ext_memory).expect("dir");
    std::fs::write(
        ext_memory.join("facts.log"),
        "{\"seq\":1,\"op\":\"add\",\"fact\":\"EXTERNAL-MEMORY-FACT\"}\n",
    )
    .expect("log");

    let creds = home.join("credentials.env");
    let trust = home.join("trust.json");
    let run = |lines: &str| {
        let mut child = Command::new(wisp())
            .args(["chat", root.to_str().expect("root")])
            .current_dir(&project)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("WISP_CREDENTIALS_FILE", &creds)
            .env("WISP_TRUST_FILE", &trust)
            .env("WISP_CONFIG_FILE", home.join("missing-config"))
            .env(
                "WISP_PROJECT_CONFIG_FILE",
                home.join("missing-project-config"),
            )
            .env("WISP_CHAT_COMMANDS_DIR", &ext_commands)
            .env("WISP_CHAT_AGENTS_DIR", &ext_agents)
            .env("WISP_CHAT_MEMORY_DIR", &ext_memory)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("wisp chat runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(lines.as_bytes())
            .expect("lines write");
        let output = child.wait_with_output().expect("wisp waits");
        (
            String::from_utf8_lossy(&output.stdout).into_owned(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };

    let key = std::fs::canonicalize(&project)
        .expect("project canonical")
        .display()
        .to_string();
    std::fs::write(&trust, format!("")).expect("empty store");

    let (out, err) = run("/help\n/agents\n/memory\n/quit\n");
    let text = format!("{out}{err}");
    assert!(
        text.contains("/ext-commands/review <args>"),
        "owner label is the dir basename: {text}"
    );
    assert!(
        text.contains("outsider"),
        "external agent discovered: {text}"
    );
    assert!(
        text.contains("EXTERNAL-MEMORY-FACT"),
        "external memory read: {text}"
    );

    std::fs::write(&trust, format!("{key} = never\n")).expect("never");
    let (out, err) = run("/ext-commands/review hello\n/help\n/agents\n/memory\n/quit\n");
    let text = format!("{out}{err}");
    assert!(
        !text.contains("/ext-commands/review <args>"),
        "never clears external contrib: {text}"
    );
    assert!(
        !text.contains("Look at hello."),
        "never refuses external dispatch: {text}"
    );
    assert!(
        text.contains("agents disabled"),
        "never disables external agents: {text}"
    );
    assert!(
        text.contains("memory stays unread"),
        "never disables external memory: {text}"
    );

    std::fs::write(&trust, format!("{key} = always\n")).expect("always");
    let (out, err) = run("/help\n/agents\n/memory\n/quit\n");
    let text = format!("{out}{err}");
    assert!(
        text.contains("/ext-commands/review <args>"),
        "always restores external contrib: {text}"
    );
    assert!(text.contains("outsider"), "{text}");
    assert!(text.contains("EXTERNAL-MEMORY-FACT"), "{text}");
}

/// Plugins answer to the user-layer allowlist, not project trust
/// (RD-27): a project `.wisp/config` suggestion alone never starts or
/// grants the plugin even under `/trust always`, while the user
/// config's `plugins.dir` + `plugins.allow` starts it regardless of
/// the project's trust standing.
#[test]
fn plugin_authority_is_the_user_allowlist_independent_of_project_trust() {
    use install::{InstallOpts, Installer};
    let scratch = Scratch::new("plugins");
    let dir = scratch.path();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let store = dir.join("store");
    let source_root = dir.join("sources");
    let marker = dir.join("marker");
    let config = dir.join("config");
    let trust = dir.join("trust");

    let source = source_root.join("alpha");
    std::fs::create_dir_all(source.join("bin")).expect("bin");
    std::fs::write(
        source.join("bin/plugin"),
        include_str!("fixtures/abi-echo.sh"),
    )
    .expect("fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            source.join("bin/plugin"),
            std::fs::Permissions::from_mode(0o755),
        )
        .expect("executable");
    }
    let hash = install::sha256_hex(&source.join("bin/plugin")).expect("hash");
    let manifest = format!(
        "{{\"name\":\"alpha\",\"version\":\"0.1.0\",\"entry\":\"bin/plugin\",\"files\":[{{\"path\":\"bin/plugin\",\"sha256\":\"{}\"}}],\"abi\":{{\"protocol\":\"v0\",\"contributions\":[{{\"kind\":\"tool\",\"name\":\"fixture/echo\"}}],\"tools\":[{{\"name\":\"fixture/echo\",\"description\":\"local lifecycle fixture\",\"params\":{{\"required\":[],\"optional\":[]}}}}],\"args\":[\"ok\"]}}}}",
        hash
    );
    std::fs::write(source.join("wisp-plugin.json"), manifest).expect("manifest");
    let (mut installer, _) = Installer::open(&store).expect("store opens");
    installer
        .install_local("alpha", &source, &InstallOpts::default())
        .expect("installs");
    drop(installer);

    let key = std::fs::canonicalize(&project)
        .expect("project canonical")
        .display()
        .to_string();
    std::fs::write(&trust, format!("{key} = always\n")).expect("trust always");

    // Project suggestion alone: the repo's own `.wisp/config` names the
    // plugin, but the user layer never allowlisted it.
    std::fs::create_dir_all(project.join(".wisp")).expect("wisp dir");
    std::fs::write(
        project.join(".wisp").join("config"),
        format!("plugins.dir = {}\nplugins.allow = alpha\n", store.display()),
    )
    .expect("project suggestion");
    std::fs::write(&config, "").expect("empty user config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).expect("private");
        std::fs::set_permissions(
            project.join(".wisp").join("config"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("private");
    }

    let listed = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        &["plugin", "list", store.to_str().expect("store")],
    );
    assert!(listed.status.success(), "list succeeds: {:?}", listed);
    let list_text = String::from_utf8_lossy(&listed.stdout);
    assert!(
        list_text.contains("alpha\t0.1.0\tdisabled\tinert"),
        "the suggested plugin stays inert: {list_text}"
    );
    assert!(
        !marker.exists(),
        "suggestion alone never starts plugin code"
    );

    let enabled = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        &["plugin", "enable", "alpha"],
    );
    assert!(!enabled.status.success(), "suggestion alone grants nothing");
    assert!(
        String::from_utf8_lossy(&enabled.stderr).contains("not allowlisted"),
        "{:?}",
        String::from_utf8_lossy(&enabled.stderr)
    );

    // The user allowlist grants it even under `/trust never`.
    std::fs::write(&trust, format!("{key} = never\n")).expect("trust never");
    std::fs::write(project.join(".wisp").join("config"), "").expect("project suggestion cleared");
    std::fs::write(
        &config,
        format!("plugins.dir = {}\nplugins.allow = alpha\n", store.display()),
    )
    .expect("user allowlist");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).expect("private");
        std::fs::set_permissions(
            project.join(".wisp").join("config"),
            std::fs::Permissions::from_mode(0o600),
        )
        .expect("private");
    }
    let enabled = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        &["plugin", "enable", "alpha"],
    );
    assert!(
        enabled.status.success(),
        "user allowlist enables under never: {:?}",
        String::from_utf8_lossy(&enabled.stderr)
    );
    let started = run_wisp(
        &project,
        &home,
        &config,
        &trust,
        Some(&marker),
        &[
            "exec",
            dir.join("plugin-session").to_str().expect("session"),
            "--demo",
            "--",
            "hello",
        ],
    );
    assert!(
        started.status.success(),
        "startup with the allowlisted plugin under never: {:?}",
        String::from_utf8_lossy(&started.stderr)
    );
}

fn run_wisp(
    project: &Path,
    home: &Path,
    config: &Path,
    trust: &Path,
    marker: Option<&Path>,
    args: &[&str],
) -> std::process::Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(project)
        .args(args)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_TRUST_FILE", trust)
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            project.join(".wisp").join("config"),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(marker) = marker {
        command.env("WISP_TEST_PLUGIN_MARKER", marker);
    }
    let output = command.output().expect("wisp runs");
    output
}

/// Entry-point policy table, dispatch half (RD-27): a saved Deny
/// policy governs a headless `wisp exec` turn whose model plans a
/// tool call — the call is denied before dispatch, no side effect
/// lands, and the run fails.
#[test]
fn a_saved_deny_policy_refuses_a_model_tool_call_headless() {
    let scratch = Scratch::new("exec-deny");
    let dir = scratch.path();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let creds = home.join("credentials.env");
    std::fs::write(&creds, "").expect("creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("private");
    }
    std::fs::write(
        home.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("catalog");
    std::fs::create_dir_all(&root).expect("session root");

    corelib::session_state::save(
        &root,
        &corelib::session_state::SessionState {
            approval_default: "deny".to_string(),
            ..Default::default()
        },
    )
    .expect("seed deny policy");

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback provider");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}/v1", listener.local_addr().expect("addr"));
    let marker = project.join("must-not-run");
    let command = format!("touch {}", marker.display());
    let arguments = format!(r#"{{"command":{}}}"#, json_string(&command));
    let tool_call = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-deny\",\"function\":{{\"name\":\"bash/run\",\"arguments\":{}}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}}}\n\ndata: [DONE]\n\n",
        json_string(&arguments)
    );
    let follow_text = json_string("the denied plan was refused");
    let follow = format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{follow_text}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    );
    let responses = vec![tool_call.clone(), follow.to_string()];
    std::thread::spawn(move || serve_loopback(listener, responses));

    let child = Command::new(wisp())
        .args([
            "exec",
            root.to_str().expect("root"),
            "--",
            "run the command",
        ])
        .current_dir(&project)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("WISP_CREDENTIALS_FILE", &creds)
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .env("WISP_PROVIDER_MOCK_API_KEY", "deny-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", &endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("exec runs");
    let output = child.wait_with_output().expect("exec waits");
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        !output.status.success(),
        "a denied call fails exec: {stdout} {stderr}"
    );
    assert!(
        stderr.contains("DeniedByPolicy"),
        "the saved Deny policy refuses the call: {stderr}"
    );
    assert!(!marker.exists(), "the denied tool never ran");
}

fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

fn serve_loopback(listener: TcpListener, responses: Vec<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    for body in responses {
        let mut stream = loop {
            if std::time::Instant::now() >= deadline {
                return;
            }
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => return,
            }
        };
        let mut reader = std::io::BufReader::new(&stream);
        let mut request_line = String::new();
        if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
            return;
        }
        let mut line = String::new();
        let mut length = 0;
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                break;
            }
            if let Some((key, value)) = line.split_once(':') {
                if key.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body_in = Vec::new();
        if length > 0 {
            body_in.resize(length.min(1 << 20), 0);
            let _ = reader.read_exact(&mut body_in);
        }
        let payload = if request_line.starts_with("GET") {
            r#"{"data":[{"id":"mock-model"}]}"#.to_string()
        } else {
            body.clone()
        };
        let kind = if request_line.starts_with("GET") {
            "application/json"
        } else {
            "text/event-stream"
        };
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(payload.as_bytes());
        let _ = stream.flush();
    }
}

/// Persisted grants carry their scope (RD-27): a session state seeded
/// with approvals approved in project A restores them for a chat
/// rooted in project A, while the same root reopened from project B
/// refuses them with the not-restored notice and prompts instead.
/// A legacy state without a grant scope falls back to its saved
/// project provenance.
#[test]
fn persisted_grant_scope_governs_reopen_across_projects() {
    let scratch = Scratch::new("grant-scope");
    let dir = scratch.path();
    let project_a = dir.join("project-a");
    let project_b = dir.join("project-b");
    std::fs::create_dir_all(&project_a).expect("a");
    std::fs::create_dir_all(&project_b).expect("b");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("root");
    let scope_a = std::fs::canonicalize(&project_a)
        .expect("canonical")
        .display()
        .to_string();

    corelib::session_state::save(
        &root,
        &corelib::session_state::SessionState {
            approval_default: "ask".to_string(),
            session_grants: vec!["tool/shell".to_string()],
            grant_scope: Some(scope_a.clone()),
            ..Default::default()
        },
    )
    .expect("seed scoped grant");

    let (code, out, err) = chat(&root, &project_a, &home, "!touch grant-a\n/quit\n");
    assert_eq!(code, Some(0), "{out} {err}");
    assert!(
        project_a.join("grant-a").exists(),
        "the restored grant ran the escape without a prompt: {out} {err}"
    );
    assert!(
        !err.contains("y/n") && !err.contains("allow once") && !out.contains("allow once"),
        "no approval prompt under the restored grant: {err}"
    );

    corelib::session_state::save(
        &root,
        &corelib::session_state::SessionState {
            approval_default: "ask".to_string(),
            session_grants: vec!["tool/shell".to_string()],
            grant_scope: Some(scope_a),
            ..Default::default()
        },
    )
    .expect("reseed scoped grant");
    let (_, out, err) = chat(&root, &project_b, &home, "!touch grant-b\nn\n/quit\n");
    let text = format!("{out}{err}");
    assert!(
        err.contains("allow once"),
        "another project inherits no grant, so the escape prompts: {text}"
    );
    assert!(
        !project_b.join("grant-b").exists(),
        "another project inherits no grant and the prompt was refused: {text}"
    );

    let legacy = corelib::session_state::SessionState {
        approval_default: "ask".to_string(),
        session_grants: vec!["tool/shell".to_string()],
        project: Some(project_a.display().to_string()),
        grant_scope: None,
        ..Default::default()
    };
    corelib::session_state::save(&root, &legacy).expect("seed legacy provenance");
    let (_, out, err) = chat(&root, &project_b, &home, "!touch grant-c\nn\n/quit\n");
    let text = format!("{out}{err}");
    assert!(
        err.contains("allow once"),
        "legacy saved project provenance scopes the grant too, so the escape prompts: {text}"
    );
    assert!(!project_b.join("grant-c").exists(), "{text}");
}
