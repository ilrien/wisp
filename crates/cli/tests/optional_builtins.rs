//! RD-38: optional built-in diagnostics/code navigation validated through
//! the shipped binary and the same coding workflow as the default loadout.

use corelib::inbox;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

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
            "wisp-optional-builtins-{tag}-{}-{attempt}",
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
    project_config: PathBuf,
    trust: PathBuf,
    credentials: PathBuf,
}

impl Fixture {
    fn new(tag: &str) -> Self {
        let temp = TempDir::new(tag);
        let project = temp.path().join("project");
        let home = temp.path().join("home");
        let config = temp.path().join("config");
        let project_config = temp.path().join("project-config");
        let trust = temp.path().join("trust");
        let credentials = temp.path().join("credentials.env");
        fs::create_dir_all(&project).expect("project dir");
        fs::create_dir_all(&home).expect("home dir");
        write_private(&config, b"# no optional built-ins\n");
        write_private(&project_config, b"# empty project config\n");
        write_private(&credentials, b"");
        fs::write(
            home.join("catalog-mock.json"),
            br#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
        )
        .expect("mock catalog");
        Self {
            temp,
            project,
            home,
            config,
            project_config,
            trust,
            credentials,
        }
    }

    fn set_user_config(&self, text: &str) {
        write_private(&self.config, text.as_bytes());
    }

