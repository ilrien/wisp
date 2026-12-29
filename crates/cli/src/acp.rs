//! `wisp acp [project-root] [--demo]`: the Agent Client Protocol stdio
//! server (`docs/design/acp-server-v0.md`).
//!
//! JSON-RPC 2.0 over stdin/stdout, newline-delimited: `initialize`,
//! `session/new`, `session/prompt`, `session/cancel`, and streamed
//! `session/update` notifications projected from the session journal.
//! Each ACP session is a durable wisp session root created by the same
//! allocator `wisp serve` uses, and each turn is the same exec child the
//! session API spawns.

use crate::jsonrpc::{
    error_message, field, notification_message, result_message, RpcError, ERR_INTERNAL, ERR_METHOD,
    ERR_PARAMS, ERR_PARSE, ERR_REQUEST,
};
use crate::serve;
use crate::web_state::json_string;
use corelib::SessionId;
use frontend::headless::HeadlessRunner;
use provider::{parse_json, JVal};
use std::collections::BTreeMap;
use std::io::{BufRead, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const PROTOCOL_VERSION: u64 = 1;
const MAX_LINE_BYTES: usize = 1024 * 1024;
const MAX_SESSIONS: usize = 64;
const MAX_CHUNK_BYTES: usize = 64 * 1024;
const POLL_INTERVAL: Duration = Duration::from_millis(25);
const CANCEL_WAIT: Duration = Duration::from_secs(10);
const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

pub fn run(root: &Path, demo: bool) {
    if let Err(error) = serve(root, demo) {
        eprintln!("wisp acp: {error}");
        std::process::exit(1);
    }
}

struct Shared {
    host: Arc<serve::Host>,
    writer: Mutex<BufWriter<std::io::Stdout>>,
    sessions: Mutex<BTreeMap<String, PathBuf>>,
    active: Mutex<BTreeMap<String, Arc<ActiveTurn>>>,
}

struct ActiveTurn {
    cancelled: AtomicBool,
    child: Mutex<Option<Child>>,
}

fn serve(root: &Path, demo: bool) -> Result<(), String> {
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
    let shared = Arc::new(Shared {
        host: Arc::new(serve::embedded_host(root, demo)),
        writer: Mutex::new(BufWriter::new(std::io::stdout())),
        sessions: Mutex::new(BTreeMap::new()),
        active: Mutex::new(BTreeMap::new()),
    });
    let stdin = std::io::stdin();
    let mut reader = stdin.lock();
    let mut line = String::new();
    loop {
        line.clear();
        let read = reader
            .read_line(&mut line)
            .map_err(|error| format!("cannot read stdin: {error}"))?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.len() > MAX_LINE_BYTES {
            let _ = write_error(
                &shared,
                &JVal::Null,
                &RpcError::new(ERR_REQUEST, "Request line exceeds the 1 MiB limit"),
            );
            continue;
        }
        handle_line(&shared, trimmed);
    }
    finish(&shared);
    Ok(())
}

fn handle_line(shared: &Arc<Shared>, line: &str) {
    let doc = match parse_json(line.as_bytes()) {
        Ok(doc) => doc,
        Err(_) => {
            let _ = write_error(
                shared,
                &JVal::Null,
                &RpcError::new(ERR_PARSE, "Invalid JSON payload"),
            );
            return;
        }
    };
    let JVal::Obj(pairs) = &doc else {
        let _ = write_error(
            shared,
            &JVal::Null,
            &RpcError::new(ERR_REQUEST, "Request payload validation error"),
        );
        return;
    };
    let member = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let Some(method) = member("method").and_then(JVal::as_str) else {
        if member("result").is_some() || member("error").is_some() {
            return;
        }
        let id = member("id").cloned().unwrap_or(JVal::Null);
        let _ = write_error(
            shared,
            &id,
            &RpcError::new(ERR_REQUEST, "method must be a string"),
        );
        return;
    };
    let id = member("id").cloned();
    if let Some(raw) = &id {
        if !matches!(
            raw,
            JVal::Str(_) | JVal::Int(_) | JVal::Float(_) | JVal::Null
        ) {
            let _ = write_error(
                shared,
                &JVal::Null,
                &RpcError::new(ERR_REQUEST, "Request id must be a string, number, or null"),
            );
            return;
        }
    }
    if member("jsonrpc").and_then(JVal::as_str) != Some("2.0") {
        let id = id.unwrap_or(JVal::Null);
        let _ = write_error(
            shared,
            &id,
            &RpcError::new(ERR_REQUEST, "jsonrpc must be \"2.0\""),
        );
        return;
    }
    let params = member("params").cloned().unwrap_or(JVal::Null);
    match method {
        "initialize" => {
            if let Some(id) = id {
                respond(shared, &id, initialize(&params));
            }
        }
        "session/new" => {
            if let Some(id) = id {
                respond(shared, &id, session_new(shared, &params));
            }
        }
        "session/prompt" => {
            if let Some(id) = id {
                start_prompt(shared, id, params);
            }
        }
        "session/cancel" => {
            let outcome = cancel_turn(shared, &params);
            if let Some(id) = id {
                respond(shared, &id, outcome.map(|()| "{}".to_string()));
            }
        }
        other => {
            if let Some(id) = id {
                let _ = write_error(
                    shared,
                    &id,
                    &RpcError::new(ERR_METHOD, format!("Method not found: {other}")),
                );
            }
        }
    }
}

fn respond(shared: &Shared, id: &JVal, outcome: Result<String, RpcError>) {
    match outcome {
        Ok(result) => {
            let line = result_message(id, &result);
            let _ = write_line(shared, &line);
        }
        Err(error) => {
            let _ = write_error(shared, id, &error);
        }
    }
}

fn write_error(shared: &Shared, id: &JVal, error: &RpcError) -> std::io::Result<()> {
    write_line(shared, &error_message(id, error))
}

fn write_line(shared: &Shared, line: &str) -> std::io::Result<()> {
    let mut writer = shared.writer.lock().expect("acp stdout");
    writer.write_all(line.as_bytes())?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn params_pairs(params: &JVal) -> Result<&[(String, JVal)], RpcError> {
    match params {
        JVal::Null => Ok(&[]),
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(ERR_PARAMS, "params must be a JSON object")),
    }
}

fn initialize(params: &JVal) -> Result<String, RpcError> {
    let pairs = params_pairs(params)?;
    match field(pairs, "protocolVersion") {
        Some(JVal::Int(_)) => {}
        Some(JVal::Float(value)) if value.fract() == 0.0 => {}
        _ => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "protocolVersion must be an integer",
            ))
        }
    }
    Ok(format!(
        concat!(
            r#"{{"protocolVersion":{},"#,
            r#""agentCapabilities":{{"loadSession":false,"#,
            r#""promptCapabilities":{{"image":false,"audio":false,"embeddedContext":false}},"#,
            r#""mcpCapabilities":{{"http":false,"sse":false}}}},"#,
            r#""agentInfo":{{"name":"wisp","title":"wisp acp","version":{}}},"#,
            r#""authMethods":[]}}"#
        ),
        PROTOCOL_VERSION,
        json_string(env!("CARGO_PKG_VERSION"))
    ))
}

