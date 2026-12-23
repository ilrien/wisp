//! Gateway loop: reconnect close-code policy, backoff, heartbeat timer,
//! owner gate, message-create mapping.
//! Sync tungstenite loop in a thread; stop flag exits; injectable open seam.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub const DEFAULT_GATEWAY_URL: &str = "wss://gateway.discord.gg/?v=10&encoding=json";
pub const PORTAL_ERROR_CLOSE_CODES: [u16; 2] = [4013, 4014];
pub const FATAL_EXIT_CODES: [u16; 2] = [4004, 4010];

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

pub trait Stream: Send {
    fn send_text(&mut self, text: &str) -> Result<(), String>;
    fn read_text(&mut self) -> Result<Option<String>, String>;
    fn close(&mut self);
    fn close_code(&self) -> Option<u16> {
        None
    }
}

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
    let escaped = bot_id.replace(
        [
            '.', '*', '+', '?', '^', '$', '(', ')', '[', ']', '{', '}', '|', '\\',
        ],
        "\\$&",
    );
    let re = format!("<@!?{escaped}>");
    content.contains(&re.trim_end_matches('>').to_string()) || {
        // approximate: literal <@id> or <@!id> prefix match
        content.contains(&format!("<@{bot_id}>")) || content.contains(&format!("<@!{bot_id}>"))
    }
}

