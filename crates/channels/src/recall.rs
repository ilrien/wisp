//! Recall.ai meeting webhook receiver (`docs/design/channels-v7.md`): a
//! loopback HTTP listener that verifies Recall's workspace verification
//! secret signature over the raw body (`webhook-id`, `webhook-timestamp`,
//! `webhook-signature` — or the legacy `svix-*` header set), the webhook
//! timestamp window, and the shared owner gate, mapping the owner's
//! finalized `transcript.data` utterances and
//! `participant_events.chat_message` messages onto the shared
//! turn/decision contract.
//!
//! The listener binds `127.0.0.1` only and takes an ephemeral port. Every
//! request is bounded by the shared `webhook` reader (16 KiB head, 256 KiB
//! body, 5 second deadline); signature verification covers the raw body
//! bytes before any JSON parse.
use std::collections::VecDeque;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};
use crate::sign;

/// The one route the receiver serves.
pub const WEBHOOK_PATH: &str = "/recall/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window a webhook timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a Recall turn carries.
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

/// Bounded in-process receipt dedupe: the last `DEDUPE_CAP` segment ids
/// the receiver admitted. Recall retries a failed delivery with the same
/// payload, so a derived segment id that was already admitted answers
/// `200` and is dropped.
#[derive(Debug)]
pub struct Dedupe {
    seen: Mutex<VecDeque<String>>,
}

/// How many receipts the in-process dedupe remembers.
pub const DEDUPE_CAP: usize = 1024;

impl Dedupe {
    pub fn new() -> Self {
        Self {
            seen: Mutex::new(VecDeque::new()),
        }
    }

    /// Records `id` and returns whether it was new; `false` means it was
    /// already seen (or the lock was poisoned, which drops rather than
    /// replays).
    pub fn record(&self, id: &str) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        if seen.iter().any(|entry| entry == id) {
            return false;
        }
        if seen.len() >= DEDUPE_CAP {
            seen.pop_front();
        }
        seen.push_back(id.to_string());
        true
    }
}

impl Default for Dedupe {
    fn default() -> Self {
        Self::new()
    }
}

