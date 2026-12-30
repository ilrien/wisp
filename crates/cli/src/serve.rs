//! `wisp serve [project-root] [--port <port>] [--demo] [--auth <shape>]`: the loopback
//! session HTTP API and NDJSON event stream.
//!
//! The contract is `docs/design/session-http-api-v0.md`. The server is
//! a loopback-only façade over the durable journal and the same
//! `wisp exec` runtime the CLI runs; it owns no second record, adds no
//! authority, and matches every turn child to the session id its root
//! journals under through the `WISP_SESSION_ID` launch seam.

use crate::answer::{self, AnswerKind, ParkKind, SubmitOutcome};
use crate::route_auth::{self, AuthSelection, RouteAuth};
use crate::web::query_params;
use crate::web::read_result;
use crate::web::FinalResult;
use crate::web_state::json_string;
use corelib::inbox::{self, SteerMessage};
use corelib::segments::SegmentShape;
use corelib::{Sequence, SessionId};
use frontend::events_json::event_to_json;
use frontend::headless::HeadlessRunner;
use frontend::{HostError, ReplayResult};
use provider::{parse_json, JVal};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::Receiver;
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const MAX_HEAD_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_MESSAGE_BYTES: usize = 8192;
const MAX_QUEUED_MESSAGES: usize = 32;
const MAX_WORKERS: usize = 64;
const STREAM_VERSION: u32 = 1;
const INFO_VERSION: u32 = 1;
const STREAM_POLL_MS: u64 = 50;
const STREAM_RECOVERY_WAIT: Duration = Duration::from_secs(5);
const CANCEL_WAIT: Duration = Duration::from_secs(10);
const CONTROL_WAIT: Duration = Duration::from_secs(120);
const REPLY_LIMIT: usize = 4096;
const TRUNCATED_SUFFIX: &str = "\n…[truncated]";
const STREAM_ENDED_LINE: &[u8] = b"{\"$wisp\":\"stream.ended\"}\n";
const MAX_STUBS: usize = 32;
const MAX_STUB_OUTPUT_BYTES: usize = 16 * 1024;
const MAX_STUB_TOTAL_BYTES: usize = 32 * 1024;
const STUB_ENV: &str = "WISP_SESSION_STUBS";

pub fn run(root: &Path, port: u16, demo: bool, auth: AuthSelection) {
    if let Err(error) = listen(root, port, demo, auth) {
        eprintln!("wisp serve: {error}");
        std::process::exit(1);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StubRule {
    pub(crate) tool: String,
    pub(crate) output: String,
}

#[derive(Default)]
pub(crate) struct ServeState {
    runs: BTreeMap<String, Run>,
    busy: BTreeSet<String>,
    ended: BTreeSet<String>,
    stubs: BTreeMap<String, Vec<StubRule>>,
    cancelled: BTreeSet<String>,
    next_token: u64,
}

pub(crate) struct Host {
    pub(crate) root: PathBuf,
    pub(crate) address: String,
    auth: RouteAuth,
    demo: bool,
    state: Mutex<ServeState>,
}

struct Run {
    child: Option<Child>,
    result: Receiver<FinalResult>,
    outcome: FinalResult,
    settled: bool,
    queued: VecDeque<String>,
}

impl Run {
    fn poll(&mut self) {
        let Some(child) = self.child.as_mut() else {
            return;
        };
        match child.try_wait() {
            Ok(Some(_)) => {}
            _ => return,
        }
        self.child = None;
        self.outcome = self
            .result
            .recv_timeout(Duration::from_millis(100))
            .unwrap_or_default();
        self.settled = true;
    }

    fn stop(&mut self, timeout: Duration) -> bool {
        let Some(mut child) = self.child.take() else {
            return false;
        };
        #[cfg(unix)]
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_child(&child),
            rustix::process::Signal::INT,
        );
        #[cfg(not(unix))]
        let _ = child.kill();
        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait() {
                Ok(Some(_)) => break,
                _ if Instant::now() >= deadline => {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                _ => std::thread::sleep(Duration::from_millis(20)),
            }
        }
        self.outcome = self
            .result
            .recv_timeout(Duration::from_secs(2))
            .unwrap_or_default();
        self.settled = true;
        true
    }
}

fn listen(root: &Path, port: u16, demo: bool, auth: AuthSelection) -> Result<(), String> {
    let root = root
        .canonicalize()
        .map_err(|error| format!("cannot resolve project root {}: {error}", root.display()))?;
    if !root.is_dir() {
        return Err(format!(
            "project root is not a directory: {}",
            root.display()
        ));
    }
    std::fs::read_dir(&root)
        .map_err(|error| format!("cannot read project root {}: {error}", root.display()))?;
    let listener = TcpListener::bind(("127.0.0.1", port))
        .map_err(|error| format!("cannot bind 127.0.0.1:{port}: {error}"))?;
    let address = listener
        .local_addr()
        .map_err(|error| format!("cannot read the listener address: {error}"))?
        .to_string();
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| format!("cannot read randomness: {error}"))?;
    let token = corelib::b64_encode(&bytes);
    println!("Wisp serve listening at http://{address}/#{token}");
    println!("Project root: {}", root.display());
    let host = Arc::new(Host {
        root,
        address,
        auth: RouteAuth::from_selection(auth, token),
        demo,
        state: Mutex::new(ServeState::default()),
    });
    let weak = Arc::downgrade(&host);
    std::thread::spawn(move || monitor(weak));
    let mut workers: Vec<std::thread::JoinHandle<()>> = Vec::new();
    for incoming in listener.incoming() {
        let Ok(mut stream) = incoming else {
            continue;
        };
        workers.retain(|worker| !worker.is_finished());
        if workers.len() >= MAX_WORKERS {
            continue;
        }
        let host = Arc::clone(&host);
        workers.push(std::thread::spawn(move || handle(&mut stream, &host)));
    }
    Ok(())
}

