//! Linear webhook receiver (`docs/design/channels-v2.md`): a loopback HTTP
//! listener that verifies `Linear-Signature` (hex HMAC-SHA256 over the raw
//! body), checks the signed `webhookTimestamp` replay window, and maps
//! owner comment mentions on issues onto the shared turn/decision contract.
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
pub const WEBHOOK_PATH: &str = "/linear/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window a webhook timestamp must fall inside, in milliseconds.
pub const REPLAY_WINDOW_MILLIS: u64 = 60_000;
/// The largest prompt a Linear turn carries.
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
        let listener = crate::webhook::bind_loopback(port, "linear receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "linear receiver", |stream| {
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
                log(&format!("linear turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("linear decision dropped: {error}"));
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

/// Routes one signed request: signature first over the raw body, then the
/// event header, JSON, event/action filter, signed timestamp window,
/// delivery header, and mapping.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("Linear-Signature") else {
        return Reply::error(401, "missing_signature");
    };
    if config.secret.is_empty()
        || !sign::signatures_match(
            presented,
            &sign::linear_signature(&config.secret, &request.body),
        )
    {
        return Reply::error(401, "bad_signature");
    }
    let Some(event) = request.header("Linear-Event") else {
        return Reply::error(400, "missing_event");
    };
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if event != "Comment" || payload.get("type").and_then(|kind| kind.as_str()) != Some("Comment") {
        return Reply::ok();
    }
    if payload.get("action").and_then(|action| action.as_str()) != Some("create") {
        return Reply::ok();
    }
    let Some(stamp) = payload
        .get("webhookTimestamp")
        .and_then(|stamp| stamp.as_u64())
    else {
        return Reply::error(400, "bad_payload");
    };
    let now_ms = now_seconds(config).saturating_mul(1000);
    if now_ms.abs_diff(stamp) > REPLAY_WINDOW_MILLIS {
        return Reply::error(401, "stale_event");
    }
    let Some(delivery) = request.header("Linear-Delivery") else {
        return Reply::error(400, "missing_delivery");
    };
    if delivery.is_empty() {
        return Reply::error(400, "missing_delivery");
    }
    if let Some(decision) = event_decision(&payload, delivery, config) {
        return Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: None,
            decision: Some(decision),
        };
    }
    match event_turn(&payload, delivery, config) {
        Some(turn) => Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: Some(turn),
            decision: None,
        },
        None => Reply::ok(),
    }
}

fn is_uuid(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() == 36
        && bytes[8] == b'-'
        && bytes[13] == b'-'
        && bytes[18] == b'-'
        && bytes[23] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| matches!(index, 8 | 13 | 18 | 23) || byte.is_ascii_hexdigit())
}

fn valid_team(team: &str) -> bool {
    !team.is_empty()
        && team.len() <= 32
        && team
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
}

fn identifier_team(identifier: &str) -> Option<&str> {
    let (team, number) = identifier.rsplit_once('-')?;
    if !valid_team(team) || number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let value = number.parse::<u64>().ok()?;
    if value == 0 {
        return None;
    }
    Some(team)
}

/// Splits a reply route `<TEAM>/<issue-uuid>` and returns the issue UUID
/// the GraphQL `commentCreate` mutation takes. Accepts only a plain team
/// key, exactly one `/`, and a UUID-shaped issue id.
pub fn parse_reply_route(route: &str) -> Option<String> {
    let (team, issue) = route.split_once('/')?;
    if team.contains('/') || !valid_team(team) || !is_uuid(issue) {
        return None;
    }
    Some(issue.to_string())
}

fn event_parts(
    payload: &serde_json::Value,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<(ConversationKey, String, String)> {
    if config.owner_id.is_empty() {
        return None;
    }
    let bot_username = config.bot_username.trim().trim_start_matches('@');
    if bot_username.is_empty() {
        return None;
    }
    if payload.get("action").and_then(|action| action.as_str()) != Some("create") {
        return None;
    }
    if payload.get("type").and_then(|kind| kind.as_str()) != Some("Comment") {
        return None;
    }
    if let Some(actor) = payload.get("actor") {
        if !actor.is_null() {
            let actor_id = actor.get("id").and_then(|id| id.as_str())?;
            if actor_id != config.owner_id {
                return None;
            }
            if let Some(kind) = actor.get("type").and_then(|kind| kind.as_str()) {
                if !kind.eq_ignore_ascii_case("user") {
                    return None;
                }
            }
        }
    }
    let data = payload.get("data")?;
    if data.get("botActor").is_some_and(|actor| !actor.is_null()) {
        return None;
    }
    if data
        .get("externalUser")
        .is_some_and(|actor| !actor.is_null())
    {
        return None;
    }
    let user = data.get("user");
    let user_id = user
        .and_then(|user| user.get("id"))
        .and_then(|id| id.as_str());
    let field_id = data.get("userId").and_then(|id| id.as_str());
    let author = match (user_id, field_id) {
        (Some(a), Some(b)) if a != b => return None,
        (Some(a), _) | (_, Some(a)) => a,
        _ => return None,
    };
    if author != config.owner_id {
        return None;
    }
    if let Some(user) = user {
        for key in ["name", "displayName"] {
            if let Some(name) = user.get(key).and_then(|name| name.as_str()) {
                if name.eq_ignore_ascii_case(bot_username) {
                    return None;
                }
            }
        }
    }
    let body = data
        .get("body")
        .and_then(|body| body.as_str())
        .unwrap_or("");
    if body.contains('\u{0}') || body.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let (prompt, mentioned) = crate::mention::strip_at_mention(body, bot_username);
    if !mentioned || prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let issue = data.get("issue");
    let issue_id = data.get("issueId").and_then(|id| id.as_str());
    let nested_id = issue
        .and_then(|issue| issue.get("id"))
        .and_then(|id| id.as_str());
    let issue_uuid = match (issue_id, nested_id) {
        (Some(a), Some(b)) if a != b => return None,
        (Some(a), _) | (_, Some(a)) => a,
        _ => return None,
    };
    if !is_uuid(issue_uuid) {
        return None;
    }
    let identifier = issue
        .and_then(|issue| issue.get("identifier"))
        .and_then(|identifier| identifier.as_str())?;
    let team = identifier_team(identifier)?;
    if let Some(team_key) = issue
        .and_then(|issue| issue.get("team"))
        .and_then(|team| team.get("key"))
        .and_then(|key| key.as_str())
    {
        if !team_key.is_empty() && team_key != team {
            return None;
        }
    }
    let id = format!("{team}/{issue_uuid}");
    let key = ConversationKey::new(Adapter::Linear, Scope::Channel, &id).ok()?;
    let receipt = address::receipt(Adapter::Linear, delivery)?;
    Some((key, prompt, receipt))
}

/// Maps one `Comment` `create` payload to a turn, or `None` when any gate
/// drops it or the text is the approval grammar.
pub fn event_turn(
    payload: &serde_json::Value,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<ChannelTurn> {
    let (key, prompt, receipt) = event_parts(payload, delivery, config)?;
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

/// Maps one comment whose stripped text is the approval grammar to a
/// decision. Linear has no button component; a mention comment carrying
/// `wisp-approve:<qid>` / `wisp-deny:<qid>` is the HITL path.
pub fn event_decision(
    payload: &serde_json::Value,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let (key, prompt, receipt) = event_parts(payload, delivery, config)?;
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
