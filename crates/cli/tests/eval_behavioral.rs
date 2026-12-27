//! Integration tests for `wisp eval behavior`: behavioral cases against a
//! real loopback `wisp serve` session server (`docs/design/behavioral-evals-v0.md`).
//!
//! Every test drives a real `wisp` binary and a real loopback server; the
//! tool-stub path points the server's `wisp exec` children at a loopback mock
//! OpenAI endpoint, so no network or paid call is involved.

use provider::{parse_json, JVal};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wisp-evalbeh-{tag}-{}-{id}", std::process::id()));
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

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("eval")
        .join("cases")
}

fn write_creds(path: &Path, base_url: &str) {
    std::fs::write(
        path,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-mock-eval\nWISP_PROVIDER_OPENAI_BASE_URL={base_url}/v1\n"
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
        .map(|duration| duration.as_secs())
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
    url: String,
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
        .unwrap_or_else(|| panic!("unexpected serve startup line: {listen_line:?}"))
        .to_string();
    let (addr, token) = url
        .split_once("/#")
        .unwrap_or_else(|| panic!("serve startup line has no token fragment: {listen_line:?}"));
    assert!(
        addr.starts_with("127.0.0.1:"),
        "wisp serve listens on loopback: {addr}"
    );
    let mut root_line = String::new();
    reader.read_line(&mut root_line).expect("serve root line");
    Serve {
        _guard: ChildGuard(Some(child)),
        addr: addr.to_string(),
        token: token.to_string(),
        url: format!("http://{url}"),
    }
}

fn eval_behavior(dir: &Path, args: &[&str]) -> Output {
    let mut command = Command::new(wisp());
    command.current_dir(dir).args(["eval", "behavior"]);
    command.args(args);
    command.output().expect("wisp runs")
}

fn write_case(dir: &Path, file: &str, text: &str) {
    std::fs::create_dir_all(dir).expect("cases dir");
    std::fs::write(dir.join(file), text).expect("write case");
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

fn parse_output_json(output: &Output) -> JVal {
    let stdout = String::from_utf8_lossy(&output.stdout);
    parse_json(stdout.trim().as_bytes())
        .unwrap_or_else(|error| panic!("stdout is not JSON ({error}): {stdout:?}"))
}

fn array_field<'a>(value: &'a JVal, key: &str) -> &'a [JVal] {
    match value.get(key) {
        Some(JVal::Arr(items)) => items,
        other => panic!("expected {key} array, got {other:?}"),
    }
}

fn check<'a>(attempt: &'a JVal, kind: &str) -> &'a JVal {
    array_field(attempt, "checks")
        .iter()
        .find(|item| str_field(item, "kind") == Some(kind))
        .unwrap_or_else(|| panic!("missing check {kind}: {attempt:?}"))
}

fn request(serve: &Serve, method: &str, path: &str) -> (u16, String) {
    let address = serve
        .addr
        .parse::<std::net::SocketAddr>()
        .expect("serve address");
    let mut stream = TcpStream::connect(address).expect("connect serve");
    stream
        .set_read_timeout(Some(Duration::from_secs(30)))
        .expect("read timeout");
    let raw = format!(
        "{method} {path} HTTP/1.1\r\nHost: {}\r\nAuthorization: Bearer {}\r\nConnection: close\r\nContent-Length: 0\r\n\r\n",
        serve.addr, serve.token
    );
    stream.write_all(raw.as_bytes()).expect("write request");
    let mut response = Vec::new();
    stream.read_to_end(&mut response).expect("read response");
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("HTTP header terminator");
    let head = String::from_utf8_lossy(&response[..split]).into_owned();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok())
        .expect("status code");
    let body = String::from_utf8_lossy(&response[split + 4..]).into_owned();
    (status, body)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct DecodedEvent {
    kind: String,
    call: Option<String>,
    text: String,
}

