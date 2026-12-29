//! RD-36: usable defaults through the shipped binary — local profile
//! composition, project memory provenance and removal, agent scaffolding,
//! and an isolated review fan-out that hands off bounded results.

use corelib::SessionId;
use fanoutlib::{Brief, WorkerReview, WorkerState, RUN_METHOD};
use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, HostHandshake, Payload};
use std::fs;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use subagents::{FailureStage, HandoffRecord};

const WISP_BIN: &str = env!("CARGO_BIN_EXE_wisp");
const PROCESS_TIMEOUT: Duration = Duration::from_secs(90);

fn stdout_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_text(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn assert_success(label: &str, output: &Output) {
    assert!(
        output.status.success(),
        "{label} failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        stdout_text(output),
        stderr_text(output)
    );
}

fn write_private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).expect("write fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).expect("private mode");
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "wisp-usable-defaults-{tag}-{}-{attempt}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("scratch root");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Fixture {
    temp: TempDir,
    project: PathBuf,
    home: PathBuf,
    config: PathBuf,
    trust: PathBuf,
    credentials: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let temp = TempDir::new(tag);
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let trust = temp.path().join("trust");
        let credentials = temp.path().join("credentials.env");
        fs::create_dir_all(&project).expect("project dir");
        fs::create_dir_all(&home).expect("home dir");
        write_private(&config, b"policy.destructive_ask = false\n");
        write_private(&credentials, b"");
        fs::write(
            temp.path().join("catalog-mock.json"),
            br#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
        )
        .expect("mock catalog");
        Self {
            temp,
            project,
            home,
            config,
            trust,
            credentials,
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(WISP_BIN);
        command
            .current_dir(&self.project)
            .env_clear()
            .env(
                "PATH",
                std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
            )
            .env("HOME", &self.home)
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
            .env("WISP_CONFIG_FILE", &self.config)
            .env("WISP_TRUST_FILE", &self.trust)
            .env("WISP_CREDENTIALS_FILE", &self.credentials)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn exec(&self, root: &Path, prompt: &str) -> Output {
        let mut command = self.command();
        command.args([
            "exec",
            "--session-root",
            root.to_str().expect("utf-8 session root"),
            "--",
            prompt,
        ]);
        run_wisp_command(command, PROCESS_TIMEOUT, &format!("wisp exec {prompt}"))
    }
}

fn with_mock_provider(command: &mut Command, base_url: &str) {
    command
        .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", base_url);
}

fn collect_output(child: Child, timeout: Duration, label: &str) -> Output {
    let pid = child.id();
    let (sender, receiver) = mpsc::channel();
    let handle = thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    match receiver.recv_timeout(timeout) {
        Ok(result) => {
            let _ = handle.join();
            result.unwrap_or_else(|error| panic!("collect {label}: {error}"))
        }
        Err(_) => {
            let _ = Command::new("sh")
                .args(["-c", &format!("kill -KILL {pid}")])
                .status();
            let _ = handle.join();
            panic!("{label} exceeded {timeout:?}");
        }
    }
}

fn run_wisp_command(mut command: Command, timeout: Duration, label: &str) -> Output {
    let child = command
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {label}: {error}"));
    collect_output(child, timeout, label)
}

fn feed_and_collect(mut command: Command, script: &str, timeout: Duration, label: &str) -> Output {
    let mut child = command
        .stdin(Stdio::piped())
        .spawn()
        .unwrap_or_else(|error| panic!("spawn {label}: {error}"));
    {
        let mut stdin = child.stdin.take().expect("child stdin");
        if let Err(error) = stdin.write_all(script.as_bytes()) {
            let _ = child.kill();
            let _ = child.wait();
            panic!("write stdin to {label}: {error}");
        }
    }
    collect_output(child, timeout, label)
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn newest_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                newest = Some(match newest {
                    Some(seen) if seen >= modified => seen,
                    _ => modified,
                });
            }
        }
    }
    newest
}

fn ensure_loadout_binaries() {
    let profile = Path::new(WISP_BIN).parent().expect("wisp profile");
    let target = profile.parent().expect("cargo target");
    let crates = ["fs", "bash", "git"];
    let bins = ["wisp-fs", "wisp-bash", "wisp-git"];
    let newest_source = crates
        .iter()
        .filter_map(|name| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("crates")
                .join(name)
                .join("src");
            newest_mtime(&dir)
        })
        .max();
    let stale = match newest_source {
        Some(source) => bins.iter().any(|name| {
            let binary = profile.join(name);
            match std::fs::metadata(&binary).and_then(|m| m.modified()) {
                Ok(built) => built <= source,
                Err(_) => true,
            }
        }),
        None => true,
    };
    if !stale {
        return;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut build = Command::new(cargo);
    build
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "build",
            "--locked",
            "--offline",
            "--bins",
            "-p",
            "fs",
            "-p",
            "bash",
            "-p",
            "git",
            "--target-dir",
        ])
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = build.spawn().expect("spawn sibling build");
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match child.try_wait().expect("poll sibling build") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("sibling build exceeded 180 seconds");
            }
        }
    }
    let output = child.wait_with_output().expect("collect sibling build");
    assert!(
        output.status.success(),
        "sibling build failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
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

fn text_response(text: &str) -> String {
    let content = json_string(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{content}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn tool_call_response(id: &str, method: &str, arguments: &str) -> String {
    let id = json_string(id);
    let name = json_string(method);
    let arguments = json_string(arguments);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":{id},\"function\":{{\"name\":{name},\"arguments\":{arguments}}}}}]}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n\n"
    )
}

fn read_http_request(mut stream: &TcpStream) -> std::io::Result<String> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end = loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
        if let Some(position) = request.windows(4).position(|value| value == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "missing content-length")
        })?;
    while request.len() < header_end + content_length {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended in body",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
    }
    Ok(String::from_utf8_lossy(&request[header_end..header_end + content_length]).into_owned())
}