fn monitor(weak: Weak<Host>) {
    while let Some(host) = weak.upgrade() {
        {
            let mut state = host.state.lock().expect("serve state");
            let keys: Vec<String> = state.runs.keys().cloned().collect();
            for sid in keys {
                let blocked = state.busy.contains(&sid) || state.ended.contains(&sid);
                let (next, remaining) = {
                    let Some(run) = state.runs.get_mut(&sid) else {
                        continue;
                    };
                    run.poll();
                    if !run.settled || blocked {
                        (None, VecDeque::new())
                    } else {
                        let next = run.queued.pop_front();
                        let remaining = std::mem::take(&mut run.queued);
                        (next, remaining)
                    }
                };
                if blocked {
                    continue;
                }
                match next {
                    Some(prompt) => {
                        let Some(root) = find_root(&host.root, &sid) else {
                            state.runs.remove(&sid);
                            continue;
                        };
                        let stubs = state.stubs.get(&sid).cloned().unwrap_or_default();
                        match spawn_turn(&host, &sid, &root, &prompt, &stubs) {
                            Ok(mut run) => {
                                run.queued = remaining;
                                state.runs.insert(sid, run);
                            }
                            Err(_) => {
                                state.runs.remove(&sid);
                            }
                        }
                    }
                    None => {
                        let settled = state.runs.get(&sid).is_some_and(|run| run.settled);
                        if settled {
                            state.runs.remove(&sid);
                        }
                    }
                }
            }
        }
        drop(host);
        std::thread::sleep(Duration::from_millis(STREAM_POLL_MS));
    }
}

fn spawn_exec(
    host: &Host,
    root: &Path,
    session_id: &str,
    line: &str,
    demo: bool,
    stubs: &[StubRule],
) -> Result<(Child, Receiver<FinalResult>), String> {
    let executable =
        std::env::current_exe().map_err(|error| format!("cannot locate wisp: {error}"))?;
    let mut command = Command::new(executable);
    let ui_wait_secs = std::env::var("WISP_UI_ANSWER_WAIT_SECS")
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .unwrap_or(300);
    command
        .current_dir(&host.root)
        .env("WISP_SESSION_ID", session_id)
        .env("WISP_WEB_UI_APPROVAL", "1")
        .env("WISP_UI_ANSWER_WAIT_SECS", ui_wait_secs.to_string())
        .args(["exec", "--format", "final-json", "--session-root"])
        .arg(root);
    if stubs.is_empty() {
        command.env_remove(STUB_ENV);
    } else {
        command.env(STUB_ENV, stubs_array_json(stubs));
    }
    if demo {
        command.arg("--demo");
    }
    command
        .arg("--")
        .arg(line)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot start wisp exec: {error}"))?;
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return Err("piped exec result missing".to_string());
    };
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(read_result(stdout));
    });
    Ok((child, receiver))
}

fn spawn_turn(
    host: &Host,
    session_id: &str,
    root: &Path,
    prompt: &str,
    stubs: &[StubRule],
) -> Result<Run, String> {
    let (child, result) = spawn_exec(host, root, session_id, prompt, host.demo, stubs)?;
    Ok(Run {
        child: Some(child),
        result,
        outcome: FinalResult::default(),
        settled: false,
        queued: VecDeque::new(),
    })
}

/// A host for a non-listening surface (`wisp acp`): the same session
/// allocator, project root, and turn child shape, with no listener or
/// bearer token behind it.
pub(crate) fn embedded_host(root: PathBuf, demo: bool) -> Host {
    Host {
        root,
        address: String::new(),
        auth: RouteAuth::Bearer {
            token: String::new(),
        },
        demo,
        state: Mutex::new(ServeState::default()),
    }
}

/// One turn child spawned by the session API's exec shape and the
/// final-result receiver its stdout feeds.
pub(crate) struct TurnChild {
    pub(crate) child: Child,
    pub(crate) result: Receiver<FinalResult>,
}

/// Spawn one ordinary exec turn child in the given session root; the
/// caller owns the child's life and reads its final result.
pub(crate) fn spawn_turn_child(
    host: &Host,
    root: &Path,
    session_id: &str,
    prompt: &str,
) -> Result<TurnChild, String> {
    let (child, result) = spawn_exec(host, root, session_id, prompt, host.demo, &[])?;
    Ok(TurnChild { child, result })
}

pub(crate) struct ApiError {
    pub(crate) status: u16,
    pub(crate) code: &'static str,
    pub(crate) message: String,
}

impl ApiError {
    fn new(status: u16, code: &'static str, message: impl Into<String>) -> Self {
        Self {
            status,
            code,
            message: message.into(),
        }
    }
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new(400, "invalid_request", message)
}

fn bad_request() -> ApiError {
    ApiError::new(400, "invalid_request", "Invalid HTTP request")
}

fn not_active() -> ApiError {
    ApiError::new(409, "session_not_active", "Session is not active")
}

fn busy() -> ApiError {
    ApiError::new(
        409,
        "session_busy",
        "Session has a turn or control in progress",
    )
}

fn question_not_found() -> ApiError {
    ApiError::new(
        404,
        "question_not_found",
        "No parked question with that id in this session",
    )
}

struct Request {
    method: String,
    target: String,
    headers: BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut TcpStream) -> Result<Request, ApiError> {
    let mut buf: Vec<u8> = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(position) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
            if position > MAX_HEAD_BYTES {
                return Err(ApiError::new(
                    413,
                    "payload_too_large",
                    "Request headers exceed the 16384-byte limit",
                ));
            }
            break position;
        }
        if buf.len() > MAX_HEAD_BYTES {
            return Err(ApiError::new(
                413,
                "payload_too_large",
                "Request headers exceed the 16384-byte limit",
            ));
        }
        let read = stream.read(&mut chunk).map_err(|_| bad_request())?;
        if read == 0 {
            return Err(bad_request());
        }
        buf.extend_from_slice(&chunk[..read]);
    };
    let head = std::str::from_utf8(&buf[..head_end]).map_err(|_| bad_request())?;
    let mut lines = head.split("\r\n");
    let request_line = lines.next().ok_or_else(bad_request)?;
    let mut parts = request_line.split(' ');
    let method = parts.next().ok_or_else(bad_request)?;
    let target = parts.next().ok_or_else(bad_request)?;
    if parts.next() != Some("HTTP/1.1") || parts.next().is_some() {
        return Err(bad_request());
    }
    if method.is_empty() || !method.bytes().all(|byte| byte.is_ascii_uppercase()) {
        return Err(bad_request());
    }
    if !target.starts_with('/') {
        return Err(bad_request());
    }
    let mut headers: BTreeMap<String, String> = BTreeMap::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or_else(bad_request)?;
        if name.is_empty() || name.trim() != name {
            return Err(bad_request());
        }
        let key = name.to_ascii_lowercase();
        if key == "transfer-encoding" {
            return Err(bad_request());
        }
        if headers.insert(key, value.trim().to_string()).is_some() {
            return Err(bad_request());
        }
    }
    let content_length = match headers.get("content-length") {
        Some(raw) => raw.parse::<usize>().map_err(|_| bad_request())?,
        None => 0,
    };
    if content_length > MAX_BODY_BYTES {
        return Err(ApiError::new(
            413,
            "payload_too_large",
            "Request body exceeds the 65536-byte limit",
        ));
    }
    let mut body = buf[head_end + 4..].to_vec();
    if body.len() > content_length {
        return Err(bad_request());
    }
    while body.len() < content_length {
        let need = content_length - body.len();
        let mut piece = vec![0u8; need.min(4096)];
        let read = stream.read(&mut piece).map_err(|_| bad_request())?;
        if read == 0 {
            return Err(bad_request());
        }
        body.extend_from_slice(&piece[..read]);
    }
    Ok(Request {
        method: method.to_string(),
        target: target.to_string(),
        headers,
        body,
    })
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        202 => "Accepted",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