fn session_events(serve: &Serve, sid: &str) -> Vec<DecodedEvent> {
    let (status, body) = request(
        serve,
        "GET",
        &format!("/eve/v1/session/{sid}/stream?follow=false"),
    );
    assert_eq!(status, 200, "stream read failed: {body:?}");
    let mut events = Vec::new();
    for line in body.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let doc = parse_json(line.as_bytes()).expect("stream line JSON");
        if str_field(&doc, "schema") != Some("eve/session-events-v0") {
            continue;
        }
        let kind = str_field(&doc, "kind").expect("kind").to_string();
        let call = str_field(&doc, "call").map(|call| call.to_string());
        let payload_text = str_field(&doc, "payload").expect("payload");
        let payload = corelib::envelope::b64_decode(payload_text).expect("stream payload base64");
        events.push(DecodedEvent {
            kind,
            call,
            text: String::from_utf8_lossy(&payload).into_owned(),
        });
    }
    events
}

#[derive(Debug, Clone)]
enum MockTurn {
    Text(String),
    ToolCall {
        id: String,
        name: String,
        args: String,
    },
}

struct MockInner {
    turns: Vec<MockTurn>,
    next: usize,
}

struct MockProvider {
    base_url: String,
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

fn sse_tool_call(id: &str, name: &str, args: &str) -> String {
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":{},\"function\":{{\"name\":{},\"arguments\":{}}}}}]}},\"finish_reason\":null}}]}}\n\n\
         data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n\
         data: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":12,\"completion_tokens\":6,\"total_tokens\":18}}}}\n\n\
         data: [DONE]\n\n",
        provider::esc(id),
        provider::esc(name),
        provider::esc(args)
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
    let inner = Arc::new(Mutex::new(MockInner { turns, next: 0 }));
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
    let turn = {
        let mut inner = state.lock().expect("mock state");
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
    let body = match turn {
        MockTurn::Text(text) => sse_reply(&text),
        MockTurn::ToolCall { id, name, args } => sse_tool_call(&id, &name, &args),
    };
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes());
}

#[test]
fn committed_behavioral_corpus_passes_against_the_demo_server() {
    let scratch = Scratch::new("corpus");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    let junit = dir.join("junit.xml");
    let cases = corpus();
    let cases_text = cases.to_str().expect("utf-8 corpus");

    let output = eval_behavior(
        dir,
        &[
            cases_text,
            "--url",
            &serve.url,
            "--json",
            "--junit",
            junit.to_str().expect("utf-8 junit"),
        ],
    );
    assert!(
        output.status.success(),
        "corpus passes: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = parse_output_json(&output);
    assert_eq!(bool_field(&report, "ok"), Some(true));
    let summary = report.get("summary").expect("summary");
    assert_eq!(u64_field(summary, "cases"), Some(1));
    assert_eq!(u64_field(summary, "attempts"), Some(1));
    assert_eq!(u64_field(summary, "passed"), Some(1));
    assert_eq!(u64_field(summary, "failed"), Some(0));
    let results = array_field(&report, "results");
    assert_eq!(results.len(), 1);
    assert_eq!(str_field(&results[0], "name"), Some("demo-echo"));
    assert_eq!(bool_field(&results[0], "passed"), Some(true));
    let attempts = array_field(&results[0], "attempts");
    assert_eq!(attempts.len(), 1);
    assert_eq!(u64_field(&attempts[0], "attempt"), Some(1));
    assert_eq!(bool_field(&attempts[0], "passed"), Some(true));
    assert!(str_field(&attempts[0], "session").is_some());
    let checks = array_field(&attempts[0], "checks");
    assert_eq!(checks.len(), 3);
    assert!(checks
        .iter()
        .all(|item| bool_field(item, "passed") == Some(true)));
    assert_eq!(
        str_field(check(&attempts[0], "outcome"), "expected"),
        Some("completed")
    );
    assert_eq!(
        str_field(check(&attempts[0], "turns"), "expected"),
        Some("1")
    );
    assert!(check(&attempts[0], "assistant_contains")
        .get("observed")
        .is_none());

    let xml = std::fs::read_to_string(&junit).expect("junit written");
    assert!(
        xml.contains("<testsuites name=\"wisp-eval\" tests=\"1\" failures=\"0\" errors=\"0\">"),
        "{xml}"
    );
    assert!(
        xml.contains("<testcase classname=\"wisp.eval\" name=\"demo-echo\"/>"),
        "{xml}"
    );
    assert!(!xml.contains("<failure"), "{xml}");

    let text = eval_behavior(dir, &[cases_text, "--url", &serve.url]);
    assert!(text.status.success(), "text mode passes");
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("PASS demo-echo"), "{stdout}");
    assert!(
        stdout.contains("eval behavior: 1 passed, 0 failed (1 cases, 1 attempts)"),
        "{stdout}"
    );

    let help = eval_behavior(dir, &["--help"]);
    assert!(help.status.success(), "behavior --help exits 0");
    let help_text = String::from_utf8_lossy(&help.stdout);
    assert!(
        help_text.contains("wisp eval behavior <cases-dir> --url <url>"),
        "{help_text}"
    );
}

#[test]
fn failing_assertions_exit_1_with_json_and_junit_details() {
    let scratch = Scratch::new("failing");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    let cases = dir.join("cases");
    write_case(
        &cases,
        "failing.md",
        "---\nname: failing-case\nsend: \"hello\"\n---\n\
         check assistant_contains: \"this text is absent\"\n\
         check assistant_equals: \"wrong\"\n\
         check outcome: completed\n\
         check turns: 2\n",
    );
    let cases_text = cases.to_str().expect("utf-8 cases");
    let junit = dir.join("junit.xml");

    let output = eval_behavior(
        dir,
        &[
            cases_text,
            "--url",
            &serve.url,
            "--json",
            "--junit",
            junit.to_str().expect("utf-8 junit"),
        ],
    );
    assert_eq!(output.status.code(), Some(1), "assertion failure exits 1");
    let report = parse_output_json(&output);
    assert_eq!(bool_field(&report, "ok"), Some(false));
    let summary = report.get("summary").expect("summary");
    assert_eq!(u64_field(summary, "cases"), Some(1));
    assert_eq!(u64_field(summary, "attempts"), Some(1));
    assert_eq!(u64_field(summary, "passed"), Some(0));
    assert_eq!(u64_field(summary, "failed"), Some(1));
    let results = array_field(&report, "results");
    assert_eq!(bool_field(&results[0], "passed"), Some(false));
    let attempt = &array_field(&results[0], "attempts")[0];
    assert_eq!(bool_field(attempt, "passed"), Some(false));
    let contains = check(attempt, "assistant_contains");
    assert_eq!(bool_field(contains, "passed"), Some(false));
    assert!(
        str_field(contains, "observed")
            .unwrap_or("")
            .contains("demo: echo: hello (no model called)"),
        "observed assistant text: {contains:?}"
    );
    assert_eq!(
        bool_field(check(attempt, "assistant_equals"), "passed"),
        Some(false)
    );
    assert_eq!(bool_field(check(attempt, "outcome"), "passed"), Some(true));
    let turns = check(attempt, "turns");
    assert_eq!(bool_field(turns, "passed"), Some(false));
    assert_eq!(str_field(turns, "observed"), Some("1"));

    let xml = std::fs::read_to_string(&junit).expect("junit written");
    assert!(
        xml.contains("<testsuites name=\"wisp-eval\" tests=\"1\" failures=\"1\" errors=\"0\">"),
        "{xml}"
    );
    assert!(
        xml.contains("<failure message=\"assistant_contains:"),
        "{xml}"
    );
    assert!(xml.contains("turns expected=\"2\" observed=\"1\""), "{xml}");

    let text = eval_behavior(dir, &[cases_text, "--url", &serve.url]);
    assert_eq!(text.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(stdout.contains("FAIL failing-case"), "{stdout}");
    assert!(
        stdout.contains("eval behavior: 0 passed, 1 failed (1 cases, 1 attempts)"),
        "{stdout}"
    );

    let repeated = eval_behavior(
        dir,
        &[cases_text, "--url", &serve.url, "--repeat", "2", "--json"],
    );
    assert_eq!(repeated.status.code(), Some(1), "failed repeat exits 1");
    let report = parse_output_json(&repeated);
    let summary = report.get("summary").expect("summary");
    assert_eq!(u64_field(summary, "attempts"), Some(2));
    assert_eq!(u64_field(summary, "failed"), Some(2));
    let attempts = array_field(&array_field(&report, "results")[0], "attempts");
    assert_eq!(attempts.len(), 2);
    assert!(attempts
        .iter()
        .all(|item| bool_field(item, "passed") == Some(false)));
}

#[test]
fn usage_case_load_and_connection_errors_exit_2() {
    let scratch = Scratch::new("errors");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    let propagation = dir.join("propagation");
    write_case(
        &propagation,
        "case.md",
        "---\nname: ok\nsend: \"hello\"\n---\ncheck turns: 1\n",
    );
    let propagation_text = propagation.to_str().expect("utf-8 propagation");

    let run = |args: &[&str]| eval_behavior(dir, args);

    let missing = run(&[
        dir.join("does-not-exist").to_str().expect("utf-8"),
        "--url",
        &serve.url,
    ]);
    assert_eq!(missing.status.code(), Some(2), "missing cases dir exits 2");

    let empty = dir.join("empty-cases");
    std::fs::create_dir_all(&empty).unwrap();
    let empty = run(&[empty.to_str().expect("utf-8"), "--url", &serve.url]);
    assert_eq!(empty.status.code(), Some(2), "empty cases dir exits 2");
    assert!(
        String::from_utf8_lossy(&empty.stderr).contains("found no behavioral cases"),
        "{}",
        String::from_utf8_lossy(&empty.stderr)
    );

    let broken = dir.join("broken-cases");
    write_case(
        &broken,
        "broken.md",
        "---\nname: broken\nsend: \"hello\"\n---\ncheck made_up: value\n",
    );
    let broken = run(&[broken.to_str().expect("utf-8"), "--url", &serve.url]);
    assert_eq!(broken.status.code(), Some(2), "invalid case exits 2");
    assert!(
        String::from_utf8_lossy(&broken.stderr).contains("unknown check kind"),
        "{}",
        String::from_utf8_lossy(&broken.stderr)
    );

    let missing_url = run(&[propagation_text]);
    assert_eq!(missing_url.status.code(), Some(2), "missing --url exits 2");
    assert!(
        String::from_utf8_lossy(&missing_url.stderr).contains("missing --url"),
        "{}",
        String::from_utf8_lossy(&missing_url.stderr)
    );

    let non_loopback = run(&[propagation_text, "--url", "http://example.com:80/#token"]);
    assert_eq!(non_loopback.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&non_loopback.stderr).contains("loopback"),
        "{}",
        String::from_utf8_lossy(&non_loopback.stderr)
    );

    let https = run(&[propagation_text, "--url", "https://127.0.0.1:1/#token"]);
    assert_eq!(https.status.code(), Some(2));

    let bad_flag = run(&[propagation_text, "--url", &serve.url, "--bogus"]);
    assert_eq!(bad_flag.status.code(), Some(2));

    let bad_repeat = run(&[propagation_text, "--url", &serve.url, "--repeat", "0"]);
    assert_eq!(bad_repeat.status.code(), Some(2));

    let wrong_token = run(&[
        propagation_text,
        "--url",
        &format!("http://{}/#wrong-token", serve.addr),
    ]);
    assert_eq!(wrong_token.status.code(), Some(2), "bad token exits 2");
    assert!(
        String::from_utf8_lossy(&wrong_token.stderr).contains("refused the bearer token"),
        "{}",
        String::from_utf8_lossy(&wrong_token.stderr)
    );

    let closed_port = {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral");
        listener.local_addr().expect("addr").port()
    };
    let unreachable = run(&[
        propagation_text,
        "--url",
        &format!("http://127.0.0.1:{closed_port}/#token"),
    ]);
    assert_eq!(unreachable.status.code(), Some(2), "unreachable exits 2");
    assert!(
        String::from_utf8_lossy(&unreachable.stderr).contains("cannot connect"),
        "{}",
        String::from_utf8_lossy(&unreachable.stderr)
    );

    let direct = dir.join("direct-root");
    std::fs::create_dir_all(direct.join("segments")).unwrap();
    let direct_serve = start_serve(dir, &direct, &creds, &state, true);
    let unsupported = run(&[propagation_text, "--url", &direct_serve.url]);
    assert_eq!(
        unsupported.status.code(),
        Some(2),
        "direct-journal root cannot create eval sessions"
    );
    assert!(
        String::from_utf8_lossy(&unsupported.stderr).contains("session_create_unsupported"),
        "{}",
        String::from_utf8_lossy(&unsupported.stderr)
    );
}

#[test]
fn stubbed_tool_return_is_observed_in_the_stream_and_the_real_tool_never_runs() {
    let scratch = Scratch::new("stub");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mock = start_mock(vec![
        MockTurn::ToolCall {
            id: "call-write-1".to_string(),
            name: "fs/write".to_string(),
            args: r#"{"path":"created.txt","content":"REAL"}"#.to_string(),
        },
        MockTurn::Text("FINAL-ANSWER\n".to_string()),
    ]);
    write_creds(&creds, &mock.base_url);
    let serve = start_serve(dir, &proj, &creds, &state, false);
    let cases = dir.join("stub-cases");
    write_case(
        &cases,
        "stubbed-write.md",
        "---\nname: stubbed-write\nsend: \"write the file\"\n---\n\
         stub fs/write: \"STUBBED-WRITE-OUTPUT\\n\"\n\
         check tool_called: fs/write\n\
         check tool_output_contains: \"STUBBED-WRITE-OUTPUT\"\n\
         check assistant_equals: \"FINAL-ANSWER\\n\"\n\
         check outcome: completed\n",
    );
    let cases_text = cases.to_str().expect("utf-8 cases");
    let output = eval_behavior(dir, &[cases_text, "--url", &serve.url, "--json"]);
    assert!(
        output.status.success(),
        "stubbed case passes: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = parse_output_json(&output);
    assert_eq!(bool_field(&report, "ok"), Some(true));
    let attempt = &array_field(&array_field(&report, "results")[0], "attempts")[0];
    let session = str_field(attempt, "session").expect("session id");
    for kind in [
        "tool_called",
        "tool_output_contains",
        "assistant_equals",
        "outcome",
    ] {
        assert_eq!(
            bool_field(check(attempt, kind), "passed"),
            Some(true),
            "{kind} passed: {attempt:?}"
        );
    }
    assert!(
        !proj.join("created.txt").exists(),
        "the stubbed fs/write must not create the real file"
    );
    assert!(
        !dir.join("created.txt").exists(),
        "the stubbed fs/write must not run anywhere in the scratch root"
    );

    let events = session_events(&serve, session);
    assert!(
        events.iter().any(|event| {
            event.kind == "call-admitted" && event.text.starts_with("tool=fs/write")
        }),
        "the stream shows the admitted call: {events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event.kind == "message"
                && event.call.is_some()
                && event.text == "STUBBED-WRITE-OUTPUT\n"
        }),
        "the stream carries the stub return as tool output: {events:?}"
    );
    assert!(
        events.iter().any(|event| {
            event.kind == "message" && event.call.is_none() && event.text.contains("FINAL-ANSWER")
        }),
        "the stream carries the follow-up assistant text: {events:?}"
    );