type Router = dyn Fn(&str) -> Reply + Send + Sync + 'static;

enum Reply {
    Text(String),
    Stall,
}

struct RouteServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RouteServer {
    fn start(route: impl Fn(&str) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind provider");
        let address = listener.local_addr().expect("provider address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking listener");
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let route: Arc<Router> = Arc::new(route);
        let recorded = Arc::clone(&requests);
        let halt = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(240);
            while !halt.load(Ordering::SeqCst) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let route = Arc::clone(&route);
                        let recorded = Arc::clone(&recorded);
                        let halt = Arc::clone(&halt);
                        thread::spawn(move || {
                            serve_request(stream, &*route, &recorded, &halt);
                        });
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(2));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            base_url: format!("http://{address}"),
            requests,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> &str {
        &self.base_url
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }

    fn wait_for_request(&self, timeout: Duration, predicate: impl Fn(&str) -> bool) -> Vec<String> {
        let deadline = Instant::now() + timeout;
        loop {
            let snapshot = self.requests();
            if snapshot.iter().any(|body| predicate(body)) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for a matching provider request"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for RouteServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_request(
    mut stream: TcpStream,
    route: &Router,
    recorded: &Mutex<Vec<String>>,
    halt: &AtomicBool,
) {
    if stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .is_err()
    {
        return;
    }
    if stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .is_err()
    {
        return;
    }
    let Ok(body) = read_http_request(&stream) else {
        return;
    };
    recorded.lock().expect("requests lock").push(body.clone());
    match route(&body) {
        Reply::Text(sse) => {
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                sse.len(),
                sse
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        }
        Reply::Stall => {
            let deadline = Instant::now() + Duration::from_secs(180);
            while !halt.load(Ordering::SeqCst) && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(10));
            }
        }
    }
}

#[test]
fn profile_report_shows_member_contributions_and_session_loadout_names_the_profile() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("profile");
    let profile = fixture.temp.path().join("team-default.json");
    write_private(
        &profile,
        br#"{"profile":"team-default","base":"default","members":["core","fs","provider","skills"],"plugins":[]}"#,
    );
    let profile_path = profile.display().to_string();

    let mut loadout = fixture.command();
    loadout.args(["plugin", "loadout"]);
    loadout.env("WISP_PROFILE_FILE", &profile);
    let output = run_wisp_command(loadout, PROCESS_TIMEOUT, "wisp plugin loadout");
    assert_success("wisp plugin loadout", &output);
    let report = stdout_text(&output);
    assert!(
        report.contains(&format!("profile: team-default (source: {profile_path})")),
        "{report}"
    );
    assert!(
        report.contains(
            "capabilities: linked library crate corelib (journal, turn loop, context budget, and approval primitives)"
        ),
        "{report}"
    );
    assert!(
        report.contains(
            "capabilities: linked library crate provider (provider adapters, model catalog, and wire shapes)"
        ),
        "{report}"
    );
    assert!(
        report.contains(
            "capabilities: linked library crate skills (local SKILL.md catalog and script runner (`wisp skills`))"
        ),
        "{report}"
    );
    assert!(
        report.contains("capabilities: tools fs/read, fs/list, fs/write, fs/edit"),
        "{report}"
    );
    assert!(
        report.contains("bash: bundled member not selected by local profile"),
        "{report}"
    );
    assert!(
        report.contains("git: bundled member not selected by local profile"),
        "{report}"
    );
    assert!(report.contains("conflicts: none"), "{report}");
    assert!(!report.contains("  bash "), "{report}");
    assert!(!report.contains("  git "), "{report}");

    let session_root = fixture.temp.path().join("session");
    let mut exec = fixture.command();
    exec.env("WISP_PROFILE_FILE", &profile);
    exec.args([
        "exec",
        "--session-root",
        session_root.to_str().expect("utf-8 session root"),
        "--",
        "/loadout",
    ]);
    let output = run_wisp_command(exec, PROCESS_TIMEOUT, "wisp exec /loadout");
    assert_success("wisp exec /loadout", &output);
    let text = stdout_text(&output);
    assert!(
        text.contains("loadout team-default: ABI v0; members=core,fs,provider,skills; tools="),
        "{text}"
    );
    assert!(text.contains("fs/read"), "{text}");
    assert!(
        text.contains(
            "bundle default (abi v0); local profile team-default; 0 local plugin(s) active; subprocess members run with ambient user authority"
        ),
        "{text}"
    );
    assert!(
        text.contains(&format!("profile: team-default (source: {profile_path})")),
        "{text}"
    );
    assert!(
        text.contains("excluded: bash: bundled member not selected by local profile"),
        "{text}"
    );
    assert!(
        text.contains("excluded: git: bundled member not selected by local profile"),
        "{text}"
    );
    assert!(
        text.contains("member core: source=embedded dist/loadout/default.json (bundle default); trust=linked first-party crate corelib"),
        "{text}"
    );
    assert!(
        text.contains(
            "capabilities=linked library crate corelib (journal, turn loop, context budget, and approval primitives)"
        ),
        "{text}"
    );
    assert!(
        text.contains(
            "capabilities=linked library crate skills (local SKILL.md catalog and script runner (`wisp skills`))"
        ),
        "{text}"
    );
    assert!(text.contains("member fs:"), "{text}");
    assert!(text.contains("member provider:"), "{text}");
    assert!(!text.contains("member bash:"), "{text}");
    assert!(!text.contains("member git:"), "{text}");
}

