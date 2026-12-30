//! Integration tests for `wisp serve`: the loopback session HTTP API and
//! NDJSON event stream (`docs/design/session-http-api-v0.md`).
//!
//! Every test drives a real `wisp serve` process over 127.0.0.1 ephemeral
//! ports with an isolated environment; provider tests point `wisp exec`
//! children at a loopback mock OpenAI endpoint, so no network or paid call
//! is involved.

use provider::{parse_json, JVal};
use share::OperatorKey;
use std::collections::BTreeMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wisp-serve-int-{tag}-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard(Option<Child>);

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn write_creds(path: &Path, base_url: &str) {
    std::fs::write(
        path,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-mock-serve\nWISP_PROVIDER_OPENAI_BASE_URL={base_url}/v1\n"
        ),
    )
    .expect("write credentials");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(1_800_000_000);
    if let Some(parent) = path.parent() {
        std::fs::write(
            parent.join("catalog-openai.json"),
            format!(r#"{{"ids":["gpt-4o-mini"],"fetched_at":{now},"source":"loopback"}}"#),
        )
        .expect("write catalog cache");
    }
}

fn isolated_cmd(dir: &Path, creds: &Path, state_dir: &Path) -> Command {
    let mut cmd = Command::new(wisp());
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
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
        .env("WISP_CONFIG_FILE", dir.join("config"))
        .env("WISP_PROJECT_CONFIG_FILE", dir.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", creds)
        .env("WISP_WEB_STATE_DIR", state_dir)
        .env("WISP_NO_OPEN", "1");
    cmd
}

struct Serve {
    _guard: ChildGuard,
    addr: String,
    token: String,
    root: PathBuf,
}

fn start_serve(
    env_dir: &Path,
    project: &Path,
    creds: &Path,
    state_dir: &Path,
    demo: bool,
) -> Serve {
    start_serve_with(env_dir, project, creds, state_dir, demo, &[], &[])
}

fn start_serve_with(
    env_dir: &Path,
    project: &Path,
    creds: &Path,
    state_dir: &Path,
    demo: bool,
    extra_args: &[&str],
    extra_env: &[(&str, &str)],
) -> Serve {
    let mut cmd = isolated_cmd(env_dir, creds, state_dir);
    cmd.args([
        "serve",
        project.to_str().expect("utf-8 project root"),
        "--port",
        "0",
    ]);
    if demo {
        cmd.arg("--demo");
    }
    cmd.args(extra_args);
    for (name, value) in extra_env {
        cmd.env(name, value);
    }
    cmd.stdout(Stdio::piped()).stderr(Stdio::inherit());
    let mut child = cmd.spawn().expect("wisp serve starts");
    let stdout = child.stdout.take().expect("serve stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("serve listening line");
    let url = listen_line
        .trim()
        .strip_prefix("Wisp serve listening at http://")
        .unwrap_or_else(|| panic!("unexpected serve startup line: {listen_line:?}"));
    let (addr, token) = url
        .split_once("/#")
        .unwrap_or_else(|| panic!("serve startup line has no token fragment: {listen_line:?}"));
    assert!(
        addr.starts_with("127.0.0.1:"),
        "wisp serve listens on loopback: {addr}"
    );
    let mut root_line = String::new();
    reader.read_line(&mut root_line).expect("serve root line");
    let root = root_line
        .trim()
        .strip_prefix("Project root: ")
        .unwrap_or_else(|| panic!("unexpected serve root line: {root_line:?}"));
    Serve {
        _guard: ChildGuard(Some(child)),
        addr: addr.to_string(),
        token: token.to_string(),
        root: PathBuf::from(root),
    }
}

struct Response {
    status: u16,
    headers: BTreeMap<String, String>,
    body: String,
}

impl Response {
    fn json(&self) -> JVal {
        parse_json(self.body.trim().as_bytes())
            .unwrap_or_else(|error| panic!("response body is not JSON ({error}): {:?}", self.body))
    }
}

fn parse_response(raw: &[u8]) -> Response {
    let split = raw
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or_else(|| {
            panic!(
                "HTTP response has no header terminator: {:?}",
                String::from_utf8_lossy(raw)
            )
        });
    let head = std::str::from_utf8(&raw[..split]).expect("HTTP head is UTF-8");
    let body = String::from_utf8_lossy(&raw[split + 4..]).into_owned();
    let mut lines = head.split("\r\n");
    let status_line = lines.next().expect("status line");
    let status = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or_else(|| panic!("bad status line: {status_line:?}"));
    let mut headers = BTreeMap::new();
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Response {
        status,
        headers,
        body,
    }
}

fn raw_exchange(addr: &str, raw: &[u8]) -> Response {
    let mut stream = TcpStream::connect(addr).expect("connect serve");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    stream
        .set_write_timeout(Some(Duration::from_secs(10)))
        .expect("write timeout");
    let _ = stream.write_all(raw);
    let _ = stream.flush();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response);
    parse_response(&response)
}

fn request(
    serve: &Serve,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&str>,
) -> Response {
    let mut raw = format!("{method} {path} HTTP/1.1\r\n");
    for (name, value) in headers {
        raw.push_str(&format!("{name}: {value}\r\n"));
    }
    if let Some(payload) = body {
        raw.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    raw.push_str("\r\n");
    if let Some(payload) = body {
        raw.push_str(payload);
    }
    raw_exchange(&serve.addr, raw.as_bytes())
}

fn api(serve: &Serve, method: &str, path: &str, body: Option<&str>) -> Response {
    let bearer = format!("Bearer {}", serve.token);
    request(
        serve,
        method,
        path,
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
        ],
        body,
    )
}

fn str_field<'a>(value: &'a JVal, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JVal::as_str)
}

fn bool_field(value: &JVal, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(JVal::Bool(flag)) => Some(*flag),
        _ => None,
    }
}

fn u64_field(value: &JVal, key: &str) -> Option<u64> {
    value.get(key).and_then(JVal::as_u64)
}

fn expect_status(response: &Response, status: u16) -> JVal {
    assert_eq!(
        response.status, status,
        "unexpected HTTP status with body: {:?}",
        response.body
    );
    response.json()
}

fn expect_error(response: &Response, status: u16, code: &str) -> JVal {
    let value = expect_status(response, status);
    assert_eq!(
        bool_field(&value, "ok"),
        Some(false),
        "error body: {:?}",
        response.body
    );
    assert_eq!(
        str_field(&value, "code"),
        Some(code),
        "error body: {:?}",
        response.body
    );
    value
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct StreamEvent {
    sequence: u64,
    kind: String,
    text: String,
}

fn parse_stream(body: &str) -> (Vec<StreamEvent>, Vec<String>) {
    let mut events = Vec::new();
    let mut controls = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let doc = parse_json(line.as_bytes())
            .unwrap_or_else(|error| panic!("stream line is not JSON ({error}): {line:?}"));
        if let Some(control) = str_field(&doc, "$wisp") {
            controls.push(control.to_string());
            continue;
        }
        assert_eq!(
            str_field(&doc, "schema"),
            Some("eve/session-events-v0"),
            "stream line: {line:?}"
        );
        let sequence = u64_field(&doc, "sequence").expect("event sequence");
        let kind = str_field(&doc, "kind").expect("event kind").to_string();
        let payload_text = str_field(&doc, "payload").expect("event payload");
        let payload = corelib::envelope::b64_decode(payload_text).expect("payload base64");
        let text = String::from_utf8_lossy(&payload).into_owned();
        events.push(StreamEvent {
            sequence,
            kind,
            text,
        });
    }
    (events, controls)
}

fn assistant_texts(events: &[StreamEvent]) -> Vec<String> {
    let mut texts: Vec<String> = Vec::new();
    let mut current = String::new();
    for event in events {
        if event.kind == "message" {
            current.push_str(&event.text);
        } else if !current.is_empty() {
            texts.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        texts.push(current);
    }
    texts
}

fn wait_until<T>(timeout: Duration, what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(value) = check() {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {what}");
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn session_events(serve: &Serve, sid: &str) -> Vec<StreamEvent> {
    let response = api(
        serve,
        "GET",
        &format!("/eve/v1/session/{sid}/stream?follow=false"),
        None,
    );
    assert_eq!(
        response.status, 200,
        "bounded stream failed: {:?}",
        response.body
    );
    assert_eq!(
        response.headers.get("content-type").map(String::as_str),
        Some("application/x-ndjson")
    );
    parse_stream(&response.body).0
}

fn wait_for_event(
    serve: &Serve,
    sid: &str,
    predicate: impl Fn(&StreamEvent) -> bool,
    what: &str,
) -> Vec<StreamEvent> {
    wait_until(Duration::from_secs(30), what, || {
        let events = session_events(serve, sid);
        events
            .iter()
            .any(|event| predicate(event))
            .then_some(events)
    })
}

fn wait_for_done(serve: &Serve, sid: &str, after_sequence: u64) -> Vec<StreamEvent> {
    wait_for_event(
        serve,
        sid,
        |event| {
            event.kind == "custom"
                && event.sequence > after_sequence
                && event.text.contains("\"phase\":\"DONE\"")
        },
        "session DONE phase",
    )
}

fn wait_control(serve: &Serve, sid: &str, control: &str, body: Option<&str>) -> JVal {
    wait_until(
        Duration::from_secs(30),
        &format!("{control} control"),
        || {
            let path = format!("/eve/v1/session/{sid}/{control}");
            let response = api(serve, "POST", &path, body);
            if response.status == 409 {
                let json = response.json();
                if str_field(&json, "code") == Some("session_busy") {
                    return None;
                }
                panic!("{control} refused: {:?}", response.body);
            }
            assert_eq!(
                response.status, 200,
                "{control} failed: {:?}",
                response.body
            );
            Some(response.json())
        },
    )
}

#[derive(Clone)]
enum MockTurn {
    Text(String),
    Drip { text: String, delay_ms: u64 },
    ToolCall { name: String, args: String },
}

struct MockInner {
    turns: Vec<MockTurn>,
    next: usize,
    requests: Vec<String>,
}

struct MockProvider {
    base_url: String,
    inner: Arc<Mutex<MockInner>>,
}

impl MockProvider {
    fn requests(&self) -> Vec<String> {
        self.inner.lock().expect("mock state").requests.clone()
    }

    fn wait_requests(&self, count: usize) -> Vec<String> {
        wait_until(
            Duration::from_secs(30),
            &format!("{count} provider request(s)"),
            || {
                let requests = self.requests();
                (requests.len() >= count).then_some(requests)
            },
        )
    }
}

fn sse_reply(text: &str) -> String {
    let esc = provider::esc(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{esc}}},\"finish_reason\":null}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":6,\"total_tokens\":18}}}}\n\n\
         data: [DONE]\n\n"
    )
}

fn sse_tool_turn(name: &str, args: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call_1\",\"function\":{{\"name\":{},\"arguments\":{}}}}}]}},\"finish_reason\":null}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
         data: [DONE]\n\n",
        provider::esc(name),
        provider::esc(args),
    )
}

fn read_http_request(stream: &TcpStream) -> std::io::Result<String> {
    let mut reader = BufReader::new(stream);
    let mut headers = String::new();
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        let read = reader.read_line(&mut line)?;
        if read == 0 {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_len = rest.trim().parse().unwrap_or(0);
        }
        headers.push_str(&line);
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        reader.read_exact(&mut body)?;
    }
    Ok(format!("{headers}{}", String::from_utf8_lossy(&body)))
}

fn start_mock(turns: Vec<MockTurn>) -> MockProvider {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock openai");
    let addr = listener.local_addr().expect("mock address");
    listener.set_nonblocking(true).expect("nonblocking mock");
    let inner = Arc::new(Mutex::new(MockInner {
        turns,
        next: 0,
        requests: Vec::new(),
    }));
    let state = Arc::clone(&inner);
    std::thread::spawn(move || loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let state = Arc::clone(&state);
                std::thread::spawn(move || handle_mock_connection(stream, state));
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(_) => break,
        }
    });
    MockProvider {
        base_url: format!("http://{addr}"),
        inner,
    }
}

