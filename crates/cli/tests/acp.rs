//! Integration tests for `wisp acp`: the Agent Client Protocol stdio server
//! (`docs/design/acp-server-v0.md`).
//!
//! Every test drives a real `wisp acp` process with a scripted client piping
//! newline-delimited JSON-RPC over stdin and reading responses/notifications
//! from stdout. Demo turns call no model; the cancel test points the turn
//! child at a loopback mock OpenAI endpoint, so no network or paid call is
//! involved.

use provider::{parse_json, JVal};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir =
            std::env::temp_dir().join(format!("wisp-acp-int-{tag}-{}-{id}", std::process::id()));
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
            "WISP_PROVIDER_OPENAI_API_KEY=sk-mock-acp\nWISP_PROVIDER_OPENAI_BASE_URL={base_url}/v1\n"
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

struct Acp {
    _guard: ChildGuard,
    stdin: Option<ChildStdin>,
    lines: Receiver<String>,
    root: PathBuf,
}

fn start_acp(env_dir: &Path, project: &Path, creds: &Path, state_dir: &Path, demo: bool) -> Acp {
    let mut cmd = isolated_cmd(env_dir, creds, state_dir);
    cmd.args(["acp", project.to_str().expect("utf-8 project root")]);
    if demo {
        cmd.arg("--demo");
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = cmd.spawn().expect("wisp acp starts");
    let stdin = child.stdin.take().expect("acp stdin");
    let stdout = child.stdout.take().expect("acp stdout");
    let (sender, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let reader = BufReader::new(stdout);
        for line in reader.lines() {
            let Ok(line) = line else { break };
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    Acp {
        _guard: ChildGuard(Some(child)),
        stdin: Some(stdin),
        lines,
        root: project.canonicalize().expect("canonical project root"),
    }
}

impl Acp {
    fn send(&mut self, line: &str) {
        let stdin = self.stdin.as_mut().expect("acp stdin open");
        stdin.write_all(line.as_bytes()).expect("write acp line");
        stdin.write_all(b"\n").expect("write newline");
        stdin.flush().expect("flush acp line");
    }

    fn recv(&self, timeout: Duration) -> JVal {
        let line = self
            .lines
            .recv_timeout(timeout)
            .unwrap_or_else(|error| panic!("no acp message within {timeout:?}: {error:?}"));
        parse_json(line.trim().as_bytes())
            .unwrap_or_else(|error| panic!("acp message is not JSON ({error}): {line:?}"))
    }

    fn recv_until(&self, timeout: Duration, mut predicate: impl FnMut(&JVal) -> bool) -> JVal {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!("no matching acp message within {timeout:?}");
            }
            let message = self.recv(remaining);
            if predicate(&message) {
                return message;
            }
        }
    }

    fn rpc(&mut self, line: &str, id: i64) -> JVal {
        self.send(line);
        self.recv_until(Duration::from_secs(30), |message| {
            int_field(message, "id") == Some(id)
        })
    }
}

fn str_field<'a>(value: &'a JVal, key: &str) -> Option<&'a str> {
    value.get(key).and_then(JVal::as_str)
}

fn int_field(value: &JVal, key: &str) -> Option<i64> {
    match value.get(key) {
        Some(JVal::Int(number)) => Some(*number),
        _ => None,
    }
}

fn bool_field(value: &JVal, key: &str) -> Option<bool> {
    match value.get(key) {
        Some(JVal::Bool(flag)) => Some(*flag),
        _ => None,
    }
}

fn error_code(value: &JVal) -> Option<i64> {
    value
        .get("error")
        .and_then(|error| int_field(error, "code"))
}

fn chunk(value: &JVal) -> Option<(String, String)> {
    if str_field(value, "method") != Some("session/update") {
        return None;
    }
    let params = value.get("params")?;
    let update = params.get("update")?;
    if str_field(update, "sessionUpdate") != Some("agent_message_chunk") {
        return None;
    }
    let text = update
        .get("content")
        .and_then(|content| str_field(content, "text"))?;
    Some((
        str_field(params, "sessionId")
            .unwrap_or_default()
            .to_string(),
        text.to_string(),
    ))
}

