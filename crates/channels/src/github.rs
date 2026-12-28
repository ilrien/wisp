//! GitHub mention webhook receiver (`docs/design/channels-v1.md`): a
//! loopback HTTP listener that verifies `X-Hub-Signature-256`, checks the
//! comment's event-time window, and maps owner mentions on issue and pull
//! request review comments onto the shared turn/decision contract.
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
pub const WEBHOOK_PATH: &str = "/github/webhook";
/// The largest request body accepted, in bytes.
pub const MAX_BODY_BYTES: usize = crate::webhook::MAX_BODY_BYTES;
/// The largest request head accepted, in bytes.
pub const MAX_HEAD_BYTES: usize = crate::webhook::MAX_HEAD_BYTES;
/// The replay window a comment timestamp must fall inside, in seconds.
pub const REPLAY_WINDOW_SECONDS: u64 = 300;
/// The largest prompt a GitHub turn carries.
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
    pub bot_login: String,
    pub secret: String,
    pub sink: Arc<dyn SessionSink>,
    pub log: Option<LogFn>,
    pub now: Option<Clock>,
}

impl core::fmt::Debug for ReceiverConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ReceiverConfig")
            .field("owner_id", &self.owner_id)
            .field("bot_login", &self.bot_login)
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
        let listener = crate::webhook::bind_loopback(port, "github receiver")?;
        Ok(Self { listener })
    }

    pub fn port(&self) -> Result<u16, String> {
        crate::webhook::bound_port(&self.listener)
    }

    /// Serves until `stop` is set.
    pub fn serve(self, config: ReceiverConfig, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Receiver { listener } = self;
        crate::webhook::serve_loop(listener, stop, "github receiver", |stream| {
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
                log(&format!("github turn dropped: {error}"));
            }
        }
    }
    if let Some(decision) = reply.decision {
        if let Err(error) = config.sink.decide(&decision) {
            if let Some(log) = &config.log {
                log(&format!("github decision dropped: {error}"));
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
/// event header, JSON, event-time window, delivery header, and mapping.
pub fn route(request: &Request, config: &ReceiverConfig) -> Reply {
    if request.path != WEBHOOK_PATH {
        return Reply::error(404, "unknown_route");
    }
    if request.method != "POST" {
        return Reply::error(405, "method_not_allowed");
    }
    let Some(presented) = request.header("X-Hub-Signature-256") else {
        return Reply::error(401, "missing_signature");
    };
    if config.secret.is_empty()
        || !sign::signatures_match(
            presented,
            &sign::github_signature(&config.secret, &request.body),
        )
    {
        return Reply::error(401, "bad_signature");
    }
    let Some(event) = request.header("X-GitHub-Event") else {
        return Reply::error(400, "missing_event");
    };
    let Ok(payload) = serde_json::from_slice::<serde_json::Value>(&request.body) else {
        return Reply::error(400, "bad_json");
    };
    if event == "ping" {
        return Reply::ok();
    }
    if event != "issue_comment" && event != "pull_request_review_comment" {
        return Reply::ok();
    }
    if payload.get("action").and_then(|action| action.as_str()) != Some("created") {
        return Reply::ok();
    }
    let Some(created_at) = payload
        .get("comment")
        .and_then(|comment| comment.get("created_at"))
        .and_then(|stamp| stamp.as_str())
        .and_then(sign::parse_rfc3339_utc)
    else {
        return Reply::ok();
    };
    let now = now_seconds(config);
    if now.abs_diff(created_at) > REPLAY_WINDOW_SECONDS {
        return Reply::error(401, "stale_event");
    }
    let Some(delivery) = request.header("X-GitHub-Delivery") else {
        return Reply::error(400, "missing_delivery");
    };
    if delivery.is_empty() {
        return Reply::error(400, "missing_delivery");
    }
    if let Some(decision) = event_decision(&payload, event, delivery, config) {
        return Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: None,
            decision: Some(decision),
        };
    }
    match event_turn(&payload, event, delivery, config) {
        Some(turn) => Reply {
            status: 200,
            body: "{\"ok\":true}".to_string(),
            turn: Some(turn),
            decision: None,
        },
        None => Reply::ok(),
    }
}

fn is_repo_char(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.')
}

fn valid_repo(full_name: &str) -> bool {
    let mut parts = full_name.split('/');
    let (Some(owner), Some(repo), None) = (parts.next(), parts.next(), parts.next()) else {
        return false;
    };
    !owner.is_empty()
        && !repo.is_empty()
        && owner.bytes().all(is_repo_char)
        && repo.bytes().all(is_repo_char)
}

/// Splits a reply route `<owner>/<repo>#<number>` into validated parts.
/// Accepts only plain account/repository characters and a positive decimal
/// issue number.
pub fn parse_reply_route(route: &str) -> Option<(String, String, String)> {
    let (repo, number) = route.rsplit_once('#')?;
    let issue = number.parse::<u64>().ok().filter(|issue| *issue > 0)?;
    let (owner, name) = repo.split_once('/')?;
    if owner.is_empty()
        || name.is_empty()
        || name.contains('/')
        || !owner.bytes().all(is_repo_char)
        || !name.bytes().all(is_repo_char)
    {
        return None;
    }
    Some((owner.to_string(), name.to_string(), issue.to_string()))
}

fn event_parts(
    payload: &serde_json::Value,
    event: &str,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<(ConversationKey, String, String)> {
    if config.owner_id.is_empty() {
        return None;
    }
    let bot_login = config.bot_login.trim().trim_start_matches('@');
    if bot_login.is_empty() {
        return None;
    }
    if payload.get("action").and_then(|action| action.as_str()) != Some("created") {
        return None;
    }
    let comment = payload.get("comment")?;
    let user = comment.get("user")?;
    let login = user.get("login").and_then(|login| login.as_str())?;
    if login.is_empty() || login != config.owner_id {
        return None;
    }
    if user.get("type").and_then(|kind| kind.as_str()) == Some("Bot") {
        return None;
    }
    if login.eq_ignore_ascii_case(bot_login) {
        return None;
    }
    if let Some(sender) = payload.get("sender") {
        if sender.get("type").and_then(|kind| kind.as_str()) == Some("Bot") {
            return None;
        }
        if let Some(sender_login) = sender.get("login").and_then(|login| login.as_str()) {
            if sender_login != config.owner_id || sender_login.eq_ignore_ascii_case(bot_login) {
                return None;
            }
        }
    }
    let body = comment
        .get("body")
        .and_then(|body| body.as_str())
        .unwrap_or("");
    if body.contains('\u{0}') || body.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let (prompt, mentioned) = crate::mention::strip_at_mention(body, bot_login);
    if !mentioned || prompt.is_empty() || prompt.len() > MAX_PROMPT_BYTES {
        return None;
    }
    let repo = payload
        .get("repository")
        .and_then(|repository| repository.get("full_name"))
        .and_then(|name| name.as_str())?;
    if !valid_repo(repo) {
        return None;
    }
    let number = match event {
        "issue_comment" => payload
            .get("issue")
            .and_then(|issue| issue.get("number"))
            .and_then(|number| number.as_i64())?,
        "pull_request_review_comment" => payload
            .get("pull_request")
            .and_then(|pull| pull.get("number"))
            .and_then(|number| number.as_i64())?,
        _ => return None,
    };
    if number <= 0 {
        return None;
    }
    let id = format!("{repo}#{number}");
    let key = ConversationKey::new(Adapter::Github, Scope::Channel, &id).ok()?;
    let receipt = address::receipt(Adapter::Github, delivery)?;
    Some((key, prompt, receipt))
}

/// Maps one `issue_comment` or `pull_request_review_comment` payload to a
/// turn, or `None` when any gate drops it or the text is the approval
/// grammar.
pub fn event_turn(
    payload: &serde_json::Value,
    event: &str,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<ChannelTurn> {
    let (key, prompt, receipt) = event_parts(payload, event, delivery, config)?;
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
/// decision. GitHub has no button component; a mention comment carrying
/// `wisp-approve:<qid>` / `wisp-deny:<qid>` is the HITL path.
pub fn event_decision(
    payload: &serde_json::Value,
    event: &str,
    delivery: &str,
    config: &ReceiverConfig,
) -> Option<ChannelDecision> {
    let (key, prompt, receipt) = event_parts(payload, event, delivery, config)?;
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