fn handle_mock_connection(mut stream: TcpStream, state: Arc<Mutex<MockInner>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let request = read_http_request(&stream).unwrap_or_default();
    let first_line = request.lines().next().unwrap_or_default().to_string();
    if first_line.starts_with("GET /v1/models") {
        let body = r#"{"object":"list","data":[{"id":"gpt-4o-mini","object":"model"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let _ = stream.write_all(response.as_bytes());
        return;
    }
    if !first_line.starts_with("POST /v1/chat/completions") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return;
    }
    let body = match request.split_once("\r\n\r\n") {
        Some((_, body)) => body.to_string(),
        None => String::new(),
    };
    let turn = {
        let mut inner = state.lock().expect("mock state");
        inner.requests.push(body);
        let turn = inner.turns.get(inner.next).cloned();
        inner.next += 1;
        turn
    };
    let Some(turn) = turn else {
        let _ = stream.write_all(
            b"HTTP/1.1 500 Internal Server Error\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        );
        return;
    };
    match turn {
        MockTurn::Text(text) => {
            let body = sse_reply(&text);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
        MockTurn::ToolCall { name, args } => {
            let body = sse_tool_turn(&name, &args);
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes());
        }
        MockTurn::Drip { text, delay_ms } => {
            let mut body = String::new();
            for character in text.chars() {
                let esc = provider::esc(&character.to_string());
                body.push_str(&format!(
                    "data: {{\"choices\":[{{\"delta\":{{\"content\":{esc}}},\"finish_reason\":null}}]}}\n\n"
                ));
            }
            body.push_str("data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n");
            body.push_str(
                "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":12,\"completion_tokens\":6,\"total_tokens\":18}}\n\n",
            );
            body.push_str("data: [DONE]\n\n");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            if stream.write_all(head.as_bytes()).is_err() {
                return;
            }
            let mut first = true;
            for piece in body.split_inclusive("\n\n") {
                if !first {
                    std::thread::sleep(Duration::from_millis(delay_ms));
                }
                first = false;
                if stream.write_all(piece.as_bytes()).is_err() {
                    return;
                }
                let _ = stream.flush();
            }
        }
    }
}

#[test]
fn session_lifecycle_over_loopback_http_create_stream_resume_compact_clear_end_reset() {
    let scratch = Scratch::new("lifecycle");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    assert_eq!(serve.root, proj.canonicalize().unwrap());

    let health = request(
        &serve,
        "GET",
        "/eve/v1/health",
        &[("Host", serve.addr.as_str())],
        None,
    );
    assert_eq!(health.status, 200);
    assert_eq!(
        health.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    let health_json = health.json();
    assert_eq!(bool_field(&health_json, "ok"), Some(true));
    assert_eq!(str_field(&health_json, "status"), Some("ready"));

    let missing_auth = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_error(&missing_auth, 401, "unauthorized");
    assert_eq!(
        missing_auth
            .headers
            .get("www-authenticate")
            .map(String::as_str),
        Some("Bearer")
    );
    let bearer = format!("Bearer {}", serve.token);
    let wrong_token = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", "Bearer not-the-token"),
        ],
        None,
    );
    expect_error(&wrong_token, 401, "unauthorized");
    let bad_host = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[("Host", "evil.example"), ("Authorization", bearer.as_str())],
        None,
    );
    expect_error(&bad_host, 403, "forbidden");
    let unknown_no_auth = request(
        &serve,
        "GET",
        "/eve/v1/nothing",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_error(&unknown_no_auth, 401, "unauthorized");
    expect_error(
        &api(&serve, "GET", "/eve/v1/nothing", None),
        404,
        "unknown_route",
    );
    expect_error(
        &api(&serve, "GET", "/eve/v1/session", None),
        405,
        "method_not_allowed",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/health", Some("{}")),
        405,
        "method_not_allowed",
    );

    let info = expect_status(&api(&serve, "GET", "/eve/v1/info", None), 200);
    assert_eq!(bool_field(&info, "ok"), Some(true));
    assert_eq!(u64_field(&info, "infoVersion"), Some(1));
    assert_eq!(str_field(&info, "agent"), Some("wisp"));
    assert_eq!(str_field(&info, "version"), Some(env!("CARGO_PKG_VERSION")));
    assert_eq!(bool_field(&info, "demo"), Some(true));
    assert_eq!(
        str_field(&info, "root"),
        Some(serve.root.to_str().expect("utf-8 root"))
    );
    assert_eq!(u64_field(&info, "streamVersion"), Some(1));

    let created = expect_status(&api(&serve, "POST", "/eve/v1/session", Some("{}")), 202);
    assert_eq!(bool_field(&created, "ok"), Some(true));
    assert_eq!(str_field(&created, "sessionId"), Some("chat"));
    assert!(created.get("delivery").is_none());
    assert!(proj.join(".wisp-chat").is_dir());

    let bad_create = api(&serve, "POST", "/eve/v1/session", Some(r#"{"bogus":1}"#));
    let error = expect_error(&bad_create, 400, "invalid_request");
    assert!(
        str_field(&error, "error").unwrap_or("").contains("message"),
        "the refusal names the accepted field: {}",
        bad_create.body
    );
    let roots: Vec<String> = std::fs::read_dir(&proj)
        .unwrap()
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with(".wisp-chat"))
        .collect();
    assert_eq!(roots, vec![".wisp-chat".to_string()]);

    let empty_stream = api(
        &serve,
        "GET",
        "/eve/v1/session/chat/stream?follow=false",
        None,
    );
    assert_eq!(empty_stream.status, 200);
    assert_eq!(
        empty_stream.headers.get("content-type").map(String::as_str),
        Some("application/x-ndjson")
    );
    assert_eq!(
        empty_stream
            .headers
            .get("x-wisp-stream-version")
            .map(String::as_str),
        Some("1")
    );
    assert_eq!(
        empty_stream
            .headers
            .get("x-wisp-session-id")
            .map(String::as_str),
        Some("chat")
    );
    assert_eq!(
        empty_stream
            .headers
            .get("x-wisp-stream-high-water")
            .map(String::as_str),
        Some("0")
    );
    assert_eq!(
        empty_stream
            .headers
            .get("cache-control")
            .map(String::as_str),
        Some("no-store")
    );
    assert!(empty_stream.body.is_empty());

    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"hello lifecycle"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| {
            event.kind == "message" && event.text == "demo: echo: hello lifecycle (no model called)"
        },
        "demo reply",
    );
    let reply_seq = events
        .iter()
        .find(|event| event.kind == "message" && event.text.contains("hello lifecycle"))
        .map(|event| event.sequence)
        .expect("first reply");
    let events = wait_for_done(&serve, "chat", reply_seq);
    assert!(events
        .iter()
        .any(|event| event.text.contains("hello lifecycle")));

    let high_water = events
        .iter()
        .map(|event| event.sequence)
        .max()
        .expect("events recorded");
    let bounded = api(
        &serve,
        "GET",
        "/eve/v1/session/chat/stream?follow=false",
        None,
    );
    let high_water_text = high_water.to_string();
    assert_eq!(
        bounded
            .headers
            .get("x-wisp-stream-high-water")
            .map(String::as_str),
        Some(high_water_text.as_str())
    );
    assert_eq!(parse_stream(&bounded.body), (events.clone(), Vec::new()));

    let first_seq = events
        .iter()
        .map(|event| event.sequence)
        .min()
        .expect("events recorded");
    let resumed = api(
        &serve,
        "GET",
        &format!("/eve/v1/session/chat/stream?follow=false&after={first_seq}"),
        None,
    );
    assert_eq!(resumed.status, 200);
    let (resumed_events, resumed_controls) = parse_stream(&resumed.body);
    assert!(resumed_controls.is_empty());
    assert!(resumed_events
        .iter()
        .all(|event| event.sequence > first_seq));
    let expected: Vec<u64> = events
        .iter()
        .filter(|event| event.sequence > first_seq)
        .map(|event| event.sequence)
        .collect();
    let got: Vec<u64> = resumed_events.iter().map(|event| event.sequence).collect();
    assert_eq!(got, expected);
    let from_zero = api(
        &serve,
        "GET",
        "/eve/v1/session/chat/stream?follow=false&after=0",
        None,
    );
    assert_eq!(parse_stream(&from_zero.body).0, events);
    let decoded = api(
        &serve,
        "GET",
        "/eve/v1/session/%63hat/stream?follow=false",
        None,
    );
    assert_eq!(decoded.status, 200);
    assert_eq!(parse_stream(&decoded.body).0, events);

    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/chat/stream?follow=false&bogus=1",
            None,
        ),
        400,
        "invalid_request",
    );
    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/chat/stream?follow=false&after=abc",
            None,
        ),
        400,
        "invalid_request",
    );
    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/chat/stream?follow=maybe",
            None,
        ),
        400,
        "invalid_request",
    );
    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/chat/stream?follow=false&after=-1",
            None,
        ),
        400,
        "invalid_request",
    );
    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/%zz/stream?follow=false",
            None,
        ),
        400,
        "invalid_request",
    );

    for invalid in [
        r#"{}"#,
        r#"{"message":"   "}"#,
        r#"{"message":"/clear"}"#,
        r#"{"message":"!ls"}"#,
        r#"{"message":7}"#,
        r#"{"message":"hi","turnPolicy":"later"}"#,
        r#"{"message":"hi","unknown":true}"#,
        "not json",
        "[]",
    ] {
        let response = api(&serve, "POST", "/eve/v1/session/chat", Some(invalid));
        expect_error(&response, 400, "invalid_request");
    }
    let too_long = format!(r#"{{"message":"{}"}}"#, "x".repeat(8193));
    let response = api(&serve, "POST", "/eve/v1/session/chat", Some(&too_long));
    let error = expect_error(&response, 400, "invalid_request");
    assert!(
        str_field(&error, "error").unwrap_or("").contains("8192"),
        "the refusal names the limit: {}",
        response.body
    );
    let huge = format!(
        "POST /eve/v1/session HTTP/1.1\r\nHost: {}\r\nAuthorization: {}\r\nContent-Length: 70000\r\n\r\n",
        serve.addr, bearer
    );
    let too_large = raw_exchange(&serve.addr, huge.as_bytes());
    expect_error(&too_large, 413, "payload_too_large");
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/missing",
            Some(r#"{"message":"hi"}"#),
        ),
        404,
        "session_not_found",
    );
    expect_error(
        &api(
            &serve,
            "GET",
            "/eve/v1/session/missing/stream?follow=false",
            None,
        ),
        404,
        "session_not_found",
    );
    expect_error(
        &api(&serve, "GET", "/eve/v1/session/missing/stubs", None),
        404,
        "session_not_found",
    );

    let stubs = expect_status(&api(&serve, "GET", "/eve/v1/session/chat/stubs", None), 200);
    assert_eq!(str_field(&stubs, "sessionId"), Some("chat"));
    assert!(matches!(stubs.get("stubs"), Some(JVal::Arr(items)) if items.is_empty()));
    assert!(matches!(stubs.get("failures"), Some(JVal::Arr(items)) if items.is_empty()));

    let compact = wait_control(&serve, "chat", "compact", Some("{}"));
    assert_eq!(bool_field(&compact, "ok"), Some(true));
    assert_eq!(str_field(&compact, "control"), Some("compact"));
    assert_eq!(str_field(&compact, "outcome"), Some("completed"));
    let reply = str_field(&compact, "reply").expect("compact reply");
    assert!(
        reply.contains("compacted: 1 summar(ies) journaled"),
        "compact reply: {reply}"
    );
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.text.starts_with("eve/loop-compact-v0\n"),
        "compaction record",
    );
    let compact_event = events
        .iter()
        .find(|event| event.text.starts_with("eve/loop-compact-v0\n"))
        .expect("compaction record");
    assert!(
        compact_event.text.contains("kind=ledger"),
        "demo compaction writes a ledger: {}",
        compact_event.text
    );
    assert!(events
        .iter()
        .any(|event| event.kind == "message" && event.text.contains("hello lifecycle")));
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/compact",
            Some(r#"{"x":1}"#),
        ),
        400,
        "invalid_request",
    );

    let clear = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/clear", Some("{}")),
        200,
    );
    assert_eq!(bool_field(&clear, "ok"), Some(true));
    assert_eq!(str_field(&clear, "control"), Some("clear"));
    assert_eq!(str_field(&clear, "outcome"), Some("completed"));
    assert!(
        str_field(&clear, "reply")
            .unwrap_or("")
            .contains("cleared model history; the journal is intact"),
        "clear body: {clear:?}"
    );
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.text == "eve/session-clear-v0\n",
        "clear marker",
    );
    let clear_seq = events
        .iter()
        .find(|event| event.text == "eve/session-clear-v0\n")
        .map(|event| event.sequence)
        .expect("clear marker");
    let compact_seq = events
        .iter()
        .find(|event| event.text.starts_with("eve/loop-compact-v0\n"))
        .map(|event| event.sequence)
        .expect("compaction record");
    assert!(compact_seq < clear_seq);
    assert!(events
        .iter()
        .any(|event| event.kind == "message" && event.text.contains("hello lifecycle")));

    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"hello again"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text.contains("demo: echo: hello again"),
        "second demo reply",
    );
    let reply_seq = events
        .iter()
        .find(|event| event.kind == "message" && event.text.contains("hello again"))
        .map(|event| event.sequence)
        .expect("second reply");
    let events = wait_for_done(&serve, "chat", reply_seq);
    let new_note_seq = events
        .iter()
        .find(|event| event.text == "eve/chat-user-v0\nhello again")
        .map(|event| event.sequence)
        .expect("second user note");
    assert!(
        new_note_seq > clear_seq,
        "the clear marker precedes the new turn's note"
    );

    let idle = wait_until(Duration::from_secs(10), "idle cancel", || {
        let response = api(&serve, "POST", "/eve/v1/session/chat/cancel", Some("{}"));
        assert_eq!(response.status, 200, "cancel failed: {}", response.body);
        let json = response.json();
        (bool_field(&json, "applied") == Some(false)).then_some(json)
    });
    assert!(matches!(idle.get("outcome"), Some(JVal::Null)));
    assert_eq!(u64_field(&idle, "queuedDropped"), Some(0));

    let addr = serve.addr.clone();
    let follower_bearer = bearer.clone();
    let follower = std::thread::spawn(move || {
        raw_exchange(
            &addr,
            format!(
                "GET /eve/v1/session/chat/stream?follow=true HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {follower_bearer}\r\n\r\n"
            )
            .as_bytes(),
        )
    });
    std::thread::sleep(Duration::from_millis(250));
    let ended = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/end", Some("{}")),
        200,
    );
    assert_eq!(bool_field(&ended, "ok"), Some(true));
    assert_eq!(bool_field(&ended, "ended"), Some(true));
    assert!(matches!(ended.get("outcome"), Some(JVal::Null)));
    assert_eq!(u64_field(&ended, "queuedDropped"), Some(0));
    let followed = follower.join().expect("follower thread");
    assert_eq!(followed.status, 200);
    let (follow_events, follow_controls) = parse_stream(&followed.body);
    assert!(follow_events.len() >= events.len());
    assert_eq!(follow_controls, vec!["stream.ended".to_string()]);
    assert!(followed.body.ends_with("{\"$wisp\":\"stream.ended\"}\n"));
    assert_eq!(
        followed.headers.get("content-type").map(String::as_str),
        Some("application/x-ndjson")
    );
    assert_eq!(
        followed
            .headers
            .get("x-wisp-session-id")
            .map(String::as_str),
        Some("chat")
    );

    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"late"}"#),
        ),
        409,
        "session_not_active",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/session/chat/cancel", Some("{}")),
        409,
        "session_not_active",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/session/chat/compact", Some("{}")),
        409,
        "session_not_active",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/session/chat/clear", Some("{}")),
        409,
        "session_not_active",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/session/chat/end", Some("{}")),
        409,
        "session_not_active",
    );
    expect_error(
        &api(&serve, "POST", "/eve/v1/session/chat/reset", Some("{}")),
        409,
        "session_not_active",
    );
    let stubs = expect_status(&api(&serve, "GET", "/eve/v1/session/chat/stubs", None), 200);
    assert_eq!(str_field(&stubs, "sessionId"), Some("chat"));
    let history = api(
        &serve,
        "GET",
        "/eve/v1/session/chat/stream?follow=false",
        None,
    );
    assert_eq!(history.status, 200);
    let (history_events, history_controls) = parse_stream(&history.body);
    assert!(history_controls.is_empty());
    assert!(history_events
        .iter()
        .any(|event| event.text == "eve/session-clear-v0\n"));
    assert!(history_events
        .iter()
        .any(|event| event.kind == "message" && event.text.contains("hello again")));
    let live_ended = api(
        &serve,
        "GET",
        "/eve/v1/session/chat/stream?follow=true",
        None,
    );
    assert_eq!(live_ended.status, 200);
    let (live_events, live_controls) = parse_stream(&live_ended.body);
    assert_eq!(live_controls, vec!["stream.ended".to_string()]);
    assert!(live_events
        .iter()
        .any(|event| event.text.contains("hello again")));

    let created = expect_status(&api(&serve, "POST", "/eve/v1/session", None), 202);
    assert_eq!(str_field(&created, "sessionId"), Some("chat-1"));
    assert!(proj.join(".wisp-chat-1").is_dir());
    let addr = serve.addr.clone();
    let follower_bearer = bearer.clone();
    let follower = std::thread::spawn(move || {
        raw_exchange(
            &addr,
            format!(
                "GET /eve/v1/session/chat-1/stream HTTP/1.1\r\nHost: {addr}\r\nAuthorization: {follower_bearer}\r\n\r\n"
            )
            .as_bytes(),
        )
    });
    std::thread::sleep(Duration::from_millis(200));
    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat-1",
            Some(r#"{"message":"live one"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat-1",
        |event| event.kind == "message" && event.text.contains("demo: echo: live one"),
        "chat-1 demo reply",
    );
    let reply_seq = events
        .iter()
        .find(|event| event.kind == "message" && event.text.contains("live one"))
        .map(|event| event.sequence)
        .expect("chat-1 reply");
    let _ = wait_for_done(&serve, "chat-1", reply_seq);
    let _ = wait_until(Duration::from_secs(10), "chat-1 idle", || {
        let response = api(&serve, "POST", "/eve/v1/session/chat-1/cancel", Some("{}"));
        assert_eq!(response.status, 200, "cancel failed: {}", response.body);
        let json = response.json();
        (bool_field(&json, "applied") == Some(false)).then_some(json)
    });
    let reset = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat-1/reset", Some("{}")),
        200,
    );
    assert_eq!(bool_field(&reset, "ended"), Some(true));
    assert!(matches!(reset.get("outcome"), Some(JVal::Null)));
    assert_eq!(u64_field(&reset, "queuedDropped"), Some(0));
    let followed = follower.join().expect("chat-1 follower");
    assert_eq!(followed.status, 200);
    assert!(followed.body.ends_with("{\"$wisp\":\"stream.ended\"}\n"));
    let (follow_events, follow_controls) = parse_stream(&followed.body);
    assert_eq!(follow_controls, vec!["stream.ended".to_string()]);
    assert!(follow_events
        .iter()
        .any(|event| event.text == "demo: echo: live one (no model called)"));
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat-1",
            Some(r#"{"message":"late"}"#),
        ),
        409,
        "session_not_active",
    );
    let stubs = expect_status(
        &api(&serve, "GET", "/eve/v1/session/chat-1/stubs", None),
        200,
    );
    assert_eq!(str_field(&stubs, "sessionId"), Some("chat-1"));
}

