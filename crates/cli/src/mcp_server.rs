//! The MCP server face on `wisp serve` (`docs/design/mcp-server-v0.md`):
//! a Streamable HTTP JSON-RPC 2.0 endpoint at `POST /eve/v1/mcp` publishing
//! `agent_start`, `agent_get`, `agent_update`, and `agent_cancel` over the
//! session runtime and its durable journal.
//!
//! The server owns no second record. An invocation is an A2A-style task id
//! `<sessionId>:t<turn>`, and every read resolves it back to the session
//! root and journal the session API already serves.

use crate::a2a::{self, TaskRef, TaskSnapshot, TaskState};
use crate::jsonrpc::{
    field, json_content_type, params_object, required_string, write_error, write_result, RpcError,
    ERR_METHOD, ERR_PARAMS, ERR_PARSE, ERR_REQUEST,
};
use crate::serve::{self, ApiError, Host};
use crate::web_state::json_string;
use corelib::SessionId;
use looplib::SessionPhase;
use provider::{parse_json, JVal};
use std::collections::BTreeMap;
use std::net::TcpStream;
use std::path::Path;

pub(crate) const MCP_PATH: &str = "/eve/v1/mcp";
const SUPPORTED_VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2025-03-26"];
const NEWEST_VERSION: &str = "2025-11-25";
const POLL_AFTER_MS: u64 = 250;
const MAX_REPLY_BYTES: usize = 64 * 1024;
const ERR_UNAUTHORIZED: i64 = -32001;
const INSTRUCTIONS: &str = concat!(
    "wisp publishes four tools over this endpoint: agent_start starts one ordinary wisp turn ",
    "in a durable session and returns an invocationId; agent_get reads its status and, when ",
    "completed, its final reply; agent_update sends a follow-up message into the same session; ",
    "agent_cancel asks the in-flight turn to stop."
);
const TOOLS_LIST: &str = concat!(
    r#"{"tools":["#,
    r#"{"name":"agent_start","description":"Start one ordinary wisp turn with a prompt in a new durable session (or the single direct-journal session) and return its invocation id immediately.","inputSchema":{"type":"object","properties":{"message":{"type":"string","description":"The prompt to run: trimmed non-empty, at most 8192 UTF-8 bytes, no NUL byte, not starting with '/' or '!'."}},"required":["message"]}},"#,
    r#"{"name":"agent_get","description":"Read an invocation's current status and, when completed, its final reply.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"An invocation id of the form <sessionId>:t<turn>."}},"required":["invocationId"]}},"#,
    r#"{"name":"agent_update","description":"Send a follow-up message into the invocation's session as the next turn and return the new invocation id immediately.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"The invocation whose session receives the follow-up."},"message":{"type":"string","description":"The prompt to run: trimmed non-empty, at most 8192 UTF-8 bytes, no NUL byte, not starting with '/' or '!'."}},"required":["invocationId","message"]}},"#,
    r#"{"name":"agent_cancel","description":"Ask the invocation's in-flight turn to stop.","inputSchema":{"type":"object","properties":{"invocationId":{"type":"string","description":"An invocation id of the form <sessionId>:t<turn>."}},"required":["invocationId"]}}"#,
    r#"]}"#
);