#[test]
fn init_and_agents_defaults_work_through_the_shipped_binary() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("init");
    let session_root = fixture.project.join(".wisp-chat");
    let init = fixture.exec(&session_root, "/init");
    assert_success("/init", &init);
    let first = stdout_text(&init);
    assert!(first.contains("wrote"), "{first}");
    let agents_md = fixture.project.join("AGENTS.md");
    let reviewer_md = fixture
        .project
        .join(".wisp-chat")
        .join("agents")
        .join("reviewer.md");
    assert!(agents_md.is_file(), "/init writes AGENTS.md: {first}");
    assert!(
        reviewer_md.is_file(),
        "/init writes the reviewer agent: {first}"
    );
    let agents_bytes = fs::read(&agents_md).expect("AGENTS.md bytes");
    let reviewer_bytes = fs::read(&reviewer_md).expect("reviewer bytes");

    let listed = fixture.exec(&session_root, "/agents");
    assert_success("/agents", &listed);
    let listed_text = stdout_text(&listed);
    assert!(listed_text.contains("reviewer"), "{listed_text}");
    assert!(
        listed_text.contains("Reviews diffs with suspicion."),
        "{listed_text}"
    );

    let again = fixture.exec(&session_root, "/init");
    assert_success("second /init", &again);
    let second = stdout_text(&again);
    assert!(second.contains("kept"), "{second}");
    assert_eq!(
        fs::read(&agents_md).expect("AGENTS.md bytes"),
        agents_bytes,
        "/init keeps an existing AGENTS.md byte-identical"
    );
    assert_eq!(
        fs::read(&reviewer_md).expect("reviewer bytes"),
        reviewer_bytes,
        "/init keeps an existing reviewer agent byte-identical"
    );
}