fn stop_reason(value: &JVal) -> Option<&str> {
    value
        .get("result")
        .and_then(|result| str_field(result, "stopReason"))
}

fn session_id(value: &JVal) -> Option<&str> {
    value
        .get("result")
        .and_then(|result| str_field(result, "sessionId"))
}

fn initialize_line(id: i64) -> String {
    format!(
        r#"{{"jsonrpc":"2.0","id":{id},"method":"initialize","params":{{"protocolVersion":1,"clientCapabilities":{{}},"clientInfo":{{"name":"scripted-client","version":"1.0"}}}}}}"#
    )
}

#[test]
fn initialize_echoes_protocol_version_and_advertises_baseline_capabilities() {
    let scratch = Scratch::new("init");
    let dir = scratch.path();
    let proj = dir.join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut acp = start_acp(dir, &proj, &creds, &state, true);

    let init = acp.rpc(&initialize_line(0), 0);
    let result = init
        .get("result")
        .unwrap_or_else(|| panic!("no initialize result: {init:?}"));
    assert_eq!(int_field(result, "protocolVersion"), Some(1));
    let capabilities = result
        .get("agentCapabilities")
        .expect("initialize advertises agentCapabilities");
    assert_eq!(bool_field(capabilities, "loadSession"), Some(false));
    let prompt_capabilities = capabilities
        .get("promptCapabilities")
        .expect("prompt capabilities are present");
    for field in ["image", "audio", "embeddedContext"] {
        assert_eq!(
            bool_field(prompt_capabilities, field),
            Some(false),
            "{field} is not advertised"
        );
    }
    let mcp_capabilities = capabilities
        .get("mcpCapabilities")
        .expect("mcp capabilities are present");
    assert_eq!(bool_field(mcp_capabilities, "http"), Some(false));
    assert_eq!(bool_field(mcp_capabilities, "sse"), Some(false));
    let info = result.get("agentInfo").expect("agentInfo");
    assert_eq!(str_field(info, "name"), Some("wisp"));
    assert!(matches!(result.get("authMethods"), Some(JVal::Arr(_))));

    let unsupported = acp.rpc(
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":99}}"#,
        1,
    );
    let result = unsupported
        .get("result")
        .unwrap_or_else(|| panic!("no result for version negotiation: {unsupported:?}"));
    assert_eq!(
        int_field(result, "protocolVersion"),
        Some(1),
        "an unsupported requested version is answered with the supported version"
    );
}

#[test]
fn session_new_returns_a_session_id_and_refuses_foreign_cwd_and_mcp_servers() {
    let scratch = Scratch::new("new");
    let dir = scratch.path();
    let proj = dir.join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let other = dir.join("other");
    std::fs::create_dir_all(&other).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut acp = start_acp(dir, &proj, &creds, &state, true);
    let cwd = acp.root.clone();

    let _ = acp.rpc(&initialize_line(0), 0);
    let created = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        1,
    );
    assert_eq!(session_id(&created), Some("chat"), "{created:?}");
    assert!(proj.join(".wisp-chat").is_dir());

    let second = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        2,
    );
    assert_eq!(session_id(&second), Some("chat-1"), "{second:?}");
    assert!(proj.join(".wisp-chat-1").is_dir());

    let foreign = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&other.to_string_lossy())
        ),
        3,
    );
    assert_eq!(error_code(&foreign), Some(-32602), "{foreign:?}");

    let relative = acp.rpc(
        r#"{"jsonrpc":"2.0","id":4,"method":"session/new","params":{"cwd":"project","mcpServers":[]}}"#,
        4,
    );
    assert_eq!(error_code(&relative), Some(-32602), "{relative:?}");

    let mcp = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":5,"method":"session/new","params":{{"cwd":{},"mcpServers":[{{"name":"fs","command":"/bin/true","args":[],"env":[]}}]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        5,
    );
    assert_eq!(error_code(&mcp), Some(-32602), "{mcp:?}");
}

