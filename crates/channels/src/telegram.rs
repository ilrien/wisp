//! Telegram webhook receiver (`docs/design/channels-v1.md`): a loopback
//! HTTP listener that compares the Bot API secret-token header, checks the
//! message timestamp window, and maps owner messages and inline-keyboard
//! callback queries onto the shared turn/decision contract.
//!
//! The listener binds `127.0.0.1` only and takes an ephemeral port. Every
//! request is bounded by the shared `webhook` reader (16 KiB head, 256 KiB
//! body, 5 second deadline); every path is explicit: unknown route is
//! `404`, wrong method `405`, and nothing is silently acknowledged.
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, DeliveryState, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};
use crate::sign;

/// The one route the receiver serves.
pub const WEBHOOK_PATH: &str = "/telegram/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window a message timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a Telegram turn carries.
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
    /// An inbound turn to hand to the sink once the reply is written. The
    /// order matters: Telegram sees its `200` before the host starts a turn.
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
    pub bot_username: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_id", &self.owner_id)
            .field("bot_username", &self.bot_username)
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
        let listener = crate::webhook::bind_loopback(port, "telegram receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "telegram receiver", |stream| {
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
                log(&format!("telegram turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("telegram decision dropped: {error}"));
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

/// Routes one request: secret header first, then JSON, timestamp window,
/// and the update mapping. The secret value is never echoed back in an
/// error or log line.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("X-Telegram-Bot-Api-Secret-Token") else {
        return Reply::error(401, "missing_secret");
    };
    if config.secret.is_empty() || !sign::signatures_match(presented, &config.secret) {
        return Reply::error(401, "bad_secret");
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if payload.get("message").is_some() {
        let Some(date) = payload
            .get("message")
            .and_then(|message| message.get("date"))
            .and_then(|date| date.as_u64())
        else {
            return Reply::error(400, "bad_payload");
        };
        let now = now_seconds(config);
        if now.abs_diff(date) > REPLAY_WINDOW_SECONDS {
            return Reply::error(401, "stale_event");
        }
        return match message_turn(&payload, config) {
            Some(turn) => Reply {
                status: 200,
                body: "{\"ok\":true}".to_string(),
                turn: Some(turn),
                decision: None,
            },
            None => Reply::ok(),
        };
    }
    if payload.get("callback_query").is_some() {
        return match callback_decision(&payload, config) {
            Some(decision) => Reply {
                status: 200,
                body: "{\"ok\":true}".to_string(),
                turn: None,
                decision: Some(decision),
            },
            None => Reply::ok(),
        };
    }
    Reply::ok()
}

fn key_for_message(
    chat_type: &str,
    chat_id: &str,
    message: &serde_json::Value,
) -> Option<ConversationKey> {
    let base_scope = match chat_type {
        "private" => Scope::Dm,
        "group" | "supergroup" => Scope::Channel,
        _ => return None,
    };
    let is_topic = message
        .get("is_topic_message")
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let thread = message
        .get("message_thread_id")
        .and_then(|value| value.as_i64());
    match (is_topic, thread) {
        (true, Some(thread)) if thread > 0 => {
            ConversationKey::new_thread(Adapter::Telegram, chat_id, &thread.to_string()).ok()
        }
        _ => ConversationKey::new(Adapter::Telegram, base_scope, chat_id).ok(),
    }
}

/// Maps one `message` update to a turn, or `None` when any gate drops it.
pub fn message_turn(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<ChannelTurn> {
    let update_id = payload
        .get("update_id")
        .and_then(|id| id.as_i64())?
        .to_string();
    let message = payload.get("message")?;
    let from = message.get("from")?;
    if from
        .get("is_bot")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let from_id = from.get("id").and_then(|id| id.as_i64())?.to_string();
    if config.owner_id.is_empty() || from_id != config.owner_id {
        return None;
    }
    let chat = message.get("chat")?;
    let chat_type = chat.get("type").and_then(|kind| kind.as_str())?;
    let chat_id = chat.get("id").and_then(|id| id.as_i64())?.to_string();
    let text = message
        .get("text")
        .and_then(|text| text.as_str())
        .unwrap_or("");
    if text.contains('\u{0}') || text.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let (prompt, mentioned) = crate::mention::strip_at_mention(text, &config.bot_username);
    if matches!(chat_type, "group" | "supergroup") && !mentioned {
        return None;
    }
    let key = key_for_message(chat_type, &chat_id, message)?;
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let receipt = address::receipt(Adapter::Telegram, &update_id)?;
    Some(ChannelTurn {
        conversation: key.key().to_string(),
        session_id: key.session_id().to_string(),
        receipt,
        prompt,
    })
}

/// Maps one `callback_query` update to a decision, or `None` when the
/// owner gate, approval grammar, or chat addressing drops it.
pub fn callback_decision(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let callback = payload.get("callback_query")?;
    let from = callback.get("from")?;
    if from
        .get("is_bot")
        .and_then(|value| value.as_bool())
        .unwrap_or(false)
    {
        return None;
    }
    let from_id = from.get("id").and_then(|id| id.as_i64())?.to_string();
    if config.owner_id.is_empty() || from_id != config.owner_id {
        return None;
    }
    let data = callback.get("data").and_then(|data| data.as_str())?;
    let allow = address::decision_from_custom_id(data)?;
    let qid = data
        .strip_prefix(address::APPROVE_PREFIX)
        .or_else(|| data.strip_prefix(address::DENY_PREFIX))?
        .to_string();
    let message = callback.get("message")?;
    let chat = message.get("chat")?;
    let chat_type = chat.get("type").and_then(|kind| kind.as_str())?;
    let chat_id = chat.get("id").and_then(|id| id.as_i64())?.to_string();
    let key = key_for_message(chat_type, &chat_id, message)?;
    let callback_id = callback.get("id").and_then(|id| id.as_str())?;
    let receipt = address::receipt(Adapter::Telegram, callback_id)?;
    Some(ChannelDecision {
        session_id: key.session_id().to_string(),
        qid,
        allow,
        answer: None,
        receipt,
    })
}

/// The delivery state a receiver reports for a queued turn. The receiver
/// acknowledges before delivering, so the state is not observed by
/// Telegram; it is kept so a listener can log what the sink did.
pub const DEFAULT_DELIVERY: DeliveryState = DeliveryState::Started;