#[test]
fn cancel_interrupts_a_slow_turn_and_frees_the_session() {
    let scratch = Scratch::new("cancel");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::Drip {
            text: "SLOW-STREAM-".repeat(8),
            delay_ms: 25,
        },
        MockTurn::Text("AFTER-CANCEL".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let created = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session",
            Some(r#"{"message":"slow prompt"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&created, "delivery"), Some("started"));
    let _ = mock.wait_requests(1);
    std::thread::sleep(Duration::from_millis(60));
    let started = Instant::now();
    let cancelled = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/cancel", Some("{}")),
        200,
    );
    assert!(
        started.elapsed() < Duration::from_secs(5),
        "cancel waits for the child, bounded"
    );
    assert_eq!(
        bool_field(&cancelled, "applied"),
        Some(true),
        "cancel body: {cancelled:?}"
    );
    assert_eq!(
        str_field(&cancelled, "outcome"),
        Some("cancelled"),
        "cancel body: {cancelled:?}"
    );
    assert_eq!(u64_field(&cancelled, "queuedDropped"), Some(0));

    let idle = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/cancel", Some("{}")),
        200,
    );
    assert_eq!(bool_field(&idle, "applied"), Some(false));
    assert!(matches!(idle.get("outcome"), Some(JVal::Null)));
    assert_eq!(u64_field(&idle, "queuedDropped"), Some(0));

    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"after cancel"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "AFTER-CANCEL",
        "reply after cancel",
    );
    assert!(events
        .iter()
        .any(|event| event.text == "eve/chat-user-v0\nafter cancel"));
    assert_eq!(
        mock.requests().len(),
        2,
        "only the cancelled turn and the follow-up reached the provider"
    );
}

#[test]
fn turn_policy_queue_runs_after_the_active_turn_and_steer_writes_the_inbox() {
    let scratch = Scratch::new("queue-steer");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::Drip {
            text: "ANSWER-FIRST".to_string(),
            delay_ms: 40,
        },
        MockTurn::Text("ANSWER-SECOND".to_string()),
        MockTurn::Text("ANSWER-THIRD".to_string()),
        MockTurn::Drip {
            text: "ANSWER-STEERED".to_string(),
            delay_ms: 40,
        },
        MockTurn::Text("ANSWER-STEER-FOLLOWUP".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let created = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session",
            Some(r#"{"message":"first message"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&created, "sessionId"), Some("chat"));
    assert_eq!(str_field(&created, "delivery"), Some("started"));
    let _ = mock.wait_requests(1);
    let queued_one = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"second message","turnPolicy":"queue"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&queued_one, "delivery"), Some("queued"));
    assert_eq!(u64_field(&queued_one, "queued"), Some(1));
    let queued_two = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"third message","turnPolicy":"queue"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&queued_two, "delivery"), Some("queued"));
    assert_eq!(u64_field(&queued_two, "queued"), Some(2));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "ANSWER-THIRD",
        "queued turns",
    );
    assert_eq!(
        assistant_texts(&events),
        vec![
            "ANSWER-FIRST".to_string(),
            "ANSWER-SECOND".to_string(),
            "ANSWER-THIRD".to_string()
        ]
    );
    let requests = mock.wait_requests(3);
    assert!(requests[0].contains("first message"));
    assert!(requests[1].contains("second message"));
    assert!(!requests[1].contains("third message"));
    assert!(requests[2].contains("third message"));
    assert!(
        requests[2].contains("ANSWER-SECOND"),
        "the third turn carries the earlier turns: {}",
        requests[2]
    );

    let created = expect_status(&api(&serve, "POST", "/eve/v1/session", None), 202);
    assert_eq!(str_field(&created, "sessionId"), Some("chat-1"));
    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat-1",
            Some(r#"{"message":"slow steer base"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let _ = mock.wait_requests(4);
    let steered = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat-1",
            Some(r#"{"message":"steered follow-up"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&steered, "delivery"), Some("steered"));
    let inbox_path = corelib::inbox::inbox_path(&proj.join(".wisp-chat-1"));
    let (messages, _) = corelib::inbox::read_from(&inbox_path, 0).expect("steer inbox readable");
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].session, "chat-1");
    assert_eq!(messages[0].text, "steered follow-up");
    assert!(!messages[0].token.is_empty());
    let events = wait_for_event(
        &serve,
        "chat-1",
        |event| event.kind == "message" && event.text == "ANSWER-STEER-FOLLOWUP",
        "steered follow-up reply",
    );
    assert_eq!(
        assistant_texts(&events),
        vec![
            "ANSWER-STEERED".to_string(),
            "ANSWER-STEER-FOLLOWUP".to_string()
        ]
    );
    assert!(
        events.iter().any(|event| {
            event.kind == "custom"
                && event.text.starts_with("eve/chat-steer-v0\n")
                && event.text.contains("steered follow-up")
        }),
        "the steered message is journaled as a delivered note"
    );
    let requests = mock.wait_requests(5);
    assert!(requests[4].contains("slow steer base"));
    assert!(requests[4].contains("steered follow-up"));
}