#[test]
fn session_prompt_streams_agent_message_chunks_and_ends_with_end_turn() {
    let scratch = Scratch::new("prompt");
    let dir = scratch.path();
    let proj = dir.join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut acp = start_acp(dir, &proj, &creds, &state, true);
    let cwd = acp.root.clone();

    let _ = acp.rpc(&initialize_line(0), 0);
    let created = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        1,
    );
    let sid = session_id(&created).expect("session id").to_string();
    assert_eq!(sid, "chat");

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"hello acp"}}]}}}}"#
    ));
    let mut chunks = Vec::new();
    let response = acp.recv_until(Duration::from_secs(30), |message| {
        if let Some((chunk_sid, text)) = chunk(message) {
            assert_eq!(chunk_sid, sid);
            chunks.push(text);
            return false;
        }
        int_field(message, "id") == Some(2)
    });
    let joined = chunks.join("");
    assert!(
        joined.contains("hello acp"),
        "journaled assistant text reached the client: {chunks:?}"
    );
    assert_eq!(
        stop_reason(&response),
        Some("end_turn"),
        "prompt finished: {response:?}"
    );

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"second turn"}}]}}}}"#
    ));
    let mut second_chunks = Vec::new();
    let response = acp.recv_until(Duration::from_secs(30), |message| {
        if let Some((chunk_sid, text)) = chunk(message) {
            assert_eq!(chunk_sid, sid);
            second_chunks.push(text);
            return false;
        }
        int_field(message, "id") == Some(3)
    });
    assert!(
        second_chunks.join("").contains("second turn"),
        "the follow-up turn streamed: {second_chunks:?}"
    );
    assert_eq!(stop_reason(&response), Some("end_turn"));
    assert!(
        !proj.join(".wisp-chat-1").exists(),
        "the follow-up reused the same session root"
    );

    let bad_content = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"image","data":"","mimeType":"image/png"}}]}}}}"#
        ),
        4,
    );
    assert_eq!(error_code(&bad_content), Some(-32602), "{bad_content:?}");
}

#[test]
fn unknown_method_answers_method_not_found_and_malformed_line_answers_parse_error() {
    let scratch = Scratch::new("errors");
    let dir = scratch.path();
    let proj = dir.join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut acp = start_acp(dir, &proj, &creds, &state, true);

    let unknown = acp.rpc(
        r#"{"jsonrpc":"2.0","id":7,"method":"bogus/method","params":{}}"#,
        7,
    );
    assert_eq!(error_code(&unknown), Some(-32601), "{unknown:?}");

    let optional = acp.rpc(
        r#"{"jsonrpc":"2.0","id":8,"method":"session/load","params":{"cwd":"/tmp","sessionId":"x","mcpServers":[]}}"#,
        8,
    );
    assert_eq!(error_code(&optional), Some(-32601), "{optional:?}");

    acp.send("this is not json");
    let parse_error = acp.recv_until(Duration::from_secs(10), |message| {
        error_code(message) == Some(-32700)
    });
    assert!(
        matches!(parse_error.get("id"), Some(JVal::Null)),
        "{parse_error:?}"
    );

    let wrong_version = acp.rpc(
        r#"{"jsonrpc":"1.0","id":9,"method":"initialize","params":{"protocolVersion":1}}"#,
        9,
    );
    assert_eq!(
        error_code(&wrong_version),
        Some(-32600),
        "{wrong_version:?}"
    );
}

#[test]
fn a_second_session_in_the_same_process_runs_its_own_turn() {
    let scratch = Scratch::new("two-sessions");
    let dir = scratch.path();
    let proj = dir.join("project");
    std::fs::create_dir_all(&proj).unwrap();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut acp = start_acp(dir, &proj, &creds, &state, true);
    let cwd = acp.root.clone();

    let _ = acp.rpc(&initialize_line(0), 0);
    let first = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        1,
    );
    let first_id = session_id(&first).expect("first session id").to_string();
    let second = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        2,
    );
    let second_id = session_id(&second).expect("second session id").to_string();
    assert_ne!(first_id, second_id);

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{{"sessionId":"{first_id}","prompt":[{{"type":"text","text":"from first"}}]}}}}"#
    ));
    let mut first_chunks = Vec::new();
    let first_response = acp.recv_until(Duration::from_secs(30), |message| {
        if let Some((sid, text)) = chunk(message) {
            first_chunks.push((sid, text));
            return false;
        }
        int_field(message, "id") == Some(3)
    });
    assert!(
        first_chunks.iter().all(|(sid, _)| sid == &first_id),
        "first session chunks carry first session id: {first_chunks:?}"
    );
    assert!(first_chunks
        .iter()
        .any(|(_, text)| text.contains("from first")));
    assert_eq!(stop_reason(&first_response), Some("end_turn"));

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":4,"method":"session/prompt","params":{{"sessionId":"{second_id}","prompt":[{{"type":"text","text":"from second"}}]}}}}"#
    ));
    let mut second_chunks = Vec::new();
    let second_response = acp.recv_until(Duration::from_secs(30), |message| {
        if let Some((sid, text)) = chunk(message) {
            second_chunks.push((sid, text));
            return false;
        }
        int_field(message, "id") == Some(4)
    });
    assert!(
        second_chunks.iter().all(|(sid, _)| sid == &second_id),
        "second session chunks carry second session id: {second_chunks:?}"
    );
    assert!(second_chunks
        .iter()
        .any(|(_, text)| text.contains("from second")));
    assert_eq!(stop_reason(&second_response), Some("end_turn"));
}

