//! `mcps` integration tests: stdio fixture servers plus
//! in-process HTTP servers. Explicit ops, no sleeps for
//! synchronization (the only delays are client deadlines and one
//! bounded slow-server scenario); parallel-safe temp receipts.

use corelib::ids::PluginId;
use mcps::{
    contribution, descriptor, mapped_name, McpClient, McpConfig, McpError, McpTool, ServerCaps,
    MAX_RESULT_BYTES,
};
use pluginapi::approval::{ApprovalGate, ApprovalPolicy, PolicyRule, ToolCatalog};
use pluginapi::registry::{Disposable, Registry};
use provider::JVal;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, SystemTime};

fn sibling_bin(name: &str) -> PathBuf {
    let exe = std::env::current_exe().expect("test executable path");
    let bin = exe
        .parent()
        .expect("deps dir")
        .parent()
        .expect("profile dir")
        .join(name);
    assert!(bin.is_file(), "sibling binary built: {}", bin.display());
    bin
}

fn quick() -> McpConfig {
    McpConfig {
        handshake_deadline: Duration::from_secs(5),
        op_deadline: Duration::from_secs(5),
    }
}

fn spawn_fixture(mode: &str, receipt: Option<&std::path::Path>) -> McpClient {
    let bin = sibling_bin("fixture-mcp");
    let bin_str = bin.to_str().expect("utf8 fixture path");
    let receipt_str;
    let args: Vec<&str> = match receipt {
        Some(path) => {
            receipt_str = path.to_str().expect("utf8 receipt path").to_string();
            vec![mode, "--receipt", &receipt_str]
        }
        None => vec![mode],
    };
    // borrow dance: keep owned strings alive
    let mode_owned = mode.to_string();
    let _ = &mode_owned;
    McpClient::spawn_stdio("fx", bin_str, &args, quick()).expect("fixture spawns")
}

fn temp_receipt(tag: &str) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .expect("clock")
        .as_nanos();
    std::env::temp_dir().join(format!("wisp-mcp-{tag}-{}-{nanos}", std::process::id()))
}

fn receipt_lines(path: &std::path::Path) -> Vec<String> {
    std::fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn stdio_negotiate_lists_maps() {
    let mut client = spawn_fixture("good", None);
    let caps = client.negotiate().expect("handshake");
    assert_eq!(
        caps,
        ServerCaps {
            tools: true,
            resources: true,
            prompts: true,
            skills: false,
        }
    );
    let tools = client.list_tools().expect("tools/list");
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_str()).collect();
    assert_eq!(names, vec!["echo", "fail", "slow"]);

    let echo = tools.iter().find(|t| t.name == "echo").unwrap();
    assert_eq!(mapped_name("fx", &echo.name), "mcp/fx/echo");
    let desc = descriptor("fx", echo);
    assert_eq!(desc.name, "mcp/fx/echo");
    let required: Vec<(&str, _)> = desc
        .params
        .required
        .iter()
        .map(|f| (f.name.as_str(), f.kind))
        .collect();
    assert!(
        required
            .iter()
            .any(|(n, k)| *n == "text" && *k == pluginapi::approval::ParamKind::String),
        "{required:?}"
    );
    assert!(
        desc.params
            .optional
            .iter()
            .any(|f| f.name == "count" && f.kind == pluginapi::approval::ParamKind::Integer),
        "optional={:?}",
        desc.params.optional
    );
    let contrib = contribution("fx", echo);
    assert_eq!(contrib.name, "mcp/fx/echo");

    let resources = client.list_resources().expect("resources/list");
    assert_eq!(resources.len(), 1);
    assert_eq!(resources[0].uri, "mcp://fixture/note");
    let prompts = client.list_prompts().expect("prompts/list");
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0].name, "greet");
    client.shutdown();
}

#[test]
fn stdio_call_execute_and_server_error() {
    let mut client = spawn_fixture("good", None);
    client.negotiate().expect("handshake");
    client.list_tools().expect("list");
    let out = client
        .call_tool("echo", "{\"text\":\"hi\"}")
        .expect("echo answers");
    assert_eq!(out, b"hi");
    // Host path: mapped name, verified against this client.
    let out = client
        .execute("mcp/fx/echo", "{\"text\":\"yo\"}")
        .expect("mapped execute");
    assert_eq!(out, b"yo");
    // Wrong server prefix never dispatches.
    let error = client.execute("mcp/other/echo", "{}").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // Malformed mapped name never dispatches.
    let error = client.execute("mcp/fx/", "{}").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // Non-object args never dispatch.
    let error = client.call_tool("echo", "[1]").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // The prompt path splices args the same way, so it gets the
    // same object check before any byte is sent.
    let error = client.get_prompt("greet", "[1]").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    let error = client.get_prompt("greet", "{not json").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // Server errors surface code + head.
    let error = client.call_tool("fail", "{}").unwrap_err();
    assert_eq!(
        error,
        McpError::Server {
            code: -32000,
            message: "boom".to_string(),
        },
        "{error}"
    );
    client.shutdown();
}

