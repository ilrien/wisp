//! The A2A v1.0 server face on `wisp serve` (`docs/design/a2a-server-v0.md`):
//! the Agent Card at the spec-fixed well-known path and the JSON-RPC 2.0
//! endpoint whose contexts are durable wisp sessions and whose tasks are
//! derived from each session's journal by turn ordinal.
//!
//! The server owns no second record. A task id names `(session, turn)`, and
//! every read resolves it back to the session root and journal the session
//! API already serves.

use crate::serve::{self, ApiError, Host};
use crate::web_state::json_string;
use corelib::SessionId;
use frontend::headless::HeadlessRunner;
use looplib::SessionPhase;
use provider::{parse_json, JVal};
use std::collections::BTreeMap;
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const A2A_PATH: &str = "/eve/v1/a2a";
const A2A_VERSION: &str = "1.0";
const MAX_MESSAGE_ID_BYTES: usize = 256;
const MAX_TASK_ID_BYTES: usize = 160;
const MAX_TURN_ORDINAL: u64 = 100_000;
const MAX_ARTIFACT_BYTES: usize = 64 * 1024;
const TRUNCATED_SUFFIX: &str = "\n…[truncated]";
const BLOCKING_WAIT: Duration = Duration::from_secs(25);
const POLL_MS: u64 = 50;
const MAX_SKILL_DESCRIPTION_BYTES: usize = 200;

const ERR_PARSE: i64 = -32700;
const ERR_REQUEST: i64 = -32600;
const ERR_METHOD: i64 = -32601;
const ERR_PARAMS: i64 = -32602;
const ERR_INTERNAL: i64 = -32603;
const ERR_TASK_NOT_FOUND: i64 = -32001;
const ERR_TASK_NOT_CANCELABLE: i64 = -32002;
const ERR_PUSH_UNSUPPORTED: i64 = -32003;
const ERR_UNSUPPORTED: i64 = -32004;
const ERR_CONTENT_TYPE: i64 = -32005;
const ERR_VERSION: i64 = -32009;

pub(crate) fn agent_card(host: &Host) -> String {
    let project = project_name(host);
    let url = format!("http://{}{A2A_PATH}", host.address);
    let skills = card_skills(host, &project);
    format!(
        concat!(
            r#"{{"name":{},"description":{},"#,
            r#""supportedInterfaces":[{{"url":{},"protocolBinding":"JSONRPC","protocolVersion":{}}}],"#,
            r#""version":{},"capabilities":{{"streaming":false,"pushNotifications":false,"extendedAgentCard":false}},"#,
            r#""securitySchemes":{{"bearer":{{"httpAuthSecurityScheme":{{"scheme":"Bearer","description":{}}}}}}},"#,
            r#""securityRequirements":[{{"bearer":[]}}],"#,
            r#""defaultInputModes":["text/plain"],"defaultOutputModes":["text/plain"],"#,
            r#""skills":{}}}"#
        ),
        json_string(&project),
        json_string(&format!(
            "Wisp session server for the {project} project: each A2A task runs one ordinary wisp turn in a durable session over loopback."
        )),
        json_string(&url),
        json_string(A2A_VERSION),
        json_string(env!("CARGO_PKG_VERSION")),
        json_string("The per-process bearer token printed by wisp serve"),
        skills
    )
}

fn project_name(host: &Host) -> String {
    host.root
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| "wisp".to_string())
}

fn card_skills(host: &Host, project: &str) -> String {
    let dir = if serve::project_is_direct(&host.root) {
        host.root.join("agents")
    } else {
        host.root.join(".wisp-chat").join("agents")
    };
    let index = crate::agents::AgentIndex::from_directory(&dir);
    let mut skills: Vec<(String, String, String)> = Vec::new();
    for def in index.list() {
        let description = def
            .description
            .lines()
            .map(str::trim)
            .find(|line| !line.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| format!("Worker brief {}.", def.name));
        skills.push((
            def.name.clone(),
            def.name.clone(),
            bound_text(&description, MAX_SKILL_DESCRIPTION_BYTES),
        ));
    }
    if skills.is_empty() {
        skills.push((
            "session".to_string(),
            project.to_string(),
            "Runs one ordinary wisp turn per task in a durable session on this loopback server."
                .to_string(),
        ));
    }
    skills.sort_by(|left, right| left.0.cmp(&right.0));
    let entries: Vec<String> = skills
        .into_iter()
        .map(|(id, name, description)| {
            format!(
                r#"{{"id":{},"name":{},"description":{},"tags":["wisp","agent"]}}"#,
                json_string(&id),
                json_string(&name),
                json_string(&description)
            )
        })
        .collect();
    format!("[{}]", entries.join(","))
}