#[test]
fn isolated_review_fan_out_inherits_the_profile_and_hands_off_bounded_results() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("review-demo");
    let repo = fixture.project.clone();
    fs::write(repo.join(".gitignore"), ".wisp-chat/\n.wisp-chat-*/\n").expect("gitignore");
    fs::write(
        repo.join("AGENTS.md"),
        "# Project notes\n\nPROJECT-DOC-MARKER: shared project conventions live here.\n",
    )
    .expect("agents doc");
    fs::write(repo.join("README.md"), "# review demo\n").expect("readme");
    git(&repo, &["init", "--quiet"]);
    git(&repo, &["config", "user.name", "Wisp Test"]);
    git(
        &repo,
        &["config", "user.email", "wisp-test@example.invalid"],
    );
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "--quiet", "-m", "initial commit"]);

    let root = repo.join(".wisp-chat");
    let agents_dir = root.join("agents");
    fs::create_dir_all(&agents_dir).expect("agents dir");
    fs::write(
        agents_dir.join("reviewer.md"),
        "# reviewer\n> Reviews the demo changes.\n---\nPARENT-AGENT-BRIEF-MARKER: parent-selected reviewer brief.\n",
    )
    .expect("reviewer agent");

    let server = RouteServer::start(|body| {
        if body.contains("Independently review this worker result") {
            return Reply::Text(text_response(
                r#"{"approved":true,"summary":"FINDING-NAMES-FILE"}"#,
            ));
        }
        if body.contains("PARENT-THIRD-MARKER") {
            return Reply::Text(text_response("PARENT-THIRD-REPLY"));
        }
        if body.contains("PARENT-SECOND-MARKER") {
            return Reply::Text(text_response("PARENT-SECOND-REPLY"));
        }
        if body.contains("PARENT-TRANSCRIPT-MARKER") {
            return Reply::Text(text_response("PARENT-FIRST-REPLY"));
        }
        if body.contains("WRITE-NOTES w1") {
            if body.contains("\"role\":\"tool\"") {
                return Reply::Text(text_response("WORKER-w1-DONE"));
            }
            let arguments = format!(
                "{{\"command\":{}}}",
                json_string(
                    "printf 'written by w1\\n' > notes-w1.md && git add notes-w1.md && git commit -q -m 'w1 notes'"
                )
            );
            return Reply::Text(tool_call_response("call-write-w1", "bash/run", &arguments));
        }
        if body.contains("WRITE-NOTES w2") {
            if body.contains("\"role\":\"tool\"") {
                return Reply::Text(text_response("WORKER-w2-DONE"));
            }
            let arguments = format!(
                "{{\"command\":{}}}",
                json_string(
                    "printf 'written by w2\\n' > notes-w2.md && git add notes-w2.md && git commit -q -m 'w2 notes'"
                )
            );
            return Reply::Text(tool_call_response("call-write-w2", "bash/run", &arguments));
        }
        Reply::Text(text_response("UNROUTED-REQUEST"))
    });

    let script = [
        "PARENT-TRANSCRIPT-MARKER",
        "/memory",
        "/remember PARENT-MEMORY-MARKER parent-only-project-fact",
        "/memory",
        "PARENT-SECOND-MARKER",
        "/agents reviewer",
        "/fanout 2 --worktrees WRITE-NOTES {{name}}",
        "/fanout status",
        "/fanout review worker-w1-1 check the finding names a file",
        "/fanout status",
        "/memory forget 1",
        "/memory",
        "PARENT-THIRD-MARKER",
    ]
    .join("\n")
        + "\n";
    let mut chat = fixture.command();
    with_mock_provider(&mut chat, server.base_url());
    chat.args(["chat", root.to_str().expect("utf-8 root")]);
    let output = feed_and_collect(chat, &script, PROCESS_TIMEOUT, "wisp chat review demo");
    let parent = SessionId::new("chat").expect("parent id");
    let rows_at_failure = fanoutlib::read_workers(&root, &parent);
    assert!(
        output.status.success(),
        "review demo chat failed: status={:?}\nstdout={}\nstderr={}\nrows={rows_at_failure:?}",
        output.status,
        stdout_text(&output),
        stderr_text(&output)
    );
    let text = stdout_text(&output);
    let facts_path = root.join("memory").join("facts.log");
    let facts_text = facts_path.display().to_string();
    assert!(text.contains("PARENT-FIRST-REPLY"), "{text}");
    assert!(text.contains("PARENT-SECOND-REPLY"), "{text}");
    assert!(text.contains("PARENT-THIRD-REPLY"), "{text}");
    assert!(
        text.contains("agent set to reviewer: turns run under its brief"),
        "{text}"
    );
    assert!(
        text.contains("fan-out: 2 completed, 0 unsettled of 2"),
        "{text}\nrows={rows_at_failure:?}"
    );
    assert!(
        text.contains("worker worker-w1-1 \u{2014} completed WORKER-w1-DONE"),
        "{text}"
    );
    assert!(
        text.contains("worker worker-w2-2 \u{2014} completed WORKER-w2-DONE"),
        "{text}"
    );
    assert!(
        text.contains("worker worker-w1-1 review: approved \u{2014} FINDING-NAMES-FILE"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "remembered #1: turns from now on carry it (stored in {facts_text})"
        )),
        "{text}"
    );
    assert!(text.contains(&format!("source: {facts_text}")), "{text}");
    assert!(
        text.contains(&format!(
            "forgot #1: PARENT-MEMORY-MARKER parent-only-project-fact \u{2014} tombstoned in {facts_text}"
        )),
        "{text}"
    );
    assert!(text.contains("no facts yet"), "{text}");

    let log = fs::read_to_string(&facts_path).expect("facts log reads");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(lines.len(), 2, "{log}");
    assert!(
        lines[0].contains("\"op\":\"add\"") && lines[0].contains("PARENT-MEMORY-MARKER"),
        "{log}"
    );
    assert!(lines[1].contains("\"op\":\"forget\""), "{log}");

    let requests = server.requests();
    let first_parent = requests
        .iter()
        .find(|body| {
            body.contains("PARENT-TRANSCRIPT-MARKER") && !body.contains("PARENT-SECOND-MARKER")
        })
        .expect("first parent request recorded");
    assert!(
        first_parent.contains("PROJECT-DOC-MARKER"),
        "{first_parent}"
    );
    assert!(
        !first_parent.contains("PARENT-MEMORY-MARKER"),
        "memory is stored after the first turn: {first_parent}"
    );
    let second_parent = requests
        .iter()
        .find(|body| body.contains("PARENT-SECOND-MARKER") && !body.contains("PARENT-THIRD-MARKER"))
        .expect("second parent request recorded");
    assert!(
        second_parent.contains("PARENT-MEMORY-MARKER"),
        "{second_parent}"
    );
    assert!(second_parent.contains("<memory>"), "{second_parent}");
    assert!(
        !second_parent.contains("PARENT-AGENT-BRIEF-MARKER"),
        "the reviewer is selected after the second turn: {second_parent}"
    );
    let third_parent = requests
        .iter()
        .find(|body| body.contains("PARENT-THIRD-MARKER"))
        .expect("third parent request recorded");
    assert!(
        third_parent.contains("PARENT-AGENT-BRIEF-MARKER"),
        "the selected agent briefs the third turn: {third_parent}"
    );
    assert!(
        third_parent.contains("PROJECT-DOC-MARKER"),
        "{third_parent}"
    );
    assert!(
        !third_parent.contains("PARENT-MEMORY-MARKER"),
        "a forgotten fact is not offered on later turns: {third_parent}"
    );

    let review_requests: Vec<&String> = requests
        .iter()
        .filter(|body| body.contains("Independently review this worker result"))
        .collect();
    assert_eq!(review_requests.len(), 1, "{requests:?}");
    let review = review_requests[0];
    assert!(review.contains("\"tools\":[]"), "{review}");
    assert!(!review.contains("\"name\":\"fs/read\""), "{review}");
    assert!(!review.contains("\"name\":\"bash/run\""), "{review}");
    assert_eq!(review.matches("\"role\":\"").count(), 2, "{review}");
    let system_at = review.find("\"role\":\"system\"").expect("system role");
    let user_at = review.find("\"role\":\"user\"").expect("user role");
    assert!(system_at < user_at, "{review}");
    for fragment in [
        "\\\"worker\\\":\\\"worker-w1-1\\\"",
        "\\\"task\\\":\\\"WRITE-NOTES w1\\\"",
        "\\\"output\\\":\\\"WORKER-w1-DONE\\\"",
        "\\\"summary\\\":\\\"WORKER-w1-DONE\\\"",
        "\\\"criteria\\\":\\\"check the finding names a file\\\"",
    ] {
        assert!(
            review.contains(fragment),
            "review evidence is missing {fragment}: {review}"
        );
    }
    for marker in [
        "PARENT-TRANSCRIPT-MARKER",
        "PARENT-MEMORY-MARKER",
        "PARENT-AGENT-BRIEF-MARKER",
        "PROJECT-DOC-MARKER",
    ] {
        assert!(
            !review.contains(marker),
            "the reviewer gets fresh evidence, not {marker}: {review}"
        );
    }

    let worker_bodies: Vec<&String> = requests
        .iter()
        .filter(|body| {
            !body.contains("Independently review this worker result")
                && (body.contains("WRITE-NOTES w1") || body.contains("WRITE-NOTES w2"))
        })
        .collect();
    assert_eq!(worker_bodies.len(), 4, "{worker_bodies:?}");
    for body in &worker_bodies {
        assert!(
            !body.contains("PARENT-TRANSCRIPT-MARKER"),
            "workers do not inherit the parent transcript: {body}"
        );
        assert!(
            !body.contains("PARENT-MEMORY-MARKER"),
            "workers do not inherit the parent's project memory: {body}"
        );
        assert!(
            !body.contains("PARENT-AGENT-BRIEF-MARKER"),
            "workers do not inherit the parent's selected agent: {body}"
        );
        assert!(
            body.contains("PROJECT-DOC-MARKER"),
            "workers read committed project docs from their checkout: {body}"
        );
        assert!(body.contains("\"name\":\"fs/read\""), "{body}");
        assert!(body.contains("\"name\":\"bash/run\""), "{body}");
    }
    for (marker, call_id) in [
        ("WRITE-NOTES w1", "call-write-w1"),
        ("WRITE-NOTES w2", "call-write-w2"),
    ] {
        let first = worker_bodies
            .iter()
            .find(|body| body.contains(marker) && !body.contains("\"role\":\"tool\""))
            .unwrap_or_else(|| panic!("{marker} initial request recorded"));
        assert!(first.contains("\"role\":\"user\""), "{first}");
        let follow_up = worker_bodies
            .iter()
            .find(|body| body.contains(marker) && body.contains("\"role\":\"tool\""))
            .unwrap_or_else(|| panic!("{marker} follow-up request recorded"));
        assert!(
            follow_up.contains(&format!("\"tool_call_id\":\"{call_id}\"")),
            "{follow_up}"
        );
    }

    let status = git(
        &repo,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    );
    assert!(
        status.trim().is_empty(),
        "the main worktree stays clean while workers run in their own trees: {status}"
    );
    let worktrees = repo.with_file_name(format!(
        "{}-worktrees",
        repo.file_name()
            .and_then(|name| name.to_str())
            .expect("repo name")
    ));
    let w1_tree = worktrees.join("worker-w1-1");
    let w2_tree = worktrees.join("worker-w2-2");
    assert_eq!(
        fs::read_to_string(w1_tree.join("notes-w1.md")).expect("w1 notes"),
        "written by w1\n"
    );
    assert!(
        !w1_tree.join("notes-w2.md").exists(),
        "worker w1 does not see worker w2's tree"
    );
    assert_eq!(
        fs::read_to_string(w2_tree.join("notes-w2.md")).expect("w2 notes"),
        "written by w2\n"
    );
    assert!(!w2_tree.join("notes-w1.md").exists());
    assert!(!repo.join("notes-w1.md").exists());
    assert!(!repo.join("notes-w2.md").exists());
    assert_eq!(
        git(&w1_tree, &["rev-parse", "--abbrev-ref", "HEAD"]).trim(),
        "wisp/worker-w1-1"
    );
    assert_eq!(
        git(&w1_tree, &["log", "-1", "--format=%s"]).trim(),
        "w1 notes"
    );
    assert_eq!(
        git(&w2_tree, &["log", "-1", "--format=%s"]).trim(),
        "w2 notes"
    );

    let rows = fanoutlib::read_workers(&root, &parent).expect("worker rows read");
    assert_eq!(rows.len(), 2, "{rows:?}");
    assert_eq!(rows[0].child_session, "worker-w1-1", "{rows:?}");
    assert_eq!(rows[0].depth, 1, "{rows:?}");
    assert_eq!(rows[0].state, WorkerState::Completed, "{rows:?}");
    assert_eq!(rows[0].summary, "WORKER-w1-DONE", "{rows:?}");
    assert_eq!(
        rows[0].review,
        Some(WorkerReview::Completed {
            approved: true,
            summary: "FINDING-NAMES-FILE".to_string(),
        }),
        "{rows:?}"
    );
    assert_eq!(rows[1].child_session, "worker-w2-2", "{rows:?}");
    assert_eq!(rows[1].state, WorkerState::Completed, "{rows:?}");
    assert_eq!(rows[1].summary, "WORKER-w2-DONE", "{rows:?}");
    assert_eq!(rows[1].review, None, "{rows:?}");

    let records =
        subagents::read_records(&root.join("handoffs"), &parent).expect("handoff records read");
    let mut spawned = 0;
    let mut completed = 0;
    let mut review_started = 0;
    let mut review_completed = 0;
    for record in &records {
        match record {
            HandoffRecord::Spawned { depth, .. } => {
                assert_eq!(*depth, 1);
                spawned += 1;
            }
            HandoffRecord::ChildCompleted { .. } => completed += 1,
            HandoffRecord::ReviewStarted { .. } => review_started += 1,
            HandoffRecord::ReviewCompleted { approved, .. } => {
                assert!(*approved);
                review_completed += 1;
            }
            HandoffRecord::Failed { stage, reason, .. } => {
                panic!("unexpected handoff failure {stage:?}: {reason}");
            }
            HandoffRecord::ChildStarted { .. } => {}
        }
    }
    assert_eq!(
        (spawned, completed, review_started, review_completed),
        (2, 2, 1, 1),
        "{records:?}"
    );
    let worker_id = SessionId::new("worker-w1-1").expect("worker id");
    let child_records = subagents::read_records(
        &root.join("handoffs").join("children").join("worker-w1-1"),
        &worker_id,
    )
    .expect("worker journal reads");
    assert!(
        child_records.iter().any(|record| matches!(
            record,
            HandoffRecord::ChildStarted {
                parent_session,
                depth,
                ..
            } if parent_session.as_str() == "chat" && *depth == 1
        )),
        "the worker journal carries its parent provenance and depth: {child_records:?}"
    );
    assert!(
        root.join("segments").is_dir(),
        "the parent session journal exists"
    );
    for name in ["worker-w1-1", "worker-w2-2"] {
        assert!(
            root.join("workers").join(name).join("segments").is_dir(),
            "worker {name} owns its own session root"
        );
    }

    let mut merge = fixture.command();
    merge.args([
        "worktree",
        "merge",
        "--project",
        repo.to_str().expect("utf-8 repo"),
        "--name",
        "worker-w1-1",
    ]);
    let merged = run_wisp_command(merge, PROCESS_TIMEOUT, "wisp worktree merge");
    assert_success("wisp worktree merge", &merged);
    assert!(
        stdout_text(&merged).contains("merged: wisp/worker-w1-1"),
        "{}",
        stdout_text(&merged)
    );
    assert_eq!(
        fs::read_to_string(repo.join("notes-w1.md")).expect("merged w1 notes"),
        "written by w1\n"
    );
    assert!(
        !repo.join("notes-w2.md").exists(),
        "merging w1 does not merge w2's tree"
    );
    let status = git(
        &repo,
        &["status", "--porcelain=v1", "--untracked-files=all"],
    );
    assert!(
        status.trim().is_empty(),
        "the main worktree is clean after the fast-forward merge: {status}"
    );
}