#[test]
fn stdio_resource_and_prompt_reads() {
    let mut client = spawn_fixture("good", None);
    client.negotiate().expect("handshake");
    let body = client
        .read_resource("mcp://fixture/note")
        .expect("resource read");
    assert_eq!(body, b"resource-body");
    let rendered = client.get_prompt("greet", "{}").expect("prompt get");
    assert!(rendered.windows(5).any(|w| w == b"hello"), "{rendered:?}");
    client.shutdown();
}

#[derive(Debug)]
struct NullDisposable;
impl Disposable for NullDisposable {
    fn describe(&self) -> String {
        "test null".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

/// Denial is Wisp-side: a `Deny` rule on the mapped name refuses at
/// the gate and the fixture's receipt file proves the server was
/// never contacted.
#[test]
fn denial_is_eve_side_and_contacts_nothing() {
    let receipt = temp_receipt("deny");
    let mut client = spawn_fixture("good", Some(&receipt));
    client.negotiate().expect("handshake");
    let tools = client.list_tools().expect("list");
    let echo = tools.iter().find(|t| t.name == "echo").unwrap();

    let mut registry = Registry::new();
    let staged = registry
        .stage(
            PluginId::new("p-mcp").unwrap(),
            vec![contribution("fx", echo)],
        )
        .expect("stage mapped tool");
    registry
        .activate(
            staged,
            vec![
                Box::new(|| Ok(Box::new(NullDisposable) as Box<dyn Disposable>))
                    as Box<dyn FnOnce() -> Result<Box<dyn Disposable>, String>>,
            ],
        )
        .expect("activate");
    let catalog =
        ToolCatalog::build(&registry, vec![descriptor("fx", echo)]).expect("catalog builds");
    let policy = ApprovalPolicy::new(PolicyRule::Allow)
        .with_rule("mcp/fx/echo".to_string(), PolicyRule::Deny);
    let mut gate = ApprovalGate::headless(catalog, policy);
    let denied = gate.check("mcp/fx/echo", b"{\"text\":\"hi\"}");
    assert!(denied.is_err(), "deny rule refuses before dispatch");

    // The server saw initialize + tools/list, but no tools/call.
    let lines = receipt_lines(&receipt);
    assert!(
        lines.iter().all(|line| !line.starts_with("call ")),
        "denied tool never reached the server: {lines:?}"
    );
    std::fs::remove_file(&receipt).ok();
    client.shutdown();
}

#[test]
fn stdio_rejects_wrong_version() {
    let mut client = spawn_fixture("bad-version", None);
    let error = client.negotiate().unwrap_err();
    match error {
        McpError::Negotiate(detail) => {
            assert!(detail.contains("1999-01-01"), "{detail}");
            assert!(detail.contains("2025-03-26"), "{detail}");
        }
        other => panic!("expected Negotiate, got {other}"),
    }
}

/// SEP-2640: a server declaring the skills extension alongside
/// `resources` exposes its catalog; listing returns metadata only,
/// `skills/get` answers by URI, and a verified read checks the
/// manifest size and SHA-256 before returning bytes.
#[test]
fn stdio_skills_extension_lists_gets_and_verifies_files() {
    let mut client = spawn_fixture("skills", None);
    let caps = client.negotiate().expect("handshake");
    assert!(caps.skills, "skills extension detected: {caps:?}");
    assert!(caps.resources, "skills requires the resources capability");
    let skills = client.list_skills().expect("skills/list");
    assert_eq!(skills.len(), 1, "{skills:?}");
    assert_eq!(skills[0].uri, "skill://demo/SKILL.md");
    assert_eq!(skills[0].name, "demo");
    assert_eq!(skills[0].description, "Demo MCP skill");
    assert_eq!(skills[0].files.as_ref().map(Vec::len), Some(2));

    let fetched = client
        .get_skill("skill://demo/SKILL.md")
        .expect("skills/get");
    assert_eq!(fetched, skills[0]);

    let bytes = client
        .read_skill_file(&fetched, "skill://demo/SKILL.md")
        .expect("verified skill read");
    assert!(
        String::from_utf8_lossy(&bytes).starts_with("---\nname: demo"),
        "{:?}",
        String::from_utf8_lossy(&bytes)
    );
    let checklist = client
        .read_skill_file(&fetched, "skill://demo/references/checklist.md")
        .expect("verified supporting read");
    assert_eq!(checklist, b"# Checklist\n\nCheck the demo.\n");

    // A URI outside the manifest never reaches the server.
    let refused = client
        .read_skill_file(&fetched, "skill://demo/secret.txt")
        .unwrap_err();
    assert!(matches!(refused, McpError::Protocol(_)), "{refused}");
    client.shutdown();
}

/// A tampered file whose length matches the manifest is refused by the
/// SHA-256 check, and nothing is returned to the host.
#[test]
fn stdio_skills_digest_mismatch_is_refused() {
    let mut client = spawn_fixture("skills-tampered", None);
    let caps = client.negotiate().expect("handshake");
    assert!(caps.skills);
    let skills = client.list_skills().expect("skills/list");
    let error = client
        .read_skill_file(&skills[0], "skill://demo/SKILL.md")
        .unwrap_err();
    match error {
        McpError::Protocol(detail) => {
            assert!(detail.contains("sha256 mismatch"), "{detail}");
        }
        other => panic!("expected Protocol, got {other}"),
    }
    client.shutdown();
}

/// A server without the skills extension fails client-side as
/// `Protocol` before any request is sent.
#[test]
fn stdio_skills_unoffered_is_protocol_without_io() {
    let receipt = temp_receipt("no-skills");
    let mut client = spawn_fixture("good", Some(&receipt));
    assert!(!client.negotiate().expect("handshake").skills);
    let error = client.list_skills().unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    assert!(receipt_lines(&receipt).is_empty());
    client.shutdown();
}

#[test]
fn stdio_timeout_settles_unknown_and_never_replays() {
    let receipt = temp_receipt("slow");
    let bin = sibling_bin("fixture-mcp");
    let mut client = McpClient::spawn_stdio(
        "fx",
        bin.to_str().unwrap(),
        &["slow", "--receipt", receipt.to_str().unwrap()],
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_millis(300),
        },
    )
    .expect("fixture spawns");
    client.negotiate().expect("handshake");
    client.list_tools().expect("list");
    // The server parks instead of answering: the deadline fires.
    let error = client.call_tool("slow", "{}").unwrap_err();
    assert!(matches!(error, McpError::Timeout(_)), "{error}");
    // Exactly one write went out: one receipt line.
    assert_eq!(receipt_lines(&receipt).len(), 1);
    // The transport is poisoned: no retry, no reconnect, and the
    // second call cannot deliver either.
    let error = client.call_tool("slow", "{}").unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
    assert_eq!(receipt_lines(&receipt).len(), 1);
    std::fs::remove_file(&receipt).ok();
}

/// A server that stops draining stdin cannot hang the call past the
/// operation deadline: the request write runs inside the same budget
/// as the wait, and the timeout kills the child instead of hanging
/// the host thread. The payload exceeds the OS pipe buffer, so the
/// write blocks while the parked server reads nothing.
#[test]
fn a_stalled_stdin_fails_the_call_inside_the_deadline() {
    let bin = sibling_bin("fixture-mcp");
    let mut client = McpClient::spawn_stdio(
        "fx",
        bin.to_str().unwrap(),
        &["stall-stdin"],
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_secs(2),
        },
    )
    .expect("fixture spawns");
    client
        .negotiate()
        .expect("handshake answers before the stall");
    let big = "x".repeat(128 * 1024);
    let args = format!("{{\"text\":\"{big}\"}}");
    let start = std::time::Instant::now();
    let error = client
        .call_tool("echo", &args)
        .expect_err("a stalled write must fail");
    assert!(
        matches!(error, McpError::Timeout(_)),
        "a bounded write times out, never hangs: {error}"
    );
    assert!(
        start.elapsed() < Duration::from_secs(15),
        "the deadline bounds the whole call"
    );
    // The timed-out transport stays dead: no retry, no reconnect.
    let error = client.call_tool("echo", "{\"text\":\"hi\"}").unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
}

