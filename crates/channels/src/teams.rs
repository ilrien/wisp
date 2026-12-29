//! Microsoft Teams webhook receiver (`docs/design/channels-v3.md`): a
//! loopback HTTP listener that verifies the Teams outgoing-webhook
//! `Authorization: HMAC <base64>` signature over the raw body, checks the
//! activity timestamp window, and maps owner messages and approval
//! keywords onto the shared turn/decision contract.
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
pub const WEBHOOK_PATH: &str = "/teams/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window an activity timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a Teams turn carries.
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
}

/// The receiver configuration, with credentials already resolved.
pub struct ReceiverConfig {
    pub owner_id: String,
    pub bot_name: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_id", &self.owner_id)
            .field("bot_name", &self.bot_name)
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
        let listener = crate::webhook::bind_loopback(port, "teams receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "teams receiver", |stream| {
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
                log(&format!("teams turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("teams decision dropped: {error}"));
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

/// The `<signature>` part of an `Authorization: HMAC <signature>` header.
fn authorization_signature(header: &str) -> Option<&str> {
    let (scheme, rest) = header.split_once(' ')?;
    if !scheme.eq_ignore_ascii_case("HMAC") || rest.is_empty() || rest.contains(' ') {
        return None;
    }
    Some(rest)
}

/// Routes one request: signature first over the raw body, then JSON, the
/// activity timestamp window, and the activity mapping. The secret value
/// is never echoed back in an error or log line.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("Authorization") else {
        return Reply::error(401, "missing_signature");
    };
    if presented.is_empty() {
        return Reply::error(401, "missing_signature");
    }
    let Some(signature) = authorization_signature(presented) else {
        return Reply::error(401, "bad_signature");
    };
    let expected = if config.secret.is_empty() {
        None
    } else {
        sign::teams_signature(&config.secret, &request.body)
    };
    let Some(expected) = expected else {
        return Reply::error(401, "bad_signature");
    };
    if !sign::signatures_match(signature, &expected) {
        return Reply::error(401, "bad_signature");
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if payload.get("type").and_then(|kind| kind.as_str()) != Some("message") {
        return Reply::ok();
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
    if let Some(decision) = activity_decision(&payload, config) {
        return Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: None,
            decision: Some(decision),
        };
    }
    match activity_turn(&payload, config) {
        Some(turn) => Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: Some(turn),
            decision: None,
        },
        None => Reply::ok(),
    }
}

/// Removes every `<at>Bot Name</at>` tag and `@Bot Name` handle for the
/// configured bot (ASCII case-insensitive) with a space, reporting whether
/// any was found. A handle only matches at a token boundary so
/// `@wisp_bot_extra` is not read as a mention of `wisp_bot`.
pub fn strip_bot_mention(text: &str, bot_name: &str) -> (String, bool) {
    let bot_name = bot_name.trim();
    if bot_name.is_empty() {
        return (text.to_string(), false);
    }
    let lower = text.to_ascii_lowercase();
    let tag = format!("<at>{}</at>", bot_name.to_ascii_lowercase());
    let handle = format!("@{}", bot_name.to_ascii_lowercase());
    let mut out = String::with_capacity(text.len());
    let mut mentioned = false;
    let mut index = 0;
    while index < text.len() {
        let rest = &lower[index..];
        if rest.starts_with(&tag) {
            out.push(' ');
            mentioned = true;
            index += tag.len();
            continue;
        }
        if rest.starts_with(&handle) {
            let after = lower.as_bytes().get(index + handle.len()).copied();
            let boundary = !after
                .is_some_and(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-');
            if boundary {
                out.push(' ');
                mentioned = true;
                index += handle.len();
                continue;
            }
        }
        let Some(character) = text[index..].chars().next() else {
            break;
        };
        out.push(character);
        index += character.len_utf8();
    }
    (out, mentioned)
}

fn activity_parts(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<(ConversationKey, String, String)> {
    if config.owner_id.is_empty() {
        return None;
    }
    let activity_id = payload.get("id").and_then(|value| value.as_str())?;
    if activity_id.is_empty() {
        return None;
    }
    let receipt = address::receipt(Adapter::Teams, activity_id)?;
    let from = payload.get("from")?;
    let author = from
        .get("aadObjectId")
        .and_then(|value| value.as_str())
        .filter(|value| !value.is_empty())
        .or_else(|| from.get("id").and_then(|value| value.as_str()))?;
    if author != config.owner_id {
        return None;
    }
    if let (Some(from_id), Some(recipient_id)) = (
        from.get("id").and_then(|value| value.as_str()),
        payload
            .get("recipient")
            .and_then(|recipient| recipient.get("id"))
            .and_then(|value| value.as_str()),
    ) {
        if from_id == recipient_id {
            return None;
        }
    }
    let conversation = payload.get("conversation")?;
    let conversation_id = conversation.get("id").and_then(|value| value.as_str())?;
    let kind = conversation
        .get("conversationType")
        .and_then(|value| value.as_str())?;
    let scope = match kind {
        "personal" => Scope::Dm,
        "channel" | "groupChat" => Scope::Channel,
        _ => return None,
    };
    let text = payload
        .get("text")
        .and_then(|value| value.as_str())
        .unwrap_or("");
    if text.contains('\u{0}') || text.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let (stripped, mentioned) = strip_bot_mention(text, &config.bot_name);
    if scope == Scope::Channel && !mentioned {
        return None;
    }
    let prompt = stripped.trim().to_string();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let key = ConversationKey::new(Adapter::Teams, scope, conversation_id).ok()?;
    Some((key, prompt, receipt))
}

/// Maps one message activity to a turn, or `None` when any gate drops it
/// or the text is the approval grammar.
pub fn activity_turn(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<ChannelTurn> {
    let (key, prompt, receipt) = activity_parts(payload, config)?;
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

/// Maps one owner message whose stripped text is the approval grammar to a
/// decision. Teams Adaptive Card submits are not parsed; the reply keyword
/// is the HITL path.
pub fn activity_decision(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let (key, prompt, receipt) = activity_parts(payload, config)?;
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

/// Validates a Teams conversation id used as an outbound reply route: one
/// key-shaped id with no URL path, query, or fragment delimiter.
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