#[test]
fn compact_and_clear_change_the_next_provider_request() {
    let scratch = Scratch::new("compact-clear");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::Text("ALPHA-ONE".to_string()),
        MockTurn::Text("SUMMARY-ALPHA-BETA".to_string()),
        MockTurn::Text("GAMMA-TWO".to_string()),
        MockTurn::Text("DELTA-THREE".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let created = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session",
            Some(r#"{"message":"first question"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&created, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "ALPHA-ONE",
        "first provider reply",
    );
    let reply_seq = events
        .iter()
        .find(|event| event.kind == "message" && event.text == "ALPHA-ONE")
        .map(|event| event.sequence)
        .expect("first reply");
    let _ = wait_for_done(&serve, "chat", reply_seq);
    let requests = mock.wait_requests(1);
    assert!(requests[0].contains("first question"));

    let compact = wait_control(&serve, "chat", "compact", Some("{}"));
    assert_eq!(str_field(&compact, "control"), Some("compact"));
    assert_eq!(str_field(&compact, "outcome"), Some("completed"));
    assert!(
        str_field(&compact, "reply")
            .unwrap_or("")
            .contains("compacted: 1 summar(ies) journaled"),
        "compact body: {compact:?}"
    );
    let requests = mock.wait_requests(2);
    assert!(
        requests[1].contains("Summarise the conversation so far"),
        "the compaction asked the model for the summary: {}",
        requests[1]
    );
    assert!(requests[1].contains("first question"));

    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"second question"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "GAMMA-TWO",
        "second provider reply",
    );
    let reply_seq = events
        .iter()
        .find(|event| event.kind == "message" && event.text == "GAMMA-TWO")
        .map(|event| event.sequence)
        .expect("second reply");
    let _ = wait_for_done(&serve, "chat", reply_seq);
    let requests = mock.wait_requests(3);
    assert!(requests[2].contains("second question"));
    assert!(
        requests[2].contains("SUMMARY-ALPHA-BETA"),
        "the next request carries the compaction account: {}",
        requests[2]
    );
    assert!(
        !requests[2].contains("first question"),
        "the account stands in for the covered turn: {}",
        requests[2]
    );
    assert!(
        !requests[2].contains("ALPHA-ONE"),
        "the covered answer is not sent again: {}",
        requests[2]
    );

    let clear = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/clear", Some("{}")),
        200,
    );
    assert_eq!(str_field(&clear, "control"), Some("clear"));
    assert_eq!(str_field(&clear, "outcome"), Some("completed"));
    assert!(
        str_field(&clear, "reply")
            .unwrap_or("")
            .contains("cleared model history; the journal is intact"),
        "clear body: {clear:?}"
    );
    assert_eq!(mock.requests().len(), 3, "clear makes no provider request");

    let sent = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat",
            Some(r#"{"message":"third question"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&sent, "delivery"), Some("started"));
    let _ = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "DELTA-THREE",
        "third provider reply",
    );
    let requests = mock.wait_requests(4);
    assert!(requests[3].contains("third question"));
    for gone in [
        "second question",
        "GAMMA-TWO",
        "SUMMARY-ALPHA-BETA",
        "first question",
        "ALPHA-ONE",
    ] {
        assert!(
            !requests[3].contains(gone),
            "clear drops {gone:?} from the next request: {}",
            requests[3]
        );
    }
    let events = session_events(&serve, "chat");
    let joined = events
        .iter()
        .map(|event| event.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    for kept in [
        "first question",
        "ALPHA-ONE",
        "eve/loop-compact-v0",
        "SUMMARY-ALPHA-BETA",
        "eve/session-clear-v0",
        "second question",
        "GAMMA-TWO",
        "third question",
        "DELTA-THREE",
    ] {
        assert!(joined.contains(kept), "the journal keeps {kept:?}");
    }
    let compaction_seq = events
        .iter()
        .find(|event| event.text.starts_with("eve/loop-compact-v0\n"))
        .map(|event| event.sequence)
        .expect("compaction record");
    let clear_seq = events
        .iter()
        .find(|event| event.text == "eve/session-clear-v0\n")
        .map(|event| event.sequence)
        .expect("clear record");
    let third_note_seq = events
        .iter()
        .find(|event| event.text == "eve/chat-user-v0\nthird question")
        .map(|event| event.sequence)
        .expect("third user note");
    assert!(
        compaction_seq < clear_seq && clear_seq < third_note_seq,
        "journal order: compaction, clear, next turn"
    );
    assert_eq!(
        assistant_texts(&events),
        vec![
            "ALPHA-ONE".to_string(),
            "GAMMA-TWO".to_string(),
            "DELTA-THREE".to_string()
        ]
    );
}

#[test]
fn wisp_serve_help_and_usage_advertise_the_local_session_api() {
    let scratch = Scratch::new("help");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let help = isolated_cmd(dir, &creds, &state)
        .args(["serve", "--help"])
        .output()
        .unwrap();
    assert!(help.status.success(), "serve --help exits 0: {help:?}");
    assert_eq!(
        String::from_utf8_lossy(&help.stdout).trim(),
        "usage: wisp serve [project-root] [--port <port>] [--demo] [--auth <shape>]"
    );
    assert!(
        !dir.join(".wisp-chat").exists() && !dir.join("segments").exists(),
        "serve --help creates nothing"
    );

    let bogus = isolated_cmd(dir, &creds, &state)
        .args(["serve", "--frobnicate"])
        .output()
        .unwrap();
    assert!(!bogus.status.success());
    let stderr = String::from_utf8_lossy(&bogus.stderr);
    assert!(
        stderr.contains("wisp serve: unknown flag \"--frobnicate\""),
        "{stderr}"
    );
    assert!(
        stderr.contains("wisp serve [project-root] [--port <port>] [--demo]"),
        "the full usage lists serve: {stderr}"
    );

    let port = isolated_cmd(dir, &creds, &state)
        .args(["serve", "--port", "not-a-number"])
        .output()
        .unwrap();
    assert_eq!(port.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&port.stderr).contains("wisp serve: --port must be a number"),
        "{port:?}"
    );

    let usage = isolated_cmd(dir, &creds, &state)
        .args(["chat", "--frobnicate"])
        .output()
        .unwrap();
    assert!(!usage.status.success());
    let stderr = String::from_utf8_lossy(&usage.stderr);
    assert!(
        stderr.contains("wisp serve [project-root] [--port <port>] [--demo]"),
        "the full usage lists serve: {stderr}"
    );

    let missing = isolated_cmd(dir, &creds, &state)
        .args(["serve", "does-not-exist", "--port", "0"])
        .output()
        .unwrap();
    assert_eq!(missing.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&missing.stderr).contains("wisp serve:"),
        "a missing project root fails loudly: {missing:?}"
    );
}

#[test]
fn stubs_route_installs_projects_and_refuses_invalid_sets() {
    let scratch = Scratch::new("stubs");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    expect_status(&api(&serve, "POST", "/eve/v1/session", Some("{}")), 202);

    let empty = expect_status(&api(&serve, "GET", "/eve/v1/session/chat/stubs", None), 200);
    assert_eq!(str_field(&empty, "sessionId"), Some("chat"));
    assert!(matches!(empty.get("stubs"), Some(JVal::Arr(items)) if items.is_empty()));
    assert!(matches!(empty.get("failures"), Some(JVal::Arr(items)) if items.is_empty()));

    let installed = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/stubs",
            Some(r#"{"stubs":[{"tool":"fs/read","output":"STUBBED\n"}]}"#),
        ),
        200,
    );
    assert_eq!(bool_field(&installed, "ok"), Some(true));
    assert_eq!(str_field(&installed, "sessionId"), Some("chat"));
    let stubs = match installed.get("stubs") {
        Some(JVal::Arr(items)) => items.clone(),
        other => panic!("expected stubs array, got {other:?}"),
    };
    assert_eq!(stubs.len(), 1);
    assert_eq!(str_field(&stubs[0], "tool"), Some("fs/read"));
    assert_eq!(str_field(&stubs[0], "output"), Some("STUBBED\n"));
    assert!(matches!(installed.get("failures"), Some(JVal::Arr(items)) if items.is_empty()));

    let read = expect_status(&api(&serve, "GET", "/eve/v1/session/chat/stubs", None), 200);
    let stubs = match read.get("stubs") {
        Some(JVal::Arr(items)) => items.clone(),
        other => panic!("expected stubs array, got {other:?}"),
    };
    assert_eq!(stubs.len(), 1);
    assert_eq!(str_field(&stubs[0], "tool"), Some("fs/read"));
    assert_eq!(str_field(&stubs[0], "output"), Some("STUBBED\n"));

    for body in [
        r#"{"bogus":[]}"#,
        r#"{"stubs":{}}"#,
        r#"{"stubs":[{"tool":"fs/read"}]}"#,
        r#"{"stubs":[{"tool":"fs/read","output":"a","extra":1}]}"#,
        r#"{"stubs":[{"tool":"fs/read","output":1}]}"#,
        r#"{"stubs":[{"tool":"has space","output":"a"}]}"#,
        r#"{"stubs":[{"tool":"fs/read","output":"a"},{"tool":"fs/read","output":"b"}]}"#,
    ] {
        let refused = api(&serve, "POST", "/eve/v1/session/chat/stubs", Some(body));
        assert_eq!(
            refused.status, 400,
            "invalid stub body refuses {body}: {:?}",
            refused.body
        );
        assert_eq!(str_field(&refused.json(), "code"), Some("invalid_request"));
    }
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/missing/stubs",
            Some(r#"{"stubs":[]}"#),
        ),
        404,
        "session_not_found",
    );
    expect_error(
        &api(&serve, "PUT", "/eve/v1/session/chat/stubs", Some("{}")),
        405,
        "method_not_allowed",
    );

    let cleared = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/stubs",
            Some(r#"{"stubs":[]}"#),
        ),
        200,
    );
    assert!(matches!(cleared.get("stubs"), Some(JVal::Arr(items)) if items.is_empty()));

    let ended = expect_status(
        &api(&serve, "POST", "/eve/v1/session/chat/end", Some("{}")),
        200,
    );
    assert_eq!(bool_field(&ended, "ended"), Some(true));
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/stubs",
            Some(r#"{"stubs":[]}"#),
        ),
        409,
        "session_not_active",
    );
    let after_end = expect_status(&api(&serve, "GET", "/eve/v1/session/chat/stubs", None), 200);
    assert_eq!(str_field(&after_end, "sessionId"), Some("chat"));
    assert!(matches!(after_end.get("stubs"), Some(JVal::Arr(items)) if items.is_empty()));
}

#[test]
fn remote_agent_calls_a_real_serve_demo_instance_end_to_end() {
    let scratch = Scratch::new("remote-e2e");
    let dir = scratch.path();
    let remote_proj = dir.join("remote-proj");
    std::fs::create_dir_all(&remote_proj).unwrap();
    let remote = start_serve(
        dir,
        &remote_proj,
        &dir.join("remote-creds.env"),
        &dir.join("remote-state"),
        true,
    );
    let mock = start_mock(vec![
        MockTurn::ToolCall {
            name: "weather__remote".to_string(),
            args: "{\"message\":\"hello remote\"}".to_string(),
        },
        MockTurn::Text("REMOTE-ANSWER-ACCEPTED".to_string()),
    ]);
    let creds = dir.join("credentials.env");
    write_creds(&creds, &mock.base_url);
    let local_proj = dir.join("local-proj");
    let agents_dir = local_proj.join(".wisp-chat").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join("weather.md"),
        format!(
            "# weather\n> @remote: {{\"url\":\"http://{}\",\"description\":\"Answers weather questions.\",\"auth_env\":\"WISP_TEST_REMOTE_E2E_TOKEN\",\"timeout_ms\":15000}}\n",
            remote.addr
        ),
    )
    .expect("remote agent declaration writes");
    let state = dir.join("web-state");
    let session_root = dir.join("local-session");
    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.current_dir(&local_proj);
    cmd.env("WISP_TEST_REMOTE_E2E_TOKEN", &remote.token);
    cmd.args([
        "exec",
        "--format",
        "final-json",
        "--session-root",
        session_root.to_str().expect("utf-8 session root"),
        "--",
        "ask the remote weather agent",
    ]);
    let output = cmd.output().expect("wisp exec runs");
    assert!(
        output.status.success(),
        "exec failed: {}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let result = parse_json(stdout.trim().as_bytes()).expect("exec final-json");
    assert_eq!(
        str_field(&result, "outcome"),
        Some("completed"),
        "{result:?}"
    );
    assert_eq!(
        str_field(&result, "reply"),
        Some("REMOTE-ANSWER-ACCEPTED"),
        "{result:?}"
    );
    let requests = mock.wait_requests(2);
    assert!(
        requests
            .iter()
            .any(|request| request.contains("demo: echo: hello remote")),
        "the remote tool result reached the parent model: {requests:?}"
    );
}

fn a2a_rpc(serve: &Serve, body: &str) -> Response {
    let bearer = format!("Bearer {}", serve.token);
    request(
        serve,
        "POST",
        "/eve/v1/a2a",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("A2A-Version", "1.0"),
        ],
        Some(body),
    )
}

