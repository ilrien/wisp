//! Gateway loop: reconnect close-code policy, backoff, heartbeat timer,
//! owner gate, and the typed seam.
//!
//! Two entries share one loop:
//!
//! - [`run_gateway_with`] is the edge contract the crate shipped with: raw
//!   string callbacks for a message and an interaction. It is kept
//!   unchanged because fixtures and hosts already depend on its shape.
//! - [`run_seam`] maps both events onto [`ChannelTurn`] and
//!   [`ChannelDecision`] and hands them to a [`SessionSink`], which is the
//!   adapter path `docs/design/channels-v0.md` describes.
//!
//! The loop itself is synchronous and runs on its own thread; `stop` exits
//! between frames. `open` is the injectable transport seam: fixtures feed
//! scripted frames, production opens a tungstenite stream.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use looplib::channel::{ChannelDecision, ChannelTurn, SessionSink};

use crate::address::{self, Adapter, ConversationKey, Scope};

pub const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
/// Close codes that no reconnect can fix: a portal error ends the loop.
pub const PORTAL_ERROR_CLOSE_CODES: [u16; 2] = [4013, 4014];
/// Close codes that end the process: a bad credential or a bad shard is
/// not something a retry loop can recover from.
pub const FATAL_EXIT_CODES: [u16; 2] = [4004, 4010];
/// The reconnect backoff after a close the loop can retry.
pub const RECONNECT_BACKOFF: Duration = Duration::from_secs(5);
/// The longest prompt a channel turn carries, in bytes.
pub const MAX_PROMPT_BYTES: usize = 8192;

pub type StrCallback = Arc<dyn Fn(&str) + Send + Sync>;
pub type OpenStreamFn = Arc<dyn Fn(&str) -> Result<Box<dyn Stream>, String> + Send + Sync>;
pub type FetchChannelTypeFn = Arc<dyn Fn(&str) -> Result<Option<i64>, String> + Send + Sync>;

pub struct GatewayOpts {
    pub token_env: String,
    pub owner_id_env: String,
    pub gateway_url: Option<String>,
    pub log: Option<StrCallback>,
    pub on_message: Option<StrCallback>,
    pub on_interaction: Option<StrCallback>,
    pub open: Option<OpenStreamFn>,
    pub fetch_channel_type: Option<FetchChannelTypeFn>,
}

impl core::fmt::Debug for GatewayOpts {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GatewayOpts").finish_non_exhaustive()
    }
}

/// The adapter seam's configuration: resolved values, not env names, for
/// everything but the token the loop reads.
pub struct SeamOpts {
    pub token_env: String,
    pub owner_id: String,
    pub bot_id: String,
    pub gateway_url: Option<String>,
    pub log: Option<StrCallback>,
    pub open: Option<OpenStreamFn>,
    pub fetch_channel_type: Option<FetchChannelTypeFn>,
    pub sink: Arc<dyn SessionSink>,
}

impl core::fmt::Debug for SeamOpts {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SeamOpts")
            .field("token_env", &self.token_env)
            .field("bot_id", &self.bot_id)
            .finish_non_exhaustive()
    }
}

pub trait Stream: Send {
    fn send_text(&mut self, text: &str) -> Result<(), String>;
    fn read_text(&mut self) -> Result<Option<String>, String>;
    fn close(&mut self);
    fn close_code(&self) -> Option<u16> {
        None
    }
}

/// Whether `content` addresses `bot_id`.
///
/// A bot mention is `<@id>` or `<@!id>`; the check is anchored on the
/// delimiters rather than a substring scan, so `<@1>` does not match a
/// mention of `<@10>` and an id inside a code block is still a mention
/// because Discord renders mentions anywhere.
fn mentions_bot(content: &str, mentions: &serde_json::Value, bot_id: &str) -> bool {
    if bot_id.is_empty() {
        return false;
    }
    if let Some(arr) = mentions.as_array() {
        if arr
            .iter()
            .any(|u| u.get("id").and_then(|x| x.as_str()) == Some(bot_id))
        {
            return true;
        }
    }
    let plain = format!("<@{bot_id}>");
    let nicknamed = format!("<@!{bot_id}>");
    contains_token(content, &plain) || contains_token(content, &nicknamed)
}