fn session_new(shared: &Arc<Shared>, params: &JVal) -> Result<String, RpcError> {
    let pairs = params_pairs(params)?;
    let cwd = match field(pairs, "cwd") {
        Some(JVal::Str(text)) if !text.is_empty() => PathBuf::from(text),
        _ => return Err(RpcError::new(ERR_PARAMS, "cwd must be a non-empty string")),
    };
    if !cwd.is_absolute() {
        return Err(RpcError::new(ERR_PARAMS, "cwd must be an absolute path"));
    }
    let canonical = cwd.canonicalize().map_err(|_| {
        RpcError::new(
            ERR_PARAMS,
            "cwd must be the project root passed to wisp acp",
        )
    })?;
    if canonical != shared.host.root {
        return Err(RpcError::new(
            ERR_PARAMS,
            "cwd must be the project root passed to wisp acp",
        ));
    }
    match field(pairs, "mcpServers") {
        None | Some(JVal::Null) => {}
        Some(JVal::Arr(items)) if items.is_empty() => {}
        Some(JVal::Arr(_)) => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "client-provided MCP servers are not supported",
            ))
        }
        Some(_) => return Err(RpcError::new(ERR_PARAMS, "mcpServers must be an array")),
    }
    let mut sessions = shared.sessions.lock().expect("acp sessions");
    if sessions.len() >= MAX_SESSIONS {
        return Err(RpcError::new(ERR_INTERNAL, "session limit reached"));
    }
    let (sid, root) = serve::create_session(&shared.host)
        .map_err(|error| RpcError::new(ERR_INTERNAL, error.message))?;
    sessions.insert(sid.clone(), root);
    Ok(format!(r#"{{"sessionId":{}}}"#, json_string(&sid)))
}

fn parse_prompt(params: &JVal) -> Result<(String, String), RpcError> {
    let pairs = params_pairs(params)?;
    let session_id = match field(pairs, "sessionId") {
        Some(JVal::Str(text)) if !text.is_empty() => text.clone(),
        _ => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "sessionId must be a non-empty string",
            ))
        }
    };
    let blocks = match field(pairs, "prompt") {
        Some(JVal::Arr(items)) if !items.is_empty() => items,
        _ => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "prompt must be a non-empty array",
            ))
        }
    };
    let mut texts: Vec<String> = Vec::with_capacity(blocks.len());
    for block in blocks {
        let JVal::Obj(fields) = block else {
            return Err(RpcError::new(
                ERR_PARAMS,
                "each prompt block must be a JSON object",
            ));
        };
        let kind = field(fields, "type").and_then(JVal::as_str);
        if kind != Some("text") {
            return Err(RpcError::new(
                ERR_PARAMS,
                "only text prompt content is supported",
            ));
        }
        match field(fields, "text") {
            Some(JVal::Str(text)) => texts.push(text.clone()),
            _ => {
                return Err(RpcError::new(
                    ERR_PARAMS,
                    "text prompt content requires a text string",
                ))
            }
        }
    }
    let joined = texts.join("\n");
    let message = serve::validate_message(&joined)
        .map_err(|error| RpcError::new(ERR_PARAMS, error.message))?;
    Ok((session_id, message))
}

