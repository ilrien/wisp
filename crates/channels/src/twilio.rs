//! Twilio SMS webhook receiver (`docs/design/channels-v2.md`): a loopback
//! HTTP listener that verifies `X-Twilio-Signature` (Base64 HMAC-SHA1 over
//! the configured webhook URL plus sorted form parameters), checks the
//! bounded in-process `MessageSid` replay cache, and maps owner SMS turns
//! and approval keywords onto the shared turn/decision contract.
//!
//! The listener binds `127.0.0.1` only and takes an ephemeral port. Every
//! request is bounded by the shared `webhook` reader (16 KiB head, 256 KiB
//! body, 5 second deadline); signature verification covers the raw request
//! URL choice and every decoded form parameter before mapping.
use std::collections::{BTreeSet, VecDeque};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};
use crate::{http, sign};

/// The one route the receiver serves.
pub const WEBHOOK_PATH: &str = "/twilio/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The largest prompt a Twilio turn carries.
pub const MAX_PROMPT_BYTES: usize = 8192;
/// The number of delivered receipts remembered for replay suppression.
pub const REPLAY_CAPACITY: usize = 1024;
/// The read deadline for one request.
pub const READ_TIMEOUT: Duration = crate::webhook::READ_TIMEOUT;
/// One parsed request head plus body.
pub use crate::webhook::Request;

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

/// A bounded in-process set of delivered receipts: the first occurrence is
/// accepted, a replay is refused, and a full cache evicts oldest first.
#[derive(Debug)]
pub struct ReplayCache {
    capacity: usize,
    seen: Mutex<VecDeque<String>>,
}

impl ReplayCache {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity,
            seen: Mutex::new(VecDeque::new()),
        }
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Records `receipt`; returns `true` when it is new and `false` when it
    /// has already been delivered inside the cache.
    pub fn accept(&self, receipt: &str) -> bool {
        if self.capacity == 0 {
            return true;
        }
        let mut seen = match self.seen.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        if seen.iter().any(|entry| entry == receipt) {
            return false;
        }
        while seen.len() >= self.capacity {
            seen.pop_front();
        }
        seen.push_back(receipt.to_string());
        true
    }
}

impl Default for ReplayCache {
    fn default() -> Self {
        Self::new(REPLAY_CAPACITY)
    }
}