struct RpcError {
    code: i64,
    message: String,
    data: Option<String>,
}

impl RpcError {
    fn new(code: i64, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }

    fn with_data(mut self, data: String) -> Self {
        self.data = Some(data);
        self
    }
}

fn task_not_found(task_id: &str) -> RpcError {
    RpcError::new(ERR_TASK_NOT_FOUND, format!("Task not found: {task_id}")).with_data(error_info(
        "TASK_NOT_FOUND",
        "taskId",
        task_id,
    ))
}

fn error_info(reason: &str, key: &str, value: &str) -> String {
    format!(
        r#"[{{"@type":"type.googleapis.com/google.rpc.ErrorInfo","reason":{},"domain":"a2a-protocol.org","metadata":{{"{}":{}}}}}]"#,
        json_string(reason),
        key,
        json_string(value)
    )
}

fn json_value(value: &JVal) -> String {
    match value {
        JVal::Null => "null".to_string(),
        JVal::Bool(flag) => flag.to_string(),
        JVal::Int(number) => number.to_string(),
        JVal::Float(number) => {
            if number.is_finite() {
                number.to_string()
            } else {
                "null".to_string()
            }
        }
        JVal::Str(text) => json_string(text),
        JVal::Arr(items) => {
            let parts: Vec<String> = items.iter().map(json_value).collect();
            format!("[{}]", parts.join(","))
        }
        JVal::Obj(pairs) => {
            let parts: Vec<String> = pairs
                .iter()
                .map(|(key, value)| format!("{}:{}", json_string(key), json_value(value)))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
    }
}

fn write_result(stream: &mut TcpStream, id: &JVal, result: &str) -> Result<(), ApiError> {
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":{},"result":{result}}}"#,
        json_value(id)
    );
    serve::respond_json(stream, 200, &body);
    Ok(())
}

fn write_error(stream: &mut TcpStream, id: &JVal, error: &RpcError) -> Result<(), ApiError> {
    let mut body = format!(
        r#"{{"jsonrpc":"2.0","id":{},"error":{{"code":{},"message":{}"#,
        json_value(id),
        error.code,
        json_string(&error.message)
    );
    if let Some(data) = &error.data {
        body.push_str(",\"data\":");
        body.push_str(data);
    }
    body.push_str("}}");
    serve::respond_json(stream, 200, &body);
    Ok(())
}

