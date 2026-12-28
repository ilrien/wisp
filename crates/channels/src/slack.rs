//! Slack webhook receiver: a loopback HTTP listener that verifies a
//! request signature, acknowledges within Slack's three-second budget,
//! and maps message events onto the shared turn contract.
//!
//! The listener binds `127.0.0.1` only and takes an ephemeral port; it
//! never binds another interface. Every request is bounded (256 KiB body,
//! 16 KiB headers) and every path is explicit: an unknown route answers
//! `404`, a known route with the wrong method `405`, and nothing is ever
//! acknowledged with a silent `200`.
//!
//! `now` and the sink are injected so the gate suite drives the whole
//! receiver offline with a fixed clock and a fixture sender.
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, DeliveryState, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};
use crate::sign;

/// The one route the receiver serves.
pub const EVENTS_PATH: &str = "/slack/events";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = 256 * 1024;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = 16 * 1024;
/// The replay window a request timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a Slack turn carries.
pub const MAX_PROMPT_BYTES: usize = 8192;
/// The longest challenge value echoed back in URL verification.
pub const MAX_CHALLENGE_BYTES: usize = 2048;
/// The read deadline for one request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);

/// A clock the receiver reads the current time from, in Unix seconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The log seam: one line at a time, never a credential value.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

/// One parsed request head plus body.
#[derive(Debug, Clone)]
pub struct Request {
    pub method: String,
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Request {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

/// What to answer, and what to do afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// An inbound turn to hand to the sink once the reply is written. The
    /// order matters: Slack sees its `200` before the host starts a turn.
    pub turn: Option<ChannelTurn>,
    /// A decision to hand to the sink once the reply is written.
    pub decision: Option<ChannelDecision>,
}

impl Reply {
    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            turn: None,
            decision: None,
        }
    }

    fn ok() -> Self {
        Self::json(200, "{\"ok\":true}".to_string())
    }

    fn error(status: u16, code: &str) -> Self {
        Self::json(status, format!("{{\"ok\":false,\"error\":\"{code}\"}}"))
    }
}

/// The receiver configuration, with credentials already resolved.
pub struct ReceiverConfig {
    pub owner_id: String,
    pub bot_id: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_id", &self.owner_id)
            .field("bot_id", &self.bot_id)
            .finish_non_exhaustive()
    }
}

/// A bound-but-not-yet-served listener.
#[derive(Debug)]
pub struct Receiver {
    listener: TcpListener,
}

impl Receiver {
    /// Binds `127.0.0.1:<port>`; port `0` asks for an ephemeral one.
    pub fn bind(port: u16) -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", port))
            .map_err(|error| format!("slack receiver: {error}"))?;
        listener
            .set_nonblocking(true)
            .map_err(|error| format!("slack receiver: {error}"))?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        self.listener
            .local_addr()
            .map(|addr| addr.port())
            .map_err(|error| error.to_string())
    }

    /// Serves until `stop` is set. One worker per connection, each with a
    /// read deadline; a stopped receiver closes its listener and returns.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        while !stop.load(Ordering::Relaxed) {
            match listener.accept() {
                Ok((stream, _)) => {
                    let config = &config;
                    let _ = handle_connection(stream, config);
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(error) => return Err(format!("slack receiver: {error}")),
            }
        }
        Ok(())
    }

    /// Serves at most `limit` connections, for tests that drive a known
    /// script and do not want to race a background thread.
    pub fn serve_n(self, config: ReceiverConfig, limit: usize) -> Result<(), String> {
        let Receiver { listener } = self;
        listener
            .set_nonblocking(false)
            .map_err(|error| error.to_string())?;
        for _ in 0..limit {
            let Ok((stream, _)) = listener.accept() else {
                return Ok(());
            };
            handle_connection(stream, &config)?;
        }
        Ok(())
    }
}