    let proj2 = dir.join("proj2");
    std::fs::create_dir_all(&proj2).unwrap();
    let creds2 = dir.join("credentials2.env");
    let state2 = dir.join("web-state2");
    let mock2 = start_mock(vec![
        MockTurn::ToolCall {
            id: "call-write-2".to_string(),
            name: "fs/write".to_string(),
            args: r#"{"path":"real.txt","content":"REAL"}"#.to_string(),
        },
        MockTurn::Text("FINAL-ANSWER\n".to_string()),
    ]);
    write_creds(&creds2, &mock2.base_url);
    let serve2 = start_serve(dir, &proj2, &creds2, &state2, false);
    let unstubbed = dir.join("unstubbed-cases");
    write_case(
        &unstubbed,
        "unstubbed-write.md",
        "---\nname: unstubbed-write\nsend: \"write the file\"\n---\n\
         check tool_called: fs/write\n\
         check tool_output_contains: \"STUBBED-WRITE-OUTPUT\"\n\
         check outcome: completed\n",
    );
    let output2 = eval_behavior(
        dir,
        &[
            unstubbed.to_str().expect("utf-8 cases"),
            "--url",
            &serve2.url,
            "--json",
        ],
    );
    assert_eq!(
        output2.status.code(),
        Some(1),
        "without the stub the real tool's output fails the stub assertion"
    );
    let report2 = parse_output_json(&output2);
    assert_eq!(bool_field(&report2, "ok"), Some(false));
    assert_eq!(
        std::fs::read_to_string(proj2.join("real.txt")).expect("real fs/write ran"),
        "REAL"
    );
}