#[test]
fn worker_brief_carries_fresh_context_ahead_of_task_and_inherits_the_active_profile() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("worker-profile");
    fs::write(
        fixture.project.join("AGENTS.md"),
        "# Project notes\n\nPROJECT-DOC-MARKER: worker reads committed docs from its working directory.\n",
    )
    .expect("agents doc");
    let profile = fixture.temp.path().join("coding-lite.json");
    write_private(
        &profile,
        br#"{"profile":"coding-lite","base":"default","members":["core","fs","provider","skills"],"plugins":[]}"#,
    );
    let server = RouteServer::start(|body| {
        if body.contains("TASK-MARKER") {
            return Reply::Text(text_response("WORKER-BRIEF-REPLY"));
        }
        Reply::Text(text_response("UNROUTED-WORKER-REQUEST"))
    });
    let worker_root = fixture.temp.path().join("worker-w1-1");
    fs::create_dir_all(&worker_root).expect("worker root");
    let mut command = fixture.command();
    with_mock_provider(&mut command, server.base_url());
    command.env("WISP_PROFILE_FILE", &profile);
    command.args([
        "worker",
        "--session-root",
        worker_root.to_str().expect("utf-8 worker root"),
        "--session",
        "worker-w1-1",
    ]);
    command.stdin(Stdio::piped());
    let mut child = command.spawn().expect("worker starts");
    let mut stdin = child.stdin.take().expect("worker stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("worker stdout"));

    let (mut handshake, request) = HostHandshake::begin("h-1").expect("handshake builds");
    stdin
        .write_all(
            encode_frame(&request)
                .expect("handshake encodes")
                .as_bytes(),
        )
        .expect("handshake writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("handshake reply");
    handshake
        .accept(&decode_frame(line.as_bytes()).expect("handshake reply decodes"))
        .expect("the worker handshakes");

    let brief = Brief {
        context: b"FRESH-CONTEXT-MARKER: bounded facts handed to the worker.".to_vec(),
        task: b"TASK-MARKER: perform the bounded task.".to_vec(),
    };
    let call = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "call-1".to_string(),
            method: RUN_METHOD.to_string(),
            params: brief.encode(),
        },
    )
    .expect("call frame");
    stdin
        .write_all(encode_frame(&call).expect("call encodes").as_bytes())
        .expect("call writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("worker call reply");
    match decode_frame(line.as_bytes())
        .expect("call reply decodes")
        .payload
    {
        Payload::Result { outcome, .. } => {
            let reply = outcome.expect("the worker answered");
            assert_eq!(String::from_utf8_lossy(&reply), "WORKER-BRIEF-REPLY");
        }
        other => panic!("expected a result frame, got {other:?}"),
    }
    drop(stdin);
    let status = child.wait().expect("worker exits");
    let mut stderr = String::new();
    if let Some(mut pipe) = child.stderr.take() {
        let _ = pipe.read_to_string(&mut stderr);
    }
    assert!(
        status.success(),
        "the worker exits cleanly on stdin EOF: {status:?} stderr={stderr}"
    );

    let requests = server.requests();
    assert_eq!(requests.len(), 1, "{requests:?}");
    let body = &requests[0];
    let context_at = body
        .find("FRESH-CONTEXT-MARKER")
        .expect("the worker request carries the fresh context");
    let task_at = body
        .find("TASK-MARKER")
        .expect("the worker request carries the task");
    assert!(
        context_at < task_at,
        "the fresh context arrives ahead of the task: {body}"
    );
    assert!(
        body.contains("PROJECT-DOC-MARKER"),
        "the worker reads project docs from its working directory: {body}"
    );
    assert!(
        body.contains("\"name\":\"fs/read\""),
        "the active profile's fs member contributes tools: {body}"
    );
    assert!(
        !body.contains("bash/run"),
        "the active profile's excluded bash member contributes no tools: {body}"
    );
    assert!(
        !body.contains("PARENT-"),
        "workers never inherit the parent transcript: {body}"
    );
}

