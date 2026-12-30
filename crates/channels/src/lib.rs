//! channels: the messaging adapters behind one typed seam
//! (`docs/design/channels-v0.md`, `docs/design/channels-v1.md`,
//! `docs/design/channels-v2.md`, `docs/design/channels-v3.md`,
//! `docs/design/channels-v4.md`): a Discord gateway, a Slack webhook
//! receiver, Telegram and GitHub mention webhook receivers, the Linear and
//! Twilio SMS webhook receivers, the Microsoft Teams webhook receiver, the
//! generic Chat SDK webhook receiver, the iMessage (Linq) webhook
//! receiver, the Board webhook receiver, and the Recall.ai meeting webhook
//! receiver, all mapping platform events
//! to [`looplib::channel::ChannelTurn`] and
//! [`looplib::channel::ChannelDecision`] values a host [`SessionSink`]
//! consumes.
//!
//! Rules this crate keeps:
//!
//! - **One owner.** Every adapter drops an event from anyone but the
//!   configured owner variable, read once at start. An unset owner refuses
//!   to start rather than accepting everything the platform shows.
//! - **Secrets by env name.** Configuration carries variable names; no
//!   adapter reads, logs, or echoes a token value.
//! - **One address contract.** `address.rs` derives the conversation key,
//!   the session id, the receipt, and the approval `custom_id`; adapters
//!   decide *which* platform id to address and nothing else, so a third
//!   adapter inherits the contract by calling the same functions.
//! - **No session policy.** This crate holds no `corelib` dependency and
//!   allocates no session root. Delivery is the host's `SessionSink`.
pub mod address;
pub mod board;
pub mod chatsdk;
pub mod gateway;
pub mod github;
pub mod http;
pub mod imessage;
pub mod linear;
pub mod mention;
pub mod recall;
pub mod sign;
pub mod slack;
pub mod teams;
pub mod telegram;
pub mod twilio;
pub mod webhook;

use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use looplib::channel::{Channel, ChannelReply, DeliveryState, SessionSink};
use pluginapi::registry::Disposable;

/// The Discord gateway adapter as the host holds it.
pub struct DiscordChannel {
    pub token_env: String,
    pub owner_id_env: String,
    /// The adapter's own bot user id, read from this variable when set.
    /// Without it, a mention cannot be distinguished from plain text and
    /// guild messages are only addressed through DMs and own threads.
    pub bot_id_env: String,
    /// The host's session side. `start` refuses without one: an adapter
    /// has nowhere to deliver and should not run.
    pub sink: Option<Arc<dyn SessionSink>>,
    /// Where gateway frames come from. `None` uses the real gateway.
    pub open: Option<gateway::OpenStreamFn>,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<gateway::StrCallback>,
    /// The reply path: a `ChannelReply` goes out over Discord's REST API.
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The REST base, for fixtures and proxies. `None` means the adapter
    /// has no outbound endpoint configured and `deliver` refuses.
    pub api_base: Option<String>,
}

impl core::fmt::Debug for DiscordChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("DiscordChannel")
            .field("token_env", &self.token_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_id_env", &self.bot_id_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_open", &self.open.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .finish()
    }
}

impl DiscordChannel {
    /// The production shape for default variables.
    pub fn new() -> Self {
        Self {
            token_env: "WISP_DISCORD_TOKEN".to_string(),
            owner_id_env: "WISP_DISCORD_OWNER_ID".to_string(),
            bot_id_env: "WISP_DISCORD_BOT_ID".to_string(),
            sink: None,
            open: None,
            log: None,
            post: None,
            api_base: None,
        }
    }

    fn owner_id(&self) -> Result<String, String> {
        let owner = std::env::var(&self.owner_id_env).unwrap_or_default();
        if owner.is_empty() {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        }
        Ok(owner)
    }
}