fn start_prompt(shared: &Arc<Shared>, id: JVal, params: JVal) {
    let (sid, prompt) = match parse_prompt(&params) {
        Ok(parsed) => parsed,
        Err(error) => {
            let _ = write_error(shared, &id, &error);
            return;
        }
    };
    let root = match shared
        .sessions
        .lock()
        .expect("acp sessions")
        .get(&sid)
        .cloned()
    {
        Some(root) => root,
        None => {
            let _ = write_error(
                shared,
                &id,
                &RpcError::new(ERR_PARAMS, format!("Unknown session: {sid}")),
            );
            return;
        }
    };
    let active = Arc::new(ActiveTurn {
        cancelled: AtomicBool::new(false),
        child: Mutex::new(None),
    });
    {
        let mut active_map = shared.active.lock().expect("acp active");
        if active_map.contains_key(&sid) {
            drop(active_map);
            let _ = write_error(
                shared,
                &id,
                &RpcError::new(ERR_PARAMS, "The session already has a running turn"),
            );
            return;
        }
        active_map.insert(sid.clone(), Arc::clone(&active));
    }
    let shared_clone = Arc::clone(shared);
    let worker_id = id.clone();
    let worker_sid = sid.clone();
    let spawned = std::thread::Builder::new()
        .name("wisp-acp-turn".to_string())
        .spawn(move || {
            run_prompt(&shared_clone, worker_id, worker_sid, root, prompt, active);
        });
    if spawned.is_err() {
        shared.active.lock().expect("acp active").remove(&sid);
        let _ = write_error(
            shared,
            &id,
            &RpcError::new(ERR_INTERNAL, "Cannot start the turn thread"),
        );
    }
}