#[test]
fn cancelling_a_review_keeps_the_worker_result_and_journals_the_failed_review() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("review-cancel");
    let root = fixture.temp.path().join("sess");
    let mut seed_command = fixture.command();
    seed_command.args([
        "exec",
        "--session-root",
        root.to_str().expect("utf-8 root"),
        "--",
        "/fanout 1 summarise the change",
    ]);
    let seed = run_wisp_command(seed_command, PROCESS_TIMEOUT, "seed fanout");
    assert_success("seed fanout", &seed);
    assert!(
        stdout_text(&seed).contains("fan-out: 1 completed, 0 unsettled of 1"),
        "{}",
        stdout_text(&seed)
    );

    let server = RouteServer::start(|body| {
        if body.contains("Independently review this worker result") {
            return Reply::Stall;
        }
        Reply::Text(text_response("UNEXPECTED-REVIEW-CANCEL-REQUEST"))
    });
    let mut review_command = fixture.command();
    with_mock_provider(&mut review_command, server.base_url());
    review_command.args([
        "exec",
        "--session-root",
        root.to_str().expect("utf-8 root"),
        "--provider",
        "mock",
        "--model",
        "mock-model",
        "--",
        "/fanout review worker-w1-1 check the change",
    ]);
    let child = review_command.spawn().expect("review exec starts");
    let pid = child.id();
    let (sender, receiver): (_, Receiver<std::io::Result<Output>>) = mpsc::channel();
    let collector = thread::spawn(move || {
        let _ = sender.send(child.wait_with_output());
    });
    let seen = server.wait_for_request(Duration::from_secs(30), |body| {
        body.contains("Independently review this worker result")
    });
    assert_eq!(
        seen.iter()
            .filter(|body| body.contains("Independently review this worker result"))
            .count(),
        1,
        "{seen:?}"
    );
    let delivered = Command::new("sh")
        .args(["-c", &format!("kill -INT {pid}")])
        .status()
        .expect("kill -INT runs");
    assert!(
        delivered.success(),
        "SIGINT is delivered to the exec process"
    );
    let output = match receiver.recv_timeout(Duration::from_secs(30)) {
        Ok(result) => {
            let _ = collector.join();
            result.expect("collect review exec output")
        }
        Err(_) => {
            let _ = Command::new("sh")
                .args(["-c", &format!("kill -KILL {pid}")])
                .status();
            let _ = collector.join();
            panic!("review cancellation did not settle within 30s of SIGINT");
        }
    };
    let stdout = stdout_text(&output);
    let stderr = stderr_text(&output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "a cancelled review exits 1: stdout={stdout} stderr={stderr}"
    );
    assert!(
        stdout.trim().is_empty(),
        "a cancelled review prints no reply: {stdout}"
    );
    assert!(
        stderr.contains("fan-out review for worker-w1-1"),
        "the cancellation names the worker and the review: {stderr}"
    );
    assert!(
        stderr.contains("review cancelled"),
        "the cancellation names the cancel: {stderr}"
    );

    let parent = SessionId::new("chat").expect("parent id");
    let rows = fanoutlib::read_workers(&root, &parent).expect("worker rows read");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.child_session, "worker-w1-1", "{row:?}");
    assert_eq!(
        row.state,
        WorkerState::Completed,
        "a cancelled review keeps the completed worker result: {row:?}"
    );
    assert!(
        row.summary.contains("echo: summarise the change"),
        "the worker summary is kept: {row:?}"
    );
    match &row.review {
        Some(WorkerReview::Failed { reason }) => {
            assert!(reason.contains("review cancelled"), "{reason}");
        }
        other => panic!("expected a failed review row, got {other:?}"),
    }

    let records =
        subagents::read_records(&root.join("handoffs"), &parent).expect("handoff records read");
    let mut spawned = 0;
    let mut completed = 0;
    let mut review_started = 0;
    let mut review_completed = 0;
    let mut failures = 0;
    for record in &records {
        match record {
            HandoffRecord::Spawned { .. } => spawned += 1,
            HandoffRecord::ChildCompleted { .. } => completed += 1,
            HandoffRecord::ReviewStarted { .. } => review_started += 1,
            HandoffRecord::ReviewCompleted { .. } => review_completed += 1,
            HandoffRecord::Failed {
                child_session,
                stage,
                reason,
            } => {
                assert_eq!(child_session.as_str(), "worker-w1-1");
                assert_eq!(*stage, FailureStage::Review);
                assert!(reason.contains("review cancelled"), "{reason}");
                failures += 1;
            }
            HandoffRecord::ChildStarted { .. } => {}
        }
    }
    assert_eq!(
        (
            spawned,
            completed,
            review_started,
            review_completed,
            failures
        ),
        (1, 1, 1, 0, 1),
        "{records:?}"
    );
}