impl Default for DiscordChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for DiscordChannel {
    fn describe(&self) -> String {
        "discord".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for DiscordChannel {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String> {
        let owner = self.owner_id()?;
        if std::env::var(&self.token_env)
            .unwrap_or_default()
            .is_empty()
        {
            return Err(format!("{} unset", self.token_env));
        }
        let bot_id = std::env::var(&self.bot_id_env).unwrap_or_default();
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let opts = gateway::SeamOpts {
            token_env: self.token_env.clone(),
            owner_id: owner,
            bot_id,
            gateway_url: None,
            log: self.log.clone(),
            open: self.open.clone(),
            fetch_channel_type: None,
            sink,
        };
        gateway::run_seam(opts, stop)
    }

    fn describe(&self) -> String {
        "discord gateway channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let token = std::env::var(&self.token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.token_env));
        }
        discord_send(post.as_ref(), api_base, &token, reply)
    }
}

/// Discord's REST origin, for a host that wants the default.
pub const DEFAULT_DISCORD_API: &str = "https://discord.com";

/// Posts one reply through Discord's message-create endpoint.
///
/// The route is `<channel id>` or `<channel id>:<message id>`; the second
/// form answers a message in a thread by naming it as the message
/// reference.
pub fn discord_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let (channel, message) = match reply.route.split_once(':') {
        Some((channel, message)) if !message.is_empty() => (channel, Some(message)),
        _ => (reply.route.as_str(), None),
    };
    if !address::is_qid(channel) {
        return Err(format!("route {:?} names no channel", reply.route));
    }
    let mut body = serde_json::json!({ "content": reply.text });
    if let Some(message) = message {
        body["message_reference"] = serde_json::json!({ "message_id": message });
    }
    let url = format!(
        "{}/api/v10/channels/{channel}/messages",
        api_base.trim_end_matches('/')
    );
    let headers = [http::Header::new("Authorization", format!("Bot {token}"))];
    let response = post.post_json(&url, &headers, &body.to_string())?;
    if !response.ok() {
        return Err(format!(
            "discord send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The Slack webhook adapter as the host holds it.
pub struct SlackChannel {
    pub signing_secret_env: String,
    pub bot_token_env: String,
    pub owner_id_env: String,
    pub bot_id_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The Web API base for outbound replies. `None` refuses `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<slack::LogFn>,
    /// Filled with the actual bound loopback port by `start`, so a host
    /// that asked for port `0` can print the port it got.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for SlackChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SlackChannel")
            .field("signing_secret_env", &self.signing_secret_env)
            .field("bot_token_env", &self.bot_token_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_id_env", &self.bot_id_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl SlackChannel {
    pub fn new() -> Self {
        Self {
            signing_secret_env: "WISP_SLACK_SIGNING_SECRET".to_string(),
            bot_token_env: "WISP_SLACK_BOT_TOKEN".to_string(),
            owner_id_env: "WISP_SLACK_OWNER_ID".to_string(),
            bot_id_env: "WISP_SLACK_BOT_ID".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for SlackChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for SlackChannel {
    fn describe(&self) -> String {
        "slack".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for SlackChannel {
    fn start(&mut self, stop: Arc<AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.signing_secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.signing_secret_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let bot_id = std::env::var(&self.bot_id_env).unwrap_or_default();
        let receiver = slack::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = slack::ReceiverConfig {
            owner_id: owner,
            bot_id,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "slack webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let token = std::env::var(&self.bot_token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.bot_token_env));
        }
        slack_send(post.as_ref(), api_base, &token, reply)
    }
}

/// Slack's Web API origin, for a host that wants the default.
pub const DEFAULT_SLACK_API: &str = "https://slack.com";

/// The raw edge as a sink: reproduces the string callbacks the crate
/// shipped with, so a host that predates the typed seam keeps its shape.
pub struct EdgeSink {
    pub on_message: Option<gateway::StrCallback>,
    pub on_interaction: Option<gateway::StrCallback>,
    pub owner: String,
}

impl core::fmt::Debug for EdgeSink {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("EdgeSink")
            .field("has_message", &self.on_message.is_some())
            .field("has_interaction", &self.on_interaction.is_some())
            .finish_non_exhaustive()
    }
}

impl SessionSink for EdgeSink {
    fn deliver(&self, turn: &looplib::channel::ChannelTurn) -> Result<DeliveryState, String> {
        if let Some(cb) = &self.on_message {
            cb(&format!("owner message in {}", turn.conversation));
        }
        Ok(DeliveryState::Started)
    }

    fn decide(&self, decision: &looplib::channel::ChannelDecision) -> Result<(), String> {
        if let Some(cb) = &self.on_interaction {
            let out = serde_json::json!({
                "id": decision.receipt,
                "userId": self.owner,
                "decision": if decision.allow { "approve" } else { "deny" },
                "qid": decision.qid,
                "sessionId": decision.session_id,
            });
            cb(&out.to_string());
        }
        Ok(())
    }
}

fn env_value(name: &str) -> Result<Option<String>, String> {
    match std::env::var(name) {
        Ok(value) if !value.is_empty() => Ok(Some(value)),
        Ok(_) | Err(std::env::VarError::NotPresent) => Ok(None),
        Err(error) => Err(format!("{name}: {error}")),
    }
}

/// Posts one reply through Slack's `chat.postMessage`.
///
/// A thread route (`<channel>:<thread_ts>`) sends `thread_ts`; a channel
/// route sends the channel alone. Slack's `{"ok":false}` answer is a
/// refusal even on a `200`, so both are checked.
pub fn slack_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let (channel, thread_ts) = match reply.route.split_once(':') {
        Some((channel, thread)) if !thread.is_empty() => (channel, Some(thread)),
        _ => (reply.route.as_str(), None),
    };
    if !address::is_qid(channel) {
        return Err(format!("route {:?} names no channel", reply.route));
    }
    let mut body = serde_json::json!({ "channel": channel, "text": reply.text });
    if let Some(thread) = thread_ts {
        body["thread_ts"] = serde_json::json!(thread);
    }
    let url = format!("{}/api/chat.postMessage", api_base.trim_end_matches('/'));
    let headers = [http::Header::new(
        "Authorization",
        format!("Bearer {token}"),
    )];
    let response = post.post_json(&url, &headers, &body.to_string())?;
    if !response.ok() {
        return Err(format!(
            "slack send refused with status {}",
            response.status
        ));
    }
    if !response.json_ok() {
        let reason = response
            .json_error()
            .unwrap_or_else(|| "no error".to_string());
        return Err(format!("slack send refused: {reason}"));
    }
    Ok(())
}

/// The Telegram webhook adapter as the host holds it.
pub struct TelegramChannel {
    pub secret_token_env: String,
    pub bot_token_env: String,
    pub owner_id_env: String,
    pub bot_username_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The Bot API base for outbound replies. `None` refuses `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<telegram::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for TelegramChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TelegramChannel")
            .field("secret_token_env", &self.secret_token_env)
            .field("bot_token_env", &self.bot_token_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_username_env", &self.bot_username_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl TelegramChannel {
    pub fn new() -> Self {
        Self {
            secret_token_env: "WISP_TELEGRAM_SECRET_TOKEN".to_string(),
            bot_token_env: "WISP_TELEGRAM_BOT_TOKEN".to_string(),
            owner_id_env: "WISP_TELEGRAM_OWNER_ID".to_string(),
            bot_username_env: "WISP_TELEGRAM_BOT_USERNAME".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for TelegramChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for TelegramChannel {
    fn describe(&self) -> String {
        "telegram".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for TelegramChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.secret_token_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unverified requests",
                self.secret_token_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let bot_username = std::env::var(&self.bot_username_env).unwrap_or_default();
        let receiver = telegram::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = telegram::ReceiverConfig {
            owner_id: owner,
            bot_username,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "telegram webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let token = std::env::var(&self.bot_token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.bot_token_env));
        }
        telegram_send(post.as_ref(), api_base, &token, reply)
    }
}

/// Telegram's Bot API origin, for a host that wants the default.
pub const DEFAULT_TELEGRAM_API: &str = "https://api.telegram.org";

/// The Bot API's text bound: 4096 UTF-16 code units. Longer replies are
/// clipped on a character boundary and marked with the host's marker.
const TELEGRAM_TEXT_UNITS: usize = 4096;

fn bound_telegram_text(text: &str) -> String {
    if text.encode_utf16().count() <= TELEGRAM_TEXT_UNITS {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let marker_units = marker.encode_utf16().count();
    let limit = TELEGRAM_TEXT_UNITS.saturating_sub(marker_units);
    let mut out = String::new();
    let mut units = 0;
    for character in text.chars() {
        let width = character.len_utf16();
        if units + width > limit {
            break;
        }
        out.push(character);
        units += width;
    }
    out.push_str(marker);
    out
}

fn redact_token(error: &str, token: &str) -> String {
    if token.is_empty() {
        return error.to_string();
    }
    error.replace(token, "[redacted]")
}

/// Posts one reply through Telegram's `sendMessage`.
///
/// The route is `<chat id>` or `<chat id>:<message_thread_id>`; the
/// second form adds the forum topic's `message_thread_id`. The bot token
/// is part of the Bot API URL path and is scrubbed from any transport
/// error string returned here.
pub fn telegram_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let (chat, thread) = match reply.route.split_once(':') {
        Some((chat, thread)) if !thread.is_empty() => (chat, Some(thread)),
        _ => (reply.route.as_str(), None),
    };
    if !address::is_qid(chat) {
        return Err(format!("route {:?} names no chat", reply.route));
    }
    let mut body = serde_json::json!({
        "chat_id": chat,
        "text": bound_telegram_text(&reply.text),
    });
    if let Some(thread) = thread {
        let id = thread
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| format!("route {:?} names no Telegram thread id", reply.route))?;
        body["message_thread_id"] = serde_json::json!(id);
    }
    let url = format!("{}/bot{token}/sendMessage", api_base.trim_end_matches('/'));
    let response = post
        .post_json(&url, &[], &body.to_string())
        .map_err(|error| format!("telegram send failed: {}", redact_token(&error, token)))?;
    if !response.ok() {
        return Err(format!(
            "telegram send refused with status {}",
            response.status
        ));
    }
    let parsed = serde_json::from_str::<serde_json::Value>(&response.body).ok();
    if parsed
        .as_ref()
        .and_then(|value| value.get("ok"))
        .and_then(|ok| ok.as_bool())
        == Some(false)
    {
        let reason = parsed
            .as_ref()
            .and_then(|value| value.get("description"))
            .and_then(|description| description.as_str())
            .unwrap_or("no description");
        return Err(format!("telegram send refused: {reason}"));
    }
    Ok(())
}

/// The GitHub mention webhook adapter as the host holds it.
pub struct GithubChannel {
    pub webhook_secret_env: String,
    pub bot_token_env: String,
    pub owner_id_env: String,
    pub bot_login_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The GitHub API base for outbound replies. `None` refuses `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<github::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for GithubChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("GithubChannel")
            .field("webhook_secret_env", &self.webhook_secret_env)
            .field("bot_token_env", &self.bot_token_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_login_env", &self.bot_login_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl GithubChannel {
    pub fn new() -> Self {
        Self {
            webhook_secret_env: "WISP_GITHUB_WEBHOOK_SECRET".to_string(),
            bot_token_env: "WISP_GITHUB_TOKEN".to_string(),
            owner_id_env: "WISP_GITHUB_OWNER_ID".to_string(),
            bot_login_env: "WISP_GITHUB_BOT_LOGIN".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for GithubChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for GithubChannel {
    fn describe(&self) -> String {
        "github".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for GithubChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.webhook_secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.webhook_secret_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let bot_login = std::env::var(&self.bot_login_env).unwrap_or_default();
        let receiver = github::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = github::ReceiverConfig {
            owner_id: owner,
            bot_login,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "github webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let token = std::env::var(&self.bot_token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.bot_token_env));
        }
        github_send(post.as_ref(), api_base, &token, reply)
    }
}

/// GitHub's REST API origin, for a host that wants the default.
pub const DEFAULT_GITHUB_API: &str = "https://api.github.com";

/// Posts one reply as an issue comment on the repository issue or pull
/// request the route names (`<owner>/<repo>#<number>`).
pub fn github_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let (owner, repo, issue) = github::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no issue", reply.route))?;
    let body = serde_json::json!({ "body": reply.text });
    let url = format!(
        "{}/repos/{owner}/{repo}/issues/{issue}/comments",
        api_base.trim_end_matches('/')
    );
    let headers = [
        http::Header::new("Authorization", format!("Bearer {token}")),
        http::Header::new("Accept", "application/vnd.github+json"),
        http::Header::new("X-GitHub-Api-Version", "2026-03-10"),
        http::Header::new("User-Agent", "wisp-channels"),
    ];
    let response = post.post_json(&url, &headers, &body.to_string())?;
    if !response.ok() {
        return Err(format!(
            "github send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The Linear webhook adapter as the host holds it.
pub struct LinearChannel {
    pub webhook_secret_env: String,
    pub api_key_env: String,
    pub owner_id_env: String,
    pub bot_username_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The Linear API base for outbound GraphQL comments. `None` refuses
    /// `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<linear::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for LinearChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("LinearChannel")
            .field("webhook_secret_env", &self.webhook_secret_env)
            .field("api_key_env", &self.api_key_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_username_env", &self.bot_username_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl LinearChannel {
    pub fn new() -> Self {
        Self {
            webhook_secret_env: "WISP_LINEAR_WEBHOOK_SECRET".to_string(),
            api_key_env: "WISP_LINEAR_API_KEY".to_string(),
            owner_id_env: "WISP_LINEAR_OWNER_ID".to_string(),
            bot_username_env: "WISP_LINEAR_BOT_USERNAME".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for LinearChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for LinearChannel {
    fn describe(&self) -> String {
        "linear".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for LinearChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.webhook_secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.webhook_secret_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let bot_username = std::env::var(&self.bot_username_env).unwrap_or_default();
        let receiver = linear::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = linear::ReceiverConfig {
            owner_id: owner,
            bot_username,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "linear webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let api_key = std::env::var(&self.api_key_env).unwrap_or_default();
        if api_key.is_empty() {
            return Err(format!("{} unset", self.api_key_env));
        }
        linear_send(post.as_ref(), api_base, &api_key, reply)
    }
}

/// Linear's API origin, for a host that wants the default.
pub const DEFAULT_LINEAR_API: &str = "https://api.linear.app";

/// Posts one reply as a top-level issue comment through Linear's GraphQL
/// `commentCreate` mutation. The route is `<TEAM>/<issue-uuid>`.
pub fn linear_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    api_key: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let issue = linear::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Linear issue", reply.route))?;
    let body = serde_json::json!({
        "query": "mutation CommentCreate($input: CommentCreateInput!) { commentCreate(input: $input) { success comment { id } } }",
        "variables": { "input": { "issueId": issue, "body": reply.text } }
    });
    let url = format!("{}/graphql", api_base.trim_end_matches('/'));
    let headers = [http::Header::new("Authorization", api_key)];
    let response = post
        .post_json(&url, &headers, &body.to_string())
        .map_err(|error| format!("linear send failed: {}", redact_token(&error, api_key)))?;
    if !response.ok() {
        return Err(format!(
            "linear send refused with status {}",
            response.status
        ));
    }
    if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(&response.body) {
        if parsed
            .get("errors")
            .and_then(|errors| errors.as_array())
            .is_some_and(|errors| !errors.is_empty())
        {
            return Err("linear send refused: GraphQL errors".to_string());
        }
        if parsed
            .pointer("/data/commentCreate/success")
            .and_then(|success| success.as_bool())
            == Some(false)
        {
            return Err("linear send refused: commentCreate returned success=false".to_string());
        }
    }
    Ok(())
}

/// The Twilio SMS webhook adapter as the host holds it.
pub struct TwilioChannel {
    pub auth_token_env: String,
    pub account_sid_env: String,
    pub owner_phone_env: String,
    pub webhook_url_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The Messages API base for outbound replies. `None` refuses `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<twilio::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for TwilioChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TwilioChannel")
            .field("auth_token_env", &self.auth_token_env)
            .field("account_sid_env", &self.account_sid_env)
            .field("owner_phone_env", &self.owner_phone_env)
            .field("webhook_url_env", &self.webhook_url_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl TwilioChannel {
    pub fn new() -> Self {
        Self {
            auth_token_env: "WISP_TWILIO_AUTH_TOKEN".to_string(),
            account_sid_env: "WISP_TWILIO_ACCOUNT_SID".to_string(),
            owner_phone_env: "WISP_TWILIO_OWNER_PHONE".to_string(),
            webhook_url_env: "WISP_TWILIO_WEBHOOK_URL".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for TwilioChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for TwilioChannel {
    fn describe(&self) -> String {
        "twilio".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for TwilioChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(auth_token) = env_value(&self.auth_token_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unverified requests",
                self.auth_token_env
            ));
        };
        let Some(owner_phone) = env_value(&self.owner_phone_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_phone_env
            ));
        };
        let Some(account_sid) = env_value(&self.account_sid_env)? else {
            return Err(format!(
                "{} unset: the outbound Messages API has no account",
                self.account_sid_env
            ));
        };
        let Some(webhook_url) = env_value(&self.webhook_url_env)? else {
            return Err(format!(
                "{} unset: the signature base has no configured webhook URL",
                self.webhook_url_env
            ));
        };
        if !twilio::is_e164(&owner_phone) {
            return Err(format!(
                "{} is not an E.164 phone number",
                self.owner_phone_env
            ));
        }
        if !twilio::is_account_sid(&account_sid) {
            return Err(format!(
                "{} is not a Twilio account SID",
                self.account_sid_env
            ));
        }
        if !twilio::is_webhook_url(&webhook_url) {
            return Err(format!(
                "{} is not an absolute http:// or https:// URL",
                self.webhook_url_env
            ));
        }
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let receiver = twilio::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = twilio::ReceiverConfig {
            owner_phone,
            auth_token,
            webhook_url,
            sink,
            log: self.log.clone(),
            replay: twilio::ReplayCache::default(),
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "twilio sms webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let auth_token = std::env::var(&self.auth_token_env).unwrap_or_default();
        if auth_token.is_empty() {
            return Err(format!("{} unset", self.auth_token_env));
        }
        let account_sid = std::env::var(&self.account_sid_env).unwrap_or_default();
        if account_sid.is_empty() {
            return Err(format!("{} unset", self.account_sid_env));
        }
        twilio_send(post.as_ref(), api_base, &account_sid, &auth_token, reply)
    }
}

/// Twilio's REST API origin, for a host that wants the default.
pub const DEFAULT_TWILIO_API: &str = "https://api.twilio.com";

/// The Messages API's documented body cap: 1600 characters. Longer replies
/// are clipped on a character boundary and marked with the host's marker.
const TWILIO_TEXT_CHARS: usize = 1600;

fn bound_twilio_text(text: &str) -> String {
    if text.chars().count() <= TWILIO_TEXT_CHARS {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = TWILIO_TEXT_CHARS.saturating_sub(marker.chars().count());
    let mut out: String = text.chars().take(limit).collect();
    out.push_str(marker);
    out
}

/// Posts one reply through Twilio's Messages API as a form-encoded request.
///
/// The route is `<from>.<to>`: `<from>` is the owner's phone (the outbound
/// `To`) and `<to>` is the Twilio number that received the SMS (the
/// outbound `From`). The auth token and account SID are scrubbed from any
/// transport error string returned here.
pub fn twilio_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    account_sid: &str,
    auth_token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let (owner_phone, twilio_number) = twilio::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Twilio conversation", reply.route))?;
    if !twilio::is_account_sid(account_sid) {
        return Err("twilio account sid is not an AC sid".to_string());
    }
    let text = bound_twilio_text(&reply.text);
    let body = http::form_encode_pairs(&[
        ("To", owner_phone.as_str()),
        ("From", twilio_number.as_str()),
        ("Body", text.as_str()),
    ]);
    let credential = format!("{account_sid}:{auth_token}");
    let headers = [http::Header::new(
        "Authorization",
        format!("Basic {}", sign::base64_encode(credential.as_bytes())),
    )];
    let url = format!(
        "{}/2010-04-01/Accounts/{account_sid}/Messages.json",
        api_base.trim_end_matches('/')
    );
    let response = post.post_form(&url, &headers, &body).map_err(|error| {
        let scrubbed = redact_token(&error, auth_token);
        format!(
            "twilio send failed: {}",
            redact_token(&scrubbed, account_sid)
        )
    })?;
    if !response.ok() {
        return Err(format!(
            "twilio send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The Microsoft Teams webhook adapter as the host holds it.
pub struct TeamsChannel {
    pub secret_env: String,
    pub token_env: String,
    pub owner_id_env: String,
    pub bot_name_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The Bot Framework connector base for outbound activities. `None`
    /// refuses `deliver`.
    pub api_base: Option<String>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<teams::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for TeamsChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("TeamsChannel")
            .field("secret_env", &self.secret_env)
            .field("token_env", &self.token_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("bot_name_env", &self.bot_name_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("api_base", &self.api_base)
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl TeamsChannel {
    pub fn new() -> Self {
        Self {
            secret_env: "WISP_TEAMS_SECRET".to_string(),
            token_env: "WISP_TEAMS_TOKEN".to_string(),
            owner_id_env: "WISP_TEAMS_OWNER_ID".to_string(),
            bot_name_env: "WISP_TEAMS_BOT_NAME".to_string(),
            sink: None,
            post: None,
            api_base: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for TeamsChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for TeamsChannel {
    fn describe(&self) -> String {
        "teams".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for TeamsChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.secret_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let bot_name = std::env::var(&self.bot_name_env).unwrap_or_default();
        let receiver = teams::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = teams::ReceiverConfig {
            owner_id: owner,
            bot_name,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "teams webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let Some(api_base) = self.api_base.as_deref() else {
            return Err("no outbound endpoint configured".to_string());
        };
        let token = std::env::var(&self.token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.token_env));
        }
        teams_send(post.as_ref(), api_base, &token, reply)
    }
}

/// The Bot Framework connector origin, for a host that wants the default.
pub const DEFAULT_TEAMS_API: &str = "https://smba.trafficmanager.net/teams";

/// The reply text bound, in bytes. Longer replies are clipped on a
/// character boundary and marked with the host's marker.
const TEAMS_TEXT_BYTES: usize = 8192;

fn bound_teams_text(text: &str) -> String {
    if text.len() <= TEAMS_TEXT_BYTES {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = TEAMS_TEXT_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

/// Posts one reply as a Bot Framework connector message activity.
///
/// The route is the Teams conversation id; the token is the connector
/// bearer token and is scrubbed from any transport error string returned
/// here.
pub fn teams_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let conversation = teams::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Teams conversation", reply.route))?;
    let body = serde_json::json!({
        "type": "message",
        "text": bound_teams_text(&reply.text),
    });
    let url = format!(
        "{}/v3/conversations/{conversation}/activities",
        api_base.trim_end_matches('/')
    );
    let headers = [http::Header::new(
        "Authorization",
        format!("Bearer {token}"),
    )];
    let response = post
        .post_json(&url, &headers, &body.to_string())
        .map_err(|error| format!("teams send failed: {}", redact_token(&error, token)))?;
    if !response.ok() {
        return Err(format!(
            "teams send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The generic Chat SDK webhook adapter as the host holds it.
pub struct ChatSdkChannel {
    pub secret_env: String,
    pub owner_id_env: String,
    pub reply_url_env: String,
    pub reply_token_env: String,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<chatsdk::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for ChatSdkChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ChatSdkChannel")
            .field("secret_env", &self.secret_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("reply_url_env", &self.reply_url_env)
            .field("reply_token_env", &self.reply_token_env)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl ChatSdkChannel {
    pub fn new() -> Self {
        Self {
            secret_env: "WISP_CHATSDK_SECRET".to_string(),
            owner_id_env: "WISP_CHATSDK_OWNER_ID".to_string(),
            reply_url_env: "WISP_CHATSDK_REPLY_URL".to_string(),
            reply_token_env: "WISP_CHATSDK_REPLY_TOKEN".to_string(),
            sink: None,
            post: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }
}

impl Default for ChatSdkChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for ChatSdkChannel {
    fn describe(&self) -> String {
        "chatsdk".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for ChatSdkChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.secret_env
            ));
        };
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        let Some(reply_url) = env_value(&self.reply_url_env)? else {
            return Err(format!(
                "{} unset: outbound replies have no endpoint",
                self.reply_url_env
            ));
        };
        if !chatsdk::is_reply_url(&reply_url) {
            return Err(format!(
                "{} is not an absolute http:// or https:// URL",
                self.reply_url_env
            ));
        }
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let receiver = chatsdk::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = chatsdk::ReceiverConfig {
            owner_id: owner,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "chatsdk webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let reply_url = std::env::var(&self.reply_url_env).unwrap_or_default();
        if reply_url.is_empty() {
            return Err(format!("{} unset", self.reply_url_env));
        }
        let token = std::env::var(&self.reply_token_env).ok();
        chatsdk_send(post.as_ref(), &reply_url, token.as_deref(), reply)
    }
}

/// The reply text bound, in bytes. Longer replies are clipped on a
/// character boundary and marked with the host's marker.
const CHATSDK_TEXT_BYTES: usize = 8192;

fn bound_chatsdk_text(text: &str) -> String {
    if text.len() <= CHATSDK_TEXT_BYTES {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = CHATSDK_TEXT_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

/// Posts one reply to the configured Chat SDK reply URL.
///
/// The body is `{"conversation":"<route>","text":"<bounded text>"}`; an
/// optional bearer token goes in `Authorization` and is scrubbed from any
/// transport error string returned here.
pub fn chatsdk_send(
    post: &dyn http::HttpTransport,
    reply_url: &str,
    token: Option<&str>,
    reply: &ChannelReply,
) -> Result<(), String> {
    let conversation = chatsdk::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Chat SDK conversation", reply.route))?;
    let token = token.filter(|value| !value.is_empty());
    let mut headers = Vec::new();
    if let Some(token) = token {
        headers.push(http::Header::new(
            "Authorization",
            format!("Bearer {token}"),
        ));
    }
    let body = serde_json::json!({
        "conversation": conversation,
        "text": bound_chatsdk_text(&reply.text),
    });
    let response = post
        .post_json(reply_url, &headers, &body.to_string())
        .map_err(|error| {
            let scrubbed = match token {
                Some(token) => redact_token(&error, token),
                None => error,
            };
            format!("chatsdk send failed: {scrubbed}")
        })?;
    if !response.ok() {
        return Err(format!(
            "chatsdk send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The iMessage (Linq) webhook adapter as the host holds it.
pub struct ImessageChannel {
    pub webhook_secret_env: String,
    pub owner_handle_env: String,
    pub api_key_env: String,
    pub api_base_env: String,
    /// An explicit API origin override (the host's `--api-base`); `None`
    /// reads the env variable and falls back to the documented default.
    pub api_base: Option<String>,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<imessage::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for ImessageChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("ImessageChannel")
            .field("webhook_secret_env", &self.webhook_secret_env)
            .field("owner_handle_env", &self.owner_handle_env)
            .field("api_key_env", &self.api_key_env)
            .field("api_base_env", &self.api_base_env)
            .field("api_base", &self.api_base)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl ImessageChannel {
    pub fn new() -> Self {
        Self {
            webhook_secret_env: "WISP_IMESSAGE_WEBHOOK_SECRET".to_string(),
            owner_handle_env: "WISP_IMESSAGE_OWNER_HANDLE".to_string(),
            api_key_env: "WISP_IMESSAGE_API_KEY".to_string(),
            api_base_env: "WISP_IMESSAGE_API_BASE".to_string(),
            api_base: None,
            sink: None,
            post: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }

    fn resolve_api_base(&self) -> Result<String, String> {
        let (base, name) = match &self.api_base {
            Some(base) => (base.clone(), "api base".to_string()),
            None => match env_value(&self.api_base_env)? {
                Some(base) => (base, self.api_base_env.clone()),
                None => (DEFAULT_IMESSAGE_API.to_string(), String::new()),
            },
        };
        if !imessage::is_api_base(&base) {
            return Err(format!("{name} is not an absolute http:// or https:// URL"));
        }
        Ok(base)
    }
}

impl Default for ImessageChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for ImessageChannel {
    fn describe(&self) -> String {
        "imessage".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for ImessageChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.webhook_secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.webhook_secret_env
            ));
        };
        if sign::imessage_key(&secret).is_none() {
            return Err(format!(
                "{} is not a Standard Webhooks whsec_ Base64 secret",
                self.webhook_secret_env
            ));
        }
        let Some(owner) = env_value(&self.owner_handle_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_handle_env
            ));
        };
        if env_value(&self.api_key_env)?.is_none() {
            return Err(format!(
                "{} unset: outbound Messages API has no token",
                self.api_key_env
            ));
        }
        self.resolve_api_base()?;
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let receiver = imessage::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = imessage::ReceiverConfig {
            owner_handle: owner,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "imessage webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let base = self.resolve_api_base()?;
        let token = std::env::var(&self.api_key_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.api_key_env));
        }
        imessage_send(post.as_ref(), &base, &token, reply)
    }
}

/// The documented Linq API origin, for a host that wants the default.
pub const DEFAULT_IMESSAGE_API: &str = "https://api.linqapp.com/api/partner";

/// The reply text bound, in bytes. Longer replies are clipped on a
/// character boundary and marked with the host's marker.
const IMESSAGE_TEXT_BYTES: usize = 8192;

fn bound_imessage_text(text: &str) -> String {
    if text.len() <= IMESSAGE_TEXT_BYTES {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = IMESSAGE_TEXT_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

/// Posts one reply to the provider's send-to-existing-chat endpoint.
///
/// The body is `{"message":{"parts":[{"type":"text","value":"..."}]}}`;
/// the API token goes in `Authorization` and is scrubbed from any
/// transport error string returned here.
pub fn imessage_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let chat_id = imessage::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no iMessage chat", reply.route))?;
    let body = serde_json::json!({
        "message": {
            "parts": [
                { "type": "text", "value": bound_imessage_text(&reply.text) }
            ]
        }
    });
    let url = format!(
        "{}/v3/chats/{chat_id}/messages",
        api_base.trim_end_matches('/')
    );
    let headers = [http::Header::new(
        "Authorization",
        format!("Bearer {token}"),
    )];
    let response = post
        .post_json(&url, &headers, &body.to_string())
        .map_err(|error| format!("imessage send failed: {}", redact_token(&error, token)))?;
    if !response.ok() {
        return Err(format!(
            "imessage send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The Board (Vercel Board-shaped) webhook adapter as the host holds it.
pub struct BoardChannel {
    pub secret_env: String,
    pub owner_id_env: String,
    pub token_env: String,
    pub api_base_env: String,
    /// An explicit API base override (the host's `--api-base`); `None`
    /// reads the env variable and falls back to the documented default.
    pub api_base: Option<String>,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<board::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for BoardChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("BoardChannel")
            .field("secret_env", &self.secret_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("token_env", &self.token_env)
            .field("api_base_env", &self.api_base_env)
            .field("api_base", &self.api_base)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl BoardChannel {
    pub fn new() -> Self {
        Self {
            secret_env: "WISP_BOARD_SECRET".to_string(),
            owner_id_env: "WISP_BOARD_OWNER_ID".to_string(),
            token_env: "WISP_BOARD_TOKEN".to_string(),
            api_base_env: "WISP_BOARD_API_BASE".to_string(),
            api_base: None,
            sink: None,
            post: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }

    fn resolve_api_base(&self) -> Result<String, String> {
        let (base, name) = match &self.api_base {
            Some(base) => (base.clone(), "api base".to_string()),
            None => match env_value(&self.api_base_env)? {
                Some(base) => (base, self.api_base_env.clone()),
                None => (DEFAULT_BOARD_API.to_string(), String::new()),
            },
        };
        if !board::is_api_base(&base) {
            return Err(format!("{name} is not an absolute http:// or https:// URL"));
        }
        Ok(base)
    }
}

impl Default for BoardChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for BoardChannel {
    fn describe(&self) -> String {
        "board".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for BoardChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.secret_env
            ));
        };
        if secret.is_empty() {
            return Err(format!(
                "{} is empty: the receiver refuses unsigned requests",
                self.secret_env
            ));
        }
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        if env_value(&self.token_env)?.is_none() {
            return Err(format!(
                "{} unset: outbound Messages API has no token",
                self.token_env
            ));
        }
        self.resolve_api_base()?;
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let receiver = board::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = board::ReceiverConfig {
            owner_id: owner,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "board webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let base = self.resolve_api_base()?;
        let token = std::env::var(&self.token_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.token_env));
        }
        board_send(post.as_ref(), &base, &token, reply)
    }
}

/// The documented Vercel Board API audience, for a host that wants the default.
pub const DEFAULT_BOARD_API: &str = "https://api.vercel.com/v1/messageboard";

/// The reply text bound, in bytes. Longer replies are clipped on a
/// character boundary and marked with the host's marker.
const BOARD_TEXT_BYTES: usize = 8192;

fn bound_board_text(text: &str) -> String {
    if text.len() <= BOARD_TEXT_BYTES {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = BOARD_TEXT_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

/// Posts one reply to the board's documented `POST /messages` route.
///
/// The body is `{"re":"<thread root id>","text":"..."}`; the board token
/// goes in `Authorization` and is scrubbed from any transport error string
/// returned here.
pub fn board_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let root = board::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Board thread", reply.route))?;
    let body = serde_json::json!({
        "re": root,
        "text": bound_board_text(&reply.text),
    });
    let url = format!("{}/messages", api_base.trim_end_matches('/'));
    let headers = [http::Header::new(
        "Authorization",
        format!("Bearer {token}"),
    )];
    let response = post
        .post_json(&url, &headers, &body.to_string())
        .map_err(|error| format!("board send failed: {}", redact_token(&error, token)))?;
    if !response.ok() {
        return Err(format!(
            "board send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// The Recall.ai meeting webhook adapter as the host holds it.
pub struct RecallChannel {
    pub verification_secret_env: String,
    pub owner_id_env: String,
    pub api_key_env: String,
    pub api_base_env: String,
    /// An explicit API base override (the host's `--api-base`); `None`
    /// reads the env variable and falls back to the documented default.
    pub api_base: Option<String>,
    pub sink: Option<Arc<dyn SessionSink>>,
    pub post: Option<Arc<dyn http::HttpTransport>>,
    /// The loopback port the receiver binds; `0` is ephemeral.
    pub port: u16,
    /// Optional log seam the host wires to its own diagnostics.
    pub log: Option<recall::LogFn>,
    /// Filled with the actual bound loopback port by `start`.
    pub bound_port: Option<Arc<std::sync::atomic::AtomicU16>>,
}

impl core::fmt::Debug for RecallChannel {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("RecallChannel")
            .field("verification_secret_env", &self.verification_secret_env)
            .field("owner_id_env", &self.owner_id_env)
            .field("api_key_env", &self.api_key_env)
            .field("api_base_env", &self.api_base_env)
            .field("api_base", &self.api_base)
            .field("has_sink", &self.sink.is_some())
            .field("has_post", &self.post.is_some())
            .field("port", &self.port)
            .field("has_log", &self.log.is_some())
            .field("has_bound_port", &self.bound_port.is_some())
            .finish()
    }
}

impl RecallChannel {
    pub fn new() -> Self {
        Self {
            verification_secret_env: "WISP_RECALL_VERIFICATION_SECRET".to_string(),
            owner_id_env: "WISP_RECALL_OWNER_ID".to_string(),
            api_key_env: "WISP_RECALL_API_KEY".to_string(),
            api_base_env: "WISP_RECALL_API_BASE".to_string(),
            api_base: None,
            sink: None,
            post: None,
            port: 0,
            log: None,
            bound_port: None,
        }
    }

    fn resolve_api_base(&self) -> Result<String, String> {
        let (base, name) = match &self.api_base {
            Some(base) => (base.clone(), "api base".to_string()),
            None => match env_value(&self.api_base_env)? {
                Some(base) => (base, self.api_base_env.clone()),
                None => (DEFAULT_RECALL_API.to_string(), String::new()),
            },
        };
        if !recall::is_api_base(&base) {
            return Err(format!("{name} is not an absolute http:// or https:// URL"));
        }
        Ok(base)
    }
}

impl Default for RecallChannel {
    fn default() -> Self {
        Self::new()
    }
}

impl Disposable for RecallChannel {
    fn describe(&self) -> String {
        "recall".to_string()
    }
    fn dispose(self: Box<Self>) -> Result<(), String> {
        Ok(())
    }
}

impl Channel for RecallChannel {
    fn start(&mut self, stop: Arc<std::sync::atomic::AtomicBool>) -> Result<(), String> {
        let Some(secret) = env_value(&self.verification_secret_env)? else {
            return Err(format!(
                "{} unset: the receiver refuses unsigned requests",
                self.verification_secret_env
            ));
        };
        if crate::sign::recall_signature(&secret, "probe", "0", b"{}").is_none() {
            return Err(format!(
                "{} is not a usable whsec_ Base64 verification secret",
                self.verification_secret_env
            ));
        }
        let Some(owner) = env_value(&self.owner_id_env)? else {
            return Err(format!(
                "{} unset: the owner gate has nothing to compare",
                self.owner_id_env
            ));
        };
        if env_value(&self.api_key_env)?.is_none() {
            return Err(format!(
                "{} unset: outbound Send Chat Message has no API key",
                self.api_key_env
            ));
        }
        self.resolve_api_base()?;
        let Some(sink) = self.sink.clone() else {
            return Err("no session sink: the adapter has nowhere to deliver".to_string());
        };
        let receiver = recall::Receiver::bind(self.port)?;
        if let Some(slot) = &self.bound_port {
            let bound = receiver.port()?;
            slot.store(bound, std::sync::atomic::Ordering::SeqCst);
        }
        let config = recall::ReceiverConfig {
            owner_id: owner,
            secret,
            sink,
            log: self.log.clone(),
            now: None,
            dedupe: Arc::new(recall::Dedupe::new()),
        };
        std::thread::spawn(move || {
            let _ = receiver.serve(config, stop);
        });
        Ok(())
    }

    fn describe(&self) -> String {
        "recall webhook channel".to_string()
    }

    fn deliver(&mut self, reply: &ChannelReply) -> Result<(), String> {
        let Some(post) = self.post.clone() else {
            return Err("no transport for outbound replies".to_string());
        };
        let base = self.resolve_api_base()?;
        let token = std::env::var(&self.api_key_env).unwrap_or_default();
        if token.is_empty() {
            return Err(format!("{} unset", self.api_key_env));
        }
        recall_send(post.as_ref(), &base, &token, reply)
    }
}

/// The documented Recall.ai US API origin, for a host that wants the default.
pub const DEFAULT_RECALL_API: &str = "https://us-east-1.recall.ai/api/v1";

/// The reply text bound, in bytes. Longer replies are clipped on a
/// character boundary and marked with the host's marker.
const RECALL_TEXT_BYTES: usize = 4096;

fn bound_recall_text(text: &str) -> String {
    if text.len() <= RECALL_TEXT_BYTES {
        return text.to_string();
    }
    let marker = "\n…[truncated]";
    let limit = RECALL_TEXT_BYTES.saturating_sub(marker.len());
    let mut end = limit;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{}", &text[..end], marker)
}

/// Posts one reply to the documented Send Chat Message endpoint.
///
/// The body is `{"message":"..."}`; the Recall API key goes in
/// `Authorization` as the raw key value and is scrubbed from any transport
/// error string returned here.
pub fn recall_send(
    post: &dyn http::HttpTransport,
    api_base: &str,
    token: &str,
    reply: &ChannelReply,
) -> Result<(), String> {
    let bot_id = recall::parse_reply_route(&reply.route)
        .ok_or_else(|| format!("route {:?} names no Recall bot", reply.route))?;
    let body = serde_json::json!({
        "message": bound_recall_text(&reply.text),
    });
    let url = format!(
        "{}/bot/{bot_id}/send_chat_message/",
        api_base.trim_end_matches('/')
    );
    let headers = [http::Header::new("Authorization", token)];
    let response = post
        .post_json(&url, &headers, &body.to_string())
        .map_err(|error| format!("recall send failed: {}", redact_token(&error, token)))?;
    if !response.ok() {
        return Err(format!(
            "recall send refused with status {}",
            response.status
        ));
    }
    Ok(())
}

/// A sink that accepts every turn and records the state, for hosts that
/// only want the adapter's mapping (listing, dry runs) and for fixtures
/// across the workspace.
#[derive(Debug)]
pub struct CountingSink {
    turns: std::sync::Mutex<Vec<looplib::channel::ChannelTurn>>,
    decisions: std::sync::Mutex<Vec<looplib::channel::ChannelDecision>>,
    state: DeliveryState,
}

impl CountingSink {
    pub fn new(state: DeliveryState) -> Self {
        Self {
            turns: std::sync::Mutex::new(Vec::new()),
            decisions: std::sync::Mutex::new(Vec::new()),
            state,
        }
    }

    pub fn turns(&self) -> Vec<looplib::channel::ChannelTurn> {
        self.turns
            .lock()
            .map(|turns| turns.clone())
            .unwrap_or_default()
    }

    pub fn decisions(&self) -> Vec<looplib::channel::ChannelDecision> {
        self.decisions
            .lock()
            .map(|decisions| decisions.clone())
            .unwrap_or_default()
    }
}

impl SessionSink for CountingSink {
    fn deliver(&self, turn: &looplib::channel::ChannelTurn) -> Result<DeliveryState, String> {
        if let Ok(mut turns) = self.turns.lock() {
            turns.push(turn.clone());
        }
        Ok(self.state)
    }

    fn decide(&self, decision: &looplib::channel::ChannelDecision) -> Result<(), String> {
        if let Ok(mut decisions) = self.decisions.lock() {
            decisions.push(decision.clone());
        }
        Ok(())
    }
}