#[test]
fn repeat_runs_in_fresh_sessions_and_fixed_history_is_setup_only() {
    let scratch = Scratch::new("repeat");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let serve = start_serve(dir, &proj, &creds, &state, true);
    let cases = dir.join("cases");
    write_case(
        &cases,
        "probe.md",
        "---\nname: probe\nsend: \"probe turn\"\n---\n\
         history: \"first turn\"\n\
         history: \"second turn\"\n\
         check assistant_equals: \"demo: echo: probe turn (no model called)\"\n\
         check outcome: completed\n\
         check turns: 1\n",
    );
    write_case(
        &cases,
        "other.md",
        "---\nname: other-echo\nsend: \"other turn\"\n---\n\
         check assistant_contains: \"other turn\"\n\
         check outcome: completed\n",
    );
    let cases_text = cases.to_str().expect("utf-8 cases");
    let junit = dir.join("repeat.xml");
    let output = eval_behavior(
        dir,
        &[
            cases_text,
            "--url",
            &serve.url,
            "--repeat",
            "2",
            "--max-concurrency",
            "2",
            "--json",
            "--junit",
            junit.to_str().expect("utf-8 junit"),
        ],
    );
    assert!(
        output.status.success(),
        "repeat passes: {} {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let report = parse_output_json(&output);
    assert_eq!(bool_field(&report, "ok"), Some(true));
    let summary = report.get("summary").expect("summary");
    assert_eq!(u64_field(summary, "cases"), Some(2));
    assert_eq!(u64_field(summary, "attempts"), Some(4));
    assert_eq!(u64_field(summary, "passed"), Some(4));
    assert_eq!(u64_field(summary, "failed"), Some(0));
    let results = array_field(&report, "results");
    assert_eq!(results.len(), 2);
    let mut sessions: Vec<String> = Vec::new();
    for result in results {
        let attempts = array_field(result, "attempts");
        assert_eq!(attempts.len(), 2);
        for (index, attempt) in attempts.iter().enumerate() {
            assert_eq!(u64_field(attempt, "attempt"), Some(index as u64 + 1));
            assert_eq!(bool_field(attempt, "passed"), Some(true));
            sessions.push(
                str_field(attempt, "session")
                    .expect("session id")
                    .to_string(),
            );
        }
    }
    sessions.sort();
    sessions.dedup();
    assert_eq!(
        sessions.len(),
        4,
        "every repeat attempt gets a fresh session"
    );

    let probe_result = results
        .iter()
        .find(|result| str_field(result, "name") == Some("probe"))
        .expect("probe result");
    let probe_session =
        str_field(&array_field(probe_result, "attempts")[0], "session").expect("probe session");
    let events = session_events(&serve, probe_session);
    let turn_markers = events
        .iter()
        .filter(|event| event.kind == "custom" && event.text.starts_with("eve/loop-turn-v0\n"))
        .count();
    assert_eq!(
        turn_markers, 3,
        "two history turns plus the probe turn: {events:?}"
    );
    for message in ["first turn", "second turn", "probe turn"] {
        assert!(
            events.iter().any(|event| {
                event.kind == "custom"
                    && event
                        .text
                        .starts_with(&format!("eve/chat-user-v0\n{message}"))
            }),
            "history message {message:?} was replayed into the session: {events:?}"
        );
    }

    let xml = std::fs::read_to_string(&junit).expect("junit written");
    assert!(
        xml.contains("tests=\"4\" failures=\"0\" errors=\"0\""),
        "{xml}"
    );
    for label in ["probe#1", "probe#2", "other-echo#1", "other-echo#2"] {
        assert!(
            xml.contains(&format!("name=\"{label}\"")),
            "missing testcase {label}: {xml}"
        );
    }
}
