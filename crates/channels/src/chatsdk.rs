//! Generic Chat SDK webhook receiver (`docs/design/channels-v4.md`): a
//! loopback HTTP listener that a custom chat client can speak with a
//! documented JSON envelope, authenticated by an `X-Wisp-Signature:
//! sha256=<hex>` HMAC-SHA256 signature over the raw body, an envelope
//! timestamp window, and the shared owner gate, mapping owner messages
//! and approval keywords onto the shared turn/decision contract.
//!
//! The listener binds `127.0.0.1` only and takes an ephemeral port. Every
//! request is bounded by the shared `webhook` reader (16 KiB head, 256 KiB
//! body, 5 second deadline); signature verification covers the raw body
//! bytes before any JSON parse.
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};
use crate::sign;

/// The one route the receiver serves.
pub const WEBHOOK_PATH: &str = "/chatsdk/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window an envelope timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a Chat SDK turn carries.
pub const MAX_PROMPT_BYTES: usize = 8192;
/// The read deadline for one request.
pub const READ_TIMEOUT: Duration = crate::webhook::READ_TIMEOUT;
/// One parsed request head plus body.
pub use crate::webhook::Request;

/// A clock the receiver reads the current time from, in Unix seconds.
pub type Clock = Arc<dyn Fn() -> u64 + Send + Sync>;

/// The log seam: one line at a time, never a credential value.
pub type LogFn = Arc<dyn Fn(&str) + Send + Sync>;

/// What to answer, and what to do afterwards.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub body: String,
    /// An inbound turn to hand to the sink once the reply is written.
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

    fn turn(turn: ChannelTurn) -> Self {
        Self {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: Some(turn),
            decision: None,
        }
    }

    fn decision(decision: ChannelDecision) -> Self {
        Self {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: None,
            decision: Some(decision),
        }
    }
}

/// The receiver configuration, with credentials already resolved.
pub struct ReceiverConfig {
    pub owner_id: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_id", &self.owner_id)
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
        let listener = crate::webhook::bind_loopback(port, "chatsdk receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "chatsdk receiver", |stream| {
            handle_connection(stream, &config);
        })
    }

    /// Serves at most `limit` connections, for tests that drive a known
    /// script and do not want to race a background thread.
    pub fn serve_n(self, config: ReceiverConfig, limit: usize) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_n(listener, limit, |stream| {
            handle_connection(stream, &config);
        })
    }
}

fn handle_connection(mut stream: TcpStream, config: &ReceiverConfig) {
    crate::webhook::arm_timeouts(&mut stream);
    let request = match crate::webhook::read_request(&mut stream) {
        Ok(Some(request)) => request,
        Ok(None) => return,
        Err(problem) => {
            let refused = refusal(problem);
            let _ = crate::webhook::write_reply(&mut stream, refused.status, &refused.body);
            return;
        }
    };
    let reply = route(&request, config);
    let _ = crate::webhook::write_reply(&mut stream, reply.status, &reply.body);
    if let Some(turn) = reply.turn {
        if let Err(error) = config.sink.deliver(&turn) {
            if let Some(log) = &config.log {
                log(&format!("chatsdk turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("chatsdk decision dropped: {error}"));
            }
        }
    }
}

/// The status a refused request answers with, keyed by the reason the
/// reader produced. A refused read never parses a payload.
fn refusal(problem: &'static str) -> Reply {
    match problem {
        "payload_too_large" | "headers_too_large" => Reply::error(413, problem),
        _ => Reply::error(400, problem),
    }
}

fn now_seconds(config: &ReceiverConfig) -> u64 {
    match &config.now {
        Some(clock) => clock(),
        None => std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs())
            .unwrap_or(0),
    }
}

/// Routes one request: signature first over the raw body, then JSON, the
/// envelope timestamp window, kind, and the envelope mapping. The secret
/// value is never echoed back in an error or log line.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("X-Wisp-Signature") else {
        return Reply::error(401, "missing_signature");
    };
    if presented.is_empty() {
        return Reply::error(401, "missing_signature");
    }
    let expected = if config.secret.is_empty() {
        None
    } else {
        Some(sign::chatsdk_signature(&config.secret, &request.body))
    };
    let Some(expected) = expected else {
        return Reply::error(401, "bad_signature");
    };
    if !sign::signatures_match(presented, &expected) {
        return Reply::error(401, "bad_signature");
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if !payload.is_object() {
        return Reply::error(400, "bad_json");
    }
    let Some(stamped) = payload
        .get("timestamp")
        .and_then(|value| value.as_str())
        .and_then(sign::parse_rfc3339_utc)
    else {
        return Reply::error(400, "bad_payload");
    };
    let now = now_seconds(config);
    if now.abs_diff(stamped) > REPLAY_WINDOW_SECONDS {
        return Reply::error(401, "stale_event");
    }
    let kind = match payload.get("kind") {
        None => "message",
        Some(value) => match value.as_str() {
            Some(kind @ ("message" | "decision")) => kind,
            _ => return Reply::ok(),
        },
    };
    if kind == "decision" {
        return match envelope_decision(&payload, config) {
            Some(decision) => Reply::decision(decision),
            None => Reply::ok(),
        };
    }
    if let Some(decision) = envelope_decision(&payload, config) {
        return Reply::decision(decision);
    }
    match envelope_turn(&payload, config) {
        Some(turn) => Reply::turn(turn),
        None => Reply::ok(),
    }
}