fn handle_connection(mut stream: TcpStream, config: &ReceiverConfig) -> Result<(), String> {
    let _ = stream.set_read_timeout(Some(READ_TIMEOUT));
    let _ = stream.set_write_timeout(Some(READ_TIMEOUT));
    let request = match read_request(&mut stream) {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(problem) => {
            let _ = write_reply(&mut stream, &refusal(problem));
            return Ok(());
        }
    };
    let reply = route(&request, config);
    let _ = write_reply(&mut stream, &reply);
    if let Some(turn) = reply.turn {
        if let Err(error) = config.sink.deliver(&turn) {
            if let Some(log) = &config.log {
                log(&format!("slack turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("slack decision dropped: {error}"));
            }
        }
    }
    Ok(())
}

/// The status a refused request answers with, keyed by the reason the
/// reader produced. A refused read never parses a payload.
fn refusal(problem: &'static str) -> Reply {
    match problem {
        "payload_too_large" | "headers_too_large" => Reply::error(413, problem),
        _ => Reply::error(400, problem),
    }
}

/// Reads one HTTP/1.1 request. `Ok(None)` is a peer that said nothing
/// useful; `Err(code)` is a request refused before routing.
fn read_request(stream: &mut TcpStream) -> Result<Option<Request>, &'static str> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 4096];
    let head_end = loop {
        if let Some(index) = find_head_end(&buffer) {
            break index;
        }
        if buffer.len() > MAX_HEAD_BYTES {
            return Err("headers_too_large");
        }
        match stream.read(&mut chunk) {
            Ok(0) => return Ok(None),
            Ok(read) => buffer.extend_from_slice(&chunk[..read]),
            Err(_) => return Ok(None),
        }
    };
    let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or_default();
    let mut parts = request_line.split(' ');
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let version = parts.next().unwrap_or("");
    if method.is_empty() || !path.starts_with('/') || !version.starts_with("HTTP/1.") {
        return Err("bad_request");
    }
    let mut headers = Vec::new();
    let mut content_length: Option<usize> = None;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let Some((name, value)) = line.split_once(':') else {
            return Err("bad_request");
        };
        let value = value.trim().to_string();
        if name.eq_ignore_ascii_case("content-length") {
            let Ok(length) = value.parse::<usize>() else {
                return Err("bad_request");
            };
            if length > MAX_BODY_BYTES {
                return Err("payload_too_large");
            }
            content_length = Some(length);
        }
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err("bad_request");
        }
        headers.push((name.to_string(), value));
    }
    let length = content_length.unwrap_or(0);
    let body_start = head_end + 4;
    let mut body = buffer.get(body_start..).unwrap_or(&[]).to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => body.extend_from_slice(&chunk[..read]),
            Err(_) => return Err("bad_request"),
        }
        if body.len() > MAX_BODY_BYTES {
            return Err("payload_too_large");
        }
    }
    body.truncate(length);
    Ok(Some(Request {
        method,
        path,
        headers,
        body,
    }))
}

fn find_head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn write_reply(stream: &mut TcpStream, reply: &Reply) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\nCache-Control: no-store\r\n\r\n{}",
        reply.status,
        reason(reply.status),
        reply.body.len(),
        reply.body
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Payload Too Large",
        _ => "Internal Server Error",
    }
}

/// Routes one verified-or-verifiable request. Signature checking happens
/// before any payload parsing, and the check covers the raw body bytes, so
/// a body that verifies is the body that was parsed.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != EVENTS_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let now = match &config.now {
        Some(clock) => clock(),
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
    };
    let Some(timestamp) = request.header("X-Slack-Request-Timestamp") else {
        return Reply::error(401, "missing_timestamp");
    };
    if !sign::timestamp_in_window(timestamp, now, REPLAY_WINDOW_SECONDS) {
        return Reply::error(401, "stale_timestamp");
    }
    let Some(presented) = request.header("X-Slack-Signature") else {
        return Reply::error(401, "missing_signature");
    };
    let expected = sign::slack_signature(&config.secret, timestamp, &request.body);
    if !sign::signatures_match(presented, &expected) {
        return Reply::error(401, "bad_signature");
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    let Some(kind) = payload.get("type").and_then(|kind| kind.as_str()) else {
        return Reply::error(400, "bad_payload");
    };
    match kind {
        "url_verification" => {
            let Some(challenge) = payload.get("challenge").and_then(|c| c.as_str()) else {
                return Reply::error(400, "bad_challenge");
            };
            if challenge.len() > MAX_CHALLENGE_BYTES || challenge.chars().any(|c| c.is_control()) {
                return Reply::error(400, "bad_challenge");
            }
            let body = serde_json::json!({ "challenge": challenge }).to_string();
            Reply::json(200, body)
        }
        "event_callback" => {
            if request.header("X-Slack-Retry-Num").is_some() {
                return Reply::ok();
            }
            match event_turn(&payload, config) {
                Some(turn) => Reply {
                    status: 200,
                    body: "{\"ok\":true}".to_string(),
                    turn: Some(turn),
                    decision: None,
                },
                None => Reply::ok(),
            }
        }
        "block_actions" => match block_action_decision(&payload, config) {
            Some(decision) => Reply {
                status: 200,
                body: "{\"ok\":true}".to_string(),
                turn: None,
                decision: Some(decision),
            },
            None => Reply::ok(),
        },
        _ => Reply::ok(),
    }
}