    fn set_project_config(&self, text: &str) {
        write_private(&self.project_config, text.as_bytes());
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
            .env("WISP_PROJECT_CONFIG_FILE", &self.project_config)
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

    fn exec_command_with_provider(&self, root: &Path, prompt: &str, base_url: &str) -> Command {
        let mut command = self.command();
        command
            .args([
                "exec",
                "--session-root",
                root.to_str().expect("utf-8 session root"),
                "--provider",
                "mock",
                "--model",
                "mock-model",
                "--",
                prompt,
            ])
            .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
            .env("WISP_PROVIDER_MOCK_BASE_URL", base_url);
        command
    }

    fn exec_with_provider(&self, root: &Path, prompt: &str, base_url: &str) -> Output {
        let command = self.exec_command_with_provider(root, prompt, base_url);
        run_wisp_command(command, PROCESS_TIMEOUT, &format!("wisp exec {prompt}"))
    }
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
        let Ok(entries) = fs::read_dir(&next) else {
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
            match fs::metadata(&binary).and_then(|m| m.modified()) {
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

fn read_raw_http_request(stream: &mut TcpStream) -> std::io::Result<String> {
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
        if request.len() > 64 * 1024 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "request headers too large",
            ));
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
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
    request.truncate(header_end + content_length);
    Ok(String::from_utf8_lossy(&request).into_owned())
}

fn raw_http_response(status: &str, content_type: &str, body: &[u8]) -> Vec<u8> {
    let mut response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    )
    .into_bytes();
    response.extend_from_slice(body);
    response
}

type RawRoute = dyn Fn(&str) -> Vec<u8> + Send + Sync + 'static;

struct RawServer {
    address: SocketAddr,
    requests: Arc<Mutex<Vec<String>>>,
    connections: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl RawServer {
    fn start(route: impl Fn(&str) -> Vec<u8> + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind raw server");
        let address = listener.local_addr().expect("raw address");
        listener
            .set_nonblocking(true)
            .expect("nonblocking raw listener");
        let requests: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let connections = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let route: Arc<RawRoute> = Arc::new(route);
        let recorded = Arc::clone(&requests);
        let counted = Arc::clone(&connections);
        let halt = Arc::clone(&stop);
        let handle = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(180);
            while !halt.load(Ordering::SeqCst) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        counted.fetch_add(1, Ordering::SeqCst);
                        let route = Arc::clone(&route);
                        let recorded = Arc::clone(&recorded);
                        thread::spawn(move || {
                            if stream
                                .set_read_timeout(Some(Duration::from_secs(10)))
                                .is_err()
                                || stream
                                    .set_write_timeout(Some(Duration::from_secs(10)))
                                    .is_err()
                            {
                                return;
                            }
                            let Ok(request) = read_raw_http_request(&mut stream) else {
                                return;
                            };
                            recorded
                                .lock()
                                .expect("requests lock")
                                .push(request.clone());
                            let response = route(&request);
                            let _ = stream.write_all(&response);
                            let _ = stream.flush();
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
            address,
            requests,
            connections,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.address, path)
    }

    fn requests(&self) -> Vec<String> {
        self.requests.lock().expect("requests lock").clone()
    }

    fn connections(&self) -> usize {
        self.connections.load(Ordering::SeqCst)
    }
}

impl Drop for RawServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

type Router = dyn Fn(&str) -> String + Send + Sync + 'static;

struct MockServer {
    base_url: String,
    requests: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl MockServer {
    fn start(route: impl Fn(&str) -> String + Send + Sync + 'static) -> Self {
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
            let deadline = Instant::now() + Duration::from_secs(180);
            while !halt.load(Ordering::SeqCst) && Instant::now() < deadline {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let route = Arc::clone(&route);
                        let recorded = Arc::clone(&recorded);
                        thread::spawn(move || {
                            serve_request(stream, &*route, &recorded);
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
}

impl Drop for MockServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn serve_request(mut stream: TcpStream, route: &Router, recorded: &Mutex<Vec<String>>) {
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
    let sse = route(&body);
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        sse.len(),
        sse
    );
    let _ = stream.write_all(response.as_bytes());
    let _ = stream.flush();
}

fn tool_rounds(body: &str) -> usize {
    body.matches("\"role\":\"tool\"").count()
}

fn wait_for_ui_request(root: &Path, method: &str, timeout: Duration) -> inbox::InboxMessage {
    let outbox = root.join(inbox::UI_FILE);
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok((requests, _)) = inbox::read_ui_from(&outbox, 0) {
            if let Some(request) = requests
                .iter()
                .find(|request| request.text.starts_with(&format!("{method}\n")))
            {
                return request.clone();
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for a {method} request in {}",
            outbox.display()
        );
        thread::sleep(Duration::from_millis(20));
    }
}

fn write_real_project(project: &Path) {
    fs::create_dir_all(project.join("src")).expect("src dir");
    fs::write(
        project.join("Cargo.toml"),
        "[package]\nname = \"nav-demo\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
    )
    .expect("Cargo.toml");
    fs::write(
        project.join("src/lib.rs"),
        "pub struct Greeting {\n    pub name: String,\n}\n\npub fn greet(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n",
    )
    .expect("lib.rs");
    fs::write(
        project.join("src/main.rs"),
        "fn main() {\n    let text = greet(\"wisp\");\n    println!(\"{text}\");\n}\n",
    )
    .expect("main.rs");
    fs::write(
        project.join("src/broken.rs"),
        "pub fn broken() {\n    let value = 1;\n",
    )
    .expect("broken.rs");
    fs::write(
        project.join("config.json"),
        "{\"name\":\"nav-demo\",\"threshold\":1.5}\n",
    )
    .expect("config.json");
    fs::write(project.join(".env"), "SECRET_TOKEN=TOP-SECRET-MARKER\n").expect(".env");
    fs::create_dir_all(project.join("target")).expect("target");
    fs::write(
        project.join("target/generated.rs"),
        "pub fn generated_only() {}\n",
    )
    .expect("target file");
    fs::write(project.join(".gitignore"), ".wisp-chat/\ntarget/\n.env\n").expect(".gitignore");
    git(project, &["init", "--quiet"]);
    git(project, &["config", "user.name", "Wisp Test"]);
    git(
        project,
        &["config", "user.email", "wisp-test@example.invalid"],
    );
    git(project, &["add", "."]);
    git(project, &["commit", "--quiet", "-m", "initial commit"]);
}

#[test]
fn optional_diagnostics_runs_through_the_coding_workflow_with_bounded_context_cost() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("workflow");
    write_real_project(&fixture.project);
    fs::write(
        fixture.temp.path().join("outside.rs"),
        "pub fn outside_secret() {}\n",
    )
    .expect("outside file");
    fixture.set_user_config("tools.builtins = diagnostics\n");

    let server = MockServer::start(|body| {
        if !body.contains("DIAG-FLOW") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("diag-1", "tool/diagnostics", r#"{"action":"status"}"#),
            1 => tool_call_response(
                "diag-2",
                "tool/diagnostics",
                r#"{"action":"outline","path":"src/lib.rs"}"#,
            ),
            2 => tool_call_response(
                "diag-3",
                "tool/diagnostics",
                r#"{"action":"find","query":"greet"}"#,
            ),
            3 => tool_call_response("diag-4", "tool/diagnostics", r#"{"action":"check"}"#),
            4 => text_response("DIAGNOSTICS-FLOW-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-flow");
    let output = fixture.exec_with_provider(&root, "DIAG-FLOW", server.base_url());
    assert_success("diagnostics workflow", &output);
    assert!(
        stdout_text(&output).contains("DIAGNOSTICS-FLOW-DONE"),
        "{}",
        stdout_text(&output)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 5, "{requests:?}");
    let first = &requests[0];
    assert!(
        first.contains("\"name\":\"tool/diagnostics\""),
        "optional tool schema is offered when enabled: {first}"
    );
    assert!(
        first.contains("\"name\":\"fs/read\""),
        "the coding loadout still offers its own tools: {first}"
    );
    assert!(
        requests[1].contains("index: files=4 "),
        "initialization reports the bounded index: {}",
        requests[1]
    );
    assert!(
        requests[1].contains("ambient user authority"),
        "status states local authority honestly: {}",
        requests[1]
    );
    assert!(
        requests[2].contains("src/lib.rs:5: fn greet"),
        "outline navigates the real project: {}",
        requests[2]
    );
    assert!(
        requests[3].contains("def src/lib.rs:5: fn greet")
            && requests[3].contains("ref src/main.rs:2:"),
        "find returns definitions before references: {}",
        requests[3]
    );
    assert!(
        !requests[4].contains("outside_secret"),
        "the seeded project scan never reads outside the project: {}",
        requests[4]
    );

    // A path escape is refused before reading outside the project; the
    // failed call makes headless exec report the refusal.
    let escape_server = MockServer::start(|body| {
        if !body.contains("DIAG-ESCAPE") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "escape-1",
                "tool/diagnostics",
                r#"{"action":"outline","path":"../outside.rs"}"#,
            ),
            1 => text_response("ESCAPE-REPORTED"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let escape_root = fixture.temp.path().join("sess-escape");
    let escape_output =
        fixture.exec_with_provider(&escape_root, "DIAG-ESCAPE", escape_server.base_url());
    assert!(
        !escape_output.status.success(),
        "a refused path-escape call fails the headless run: {}",
        stdout_text(&escape_output)
    );
    assert!(
        stderr_text(&escape_output).contains("tool execution failed or was refused"),
        "the headless failure names the refused tool call: {}",
        stderr_text(&escape_output)
    );
    let escape_requests = escape_server.requests();
    assert_eq!(escape_requests.len(), 2, "{escape_requests:?}");
    assert!(
        escape_requests[1].contains("escapes project root")
            && !escape_requests[1].contains("outside_secret"),
        "path escape is refused before reading outside the project: {}",
        escape_requests[1]
    );

    // Context cost: the same prompt and project with the optional built-in
    // disabled differs only by the optional schema entry.
    fixture.set_user_config("# optional built-in disabled\n");
    let baseline = MockServer::start(|body| {
        if body.contains("DIAG-FLOW") {
            text_response("BASELINE-OK")
        } else {
            text_response("UNRELATED")
        }
    });
    let baseline_root = fixture.temp.path().join("sess-baseline");
    let baseline_output =
        fixture.exec_with_provider(&baseline_root, "DIAG-FLOW", baseline.base_url());
    assert_success("disabled baseline", &baseline_output);
    assert!(stdout_text(&baseline_output).contains("BASELINE-OK"));
    let baseline_requests = baseline.requests();
    assert_eq!(baseline_requests.len(), 1, "{baseline_requests:?}");
    let baseline_first = &baseline_requests[0];
    assert!(
        !baseline_first.contains("\"name\":\"tool/diagnostics\""),
        "disabled optional built-in costs zero schema bytes: {baseline_first}"
    );
    assert!(
        baseline_first.contains("\"name\":\"tool/shell\""),
        "default tools still offered when disabled: {baseline_first}"
    );
    let delta = first.len().saturating_sub(baseline_first.len());
    assert!(
        delta > 100 && delta < 640,
        "optional diagnostics schema adds {delta} bytes per request (bounded)"
    );
}

#[test]
fn optional_diagnostics_restart_rebuilds_from_the_project_and_reflects_edits() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("restart");
    write_real_project(&fixture.project);
    fixture.set_user_config("tools.builtins = diagnostics\n");

    let first_server = MockServer::start(|body| {
        if !body.contains("DIAG-FIRST") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "first-1",
                "tool/diagnostics",
                r#"{"action":"outline","path":"src/lib.rs"}"#,
            ),
            1 => tool_call_response("first-2", "tool/diagnostics", r#"{"action":"check"}"#),
            2 => text_response("FIRST-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let first_root = fixture.temp.path().join("sess-first");
    let first_output =
        fixture.exec_with_provider(&first_root, "DIAG-FIRST", first_server.base_url());
    assert_success("first diagnostics process", &first_output);
    let first_requests = first_server.requests();
    assert!(first_requests[1].contains("src/lib.rs:5: fn greet"));
    assert!(first_requests[2].contains("src/broken.rs:1:17: unclosed '{'"));

    fs::write(
        fixture.project.join("src/lib.rs"),
        "pub struct Greeting {\n    pub name: String,\n}\n\npub fn welcome(name: &str) -> String {\n    format!(\"hello {name}\")\n}\n",
    )
    .expect("edited lib.rs");
    fs::write(
        fixture.project.join("src/broken.rs"),
        "pub fn broken() {\n    let value = 1;\n}\n",
    )
    .expect("fixed broken.rs");

    let second_server = MockServer::start(|body| {
        if !body.contains("DIAG-RESTART") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "restart-1",
                "tool/diagnostics",
                r#"{"action":"outline","path":"src/lib.rs"}"#,
            ),
            1 => tool_call_response("restart-2", "tool/diagnostics", r#"{"action":"check"}"#),
            2 => text_response("RESTART-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let second_root = fixture.temp.path().join("sess-restart");
    let second_output =
        fixture.exec_with_provider(&second_root, "DIAG-RESTART", second_server.base_url());
    assert_success("restarted diagnostics process", &second_output);
    let second_requests = second_server.requests();
    assert!(
        second_requests[1].contains("src/lib.rs:5: fn welcome"),
        "restart rebuilds from disk and sees the edited symbol: {}",
        second_requests[1]
    );
    assert!(
        !second_requests[1].contains("fn greet"),
        "no stale symbol survives restart: {}",
        second_requests[1]
    );
    assert!(
        second_requests[2].contains("check: no findings in 4 indexed file(s)"),
        "restart reflects the fixed project: {}",
        second_requests[2]
    );
}

#[test]
fn optional_diagnostics_obeys_user_layer_deny_ask_and_fallback() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("authority");
    write_real_project(&fixture.project);

    // Project config cannot enable the optional built-in.
    fixture.set_user_config("# user enables nothing\n");
    fixture.set_project_config("tools.builtins = diagnostics\n");
    let project_server = MockServer::start(|body| {
        if body.contains("PROJECT-ATTEMPT") {
            text_response("PROJECT-NOT-ENABLED")
        } else {
            text_response("UNRELATED")
        }
    });
    let project_root = fixture.temp.path().join("sess-project-config");
    let project_output =
        fixture.exec_with_provider(&project_root, "PROJECT-ATTEMPT", project_server.base_url());
    assert_success("project config attempt", &project_output);
    let project_requests = project_server.requests();
    assert_eq!(project_requests.len(), 1);
    assert!(
        !project_requests[0].contains("\"name\":\"tool/diagnostics\""),
        "project tools.builtins is ignored: {}",
        project_requests[0]
    );
    fixture.set_project_config("# empty project config\n");

    // A hard denial hides the optional tool from offered schemas.
    fixture.set_user_config("tools.builtins = diagnostics\npolicy.deny_tools = tool/diagnostics\n");
    let deny_server = MockServer::start(|body| {
        if body.contains("DIAG-DENIED") {
            text_response("DENIED-SCHEMA-ABSENT")
        } else {
            text_response("UNRELATED")
        }
    });
    let deny_root = fixture.temp.path().join("sess-deny");
    let deny_output = fixture.exec_with_provider(&deny_root, "DIAG-DENIED", deny_server.base_url());
    assert_success("denied optional tool", &deny_output);
    let deny_requests = deny_server.requests();
    assert!(
        !deny_requests[0].contains("\"name\":\"tool/diagnostics\""),
        "policy.deny_tools withholds the optional tool: {}",
        deny_requests[0]
    );

    // Ask policy stages the optional tool call for approval and fails
    // headless instead of running it.
    fixture.set_user_config("tools.builtins = diagnostics\n");
    let ask_root = fixture.temp.path().join("sess-ask");
    fs::create_dir_all(&ask_root).expect("ask root");
    corelib::session_state::save(
        &ask_root,
        &corelib::session_state::SessionState {
            approval_default: "ask".to_string(),
            ..Default::default()
        },
    )
    .expect("seed ask policy");
    let ask_server = MockServer::start(|body| {
        if body.contains("DIAG-ASK") && tool_rounds(body) == 0 {
            tool_call_response("ask-1", "tool/diagnostics", r#"{"action":"status"}"#)
        } else {
            text_response("ASK-NOT-RUN")
        }
    });
    let ask_output = fixture.exec_with_provider(&ask_root, "DIAG-ASK", ask_server.base_url());
    assert!(
        !ask_output.status.success(),
        "ask policy refuses headless optional tool dispatch: {}",
        stdout_text(&ask_output)
    );
    assert!(
        stderr_text(&ask_output).contains("approval required"),
        "headless ask names the missing approval: {}",
        stderr_text(&ask_output)
    );

    // Unsupported project: the optional tool returns a bounded fallback
    // message and the session still completes.
    let fallback_fixture = Fixture::new("fallback");
    fs::write(fallback_fixture.project.join("notes.txt"), "plain notes\n").expect("notes");
    fallback_fixture.set_user_config("tools.builtins = diagnostics\n");
    let fallback_server = MockServer::start(|body| {
        if !body.contains("DIAG-FALLBACK") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("fallback-1", "tool/diagnostics", r#"{"action":"check"}"#),
            1 => text_response("FALLBACK-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let fallback_root = fallback_fixture.temp.path().join("sess-fallback");
    let fallback_output = fallback_fixture.exec_with_provider(
        &fallback_root,
        "DIAG-FALLBACK",
        fallback_server.base_url(),
    );
    assert_success("fallback project", &fallback_output);
    assert!(stdout_text(&fallback_output).contains("FALLBACK-DONE"));
    let fallback_requests = fallback_server.requests();
    assert!(
        fallback_requests[1].contains("check: unavailable: no supported source files")
            && fallback_requests[1].contains("fallback"),
        "unsupported project degrades to an explicit fallback result: {}",
        fallback_requests[1]
    );

    // An invalid optional setting disables the capability with a notice
    // instead of bricking the session.
    fixture.set_user_config("tools.builtins = not-a-builtin\n");
    let invalid_server = MockServer::start(|body| {
        if body.contains("DIAG-INVALID") {
            text_response("INVALID-SETTING-DEGRADED")
        } else {
            text_response("UNRELATED")
        }
    });
    let invalid_root = fixture.temp.path().join("sess-invalid");
    let invalid_output =
        fixture.exec_with_provider(&invalid_root, "DIAG-INVALID", invalid_server.base_url());
    assert_success("invalid optional setting", &invalid_output);
    assert!(stdout_text(&invalid_output).contains("INVALID-SETTING-DEGRADED"));
    let invalid_requests = invalid_server.requests();
    assert_eq!(invalid_requests.len(), 1);
    assert!(
        !invalid_requests[0].contains("\"name\":\"tool/diagnostics\""),
        "invalid optional setting falls back to disabled: {}",
        invalid_requests[0]
    );
}

#[test]
fn optional_ask_question_is_opt_in_and_returns_unavailable_headless() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("askq-headless");

    // The tool is offered only when the user layer enables it.
    fixture.set_user_config("tools.builtins = ask_question\n");
    let server = MockServer::start(|body| {
        if !body.contains("ASKQ-HEADLESS") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "askq-1",
                "tool/ask_question",
                r#"{"question":"Which branch?","options":[{"label":"main","description":"ship it"},{"label":"feature","description":"try it"}]}"#,
            ),
            1 => text_response("ASKQ-HEADLESS-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-askq-headless");
    let output = fixture.exec_with_provider(&root, "ASKQ-HEADLESS", server.base_url());
    assert_success("ask_question headless", &output);
    assert!(stdout_text(&output).contains("ASKQ-HEADLESS-DONE"));
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].contains("\"name\":\"tool/ask_question\""),
        "the enabled built-in is offered: {}",
        requests[0]
    );
    assert!(
        requests[1].contains("unavailable"),
        "a headless surface returns the unavailable result: {}",
        requests[1]
    );

    // Project config cannot enable the optional built-in.
    fixture.set_user_config("# user enables nothing\n");
    fixture.set_project_config("tools.builtins = ask_question\n");
    let project_server = MockServer::start(|body| {
        if body.contains("ASKQ-PROJECT") {
            text_response("ASKQ-PROJECT-DONE")
        } else {
            text_response("UNRELATED")
        }
    });
    let project_root = fixture.temp.path().join("sess-askq-project");
    let project_output =
        fixture.exec_with_provider(&project_root, "ASKQ-PROJECT", project_server.base_url());
    assert_success("project ask_question suggestion", &project_output);
    let project_requests = project_server.requests();
    assert_eq!(project_requests.len(), 1);
    assert!(
        !project_requests[0].contains("\"name\":\"tool/ask_question\""),
        "project tools.builtins is ignored: {}",
        project_requests[0]
    );
    fixture.set_project_config("# empty project config\n");

    // Exact hard denial withholds the offered tool.
    fixture
        .set_user_config("tools.builtins = ask_question\npolicy.deny_tools = tool/ask_question\n");
    let deny_server = MockServer::start(|body| {
        if body.contains("ASKQ-DENY") {
            text_response("ASKQ-DENY-DONE")
        } else {
            text_response("UNRELATED")
        }
    });
    let deny_root = fixture.temp.path().join("sess-askq-deny");
    let deny_output = fixture.exec_with_provider(&deny_root, "ASKQ-DENY", deny_server.base_url());
    assert_success("denied ask_question", &deny_output);
    let deny_requests = deny_server.requests();
    assert_eq!(deny_requests.len(), 1);
    assert!(
        !deny_requests[0].contains("\"name\":\"tool/ask_question\""),
        "policy.deny_tools withholds ask_question: {}",
        deny_requests[0]
    );
}

#[test]
fn optional_ask_question_wait_path_and_configured_shapes_answer_through_the_binary() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("askq-wait");

    // Headless exec with the web/channel answer wait parks the question
    // on ui.outbox; `wisp answer --text` settles it and the model reads
    // the normalized option label.
    fixture.set_user_config("tools.builtins = ask_question\n");
    let ask_server = MockServer::start(|body| {
        if !body.contains("ASKQ-WAIT") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "askq-wait-1",
                "tool/ask_question",
                r#"{"question":"Which branch?","options":[{"label":"main","description":"ship it"},{"label":"feature","description":"try it"}]}"#,
            ),
            1 => text_response("ASKQ-WAIT-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let wait_root = fixture.temp.path().join("sess-askq-wait");
    let child = fixture
        .exec_command_with_provider(&wait_root, "ASKQ-WAIT", ask_server.base_url())
        .env("WISP_WEB_UI_APPROVAL", "1")
        .env("WISP_UI_ANSWER_WAIT_SECS", "20")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn ask_question wait");
    let request = wait_for_ui_request(&wait_root, "question", Duration::from_secs(15));
    assert!(
        request.text.contains("- feature — try it"),
        "the question body carries the choices: {}",
        request.text
    );
    let answer = fixture
        .command()
        .args([
            "answer",
            "--dir",
            wait_root.to_str().expect("root"),
            "--session",
            &request.session,
            "--text",
            "2",
            &request.token,
        ])
        .output()
        .expect("wisp answer --text runs");
    assert_success("wisp answer --text", &answer);
    let output = collect_output(child, Duration::from_secs(30), "ask_question wait exec");
    assert_success("ask_question wait exec", &output);
    assert!(stdout_text(&output).contains("ASKQ-WAIT-DONE"));
    let requests = ask_server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].contains("answered") && requests[1].contains("feature"),
        "the option number normalizes to its label for the model: {}",
        requests[1]
    );

    // A configured approval shape parks a tool call in headless exec and
    // is answered through the same outbox/answer file when the wait is on.
    fixture.set_user_config("policy.approval.tool/shell = always\n");
    let shape_server = MockServer::start(|body| {
        if !body.contains("SHAPE-ALWAYS") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("shape-1", "tool/shell", r#"{"command":"printf SHAPE-RAN"}"#),
            _ => text_response("SHAPE-DONE"),
        }
    });
    let headless_root = fixture.temp.path().join("sess-shape-headless");
    let headless =
        fixture.exec_with_provider(&headless_root, "SHAPE-ALWAYS", shape_server.base_url());
    assert!(
        !headless.status.success(),
        "an always shape refuses a headless call without a wait: {}",
        stdout_text(&headless)
    );
    assert!(
        stderr_text(&headless).contains("approval required"),
        "the refusal names the missing approval: {}",
        stderr_text(&headless)
    );
    let wait_shape_root = fixture.temp.path().join("sess-shape-wait");
    let shape_child = fixture
        .exec_command_with_provider(&wait_shape_root, "SHAPE-ALWAYS", shape_server.base_url())
        .env("WISP_WEB_UI_APPROVAL", "1")
        .env("WISP_UI_ANSWER_WAIT_SECS", "20")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn shape wait");
    let shape_request = wait_for_ui_request(&wait_shape_root, "confirm", Duration::from_secs(15));
    let shape_answer = fixture
        .command()
        .args([
            "answer",
            "--dir",
            wait_shape_root.to_str().expect("root"),
            "--session",
            &shape_request.session,
            &shape_request.token,
            "y",
        ])
        .output()
        .expect("wisp answer y runs");
    assert_success("wisp answer y", &shape_answer);
    let shape_output = collect_output(shape_child, Duration::from_secs(30), "shape wait exec");
    assert_success("shape wait exec", &shape_output);
    assert!(stdout_text(&shape_output).contains("SHAPE-DONE"));
    let shape_requests = shape_server.requests();
    assert_eq!(shape_requests.len(), 3, "{shape_requests:?}");
    assert!(
        shape_requests[2].contains("SHAPE-RAN"),
        "the approved tool call ran and its output reached the model: {}",
        shape_requests[2]
    );
}

#[test]
fn optional_web_tools_are_opt_in_and_user_layer_only() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("web-optin");
    write_real_project(&fixture.project);

    fn run_schema_probe(fixture: &Fixture, tag: &str, prompt: &str) -> (Output, Vec<String>) {
        let marker = prompt.to_string();
        let server = MockServer::start(move |body| {
            if body.contains(&marker) {
                text_response("WEB-OPT-IN-OK")
            } else {
                text_response("UNRELATED")
            }
        });
        let root = fixture.temp.path().join(format!("sess-{tag}"));
        let output = fixture.exec_with_provider(&root, prompt, server.base_url());
        (output, server.requests())
    }

    fixture.set_user_config("# no optional builtins\n");
    let (output, requests) = run_schema_probe(&fixture, "default", "WEB-DEFAULT-PROBE");
    assert_success("web tools default off", &output);
    assert!(stdout_text(&output).contains("WEB-OPT-IN-OK"));
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        !requests[0].contains("\"name\":\"tool/web_fetch\"")
            && !requests[0].contains("\"name\":\"tool/web_search\""),
        "web tools are absent unless opted in: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"name\":\"fs/read\""),
        "the default coding tools are unchanged: {}",
        requests[0]
    );

    fixture.set_project_config("tools.builtins = web_fetch,web_search\n");
    let (output, requests) = run_schema_probe(&fixture, "project", "WEB-PROJECT-PROBE");
    assert_success("project web tools attempt", &output);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        !requests[0].contains("\"name\":\"tool/web_fetch\"")
            && !requests[0].contains("\"name\":\"tool/web_search\""),
        "project config cannot enable web tools: {}",
        requests[0]
    );

    fixture.set_project_config("# empty project config\n");
    fixture.set_user_config("tools.builtins = web_fetch,web_search\n");
    let (output, requests) = run_schema_probe(&fixture, "enabled", "WEB-ENABLED-PROBE");
    assert_success("user-enabled web tools", &output);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        requests[0].contains("\"name\":\"tool/web_fetch\""),
        "web_fetch schema offered when enabled: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"name\":\"tool/web_search\""),
        "web_search schema offered when enabled: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"name\":\"fs/read\""),
        "the coding loadout still offers its own tools: {}",
        requests[0]
    );

    fixture.set_user_config(
        "tools.builtins = web_fetch,web_search\npolicy.deny_tools = tool/web_fetch\n",
    );
    let (output, requests) = run_schema_probe(&fixture, "deny", "WEB-DENY-PROBE");
    assert_success("denied web tool schema probe", &output);
    assert_eq!(requests.len(), 1, "{requests:?}");
    assert!(
        !requests[0].contains("\"name\":\"tool/web_fetch\""),
        "policy.deny_tools withholds web_fetch: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("\"name\":\"tool/web_search\""),
        "policy.deny_tools is tool-scoped and leaves web_search: {}",
        requests[0]
    );
}

#[test]
fn optional_web_fetch_guards_targets_and_honours_policy_gates() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("web-fetch");
    write_real_project(&fixture.project);
    fixture.set_user_config("tools.builtins = web_fetch\n");

    let target =
        RawServer::start(|_| raw_http_response("200 OK", "text/plain", b"WEB-FETCH-SECRET"));
    let private_url = target.url("/secret");
    let private_args = format!(r#"{{"url":"{private_url}"}}"#);
    let server = MockServer::start(move |body| {
        if !body.contains("WEB-FETCH-PRIVATE") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("fetch-private", "tool/web_fetch", &private_args),
            1 => text_response("PRIVATE-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-private");
    let output = fixture.exec_with_provider(&root, "WEB-FETCH-PRIVATE", server.base_url());
    assert!(
        !output.status.success(),
        "a refused web_fetch call fails the headless run: {}",
        stdout_text(&output)
    );
    assert!(
        stderr_text(&output).contains("tool execution failed or was refused"),
        "the headless failure names the refused tool call: {}",
        stderr_text(&output)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].contains("web_fetch refuses non-public address 127.0.0.1"),
        "loopback is refused by the SSRF guard: {}",
        requests[1]
    );
    assert!(
        !requests[1].contains("WEB-FETCH-SECRET"),
        "the private target is never read: {}",
        requests[1]
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        target.connections(),
        0,
        "a refused address opens no socket to the target"
    );

    let scheme_server = MockServer::start(|body| {
        if !body.contains("WEB-FETCH-SCHEME") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "fetch-scheme",
                "tool/web_fetch",
                r#"{"url":"file:///etc/passwd"}"#,
            ),
            1 => text_response("SCHEME-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let scheme_root = fixture.temp.path().join("sess-scheme");
    let scheme_output =
        fixture.exec_with_provider(&scheme_root, "WEB-FETCH-SCHEME", scheme_server.base_url());
    assert!(!scheme_output.status.success());
    let scheme_requests = scheme_server.requests();
    assert_eq!(scheme_requests.len(), 2, "{scheme_requests:?}");
    assert!(
        scheme_requests[1].contains("url scheme must be http:// or https://"),
        "only http and https URLs are accepted: {}",
        scheme_requests[1]
    );

    fixture
        .set_user_config("tools.builtins = web_fetch\npolicy.approval.tool/web_fetch = always\n");
    let approval_args = format!(r#"{{"url":"{private_url}"}}"#);
    let approval_server = MockServer::start(move |body| {
        if !body.contains("WEB-FETCH-APPROVAL") {
            return text_response("UNRELATED");
        }
        tool_call_response("fetch-approval", "tool/web_fetch", &approval_args)
    });
    let approval_root = fixture.temp.path().join("sess-approval");
    let approval_output = fixture.exec_with_provider(
        &approval_root,
        "WEB-FETCH-APPROVAL",
        approval_server.base_url(),
    );
    assert!(
        !approval_output.status.success(),
        "always-ask approval refuses headless web_fetch dispatch: {}",
        stdout_text(&approval_output)
    );
    assert!(
        stderr_text(&approval_output).contains("approval required"),
        "the headless refusal names the missing approval: {}",
        stderr_text(&approval_output)
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        target.connections(),
        0,
        "an approval refusal runs nothing and opens no socket"
    );

    fixture.set_user_config("tools.builtins = web_fetch\nweb.url_policy = seen-only\n");
    let seen_target =
        RawServer::start(|_| raw_http_response("200 OK", "text/plain", b"SEEN-SECRET"));
    let seen_url = seen_target.url("/seen");
    let unseen_args = format!(r#"{{"url":"{seen_url}"}}"#);
    let unseen_server = MockServer::start(move |body| {
        if !body.contains("WEB-FETCH-UNSEEN") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("fetch-unseen", "tool/web_fetch", &unseen_args),
            1 => text_response("UNSEEN-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let unseen_root = fixture.temp.path().join("sess-unseen");
    let unseen_output =
        fixture.exec_with_provider(&unseen_root, "WEB-FETCH-UNSEEN", unseen_server.base_url());
    assert!(!unseen_output.status.success());
    let unseen_requests = unseen_server.requests();
    assert_eq!(unseen_requests.len(), 2, "{unseen_requests:?}");
    assert!(
        unseen_requests[1].contains("seen-URL set (web.url_policy = seen-only)"),
        "an unseen URL is refused under seen-only: {}",
        unseen_requests[1]
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        seen_target.connections(),
        0,
        "the seen-only refusal opens no socket"
    );

    let seen_args = format!(r#"{{"url":"{seen_url}"}}"#);
    let seen_server = MockServer::start(move |body| {
        if !body.contains("WEB-FETCH-SEEN") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("fetch-seen", "tool/web_fetch", &seen_args),
            1 => text_response("SEEN-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let seen_root = fixture.temp.path().join("sess-seen");
    let seen_prompt = format!("WEB-FETCH-SEEN {seen_url}");
    let seen_output = fixture.exec_with_provider(&seen_root, &seen_prompt, seen_server.base_url());
    assert!(!seen_output.status.success());
    let seen_requests = seen_server.requests();
    assert_eq!(seen_requests.len(), 2, "{seen_requests:?}");
    assert!(
        seen_requests[1].contains("non-public address 127.0.0.1")
            && !seen_requests[1].contains("seen-URL set"),
        "a user-mentioned URL passes the seen gate and then hits the SSRF guard: {}",
        seen_requests[1]
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        seen_target.connections(),
        0,
        "the SSRF refusal after the seen gate still opens no socket"
    );
}

#[test]
fn optional_web_search_refuses_without_endpoint_or_credential() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("web-search-refuse");
    write_real_project(&fixture.project);
    fixture.set_user_config("tools.builtins = web_search\n");

    let no_provider_server = MockServer::start(|body| {
        if !body.contains("WEB-SEARCH-NO-PROVIDER") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("search-none", "tool/web_search", r#"{"query":"wisp"}"#),
            1 => text_response("NO-PROVIDER-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-no-provider");
    let output = fixture.exec_with_provider(
        &root,
        "WEB-SEARCH-NO-PROVIDER",
        no_provider_server.base_url(),
    );
    assert!(
        !output.status.success(),
        "a search with no configured provider fails the headless run: {}",
        stdout_text(&output)
    );
    let requests = no_provider_server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[1].contains(
            "web_search has no configured provider: set web.search_endpoint in the user config"
        ),
        "the missing endpoint is named: {}",
        requests[1]
    );

    let endpoint =
        RawServer::start(|_| raw_http_response("200 OK", "application/json", b"{\"results\":[]}"));
    let search_url = endpoint.url("/search");
    fixture.set_user_config(&format!(
        "tools.builtins = web_search\nweb.search_endpoint = {search_url}\nweb.search_api_key_env = WISP_TEST_MISSING_SEARCH_KEY\n"
    ));
    let missing_key_server = MockServer::start(|body| {
        if !body.contains("WEB-SEARCH-MISSING-KEY") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("search-missing", "tool/web_search", r#"{"query":"wisp"}"#),
            1 => text_response("MISSING-KEY-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let missing_root = fixture.temp.path().join("sess-missing-key");
    let missing_output = fixture.exec_with_provider(
        &missing_root,
        "WEB-SEARCH-MISSING-KEY",
        missing_key_server.base_url(),
    );
    assert!(!missing_output.status.success());
    let missing_requests = missing_key_server.requests();
    assert_eq!(missing_requests.len(), 2, "{missing_requests:?}");
    assert!(
        missing_requests[1].contains(
            "web_search credential environment variable WISP_TEST_MISSING_SEARCH_KEY is unset or empty"
        ),
        "the missing credential variable is named: {}",
        missing_requests[1]
    );
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        endpoint.connections(),
        0,
        "a missing credential refuses before opening a socket"
    );

    fixture.set_user_config(&format!(
        "tools.builtins = web_search\nweb.search_endpoint = {search_url}\nweb.search_api_key_env = WISP_TEST_SEARCH_TOKEN\n"
    ));
    let auth_server = MockServer::start(|body| {
        if !body.contains("WEB-SEARCH-AUTH") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response("search-auth", "tool/web_search", r#"{"query":"wisp"}"#),
            1 => text_response("AUTH-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let auth_root = fixture.temp.path().join("sess-auth");
    let mut command =
        fixture.exec_command_with_provider(&auth_root, "WEB-SEARCH-AUTH", auth_server.base_url());
    command.env("WISP_TEST_SEARCH_TOKEN", "fixture-token");
    let auth_output = run_wisp_command(command, PROCESS_TIMEOUT, "wisp exec WEB-SEARCH-AUTH");
    assert_success("configured web_search with bearer", &auth_output);
    assert!(
        stdout_text(&auth_output).contains("AUTH-DONE"),
        "{}",
        stdout_text(&auth_output)
    );
    let endpoint_requests = endpoint.requests();
    assert_eq!(endpoint_requests.len(), 1, "{endpoint_requests:?}");
    let post = &endpoint_requests[0];
    assert!(
        post.starts_with("POST /search HTTP/1.1\r\n"),
        "the provider receives a POST to the configured path: {post}"
    );
    assert!(
        post.contains("Authorization: Bearer fixture-token"),
        "the named environment variable becomes the bearer token: {post}"
    );
    assert!(
        post.contains("\"query\":\"wisp\""),
        "the provider receives the query JSON body: {post}"
    );
}

#[test]
fn optional_web_search_shapes_provider_results_for_the_model() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("web-search-flow");
    write_real_project(&fixture.project);
    let provider_body = r#"{"results":[{"title":"Wisp docs","url":"https://example.com/docs","snippet":"Wisp documentation"},{"title":"Second result","url":"https://example.com/second","snippet":"Second snippet"},{"title":"Third result","url":"https://example.com/third","snippet":"Third snippet"}]}"#;
    let endpoint = RawServer::start(move |_| {
        raw_http_response("200 OK", "application/json", provider_body.as_bytes())
    });
    let search_url = endpoint.url("/search");
    fixture.set_user_config(&format!(
        "tools.builtins = web_search\nweb.search_endpoint = {search_url}\n"
    ));
    let server = MockServer::start(|body| {
        if !body.contains("WEB-SEARCH-FLOW") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "search-flow",
                "tool/web_search",
                r#"{"query":"wisp parity","limit":2}"#,
            ),
            1 => text_response("SEARCH-FLOW-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-flow");
    let output = fixture.exec_with_provider(&root, "WEB-SEARCH-FLOW", server.base_url());
    assert_success("web_search flow", &output);
    assert!(
        stdout_text(&output).contains("SEARCH-FLOW-DONE"),
        "{}",
        stdout_text(&output)
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    assert!(
        requests[0].contains("\"name\":\"tool/web_search\""),
        "web_search schema offered when enabled: {}",
        requests[0]
    );
    assert!(
        !requests[0].contains("\"name\":\"tool/web_fetch\""),
        "web_fetch stays absent when not enabled: {}",
        requests[0]
    );
    let tool_result = &requests[1];
    assert!(
        tool_result.contains("Wisp docs")
            && tool_result.contains("Wisp documentation")
            && tool_result.contains("https://example.com/docs"),
        "result title, url and snippet reach the model: {tool_result}"
    );
    assert!(
        tool_result.contains("Second result") && tool_result.contains("https://example.com/second"),
        "the second ranked result reaches the model: {tool_result}"
    );
    assert!(
        !tool_result.contains("Third result")
            && !tool_result.contains("https://example.com/third")
            && !tool_result.contains("Third snippet"),
        "results beyond limit are dropped: {tool_result}"
    );
    assert!(
        tool_result.contains("truncated"),
        "the bounded result envelope reaches the model: {tool_result}"
    );
    let endpoint_requests = endpoint.requests();
    assert_eq!(endpoint_requests.len(), 1, "{endpoint_requests:?}");
    let post = &endpoint_requests[0];
    assert!(
        post.starts_with("POST /search HTTP/1.1\r\n"),
        "the provider receives a POST to the configured path: {post}"
    );
    assert!(
        post.contains("Content-Type: application/json"),
        "the provider request is JSON: {post}"
    );
    assert!(
        !post.to_ascii_lowercase().contains("authorization:"),
        "no credential header without web.search_api_key_env: {post}"
    );
    assert!(
        post.ends_with("{\"query\":\"wisp parity\",\"limit\":2}"),
        "the provider receives the query and limit JSON body: {post}"
    );
}

#[test]
fn optional_schedule_tool_is_opt_in_and_manages_dynamic_schedules() {
    ensure_loadout_binaries();
    let fixture = Fixture::new("schedule");
    write_real_project(&fixture.project);

    fixture.set_user_config("# no optional builtins\n");
    let probe_server = MockServer::start(|body| {
        if body.contains("SCHED-OPTIN") {
            text_response("SCHED-OPTIN-OK")
        } else {
            text_response("UNRELATED")
        }
    });
    let probe_root = fixture.temp.path().join("sess-sched-optin");
    let probe = fixture.exec_with_provider(&probe_root, "SCHED-OPTIN", probe_server.base_url());
    assert_success("schedule opt-in probe", &probe);
    let probe_requests = probe_server.requests();
    assert_eq!(probe_requests.len(), 1, "{probe_requests:?}");
    assert!(
        !probe_requests[0].contains("\"name\":\"tool/schedule\""),
        "tool/schedule is absent unless opted in: {}",
        probe_requests[0]
    );

    fixture.set_user_config("tools.builtins = schedule\n");
    let server = MockServer::start(|body| {
        if !body.contains("SCHED-FLOW") {
            return text_response("UNRELATED");
        }
        match tool_rounds(body) {
            0 => tool_call_response(
                "sched-1",
                "tool/schedule",
                r#"{"action":"create","name":"digest","cron":"*/5 * * * *","payload":{"task":"Summarize open issues.","context":"daily"}}"#,
            ),
            1 => tool_call_response("sched-2", "tool/schedule", r#"{"action":"list"}"#),
            2 => text_response("SCHED-FLOW-DONE"),
            _ => text_response("UNEXPECTED"),
        }
    });
    let root = fixture.temp.path().join("sess-sched-flow");
    let output = fixture.exec_with_provider(&root, "SCHED-FLOW", server.base_url());
    assert_success("schedule tool workflow", &output);
    assert!(stdout_text(&output).contains("SCHED-FLOW-DONE"));
    let requests = server.requests();
    assert_eq!(requests.len(), 3, "{requests:?}");
    assert!(
        requests[0].contains("\"name\":\"tool/schedule\""),
        "tool/schedule schema is offered when enabled: {}",
        requests[0]
    );
    let create_result = requests[1]
        .rsplit("\"role\":\"tool\"")
        .next()
        .unwrap_or_default();
    assert!(
        create_result.contains("digest")
            && create_result.contains("cron")
            && create_result.contains("project-owner")
            && create_result.contains("active"),
        "create returns metadata with the recorded creator: {}",
        requests[1]
    );
    let list_result = requests[2]
        .rsplit("\"role\":\"tool\"")
        .next()
        .unwrap_or_default();
    assert!(
        list_result.contains("schedules")
            && list_result.contains("digest")
            && !list_result.contains("Summarize open issues."),
        "list returns metadata without payload: {}",
        requests[2]
    );
    assert!(
        fixture
            .project
            .join(".wisp-chat/schedules/dynamic")
            .is_dir(),
        "the tool wrote the project's dynamic journal"
    );
}