/// Declared subagent specialists and the delegation tool end to end: the
/// parent calls `tool/agent`, a supervised worker child opens its own
/// session under `--agent <specialist>`, and the parent journal carries
/// one spawn request and one completion terminal before the result
/// reaches the parent model.
#[test]
fn delegated_specialist_runs_in_its_own_session_and_returns_its_result() {
    let fixture = Fixture::new("delegation");
    write_private(
        &fixture.config,
        b"policy.destructive_ask = false\ntools.builtins = agent\n",
    );
    let agents = fixture.project.join(".wisp-chat").join("agents");
    fs::create_dir_all(&agents).expect("agents dir");
    fs::write(
        agents.join("researcher.md"),
        "# researcher\n> @specialist: {\"description\":\"Investigates ambiguous questions.\",\"tools\":[\"tool/search\"]}\n---\nSPECIALIST-CHILD-BRIEF-MARKER: investigate with citations.\n",
    )
    .expect("specialist writes");
    let server = RouteServer::start(|body| {
        if body.contains("SPECIALIST-CHILD-BRIEF-MARKER") {
            return Reply::Text(text_response("CHILD-RESULT-MARKER"));
        }
        if body.contains("DELEGATE-MARKER") && body.contains("\"role\":\"tool\"") {
            return Reply::Text(text_response("PARENT-AFTER-DELEGATION"));
        }
        if body.contains("DELEGATE-MARKER") {
            let arguments = format!(
                "{{\"agent\":\"researcher\",\"task\":{}}}",
                json_string("SPECIALIST-TASK-MARKER investigate the handoff journal")
            );
            return Reply::Text(tool_call_response("call-agent-1", "tool/agent", &arguments));
        }
        Reply::Text(text_response("UNROUTED-REQUEST"))
    });
    let root = fixture.temp.path().join("session");
    fs::create_dir_all(&root).expect("session root");
    let mut exec = fixture.command();
    with_mock_provider(&mut exec, server.base_url());
    exec.args([
        "exec",
        "--session-root",
        root.to_str().expect("utf-8 session root"),
        "--",
        "DELEGATE-MARKER ask the researcher",
    ]);
    let output = run_wisp_command(exec, PROCESS_TIMEOUT, "wisp exec delegation");
    let text = stdout_text(&output);
    let errors = stderr_text(&output);
    assert!(
        output.status.success(),
        "delegation exec failed: {text}\n{errors}"
    );
    assert!(text.contains("PARENT-AFTER-DELEGATION"), "{text}\n{errors}");
    let requests = server.requests();
    let child_request = requests
        .iter()
        .find(|body| body.contains("SPECIALIST-CHILD-BRIEF-MARKER"))
        .unwrap_or_else(|| panic!("the child session sent its own request: {requests:?}"));
    assert!(
        child_request.contains("SPECIALIST-TASK-MARKER"),
        "the child receives the delegated task"
    );
    assert!(
        !child_request.contains("DELEGATE-MARKER"),
        "the child never sees the parent transcript: {child_request}"
    );
    let journal = root.join("handoffs");
    let parent = SessionId::new("chat").expect("parent id");
    let records = subagents::read_records(&journal, &parent).expect("parent journal reads");
    assert!(
        records
            .iter()
            .any(|record| matches!(record, HandoffRecord::Spawned { .. })),
        "the spawn request is journaled before the child runs: {records:?}"
    );
    let completed: Vec<&HandoffRecord> = records
        .iter()
        .filter(|record| matches!(record, HandoffRecord::ChildCompleted { .. }))
        .collect();
    assert_eq!(completed.len(), 1, "exactly one terminal: {records:?}");
    match completed[0] {
        HandoffRecord::ChildCompleted { output, .. } => {
            assert!(
                String::from_utf8_lossy(output).contains("CHILD-RESULT-MARKER"),
                "the completion carries the child result"
            );
        }
        _ => unreachable!("filtered to ChildCompleted"),
    }
    assert!(
        root.join("workers").is_dir(),
        "the child ran in its own session root"
    );
}