fn a2a_error_code(value: &JVal) -> i64 {
    value
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(|code| match code {
            JVal::Int(number) => Some(*number),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no JSON-RPC error code: {value:?}"))
}

fn a2a_task(value: &JVal) -> &JVal {
    value
        .get("result")
        .and_then(|result| result.get("task"))
        .unwrap_or_else(|| panic!("no result.task: {value:?}"))
}

fn a2a_state(task: &JVal) -> &str {
    task.get("status")
        .and_then(|status| str_field(status, "state"))
        .unwrap_or_else(|| panic!("no task status.state: {task:?}"))
}

fn a2a_artifact_text(task: &JVal) -> String {
    let Some(JVal::Arr(artifacts)) = task.get("artifacts") else {
        panic!("no task artifacts: {task:?}");
    };
    let Some(parts) = artifacts.first().and_then(|artifact| artifact.get("parts")) else {
        panic!("no artifact parts: {task:?}");
    };
    let JVal::Arr(parts) = parts else {
        panic!("artifact parts is not an array: {task:?}");
    };
    let Some(part) = parts.first() else {
        panic!("artifact has no parts: {task:?}");
    };
    str_field(part, "text")
        .unwrap_or_else(|| panic!("artifact part has no text: {task:?}"))
        .to_string()
}

#[test]
fn a2a_agent_card_is_served_publicly_without_secrets() {
    let scratch = Scratch::new("a2a-card");
    let dir = scratch.path();
    let proj = dir.join("card-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let card = request(
        &serve,
        "GET",
        "/.well-known/agent-card.json",
        &[("Host", serve.addr.as_str())],
        None,
    );
    assert_eq!(card.status, 200, "card body: {:?}", card.body);
    assert_eq!(
        card.headers.get("content-type").map(String::as_str),
        Some("application/json")
    );
    assert!(
        !card.body.contains(&serve.token),
        "agent card leaks the bearer token"
    );
    let root_text = serve.root.to_str().expect("utf-8 root");
    assert!(
        !card.body.contains(root_text),
        "agent card leaks the project path"
    );

    let json = card.json();
    assert_eq!(str_field(&json, "name"), Some("card-project"));
    assert_eq!(
        str_field(&json, "version"),
        Some(env!("CARGO_PKG_VERSION")),
        "the card reports the running wisp version"
    );
    let Some(JVal::Arr(interfaces)) = json.get("supportedInterfaces") else {
        panic!("no supportedInterfaces: {:?}", card.body);
    };
    assert_eq!(interfaces.len(), 1);
    let expected_url = format!("http://{}/eve/v1/a2a", serve.addr);
    assert_eq!(
        str_field(&interfaces[0], "url"),
        Some(expected_url.as_str())
    );
    assert_eq!(
        str_field(&interfaces[0], "protocolBinding"),
        Some("JSONRPC")
    );
    assert_eq!(str_field(&interfaces[0], "protocolVersion"), Some("1.0"));
    let capabilities = json.get("capabilities").expect("capabilities");
    assert_eq!(bool_field(capabilities, "streaming"), Some(false));
    assert_eq!(bool_field(capabilities, "pushNotifications"), Some(false));
    assert_eq!(bool_field(capabilities, "extendedAgentCard"), Some(false));
    for key in ["defaultInputModes", "defaultOutputModes"] {
        let Some(JVal::Arr(modes)) = json.get(key) else {
            panic!("no {key}: {:?}", card.body);
        };
        assert_eq!(modes.len(), 1);
        assert_eq!(modes[0].as_str(), Some("text/plain"));
    }
    let Some(JVal::Arr(skills)) = json.get("skills") else {
        panic!("no skills: {:?}", card.body);
    };
    assert_eq!(skills.len(), 1, "no agent briefs means one project skill");
    assert_eq!(str_field(&skills[0], "id"), Some("session"));
    assert_eq!(str_field(&skills[0], "name"), Some("card-project"));
    assert!(str_field(&skills[0], "description").is_some());
    assert!(matches!(skills[0].get("tags"), Some(JVal::Arr(tags)) if tags.len() == 2));

    let bearer = format!("Bearer {}", serve.token);
    let refused = request(
        &serve,
        "POST",
        "/.well-known/agent-card.json",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
        ],
        Some("{}"),
    );
    assert_eq!(refused.status, 405, "the card route is GET only");
}

#[test]
fn a2a_agent_card_lists_project_agent_briefs_as_skills() {
    let scratch = Scratch::new("a2a-card-skills");
    let dir = scratch.path();
    let proj = dir.join("skills-project");
    let agents = proj.join(".wisp-chat").join("agents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(
        agents.join("auditor.md"),
        "# auditor\n> Audits a diff for regressions.\n---\nAudit the diff.\n",
    )
    .unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );
    let card = request(
        &serve,
        "GET",
        "/.well-known/agent-card.json",
        &[("Host", serve.addr.as_str())],
        None,
    );
    let json = expect_status(&card, 200);
    let Some(JVal::Arr(skills)) = json.get("skills") else {
        panic!("no skills: {:?}", card.body);
    };
    assert_eq!(skills.len(), 1);
    assert_eq!(str_field(&skills[0], "id"), Some("auditor"));
    assert_eq!(str_field(&skills[0], "name"), Some("auditor"));
    assert_eq!(
        str_field(&skills[0], "description"),
        Some("Audits a diff for regressions.")
    );
}

#[test]
fn a2a_send_message_creates_a_session_context_and_completes_with_a_reply() {
    let scratch = Scratch::new("a2a-send");
    let dir = scratch.path();
    let proj = dir.join("send-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let denied = request(
        &serve,
        "POST",
        "/eve/v1/a2a",
        &[
            ("Host", serve.addr.as_str()),
            ("Content-Type", "application/json"),
            ("A2A-Version", "1.0"),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"GetTask","params":{"id":"chat:t1"}}"#),
    );
    assert_eq!(denied.status, 401, "unauth body: {:?}", denied.body);
    assert_eq!(
        denied.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );

    let response = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{"message":{"messageId":"m-1","role":"ROLE_USER","parts":[{"text":"hello a2a"}]}}}"#,
    );
    assert_eq!(response.status, 200, "send body: {:?}", response.body);
    let value = response.json();
    assert_eq!(str_field(&value, "jsonrpc"), Some("2.0"));
    assert!(matches!(value.get("id"), Some(JVal::Int(1))));
    let task = a2a_task(&value);
    assert_eq!(str_field(task, "id"), Some("chat:t1"));
    assert_eq!(str_field(task, "contextId"), Some("chat"));
    assert_eq!(a2a_state(task), "TASK_STATE_COMPLETED");
    assert_eq!(
        a2a_artifact_text(task),
        "demo: echo: hello a2a (no model called)"
    );
    let root = serve.root.clone();
    assert!(
        root.join(".wisp-chat").join("segments").is_dir(),
        "the send created the durable session journal"
    );
}

#[test]
fn a2a_follow_up_send_with_the_same_context_continues_the_same_session() {
    let scratch = Scratch::new("a2a-follow-up");
    let dir = scratch.path();
    let proj = dir.join("follow-up-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let first = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{"message":{"messageId":"m-1","role":"ROLE_USER","parts":[{"text":"first turn"}]}}}"#,
    );
    let first = first.json();
    let first_task = a2a_task(&first).clone();
    assert_eq!(str_field(&first_task, "id"), Some("chat:t1"));
    assert_eq!(a2a_state(&first_task), "TASK_STATE_COMPLETED");

    let second = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":2,"method":"SendMessage","params":{"message":{"messageId":"m-2","role":"ROLE_USER","contextId":"chat","parts":[{"text":"second turn"}]}}}"#,
    );
    assert_eq!(second.status, 200, "send body: {:?}", second.body);
    let second = second.json();
    let task = a2a_task(&second);
    assert_eq!(str_field(task, "id"), Some("chat:t2"));
    assert_eq!(str_field(task, "contextId"), Some("chat"));
    assert_eq!(a2a_state(task), "TASK_STATE_COMPLETED");
    assert_eq!(
        a2a_artifact_text(task),
        "demo: echo: second turn (no model called)"
    );

    let events = session_events(&serve, "chat");
    assert!(events
        .iter()
        .any(|event| event.kind == "custom" && event.text == "eve/chat-user-v0\nfirst turn"));
    assert!(events
        .iter()
        .any(|event| event.kind == "custom" && event.text == "eve/chat-user-v0\nsecond turn"));
    assert!(
        !proj.join(".wisp-chat-1").exists(),
        "the follow-up reused the context session instead of creating another"
    );
}

#[test]
fn a2a_get_task_reads_terminal_state_from_the_journal_and_unknown_ids_error() {
    let scratch = Scratch::new("a2a-get");
    let dir = scratch.path();
    let proj = dir.join("get-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );
    let sent = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{"message":{"messageId":"m-1","role":"ROLE_USER","parts":[{"text":"read me back"}]}}}"#,
    );
    let sent = sent.json();
    let task_id = str_field(a2a_task(&sent), "id")
        .expect("task id")
        .to_string();

    let got = a2a_rpc(
        &serve,
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"GetTask","params":{{"id":"{task_id}","historyLength":10}}}}"#
        ),
    );
    assert_eq!(got.status, 200, "get body: {:?}", got.body);
    let value = got.json();
    let task = value
        .get("result")
        .unwrap_or_else(|| panic!("no result: {value:?}"));
    assert_eq!(str_field(task, "id"), Some(task_id.as_str()));
    assert_eq!(str_field(task, "contextId"), Some("chat"));
    assert_eq!(a2a_state(task), "TASK_STATE_COMPLETED");
    assert_eq!(
        a2a_artifact_text(task),
        "demo: echo: read me back (no model called)"
    );
    assert!(str_field(task, "history").is_none(), "v0 omits history");

    let missing = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":3,"method":"GetTask","params":{"id":"chat:t99"}}"#,
    );
    assert_eq!(missing.status, 200);
    let missing = missing.json();
    assert_eq!(a2a_error_code(&missing), -32001);
    assert!(missing.get("result").is_none());

    let bearer = format!("Bearer {}", serve.token);
    let unversioned = request(
        &serve,
        "POST",
        "/eve/v1/a2a",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(&format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"GetTask","params":{{"id":"{task_id}"}}}}"#
        )),
    );
    assert_eq!(unversioned.status, 200);
    assert_eq!(a2a_error_code(&unversioned.json()), -32009);

    let unknown_method = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":5,"method":"NoSuchMethod","params":{}}"#,
    );
    assert_eq!(a2a_error_code(&unknown_method.json()), -32601);
    let streaming = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":6,"method":"SendStreamingMessage","params":{}}"#,
    );
    assert_eq!(a2a_error_code(&streaming.json()), -32004);
    let push = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":7,"method":"CreateTaskPushNotificationConfig","params":{}}"#,
    );
    assert_eq!(a2a_error_code(&push.json()), -32003);
    let non_text = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":8,"method":"SendMessage","params":{"message":{"messageId":"m-8","role":"ROLE_USER","contextId":"chat","parts":[{"data":{"x":1}}]}}}"#,
    );
    assert_eq!(a2a_error_code(&non_text.json()), -32005);
    let unknown_context = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":9,"method":"SendMessage","params":{"message":{"messageId":"m-9","role":"ROLE_USER","contextId":"ghost","parts":[{"text":"boo"}]}}}"#,
    );
    assert_eq!(a2a_error_code(&unknown_context.json()), -32602);
    let no_immediate = a2a_rpc(
        &serve,
        &format!(
            r#"{{"jsonrpc":"2.0","id":10,"method":"SendMessage","params":{{"message":{{"messageId":"m-10","role":"ROLE_USER","taskId":"{task_id}","parts":[{{"text":"again"}}]}}}}}}"#
        ),
    );
    assert_eq!(a2a_error_code(&no_immediate.json()), -32004);
}

#[test]
fn a2a_cancel_task_stops_an_in_flight_turn() {
    let scratch = Scratch::new("a2a-cancel");
    let dir = scratch.path();
    let proj = dir.join("cancel-project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::Drip {
            text: "SLOW-STREAM-".repeat(8),
            delay_ms: 25,
        },
        MockTurn::Text("AFTER-CANCEL".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let started = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"SendMessage","params":{"message":{"messageId":"m-1","role":"ROLE_USER","parts":[{"text":"slow prompt"}]},"configuration":{"returnImmediately":true}}}"#,
    );
    assert_eq!(started.status, 200, "send body: {:?}", started.body);
    let started = started.json();
    let task = a2a_task(&started);
    let task_id = str_field(task, "id").expect("task id").to_string();
    assert_eq!(task_id, "chat:t1");
    assert!(
        matches!(
            a2a_state(task),
            "TASK_STATE_SUBMITTED" | "TASK_STATE_WORKING"
        ),
        "a non-blocking send returns an in-progress task: {task:?}"
    );
    let _ = mock.wait_requests(1);

    let busy = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":2,"method":"SendMessage","params":{"message":{"messageId":"m-2","role":"ROLE_USER","contextId":"chat","parts":[{"text":"parallel"}]}}}"#,
    );
    assert_eq!(a2a_error_code(&busy.json()), -32004);

    let cancel_started = Instant::now();
    let cancelled = a2a_rpc(
        &serve,
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"CancelTask","params":{{"id":"{task_id}"}}}}"#
        ),
    );
    assert!(
        cancel_started.elapsed() < Duration::from_secs(10),
        "cancel waits for the child, bounded"
    );
    assert_eq!(cancelled.status, 200, "cancel body: {:?}", cancelled.body);
    let cancelled = cancelled.json();
    let cancelled_task = cancelled
        .get("result")
        .unwrap_or_else(|| panic!("no CancelTask result: {cancelled:?}"));
    assert_eq!(
        a2a_state(cancelled_task),
        "TASK_STATE_CANCELED",
        "cancel body: {cancelled:?}"
    );

    let got = a2a_rpc(
        &serve,
        &format!(r#"{{"jsonrpc":"2.0","id":4,"method":"GetTask","params":{{"id":"{task_id}"}}}}"#),
    );
    let got = got.json();
    let got_task = got
        .get("result")
        .unwrap_or_else(|| panic!("no GetTask result: {got:?}"));
    assert_eq!(a2a_state(got_task), "TASK_STATE_CANCELED");

    let again = a2a_rpc(
        &serve,
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"CancelTask","params":{{"id":"{task_id}"}}}}"#
        ),
    );
    assert_eq!(a2a_error_code(&again.json()), -32002);

    let sent = a2a_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":6,"method":"SendMessage","params":{"message":{"messageId":"m-6","role":"ROLE_USER","contextId":"chat","parts":[{"text":"after cancel"}]}}}"#,
    );
    let sent = sent.json();
    let task = a2a_task(&sent);
    assert_eq!(str_field(task, "id"), Some("chat:t2"));
    assert_eq!(a2a_state(task), "TASK_STATE_COMPLETED");
    assert_eq!(a2a_artifact_text(task), "AFTER-CANCEL");
}