#[test]
fn stdio_crash_mid_session_is_transport_death() {
    // Two requests served (initialize + tools/list), then exit(1).
    let mut client = spawn_fixture("die-after=2", None);
    client.negotiate().expect("handshake");
    client.list_tools().expect("list served before crash");
    let error = client.call_tool("echo", "{\"text\":\"x\"}").unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
}

/// A server that dies mid-call must not be retried, and the call that
/// died must be the only one that was ever sent.
///
/// The contract's exactly-once rule covers "op timeout, **child
/// death**, EOF, HTTP close mid-stream" in one sentence, and the
/// timeout branch is proved with the receipt file
/// (`stdio_timeout_settles_unknown_and_never_replays`). The death
/// branch was not: `stdio_crash_mid_session_is_transport_death` spawns
/// the fixture with **no receipt** and never counts anything, so the
/// one branch where a client is most tempted to recover was the one
/// with no evidence.
///
/// That matters because a crash is what a reconnect-and-retry
/// implementation reaches for, and `tools/call` is the non-idempotent
/// op: a retry duplicates whatever the server was already doing. The
/// fixture counts every `tools/call` it receives, so "written at most
/// once" is countable rather than arguable.
#[test]
fn a_server_dying_mid_call_is_never_retried_or_reconnected() {
    let receipt = temp_receipt("die-after");
    let bin = sibling_bin("fixture-mcp");
    let mut client = McpClient::spawn_stdio(
        "fx",
        bin.to_str().unwrap(),
        &["die-after=2", "--receipt", receipt.to_str().unwrap()],
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_millis(500),
        },
    )
    .expect("fixture spawns");
    client.negotiate().expect("handshake");
    client.list_tools().expect("list served before the crash");
    // No `tools/call` has gone out yet, so any count is a retry.
    assert_eq!(receipt_lines(&receipt).len(), 0, "nothing was called yet");

    // This one is written, and the server dies without answering it.
    let error = client.call_tool("echo", "{\"text\":\"x\"}").unwrap_err();
    assert!(
        matches!(error, McpError::Transport(_)),
        "death mid-call is transport death with outcome unknown: {error}"
    );
    assert_eq!(
        receipt_lines(&receipt).len(),
        1,
        "exactly one call reached the wire, and it was never replayed"
    );

    // Anything the host tries afterwards must not reach the server
    // either: the client is poisoned, and a fresh client is the only
    // documented path back. A second call is refused locally.
    let error = client.call_tool("echo", "{\"text\":\"y\"}").unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
    assert_eq!(
        receipt_lines(&receipt).len(),
        1,
        "the retry after a death must not put a second non-idempotent call on the wire"
    );
    std::fs::remove_file(&receipt).ok();
}

