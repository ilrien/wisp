//! Telegram webhook adapter over a real loopback receiver: secret-token
//! verification, message and forum-topic turns, the owner gate, the
//! message-time replay window, inline-keyboard callback approvals, and the
//! failure table of `docs/design/channels-v1.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::telegram::{self, Receiver, ReceiverConfig};
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const SECRET: &str = "tg-secret";
const OWNER: i64 = 4242;
const BOT: &str = "wisp_bot";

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
        let clock: telegram::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
            bot_username: BOT.to_string(),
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

    fn secret(&self) -> Vec<(&'static str, String)> {
        vec![("X-Telegram-Bot-Api-Secret-Token", SECRET.to_string())]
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

fn private_message(update_id: i64, text: &str) -> String {
    serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 10,
            "from": {"id": OWNER, "is_bot": false},
            "chat": {"id": OWNER, "type": "private"},
            "date": NOW,
            "text": text
        }
    })
    .to_string()
}

fn group_message(update_id: i64, text: &str) -> String {
    serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 11,
            "from": {"id": OWNER, "is_bot": false},
            "chat": {"id": -100123, "type": "supergroup"},
            "date": NOW,
            "text": text
        }
    })
    .to_string()
}

fn topic_message(update_id: i64, thread_id: i64, is_topic: bool, text: &str) -> String {
    serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 12,
            "from": {"id": OWNER, "is_bot": false},
            "chat": {"id": -100123, "type": "supergroup"},
            "date": NOW,
            "message_thread_id": thread_id,
            "is_topic_message": is_topic,
            "text": text
        }
    })
    .to_string()
}

fn callback(update_id: i64, callback_id: &str, from_id: i64, data: &str) -> String {
    serde_json::json!({
        "update_id": update_id,
        "callback_query": {
            "id": callback_id,
            "from": {"id": from_id, "is_bot": false},
            "message": {
                "message_id": 2,
                "chat": {"id": OWNER, "type": "private"}
            },
            "data": data
        }
    })
    .to_string()
}

#[test]
fn missing_or_wrong_secret_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = private_message(1, "hello");
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_secret"), "{reply}");
    let headers = vec![(
        "X-Telegram-Bot-Api-Secret-Token",
        "wrong-secret-value".to_string(),
    )];
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_secret"), "{reply}");
    let empty = vec![("X-Telegram-Bot-Api-Secret-Token", String::new())];
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_secret"), "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(!harness
        .logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("wrong-secret-value")));
}

#[test]
fn a_private_chat_message_becomes_a_dm_turn_with_receipt_and_stripped_prompt() {
    let harness = Harness::start();
    let body = private_message(9001, "@wisp_bot run the tests");
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Telegram, Scope::Dm, "4242").expect("dm key");
    assert_eq!(turns[0].conversation, "telegram:dm:4242");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "telegram:9001");
    assert_eq!(turns[0].prompt, "run the tests");
}

#[test]
fn a_group_message_requires_a_mention_and_strips_it() {
    let harness = Harness::start();
    let quiet = group_message(10, "hello everyone");
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &quiet);
    assert_eq!(status, 200);
    let mentioned = group_message(11, "@Wisp_Bot hello group");
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &mentioned);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let turns = harness.sink.recorded_turns();
    let key = ConversationKey::new(Adapter::Telegram, Scope::Channel, "-100123").expect("key");
    assert_eq!(turns[0].conversation, "telegram:channel:-100123");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "telegram:11");
    assert_eq!(turns[0].prompt, "hello group");
    let boundary = group_message(12, "@wisp_bot_extra not a mention");
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &boundary);
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(harness.sink.recorded_turns().len(), 1);
}

#[test]
fn a_forum_topic_message_addresses_the_thread_and_a_plain_reply_stays_in_the_chat() {
    let harness = Harness::start();
    let topic = topic_message(20, 77, true, "@wisp_bot topic work");
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &topic);
    assert_eq!(status, 200, "{reply}");
    let reply_in_group = topic_message(21, 88, false, "@wisp_bot plain group reply");
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &reply_in_group);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let turns = harness.sink.recorded_turns();
    let topic_key =
        ConversationKey::new_thread(Adapter::Telegram, "-100123", "77").expect("topic key");
    let topic_turn = turns
        .iter()
        .find(|turn| turn.receipt == "telegram:20")
        .expect("topic turn");
    assert_eq!(topic_turn.conversation, "telegram:thread:-100123.77");
    assert_eq!(topic_turn.session_id, topic_key.session_id());
    assert_eq!(topic_key.route(), "-100123:77");
    assert_eq!(topic_turn.prompt, "topic work");
    let group_turn = turns
        .iter()
        .find(|turn| turn.receipt == "telegram:21")
        .expect("group turn");
    assert_eq!(group_turn.conversation, "telegram:channel:-100123");
    assert_eq!(group_turn.prompt, "plain group reply");
}