fn mcp_rpc(serve: &Serve, body: &str) -> Response {
    let bearer = format!("Bearer {}", serve.token);
    request(
        serve,
        "POST",
        "/eve/v1/mcp",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
            ("Content-Type", "application/json"),
            ("Accept", "application/json, text/event-stream"),
        ],
        Some(body),
    )
}

fn mcp_tool_call(serve: &Serve, id: u64, tool: &str, arguments: &str) -> Response {
    mcp_rpc(
        serve,
        &format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{tool}","arguments":{arguments}}}}}"#
        ),
    )
}

fn mcp_error_code(value: &JVal) -> i64 {
    value
        .get("error")
        .and_then(|error| error.get("code"))
        .and_then(|code| match code {
            JVal::Int(number) => Some(*number),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no JSON-RPC error code: {value:?}"))
}

fn mcp_structured(value: &JVal) -> &JVal {
    value
        .get("result")
        .and_then(|result| result.get("structuredContent"))
        .unwrap_or_else(|| panic!("no result.structuredContent: {value:?}"))
}

fn mcp_is_error(value: &JVal) -> bool {
    value
        .get("result")
        .and_then(|result| bool_field(result, "isError"))
        .unwrap_or_else(|| panic!("no result.isError: {value:?}"))
}

fn mcp_tool_error_code(value: &JVal) -> &str {
    mcp_structured(value)
        .get("error")
        .and_then(|error| str_field(error, "code"))
        .unwrap_or_else(|| panic!("no tool error code: {value:?}"))
}

fn mcp_tool_error_retryable(value: &JVal) -> Option<bool> {
    mcp_structured(value)
        .get("error")
        .and_then(|error| bool_field(error, "retryable"))
}

fn mcp_wait_for_settled(serve: &Serve, invocation: &str) -> JVal {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let response = mcp_tool_call(
            serve,
            99,
            "agent_get",
            &format!(r#"{{"invocationId":"{invocation}"}}"#),
        );
        assert_eq!(response.status, 200, "get body: {:?}", response.body);
        let value = response.json();
        let invocation_value = mcp_structured(&value).clone();
        let status = str_field(&invocation_value, "status")
            .unwrap_or_else(|| panic!("no invocation status: {invocation_value:?}"))
            .to_string();
        if matches!(status.as_str(), "completed" | "failed" | "cancelled") {
            return invocation_value;
        }
        assert!(
            Instant::now() < deadline,
            "invocation {invocation} never settled: {invocation_value:?}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn mcp_initialize_handshake_negotiates_protocol_and_advertises_tools() {
    let scratch = Scratch::new("mcp-init");
    let dir = scratch.path();
    let proj = dir.join("init-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let init = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#,
    );
    assert_eq!(init.status, 200, "init body: {:?}", init.body);
    let value = init.json();
    assert_eq!(str_field(&value, "jsonrpc"), Some("2.0"));
    assert!(matches!(value.get("id"), Some(JVal::Int(1))));
    let result = value
        .get("result")
        .unwrap_or_else(|| panic!("no initialize result: {value:?}"));
    assert_eq!(str_field(result, "protocolVersion"), Some("2025-03-26"));
    let capabilities = result.get("capabilities").expect("capabilities");
    assert!(matches!(capabilities.get("tools"), Some(JVal::Obj(_))));
    assert!(capabilities.get("resources").is_none());
    assert!(capabilities.get("prompts").is_none());
    let info = result.get("serverInfo").expect("serverInfo");
    assert_eq!(str_field(info, "name"), Some("wisp"));
    assert_eq!(str_field(info, "version"), Some(env!("CARGO_PKG_VERSION")));
    let instructions = str_field(result, "instructions").expect("instructions");
    for tool in ["agent_start", "agent_get", "agent_update", "agent_cancel"] {
        assert!(
            instructions.contains(tool),
            "instructions mention {tool}: {instructions}"
        );
    }

    let other = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"1999-01-01"}}"#,
    );
    let other = other.json();
    assert_eq!(
        str_field(other.get("result").expect("result"), "protocolVersion"),
        Some("2025-11-25"),
        "an unsupported version answers the newest supported version"
    );

    let unversioned = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":3,"method":"initialize","params":{}}"#,
    );
    assert_eq!(mcp_error_code(&unversioned.json()), -32602);

    let ping = mcp_rpc(&serve, r#"{"jsonrpc":"2.0","id":4,"method":"ping"}"#);
    let ping = ping.json();
    assert!(matches!(ping.get("result"), Some(JVal::Obj(pairs)) if pairs.is_empty()));

    let initialized = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
    );
    assert_eq!(
        initialized.status, 202,
        "notification body: {:?}",
        initialized.body
    );
    assert!(
        initialized.body.is_empty(),
        "notification has no body: {:?}",
        initialized.body
    );
}

#[test]
fn mcp_tools_list_returns_the_four_agent_tools_with_schemas() {
    let scratch = Scratch::new("mcp-tools");
    let dir = scratch.path();
    let proj = dir.join("tools-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let listed = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":1,"method":"tools/list","params":{}}"#,
    );
    assert_eq!(listed.status, 200, "list body: {:?}", listed.body);
    let value = listed.json();
    assert!(value.get("error").is_none(), "no JSON-RPC error: {value:?}");
    let Some(JVal::Arr(tools)) = value.get("result").and_then(|result| result.get("tools")) else {
        panic!("no result.tools: {value:?}");
    };
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| str_field(tool, "name"))
        .collect();
    assert_eq!(
        names,
        vec!["agent_start", "agent_get", "agent_update", "agent_cancel"]
    );

    let required = |name: &str| -> Vec<String> {
        let tool = tools
            .iter()
            .find(|tool| str_field(tool, "name") == Some(name))
            .unwrap_or_else(|| panic!("tool {name} missing"));
        assert!(
            str_field(tool, "description").is_some_and(|text| !text.is_empty()),
            "tool {name} has a description"
        );
        let schema = tool
            .get("inputSchema")
            .unwrap_or_else(|| panic!("tool {name} has no inputSchema"));
        assert_eq!(str_field(schema, "type"), Some("object"));
        let Some(JVal::Obj(props)) = schema.get("properties") else {
            panic!("tool {name} has no properties: {schema:?}");
        };
        let Some(JVal::Arr(required)) = schema.get("required") else {
            panic!("tool {name} has no required list: {schema:?}");
        };
        let names: Vec<String> = required
            .iter()
            .filter_map(|field| field.as_str().map(str::to_string))
            .collect();
        for key in &names {
            assert!(
                props.iter().any(|(prop, _)| prop == key),
                "tool {name} schema lacks property {key}"
            );
        }
        names
    };
    assert_eq!(required("agent_start"), vec!["message".to_string()]);
    assert_eq!(required("agent_get"), vec!["invocationId".to_string()]);
    assert_eq!(
        required("agent_update"),
        vec!["invocationId".to_string(), "message".to_string()]
    );
    assert_eq!(required("agent_cancel"), vec!["invocationId".to_string()]);
}