#[test]
fn stdio_death_before_reply_is_transport() {
    // No reply at all: the awaiting handshake sees EOF.
    let mut client = spawn_fixture("die-on-init", None);
    let error = client.negotiate().unwrap_err();
    assert!(
        matches!(error, McpError::Transport(_)),
        "death before reply is transport death, never a half-handshake: {error}"
    );
}

#[test]
fn stdio_garbage_is_protocol_death() {
    let mut client = spawn_fixture("garbage", None);
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // Poisoned: the next op cannot proceed either.
    let error = client.list_tools().unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
}

#[test]
fn stdio_oversize_line_is_protocol_death() {
    let mut client = spawn_fixture("oversize", None);
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(
        matches!(error, McpError::Protocol(_)),
        "300KB line must fail closed: {error}"
    );
}

/// Server→client authority probes are refused inline while the
/// awaiting op still completes: `ping` gets `{}`, sampling/roots
/// get `-32601`. The receipt file records the fixture's view.
#[test]
fn stdio_server_authority_probes_are_refused_inline() {
    let receipt = temp_receipt("probe");
    let mut client = spawn_fixture("probe", Some(&receipt));
    client.negotiate().expect("handshake");
    let tools = client.list_tools().expect("list completes past probes");
    assert!(tools.iter().any(|t| t.name == "echo"));
    let lines = receipt_lines(&receipt);
    assert_eq!(lines.len(), 3, "{lines:?}");
    let ping = lines
        .iter()
        .find(|l| l.contains("srv-0"))
        .expect("ping log");
    assert!(ping.contains("\"result\":{}"), "{ping}");
    for probe in ["srv-1", "srv-2"] {
        let line = lines.iter().find(|l| l.contains(probe)).expect("probe log");
        assert!(line.contains("-32601"), "{line}");
        assert!(!line.contains("\"result\""), "{line}");
    }
    std::fs::remove_file(&receipt).ok();
    client.shutdown();
}

/// The inline refusal is deadline-bounded like the request write
/// above it. A peer that stops draining stdin — reachable precisely
/// here, because it has already emitted `MAX_PENDING_FRAMES` and the
/// read loop stopped draining it — would otherwise hang this thread
/// on the unbounded `write_line` past `op_deadline` with no kill.
/// The fixture floods server→client requests without reading stdin,
/// so the client's refusals fill the pipe and the write blocks; the
/// bounded twin must time out, kill the child, and surface a typed
/// error instead of hanging. The whole case is bounded by the op
/// deadline the test configures, so a regression shows up as a hang
/// this test cannot survive rather than as a red assertion.
#[test]
fn a_stalled_stdin_refusal_times_out_and_kills_instead_of_hanging() {
    let bin = sibling_bin("fixture-mcp");
    let bin_str = bin.to_str().expect("utf8 fixture path");
    let mut client = McpClient::spawn_stdio(
        "stall",
        bin_str,
        &["stall-refusal"],
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_secs(2),
        },
    )
    .expect("fixture spawns");
    client.negotiate().expect("handshake");
    let error = client
        .list_tools()
        .expect_err("a peer that never drains stdin must not hang the op");
    assert!(
        matches!(error, McpError::Timeout(_) | McpError::Transport(_)),
        "the stalled refusal surfaces a typed bounded failure: {error}"
    );
    client.shutdown();
}

#[test]
fn mapping_schema_is_lossy_but_exact_at_name_level() {
    // Unknown/compound JSON Schema types degrade to String; the
    // server stays the authoritative validator.
    let tool = McpTool {
        name: "weird".to_string(),
        description: String::new(),
        schema: match provider::parse_json(
            b"{\"type\":\"object\",\"properties\":{\"a\":{\"type\":\"array\"},\"o\":{\"type\":\"object\"},\"u\":{}},\"required\":[\"a\"]}",
        ) {
            Ok(value) => value,
            Err(error) => panic!("fixture schema parses: {error}"),
        },
    };
    let desc = descriptor("s", &tool);
    assert_eq!(desc.name, "mcp/s/weird");
    assert_eq!(desc.params.required.len(), 1);
    assert_eq!(
        desc.params.required[0].kind,
        pluginapi::approval::ParamKind::String
    );
    assert_eq!(desc.params.optional.len(), 2);
    // Missing inputSchema means no params at all.
    let bare = McpTool {
        name: "bare".to_string(),
        description: String::new(),
        schema: JVal::Obj(Vec::new()),
    };
    let desc = descriptor("s", &bare);
    assert!(desc.params.required.is_empty());
    assert!(desc.params.optional.is_empty());
}

// ---- Streamable-HTTP fixtures (in-process, loopback only) ----