#[test]
fn session_cancel_interrupts_an_in_flight_turn() {
    let scratch = Scratch::new("cancel");
    let dir = scratch.path();
    let proj = dir.join("project");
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
    let mut acp = start_acp(dir, &proj, &creds, &state, false);
    let cwd = acp.root.clone();

    let _ = acp.rpc(&initialize_line(0), 0);
    let created = acp.rpc(
        &format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"session/new","params":{{"cwd":{},"mcpServers":[]}}}}"#,
            provider::esc(&cwd.to_string_lossy())
        ),
        1,
    );
    let sid = session_id(&created).expect("session id").to_string();

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":2,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"slow prompt"}}]}}}}"#
    ));
    let _ = mock.wait_requests(1);
    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","method":"session/cancel","params":{{"sessionId":"{sid}"}}}}"#
    ));
    let started = Instant::now();
    let response = acp.recv_until(Duration::from_secs(15), |message| {
        int_field(message, "id") == Some(2)
    });
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "cancel settles the prompt within the bounded wait"
    );
    assert_eq!(
        stop_reason(&response),
        Some("cancelled"),
        "cancelled turn answers cancelled: {response:?}"
    );

    acp.send(&format!(
        r#"{{"jsonrpc":"2.0","id":3,"method":"session/prompt","params":{{"sessionId":"{sid}","prompt":[{{"type":"text","text":"after cancel"}}]}}}}"#
    ));
    let mut chunks = Vec::new();
    let response = acp.recv_until(Duration::from_secs(30), |message| {
        if let Some((_, text)) = chunk(message) {
            chunks.push(text);
            return false;
        }
        int_field(message, "id") == Some(3)
    });
    assert!(
        chunks.join("").contains("AFTER-CANCEL"),
        "the session ran a fresh turn after cancel: {chunks:?}"
    );
    assert_eq!(stop_reason(&response), Some("end_turn"));
}

#[test]
fn acp_refuses_unknown_flags_and_help_prints_usage() {
    let scratch = Scratch::new("argv");
    let dir = scratch.path();
    let creds = dir.join("credentials.env");
    let state = dir.join("web-state");
    let mut help = isolated_cmd(dir, &creds, &state);
    help.args(["acp", "--help"]);
    let output = help.output().expect("wisp acp --help runs");
    assert_eq!(output.status.code(), Some(0));
    assert!(
        String::from_utf8_lossy(&output.stdout).contains("usage: wisp acp [project-root] [--demo]"),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );

    let mut bogus = isolated_cmd(dir, &creds, &state);
    bogus.args(["acp", "--frobnicate"]);
    let output = bogus.output().expect("wisp acp --frobnicate runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("wisp acp"), "{stderr}");
    assert!(
        stderr.contains("wisp acp [project-root] [--demo]"),
        "{stderr}"
    );
}

#[derive(Clone)]
enum MockTurn {
    Text(String),
    Drip { text: String, delay_ms: u64 },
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
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let requests = self.requests();
            if requests.len() >= count {
                return requests;
            }
            if Instant::now() >= deadline {
                panic!("timed out waiting for {count} provider request(s)");
            }
            std::thread::sleep(Duration::from_millis(10));
        }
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