pub(crate) fn respond_json(stream: &mut TcpStream, status: u16, body: &str) {
    let challenge = if status == 401 { Some("Bearer") } else { None };
    respond_json_with_challenge(stream, status, body, challenge);
}

pub(crate) fn respond_json_with_challenge(
    stream: &mut TcpStream,
    status: u16,
    body: &str,
    challenge: Option<&str>,
) {
    let reason = reason_phrase(status);
    let authenticate = match challenge {
        Some(value) => format!("WWW-Authenticate: {value}\r\n"),
        None => String::new(),
    };
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n{authenticate}\r\n",
        body.len()
    );
    let _ = stream
        .write_all(head.as_bytes())
        .and_then(|()| stream.write_all(body.as_bytes()));
}

pub(crate) fn respond_empty(stream: &mut TcpStream, status: u16) {
    let reason = reason_phrase(status);
    let head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: 0\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\r\n"
    );
    let _ = stream.write_all(head.as_bytes());
}

fn respond_error(stream: &mut TcpStream, error: &ApiError) {
    let challenge = if error.status == 401 {
        Some("Bearer")
    } else {
        None
    };
    respond_error_with_challenge(stream, error, challenge);
}

fn respond_error_with_challenge(stream: &mut TcpStream, error: &ApiError, challenge: Option<&str>) {
    let body = format!(
        r#"{{"ok":false,"code":{},"error":{}}}"#,
        json_string(error.code),
        json_string(&error.message)
    );
    respond_json_with_challenge(stream, error.status, &body, challenge);
}

enum Route {
    Health,
    Info,
    Create,
    Send(String),
    Cancel(String),
    Compact(String),
    Clear(String),
    End(String),
    Answer(String),
    Stubs(String),
    Stream(String),
    AgentCard,
    A2a,
    Mcp,
    Unknown,
}

impl Route {
    fn allows(&self, method: &str) -> bool {
        match self {
            Route::Health | Route::Info | Route::Stream(_) | Route::AgentCard => method == "GET",
            Route::Stubs(_) => method == "GET" || method == "POST",
            Route::A2a => method == "POST",
            Route::Mcp => method == "POST",
            Route::Unknown => true,
            _ => method == "POST",
        }
    }
}

fn decode_segment(raw: &str) -> Option<String> {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let high = hex_digit(*bytes.get(index + 1)?)?;
            let low = hex_digit(*bytes.get(index + 2)?)?;
            out.push(high * 16 + low);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn path_session_id(raw: &str) -> Result<String, ApiError> {
    decode_segment(raw)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| invalid("Session id in path is invalid"))
}

fn classify(path: &str) -> Result<Route, ApiError> {
    let rest = path
        .strip_prefix('/')
        .ok_or_else(|| invalid("Request path must start with '/'"))?;
    let segments: Vec<&str> = rest.split('/').collect();
    Ok(match segments.as_slice() {
        [".well-known", "agent-card.json"] => Route::AgentCard,
        ["eve", "v1", "a2a"] => Route::A2a,
        ["eve", "v1", "mcp"] => Route::Mcp,
        ["eve", "v1", "health"] => Route::Health,
        ["eve", "v1", "info"] => Route::Info,
        ["eve", "v1", "session"] => Route::Create,
        ["eve", "v1", "session", raw] => Route::Send(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "cancel"] => Route::Cancel(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "compact"] => Route::Compact(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "clear"] => Route::Clear(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "end"] | ["eve", "v1", "session", raw, "reset"] => {
            Route::End(path_session_id(raw)?)
        }
        ["eve", "v1", "session", raw, "answer"] => Route::Answer(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "stubs"] => Route::Stubs(path_session_id(raw)?),
        ["eve", "v1", "session", raw, "stream"] => Route::Stream(path_session_id(raw)?),
        _ => Route::Unknown,
    })
}

fn handle(stream: &mut TcpStream, host: &Host) {
    let limit = Duration::from_secs(5);
    let _ = stream.set_read_timeout(Some(limit));
    let _ = stream.set_write_timeout(Some(limit));
    let request = match read_request(stream) {
        Ok(request) => request,
        Err(error) => {
            respond_error(stream, &error);
            return;
        }
    };
    if request.headers.get("host") != Some(&host.address) {
        respond_error(
            stream,
            &ApiError::new(
                403,
                "forbidden",
                "Host header does not match the listener address",
            ),
        );
        return;
    }
    let (path, query) = request
        .target
        .split_once('?')
        .unwrap_or((request.target.as_str(), ""));
    let public = request.method == "GET"
        && (path == "/eve/v1/health" || path == "/.well-known/agent-card.json");
    if !public && !host.auth.verify(&request.headers, route_auth::now_secs()) {
        if path == crate::mcp_server::MCP_PATH {
            crate::mcp_server::unauthorized(stream);
            return;
        }
        respond_error_with_challenge(
            stream,
            &ApiError::new(401, "unauthorized", host.auth.unauthorized_message()),
            host.auth.challenge(),
        );
        return;
    }
    let route = match classify(path) {
        Ok(route) => route,
        Err(error) => {
            respond_error(stream, &error);
            return;
        }
    };
    if !route.allows(&request.method) {
        respond_error(
            stream,
            &ApiError::new(
                405,
                "method_not_allowed",
                "Method not allowed for this route",
            ),
        );
        return;
    }
    if let Err(error) = dispatch(stream, host, &route, &request, query) {
        respond_error(stream, &error);
    }
}