/// A delegated child that cannot start is journaled as a failed terminal
/// and reported back to the parent as a failed tool call, never as a
/// silent success.
#[test]
fn a_delegated_child_that_fails_is_recorded_and_reported() {
    let fixture = Fixture::new("delegation-fail");
    write_private(
        &fixture.config,
        b"policy.destructive_ask = false\ntools.builtins = agent\n",
    );
    let agents = fixture.project.join(".wisp-chat").join("agents");
    fs::create_dir_all(&agents).expect("agents dir");
    fs::write(
        agents.join("researcher.md"),
        "# researcher\n> @specialist: {\"description\":\"Investigates.\"}\n---\nBe careful.\n",
    )
    .expect("specialist writes");
    let server = RouteServer::start(|body| {
        if body.contains("DELEGATE-FAIL-MARKER") && body.contains("\"role\":\"tool\"") {
            return Reply::Text(text_response("PARENT-AFTER-FAILURE"));
        }
        if body.contains("DELEGATE-FAIL-MARKER") {
            let arguments = format!(
                "{{\"agent\":\"researcher\",\"task\":{}}}",
                json_string("investigate despite the broken worker")
            );
            return Reply::Text(tool_call_response(
                "call-agent-fail",
                "tool/agent",
                &arguments,
            ));
        }
        Reply::Text(text_response("UNROUTED-REQUEST"))
    });
    let root = fixture.temp.path().join("session");
    fs::create_dir_all(&root).expect("session root");
    let missing_worker = fixture.temp.path().join("missing-worker");
    let mut exec = fixture.command();
    with_mock_provider(&mut exec, server.base_url());
    exec.env("WISP_WORKER_PROGRAM", &missing_worker);
    exec.args([
        "exec",
        "--session-root",
        root.to_str().expect("utf-8 session root"),
        "--",
        "DELEGATE-FAIL-MARKER ask the researcher",
    ]);
    let output = run_wisp_command(exec, PROCESS_TIMEOUT, "wisp exec delegation failure");
    assert!(
        !output.status.success(),
        "a failed delegated child fails the headless run: {}",
        stdout_text(&output)
    );
    assert!(
        stderr_text(&output).contains("tool execution failed or was refused"),
        "the headless failure names the failed tool call: {}",
        stderr_text(&output)
    );
    let requests = server.requests();
    assert!(
        requests.iter().any(|body| {
            body.contains("PARENT-AFTER-FAILURE")
                || (body.contains("delegated child") && body.contains("failed"))
        }),
        "the parent model saw the failed tool result: {requests:?}"
    );
    let journal = root.join("handoffs");
    let parent = SessionId::new("chat").expect("parent id");
    let records = subagents::read_records(&journal, &parent).expect("parent journal reads");
    assert!(
        records
            .iter()
            .any(|record| matches!(record, HandoffRecord::Failed { .. })),
        "the child failure is journaled as its terminal: {records:?}"
    );
    assert!(
        records
            .iter()
            .any(|record| matches!(record, HandoffRecord::Spawned { .. })),
        "the spawn request is still journaled: {records:?}"
    );
}