#[test]
fn mcp_agent_start_creates_a_session_and_a_task_and_agent_get_reports_the_result() {
    let scratch = Scratch::new("mcp-start");
    let dir = scratch.path();
    let proj = dir.join("start-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let started = mcp_tool_call(&serve, 1, "agent_start", r#"{"message":"hello mcp"}"#);
    assert_eq!(started.status, 200, "start body: {:?}", started.body);
    let value = started.json();
    assert_eq!(mcp_is_error(&value), false);
    let invocation = mcp_structured(&value).clone();
    assert_eq!(str_field(&invocation, "invocationId"), Some("chat:t1"));
    assert_eq!(str_field(&invocation, "sessionId"), Some("chat"));
    assert!(
        matches!(
            str_field(&invocation, "status"),
            Some("working" | "completed")
        ),
        "agent_start returns immediately with the invocation's status: {invocation:?}"
    );
    let Some(JVal::Arr(content)) = value.get("result").and_then(|result| result.get("content"))
    else {
        panic!("no result.content: {value:?}");
    };
    assert_eq!(content.len(), 1);
    assert_eq!(str_field(&content[0], "type"), Some("text"));
    let text = str_field(&content[0], "text").expect("text content");
    assert!(
        text.contains("chat:t1"),
        "the text block carries the serialized invocation: {text}"
    );

    let done = mcp_wait_for_settled(&serve, "chat:t1");
    assert_eq!(str_field(&done, "invocationId"), Some("chat:t1"));
    assert_eq!(str_field(&done, "sessionId"), Some("chat"));
    assert_eq!(str_field(&done, "status"), Some("completed"));
    assert_eq!(
        str_field(&done, "result"),
        Some("demo: echo: hello mcp (no model called)")
    );
    assert!(done.get("error").is_none());
    assert!(
        serve.root.join(".wisp-chat").join("segments").is_dir(),
        "agent_start created the durable session journal"
    );
}

#[test]
fn mcp_agent_update_continues_the_same_session() {
    let scratch = Scratch::new("mcp-update");
    let dir = scratch.path();
    let proj = dir.join("update-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let first = mcp_tool_call(&serve, 1, "agent_start", r#"{"message":"first turn"}"#);
    let first = first.json();
    assert_eq!(mcp_is_error(&first), false);
    assert_eq!(
        str_field(mcp_structured(&first), "invocationId"),
        Some("chat:t1")
    );
    let first_done = mcp_wait_for_settled(&serve, "chat:t1");
    assert_eq!(str_field(&first_done, "status"), Some("completed"));

    let updated = mcp_tool_call(
        &serve,
        2,
        "agent_update",
        r#"{"invocationId":"chat:t1","message":"second turn"}"#,
    );
    assert_eq!(updated.status, 200, "update body: {:?}", updated.body);
    let value = updated.json();
    assert_eq!(mcp_is_error(&value), false);
    let invocation = mcp_structured(&value).clone();
    assert_eq!(str_field(&invocation, "invocationId"), Some("chat:t2"));
    assert_eq!(str_field(&invocation, "sessionId"), Some("chat"));

    let done = mcp_wait_for_settled(&serve, "chat:t2");
    assert_eq!(str_field(&done, "status"), Some("completed"));
    assert_eq!(
        str_field(&done, "result"),
        Some("demo: echo: second turn (no model called)")
    );

    let events = session_events(&serve, "chat");
    assert!(events
        .iter()
        .any(|event| event.kind == "custom" && event.text == "eve/chat-user-v0\nfirst turn"));
    assert!(events
        .iter()
        .any(|event| event.kind == "custom" && event.text == "eve/chat-user-v0\nsecond turn"));
    assert!(
        !proj.join(".wisp-chat-1").exists(),
        "the follow-up reused the session instead of creating another"
    );
}

#[test]
fn mcp_agent_cancel_stops_a_slow_turn() {
    let scratch = Scratch::new("mcp-cancel");
    let dir = scratch.path();
    let proj = dir.join("cancel-project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::Drip {
            text: "SLOW-STREAM-".repeat(8),
            delay_ms: 25,
        },
        MockTurn::Text("AFTER-CANCEL".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let started = mcp_tool_call(&serve, 1, "agent_start", r#"{"message":"slow prompt"}"#);
    assert_eq!(started.status, 200, "start body: {:?}", started.body);
    let started = started.json();
    assert_eq!(mcp_is_error(&started), false);
    let invocation_id = str_field(mcp_structured(&started), "invocationId")
        .expect("invocation id")
        .to_string();
    assert_eq!(invocation_id, "chat:t1");
    let _ = mock.wait_requests(1);

    let busy = mcp_tool_call(
        &serve,
        2,
        "agent_update",
        r#"{"invocationId":"chat:t1","message":"parallel"}"#,
    );
    let busy = busy.json();
    assert_eq!(mcp_is_error(&busy), true);
    assert_eq!(mcp_tool_error_code(&busy), "conflict");
    assert_eq!(mcp_tool_error_retryable(&busy), Some(true));

    let cancel_started = Instant::now();
    let cancelled = mcp_tool_call(&serve, 3, "agent_cancel", r#"{"invocationId":"chat:t1"}"#);
    assert!(
        cancel_started.elapsed() < Duration::from_secs(10),
        "cancel waits for the child, bounded"
    );
    assert_eq!(cancelled.status, 200, "cancel body: {:?}", cancelled.body);
    let cancelled = cancelled.json();
    assert_eq!(mcp_is_error(&cancelled), false);
    assert_eq!(
        str_field(mcp_structured(&cancelled), "status"),
        Some("cancelled"),
        "cancel body: {cancelled:?}"
    );

    let got = mcp_tool_call(&serve, 4, "agent_get", r#"{"invocationId":"chat:t1"}"#);
    let got = got.json();
    assert_eq!(mcp_is_error(&got), false);
    assert_eq!(str_field(mcp_structured(&got), "status"), Some("cancelled"));

    let again = mcp_tool_call(&serve, 5, "agent_cancel", r#"{"invocationId":"chat:t1"}"#);
    let again = again.json();
    assert_eq!(mcp_is_error(&again), true);
    assert_eq!(mcp_tool_error_code(&again), "conflict");
    assert_eq!(mcp_tool_error_retryable(&again), Some(false));

    let updated = mcp_tool_call(
        &serve,
        6,
        "agent_update",
        r#"{"invocationId":"chat:t1","message":"after cancel"}"#,
    );
    let updated = updated.json();
    assert_eq!(mcp_is_error(&updated), false);
    assert_eq!(
        str_field(mcp_structured(&updated), "invocationId"),
        Some("chat:t2")
    );
    let done = mcp_wait_for_settled(&serve, "chat:t2");
    assert_eq!(str_field(&done, "status"), Some("completed"));
    assert_eq!(str_field(&done, "result"), Some("AFTER-CANCEL"));
}

#[test]
fn mcp_unauthenticated_request_returns_401_with_a_jsonrpc_error() {
    let scratch = Scratch::new("mcp-401");
    let dir = scratch.path();
    let proj = dir.join("auth-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let denied = request(
        &serve,
        "POST",
        "/eve/v1/mcp",
        &[
            ("Host", serve.addr.as_str()),
            ("Content-Type", "application/json"),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
    );
    assert_eq!(denied.status, 401, "unauth body: {:?}", denied.body);
    assert_eq!(
        denied.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );
    let value = denied.json();
    assert_eq!(str_field(&value, "jsonrpc"), Some("2.0"));
    assert!(matches!(value.get("id"), Some(JVal::Null)));
    assert_eq!(mcp_error_code(&value), -32001);
    assert!(value.get("result").is_none());
    assert!(
        !denied.body.contains(&serve.token),
        "the auth error does not echo the bearer token"
    );
}

#[test]
fn mcp_error_shapes_follow_jsonrpc_and_tool_errors() {
    let scratch = Scratch::new("mcp-errors");
    let dir = scratch.path();
    let proj = dir.join("errors-project");
    std::fs::create_dir_all(&proj).unwrap();
    let serve = start_serve(
        dir,
        &proj,
        &dir.join("creds.env"),
        &dir.join("web-state"),
        true,
    );

    let malformed = mcp_rpc(&serve, "{not json");
    assert_eq!(
        malformed.status, 200,
        "malformed body: {:?}",
        malformed.body
    );
    assert_eq!(mcp_error_code(&malformed.json()), -32700);

    let bearer = format!("Bearer {}", serve.token);
    let non_json = request(
        &serve,
        "POST",
        "/eve/v1/mcp",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", bearer.as_str()),
            ("Content-Type", "text/plain"),
        ],
        Some(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#),
    );
    assert_eq!(non_json.status, 200, "non-JSON body: {:?}", non_json.body);
    assert_eq!(mcp_error_code(&non_json.json()), -32600);

    let unknown_method = mcp_rpc(
        &serve,
        r#"{"jsonrpc":"2.0","id":2,"method":"resources/list"}"#,
    );
    assert_eq!(mcp_error_code(&unknown_method.json()), -32601);

    let unknown_tool = mcp_tool_call(&serve, 3, "agent_delete", "{}");
    assert_eq!(mcp_error_code(&unknown_tool.json()), -32602);

    let missing_arg = mcp_tool_call(&serve, 4, "agent_start", "{}");
    assert_eq!(mcp_error_code(&missing_arg.json()), -32602);

    let unknown_invocation =
        mcp_tool_call(&serve, 5, "agent_get", r#"{"invocationId":"chat:t99"}"#);
    let unknown_invocation = unknown_invocation.json();
    assert_eq!(mcp_is_error(&unknown_invocation), true);
    assert_eq!(mcp_tool_error_code(&unknown_invocation), "not_found");
    assert_eq!(mcp_tool_error_retryable(&unknown_invocation), Some(false));

    let bad_id = mcp_tool_call(&serve, 6, "agent_get", r#"{"invocationId":"not-a-task"}"#);
    let bad_id = bad_id.json();
    assert_eq!(mcp_is_error(&bad_id), true);
    assert_eq!(mcp_tool_error_code(&bad_id), "not_found");

    let slash = mcp_tool_call(&serve, 7, "agent_start", r#"{"message":"/compact"}"#);
    let slash = slash.json();
    assert_eq!(mcp_is_error(&slash), true);
    assert_eq!(mcp_tool_error_code(&slash), "invalid_input");
    assert_eq!(mcp_tool_error_retryable(&slash), Some(false));

    let wrong_method = api(&serve, "GET", "/eve/v1/mcp", None);
    assert_eq!(
        wrong_method.status, 405,
        "GET body: {:?}",
        wrong_method.body
    );
}

fn write_user_config(dir: &Path, text: &str) {
    let path = dir.join("config");
    std::fs::write(&path, text).expect("write user config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .expect("config is 0600");
    }
}

fn wait_for_park(root: &Path, session: &str, method: &str) -> String {
    let outbox = root.join(corelib::inbox::UI_FILE);
    let prefix = format!("{method}\n");
    wait_until(Duration::from_secs(30), "parked ui request", || {
        let (requests, _) = corelib::inbox::read_ui_from(&outbox, 0).ok()?;
        requests
            .iter()
            .find(|request| request.session == session && request.text.starts_with(&prefix))
            .map(|request| request.token.clone())
    })
}

#[test]
fn answer_route_refuses_unknown_stale_foreign_and_malformed_requests() {
    let scratch = Scratch::new("answer-refuse");
    let dir = scratch.path();
    let proj = dir.join("proj");
    let session_root = proj.join(".wisp-chat");
    std::fs::create_dir_all(&session_root).unwrap();
    let outbox = session_root.join(corelib::inbox::UI_FILE);
    for (token, session, text) in [
        ("q-stale", "chat", "confirm\nrun `cargo test`?"),
        ("q-foreign", "other", "confirm\nforeign question"),
        ("q-notice", "chat", "notify\njust a notice"),
    ] {
        corelib::inbox::append_ui(
            &outbox,
            &corelib::inbox::InboxMessage {
                token: token.to_string(),
                session: session.to_string(),
                text: text.to_string(),
            },
        )
        .expect("outbox append");
    }
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);

    let path = "/eve/v1/session/chat/answer";
    let missing_auth = request(
        &serve,
        "POST",
        path,
        &[("Host", serve.addr.as_str())],
        Some(r#"{"qid":"q-stale","answer":"y"}"#),
    );
    expect_error(&missing_auth, 401, "unauthorized");
    expect_error(&api(&serve, "GET", path, None), 405, "method_not_allowed");
    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat-9/answer",
            Some(r#"{"qid":"q-stale","answer":"y"}"#),
        ),
        404,
        "session_not_found",
    );

    let missing_qid = expect_error(
        &api(&serve, "POST", path, Some("{}")),
        400,
        "invalid_request",
    );
    assert!(
        str_field(&missing_qid, "error")
            .unwrap_or("")
            .contains("qid is required"),
        "error names the missing field: {missing_qid:?}"
    );
    let missing_answer = expect_error(
        &api(&serve, "POST", path, Some(r#"{"qid":"q-stale"}"#)),
        400,
        "invalid_request",
    );
    assert!(
        str_field(&missing_answer, "error")
            .unwrap_or("")
            .contains("answer is required"),
        "error names the missing field: {missing_answer:?}"
    );
    let unknown_field = expect_error(
        &api(
            &serve,
            "POST",
            path,
            Some(r#"{"qid":"q-stale","answer":"y","extra":1}"#),
        ),
        400,
        "invalid_request",
    );
    let unknown_error = str_field(&unknown_field, "error").unwrap_or("");
    assert!(
        unknown_error.contains("extra") && unknown_error.contains("qid, answer"),
        "error names the unknown and accepted fields: {unknown_field:?}"
    );
    expect_error(
        &api(
            &serve,
            "POST",
            path,
            Some(r#"{"qid":"q bad","answer":"y"}"#),
        ),
        400,
        "invalid_request",
    );
    for qid in ["q-unknown", "q-foreign", "q-notice", "q-stale"] {
        expect_error(
            &api(
                &serve,
                "POST",
                path,
                Some(&format!(r#"{{"qid":"{qid}","answer":"y"}}"#)),
            ),
            404,
            "question_not_found",
        );
    }
    assert!(
        !session_root.join(corelib::inbox::UI_ANSWER_FILE).exists(),
        "refused answers write nothing"
    );
}

#[test]
fn answer_route_settles_a_parked_confirm_and_the_turn_completes() {
    let scratch = Scratch::new("answer-confirm");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    write_user_config(dir, "policy.approval.tool/shell = always\n");
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::ToolCall {
            name: "tool/shell".to_string(),
            args: r#"{"command":"printf SERVE-APPROVED"}"#.to_string(),
        },
        MockTurn::Text("ANSWER-CONFIRM-DONE".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    let created = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session",
            Some(r#"{"message":"run the command"}"#),
        ),
        202,
    );
    assert_eq!(str_field(&created, "sessionId"), Some("chat"));
    let session_root = proj.join(".wisp-chat");
    let qid = wait_for_park(&session_root, "chat", "confirm");

    let refused = expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"maybe"}}"#)),
        ),
        400,
        "invalid_request",
    );
    assert!(
        str_field(&refused, "error")
            .unwrap_or("")
            .contains("y, yes, n, or no"),
        "the refusal names the consent words: {refused:?}"
    );
    assert!(
        !session_root.join(corelib::inbox::UI_ANSWER_FILE).exists(),
        "a refused word writes nothing"
    );

    let answered = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"yes"}}"#)),
        ),
        200,
    );
    assert_eq!(bool_field(&answered, "ok"), Some(true));
    assert_eq!(str_field(&answered, "sessionId"), Some("chat"));
    assert_eq!(str_field(&answered, "qid"), Some(qid.as_str()));
    assert_eq!(bool_field(&answered, "recorded"), Some(true));
    let answers_path = session_root.join(corelib::inbox::UI_ANSWER_FILE);
    let (answers, _) = corelib::inbox::read_ui_answers_from(&answers_path, 0).expect("answers");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].token, qid);
    assert_eq!(answers[0].session, "chat");
    assert_eq!(answers[0].text, "y");

    let repeat = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"no"}}"#)),
        ),
        200,
    );
    assert_eq!(bool_field(&repeat, "recorded"), Some(false));
    let (answers, _) = corelib::inbox::read_ui_answers_from(&answers_path, 0).expect("answers");
    assert_eq!(answers.len(), 1, "the first answer wins: {answers:?}");

    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "ANSWER-CONFIRM-DONE",
        "confirmed reply",
    );
    assert!(assistant_texts(&events).contains(&"ANSWER-CONFIRM-DONE".to_string()));
    let requests = mock.wait_requests(2);
    assert!(
        requests[1].contains("SERVE-APPROVED"),
        "the approved tool ran and its output reached the model: {}",
        requests[1]
    );

    let settled = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"y"}}"#)),
        ),
        200,
    );
    assert_eq!(bool_field(&settled, "recorded"), Some(false));
}