/// Whether `haystack` contains `token` where the token ends: the byte after
/// the match is not a digit, so `<@10>` does not answer a bot whose id is
/// `1`.
fn contains_token(haystack: &str, token: &str) -> bool {
    let mut from = 0;
    while let Some(index) = haystack[from..].find(token) {
        let end = from + index + token.len();
        let trailing_is_id = haystack[end..]
            .chars()
            .next()
            .is_some_and(|next| next.is_ascii_digit());
        if !trailing_is_id {
            return true;
        }
        from = end;
        if from >= haystack.len() {
            return false;
        }
    }
    false
}

/// Strips the bot's own mention from a prompt and trims the result.
fn strip_bot_mention(content: &str, bot_id: &str) -> String {
    if bot_id.is_empty() {
        return content.trim().to_string();
    }
    let stripped = content.replace(&format!("<@{bot_id}>"), " ");
    let stripped = stripped.replace(&format!("<@!{bot_id}>"), " ");
    stripped.trim().to_string()
}

/// What one `MESSAGE_CREATE` maps to, before the owner or bot gates.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageRoute {
    /// A direct message.
    Dm(ConversationKey),
    /// A thread the bot continues or was mentioned in.
    Thread(ConversationKey),
    /// A guild message that mentioned the bot.
    Mention(ConversationKey),
    /// Not a turn: the reason is for diagnostics only, never for sending.
    Ignored(IgnoreReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IgnoreReason {
    BotAuthor,
    EmptyContent,
    OversizedContent,
    NulByte,
    AmbientChannelMessage,
}

/// Classifies a message by its conversation, without the owner gate.
///
/// Kept separate from the owner check so the addressing table in
/// `docs/design/channels-v0.md` is testable row by row.
pub fn classify_message(
    d: &serde_json::Value,
    bot_id: &str,
    known_channel_type: Option<i64>,
    owns_thread: bool,
) -> MessageRoute {
    let channel_type = d
        .get("channel")
        .and_then(|c| c.get("type"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let thread_type = d
        .get("thread")
        .and_then(|t| t.get("type"))
        .and_then(|x| x.as_i64())
        .unwrap_or(0);
    let thread_id = d
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let known_thread = known_channel_type == Some(11) || known_channel_type == Some(12);
    let is_thread = thread_id.is_some()
        || channel_type == 11
        || channel_type == 12
        || thread_type == 11
        || thread_type == 12
        || known_thread;
    let is_dm = channel_type == 1 || known_channel_type == Some(1);
    let channel_id = d.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
    let content = d.get("content").and_then(|x| x.as_str()).unwrap_or("");
    let mentioned = mentions_bot(
        content,
        d.get("mentions").unwrap_or(&serde_json::Value::Null),
        bot_id,
    );
    let key = |scope: Scope| -> Option<ConversationKey> {
        ConversationKey::new(Adapter::Discord, scope, channel_id).ok()
    };
    if is_dm {
        return match key(Scope::Dm) {
            Some(key) => MessageRoute::Dm(key),
            None => MessageRoute::Ignored(IgnoreReason::AmbientChannelMessage),
        };
    }
    if is_thread {
        // A thread is addressed by its own id when the frame names one;
        // otherwise the channel id the frame carries is the thread.
        let thread_key = match thread_id.as_deref() {
            Some(id) => ConversationKey::new(Adapter::Discord, Scope::Thread, id).ok(),
            None => key(Scope::Thread),
        };
        let interested = owns_thread || mentioned;
        return match (thread_key, interested) {
            (Some(key), true) => MessageRoute::Thread(key),
            _ => MessageRoute::Ignored(IgnoreReason::AmbientChannelMessage),
        };
    }
    if mentioned {
        return match key(Scope::Channel) {
            Some(key) => MessageRoute::Mention(key),
            None => MessageRoute::Ignored(IgnoreReason::AmbientChannelMessage),
        };
    }
    MessageRoute::Ignored(IgnoreReason::AmbientChannelMessage)
}

/// The prompt a message carries, or the reason it carries none.
pub fn message_prompt(d: &serde_json::Value, bot_id: &str) -> Result<String, IgnoreReason> {
    if d.get("author")
        .and_then(|a| a.get("bot"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false)
    {
        return Err(IgnoreReason::BotAuthor);
    }
    let content = d.get("content").and_then(|x| x.as_str()).unwrap_or("");
    if content.contains('\u{0}') {
        return Err(IgnoreReason::NulByte);
    }
    if content.len() > MAX_PROMPT_BYTES {
        return Err(IgnoreReason::OversizedContent);
    }
    let prompt = strip_bot_mention(content, bot_id);
    if prompt.is_empty() {
        return Err(IgnoreReason::EmptyContent);
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(IgnoreReason::OversizedContent);
    }
    Ok(prompt)
}

/// Whether a message author is the owner.
pub fn author_is_owner(d: &serde_json::Value, owner_id: &str) -> bool {
    let author_id = d
        .get("author")
        .and_then(|a| a.get("id"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    !owner_id.is_empty() && author_id == owner_id
}

/// Maps a `MESSAGE_CREATE` to a turn, or `None` when any gate drops it.
///
/// The original string form: kept for the edge contract the crate shipped
/// with, and used by fixtures that assert the pre-typed behavior.
pub fn map_message_create(
    d: &serde_json::Value,
    owner_id: &str,
    bot_id: &str,
    known_channel_type: Option<i64>,
    owns_thread: bool,
) -> Option<String> {
    let turn = message_turn(d, owner_id, bot_id, known_channel_type, owns_thread)?;
    Some(format!("owner message in {}", turn.conversation))
}

/// Maps a `MESSAGE_CREATE` to a [`ChannelTurn`].
///
/// Order matters and is the trust order: the bot gate, then the prompt
/// bounds, then the owner gate, then the addressing table. An event that
/// fails any of them produces no turn and no diagnostic carrying content.
pub fn message_turn(
    d: &serde_json::Value,
    owner_id: &str,
    bot_id: &str,
    known_channel_type: Option<i64>,
    owns_thread: bool,
) -> Option<ChannelTurn> {
    let prompt = message_prompt(d, bot_id).ok()?;
    if !author_is_owner(d, owner_id) {
        return None;
    }
    let key = match classify_message(d, bot_id, known_channel_type, owns_thread) {
        MessageRoute::Dm(key) | MessageRoute::Thread(key) | MessageRoute::Mention(key) => key,
        MessageRoute::Ignored(_) => return None,
    };
    let message_id = d.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let receipt = address::receipt(Adapter::Discord, message_id)?;
    Some(ChannelTurn {
        conversation: key.key().to_string(),
        session_id: key.session_id().to_string(),
        receipt,
        prompt,
    })
}

/// The interaction types an approval can arrive on: component and
/// component-with-deferred-update.
pub const COMPONENT_TYPES: [i64; 2] = [2, 3];

/// Maps an `INTERACTION_CREATE` to a [`ChannelDecision`].
///
/// Only a component interaction carrying the approval grammar yields a
/// decision; a foreign `custom_id` is `None`, not a refusal, because the
/// adapter must not answer a question it does not understand. The decision
/// is addressed to the conversation the component was posted in, so a
/// button in a thread settles that thread's session.
pub fn interaction_decision(
    d: &serde_json::Value,
    owner_id: &str,
    known_channel_type: Option<i64>,
) -> Option<ChannelDecision> {
    let type_num = d.get("type").and_then(|x| x.as_i64()).unwrap_or(0);
    if !COMPONENT_TYPES.contains(&type_num) {
        return None;
    }
    if !interaction_owner(d, owner_id) {
        return None;
    }
    let data = d.get("data")?;
    let custom_id = data.get("custom_id").and_then(|x| x.as_str())?;
    let allow = address::decision_from_custom_id(custom_id)?;
    let qid = custom_id
        .strip_prefix(address::APPROVE_PREFIX)
        .or_else(|| custom_id.strip_prefix(address::DENY_PREFIX))?
        .to_string();
    let channel_id = d.get("channel_id").and_then(|x| x.as_str())?;
    let scope = if known_channel_type == Some(1) {
        Scope::Dm
    } else if known_channel_type == Some(11) || known_channel_type == Some(12) {
        Scope::Thread
    } else {
        Scope::Channel
    };
    let key = ConversationKey::new(Adapter::Discord, scope, channel_id).ok()?;
    let interaction_id = d.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let receipt = address::receipt(Adapter::Discord, interaction_id)?;
    Some(ChannelDecision {
        session_id: key.session_id().to_string(),
        qid,
        allow,
        answer: None,
        receipt,
    })
}

fn interaction_owner(d: &serde_json::Value, owner_id: &str) -> bool {
    let mut id = String::new();
    if let Some(user) = d.get("member").and_then(|m| m.get("user")) {
        if let Some(s) = user.get("id").and_then(|x| x.as_str()) {
            id = s.to_string();
        }
    }
    if id.is_empty() {
        if let Some(user) = d.get("user") {
            if let Some(s) = user.get("id").and_then(|x| x.as_str()) {
                id = s.to_string();
            }
        }
    }
    !id.is_empty() && !owner_id.is_empty() && id == owner_id
}

pub fn run_gateway(
    token_env: String,
    owner_id_env: String,
    stop: Arc<AtomicBool>,
) -> Result<(), String> {
    let opts = GatewayOpts {
        token_env,
        owner_id_env,
        gateway_url: None,
        log: None,
        on_message: None,
        on_interaction: None,
        fetch_channel_type: None,
        open: None,
    };
    run_gateway_with(opts, stop)
}

/// The typed adapter loop: frames go through the mapping table to a
/// [`SessionSink`]. Returns once the loop thread is started; the thread
/// ends on `stop`, a portal-error close, or a fatal close.
pub fn run_seam(opts: SeamOpts, stop: Arc<AtomicBool>) -> Result<(), String> {
    run_seam_with(opts, stop, RECONNECT_BACKOFF)
}

/// [`run_seam`] with an injectable reconnect backoff, so a fixture can
/// prove a reconnect without sleeping out the production delay.
pub fn run_seam_with(
    opts: SeamOpts,
    stop: Arc<AtomicBool>,
    backoff: Duration,
) -> Result<(), String> {
    let token = std::env::var(&opts.token_env).unwrap_or_default();
    if token.is_empty() {
        return Err(format!("{} unset", opts.token_env));
    }
    let url = opts
        .gateway_url
        .clone()
        .unwrap_or_else(|| DEFAULT_GATEWAY_URL.to_string());
    let open = opts.open.clone();
    let log = opts.log.clone();
    let sink = opts.sink.clone();
    let owner = opts.owner_id.clone();
    let bot = opts.bot_id.clone();
    let fetch = opts.fetch_channel_type.clone();
    std::thread::spawn(move || {
        let mut session = SessionState::default();
        loop {
            let behaviour = run_once(
                &token,
                &url,
                open.as_ref(),
                fetch.as_ref(),
                &mut session,
                &owner,
                &bot,
                sink.as_ref(),
                None,
                log.as_deref(),
                &stop,
            );
            match behaviour {
                LoopDecision::Stop => return,
                LoopDecision::Exit(status) => std::process::exit(status),
                LoopDecision::Reconnect => {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(backoff);
                }
            }
        }
    });
    Ok(())
}

pub fn run_gateway_with(opts: GatewayOpts, stop: Arc<AtomicBool>) -> Result<(), String> {
    let token = std::env::var(&opts.token_env).unwrap_or_default();
    if token.is_empty() {
        return Err(format!("{} unset", opts.token_env));
    }
    let owner = std::env::var(&opts.owner_id_env).unwrap_or_default();
    let url = opts
        .gateway_url
        .clone()
        .unwrap_or_else(|| DEFAULT_GATEWAY_URL.to_string());
    let open = opts.open.clone();
    let on_message = opts.on_message.clone();
    let on_interaction = opts.on_interaction.clone();
    let fetch = opts.fetch_channel_type.clone();
    let log = opts.log.clone();
    std::thread::spawn(move || {
        let mut session = SessionState::default();
        let edge = crate::EdgeSink {
            on_message: on_message.clone(),
            on_interaction: on_interaction.clone(),
            owner: owner.clone(),
        };
        loop {
            let behaviour = run_once(
                &token,
                &url,
                open.as_ref(),
                fetch.as_ref(),
                &mut session,
                &owner,
                // The raw edge has no bot id: a mention cannot be told from
                // text, and the string callback keeps its old reach.
                "",
                &edge,
                Some(&edge),
                log.as_deref(),
                &stop,
            );
            match behaviour {
                LoopDecision::Stop => return,
                LoopDecision::Exit(status) => std::process::exit(status),
                LoopDecision::Reconnect => {
                    if stop.load(Ordering::Relaxed) {
                        return;
                    }
                    std::thread::sleep(RECONNECT_BACKOFF);
                }
            }
        }
    });
    Ok(())
}

/// What the loop does after one connection ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LoopDecision {
    Stop,
    Reconnect,
    Exit(i32),
}

/// The resume state a reconnect carries: gateway session id and the last
/// sequence the loop saw.
#[derive(Debug, Default)]
struct SessionState {
    session: Option<String>,
    seq: Option<u64>,
    channel_types: std::collections::HashMap<String, i64>,
}

#[allow(clippy::too_many_arguments)]
fn run_once(
    token: &str,
    url: &str,
    open: Option<&OpenStreamFn>,
    fetch: Option<&FetchChannelTypeFn>,
    session: &mut SessionState,
    owner: &str,
    bot_id: &str,
    sink: &dyn SessionSink,
    edge: Option<&crate::EdgeSink>,
    log: Option<&(dyn Fn(&str) + Send + Sync)>,
    stop: &Arc<AtomicBool>,
) -> LoopDecision {
    let stream_result = match open {
        Some(f) => f(url),
        None => tungstenite_real(url),
    };
    let Ok(mut stream) = stream_result else {
        return LoopDecision::Reconnect;
    };
    let identify = match &session.session {
        Some(sid) => serde_json::json!({
            "op": 6,
            "d": {"token": token, "session_id": sid, "seq": session.seq}
        }),
        None => serde_json::json!({
            "op": 2,
            "d": {"token": token, "intents": 513, "properties": {"os":"linux","browser":"wisp","device":"wisp"}}
        }),
    };
    if stream.send_text(&identify.to_string()).is_err() {
        return LoopDecision::Reconnect;
    }
    let mut heartbeat_ms: u64 = 41_250;
    let mut last_heartbeat = std::time::Instant::now();
    loop {
        if stop.load(Ordering::Relaxed) {
            stream.close();
            return LoopDecision::Stop;
        }
        if last_heartbeat.elapsed() >= Duration::from_millis(heartbeat_ms) {
            let hb = serde_json::json!({"op":1,"d":session.seq});
            if stream.send_text(&hb.to_string()).is_err() {
                break;
            }
            last_heartbeat = std::time::Instant::now();
        }
        match stream.read_text() {
            Ok(Some(line)) => {
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                    continue;
                };
                if let Some(s) = v.get("s").and_then(|x| x.as_u64()) {
                    session.seq = Some(s);
                }
                let op = v.get("op").and_then(|x| x.as_u64()).unwrap_or(99);
                if op == 10 {
                    if let Some(ms) = v
                        .get("d")
                        .and_then(|d| d.get("heartbeat_interval"))
                        .and_then(|x| x.as_u64())
                    {
                        heartbeat_ms = ms;
                    }
                    last_heartbeat = std::time::Instant::now();
                } else if op == 0 {
                    if let Some(t) = v.get("t").and_then(|x| x.as_str()) {
                        match t {
                            "READY" => {
                                if let Some(d) = v.get("d") {
                                    session.session = d
                                        .get("session_id")
                                        .and_then(|x| x.as_str())
                                        .map(|s| s.to_string());
                                }
                            }
                            "RESUMED" => {
                                if let Some(l) = log {
                                    l("gateway resumed");
                                }
                            }
                            "MESSAGE_CREATE" => {
                                if let Some(d) = v.get("d") {
                                    let channel_id =
                                        d.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
                                    let known = resolve_channel_type(
                                        channel_id,
                                        &mut session.channel_types,
                                        fetch,
                                    );
                                    if let Some(edge) = edge {
                                        if let Some(out) =
                                            map_message_create(d, owner, bot_id, known, false)
                                        {
                                            if let Some(cb) = &edge.on_message {
                                                cb(&out);
                                            }
                                        }
                                    } else if let Some(turn) =
                                        message_turn(d, owner, bot_id, known, true)
                                    {
                                        if let Err(error) = sink.deliver(&turn) {
                                            if let Some(l) = log {
                                                l(&format!("turn dropped: {error}"));
                                            }
                                        }
                                    }
                                }
                            }
                            "INTERACTION_CREATE" => {
                                if let Some(d) = v.get("d") {
                                    if let Some(edge) = edge {
                                        if let Some(out) = map_interaction_create(d, owner) {
                                            if let Some(cb) = &edge.on_interaction {
                                                cb(&out);
                                            }
                                        }
                                    } else {
                                        let channel_id = d
                                            .get("channel_id")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("");
                                        let known = resolve_channel_type(
                                            channel_id,
                                            &mut session.channel_types,
                                            fetch,
                                        );
                                        if let Some(decision) =
                                            interaction_decision(d, owner, known)
                                        {
                                            if let Err(error) = sink.decide(&decision) {
                                                if let Some(l) = log {
                                                    l(&format!("decision dropped: {error}"));
                                                }
                                            }
                                        }
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    let close_code = stream.close_code();
    stream.close();
    if let Some(code) = close_code {
        if PORTAL_ERROR_CLOSE_CODES.contains(&code) {
            if let Some(l) = log {
                l(&format!("fatal portal close {code}"));
            }
            return LoopDecision::Stop;
        }
        if FATAL_EXIT_CODES.contains(&code) {
            if let Some(l) = log {
                l(&format!("fatal close {code} exiting"));
            }
            return LoopDecision::Exit(1);
        }
        if let Some(l) = log {
            l(&format!("gateway closed {code}; reconnecting"));
        }
    }
    LoopDecision::Reconnect
}

#[derive(Debug)]
struct TungsteniteStream {
    ws: tungstenite::WebSocket<tungstenite::stream::MaybeTlsStream<std::net::TcpStream>>,
    close_code: Option<u16>,
}

impl Stream for TungsteniteStream {
    fn send_text(&mut self, text: &str) -> Result<(), String> {
        self.ws
            .send(tungstenite::Message::Text(text.to_string().into()))
            .map_err(|e| e.to_string())
    }
    fn read_text(&mut self) -> Result<Option<String>, String> {
        match self.ws.read() {
            Ok(tungstenite::Message::Text(t)) => Ok(Some(t.to_string())),
            Ok(tungstenite::Message::Close(frame)) => {
                self.close_code = frame.map(|f| f.code.into());
                Ok(None)
            }
            Ok(_) => Ok(Some(String::new())),
            Err(e) => Err(e.to_string()),
        }
    }
    fn close(&mut self) {
        let _ = self.ws.close(None);
    }
    fn close_code(&self) -> Option<u16> {
        self.close_code
    }
}

fn tungstenite_real(url: &str) -> Result<Box<dyn Stream>, String> {
    let (ws, _) = tungstenite::connect(url).map_err(|e| e.to_string())?;
    Ok(Box::new(TungsteniteStream {
        ws,
        close_code: None,
    }))
}

/// The raw interaction edge: the ad-hoc JSON object the crate shipped with,
/// owner-gated, for types 2..=5.
pub fn map_interaction_create(d: &serde_json::Value, owner_id: &str) -> Option<String> {
    let type_num = d.get("type").and_then(|x| x.as_i64()).unwrap_or(0);
    if ![2, 3, 4, 5].contains(&type_num) {
        return None;
    }
    if !interaction_owner(d, owner_id) {
        return None;
    }
    let id_str = d.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let token_str = d.get("token").and_then(|x| x.as_str()).unwrap_or("");
    let channel_str = d.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
    if id_str.is_empty() || token_str.is_empty() || channel_str.is_empty() {
        return None;
    }
    let user_id = {
        let mut id = String::new();
        if let Some(u) = d.get("member").and_then(|m| m.get("user")) {
            if let Some(s) = u.get("id").and_then(|x| x.as_str()) {
                id = s.to_string();
            }
        }
        if id.is_empty() {
            if let Some(u) = d.get("user") {
                if let Some(s) = u.get("id").and_then(|x| x.as_str()) {
                    id = s.to_string();
                }
            }
        }
        id
    };
    let data = d.get("data").cloned().unwrap_or(serde_json::json!({}));
    let message_id = d
        .get("message")
        .and_then(|m| m.get("id"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let out = serde_json::json!({
        "id": id_str,
        "type": type_num,
        "token": token_str,
        "userId": user_id,
        "guildId": d.get("guild_id").and_then(|x| x.as_str()),
        "channelId": channel_str,
        "data": {
            "name": data.get("name").and_then(|x| x.as_str()),
            "custom_id": data.get("custom_id").and_then(|x| x.as_str()),
            "options": data.get("options"),
            "components": data.get("components"),
            "resolved": data.get("resolved"),
            "component_type": data.get("component_type").and_then(|x| x.as_i64()),
            "values": data.get("values"),
            "messageId": message_id,
        },
    });
    Some(out.to_string())
}

fn resolve_channel_type(
    channel_id: &str,
    cache: &mut std::collections::HashMap<String, i64>,
    fetch: Option<&FetchChannelTypeFn>,
) -> Option<i64> {
    if channel_id.is_empty() {
        return None;
    }
    if let Some(&cached) = cache.get(channel_id) {
        return if cached >= 0 { Some(cached) } else { None };
    }
    let resolved = match fetch {
        Some(f) => match f(channel_id) {
            Ok(t) => t,
            Err(_) => {
                cache.insert(channel_id.to_string(), -1);
                return None;
            }
        },
        None => None,
    };
    match resolved {
        Some(t) => {
            cache.insert(channel_id.to_string(), t);
            Some(t)
        }
        None => {
            cache.insert(channel_id.to_string(), -1);
            None
        }
    }
}