/// Minimal scripted HTTP server: reads one request, checks the
/// session header when `expect_session` is set, writes `reply`,
/// optionally repeats. Returns the base URL and a log of request
/// targets the server saw.
fn serve_http(
    replies: Vec<HttpReply>,
    expect_session: Option<String>,
) -> (String, std::sync::mpsc::Receiver<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").expect("loopback bind");
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let (log_sender, log) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for reply in replies {
            let Ok((mut stream, _)) = listener.accept() else {
                return;
            };
            stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
            let mut raw = Vec::new();
            let mut chunk = [0u8; 4096];
            // Read head + declared body.
            loop {
                let Ok(n) = stream.read(&mut chunk) else {
                    return;
                };
                if n == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..n]);
                if let Some(i) = find_split(&raw) {
                    let head = String::from_utf8_lossy(&raw[..i]).to_string();
                    let body_len = content_length(&head);
                    if raw.len() >= i + 4 + body_len {
                        break;
                    }
                }
                if raw.len() > 1024 * 1024 {
                    return;
                }
            }
            let text = String::from_utf8_lossy(&raw).to_string();
            let split = find_split(&raw).unwrap_or(text.len());
            let head = text[..split.min(text.len())].to_string();
            let body = if split + 4 <= raw.len() {
                String::from_utf8_lossy(&raw[split + 4..]).to_string()
            } else {
                String::new()
            };
            let session = header_value(&head, "mcp-session-id");
            log_sender
                .send(format!(
                    "session={session:?} expect={expect_session:?} body={}",
                    snip(&body, 200)
                ))
                .ok();
            if let Some(expected) = &expect_session {
                if session.as_deref() != Some(expected.as_str()) {
                    let denied = "HTTP/1.1 400 bad session\r\ncontent-length: 0\r\nconnection: close\r\n\r\n";
                    stream.write_all(denied.as_bytes()).ok();
                    continue;
                }
            }
            match reply {
                HttpReply::Once(text) => {
                    stream.write_all(text.as_bytes()).ok();
                }
                HttpReply::StayOpen(text) => {
                    stream.write_all(text.as_bytes()).ok();
                    stream.flush().ok();
                    // The stream stays open: the server is waiting for
                    // server-to-client requests on it. The read
                    // returns when the client closes it.
                    let mut byte = [0u8; 1];
                    let _ = stream.read(&mut byte);
                }
                HttpReply::Hang => {
                    // Never answer: the client deadline must fire.
                    std::thread::park();
                }
                HttpReply::Die => {
                    return;
                }
            }
        }
    });
    (url, log)
}

enum HttpReply {
    Once(String),
    /// Writes the reply and then keeps the connection open, the way a
    /// streamable-HTTP server keeps the SSE stream it answers on.
    StayOpen(String),
    Hang,
    Die,
}

fn find_split(raw: &[u8]) -> Option<usize> {
    raw.windows(4).position(|w| w == b"\r\n\r\n")
}

fn content_length(head: &str) -> usize {
    header_value(head, "content-length")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0)
}

fn header_value(head: &str, name: &str) -> Option<String> {
    for line in head.lines().skip(1) {
        if line.to_ascii_lowercase().starts_with(&format!("{name}:")) {
            return Some(line[name.len() + 1..].trim().to_string());
        }
    }
    None
}

fn snip(text: &str, max: usize) -> String {
    text.chars().take(max).collect()
}