fn envelope_parts(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<(ConversationKey, String, String)> {
    if config.owner_id.is_empty() {
        return None;
    }
    let id = payload.get("id").and_then(|value| value.as_str())?;
    if id.is_empty() {
        return None;
    }
    let receipt = address::receipt(Adapter::ChatSdk, id)?;
    let author = payload.get("author").and_then(|value| value.as_str())?;
    if author != config.owner_id {
        return None;
    }
    let conversation_id = payload
        .get("conversation")
        .and_then(|value| value.as_str())?;
    let scope = match payload.get("scope") {
        None => Scope::Dm,
        Some(value) => match value.as_str() {
            Some("dm") => Scope::Dm,
            Some("channel") => Scope::Channel,
            _ => return None,
        },
    };
    let text = payload
        .get("text")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if text.contains('\u{0}') || text.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let prompt = text.trim().to_string();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let key = ConversationKey::new(Adapter::ChatSdk, scope, conversation_id).ok()?;
    Some((key, prompt, receipt))
}

/// Maps one message envelope to a turn, or `None` when any gate drops it
/// or the text is the approval grammar.
pub fn envelope_turn(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<ChannelTurn> {
    let (key, prompt, receipt) = envelope_parts(payload, config)?;
    if address::decision_from_custom_id(&prompt).is_some() {
        return None;
    }
    Some(ChannelTurn {
        conversation: key.key().to_string(),
        session_id: key.session_id().to_string(),
        receipt,
        prompt,
    })
}

/// Maps one owner envelope whose text is the approval grammar to a
/// decision. The decision never reads a `kind: decision` envelope without
/// the grammar: outside the shared grammar there is no answer.
pub fn envelope_decision(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let (key, prompt, receipt) = envelope_parts(payload, config)?;
    let allow = address::decision_from_custom_id(&prompt)?;
    let qid = prompt
        .strip_prefix(address::APPROVE_PREFIX)
        .or_else(|| prompt.strip_prefix(address::DENY_PREFIX))?
        .to_string();
    Some(ChannelDecision {
        session_id: key.session_id().to_string(),
        qid,
        allow,
        answer: None,
        receipt,
    })
}

/// Validates a Chat SDK conversation id used as an outbound reply route:
/// one key-shaped id with no URL path, query, or fragment delimiter.
pub fn parse_reply_route(route: &str) -> Option<String> {
    let valid = !route.is_empty()
        && route.len() <= 128
        && route.bytes().all(|byte| {
            (0x21..=0x7e).contains(&byte)
                && byte != b'"'
                && byte != b'\\'
                && byte != b'/'
                && byte != b'?'
                && byte != b'#'
        });
    if !valid {
        return None;
    }
    Some(route.to_string())
}

/// Whether a string is an absolute `http://` or `https://` reply URL
/// without whitespace, query, or fragment.
pub fn is_reply_url(url: &str) -> bool {
    if url.is_empty() || url.bytes().any(|byte| byte <= b' ' || byte == 0x7f) {
        return false;
    }
    if url.contains(['#', '?']) {
        return false;
    }
    match crate::http::Target::parse(url) {
        Ok(target) => !target.host.is_empty() && !target.path.contains('\\'),
        Err(_) => false,
    }
}
