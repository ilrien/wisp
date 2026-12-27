//! Slack webhook adapter over a real loopback receiver: URL verification,
//! signed message and thread events, the owner gate, the replay window,
//! block-action approvals, and every refusal row of the failure table.
//!
//! Every request here goes over `127.0.0.1` to an ephemeral port; there
//! is no external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::sign;
use channels::slack::{self, Receiver, ReceiverConfig};
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const SECRET: &str = "s3cret";
const OWNER: &str = "UOWN";
const BOT: &str = "BOT";

struct Harness {
    port: u16,
    stop: Arc<AtomicBool>,
    sink: Arc<RecordingSink>,
    logs: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Harness {
    fn start() -> Self {
        let sink = RecordingSink::new();
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let logs_c = logs.clone();
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
            logs_c.lock().expect("log lock").push(line.to_string());
        });
        let receiver = Receiver::bind(0).expect("the loopback listener binds");
        let port = receiver.port().expect("the listener has a port");
        let clock: slack::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
            bot_id: BOT.to_string(),
            secret: SECRET.to_string(),
            sink: sink.clone(),
            log: Some(log),
            now: Some(clock),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        let handle = std::thread::spawn(move || {
            let _ = receiver.serve(config, stop_c);
        });
        Self {
            port,
            stop,
            sink,
            logs,
            handle: Some(handle),
        }
    }

    fn post(&self, path: &str, headers: &[(&'static str, String)], body: &str) -> (u16, String) {
        http(self.port, "POST", path, headers, body)
    }

    fn signed(&self, body: &str) -> Vec<(&'static str, String)> {
        let timestamp = NOW.to_string();
        vec![
            ("X-Slack-Request-Timestamp", timestamp.clone()),
            (
                "X-Slack-Signature",
                sign::slack_signature(SECRET, &timestamp, body.as_bytes()),
            ),
        ]
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&'static str, String)],
    body: &str,
) -> (u16, String) {
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connect");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("read deadline");
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str("\r\n");
    request.push_str(body);
    stream
        .write_all(request.as_bytes())
        .expect("request writes");
    let mut raw = Vec::new();
    let mut chunk = [0_u8; 4096];
    loop {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => raw.extend_from_slice(&chunk[..read]),
            Err(_) => break,
        }
    }
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_str(), ""));
    let status = head
        .split_whitespace()
        .nth(1)
        .and_then(|code| code.parse::<u16>().ok())
        .unwrap_or(0);
    (status, body.to_string())
}

fn verification(challenge: &str) -> String {
    serde_json::json!({"type": "url_verification", "challenge": challenge}).to_string()
}

fn message_event(event_id: &str, channel: &str, channel_type: &str, text: &str) -> String {
    serde_json::json!({
        "type": "event_callback",
        "event_id": event_id,
        "event": {
            "type": "message",
            "user": OWNER,
            "channel": channel,
            "channel_type": channel_type,
            "text": text,
            "ts": "1700000000.000100"
        }
    })
    .to_string()
}

fn thread_reply(event_id: &str, channel: &str, thread_ts: &str, text: &str) -> String {
    serde_json::json!({
        "type": "event_callback",
        "event_id": event_id,
        "event": {
            "type": "message",
            "user": OWNER,
            "channel": channel,
            "channel_type": "channel",
            "text": text,
            "ts": "1700000000.000200",
            "thread_ts": thread_ts
        }
    })
    .to_string()
}

fn block_action(trigger: &str, user: &str, action_id: &str) -> String {
    serde_json::json!({
        "type": "block_actions",
        "trigger_id": trigger,
        "user": {"id": user},
        "channel": {"id": "C1"},
        "actions": [{"action_id": action_id}]
    })
    .to_string()
}