pub(crate) fn handle(
    stream: &mut TcpStream,
    host: &Host,
    headers: &BTreeMap<String, String>,
    body: &[u8],
) -> Result<(), ApiError> {
    if !json_content_type(headers) {
        return write_error(
            stream,
            &JVal::Null,
            &RpcError::new(ERR_REQUEST, "Content-Type must be application/json"),
        );
    }
    let doc = match parse_json(body.trim_ascii()) {
        Ok(doc) => doc,
        Err(_) => {
            return write_error(
                stream,
                &JVal::Null,
                &RpcError::new(ERR_PARSE, "Invalid JSON payload"),
            )
        }
    };
    let JVal::Obj(pairs) = &doc else {
        return write_error(
            stream,
            &JVal::Null,
            &RpcError::new(ERR_REQUEST, "Request payload validation error"),
        );
    };
    let id = pairs
        .iter()
        .rev()
        .find(|(key, _)| key == "id")
        .map(|(_, value)| value.clone())
        .unwrap_or(JVal::Null);
    if !matches!(
        &id,
        JVal::Str(_) | JVal::Int(_) | JVal::Float(_) | JVal::Null
    ) {
        return write_error(
            stream,
            &JVal::Null,
            &RpcError::new(ERR_REQUEST, "Request id must be a string, number, or null"),
        );
    }
    let member = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    if member("jsonrpc").and_then(JVal::as_str) != Some("2.0") {
        return write_error(
            stream,
            &id,
            &RpcError::new(ERR_REQUEST, "jsonrpc must be \"2.0\""),
        );
    }
    let Some(method) = member("method").and_then(JVal::as_str) else {
        return write_error(
            stream,
            &id,
            &RpcError::new(ERR_REQUEST, "method must be a string"),
        );
    };
    let version = headers.get("a2a-version").map(|raw| raw.trim());
    if version != Some(A2A_VERSION) {
        return write_error(
            stream,
            &id,
            &RpcError::new(
                ERR_VERSION,
                "Only A2A version 1.0 is supported (send the header A2A-Version: 1.0)",
            ),
        );
    }
    let params = member("params").cloned().unwrap_or(JVal::Null);
    let outcome = match method {
        "SendMessage" => send_message(host, &params),
        "GetTask" => get_task(host, &params),
        "CancelTask" => cancel_task(host, &params),
        "SendStreamingMessage" | "SubscribeToTask" | "ListTasks" | "GetExtendedAgentCard" => {
            Err(RpcError::new(
                ERR_UNSUPPORTED,
                format!("{method} is not supported by this server"),
            ))
        }
        "CreateTaskPushNotificationConfig"
        | "GetTaskPushNotificationConfig"
        | "ListTaskPushNotificationConfigs"
        | "DeleteTaskPushNotificationConfig" => Err(RpcError::new(
            ERR_PUSH_UNSUPPORTED,
            "Push notifications are not supported by this server",
        )),
        _ => Err(RpcError::new(
            ERR_METHOD,
            format!("Method not found: {method}"),
        )),
    };
    match outcome {
        Ok(result) => write_result(stream, &id, &result),
        Err(error) => write_error(stream, &id, &error),
    }
}

fn json_content_type(headers: &BTreeMap<String, String>) -> bool {
    let Some(raw) = headers.get("content-type") else {
        return false;
    };
    raw.split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn params_object(params: &JVal) -> Result<&[(String, JVal)], RpcError> {
    match params {
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(ERR_PARAMS, "params must be a JSON object")),
    }
}

fn field<'a>(pairs: &'a [(String, JVal)], key: &str) -> Option<&'a JVal> {
    pairs
        .iter()
        .rev()
        .find(|(name, _)| name == key)
        .map(|(_, value)| value)
}

fn object<'a>(value: &'a JVal, what: &str) -> Result<&'a [(String, JVal)], RpcError> {
    match value {
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a JSON object"),
        )),
    }
}

fn required_string(pairs: &[(String, JVal)], key: &str, what: &str) -> Result<String, RpcError> {
    match field(pairs, key) {
        Some(JVal::Str(text)) if !text.is_empty() => Ok(text.clone()),
        _ => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a non-empty string"),
        )),
    }
}

fn optional_string(
    pairs: &[(String, JVal)],
    key: &str,
    what: &str,
) -> Result<Option<String>, RpcError> {
    match field(pairs, key) {
        None | Some(JVal::Null) => Ok(None),
        Some(JVal::Str(text)) if text.is_empty() => Ok(None),
        Some(JVal::Str(text)) => Ok(Some(text.clone())),
        Some(_) => Err(RpcError::new(
            ERR_PARAMS,
            format!("{what} must be a string"),
        )),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TaskState {
    Submitted,
    Working,
    InputRequired,
    Completed,
    Failed,
    Canceled,
}

impl TaskState {
    fn wire(self) -> &'static str {
        match self {
            Self::Submitted => "TASK_STATE_SUBMITTED",
            Self::Working => "TASK_STATE_WORKING",
            Self::InputRequired => "TASK_STATE_INPUT_REQUIRED",
            Self::Completed => "TASK_STATE_COMPLETED",
            Self::Failed => "TASK_STATE_FAILED",
            Self::Canceled => "TASK_STATE_CANCELED",
        }
    }

    fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Canceled)
    }

    fn settled_or_interrupted(self) -> bool {
        self.terminal() || self == Self::InputRequired
    }
}