fn run_prompt(
    shared: &Arc<Shared>,
    id: JVal,
    sid: String,
    root: PathBuf,
    prompt: String,
    active: Arc<ActiveTurn>,
) {
    let outcome = turn(shared, &sid, &root, &prompt, &active);
    cleanup_child(&active);
    shared.active.lock().expect("acp active").remove(&sid);
    match outcome {
        Ok(stop_reason) => respond(
            shared,
            &id,
            Ok(format!(r#"{{"stopReason":{}}}"#, json_string(stop_reason))),
        ),
        Err(error) => {
            let _ = write_error(shared, &id, &error);
        }
    }
}

fn cleanup_child(active: &ActiveTurn) {
    let taken = active.child.lock().expect("acp child").take();
    if let Some(mut child) = taken {
        let _ = child.kill();
        let _ = child.wait();
    }
}

fn turn(
    shared: &Shared,
    sid: &str,
    root: &Path,
    prompt: &str,
    active: &ActiveTurn,
) -> Result<&'static str, RpcError> {
    let session =
        SessionId::new(sid).map_err(|_| RpcError::new(ERR_INTERNAL, "Invalid session id"))?;
    let mut runner = open_journal(root, &session);
    let mut cursor = 0u64;
    if let Some(journal) = runner.as_ref() {
        drain_journal(journal, &mut cursor, |_, _| {})?;
    }
    let turn = serve::spawn_turn_child(&shared.host, root, sid, prompt)
        .map_err(|error| RpcError::new(ERR_INTERNAL, error))?;
    let serve::TurnChild { child, result } = turn;
    *active.child.lock().expect("acp child") = Some(child);
    let mut cancelled_signal = false;
    let mut cancel_at: Option<Instant> = None;
    let final_result = loop {
        if runner.is_none() {
            runner = open_journal(root, &session);
        }
        emit_journal(shared, runner.as_ref(), &mut cursor, sid)?;
        let exited = {
            let mut slot = active.child.lock().expect("acp child");
            match slot.as_mut() {
                Some(child) => child
                    .try_wait()
                    .map_err(|error| {
                        RpcError::new(ERR_INTERNAL, format!("cannot wait for turn child: {error}"))
                    })?
                    .is_some(),
                None => true,
            }
        };
        if exited {
            let _ = active.child.lock().expect("acp child").take();
            break result
                .recv_timeout(Duration::from_secs(2))
                .unwrap_or_default();
        }
        if active.cancelled.load(Ordering::SeqCst) && !cancelled_signal {
            let mut slot = active.child.lock().expect("acp child");
            if let Some(child) = slot.as_mut() {
                signal_owned(child);
            }
            cancelled_signal = true;
            cancel_at = Some(Instant::now());
        }
        if cancel_at.is_some_and(|at| at.elapsed() >= CANCEL_WAIT) {
            let mut slot = active.child.lock().expect("acp child");
            if let Some(child) = slot.as_mut() {
                let _ = child.kill();
            }
            cancel_at = None;
        }
        std::thread::sleep(POLL_INTERVAL);
    };
    if runner.is_none() {
        runner = open_journal(root, &session);
    }
    emit_journal(shared, runner.as_ref(), &mut cursor, sid)?;
    let cancelled =
        active.cancelled.load(Ordering::SeqCst) || final_result.outcome == Some("cancelled");
    Ok(if cancelled {
        "cancelled"
    } else {
        match final_result.outcome {
            Some("completed") | Some("partial") => "end_turn",
            _ => "refusal",
        }
    })
}

fn open_journal(root: &Path, session: &SessionId) -> Option<HeadlessRunner> {
    let segments = root.join("segments");
    if !segments.is_dir() {
        return None;
    }
    HeadlessRunner::open(&segments, session.clone(), "wisp-acp").ok()
}

fn emit_journal(
    shared: &Shared,
    runner: Option<&HeadlessRunner>,
    cursor: &mut u64,
    sid: &str,
) -> Result<(), RpcError> {
    let Some(runner) = runner else {
        return Ok(());
    };
    drain_journal(runner, cursor, |sequence, text| {
        let bounded = bound_text(text);
        let update = format!(
            concat!(
                r#"{{"sessionId":{},"update":{{"sessionUpdate":"agent_message_chunk","#,
                r#""messageId":{},"content":{{"type":"text","text":{}}}}}}}"#
            ),
            json_string(sid),
            json_string(&format!("wisp-{sid}-s{sequence}")),
            json_string(&bounded)
        );
        let line = notification_message("session/update", &update);
        let _ = write_line(shared, &line);
    })
}

fn drain_journal(
    runner: &HeadlessRunner,
    cursor: &mut u64,
    mut on_message: impl FnMut(u64, &str),
) -> Result<(), RpcError> {
    loop {
        let after = (*cursor > 0)
            .then(|| corelib::Sequence::new(*cursor).ok())
            .flatten();
        let page = runner
            .replay(after)
            .map_err(|_| RpcError::new(ERR_INTERNAL, "Cannot read the session journal"))?;
        let mut advanced = false;
        for event in &page.events {
            if event.sequence == 0 || event.sequence <= *cursor {
                continue;
            }
            *cursor = event.sequence;
            advanced = true;
            if event.kind == "message" && event.call.is_none() && !event.payload.is_empty() {
                let text = String::from_utf8_lossy(&event.payload);
                on_message(event.sequence, &text);
            }
        }
        if !page.truncated || !advanced {
            break;
        }
    }
    Ok(())
}

fn bound_text(text: &str) -> String {
    if text.len() <= MAX_CHUNK_BYTES {
        return text.to_string();
    }
    let mut end = MAX_CHUNK_BYTES;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_string()
}

fn cancel_turn(shared: &Shared, params: &JVal) -> Result<(), RpcError> {
    let pairs = params_pairs(params)?;
    let sid = match field(pairs, "sessionId") {
        Some(JVal::Str(text)) if !text.is_empty() => text.clone(),
        _ => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "sessionId must be a non-empty string",
            ))
        }
    };
    let active = shared.active.lock().expect("acp active").get(&sid).cloned();
    if let Some(active) = active {
        active.cancelled.store(true, Ordering::SeqCst);
        let slot = active.child.lock().expect("acp child");
        if let Some(child) = slot.as_ref() {
            signal_shared(child);
        }
    }
    Ok(())
}