/// The receiver configuration, with credentials already resolved.
pub struct ReceiverConfig {
    pub owner_id: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
    pub dedupe: Arc<Dedupe>,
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
        let listener = crate::webhook::bind_loopback(port, "recall receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "recall receiver", |stream| {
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
                log(&format!("recall turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("recall decision dropped: {error}"));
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

/// Whether a `webhook-id` header value can be signed content: non-empty
/// printable ASCII without whitespace, at most 128 bytes.
pub fn is_header_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| (0x21..=0x7e).contains(&byte) && byte != b'"' && byte != b'\\')
}

fn signature_header_matches(presented: &str, expected: &str) -> bool {
    presented.split_whitespace().any(|entry| {
        entry
            .strip_prefix("v1,")
            .is_some_and(|signature| sign::signatures_match(signature, expected))
    })
}

/// Routes one request: path, method, Recall verification headers, the
/// signature over the raw body, the timestamp window, JSON, dedupe, and
/// the event mapping. The secret value is never echoed back in an error or
/// log line.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    let path = request.path.split('?').next().unwrap_or("");
    if path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let presented = request
        .header("webhook-signature")
        .or_else(|| request.header("svix-signature"));
    let Some(presented) = presented else {
        return Reply::error(401, "missing_signature");
    };
    if presented.is_empty() {
        return Reply::error(401, "missing_signature");
    }
    let id_header = request
        .header("webhook-id")
        .or_else(|| request.header("svix-id"))
        .filter(|id| is_header_id(id));
    let Some(webhook_id) = id_header else {
        return Reply::error(400, "bad_payload");
    };
    let timestamp_header = request
        .header("webhook-timestamp")
        .or_else(|| request.header("svix-timestamp"))
        .and_then(|raw| raw.parse::<u64>().ok().map(|stamp| (raw, stamp)));
    let Some((timestamp_raw, stamped)) = timestamp_header else {
        return Reply::error(400, "bad_payload");
    };
    let expected = if config.secret.is_empty() {
        None
    } else {
        sign::recall_signature(&config.secret, webhook_id, timestamp_raw, &request.body)
    };
    let Some(expected) = expected else {
        return Reply::error(401, "bad_signature");
    };
    if !signature_header_matches(presented, &expected) {
        return Reply::error(401, "bad_signature");
    }
    let now = now_seconds(config);
    if now.abs_diff(stamped) > REPLAY_WINDOW_SECONDS {
        return Reply::error(401, "stale_event");
    }
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if !payload.is_object() {
        return Reply::error(400, "bad_json");
    }
    if let Some(decision) = event_decision(&payload, config) {
        if !config.dedupe.record(&decision.receipt) {
            return Reply::ok();
        }
        return Reply::decision(decision);
    }
    if let Some(turn) = event_turn(&payload, config) {
        if !config.dedupe.record(&turn.receipt) {
            return Reply::ok();
        }
        return Reply::turn(turn);
    }
    Reply::ok()
}

/// One mapped event: conversation key, prompt, receipt, and whether it
/// came from a chat message (the only source of approval decisions).
struct Parts {
    key: ConversationKey,
    prompt: String,
    receipt: String,
    chat: bool,
}

fn participant_id(participant: &serde_json::Value) -> Option<String> {
    match participant.get("id")? {
        serde_json::Value::Number(number) => Some(number.to_string()),
        serde_json::Value::String(value) => Some(value.clone()),
        _ => None,
    }
}

fn segment_receipt(kind: &str, seed: &str) -> Option<String> {
    let digest = sign::sha256(seed.as_bytes());
    let short = sign::hex(&digest[..8]);
    address::receipt(Adapter::Recall, &format!("{kind}-{short}"))
}

fn event_parts(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<Parts> {
    if config.owner_id.is_empty() {
        return None;
    }
    let event = payload.get("event").and_then(|value| value.as_str())?;
    let chat = match event {
        "transcript.data" => false,
        "participant_events.chat_message" => true,
        _ => return None,
    };
    let data = payload.get("data")?;
    let bot_id = data
        .get("bot")
        .and_then(|bot| bot.get("id"))
        .and_then(|value| value.as_str())?;
    if bot_id.is_empty() {
        return None;
    }
    let inner = data.get("data")?;
    let participant = inner.get("participant")?;
    let speaker = participant_id(participant)?;
    if speaker != config.owner_id {
        return None;
    }
    let (text, receipt) = if chat {
        let message = inner.get("data")?;
        let to = message.get("to").and_then(|value| value.as_str());
        if let Some(to) = to {
            if to != "everyone" {
                return None;
            }
        }
        let text = message.get("text").and_then(|value| value.as_str())?;
        let timestamp = inner.get("timestamp");
        let absolute = timestamp
            .and_then(|value| value.get("absolute"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let relative = timestamp
            .and_then(|value| value.get("relative"))
            .and_then(|value| value.as_f64())
            .map(|value| value.to_string())
            .unwrap_or_default();
        let events_id = data
            .get("participant_events")
            .and_then(|value| value.get("id"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let seed =
            format!("chat\n{bot_id}\n{events_id}\n{speaker}\n{absolute}\n{relative}\n{text}");
        let receipt = segment_receipt("chat", &seed)?;
        (text.to_string(), receipt)
    } else {
        let words = inner.get("words").and_then(|value| value.as_array())?;
        let mut text = String::new();
        for word in words {
            let Some(piece) = word.get("text").and_then(|value| value.as_str()) else {
                continue;
            };
            if !text.is_empty() {
                text.push(' ');
            }
            text.push_str(piece);
        }
        let transcript_id = data
            .get("transcript")
            .and_then(|value| value.get("id"))
            .and_then(|value| value.as_str())
            .unwrap_or("");
        let start = words
            .first()
            .and_then(|word| word.get("start_timestamp"))
            .and_then(|stamp| stamp.get("relative"))
            .and_then(|value| value.as_f64())
            .map(|value| value.to_string())
            .unwrap_or_default();
        let seed = format!("transcript\n{bot_id}\n{transcript_id}\n{speaker}\n{start}\n{text}");
        let receipt = segment_receipt("seg", &seed)?;
        (text, receipt)
    };
    if text.contains('\u{0}') || text.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let prompt = text.trim().to_string();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let key = ConversationKey::new(Adapter::Recall, Scope::Meeting, bot_id).ok()?;
    Some(Parts {
        key,
        prompt,
        receipt,
        chat,
    })
}

/// Maps one finalized owner utterance or owner chat message to a turn, or
/// `None` when any gate drops it or a chat message is the approval grammar.
pub fn event_turn(payload: &serde_json::Value, config: &ReceiverConfig) -> Option<ChannelTurn> {
    let parts = event_parts(payload, config)?;
    if parts.chat && address::decision_from_custom_id(&parts.prompt).is_some() {
        return None;
    }
    Some(ChannelTurn {
        conversation: parts.key.key().to_string(),
        session_id: parts.key.session_id().to_string(),
        receipt: parts.receipt,
        prompt: parts.prompt,
    })
}

/// Maps one owner chat message whose trimmed text is the approval grammar
/// to a decision. A meeting has no button component; an owner chat message
/// carrying `wisp-approve:<qid>` / `wisp-deny:<qid>` is the HITL path.
pub fn event_decision(
    payload: &serde_json::Value,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let parts = event_parts(payload, config)?;
    if !parts.chat {
        return None;
    }
    let allow = address::decision_from_custom_id(&parts.prompt)?;
    let qid = parts
        .prompt
        .strip_prefix(address::APPROVE_PREFIX)
        .or_else(|| parts.prompt.strip_prefix(address::DENY_PREFIX))?
        .to_string();
    Some(ChannelDecision {
        session_id: parts.key.session_id().to_string(),
        qid,
        allow,
        answer: None,
        receipt: parts.receipt,
    })
}

/// Validates a Recall bot id used as an outbound reply route: one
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

/// Whether a string is an absolute `http://` or `https://` API base URL
/// without whitespace, query, or fragment.
pub fn is_api_base(url: &str) -> bool {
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