struct TaskRef {
    session: String,
    turn: u64,
}

fn parse_task_id(raw: &str) -> Option<TaskRef> {
    if raw.is_empty() || raw.len() > MAX_TASK_ID_BYTES {
        return None;
    }
    let (session, tail) = raw.rsplit_once(":t")?;
    if session.is_empty() {
        return None;
    }
    if tail.is_empty() || !tail.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let turn = tail.parse::<u64>().ok()?;
    if turn == 0 || turn > MAX_TURN_ORDINAL {
        return None;
    }
    SessionId::new(session).ok()?;
    Some(TaskRef {
        session: session.to_string(),
        turn,
    })
}

struct TurnFacts {
    phase: Option<SessionPhase>,
    reply: String,
}

fn journal_turns(root: &Path, session: &SessionId) -> Result<Vec<TurnFacts>, RpcError> {
    let segments = root.join("segments");
    let is_directory = segments.symlink_metadata().is_ok_and(|meta| meta.is_dir());
    if !is_directory {
        return Ok(Vec::new());
    }
    let runner = HeadlessRunner::open(&segments, session.clone(), "wisp-a2a")
        .map_err(|_| RpcError::new(ERR_INTERNAL, "Cannot open the session journal"))?;
    let mut turns: Vec<TurnFacts> = Vec::new();
    let mut cursor = 0u64;
    loop {
        let after = (cursor > 0)
            .then(|| corelib::Sequence::new(cursor).ok())
            .flatten();
        let page = runner
            .replay(after)
            .map_err(|_| RpcError::new(ERR_INTERNAL, "Cannot read the session journal"))?;
        let mut advanced = false;
        for event in &page.events {
            if event.sequence == 0 || event.sequence <= cursor {
                continue;
            }
            cursor = event.sequence;
            advanced = true;
            match event.kind {
                "custom" => {
                    if event
                        .payload
                        .starts_with(looplib::USER_NOTE_SCHEMA.as_bytes())
                    {
                        turns.push(TurnFacts {
                            phase: None,
                            reply: String::new(),
                        });
                    } else if let Some(phase) = SessionPhase::parse_payload(&event.payload) {
                        if let Some(turn) = turns.last_mut() {
                            turn.phase = Some(phase);
                        }
                    }
                }
                "message" if event.call.is_none() => {
                    if let Some(turn) = turns.last_mut() {
                        if turn.reply.len() < MAX_ARTIFACT_BYTES + 4096 {
                            turn.reply
                                .push_str(&String::from_utf8_lossy(&event.payload));
                        }
                    }
                }
                _ => {}
            }
        }
        if !page.truncated || !advanced {
            break;
        }
    }
    Ok(turns)
}

struct TaskSnapshot {
    state: TaskState,
    reply: String,
}

fn task_snapshot(
    host: &Host,
    task_id: &str,
    tref: &TaskRef,
) -> Result<Option<TaskSnapshot>, RpcError> {
    let (root, session_id) = match serve::require_session(&host.root, &tref.session) {
        Ok(found) => found,
        Err(error) if error.code == "session_not_found" => return Ok(None),
        Err(error) => return Err(rpc_from_session(error)),
    };
    let turns = journal_turns(&root, &session_id)?;
    let live = serve::session_has_live_turn(host, &tref.session);
    if tref.turn <= turns.len() as u64 {
        let turn = &turns[(tref.turn - 1) as usize];
        let state = match turn.phase {
            Some(SessionPhase::Done) => TaskState::Completed,
            Some(SessionPhase::Failed) => {
                if serve::task_was_cancelled(host, task_id) {
                    TaskState::Canceled
                } else {
                    TaskState::Failed
                }
            }
            Some(SessionPhase::WaitingForHuman) => TaskState::InputRequired,
            _ => TaskState::Working,
        };
        return Ok(Some(TaskSnapshot {
            state,
            reply: turn.reply.clone(),
        }));
    }
    if tref.turn == turns.len() as u64 + 1 && live {
        return Ok(Some(TaskSnapshot {
            state: TaskState::Submitted,
            reply: String::new(),
        }));
    }
    Ok(None)
}