/// The receiver configuration, with credentials already resolved.
pub struct ReceiverConfig {
    pub owner_phone: String,
    pub auth_token: String,
    pub webhook_url: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub replay: ReplayCache,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_phone", &self.owner_phone)
            .field("has_auth_token", &!self.auth_token.is_empty())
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
        let listener = crate::webhook::bind_loopback(port, "twilio receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "twilio receiver", |stream| {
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
                log(&format!("twilio turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("twilio decision dropped: {error}"));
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

/// Whether `value` is an E.164 phone number: `+` and 7 to 15 digits with a
/// non-zero leading digit.
pub fn is_e164(value: &str) -> bool {
    let Some(digits) = value.strip_prefix('+') else {
        return false;
    };
    (7..=15).contains(&digits.len())
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && !digits.starts_with('0')
}

/// Whether `value` is a Twilio account SID: `AC` followed by 32 hex digits.
pub fn is_account_sid(value: &str) -> bool {
    value.len() == 34
        && value.starts_with("AC")
        && value[2..].bytes().all(|byte| byte.is_ascii_hexdigit())
}

/// Whether `value` is an absolute `http://` or `https://` webhook URL with
/// no whitespace or control bytes.
pub fn is_webhook_url(value: &str) -> bool {
    !value.is_empty()
        && !value.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
        && (value.starts_with("http://") || value.starts_with("https://"))
        && http::Target::parse(value).is_ok()
}

fn is_form_content_type(raw: &str) -> bool {
    raw.split(';')
        .next()
        .map(str::trim)
        .is_some_and(|mime| mime.eq_ignore_ascii_case("application/x-www-form-urlencoded"))
}

fn has_duplicate_names(pairs: &[(String, String)]) -> bool {
    let mut names = BTreeSet::new();
    for (name, _) in pairs {
        if !names.insert(name.as_str()) {
            return true;
        }
    }
    false
}

fn param<'a>(pairs: &'a [(String, String)], name: &str) -> Option<&'a str> {
    pairs
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

/// Routes one signed form request: path, method, signature header, content
/// type, form decode, signature over the configured URL and every
/// parameter, then mapping and the replay cache.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    let path = request.path.split('?').next().unwrap_or("");
    if path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("X-Twilio-Signature") else {
        return Reply::error(401, "missing_signature");
    };
    let Some(content_type) = request.header("Content-Type") else {
        return Reply::error(400, "bad_content_type");
    };
    if !is_form_content_type(content_type) {
        return Reply::error(400, "bad_content_type");
    }
    let Ok(body) = std::str::from_utf8(&request.body) else {
        return Reply::error(400, "bad_form");
    };
    let Ok(pairs) = http::form_decode_pairs(body) else {
        return Reply::error(400, "bad_form");
    };
    if has_duplicate_names(&pairs) {
        return Reply::error(400, "bad_form");
    }
    let expected = sign::twilio_signature(&config.auth_token, &config.webhook_url, &pairs);
    if config.auth_token.is_empty() || !sign::signatures_match(presented, &expected) {
        return Reply::error(401, "bad_signature");
    }
    if let Some(decision) = event_decision(&pairs, config) {
        if !config.replay.accept(&decision.receipt) {
            return Reply::ok();
        }
        return Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: None,
            decision: Some(decision),
        };
    }
    match event_turn(&pairs, config) {
        Some(turn) => {
            if !config.replay.accept(&turn.receipt) {
                return Reply::ok();
            }
            Reply {
                status: 200,
                body: "{\"ok\":true}".to_string(),
                turn: Some(turn),
                decision: None,
            }
        }
        None => Reply::ok(),
    }
}

/// Splits a reply route `<from>.<to>` into `(owner phone, Twilio number)`
/// with both sides validated as E.164.
pub fn parse_reply_route(route: &str) -> Option<(String, String)> {
    let (owner, twilio_number) = route.split_once('.')?;
    if !is_e164(owner) || !is_e164(twilio_number) {
        return None;
    }
    Some((owner.to_string(), twilio_number.to_string()))
}

fn event_parts(
    pairs: &[(String, String)],
    config: &ReceiverConfig,
) -> Option<(ConversationKey, String, String)> {
    let from = param(pairs, "From")?;
    let to = param(pairs, "To")?;
    let body = param(pairs, "Body")?;
    let sid = param(pairs, "MessageSid")?;
    if from.is_empty() || to.is_empty() || sid.is_empty() {
        return None;
    }
    if !is_e164(from) || !is_e164(to) {
        return None;
    }
    if config.owner_phone.is_empty() || from != config.owner_phone {
        return None;
    }
    if body.contains('\u{0}') || body.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let prompt = body.trim();
    if prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let id = format!("{from}.{to}");
    let key = ConversationKey::new(Adapter::Twilio, Scope::Dm, &id).ok()?;
    let receipt = address::receipt(Adapter::Twilio, sid)?;
    Some((key, prompt.to_string(), receipt))
}

/// Maps one decoded SMS form to a turn, or `None` when any gate drops it
/// or the trimmed body is the approval grammar.
pub fn event_turn(pairs: &[(String, String)], config: &ReceiverConfig) -> Option<ChannelTurn> {
    let (key, prompt, receipt) = event_parts(pairs, config)?;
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

/// Maps one SMS whose trimmed body is the approval grammar to a decision.
/// An SMS has no buttons; an owner reply carrying `wisp-approve:<qid>` /
/// `wisp-deny:<qid>` is the HITL path.
pub fn event_decision(
    pairs: &[(String, String)],
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let (key, prompt, receipt) = event_parts(pairs, config)?;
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