fn dispatch(
    stream: &mut TcpStream,
    host: &Host,
    route: &Route,
    request: &Request,
    query: &str,
) -> Result<(), ApiError> {
    match route {
        Route::Health => respond_json(stream, 200, r#"{"ok":true,"status":"ready"}"#),
        Route::Info => {
            let body = format!(
                r#"{{"ok":true,"infoVersion":{INFO_VERSION},"agent":"wisp","version":{},"demo":{},"root":{},"streamVersion":{STREAM_VERSION}}}"#,
                json_string(env!("CARGO_PKG_VERSION")),
                host.demo,
                json_string(&host.root.display().to_string()),
            );
            respond_json(stream, 200, &body);
        }
        Route::Create => {
            let (status, body) = create_route(host, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Send(sid) => {
            let (root, _id) = require_session(&host.root, sid)?;
            let (status, body) = send_route(host, sid, &root, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Cancel(sid) => {
            require_session(&host.root, sid)?;
            let (status, body) = cancel_route(host, sid, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Compact(sid) => {
            let (root, _id) = require_session(&host.root, sid)?;
            let (status, body) = compact_route(host, sid, &root, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Clear(sid) => {
            let (root, _id) = require_session(&host.root, sid)?;
            let (status, body) = clear_route(host, sid, &root, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::End(sid) => {
            require_session(&host.root, sid)?;
            let (status, body) = end_route(host, sid, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Answer(sid) => {
            let (root, _id) = require_session(&host.root, sid)?;
            let (status, body) = answer_route(host, sid, &root, &request.body)?;
            respond_json(stream, status, &body);
        }
        Route::Stubs(sid) => {
            require_session(&host.root, sid)?;
            match request.method.as_str() {
                "GET" => {
                    let stubs = host
                        .state
                        .lock()
                        .expect("serve state")
                        .stubs
                        .get(sid)
                        .cloned()
                        .unwrap_or_default();
                    respond_json(stream, 200, &stubs_response(sid, &stubs));
                }
                _ => {
                    let (status, body) = install_stubs_route(host, sid, &request.body)?;
                    respond_json(stream, status, &body);
                }
            }
        }
        Route::Stream(sid) => {
            let (root, id) = require_session(&host.root, sid)?;
            stream_route(stream, host, &root, &id, sid, query)?;
        }
        Route::AgentCard => {
            let body = crate::a2a::agent_card(host);
            respond_json(stream, 200, &body);
        }
        Route::A2a => {
            crate::a2a::handle(stream, host, &request.headers, &request.body)?;
        }
        Route::Mcp => {
            crate::mcp_server::handle(stream, host, &request.headers, &request.body)?;
        }
        Route::Unknown => {
            return Err(ApiError::new(404, "unknown_route", "Unknown route"));
        }
    }
    Ok(())
}

fn parse_body(body: &[u8], accepted: &[&str]) -> Result<Vec<(String, JVal)>, ApiError> {
    let trimmed = body.trim_ascii();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let doc = parse_json(trimmed).map_err(|_| invalid("Request body must be a JSON object"))?;
    let JVal::Obj(pairs) = doc else {
        return Err(invalid("Request body must be a JSON object"));
    };
    for (key, _) in &pairs {
        if !accepted.contains(&key.as_str()) {
            let names = if accepted.is_empty() {
                "none".to_string()
            } else {
                accepted.join(", ")
            };
            return Err(invalid(format!(
                "Unknown field {key:?}; accepted fields: {names}"
            )));
        }
    }
    Ok(pairs)
}

fn body_field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

pub(crate) fn validate_message(raw: &str) -> Result<String, ApiError> {
    let message = raw.trim();
    if message.is_empty() {
        return Err(invalid("message must not be empty"));
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(invalid("message exceeds the 8192-byte limit"));
    }
    if message.contains('\0') {
        return Err(invalid("message must not contain a NUL byte"));
    }
    if message.starts_with('/') || message.starts_with('!') {
        return Err(invalid(
            "message must not start with '/' or '!'; use the session controls instead",
        ));
    }
    Ok(message.to_string())
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|meta| meta.is_dir())
}

pub(crate) fn project_is_direct(root: &Path) -> bool {
    directory(&root.join("segments"))
}

fn session_roots(project: &Path) -> Vec<PathBuf> {
    if project_is_direct(project) {
        return vec![project.to_path_buf()];
    }
    let mut roots = Vec::new();
    let Ok(entries) = std::fs::read_dir(project) else {
        return roots;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if name.starts_with(".wisp-chat-board") {
            continue;
        }
        if !(name == ".wisp-chat" || name.starts_with(".wisp-chat-")) {
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        roots.push(entry.path());
    }
    roots.sort();
    roots
}

fn derived_session_id(root: &Path) -> Option<SessionId> {
    let name = root.file_name()?.to_str()?;
    let stem = name.strip_prefix('.').unwrap_or(name);
    let id = stem.strip_prefix("wisp-").unwrap_or(stem);
    SessionId::new(id).ok()
}

pub(crate) fn root_session_id(root: &Path) -> Option<SessionId> {
    let segments = root.join("segments");
    if let Some(id) = corelib::segments::live_session_in_dir(&segments) {
        return Some(id);
    }
    if let Some(id) = corelib::segments::existing_session_in_dir(&segments) {
        return Some(id);
    }
    derived_session_id(root)
}

fn find_root(project: &Path, sid: &str) -> Option<PathBuf> {
    let mut found = None;
    for root in session_roots(project) {
        let Some(id) = root_session_id(&root) else {
            continue;
        };
        if id.as_str() != sid {
            continue;
        }
        if found.is_some() {
            return None;
        }
        found = Some(root);
    }
    found
}

pub(crate) fn require_session(project: &Path, sid: &str) -> Result<(PathBuf, SessionId), ApiError> {
    let mut found: Option<(PathBuf, SessionId)> = None;
    for root in session_roots(project) {
        let Some(id) = root_session_id(&root) else {
            continue;
        };
        if id.as_str() != sid {
            continue;
        }
        if found.is_some() {
            return Err(ApiError::new(
                409,
                "session_ambiguous",
                "Multiple session roots claim this id",
            ));
        }
        found = Some((root, id));
    }
    found.ok_or_else(|| ApiError::new(404, "session_not_found", "Unknown session"))
}

pub(crate) fn create_session(host: &Host) -> Result<(String, PathBuf), ApiError> {
    if project_is_direct(&host.root) {
        return Err(ApiError::new(
            409,
            "session_create_unsupported",
            "This project root is a direct journal and cannot add a sibling session",
        ));
    }
    for index in 0..1000 {
        let name = if index == 0 {
            ".wisp-chat".to_string()
        } else {
            format!(".wisp-chat-{index}")
        };
        let path = host.root.join(name);
        match std::fs::create_dir(&path) {
            Ok(()) => {
                let id = derived_session_id(&path).ok_or_else(|| {
                    ApiError::new(500, "internal_error", "Cannot derive the session id")
                })?;
                return Ok((id.as_str().to_string(), path));
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                return Err(ApiError::new(
                    500,
                    "internal_error",
                    "Cannot create the session root",
                ));
            }
        }
    }
    Err(ApiError::new(
        500,
        "internal_error",
        "No free sibling session name",
    ))
}

fn create_route(host: &Host, body: &[u8]) -> Result<(u16, String), ApiError> {
    let pairs = parse_body(body, &["message"])?;
    let message = match body_field(&pairs, "message") {
        Some(JVal::Str(raw)) => Some(validate_message(raw)?),
        Some(_) => return Err(invalid("message must be a string")),
        None => None,
    };
    let (sid, root) = create_session(host)?;
    match message {
        None => Ok((
            202,
            format!(r#"{{"ok":true,"sessionId":{}}}"#, json_string(&sid)),
        )),
        Some(message) => {
            let mut state = host.state.lock().expect("serve state");
            let run = spawn_turn(host, &sid, &root, &message, &[])
                .map_err(|error| ApiError::new(500, "internal_error", error))?;
            state.runs.insert(sid.clone(), run);
            drop(state);
            Ok((
                202,
                format!(
                    r#"{{"ok":true,"sessionId":{},"delivery":"started"}}"#,
                    json_string(&sid)
                ),
            ))
        }
    }
}

fn send_route(host: &Host, sid: &str, root: &Path, body: &[u8]) -> Result<(u16, String), ApiError> {
    let pairs = parse_body(body, &["message", "turnPolicy"])?;
    let message = match body_field(&pairs, "message") {
        Some(JVal::Str(raw)) => validate_message(raw)?,
        Some(_) => return Err(invalid("message must be a string")),
        None => return Err(invalid("message is required")),
    };
    let policy = match body_field(&pairs, "turnPolicy") {
        None => "steer",
        Some(JVal::Str(word)) if word == "steer" || word == "queue" => word.as_str(),
        Some(_) => return Err(invalid("turnPolicy must be \"steer\" or \"queue\"")),
    };
    let mut state = host.state.lock().expect("serve state");
    if state.ended.contains(sid) {
        return Err(not_active());
    }
    if state.busy.contains(sid) {
        return Err(busy());
    }
    let idle = match state.runs.get_mut(sid) {
        Some(run) => {
            run.poll();
            run.settled && run.queued.is_empty()
        }
        None => false,
    };
    if idle {
        state.runs.remove(sid);
    }
    if state.runs.contains_key(sid) {
        if policy == "queue" {
            let Some(run) = state.runs.get_mut(sid) else {
                return Err(ApiError::new(500, "internal_error", "Run table changed"));
            };
            if run.queued.len() >= MAX_QUEUED_MESSAGES {
                return Err(ApiError::new(
                    409,
                    "queue_full",
                    "Session queue is full (32 messages)",
                ));
            }
            run.queued.push_back(message);
            let queued = run.queued.len();
            return Ok((
                202,
                format!(
                    r#"{{"ok":true,"sessionId":{},"delivery":"queued","queued":{queued}}}"#,
                    json_string(sid)
                ),
            ));
        }
        state.next_token += 1;
        let token = format!(
            "{}-{}-{}",
            crate::session::now_ms(),
            std::process::id(),
            state.next_token
        );
        let inbox_path = inbox::inbox_path(root);
        inbox::append(
            &inbox_path,
            &SteerMessage {
                token,
                session: sid.to_string(),
                text: message,
            },
        )
        .map_err(|error| {
            ApiError::new(
                500,
                "inbox_error",
                format!("Cannot write the session inbox: {error}"),
            )
        })?;
        return Ok((
            202,
            format!(
                r#"{{"ok":true,"sessionId":{},"delivery":"steered"}}"#,
                json_string(sid)
            ),
        ));
    }
    let stubs = state.stubs.get(sid).cloned().unwrap_or_default();
    let run = spawn_turn(host, sid, root, &message, &stubs)
        .map_err(|error| ApiError::new(500, "internal_error", error))?;
    state.runs.insert(sid.to_string(), run);
    Ok((
        202,
        format!(
            r#"{{"ok":true,"sessionId":{},"delivery":"started"}}"#,
            json_string(sid)
        ),
    ))
}

fn stubs_array_json(stubs: &[StubRule]) -> String {
    let mut out = String::from("[");
    for (index, stub) in stubs.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(r#"{"tool":"#);
        out.push_str(&json_string(&stub.tool));
        out.push_str(r#","output":"#);
        out.push_str(&json_string(&stub.output));
        out.push('}');
    }
    out.push(']');
    out
}

fn stubs_response(sid: &str, stubs: &[StubRule]) -> String {
    format!(
        r#"{{"ok":true,"sessionId":{},"stubs":{},"failures":[]}}"#,
        json_string(sid),
        stubs_array_json(stubs)
    )
}

fn validate_stub_tool(raw: &str) -> Result<String, ApiError> {
    if raw.is_empty() || raw.len() > 128 {
        return Err(invalid("stub tool must be 1..=128 bytes"));
    }
    if !raw
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-' | b'/'))
    {
        return Err(invalid(
            "stub tool must contain only [A-Za-z0-9._/-] characters",
        ));
    }
    Ok(raw.to_string())
}

fn install_stubs_route(host: &Host, sid: &str, body: &[u8]) -> Result<(u16, String), ApiError> {
    let pairs = parse_body(body, &["stubs"])?;
    let stubs_value = body_field(&pairs, "stubs").ok_or_else(|| invalid("stubs is required"))?;
    let JVal::Arr(items) = stubs_value else {
        return Err(invalid("stubs must be an array"));
    };
    if items.len() > MAX_STUBS {
        return Err(invalid(format!(
            "stubs exceeds the {MAX_STUBS}-entry limit"
        )));
    }
    let mut stubs: Vec<StubRule> = Vec::with_capacity(items.len());
    let mut total = 0usize;
    for item in items {
        let JVal::Obj(fields) = item else {
            return Err(invalid("each stub must be a JSON object"));
        };
        for (key, _) in fields {
            if key.as_str() != "tool" && key.as_str() != "output" {
                return Err(invalid(format!(
                    "Unknown stub field {key:?}; accepted fields: tool, output"
                )));
            }
        }
        let tool = match body_field(fields, "tool") {
            Some(JVal::Str(raw)) => validate_stub_tool(raw)?,
            Some(_) => return Err(invalid("stub tool must be a string")),
            None => return Err(invalid("stub tool is required")),
        };
        let output = match body_field(fields, "output") {
            Some(JVal::Str(raw)) => raw.clone(),
            Some(_) => return Err(invalid("stub output must be a string")),
            None => return Err(invalid("stub output is required")),
        };
        if output.len() > MAX_STUB_OUTPUT_BYTES {
            return Err(invalid(format!(
                "stub output exceeds the {MAX_STUB_OUTPUT_BYTES}-byte limit"
            )));
        }
        total += output.len();
        if total > MAX_STUB_TOTAL_BYTES {
            return Err(invalid(format!(
                "stub outputs exceed the {MAX_STUB_TOTAL_BYTES}-byte total limit"
            )));
        }
        if stubs.iter().any(|stub| stub.tool == tool) {
            return Err(invalid(format!("stub tool {tool:?} declared twice")));
        }
        stubs.push(StubRule { tool, output });
    }
    let stored = {
        let mut state = host.state.lock().expect("serve state");
        if state.ended.contains(sid) {
            return Err(not_active());
        }
        if state.busy.contains(sid) {
            return Err(busy());
        }
        let settled_idle = match state.runs.get_mut(sid) {
            Some(run) => {
                run.poll();
                run.settled && run.queued.is_empty()
            }
            None => false,
        };
        if state.runs.contains_key(sid) && !settled_idle {
            return Err(busy());
        }
        if settled_idle {
            state.runs.remove(sid);
        }
        state.stubs.insert(sid.to_string(), stubs.clone());
        stubs
    };
    Ok((200, stubs_response(sid, &stored)))
}

fn answer_error(error: answer::AnswerError) -> ApiError {
    match error {
        answer::AnswerError::BadQid(message) | answer::AnswerError::Refused(message) => {
            invalid(message)
        }
        answer::AnswerError::NotParked(message) => {
            ApiError::new(404, "question_not_found", message)
        }
        answer::AnswerError::Io(message) => ApiError::new(500, "inbox_error", message),
    }
}

fn answer_route(
    host: &Host,
    sid: &str,
    root: &Path,
    body: &[u8],
) -> Result<(u16, String), ApiError> {
    let pairs = parse_body(body, &["qid", "answer"])?;
    let qid = match body_field(&pairs, "qid") {
        Some(JVal::Str(raw)) => raw.clone(),
        Some(_) => return Err(invalid("qid must be a string")),
        None => return Err(invalid("qid is required")),
    };
    let raw_answer = match body_field(&pairs, "answer") {
        Some(JVal::Str(raw)) => raw.clone(),
        Some(_) => return Err(invalid("answer must be a string")),
        None => return Err(invalid("answer is required")),
    };
    if !channels::address::is_qid(&qid) {
        return Err(invalid(
            "qid must be 1..=64 printable ASCII bytes with no whitespace or colon",
        ));
    }
    if session_is_ended(host, sid) {
        return Err(not_active());
    }
    if host.state.lock().expect("serve state").busy.contains(sid) {
        return Err(busy());
    }
    let kind = answer::park_kind(root, sid, &qid)
        .map_err(answer_error)?
        .ok_or_else(question_not_found)?;
    let input = match kind {
        ParkKind::Confirm => match crate::plain::answer_words(raw_answer.trim()) {
            Some(allow) => AnswerKind::Consent(allow),
            None => {
                return Err(invalid(
                    "answer must be y, yes, n, or no for a confirmation",
                ))
            }
        },
        ParkKind::Question => {
            let text = raw_answer.trim();
            if text.is_empty() {
                return Err(invalid("answer must not be empty for a question"));
            }
            AnswerKind::Text(text.to_string())
        }
    };
    let outcome = if session_has_live_turn(host, sid) {
        answer::submit_answer(root, sid, &qid, &input).map_err(answer_error)?
    } else if answer::answer_recorded(root, sid, &qid, kind).map_err(answer_error)? {
        SubmitOutcome::AlreadyRecorded
    } else {
        return Err(question_not_found());
    };
    let recorded = matches!(outcome, SubmitOutcome::Recorded);
    Ok((
        200,
        format!(
            r#"{{"ok":true,"sessionId":{},"qid":{},"recorded":{recorded}}}"#,
            json_string(sid),
            json_string(&qid)
        ),
    ))
}

pub(crate) struct CancelReport {
    pub(crate) applied: bool,
    pub(crate) outcome: Option<&'static str>,
    pub(crate) queued_dropped: usize,
}

pub(crate) fn cancel_session(host: &Host, sid: &str) -> Result<CancelReport, ApiError> {
    let (mut run, dropped) = {
        let mut state = host.state.lock().expect("serve state");
        if state.ended.contains(sid) {
            return Err(not_active());
        }
        if state.busy.contains(sid) {
            return Err(busy());
        }
        let Some(mut run) = state.runs.remove(sid) else {
            return Ok(CancelReport {
                applied: false,
                outcome: None,
                queued_dropped: 0,
            });
        };
        let dropped = run.queued.len();
        run.queued.clear();
        state.busy.insert(sid.to_string());
        (run, dropped)
    };
    let applied = run.stop(CANCEL_WAIT);
    let outcome = applied.then(|| outcome_word(run.outcome.outcome));
    host.state.lock().expect("serve state").busy.remove(sid);
    Ok(CancelReport {
        applied,
        outcome,
        queued_dropped: dropped,
    })
}

fn cancel_route(host: &Host, sid: &str, body: &[u8]) -> Result<(u16, String), ApiError> {
    parse_body(body, &[])?;
    let report = cancel_session(host, sid)?;
    let outcome = match report.outcome {
        Some(word) => json_string(word),
        None => "null".to_string(),
    };
    Ok((
        200,
        format!(
            r#"{{"ok":true,"sessionId":{},"applied":{},"outcome":{outcome},"queuedDropped":{}}}"#,
            json_string(sid),
            report.applied,
            report.queued_dropped
        ),
    ))
}

/// True while the session has a running or queued turn or a control in
/// this process; a settled idle run is retired from the table.
pub(crate) fn session_has_live_turn(host: &Host, sid: &str) -> bool {
    let mut state = host.state.lock().expect("serve state");
    if state.busy.contains(sid) {
        return true;
    }
    let settled_idle = match state.runs.get_mut(sid) {
        Some(run) => {
            run.poll();
            run.settled && run.queued.is_empty()
        }
        None => false,
    };
    if settled_idle {
        state.runs.remove(sid);
        return false;
    }
    state.runs.contains_key(sid)
}

pub(crate) fn session_is_ended(host: &Host, sid: &str) -> bool {
    host.state.lock().expect("serve state").ended.contains(sid)
}

/// Start a turn for an idle session through the same child shape and
/// installed stubs as the session API's send route.
pub(crate) fn start_session_turn(
    host: &Host,
    sid: &str,
    root: &Path,
    message: &str,
) -> Result<(), ApiError> {
    let mut state = host.state.lock().expect("serve state");
    if state.ended.contains(sid) {
        return Err(not_active());
    }
    if state.busy.contains(sid) {
        return Err(busy());
    }
    let settled_idle = match state.runs.get_mut(sid) {
        Some(run) => {
            run.poll();
            run.settled && run.queued.is_empty()
        }
        None => false,
    };
    if settled_idle {
        state.runs.remove(sid);
    }
    if state.runs.contains_key(sid) {
        return Err(busy());
    }
    let stubs = state.stubs.get(sid).cloned().unwrap_or_default();
    let run = spawn_turn(host, sid, root, message, &stubs)
        .map_err(|error| ApiError::new(500, "internal_error", error))?;
    state.runs.insert(sid.to_string(), run);
    Ok(())
}

pub(crate) fn mark_task_cancelled(host: &Host, task_id: &str) {
    host.state
        .lock()
        .expect("serve state")
        .cancelled
        .insert(task_id.to_string());
}

pub(crate) fn task_was_cancelled(host: &Host, task_id: &str) -> bool {
    host.state
        .lock()
        .expect("serve state")
        .cancelled
        .contains(task_id)
}

fn compact_route(
    host: &Host,
    sid: &str,
    root: &Path,
    body: &[u8],
) -> Result<(u16, String), ApiError> {
    parse_body(body, &[])?;
    {
        let mut state = host.state.lock().expect("serve state");
        if state.ended.contains(sid) {
            return Err(not_active());
        }
        if state.busy.contains(sid) {
            return Err(busy());
        }
        let settled_idle = match state.runs.get_mut(sid) {
            Some(run) => {
                run.poll();
                run.settled && run.queued.is_empty()
            }
            None => false,
        };
        if state.runs.contains_key(sid) && !settled_idle {
            return Err(busy());
        }
        if settled_idle {
            state.runs.remove(sid);
        }
        state.busy.insert(sid.to_string());
    }
    let result = run_control(host, root, sid, "compact", "/compact", CONTROL_WAIT);
    host.state.lock().expect("serve state").busy.remove(sid);
    control_response(sid, "compact", result)
}

fn clear_route(
    host: &Host,
    sid: &str,
    root: &Path,
    body: &[u8],
) -> Result<(u16, String), ApiError> {
    parse_body(body, &[])?;
    let run = {
        let mut state = host.state.lock().expect("serve state");
        if state.ended.contains(sid) {
            return Err(not_active());
        }
        if state.busy.contains(sid) {
            return Err(busy());
        }
        state.busy.insert(sid.to_string());
        state.runs.remove(sid)
    };
    if let Some(mut run) = run {
        run.queued.clear();
        let _ = run.stop(CANCEL_WAIT);
    }
    let result = run_control(host, root, sid, "clear", "/clear", CONTROL_WAIT);
    host.state.lock().expect("serve state").busy.remove(sid);
    control_response(sid, "clear", result)
}

fn end_route(host: &Host, sid: &str, body: &[u8]) -> Result<(u16, String), ApiError> {
    parse_body(body, &[])?;
    let run = {
        let mut state = host.state.lock().expect("serve state");
        if state.ended.contains(sid) {
            return Err(not_active());
        }
        if state.busy.contains(sid) {
            return Err(busy());
        }
        state.ended.insert(sid.to_string());
        state.busy.insert(sid.to_string());
        state.runs.remove(sid)
    };
    let (outcome, dropped) = match run {
        Some(mut run) => {
            let dropped = run.queued.len();
            run.queued.clear();
            let applied = run.stop(CANCEL_WAIT);
            let outcome = if applied {
                json_string(outcome_word(run.outcome.outcome))
            } else {
                "null".to_string()
            };
            (outcome, dropped)
        }
        None => ("null".to_string(), 0),
    };
    host.state.lock().expect("serve state").busy.remove(sid);
    Ok((
        200,
        format!(
            r#"{{"ok":true,"sessionId":{},"ended":true,"outcome":{outcome},"queuedDropped":{dropped}}}"#,
            json_string(sid)
        ),
    ))
}

enum ControlError {
    Timeout,
    Failed(String),
}

struct ControlResult {
    outcome: &'static str,
    reply: Option<String>,
}

fn run_control(
    host: &Host,
    root: &Path,
    sid: &str,
    name: &str,
    line: &str,
    timeout: Duration,
) -> Result<ControlResult, ControlError> {
    let (mut child, result) =
        spawn_exec(host, root, sid, line, false, &[]).map_err(ControlError::Failed)?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            _ if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(ControlError::Timeout);
            }
            _ => std::thread::sleep(Duration::from_millis(20)),
        }
    }
    let outcome = result
        .recv_timeout(Duration::from_secs(2))
        .unwrap_or_default();
    let word = outcome_word(outcome.outcome);
    if outcome.outcome == Some("completed") {
        Ok(ControlResult {
            outcome: word,
            reply: bound_reply(outcome.reply),
        })
    } else {
        Err(ControlError::Failed(format!(
            "{name} did not complete (outcome: {word})"
        )))
    }
}

fn control_response(
    sid: &str,
    control: &str,
    result: Result<ControlResult, ControlError>,
) -> Result<(u16, String), ApiError> {
    match result {
        Ok(done) => {
            let reply = match &done.reply {
                Some(text) => json_string(text),
                None => "null".to_string(),
            };
            Ok((
                200,
                format!(
                    r#"{{"ok":true,"sessionId":{},"control":{},"outcome":{},"reply":{reply}}}"#,
                    json_string(sid),
                    json_string(control),
                    json_string(done.outcome),
                ),
            ))
        }
        Err(ControlError::Timeout) => Err(ApiError::new(
            504,
            "control_timeout",
            format!(
                "{control} did not finish within {} seconds",
                CONTROL_WAIT.as_secs()
            ),
        )),
        Err(ControlError::Failed(message)) => Err(ApiError::new(500, "control_failed", message)),
    }
}

fn outcome_word(outcome: Option<&'static str>) -> &'static str {
    outcome.unwrap_or("unknown")
}

fn bound_reply(reply: Option<String>) -> Option<String> {
    let text = reply?;
    if text.len() <= REPLY_LIMIT {
        return Some(text);
    }
    let mut end = REPLY_LIMIT - TRUNCATED_SUFFIX.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    Some(format!("{}{TRUNCATED_SUFFIX}", &text[..end]))
}

fn cursor_after(sequence: u64) -> Option<Sequence> {
    Sequence::new(sequence).ok()
}

fn emit_page(
    stream: &mut TcpStream,
    page: &ReplayResult,
    cap: Option<u64>,
    cursor: &mut u64,
    seen: &mut BTreeSet<Vec<u8>>,
) -> std::io::Result<()> {
    let mut buf = Vec::new();
    for event in &page.events {
        if event.sequence == 0 {
            if seen.insert(event.payload.clone()) {
                buf.extend_from_slice(event_to_json(event).as_bytes());
                buf.push(b'\n');
            }
            continue;
        }
        if cap.is_some_and(|limit| event.sequence > limit) {
            continue;
        }
        if event.sequence <= *cursor {
            continue;
        }
        *cursor = event.sequence;
        buf.extend_from_slice(event_to_json(event).as_bytes());
        buf.push(b'\n');
    }
    if buf.is_empty() {
        return Ok(());
    }
    stream.write_all(&buf)
}

fn write_stream_head(stream: &mut TcpStream, sid: &str, high_water: u64) -> std::io::Result<()> {
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nConnection: close\r\nCache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\nx-wisp-stream-version: {STREAM_VERSION}\r\nx-wisp-session-id: {sid}\r\nx-wisp-stream-high-water: {high_water}\r\n\r\n"
    );
    stream.write_all(head.as_bytes())
}

enum CatchUp {
    Done,
    Retry,
    Broken,
}

fn catch_up_live(
    runner: &HeadlessRunner,
    cursor: &mut u64,
    seen: &mut BTreeSet<Vec<u8>>,
    stream: &mut TcpStream,
) -> CatchUp {
    let mut page = match runner.replay(cursor_after(*cursor)) {
        Ok(page) => page,
        Err(HostError::RecoveryPending) => return CatchUp::Retry,
        Err(_) => return CatchUp::Broken,
    };
    loop {
        let before = *cursor;
        if emit_page(stream, &page, None, cursor, seen).is_err() {
            return CatchUp::Broken;
        }
        if !page.truncated || *cursor == before {
            return CatchUp::Done;
        }
        page = match runner.replay(cursor_after(*cursor)) {
            Ok(page) => page,
            Err(HostError::RecoveryPending) => return CatchUp::Retry,
            Err(_) => return CatchUp::Broken,
        };
    }
}

fn client_gone(stream: &mut TcpStream) -> bool {
    let mut byte = [0u8; 1];
    match stream.peek(&mut byte) {
        Ok(0) => true,
        Ok(_) => false,
        Err(error) => !matches!(
            error.kind(),
            std::io::ErrorKind::WouldBlock
                | std::io::ErrorKind::TimedOut
                | std::io::ErrorKind::Interrupted
        ),
    }
}

fn stream_route(
    stream: &mut TcpStream,
    host: &Host,
    root: &Path,
    session_id: &SessionId,
    sid: &str,
    query: &str,
) -> Result<(), ApiError> {
    let params = query_params(query).ok_or_else(|| invalid("Query string is malformed"))?;
    for key in params.keys() {
        if key != "after" && key != "follow" {
            return Err(invalid(format!("Unknown query parameter {key:?}")));
        }
    }
    let after = match params.get("after") {
        Some(raw) => raw
            .parse::<u64>()
            .map_err(|_| invalid("after must be a non-negative integer"))?,
        None => 0,
    };
    let follow = match params.get("follow").map(String::as_str) {
        None | Some("true") | Some("1") => true,
        Some("false") | Some("0") => false,
        Some(_) => return Err(invalid("follow must be true, false, 1, or 0")),
    };
    let segments = root.join("segments");
    let runner = HeadlessRunner::open(&segments, session_id.clone(), "wisp-serve")
        .map_err(|_| ApiError::new(500, "stream_unavailable", "Cannot open the session journal"))?;
    if !follow {
        if !directory(&segments) {
            if write_stream_head(stream, sid, 0).is_err() {
                return Ok(());
            }
            return Ok(());
        }
        let deadline = Instant::now() + STREAM_RECOVERY_WAIT;
        let (high_water, first) = loop {
            let opened = runner.info().and_then(|info| {
                let high_water = info.high_water.unwrap_or(0);
                runner
                    .replay(cursor_after(after))
                    .map(|page| (high_water, page))
            });
            match opened {
                Ok(opened) => break opened,
                Err(HostError::RecoveryPending) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(STREAM_POLL_MS));
                }
                Err(HostError::RecoveryPending) => {
                    return Err(ApiError::new(
                        503,
                        "journal_recovering",
                        "The session journal head is recovering; retry shortly",
                    ));
                }
                Err(_) => {
                    return Err(ApiError::new(
                        500,
                        "stream_unavailable",
                        "Cannot read the session journal",
                    ));
                }
            }
        };
        if write_stream_head(stream, sid, high_water).is_err() {
            return Ok(());
        }
        let mut cursor = after;
        let mut seen = BTreeSet::new();
        let mut page = first;
        loop {
            let before = cursor;
            if emit_page(stream, &page, Some(high_water), &mut cursor, &mut seen).is_err() {
                return Ok(());
            }
            if cursor >= high_water || !page.truncated || cursor == before {
                break;
            }
            page = match runner.replay(cursor_after(cursor)) {
                Ok(page) => page,
                Err(_) => break,
            };
        }
        return Ok(());
    }
    let high_water = if directory(&segments) {
        match runner.info() {
            Ok(info) => info.high_water.unwrap_or(0),
            Err(HostError::RecoveryPending) => 0,
            Err(_) => {
                return Err(ApiError::new(
                    500,
                    "stream_unavailable",
                    "Cannot read the session journal",
                ));
            }
        }
    } else {
        0
    };
    if write_stream_head(stream, sid, high_water).is_err() {
        return Ok(());
    }
    let _ = stream.set_read_timeout(Some(Duration::from_millis(1)));
    let mut cursor = after;
    let mut seen = BTreeSet::new();
    let mut last_shape: Option<Vec<SegmentShape>> = None;
    loop {
        if directory(&segments) {
            let shape = corelib::segments::segment_set_shape(&segments).unwrap_or_default();
            if last_shape.as_ref() != Some(&shape) {
                match catch_up_live(&runner, &mut cursor, &mut seen, stream) {
                    CatchUp::Done => last_shape = Some(shape),
                    CatchUp::Retry => {}
                    CatchUp::Broken => return Ok(()),
                }
            }
        }
        if client_gone(stream) {
            return Ok(());
        }
        let ended = host.state.lock().expect("serve state").ended.contains(sid);
        if ended {
            let _ = stream.write_all(STREAM_ENDED_LINE);
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(STREAM_POLL_MS));
    }
}