fn rpc_from_session(error: ApiError) -> RpcError {
    match error.code {
        "session_not_found" | "session_ambiguous" | "session_not_active" => {
            RpcError::new(ERR_PARAMS, error.message)
        }
        "session_busy" => RpcError::new(
            ERR_UNSUPPORTED,
            "The context already has a running task; wait for it to finish",
        ),
        _ => RpcError::new(ERR_INTERNAL, error.message),
    }
}

fn send_message(host: &Host, params: &JVal) -> Result<String, RpcError> {
    let request = params_object(params)?;
    let message_value = field(request, "message")
        .ok_or_else(|| RpcError::new(ERR_PARAMS, "message is required"))?;
    let message = object(message_value, "message")?;
    let message_id = required_string(message, "messageId", "message.messageId")?;
    if message_id.len() > MAX_MESSAGE_ID_BYTES {
        return Err(RpcError::new(
            ERR_PARAMS,
            format!("message.messageId exceeds the {MAX_MESSAGE_ID_BYTES}-byte limit"),
        ));
    }
    match field(message, "role") {
        Some(JVal::Str(role)) if role == "ROLE_USER" => {}
        Some(_) => return Err(RpcError::new(ERR_PARAMS, "message.role must be ROLE_USER")),
        None => return Err(RpcError::new(ERR_PARAMS, "message.role is required")),
    }
    let context_id = optional_string(message, "contextId", "message.contextId")?;
    let task_id = optional_string(message, "taskId", "message.taskId")?;
    if let Some(raw) = &context_id {
        if raw.len() > 128 || SessionId::new(raw.as_str()).is_err() {
            return Err(RpcError::new(ERR_PARAMS, "message.contextId is invalid"));
        }
    }
    let parts = match field(message, "parts") {
        Some(JVal::Arr(items)) if !items.is_empty() => items,
        _ => {
            return Err(RpcError::new(
                ERR_PARAMS,
                "message.parts must be a non-empty array",
            ))
        }
    };
    let mut texts: Vec<String> = Vec::with_capacity(parts.len());
    for part in parts {
        let fields = object(part, "each message part")?;
        for key in ["raw", "url", "data"] {
            if field(fields, key).is_some_and(|value| !matches!(value, JVal::Null)) {
                return Err(RpcError::new(
                    ERR_CONTENT_TYPE,
                    "Only text parts are supported ({\"text\": \"...\"})",
                ));
            }
        }
        if let Some(media) = field(fields, "mediaType").and_then(JVal::as_str) {
            if !media.starts_with("text/") {
                return Err(RpcError::new(
                    ERR_CONTENT_TYPE,
                    "Only text/plain parts are supported",
                ));
            }
        }
        match field(fields, "text") {
            Some(JVal::Str(text)) => texts.push(text.clone()),
            _ => {
                return Err(RpcError::new(
                    ERR_CONTENT_TYPE,
                    "Only text parts are supported ({\"text\": \"...\"})",
                ))
            }
        }
    }
    let joined = texts.join("\n");
    let prompt = serve::validate_message(&joined)
        .map_err(|error| RpcError::new(ERR_PARAMS, error.message))?;
    let mut return_immediately = false;
    if let Some(configuration) = field(request, "configuration") {
        if !matches!(configuration, JVal::Null) {
            let fields = object(configuration, "configuration")?;
            if field(fields, "taskPushNotificationConfig")
                .is_some_and(|value| !matches!(value, JVal::Null))
            {
                return Err(RpcError::new(
                    ERR_PUSH_UNSUPPORTED,
                    "Push notifications are not supported by this server",
                ));
            }
            match field(fields, "returnImmediately") {
                None | Some(JVal::Null) => {}
                Some(JVal::Bool(flag)) => return_immediately = *flag,
                Some(_) => {
                    return Err(RpcError::new(
                        ERR_PARAMS,
                        "configuration.returnImmediately must be a boolean",
                    ))
                }
            }
        }
    }

    let (sid, root, ordinal) = if let Some(raw_task) = task_id {
        let tref = parse_task_id(&raw_task).ok_or_else(|| task_not_found(&raw_task))?;
        let _ = task_snapshot(host, &raw_task, &tref)?.ok_or_else(|| task_not_found(&raw_task))?;
        if let Some(context) = &context_id {
            if context != &tref.session {
                return Err(RpcError::new(
                    ERR_PARAMS,
                    "message.contextId does not match the task's context",
                ));
            }
        }
        return Err(RpcError::new(
            ERR_UNSUPPORTED,
            "Continuing an existing task by taskId is not supported; send with the contextId to start a new turn",
        ));
    } else if let Some(context) = context_id {
        let (root, session_id) =
            serve::require_session(&host.root, &context).map_err(|error| match error.code {
                "session_not_found" | "session_ambiguous" => {
                    RpcError::new(ERR_PARAMS, format!("Unknown contextId: {context}"))
                }
                "session_not_active" => RpcError::new(
                    ERR_PARAMS,
                    "The context session is retired in this server process",
                ),
                _ => RpcError::new(ERR_INTERNAL, error.message),
            })?;
        if serve::session_is_ended(host, &context) {
            return Err(RpcError::new(
                ERR_PARAMS,
                "The context session is retired in this server process",
            ));
        }
        if serve::session_has_live_turn(host, &context) {
            return Err(RpcError::new(
                ERR_UNSUPPORTED,
                "The context already has a running task; wait for it to finish",
            ));
        }
        let turns = journal_turns(&root, &session_id)?;
        if let Some(last) = turns.last() {
            if !matches!(last.phase, Some(SessionPhase::Done | SessionPhase::Failed)) {
                return Err(RpcError::new(
                    ERR_UNSUPPORTED,
                    "The context's current task is not finished",
                ));
            }
        }
        (context, root, turns.len() as u64 + 1)
    } else if serve::project_is_direct(&host.root) {
        let root = host.root.clone();
        let session_id = serve::root_session_id(&root)
            .ok_or_else(|| RpcError::new(ERR_INTERNAL, "Cannot derive the session id"))?;
        let sid = session_id.as_str().to_string();
        if serve::session_has_live_turn(host, &sid) {
            return Err(RpcError::new(
                ERR_UNSUPPORTED,
                "The context already has a running task; wait for it to finish",
            ));
        }
        let turns = journal_turns(&root, &session_id)?;
        if let Some(last) = turns.last() {
            if !matches!(last.phase, Some(SessionPhase::Done | SessionPhase::Failed)) {
                return Err(RpcError::new(
                    ERR_UNSUPPORTED,
                    "The context's current task is not finished",
                ));
            }
        }
        (sid, root, turns.len() as u64 + 1)
    } else {
        let (sid, root) = serve::create_session(host).map_err(|error| {
            RpcError::new(
                ERR_INTERNAL,
                format!("Cannot create a session: {}", error.message),
            )
        })?;
        (sid, root, 1)
    };

    serve::start_session_turn(host, &sid, &root, &prompt).map_err(rpc_from_session)?;
    let task_id = format!("{sid}:t{ordinal}");
    let tref = TaskRef {
        session: sid.clone(),
        turn: ordinal,
    };
    let mut snapshot = task_snapshot(host, &task_id, &tref)?
        .ok_or_else(|| RpcError::new(ERR_INTERNAL, "Cannot read the started task"))?;
    if !return_immediately {
        let deadline = Instant::now() + BLOCKING_WAIT;
        while !snapshot.state.settled_or_interrupted() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(POLL_MS));
            snapshot = task_snapshot(host, &task_id, &tref)?
                .ok_or_else(|| RpcError::new(ERR_INTERNAL, "Cannot read the started task"))?;
        }
    }
    Ok(format!(
        r#"{{"task":{}}}"#,
        task_json(&task_id, &sid, &snapshot)
    ))
}

