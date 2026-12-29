//! Integration tests for `wisp serve`: the loopback session HTTP API and
//! NDJSON event stream (`docs/design/session-http-api-v0.md`).
//!
//! Every test drives a real `wisp serve` process over 127.0.0.1 ephemeral
//! ports with an isolated environment; provider tests point `wisp exec`
//! children at a loopback mock OpenAI endpoint, so no network or paid call
//! is involved.

use provider::{parse_json, JVal};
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
        "usage: wisp serve [project-root] [--port <port>] [--demo]"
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
}