fn finish(shared: &Shared) {
    let active: Vec<Arc<ActiveTurn>> = shared
        .active
        .lock()
        .expect("acp active")
        .values()
        .cloned()
        .collect();
    for turn in &active {
        turn.cancelled.store(true, Ordering::SeqCst);
        let slot = turn.child.lock().expect("acp child");
        if let Some(child) = slot.as_ref() {
            signal_shared(child);
        }
    }
    let deadline = Instant::now() + SHUTDOWN_WAIT;
    while Instant::now() < deadline {
        if shared.active.lock().expect("acp active").is_empty() {
            return;
        }
        std::thread::sleep(POLL_INTERVAL);
    }
    for turn in &active {
        let mut slot = turn.child.lock().expect("acp child");
        if let Some(child) = slot.as_mut() {
            let _ = child.kill();
        }
    }
}

fn signal_owned(child: &mut Child) {
    #[cfg(unix)]
    {
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_child(child),
            rustix::process::Signal::INT,
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.kill();
    }
}

fn signal_shared(child: &Child) {
    #[cfg(unix)]
    {
        let _ = rustix::process::kill_process(
            rustix::process::Pid::from_child(child),
            rustix::process::Signal::INT,
        );
    }
    #[cfg(not(unix))]
    {
        let _ = child.id();
    }
}