fn get_task(host: &Host, params: &JVal) -> Result<String, RpcError> {
    let request = params_object(params)?;
    let raw_id = required_string(request, "id", "id")?;
    let tref = parse_task_id(&raw_id).ok_or_else(|| task_not_found(&raw_id))?;
    let snapshot = task_snapshot(host, &raw_id, &tref)?.ok_or_else(|| task_not_found(&raw_id))?;
    Ok(task_json(&raw_id, &tref.session, &snapshot))
}

fn cancel_task(host: &Host, params: &JVal) -> Result<String, RpcError> {
    let request = params_object(params)?;
    let raw_id = required_string(request, "id", "id")?;
    let tref = parse_task_id(&raw_id).ok_or_else(|| task_not_found(&raw_id))?;
    let snapshot = task_snapshot(host, &raw_id, &tref)?.ok_or_else(|| task_not_found(&raw_id))?;
    if snapshot.state.terminal() {
        return Err(RpcError::new(
            ERR_TASK_NOT_CANCELABLE,
            "The task is already in a terminal state",
        ));
    }
    serve::cancel_session(host, &tref.session).map_err(rpc_from_session)?;
    serve::mark_task_cancelled(host, &raw_id);
    let snapshot = task_snapshot(host, &raw_id, &tref)?.ok_or_else(|| task_not_found(&raw_id))?;
    Ok(task_json(&raw_id, &tref.session, &snapshot))
}