#[test]
fn stale_replay_bad_json_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let mut stale: serde_json::Value =
        serde_json::from_str(&private_message(30, "old")).expect("payload");
    stale["message"]["date"] = serde_json::json!(NOW - 1000);
    let body = stale.to_string();
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let bad = "{not json";
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let valid = private_message(31, "hi");
    let (status, reply) = harness.post("/other", &harness.secret(), &valid);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", telegram::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        telegram::WEBHOOK_PATH,
        harness.port,
        telegram::MAX_BODY_BYTES + 1
    );
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).expect("loopback connect");
    stream.write_all(raw.as_bytes()).expect("request writes");
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    assert!(text.starts_with("HTTP/1.1 413 "), "{text:?}");
    assert!(text.contains("payload_too_large"), "{text:?}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn bot_stranger_and_unmapped_updates_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let bot = serde_json::json!({
        "update_id": 30,
        "message": {
            "message_id": 1,
            "from": {"id": OWNER, "is_bot": true},
            "chat": {"id": OWNER, "type": "private"},
            "date": NOW,
            "text": "bot noise"
        }
    })
    .to_string();
    let stranger = serde_json::json!({
        "update_id": 31,
        "message": {
            "message_id": 2,
            "from": {"id": 9999, "is_bot": false},
            "chat": {"id": 9999, "type": "private"},
            "date": NOW,
            "text": "hello"
        }
    })
    .to_string();
    let empty = private_message(32, "");
    let nul = private_message(33, "a\u{0}b");
    let oversized = private_message(34, &"x".repeat(telegram::MAX_PROMPT_BYTES + 1));
    let edited = serde_json::json!({
        "update_id": 35,
        "edited_message": {
            "message_id": 3,
            "from": {"id": OWNER, "is_bot": false},
            "chat": {"id": OWNER, "type": "private"},
            "date": NOW,
            "text": "@wisp_bot edited"
        }
    })
    .to_string();
    let channel = serde_json::json!({
        "update_id": 36,
        "message": {
            "message_id": 4,
            "from": {"id": OWNER, "is_bot": false},
            "chat": {"id": -100999, "type": "channel"},
            "date": NOW,
            "text": "@wisp_bot channel post"
        }
    })
    .to_string();
    for body in [&bot, &stranger, &empty, &nul, &oversized, &edited, &channel] {
        let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), body);
        assert_eq!(status, 200, "{reply}");
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn a_callback_query_carries_the_approval_grammar_and_the_owner_gate() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let deny = address::approval_custom_id("q-9", false).expect("a qid");
    let body = callback(40, "cbq-1", OWNER, &approve);
    let (status, reply) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let deny_body = callback(41, "cbq-2", OWNER, &deny);
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &deny_body);
    assert_eq!(status, 200);
    let topic_callback = serde_json::json!({
        "update_id": 42,
        "callback_query": {
            "id": "cbq-3",
            "from": {"id": OWNER, "is_bot": false},
            "message": {
                "message_id": 5,
                "chat": {"id": -100123, "type": "supergroup"},
                "message_thread_id": 77,
                "is_topic_message": true
            },
            "data": approve
        }
    })
    .to_string();
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &topic_callback);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 3));
    let stranger = callback(43, "cbq-4", 9999, &approve);
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &stranger);
    assert_eq!(status, 200);
    let foreign = callback(44, "cbq-5", OWNER, "not-an-approval");
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &foreign);
    assert_eq!(status, 200);
    let inline_only = serde_json::json!({
        "update_id": 45,
        "callback_query": {
            "id": "cbq-6",
            "from": {"id": OWNER, "is_bot": false},
            "inline_message_id": "inline-1",
            "data": approve
        }
    })
    .to_string();
    let (status, _) = harness.post(telegram::WEBHOOK_PATH, &harness.secret(), &inline_only);
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(80));
    let decisions = harness.sink.recorded_decisions();
    assert_eq!(decisions.len(), 3, "{decisions:?}");
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "telegram:cbq-1")
        .expect("private approval");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::Telegram, Scope::Dm, "4242")
            .expect("key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "telegram:cbq-2")
        .expect("private deny");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    let topic = decisions
        .iter()
        .find(|decision| decision.receipt == "telegram:cbq-3")
        .expect("topic approval");
    assert!(topic.allow);
    assert_eq!(
        topic.session_id,
        ConversationKey::new_thread(Adapter::Telegram, "-100123", "77")
            .expect("topic key")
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
    let clock: telegram::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_username: BOT.to_string(),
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
    let body = private_message(50, "hi");
    let headers = vec![("X-Telegram-Bot-Api-Secret-Token", SECRET.to_string())];
    let (status, reply) = http(port, "POST", telegram::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs.lock().expect("log lock").iter().any(
        |line| line.contains("telegram turn dropped: session busy")
    )));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_username: BOT.to_string(),
        secret: SECRET.to_string(),
        sink: RecordingSink::new(),
        log: None,
        now: None,
    };
    let printed = format!("{config:?}");
    assert!(!printed.contains(SECRET), "{printed}");
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connects");
    drop(stream);
}