#[test]
fn answer_route_settles_a_parked_ask_question_with_answer_text() {
    let scratch = Scratch::new("answer-question");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    write_user_config(dir, "tools.builtins = ask_question\n");
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::ToolCall {
            name: "tool/ask_question".to_string(),
            args: r#"{"question":"Which branch?","options":[{"label":"main","description":"ship it"},{"label":"feature","description":"try it"}]}"#.to_string(),
        },
        MockTurn::Text("ANSWER-QUESTION-DONE".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);

    expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session",
            Some(r#"{"message":"ask me first"}"#),
        ),
        202,
    );
    let session_root = proj.join(".wisp-chat");
    let qid = wait_for_park(&session_root, "chat", "question");

    expect_error(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"   "}}"#)),
        ),
        400,
        "invalid_request",
    );
    let answered = expect_status(
        &api(
            &serve,
            "POST",
            "/eve/v1/session/chat/answer",
            Some(&format!(r#"{{"qid":"{qid}","answer":"  2  "}}"#)),
        ),
        200,
    );
    assert_eq!(bool_field(&answered, "recorded"), Some(true));
    let answers_path = session_root.join(corelib::inbox::UI_ANSWER_FILE);
    let (answers, _) = corelib::inbox::read_ui_answers_from(&answers_path, 0).expect("answers");
    assert_eq!(answers.len(), 1, "{answers:?}");
    assert_eq!(answers[0].token, qid);
    assert_eq!(answers[0].session, "chat");
    assert_eq!(answers[0].text, "2");

    let events = wait_for_event(
        &serve,
        "chat",
        |event| event.kind == "message" && event.text == "ANSWER-QUESTION-DONE",
        "question reply",
    );
    assert!(assistant_texts(&events).contains(&"ANSWER-QUESTION-DONE".to_string()));
    let requests = mock.wait_requests(2);
    assert!(
        requests[1].contains("feature"),
        "the answer text reached the model: {}",
        requests[1]
    );
}

fn b64url(bytes: &[u8]) -> String {
    corelib::b64_encode(bytes)
        .trim_end_matches('=')
        .replace('+', "-")
        .replace('/', "_")
}

fn test_now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0)
}

fn jwks_document(keys: &[(&str, [u8; share::PUBLIC_LEN])]) -> String {
    let entries: Vec<String> = keys
        .iter()
        .map(|(kid, public)| {
            format!(
                r#"{{"kty":"OKP","crv":"Ed25519","alg":"EdDSA","use":"sig","kid":"{kid}","x":"{}"}}"#,
                b64url(public)
            )
        })
        .collect();
    format!(r#"{{"keys":[{}]}}"#, entries.join(","))
}

fn jwt_token(key: &OperatorKey, header: &str, payload: &str) -> String {
    let header_segment = b64url(header.as_bytes());
    let payload_segment = b64url(payload.as_bytes());
    let signing_input = format!("{header_segment}.{payload_segment}");
    let signature = key.sign_bytes(signing_input.as_bytes()).expect("sign jwt");
    format!("{signing_input}.{}", b64url(&signature))
}

fn start_jwks_server(jwks: String, expected_path: String) -> (String, std::thread::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind jwks server");
    let addr = listener.local_addr().expect("jwks server address");
    let handle = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept jwks request");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("jwks read timeout");
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        loop {
            let read = stream.read(&mut chunk).expect("read jwks request");
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if buf.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let request = String::from_utf8_lossy(&buf).into_owned();
        let path = request
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .unwrap_or("")
            .to_string();
        assert_eq!(path, expected_path, "JWKS fetch path");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            jwks.len(),
            jwks
        );
        stream
            .write_all(response.as_bytes())
            .expect("write jwks response");
        let _ = stream.flush();
    });
    (format!("http://{addr}"), handle)
}

#[test]
fn default_serve_keeps_the_loopback_bearer_contract() {
    let scratch = Scratch::new("auth-default");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);

    let missing = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[("Host", serve.addr.as_str())],
        None,
    );
    let body = expect_error(&missing, 401, "unauthorized");
    assert_eq!(
        str_field(&body, "error"),
        Some("Missing or invalid bearer token")
    );
    assert_eq!(
        missing.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );
    let wrong = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", "Bearer wrong"),
        ],
        None,
    );
    expect_error(&wrong, 401, "unauthorized");
    expect_status(&api(&serve, "GET", "/eve/v1/info", None), 200);
    let health = request(
        &serve,
        "GET",
        "/eve/v1/health",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_status(&health, 200);
}

#[test]
fn http_basic_verifier_accepts_its_configured_secret_and_never_echoes_it() {
    let scratch = Scratch::new("auth-basic");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let password = "basic-secret-value-92";
    let serve = start_serve_with(
        dir,
        &proj,
        &creds,
        &state,
        true,
        &[
            "--auth",
            "httpBasic",
            "--auth-user-env",
            "WISP_TEST_BASIC_USER",
            "--auth-password-env",
            "WISP_TEST_BASIC_PASS",
        ],
        &[
            ("WISP_TEST_BASIC_USER", "operator"),
            ("WISP_TEST_BASIC_PASS", password),
        ],
    );
    let missing = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_error(&missing, 401, "unauthorized");
    assert!(
        missing
            .headers
            .get("www-authenticate")
            .is_some_and(|value| value.starts_with("Basic realm=")),
        "Basic challenge: {:?}",
        missing.headers
    );
    assert!(!missing.body.contains(password));

    let good = format!(
        "Basic {}",
        corelib::b64_encode(b"operator:basic-secret-value-92")
    );
    let accepted = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", good.as_str()),
        ],
        None,
    );
    expect_status(&accepted, 200);

    let wrong_password = format!("Basic {}", corelib::b64_encode(b"operator:wrong-password"));
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", wrong_password.as_str()),
        ],
        None,
    );
    let body = expect_error(&rejected, 401, "unauthorized");
    assert!(!rejected.body.contains(password));
    assert_ne!(str_field(&body, "code"), Some("ok"));

    let wrong_user = format!(
        "Basic {}",
        corelib::b64_encode(b"other:basic-secret-value-92")
    );
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", wrong_user.as_str()),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let malformed = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", "Basic !!!not-base64!!!"),
        ],
        None,
    );
    expect_error(&malformed, 401, "unauthorized");

    let bearer = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {}", serve.token).as_str()),
        ],
        None,
    );
    expect_error(&bearer, 401, "unauthorized");

    let health = request(
        &serve,
        "GET",
        "/eve/v1/health",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_status(&health, 200);
}

#[test]
fn http_basic_config_that_cannot_resolve_refuses_to_start_without_printing_secrets() {
    let scratch = Scratch::new("auth-basic-config");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let output = isolated_cmd(dir, &creds, &state)
        .args([
            "serve",
            proj.to_str().unwrap(),
            "--port",
            "0",
            "--auth",
            "httpBasic",
            "--auth-user-env",
            "WISP_TEST_ABSENT_USER",
            "--auth-password-env",
            "WISP_TEST_ABSENT_PASS",
        ])
        .env("WISP_TEST_ABSENT_USER", "present-secret-user")
        .env_remove("WISP_TEST_ABSENT_PASS")
        .output()
        .expect("serve config error");
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("WISP_TEST_ABSENT_PASS"),
        "names the missing env var: {stderr}"
    );
    assert!(!stderr.contains("present-secret-user"));
    assert!(String::from_utf8_lossy(&output.stdout).is_empty());

    let unknown = isolated_cmd(dir, &creds, &state)
        .args([
            "serve",
            proj.to_str().unwrap(),
            "--port",
            "0",
            "--auth",
            "nope",
        ])
        .output()
        .expect("unknown auth shape");
    assert_eq!(unknown.status.code(), Some(2), "{unknown:?}");
}

#[test]
fn placeholder_verifier_rejects_every_authenticated_route() {
    let scratch = Scratch::new("auth-placeholder");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve_with(
        dir,
        &proj,
        &creds,
        &state,
        true,
        &["--auth", "placeholder"],
        &[],
    );
    let with_loopback_token = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {}", serve.token).as_str()),
        ],
        None,
    );
    expect_error(&with_loopback_token, 401, "unauthorized");
    assert!(!with_loopback_token.headers.contains_key("www-authenticate"));

    let with_anything = request(
        &serve,
        "POST",
        "/eve/v1/session",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", "Bearer anything"),
        ],
        Some("{}"),
    );
    expect_error(&with_anything, 401, "unauthorized");

    let health = request(
        &serve,
        "GET",
        "/eve/v1/health",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_status(&health, 200);
}

#[test]
fn issuer_jwt_verifier_accepts_eddsa_tokens_from_a_pinned_jwks_file() {
    let scratch = Scratch::new("auth-issuer-file");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let key = OperatorKey::generate().expect("generate key");
    let wrong_key = OperatorKey::generate().expect("generate wrong key");
    let jwks_path = dir.join("jwks.json");
    std::fs::write(&jwks_path, jwks_document(&[("issuer-key-1", key.public())])).unwrap();
    let issuer = "https://issuer.example.test";
    let audience = "wisp-api";
    let serve = start_serve_with(
        dir,
        &proj,
        &creds,
        &state,
        true,
        &[
            "--auth",
            "issuer",
            "--auth-issuer",
            issuer,
            "--auth-audience",
            audience,
            "--auth-jwks",
            jwks_path.to_str().unwrap(),
        ],
        &[],
    );
    let now = test_now_secs();
    let header = r#"{"alg":"EdDSA","typ":"JWT","kid":"issuer-key-1"}"#;
    let payload = format!(
        r#"{{"iss":"{issuer}","aud":"{audience}","exp":{},"sub":"operator"}}"#,
        now + 600
    );
    let valid = jwt_token(&key, header, &payload);
    let accepted = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {valid}").as_str()),
        ],
        None,
    );
    expect_status(&accepted, 200);

    let no_kid_header = r#"{"alg":"EdDSA","typ":"JWT"}"#;
    let no_kid = jwt_token(&key, no_kid_header, &payload);
    let accepted = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {no_kid}").as_str()),
        ],
        None,
    );
    expect_status(&accepted, 200);

    let array_audience = format!(
        r#"{{"iss":"{issuer}","aud":["other","{audience}"],"exp":{}}}"#,
        now + 600
    );
    let accepted = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, header, &array_audience)).as_str(),
            ),
        ],
        None,
    );
    expect_status(&accepted, 200);

    let bad_signature = jwt_token(&wrong_key, header, &payload);
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {bad_signature}").as_str()),
        ],
        None,
    );
    let body = expect_error(&rejected, 401, "unauthorized");
    assert!(!rejected.body.contains(&valid));
    assert!(!rejected.body.contains(&bad_signature));
    assert_eq!(
        rejected.headers.get("www-authenticate").map(String::as_str),
        Some("Bearer")
    );
    assert_ne!(str_field(&body, "code"), Some("ok"));

    let expired_payload = format!(
        r#"{{"iss":"{issuer}","aud":"{audience}","exp":{}}}"#,
        now.saturating_sub(120)
    );
    let expired = jwt_token(&key, header, &expired_payload);
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {expired}").as_str()),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let future_nbf = format!(
        r#"{{"iss":"{issuer}","aud":"{audience}","exp":{},"nbf":{}}}"#,
        now + 600,
        now + 300
    );
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, header, &future_nbf)).as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let wrong_audience = format!(
        r#"{{"iss":"{issuer}","aud":"someone-else","exp":{}}}"#,
        now + 600
    );
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, header, &wrong_audience)).as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let wrong_issuer_payload = format!(
        r#"{{"iss":"https://other.example.test","aud":"{audience}","exp":{}}}"#,
        now + 600
    );
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, header, &wrong_issuer_payload)).as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let hs256_header = r#"{"alg":"HS256","typ":"JWT","kid":"issuer-key-1"}"#;
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, hs256_header, &payload)).as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let none_header = b64url(br#"{"alg":"none","typ":"JWT"}"#);
    let none_payload = b64url(payload.as_bytes());
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {none_header}.{none_payload}.").as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let unknown_kid_header = r#"{"alg":"EdDSA","typ":"JWT","kid":"unknown"}"#;
    let rejected = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            (
                "Authorization",
                format!("Bearer {}", jwt_token(&key, unknown_kid_header, &payload)).as_str(),
            ),
        ],
        None,
    );
    expect_error(&rejected, 401, "unauthorized");

    let missing = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_error(&missing, 401, "unauthorized");

    let health = request(
        &serve,
        "GET",
        "/eve/v1/health",
        &[("Host", serve.addr.as_str())],
        None,
    );
    expect_status(&health, 200);
}

#[test]
fn issuer_jwt_verifier_fetches_jwks_from_the_issuer_well_known_endpoint() {
    let scratch = Scratch::new("auth-issuer-http");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let key = OperatorKey::generate().expect("generate key");
    let jwks = jwks_document(&[("loopback-key", key.public())]);
    let (base, server) = start_jwks_server(jwks, "/.well-known/jwks.json".to_string());
    let serve = start_serve_with(
        dir,
        &proj,
        &creds,
        &state,
        true,
        &[
            "--auth",
            "issuer",
            "--auth-issuer",
            base.as_str(),
            "--auth-audience",
            "wisp-api",
        ],
        &[],
    );
    server.join().expect("jwks server finished");
    let now = test_now_secs();
    let payload = format!(r#"{{"iss":"{base}","aud":"wisp-api","exp":{}}}"#, now + 600);
    let token = jwt_token(
        &key,
        r#"{"alg":"EdDSA","typ":"JWT","kid":"loopback-key"}"#,
        &payload,
    );
    let accepted = request(
        &serve,
        "GET",
        "/eve/v1/info",
        &[
            ("Host", serve.addr.as_str()),
            ("Authorization", format!("Bearer {token}").as_str()),
        ],
        None,
    );
    expect_status(&accepted, 200);
}