fn task_json(task_id: &str, context_id: &str, snapshot: &TaskSnapshot) -> String {
    let reply = bound_text(&snapshot.reply, MAX_ARTIFACT_BYTES);
    let status_text = match snapshot.state {
        TaskState::Completed => Some(reply.clone()),
        TaskState::Failed => Some("The wisp turn failed.".to_string()),
        TaskState::Canceled => Some("The task was cancelled.".to_string()),
        TaskState::InputRequired => Some(
            "The turn is waiting on a human answer; answer it with `wisp answer` in this project."
                .to_string(),
        ),
        TaskState::Submitted | TaskState::Working => None,
    };
    let mut out = format!(
        r#"{{"id":{},"contextId":{},"status":{{"state":{},"timestamp":{}"#,
        json_string(task_id),
        json_string(context_id),
        json_string(snapshot.state.wire()),
        json_string(&now_iso8601()),
    );
    if let Some(text) = status_text {
        out.push_str(&format!(
            r#","message":{{"messageId":{},"role":"ROLE_AGENT","parts":[{{"text":{}}}]}}"#,
            json_string(&format!("{task_id}:status")),
            json_string(&text)
        ));
    }
    out.push('}');
    if snapshot.state == TaskState::Completed && !reply.is_empty() {
        out.push_str(&format!(
            r#","artifacts":[{{"artifactId":{},"name":"reply","parts":[{{"text":{}}}]}}]"#,
            json_string(&format!("{task_id}:reply")),
            json_string(&reply)
        ));
    }
    out.push('}');
    out
}

fn bound_text(text: &str, limit: usize) -> String {
    if text.len() <= limit {
        return text.to_string();
    }
    let keep = limit.saturating_sub(TRUNCATED_SUFFIX.len());
    let mut end = keep.min(text.len());
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{TRUNCATED_SUFFIX}", &text[..end])
}

fn now_iso8601() -> String {
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0);
    iso8601(millis)
}

fn iso8601(millis: u64) -> String {
    let seconds = millis / 1000;
    let fraction = millis % 1000;
    let days = (seconds / 86_400) as i64;
    let rest = seconds % 86_400;
    let hour = rest / 3600;
    let minute = (rest % 3600) / 60;
    let second = rest % 60;
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}.{fraction:03}Z")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_ids_round_trip_session_and_turn() {
        let parsed = parse_task_id("chat-2:t7").expect("valid task id");
        assert_eq!(parsed.session, "chat-2");
        assert_eq!(parsed.turn, 7);
        assert!(parse_task_id("chat").is_none());
        assert!(parse_task_id("chat:t0").is_none());
        assert!(parse_task_id(":t1").is_none());
        assert!(parse_task_id("chat:t1x").is_none());
    }

    #[test]
    fn iso_timestamps_are_utc_with_milliseconds() {
        assert_eq!(iso8601(0), "1970-01-01T00:00:00.000Z");
        assert_eq!(iso8601(1_767_000_000_123), "2025-12-29T09:20:00.123Z");
    }
}