#[test]
fn url_verification_echoes_the_challenge_verbatim() {
    let harness = Harness::start();
    let body = verification("3eZbrw1aBm2rZgRNFdxV2595E9CY3gmdALWMmHkvFXO7tYXAYM8P");
    let (status, reply) = harness.post(slack::EVENTS_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    let parsed: serde_json::Value = serde_json::from_str(&reply).expect("json reply");
    assert_eq!(
        parsed["challenge"],
        "3eZbrw1aBm2rZgRNFdxV2595E9CY3gmdALWMmHkvFXO7tYXAYM8P"
    );
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn a_signed_owner_message_becomes_a_turn_on_the_channel_session() {
    let harness = Harness::start();
    let body = message_event("Ev1", "C1", "channel", &format!("<@{BOT}> run the tests"));
    let (status, reply) = harness.post(slack::EVENTS_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Slack, Scope::Channel, "C1").expect("key");
    assert_eq!(turns[0].conversation, "slack:channel:C1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "slack:Ev1");
    assert_eq!(turns[0].prompt, "run the tests");
}

#[test]
fn a_thread_reply_addresses_the_thread_and_a_dm_addresses_the_dm() {
    let harness = Harness::start();
    let reply_body = thread_reply("Ev2", "C1", "1700000000.000001", "thread follow-up");
    let (status, _) = harness.post(
        slack::EVENTS_PATH,
        &harness.signed(&reply_body),
        &reply_body,
    );
    assert_eq!(status, 200);
    let dm_body = message_event("Ev3", "D1", "im", "dm text");
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&dm_body), &dm_body);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let turns = harness.sink.recorded_turns();
    let thread_key =
        ConversationKey::new_thread(Adapter::Slack, "C1", "1700000000.000001").expect("thread key");
    let dm_key = ConversationKey::new(Adapter::Slack, Scope::Dm, "D1").expect("dm key");
    let thread = turns
        .iter()
        .find(|turn| turn.receipt == "slack:Ev2")
        .expect("thread turn");
    assert_eq!(thread.conversation, "slack:thread:C1.1700000000.000001");
    assert_eq!(thread.session_id, thread_key.session_id());
    assert_eq!(thread_key.route(), "C1:1700000000.000001");
    let dm = turns
        .iter()
        .find(|turn| turn.receipt == "slack:Ev3")
        .expect("dm turn");
    assert_eq!(dm.conversation, "slack:dm:D1");
    assert_eq!(dm.session_id, dm_key.session_id());
    assert_eq!(dm.prompt, "dm text");
}

#[test]
fn unsigned_wrong_signature_and_stale_requests_are_refused_without_delivery() {
    let harness = Harness::start();
    let body = message_event("Ev1", "C1", "channel", "<@BOT> hi");
    // No signature headers at all.
    let (status, reply) = harness.post(slack::EVENTS_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_timestamp"), "{reply}");
    // Timestamp without a signature.
    let (status, reply) = harness.post(
        slack::EVENTS_PATH,
        &[("X-Slack-Request-Timestamp", NOW.to_string())],
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    // Right shape, wrong signature.
    let (status, reply) = harness.post(
        slack::EVENTS_PATH,
        &[
            ("X-Slack-Request-Timestamp", NOW.to_string()),
            ("X-Slack-Signature", format!("v0={}", "0".repeat(64))),
        ],
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    // Outside the replay window, with an otherwise valid signature.
    let stale = (NOW - 1000).to_string();
    let (status, reply) = harness.post(
        slack::EVENTS_PATH,
        &[
            ("X-Slack-Request-Timestamp", stale.clone()),
            (
                "X-Slack-Signature",
                sign::slack_signature(SECRET, &stale, body.as_bytes()),
            ),
        ],
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_timestamp"), "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(
        !harness
            .logs
            .lock()
            .expect("log lock")
            .iter()
            .any(|line| line.contains("0000")),
        "no diagnostic carries the presented signature"
    );
}

#[test]
fn a_signed_request_with_a_bad_body_is_a_400_and_other_routes_are_explicit() {
    let harness = Harness::start();
    let bad = "{not json";
    let (status, reply) = harness.post(slack::EVENTS_PATH, &harness.signed(bad), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let unknown = verification("x");
    let (status, reply) = harness.post("/other", &harness.signed(&unknown), &unknown);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", slack::EVENTS_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn an_oversized_declared_body_is_refused_before_parsing() {
    let harness = Harness::start();
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        slack::EVENTS_PATH,
        harness.port,
        slack::MAX_BODY_BYTES + 1
    );
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).expect("loopback connect");
    stream.write_all(raw.as_bytes()).expect("request writes");
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    assert!(text.starts_with("HTTP/1.1 413 "), "{text:?}");
    assert!(text.contains("payload_too_large"), "{text:?}");
}

#[test]
fn retries_bot_messages_edits_and_strangers_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let body = message_event("Ev1", "C1", "channel", "<@BOT> hi");
    // A platform retry carries X-Slack-Retry-Num and must not run twice.
    let mut retry_headers = harness.signed(&body);
    retry_headers.push(("X-Slack-Retry-Num", "1".to_string()));
    let (status, _) = harness.post(slack::EVENTS_PATH, &retry_headers, &body);
    assert_eq!(status, 200);
    // A bot's own message.
    let bot = serde_json::json!({
        "type": "event_callback", "event_id": "Ev2",
        "event": {"type": "message", "bot_id": "B1", "channel": "C1", "channel_type": "channel", "text": "bot"}
    })
    .to_string();
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&bot), &bot);
    assert_eq!(status, 200);
    // An edit echo carries a subtype.
    let edit = serde_json::json!({
        "type": "event_callback", "event_id": "Ev3",
        "event": {"type": "message", "user": OWNER, "channel": "C1", "channel_type": "channel", "text": "edited", "subtype": "message_changed"}
    })
    .to_string();
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&edit), &edit);
    assert_eq!(status, 200);
    // A stranger.
    let stranger = serde_json::json!({
        "type": "event_callback", "event_id": "Ev4",
        "event": {"type": "message", "user": "UOTHER", "channel": "C1", "channel_type": "channel", "text": "hi"}
    })
    .to_string();
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&stranger), &stranger);
    assert_eq!(status, 200);
    // An event kind the adapter does not map.
    let other = serde_json::json!({
        "type": "event_callback", "event_id": "Ev5",
        "event": {"type": "reaction_added", "user": OWNER}
    })
    .to_string();
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&other), &other);
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn a_block_action_carries_the_approval_grammar_and_the_owner_gate() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let body = block_action("tr1", OWNER, &approve);
    let (status, reply) = harness.post(slack::EVENTS_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let stranger = block_action("tr2", "UOTHER", &approve);
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&stranger), &stranger);
    assert_eq!(status, 200);
    let foreign = block_action("tr3", OWNER, "not-an-approval");
    let (status, _) = harness.post(slack::EVENTS_PATH, &harness.signed(&foreign), &foreign);
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(80));
    let decisions = harness.sink.recorded_decisions();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].qid, "q-9");
    assert!(decisions[0].allow);
    assert_eq!(decisions[0].receipt, "slack:tr1");
    assert_eq!(
        decisions[0].session_id,
        ConversationKey::new(Adapter::Slack, Scope::Channel, "C1")
            .expect("key")
            .session_id()
    );
}

#[test]
fn the_receiver_acknowledges_before_delivery_and_logs_a_sink_failure() {
    let sink = RecordingSink::failing("session busy");
    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_c = logs.clone();
    let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
        logs_c.lock().expect("log lock").push(line.to_string());
    });
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let clock: slack::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_id: BOT.to_string(),
        secret: SECRET.to_string(),
        sink,
        log: Some(log),
        now: Some(clock),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let body = message_event("Ev1", "C1", "channel", "<@BOT> hi");
    let timestamp = NOW.to_string();
    let headers = vec![
        ("X-Slack-Request-Timestamp", timestamp.clone()),
        (
            "X-Slack-Signature",
            sign::slack_signature(SECRET, &timestamp, body.as_bytes()),
        ),
    ];
    let (status, reply) = http(port, "POST", slack::EVENTS_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("slack turn dropped: session busy"))));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_signing_secret_or_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_id: BOT.to_string(),
        secret: SECRET.to_string(),
        sink: RecordingSink::new(),
        log: None,
        now: None,
    };
    let printed = format!("{config:?}");
    assert!(!printed.contains(SECRET), "{printed}");
    // Connect over loopback; the listener is bound to 127.0.0.1.
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connects");
    drop(stream);
}