pub fn map_message_create(
    d: &serde_json::Value,
    owner_id: &str,
    bot_id: &str,
    known_channel_type: Option<i64>,
    owns_thread: bool,
) -> Option<String> {
    let author_bot = d
        .get("author")
        .and_then(|a| a.get("bot"))
        .and_then(|b| b.as_bool())
        .unwrap_or(false);
    if author_bot {
        return None;
    }
    let author_id = d
        .get("author")
        .and_then(|a| a.get("id"))
        .and_then(|x| x.as_str())
        .unwrap_or("");
    if author_id != owner_id {
        return None;
    }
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
    let known_thread = known_channel_type == Some(11) || known_channel_type == Some(12);
    let thread_id_str = d
        .get("thread")
        .and_then(|t| t.get("id"))
        .and_then(|x| x.as_str())
        .map(|s| s.to_string());
    let is_thread = thread_id_str.is_some()
        || channel_type == 11
        || channel_type == 12
        || thread_type == 11
        || thread_type == 12
        || known_thread;
    let is_dm = channel_type == 1 || known_channel_type == Some(1);
    let content = d.get("content").and_then(|x| x.as_str()).unwrap_or("");
    let mentioned = mentions_bot(
        content,
        d.get("mentions").unwrap_or(&serde_json::Value::Null),
        bot_id,
    );
    let thread_requested = !is_thread && !is_dm && mentioned;
    let continues_own_thread = is_thread && owns_thread;
    let mentioned_in_thread = is_thread && mentioned;
    if !is_dm && !thread_requested && !continues_own_thread && !mentioned_in_thread {
        return None;
    }
    let channel_id = d.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
    Some(format!("owner message in {channel_id}"))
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
    std::thread::spawn(move || {
        let _ = owner;
        let mut seq: Option<u64> = None;
        let mut session: Option<String> = None;
        let mut heartbeat_ms: u64 = 41_250;
        let stopped_flag = stop.clone();
        let mut channel_types: std::collections::HashMap<String, i64> =
            std::collections::HashMap::new();
        loop {
            if stopped_flag.load(Ordering::Relaxed) {
                return;
            }
            let stream_result = match &open {
                Some(f) => f(&url),
                None => tungstenite_real(&url),
            };
            let Ok(mut stream) = stream_result else {
                std::thread::sleep(Duration::from_secs(5));
                continue;
            };
            let identify = match &session {
                Some(sid) => serde_json::json!({
                    "op": 6,
                    "d": {"token": token, "session_id": sid, "seq": seq}
                }),
                None => serde_json::json!({
                    "op": 2,
                    "d": {"token": token, "intents": 513, "properties": {"os":"linux","browser":"wisp","device":"wisp"}}
                }),
            };
            let _ = stream.send_text(&identify.to_string());
            let mut last_heartbeat = std::time::Instant::now();
            loop {
                if stopped_flag.load(Ordering::Relaxed) {
                    stream.close();
                    return;
                }
                if last_heartbeat.elapsed() >= Duration::from_millis(heartbeat_ms) {
                    let hb = serde_json::json!({"op":1,"d":seq});
                    let _ = stream.send_text(&hb.to_string());
                    last_heartbeat = std::time::Instant::now();
                }
                match stream.read_text() {
                    Ok(Some(line)) => {
                        let Ok(v) = serde_json::from_str::<serde_json::Value>(&line) else {
                            continue;
                        };
                        if let Some(s) = v.get("s").and_then(|x| x.as_u64()) {
                            seq = Some(s);
                        }
                        let op = v.get("op").and_then(|x| x.as_u64()).unwrap_or(99);
                        if op == 10 {
                            if let Some(d) = v.get("d") {
                                if let Some(ms) =
                                    d.get("heartbeat_interval").and_then(|x| x.as_u64())
                                {
                                    heartbeat_ms = ms;
                                }
                            }
                            last_heartbeat = std::time::Instant::now();
                        } else if op == 0 {
                            if let Some(t) = v.get("t").and_then(|x| x.as_str()) {
                                if t == "READY" {
                                    if let Some(d) = v.get("d") {
                                        session = d
                                            .get("session_id")
                                            .and_then(|x| x.as_str())
                                            .map(|s| s.to_string());
                                    }
                                } else if t == "MESSAGE_CREATE" {
                                    if let Some(d) = v.get("d") {
                                        let channel_id_str = d
                                            .get("channel_id")
                                            .and_then(|x| x.as_str())
                                            .unwrap_or("")
                                            .to_string();
                                        let known = resolve_channel_type(
                                            &channel_id_str,
                                            &mut channel_types,
                                            fetch.as_ref(),
                                        );
                                        if let Some(out) =
                                            map_message_create(d, &owner, "", known, false)
                                        {
                                            if let Some(cb) = &on_message {
                                                cb(&out);
                                            }
                                        }
                                    }
                                } else if t == "INTERACTION_CREATE" {
                                    if let Some(d) = v.get("d") {
                                        if let Some(out) = map_interaction_create(d, &owner) {
                                            if let Some(cb) = &on_interaction {
                                                cb(&out);
                                            }
                                        }
                                    }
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
                    if let Some(l) = &opts.log {
                        l(&format!("fatal portal close {code}"));
                    }
                    return;
                }
                if FATAL_EXIT_CODES.contains(&code) {
                    if let Some(l) = &opts.log {
                        l(&format!("fatal close {code} exiting"));
                    }
                    std::process::exit(1);
                }
                if let Some(l) = &opts.log {
                    l(&format!("gateway closed {code}; reconnecting"));
                }
            }
            std::thread::sleep(Duration::from_secs(5));
        }
    });
    Ok(())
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

pub fn map_interaction_create(d: &serde_json::Value, owner_id: &str) -> Option<String> {
    let type_num = d.get("type").and_then(|x| x.as_i64()).unwrap_or(0);
    if ![2, 3, 4, 5].contains(&type_num) {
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
    if user_id.is_empty() || user_id != owner_id {
        return None;
    }
    let id_str = d.get("id").and_then(|x| x.as_str()).unwrap_or("");
    let token_str = d.get("token").and_then(|x| x.as_str()).unwrap_or("");
    let channel_str = d.get("channel_id").and_then(|x| x.as_str()).unwrap_or("");
    if id_str.is_empty() || token_str.is_empty() || channel_str.is_empty() {
        return None;
    }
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