/// Maps one `event_callback` payload to a turn, or `None` when any gate
/// drops it. The gates run cheapest-first and none of them reports which
/// one fired: a drop is a drop.
pub fn event_turn(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<ChannelTurn> {
    let event = payload.get("event")?;
    let kind = event.get("type").and_then(|kind| kind.as_str())?;
    if kind != "message" && kind != "app_mention" {
        return None;
    }
    if event.get("bot_id").is_some() || event.get("subtype").is_some() {
        return None;
    }
    let user = event.get("user").and_then(|user| user.as_str())?;
    if config.owner_id.is_empty() || user != config.owner_id {
        return None;
    }
    let text = event
        .get("text")
        .and_then(|text| text.as_str())
        .unwrap_or("");
    if text.contains('\u{0}') || text.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let prompt = strip_bot_mention(text, &config.bot_id);
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let channel = event.get("channel").and_then(|channel| channel.as_str())?;
    let channel_type = event
        .get("channel_type")
        .and_then(|kind| kind.as_str())
        .unwrap_or("");
    let key = if channel_type == "im" {
        ConversationKey::new(Adapter::Slack, Scope::Dm, channel).ok()?
    } else {
        let ts = event.get("ts").and_then(|ts| ts.as_str()).unwrap_or("");
        match event.get("thread_ts").and_then(|ts| ts.as_str()) {
            Some(thread_ts) if !thread_ts.is_empty() && thread_ts != ts => {
                ConversationKey::new_thread(Adapter::Slack, channel, thread_ts).ok()?
            }
            _ => ConversationKey::new(Adapter::Slack, Scope::Channel, channel).ok()?,
        }
    };
    let event_id = payload
        .get("event_id")
        .and_then(|id| id.as_str())
        .or_else(|| event.get("client_msg_id").and_then(|id| id.as_str()))
        .unwrap_or("");
    let receipt = address::receipt(Adapter::Slack, event_id)?;
    Some(ChannelTurn {
        conversation: key.key().to_string(),
        session_id: key.session_id().to_string(),
        receipt,
        prompt,
    })
}

/// Strips the bot's own mention from Slack text.
fn strip_bot_mention(text: &str, bot_id: &str) -> String {
    if bot_id.is_empty() {
        return text.trim().to_string();
    }
    let mut stripped = text.to_string();
    for mention in [format!("<@{bot_id}>"), format!("<@U{bot_id}>")] {
        stripped = stripped.replace(&mention, " ");
    }
    stripped.trim().to_string()
}

/// Maps a Slack `block_actions` interaction to a decision.
///
/// Slack delivers a button press as its own interaction payload, so the
/// approval grammar is read from `actions[0].action_id`, and the session
/// is the conversation the block was posted in.
pub fn block_action_decision(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let user = payload
        .get("user")
        .and_then(|user| user.get("id"))
        .and_then(|id| id.as_str())?;
    if config.owner_id.is_empty() || user != config.owner_id {
        return None;
    }
    let action = payload
        .get("actions")
        .and_then(|actions| actions.as_array())
        .and_then(|actions| actions.first())?;
    let action_id = action.get("action_id").and_then(|id| id.as_str())?;
    let allow = address::decision_from_custom_id(action_id)?;
    let qid = action_id
        .strip_prefix(address::APPROVE_PREFIX)
        .or_else(|| action_id.strip_prefix(address::DENY_PREFIX))?
        .to_string();
    let channel = payload
        .get("channel")
        .and_then(|channel| channel.get("id"))
        .and_then(|id| id.as_str())
        .or_else(|| {
            payload
                .get("container")
                .and_then(|container| container.get("channel_id"))
                .and_then(|id| id.as_str())
        })?;
    let container = payload.get("container");
    let message_ts = container
        .and_then(|container| container.get("message_ts"))
        .and_then(|ts| ts.as_str());
    let thread_ts = container
        .and_then(|container| container.get("thread_ts"))
        .and_then(|ts| ts.as_str());
    let key = match (thread_ts, message_ts) {
        (Some(thread_ts), _) if !thread_ts.is_empty() => {
            ConversationKey::new_thread(Adapter::Slack, channel, thread_ts).ok()?
        }
        (None, Some(message_ts)) if !message_ts.is_empty() => {
            ConversationKey::new_thread(Adapter::Slack, channel, message_ts).ok()?
        }
        _ => ConversationKey::new(Adapter::Slack, Scope::Channel, channel).ok()?,
    };
    let receipt = payload
        .get("trigger_id")
        .and_then(|id| id.as_str())
        .and_then(|id| address::receipt(Adapter::Slack, id))?;
    Some(ChannelDecision {
        session_id: key.session_id().to_string(),
        qid,
        allow,
        answer: None,
        receipt,
    })
}

/// The delivery state a receiver reports for a queued turn. The receiver
/// acknowledges before delivering, so the state is not observed by Slack;
/// it is kept so a listener can log what the sink did.
pub const DEFAULT_DELIVERY: DeliveryState = DeliveryState::Started;