fn json_ok(body: &str) -> String {
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn init_ok() -> String {
    json_ok("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"h\",\"version\":\"0\"}}}")
}

fn init_no_caps() -> String {
    json_ok("{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{},\"serverInfo\":{\"name\":\"h\",\"version\":\"0\"}}}")
}

fn init_session() -> String {
    let body = "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":\"2025-03-26\",\"capabilities\":{\"tools\":{}},\"serverInfo\":{\"name\":\"h\",\"version\":\"0\"}}}";
    format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\nMCP-Session-Id: sess-1\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

#[test]
fn http_negotiate_call_and_session_resend() {
    let (url, log) = serve_http(
        vec![
            HttpReply::Once(init_session()),
            HttpReply::Once("HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string()),
            HttpReply::Once(json_ok("{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[{\"name\":\"echo\",\"description\":\"\",\"inputSchema\":{\"type\":\"object\"}}]}}")),
            HttpReply::Once(json_ok("{\"jsonrpc\":\"2.0\",\"id\":3,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"http-hi\"}]}}")),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let tools = client.list_tools().expect("list");
    assert_eq!(tools.len(), 1);
    let out = client.call_tool("echo", "{}").expect("call");
    assert_eq!(out, b"http-hi");
    // The server saw the session id resent after initialize.
    let seen: Vec<String> = log.try_iter().collect();
    assert!(seen.len() >= 4, "{seen:?}");
    assert!(
        seen[2].contains("session=Some(\"sess-1\")"),
        "session resent: {seen:?}"
    );
    client.shutdown();
}

#[test]
fn http_sse_stream_refuses_server_requests() {
    let probe = "{\"jsonrpc\":\"2.0\",\"id\":\"srv-9\",\"method\":\"sampling/createMessage\",\"params\":{}}";
    let answer = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"sse-hi\"}]}}";
    let sse = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\ndata: {probe}\n\ndata: {answer}\n\n"
    );
    // initialize, initialized-note, call stream, refusal POST.
    let (url, log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(sse),
            HttpReply::Once(json_ok(
                "{\"jsonrpc\":\"2.0\",\"id\":\"srv-9\",\"result\":{}}",
            )),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    // NOTE: no list_tools here — the scripted server queues the
    // SSE stream as the next reply, and negotiate already set the
    // tools cap from `initialize`.
    let out = client.call_tool("echo", "{}").expect("sse call");
    assert_eq!(out, b"sse-hi");
    let seen: Vec<String> = log.try_iter().collect();
    let refusal = seen
        .iter()
        .find(|l| l.contains("srv-9"))
        .expect("refusal POST: {seen:?}");
    assert!(refusal.contains("-32601"), "{refusal}");
    client.shutdown();
}

/// The refusal is "best-effort, on a fresh POST each, never retried on
/// failure" (`docs/design/mcp-adapter-v0.md`).
///
/// `http_sse_stream_refuses_server_requests` scripts a single
/// server->client request, so it proves the one-refusal case only.
/// This scripts three in one SSE stream and pins that each gets its
/// own POST, in arrival order, each correlated to its own id - a
/// client that answered one and dropped the rest would still satisfy
/// a single-request fixture.
#[test]
fn every_sse_server_request_gets_its_own_refusal_post() {
    let probe = |id: &str, method: &str| {
        format!("data: {{\"jsonrpc\":\"2.0\",\"id\":\"{id}\",\"method\":\"{method}\"}}\n\n")
    };
    let answer = "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"multi\"}]}}";
    let sse = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{}{}{}data: {answer}\n\n",
        probe("srv-1", "sampling/createMessage"),
        probe("srv-2", "roots/list"),
        probe("srv-3", "elicitation/create"),
    );
    let ok = |id: &str| {
        json_ok(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":\"{id}\",\"result\":{{}}}}"
        ))
    };
    // initialize, initialized-note, the SSE call, then one refusal
    // POST per server request.
    let (url, log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(sse),
            HttpReply::Once(ok("srv-1")),
            HttpReply::Once(ok("srv-2")),
            HttpReply::Once(ok("srv-3")),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    assert_eq!(client.call_tool("echo", "{}").expect("call"), b"multi");

    let seen: Vec<String> = log.try_iter().collect();
    for (id, method) in [
        ("srv-1", "sampling/createMessage"),
        ("srv-2", "roots/list"),
        ("srv-3", "elicitation/create"),
    ] {
        let hits: Vec<&String> = seen.iter().filter(|l| l.contains(id)).collect();
        assert_eq!(hits.len(), 1, "{id} refused exactly once: {seen:?}");
        let refusal = hits[0];
        assert!(refusal.contains("-32601"), "{id}: {refusal}");
        // The refusal names the method it refused, so an operator can
        // tell three refusals apart rather than seeing three identical
        // -32601 lines.
        assert!(refusal.contains(method), "{id} names {method}: {refusal}");
    }
    client.shutdown();
}

/// An HTTP reply is capped in total at `MAX_MCP_LINE_BYTES + 65536`
/// bytes, refused as `Protocol` ("reply past byte cap").
///
/// This is the bound that keeps the pending-refusal queue finite: the
/// read loop turns each server->client request in the stream into one
/// queued refusal line, so without a cap on the reply a server could
/// grow host memory with request-shaped SSE events. `stdio` already
/// had a per-line cap fixture (`stdio_oversize_line_is_protocol_death`);
/// the HTTP total-reply cap had none, and no doc line either.
///
/// Each SSE event stays under the parser's own 64 KiB line cap, so it
/// is the *total* that trips - the bound being pinned here.
#[test]
fn an_oversize_http_reply_is_refused_before_any_refusal_queue_grows() {
    let padding = "x".repeat(30 * 1024);
    let mut events = String::new();
    for id in 0..12 {
        events.push_str(&format!(
            "data: {{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"sampling/createMessage\",\"params\":{{\"x\":\"{padding}\"}}}}\n\n"
        ));
    }
    let sse = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{events}"
    );
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(sse),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.call_tool("echo", "{}").unwrap_err();
    assert!(
        matches!(&error, McpError::Protocol(m) if m.contains("reply past byte cap")),
        "an oversize reply is a Protocol cap refusal, not a timeout or transport death: {error}"
    );
}

/// One SSE line past the parser's 64 KiB cap is also `Protocol`, with
/// its own message. That line cap is the provider's `MAX_LINE_BYTES`,
/// which is tighter than the 256 KiB stdio line cap the doc quotes, so
/// the two refusals are distinguishable rather than both "too big".
#[test]
fn an_oversize_http_sse_line_is_protocol_rather_than_a_read_failure() {
    let huge = "x".repeat(provider::MAX_LINE_BYTES + 1024);
    let event =
        format!("data: {{\"jsonrpc\":\"2.0\",\"id\":9,\"method\":\"x\",\"p\":\"{huge}\"}}\n\n");
    let sse = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n{event}"
    );
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(sse),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.call_tool("echo", "{}").unwrap_err();
    assert!(
        matches!(&error, McpError::Protocol(m) if m.contains("SSE line exceeds")),
        "one oversize SSE line is an SSE parse refusal: {error}"
    );
}

/// The transports section caps "per call result" at
/// `MAX_RESULT_BYTES = 65536` and then says "past either cap the
/// transport dies loudly". That second half is only true of the
/// *line* cap: an oversize result is a `Protocol` refusal naming the
/// limit, the connection stays in sync, and the next call on it is
/// answered normally — a result too big to pass is a bad result, not
/// a dead transport.
///
/// No fixture drove this cap. The other two byte-cap fixtures
/// (`an_oversize_http_reply_is_refused_before_any_refusal_queue_grows`,
/// `an_oversize_http_sse_line_is_protocol_rather_than_a_read_failure`)
/// trip the 320 KiB reply total and the 64 KiB SSE line, both far
/// above the result cap, so turning the `>` into a `>=`, raising the
/// constant, or quietly truncating the text block would all have
/// shipped green.
///
/// Ordering matters here: the reply cap is checked on the wire, the
/// result cap after the reply is parsed, so a 64 KiB result is a
/// result-cap case and not a reply-cap case. The at-cap call is
/// therefore part of the same fixture - it is what proves the check
/// did not simply vanish along with the `<`.
#[test]
fn an_oversize_call_result_is_refused_and_the_session_survives() {
    // A documented number, not "some limit": the doc writes
    // `MAX_RESULT_BYTES = 65536`, so moving the constant has to break
    // this fixture rather than quietly change the contract.
    assert_eq!(
        MAX_RESULT_BYTES, 65_536,
        "docs/design/mcp-adapter-v0.md: `MAX_RESULT_BYTES = 65536`"
    );
    let result = |id: u32, text: &str| {
        json_ok(&format!(
            "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{{\"content\":[{{\"type\":\"text\",\"text\":\"{text}\"}}]}}}}"
        ))
    };
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            // Exactly the cap: accepted, and delivered whole.
            HttpReply::Once(result(2, &"x".repeat(MAX_RESULT_BYTES))),
            // One byte over: refused, and the refusal names the bound.
            HttpReply::Once(result(3, &"x".repeat(MAX_RESULT_BYTES + 1))),
            // The connection is still usable afterwards.
            HttpReply::Once(result(4, "still-here")),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");

    let at_cap = client
        .call_tool("echo", "{}")
        .expect("a result of exactly MAX_RESULT_BYTES is not too large");
    assert_eq!(
        at_cap.len(),
        MAX_RESULT_BYTES,
        "the at-cap result arrives whole, not truncated"
    );

    let error = client.call_tool("echo", "{}").unwrap_err();
    match &error {
        McpError::Protocol(message) => {
            assert!(
                message.contains(&format!("limit is {MAX_RESULT_BYTES}")),
                "the refusal names the limit it hit: {message}"
            );
            assert!(
                message.contains(&(MAX_RESULT_BYTES + 1).to_string()),
                "the refusal names the size it got: {message}"
            );
        }
        other => panic!("an oversize result is a Protocol refusal, not {other:?}"),
    }

    // Not a poisoned transport: the refusal consumed exactly one
    // reply, so the next call is answered. This is the sentence in
    // the doc that was wrong, and the contrast with
    // `stdio_garbage_is_protocol_death` (which *is* poisoned) is the
    // whole difference between the two caps.
    assert_eq!(
        client.call_tool("echo", "{}").expect("session survives"),
        b"still-here"
    );
    client.shutdown();
}

/// A server offering no families: tool/resource/prompt ops fail
/// client-side as `Protocol` without touching the transport (no
/// third request reaches the server).
#[test]
fn http_unoffered_family_is_protocol_without_io() {
    let (url, log) = serve_http(
        vec![
            HttpReply::Once(init_no_caps()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(
        matches!(error, McpError::Protocol(_)),
        "un-offered tools fail before I/O: {error}"
    );
    let error = client.call_tool("echo", "{}").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    let error = client.read_resource("mcp://h/x").unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    // Only initialize + initialized-note arrived; nothing else.
    let seen: Vec<String> = log.try_iter().collect();
    assert_eq!(seen.len(), 2, "{seen:?}");
    client.shutdown();
}

#[test]
fn http_202_without_result_is_protocol_error() {
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(matches!(error, McpError::Protocol(_)), "{error}");
    client.shutdown();
}

#[test]
fn http_slow_server_times_out_without_replay() {
    let (url, log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Hang,
        ],
        None,
    );
    let mut client = McpClient::connect_http(
        "h",
        &url,
        McpConfig {
            handshake_deadline: Duration::from_secs(5),
            op_deadline: Duration::from_millis(300),
        },
    )
    .expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.call_tool("echo", "{}").unwrap_err();
    assert!(matches!(error, McpError::Timeout(_)), "{error}");
    // One POST went out for the call: hang received it, no second
    // attempt follows (the client's next op would open a new POST,
    // but this client never retries the failed call itself).
    let seen: Vec<String> = log.try_iter().collect();
    let calls = seen.iter().filter(|l| l.contains("tools/call")).count();
    assert_eq!(calls, 1, "{seen:?}");
    client.shutdown();
}

#[test]
fn http_transport_death_is_transport_error() {
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Die,
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(matches!(error, McpError::Transport(_)), "{error}");
    client.shutdown();
}

#[test]
fn http_status_errors_surface_code_and_head() {
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::Once(
                "HTTP/1.1 500 boom\r\ncontent-length: 0\r\nconnection: close\r\n\r\n".to_string(),
            ),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let error = client.list_tools().unwrap_err();
    assert!(
        matches!(error, McpError::Server { code: 500, .. }),
        "{error}"
    );
    client.shutdown();
}

#[test]
fn http_refuses_non_http_urls() {
    assert!(McpClient::connect_http("h", "https://127.0.0.1:1/", quick()).is_err());
    assert!(McpClient::connect_http("h", "http://[::1]:80/", quick()).is_err());
    assert!(McpClient::connect_http("h", "http:///mcp", quick()).is_err());
}

/// The matrix says a version mismatch means "negotiate fails, no calls
/// issued". The refusal is tested; the *consequence* is not.
/// `stdio_rejects_wrong_version` stops at the error and never asks the
/// client what it can do next, so nothing checked that a client left
/// un-negotiated is inert.
///
/// That is the half worth pinning. A client whose handshake failed still
/// holds a live stdio pipe to a real server, so every op has a transport
/// it *could* use. What stops it is the `negotiated` flag, and the flag
/// is only correct if it is set after the version check rather than
/// before it. Set it one line too early and a client would treat a
/// version-mismatched server as negotiated and issue calls against a
/// protocol the two sides do not share — which is the silent downgrade
/// the compatibility document rules out, reached through a different
/// door.
///
/// The second assertion is the capabilities half of the same gate: a
/// server that negotiates cleanly but offers no tools must refuse tool
/// calls, so `capabilities` really does decide which families may be
/// called rather than merely being recorded.
#[test]
fn a_failed_or_capless_negotiation_issues_no_calls() {
    // A version-mismatched server. Negotiation fails...
    let mut client = spawn_fixture("bad-version", None);
    client
        .negotiate()
        .expect_err("the version mismatch is refused");
    // ...and the client is inert afterwards. Every family refuses, and
    // it refuses on the negotiation flag rather than on anything the
    // server said.
    for (label, outcome) in [
        ("tools/list", client.list_tools().map(|_| ())),
        ("resources/list", client.list_resources().map(|_| ())),
        ("prompts/list", client.list_prompts().map(|_| ())),
        ("tools/call", client.call_tool("any", "{}").map(|_| ())),
        ("resources/read", client.read_resource("any").map(|_| ())),
        ("prompts/get", client.get_prompt("any", "{}").map(|_| ())),
    ] {
        match outcome {
            Err(McpError::Protocol(detail)) => assert!(
                detail.contains("negotiate first"),
                "{label} refuses because negotiation never completed: {detail}"
            ),
            other => panic!("{label} must be refused, got {other:?}"),
        }
    }
    drop(client);

    // A server that negotiates cleanly but offers no capabilities at
    // all. Negotiation itself succeeds — the version matched — so the
    // refusal has to come from the capabilities, not the flag.
    let mut client = spawn_fixture("no-caps", None);
    let caps = client
        .negotiate()
        .expect("a matching version negotiates even with no capabilities");
    assert!(
        !caps.tools && !caps.resources && !caps.prompts,
        "the fixture really offers nothing: {caps:?}"
    );
    match client.list_tools() {
        Err(McpError::Protocol(detail)) => assert!(
            detail.contains("did not offer tools"),
            "tools are refused because the server did not offer them: {detail}"
        ),
        other => panic!("tools/list must be refused, got {other:?}"),
    }
    assert!(
        client.call_tool("any", "{}").is_err(),
        "and so is tools/call: the family is not offered"
    );
    assert!(
        client.list_resources().is_err() && client.list_prompts().is_err(),
        "every un-offered family is refused the same way"
    );
}

/// A streamable-HTTP server answers on a stream it then keeps open.
///
/// The client used to read the whole reply to EOF before it looked at
/// it, so a server that keeps the stream open was never answered:
/// the reply that had already arrived was discarded at the deadline
/// and the call reported a timeout.
#[test]
fn an_sse_reply_is_answered_before_the_server_closes_the_stream() {
    let answer =
        "{\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"content\":[{\"type\":\"text\",\"text\":\"stay-open\"}]}}";
    let sse = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: keep-alive\r\n\r\ndata: {answer}\n\n"
    );
    let (url, _log) = serve_http(
        vec![
            HttpReply::Once(init_ok()),
            HttpReply::Once(
                "HTTP/1.1 202 Accepted\r\ncontent-length: 0\r\nconnection: close\r\n\r\n"
                    .to_string(),
            ),
            HttpReply::StayOpen(sse),
        ],
        None,
    );
    let mut client = McpClient::connect_http("h", &url, quick()).expect("http attach");
    client.negotiate().expect("handshake");
    let out = client
        .call_tool("echo", "{}")
        .expect("the reply that arrived is the answer");
    assert_eq!(out, b"stay-open");
    client.shutdown();
}