/// The transport-level auth failure on the MCP path: HTTP `401` with
/// `WWW-Authenticate: Bearer` (added by `serve::respond_json`) and a
/// JSON-RPC error body.
pub(crate) fn unauthorized(stream: &mut TcpStream) {
    let body = format!(
        r#"{{"jsonrpc":"2.0","id":null,"error":{{"code":{ERR_UNAUTHORIZED},"message":"Unauthorized: missing or invalid bearer token"}}}}"#
    );
    serve::respond_json(stream, 401, &body);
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
    let member = |key: &str| {
        pairs
            .iter()
            .rev()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value)
    };
    let Some(raw_id) = member("id") else {
        serve::respond_empty(stream, 202);
        return Ok(());
    };
    if !matches!(
        raw_id,
        JVal::Str(_) | JVal::Int(_) | JVal::Float(_) | JVal::Null
    ) {
        return write_error(
            stream,
            &JVal::Null,
            &RpcError::new(ERR_REQUEST, "Request id must be a string, number, or null"),
        );
    }
    let id = raw_id.clone();
    if member("jsonrpc").and_then(JVal::as_str) != Some("2.0") {
        return write_error(
            stream,
            &id,
            &RpcError::new(ERR_REQUEST, "jsonrpc must be \"2.0\""),
        );
    }
    let Some(method) = member("method").and_then(JVal::as_str) else {
        if member("result").is_some() || member("error").is_some() {
            serve::respond_empty(stream, 202);
            return Ok(());
        }
        return write_error(
            stream,
            &id,
            &RpcError::new(ERR_REQUEST, "method must be a string"),
        );
    };
    let params = member("params").cloned().unwrap_or(JVal::Null);
    let outcome = match method {
        "initialize" => initialize(&params),
        "ping" => Ok("{}".to_string()),
        "tools/list" => Ok(TOOLS_LIST.to_string()),
        "tools/call" => call_tool(host, &params),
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

fn params_pairs(params: &JVal) -> Result<&[(String, JVal)], RpcError> {
    match params {
        JVal::Null => Ok(&[]),
        JVal::Obj(pairs) => Ok(pairs),
        _ => Err(RpcError::new(ERR_PARAMS, "params must be a JSON object")),
    }
}

fn initialize(params: &JVal) -> Result<String, RpcError> {
    let pairs = params_pairs(params)?;
    let requested = required_string(pairs, "protocolVersion", "protocolVersion")?;
    let version = if SUPPORTED_VERSIONS.contains(&requested.as_str()) {
        requested
    } else {
        NEWEST_VERSION.to_string()
    };
    Ok(format!(
        concat!(
            r#"{{"protocolVersion":{},"capabilities":{{"tools":{{}}}},"#,
            r#""serverInfo":{{"name":"wisp","title":"wisp serve","version":{}}},"instructions":{}}}"#
        ),
        json_string(&version),
        json_string(env!("CARGO_PKG_VERSION")),
        json_string(INSTRUCTIONS)
    ))
}

struct ToolError {
    code: &'static str,
    message: String,
    retryable: bool,
}

impl ToolError {
    fn invalid_input(message: impl Into<String>) -> Self {
        Self {
            code: "invalid_input",
            message: message.into(),
            retryable: false,
        }
    }

    fn not_found(invocation: &str) -> Self {
        Self {
            code: "not_found",
            message: format!("Invocation not found: {invocation}"),
            retryable: false,
        }
    }

    fn conflict(message: impl Into<String>, retryable: bool) -> Self {
        Self {
            code: "conflict",
            message: message.into(),
            retryable,
        }
    }

    fn internal(message: impl Into<String>) -> Self {
        Self {
            code: "internal",
            message: message.into(),
            retryable: false,
        }
    }
}

fn tool_result(outcome: Result<String, ToolError>) -> String {
    match outcome {
        Ok(structured) => format!(
            r#"{{"content":[{{"type":"text","text":{}}}],"structuredContent":{structured},"isError":false}}"#,
            json_string(&structured)
        ),
        Err(error) => {
            let retryable = if error.retryable { "true" } else { "false" };
            let structured = format!(
                r#"{{"error":{{"code":{},"message":{},"retryable":{retryable}}}}}"#,
                json_string(error.code),
                json_string(&error.message),
            );
            format!(
                r#"{{"content":[{{"type":"text","text":{}}}],"structuredContent":{structured},"isError":true}}"#,
                json_string(&structured)
            )
        }
    }
}

fn call_tool(host: &Host, params: &JVal) -> Result<String, RpcError> {
    let request = params_object(params)?;
    let name = required_string(request, "name", "name")?;
    let empty: Vec<(String, JVal)> = Vec::new();
    let args: &[(String, JVal)] = match field(request, "arguments") {
        None | Some(JVal::Null) => empty.as_slice(),
        Some(JVal::Obj(pairs)) => pairs.as_slice(),
        Some(_) => return Err(RpcError::new(ERR_PARAMS, "arguments must be a JSON object")),
    };
    let outcome = match name.as_str() {
        "agent_start" => {
            let message = required_string(args, "message", "message")?;
            agent_start(host, &message)
        }
        "agent_get" => {
            let invocation = required_string(args, "invocationId", "invocationId")?;
            agent_get(host, &invocation)
        }
        "agent_update" => {
            let invocation = required_string(args, "invocationId", "invocationId")?;
            let message = required_string(args, "message", "message")?;
            agent_update(host, &invocation, &message)
        }
        "agent_cancel" => {
            let invocation = required_string(args, "invocationId", "invocationId")?;
            agent_cancel(host, &invocation)
        }
        _ => return Err(RpcError::new(ERR_PARAMS, format!("Unknown tool: {name}"))),
    };
    Ok(tool_result(outcome))
}

fn validate_prompt(raw: &str) -> Result<String, ToolError> {
    serve::validate_message(raw).map_err(|error| ToolError::invalid_input(error.message))
}

fn turn_error(error: ApiError) -> ToolError {
    match error.code {
        "session_busy" => ToolError::conflict(
            "The session already has a running turn; wait for it to finish",
            true,
        ),
        "session_not_active" => {
            ToolError::conflict("The session is retired in this server process", false)
        }
        _ => ToolError::internal("Cannot start the turn"),
    }
}

fn session_error(error: ApiError, invocation: &str) -> ToolError {
    match error.code {
        "session_not_found" => ToolError::not_found(invocation),
        "session_ambiguous" => {
            ToolError::conflict("Multiple session roots claim this session id", false)
        }
        "session_not_active" => {
            ToolError::conflict("The session is retired in this server process", false)
        }
        _ => ToolError::internal("Cannot read the session journal"),
    }
}

fn journal_error(error: RpcError) -> ToolError {
    if error.code == ERR_PARAMS {
        ToolError::conflict(error.message, false)
    } else {
        ToolError::internal("Cannot read the session journal")
    }
}

fn invocation_snapshot(
    host: &Host,
    invocation: &str,
) -> Result<(TaskRef, TaskSnapshot), ToolError> {
    let tref = a2a::parse_task_id(invocation).ok_or_else(|| ToolError::not_found(invocation))?;
    let snapshot = a2a::task_snapshot(host, invocation, &tref)
        .map_err(journal_error)?
        .ok_or_else(|| ToolError::not_found(invocation))?;
    Ok((tref, snapshot))
}

fn next_turn(
    host: &Host,
    sid: &str,
    root: &Path,
    session_id: &SessionId,
) -> Result<u64, ToolError> {
    if serve::session_is_ended(host, sid) {
        return Err(ToolError::conflict(
            "The session is retired in this server process",
            false,
        ));
    }
    if serve::session_has_live_turn(host, sid) {
        return Err(ToolError::conflict(
            "The session already has a running turn; wait for it to finish",
            true,
        ));
    }
    let turns = a2a::journal_turns(root, session_id).map_err(journal_error)?;
    if let Some(last) = turns.last() {
        if !matches!(last.phase, Some(SessionPhase::Done | SessionPhase::Failed)) {
            return Err(ToolError::conflict(
                "The session's current turn is not finished",
                true,
            ));
        }
    }
    Ok(turns.len() as u64 + 1)
}

fn invocation_json(invocation: &str, session: &str, snapshot: &TaskSnapshot) -> String {
    let reply = a2a::bound_text(&snapshot.reply, MAX_REPLY_BYTES);
    let status = match snapshot.state {
        TaskState::Submitted | TaskState::Working => "working",
        TaskState::InputRequired => "input_required",
        TaskState::Completed => "completed",
        TaskState::Failed => "failed",
        TaskState::Canceled => "cancelled",
    };
    let mut out = format!(
        r#"{{"invocationId":{},"sessionId":{},"status":{}"#,
        json_string(invocation),
        json_string(session),
        json_string(status)
    );
    match snapshot.state {
        TaskState::Submitted | TaskState::Working => {
            out.push_str(&format!(r#","pollAfterMs":{POLL_AFTER_MS}"#));
        }
        TaskState::InputRequired => {
            out.push_str(&format!(
                r#","statusMessage":{}"#,
                json_string(
                    "The turn is waiting on a human answer; answer it with `wisp answer` in this project."
                )
            ));
        }
        TaskState::Completed => {
            if !reply.is_empty() {
                out.push_str(&format!(r#","result":{}"#, json_string(&reply)));
            }
        }
        TaskState::Failed => {
            out.push_str(
                r#","error":{"code":"turn_failed","message":"The wisp turn failed.","retryable":false}"#,
            );
        }
        TaskState::Canceled => {
            out.push_str(&format!(
                r#","statusMessage":{}"#,
                json_string("The task was cancelled.")
            ));
        }
    }
    out.push('}');
    out
}

fn agent_start(host: &Host, raw_message: &str) -> Result<String, ToolError> {
    let prompt = validate_prompt(raw_message)?;
    let (sid, root, ordinal) = if serve::project_is_direct(&host.root) {
        let root = host.root.clone();
        let session_id = serve::root_session_id(&root)
            .ok_or_else(|| ToolError::internal("Cannot derive the session id"))?;
        let sid = session_id.as_str().to_string();
        let ordinal = next_turn(host, &sid, &root, &session_id)?;
        (sid, root, ordinal)
    } else {
        let (sid, root) = serve::create_session(host)
            .map_err(|_| ToolError::internal("Cannot create a session"))?;
        (sid, root, 1)
    };
    serve::start_session_turn(host, &sid, &root, &prompt).map_err(turn_error)?;
    let invocation = format!("{sid}:t{ordinal}");
    let (_, snapshot) = invocation_snapshot(host, &invocation)?;
    Ok(invocation_json(&invocation, &sid, &snapshot))
}

fn agent_get(host: &Host, invocation: &str) -> Result<String, ToolError> {
    let (tref, snapshot) = invocation_snapshot(host, invocation)?;
    Ok(invocation_json(invocation, &tref.session, &snapshot))
}

fn agent_update(host: &Host, invocation: &str, raw_message: &str) -> Result<String, ToolError> {
    let prompt = validate_prompt(raw_message)?;
    let tref = a2a::parse_task_id(invocation).ok_or_else(|| ToolError::not_found(invocation))?;
    let _ = a2a::task_snapshot(host, invocation, &tref)
        .map_err(journal_error)?
        .ok_or_else(|| ToolError::not_found(invocation))?;
    let (root, session_id) = serve::require_session(&host.root, &tref.session)
        .map_err(|error| session_error(error, invocation))?;
    let ordinal = next_turn(host, &tref.session, &root, &session_id)?;
    serve::start_session_turn(host, &tref.session, &root, &prompt).map_err(turn_error)?;
    let next = format!("{}:t{ordinal}", tref.session);
    let (_, snapshot) = invocation_snapshot(host, &next)?;
    Ok(invocation_json(&next, &tref.session, &snapshot))
}

fn agent_cancel(host: &Host, invocation: &str) -> Result<String, ToolError> {
    let (tref, snapshot) = invocation_snapshot(host, invocation)?;
    if snapshot.state.terminal() {
        return Err(ToolError::conflict(
            "The invocation is already in a terminal state",
            false,
        ));
    }
    serve::cancel_session(host, &tref.session).map_err(|error| match error.code {
        "session_busy" => ToolError::conflict(
            "The session has another control in progress; try again",
            true,
        ),
        "session_not_active" => {
            ToolError::conflict("The session is retired in this server process", false)
        }
        _ => ToolError::internal("Cannot cancel the turn"),
    })?;
    serve::mark_task_cancelled(host, invocation);
    let (_, snapshot) = invocation_snapshot(host, invocation)?;
    Ok(invocation_json(invocation, &tref.session, &snapshot))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn supported_versions_negotiate_the_requested_one_or_the_newest() {
        assert!(SUPPORTED_VERSIONS.contains(&"2025-03-26"));
        assert!(SUPPORTED_VERSIONS.contains(&NEWEST_VERSION));
    }
}
