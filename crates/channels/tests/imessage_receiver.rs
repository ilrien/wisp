//! iMessage (Linq) webhook adapter over a real loopback receiver:
//! Standard Webhooks signature verification (`webhook-id`,
//! `webhook-timestamp`, `webhook-signature: v1,<base64>`), the timestamp
//! replay window, dm/group conversation scoping, the owner-handle gate,
//! approval-grammar decisions, and the failure table of
//! `docs/design/channels-v5.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::imessage::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const STAMP: &str = "1700000000";
const SECRET: &str = "whsec_bGluay13ZWJob29rLXNlY3JldA==";
const OTHER_SECRET: &str = "whsec_b3RoZXItd2ViaG9vay1zZWNyZXQ=";
const OWNER_HANDLE: &str = "+15550001111";
const MESSAGE_ID: &str = "27799380-7d2f-4f0a-9a10-3c7f1b3c9a20";

struct Harness {
    port: u16,
    stop: Arc<AtomicBool>,
    sink: Arc<RecordingSink>,
    logs: Arc<Mutex<Vec<String>>>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Harness {
    fn start() -> Self {
        Self::with_secret(SECRET)
    }

    fn with_secret(secret: &str) -> Self {
        let sink = RecordingSink::new();
        let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let logs_c = logs.clone();
        let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
            logs_c.lock().expect("log lock").push(line.to_string());
        });
        let receiver = Receiver::bind(0).expect("the loopback listener binds");
        let port = receiver.port().expect("the listener has a port");
        let clock: imessage::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_handle: OWNER_HANDLE.to_string(),
            secret: secret.to_string(),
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
        signed_headers(body, "evt-1", STAMP, SECRET)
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

fn signed_headers(
    body: &str,
    event_id: &str,
    timestamp: &str,
    secret: &str,
) -> Vec<(&'static str, String)> {
    let signature = sign::imessage_signature(secret, event_id, timestamp, body.as_bytes())
        .expect("the fixture secret decodes");
    vec![
        ("webhook-id", event_id.to_string()),
        ("webhook-timestamp", timestamp.to_string()),
        ("webhook-signature", format!("v1,{signature}")),
    ]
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

fn text_parts(text: &str) -> serde_json::Value {
    serde_json::json!([{ "type": "text", "value": text }])
}

fn received(
    message_id: &str,
    chat_id: &str,
    is_group: Option<bool>,
    sender: &str,
    parts: serde_json::Value,
) -> serde_json::Value {
    let mut chat = serde_json::json!({
        "id": chat_id,
        "owner_handle": {"id": "me", "handle": "+15559990000", "is_me": true}
    });
    if let Some(group) = is_group {
        chat["is_group"] = serde_json::json!(group);
    }
    serde_json::json!({
        "api_version": "v2",
        "created_at": "2023-11-14T22:13:20Z",
        "event_id": "evt-1",
        "event_type": "message.received",
        "data": {
            "id": message_id,
            "direction": "inbound",
            "chat": chat,
            "sender_handle": {"id": "owner", "handle": sender, "is_me": false},
            "parts": parts,
            "sent_at": "2023-11-14T22:13:20Z"
        }
    })
}

fn dm_message(message_id: &str, text: &str) -> String {
    received(
        message_id,
        "chat-dm-1",
        None,
        OWNER_HANDLE,
        text_parts(text),
    )
    .to_string()
}

fn group_message(message_id: &str, text: &str) -> String {
    received(
        message_id,
        "chat-group-1",
        Some(true),
        OWNER_HANDLE,
        text_parts(text),
    )
    .to_string()
}

#[test]
fn missing_or_wrong_signature_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = dm_message("msg-1", "hello");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let mut no_signature = harness.signed(&body);
    no_signature.retain(|(name, _)| *name != "webhook-signature");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &no_signature, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let (status, reply) = harness.post(
        imessage::WEBHOOK_PATH,
        &signed_headers(&body, "evt-1", STAMP, OTHER_SECRET),
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let mut malformed = harness.signed(&body);
    malformed[2] = ("webhook-signature", "v0,deadbeef".to_string());
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &malformed, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let mut empty = harness.signed(&body);
    empty[2] = ("webhook-signature", String::new());
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let tampered = dm_message("msg-1", "tampered");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &tampered);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let mut no_id = harness.signed(&body);
    no_id.retain(|(name, _)| *name != "webhook-id");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &no_id, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");

    let mut bad_stamp = harness.signed(&body);
    bad_stamp[1] = ("webhook-timestamp", "not-a-timestamp".to_string());
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &bad_stamp, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");

    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(!harness
        .logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains(SECRET)));
}

#[test]
fn an_empty_or_bad_configured_secret_refuses_every_signature() {
    for secret in ["", "not*base64", "whsec_"] {
        let harness = Harness::with_secret(secret);
        let body = dm_message("msg-1", "hello");
        let headers = vec![
            ("webhook-id", "evt-1".to_string()),
            ("webhook-timestamp", STAMP.to_string()),
            ("webhook-signature", "v1,AAAA".to_string()),
        ];
        let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &headers, &body);
        assert_eq!(status, 401, "{secret:?}: {reply}");
        assert!(reply.contains("bad_signature"), "{secret:?}: {reply}");
    }
}

#[test]
fn a_dm_event_becomes_a_turn_with_receipt_scoping_and_query_string_version() {
    let harness = Harness::start();
    let body = dm_message(MESSAGE_ID, "  run the tests  ");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Imessage, Scope::Dm, "chat-dm-1").expect("dm key");
    assert_eq!(turns[0].conversation, "imessage:dm:chat-dm-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, format!("imessage:{MESSAGE_ID}").as_str());
    assert_eq!(turns[0].prompt, "run the tests");

    let multi = received(
        "msg-2",
        "chat-dm-2",
        Some(false),
        OWNER_HANDLE,
        serde_json::json!([
            {"type": "text", "value": "first line"},
            {"type": "media", "id": "att-1", "url": "https://files.test/a.jpg"},
            {"type": "text", "value": "second line"}
        ]),
    )
    .to_string();
    let (status, reply) = harness.post(
        "/imessage/webhook?version=2026-02-03",
        &harness.signed(&multi),
        &multi,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns[1].conversation, "imessage:dm:chat-dm-2");
    assert_eq!(turns[1].receipt, "imessage:msg-2");
    assert_eq!(turns[1].prompt, "first line\nsecond line");
}

#[test]
fn a_group_event_addresses_the_channel_scope_session() {
    let harness = Harness::start();
    let body = group_message("msg-10", "hello group");
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Imessage, Scope::Channel, "chat-group-1")
        .expect("channel key");
    assert_eq!(turns[0].conversation, "imessage:channel:chat-group-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "imessage:msg-10");
    assert_eq!(turns[0].prompt, "hello group");
    let dm = ConversationKey::new(Adapter::Imessage, Scope::Dm, "chat-group-1").expect("dm key");
    assert_ne!(key.session_id(), dm.session_id());
}

#[test]
fn stale_replay_bad_json_bad_headers_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let body = dm_message("msg-20", "old");
    let (status, reply) = harness.post(
        imessage::WEBHOOK_PATH,
        &signed_headers(&body, "evt-1", "1699999000", SECRET),
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let (status, reply) = harness.post(
        imessage::WEBHOOK_PATH,
        &signed_headers(&body, "evt-1", "1700001000", SECRET),
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");

    let bad = "{not json";
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(bad), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let array = "[1,2,3]";
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(array), array);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");

    let valid = dm_message("msg-22", "hi");
    let (status, reply) = harness.post("/other", &harness.signed(&valid), &valid);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", imessage::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        imessage::WEBHOOK_PATH,
        harness.port,
        imessage::MAX_BODY_BYTES + 1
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
fn non_received_outbound_stranger_empty_nul_oversized_and_malformed_events_drop() {
    let harness = Harness::start();
    let mut sent = received("msg-30", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
    sent["event_type"] = serde_json::json!("message.sent");
    let mut outbound = received("msg-31", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
    outbound["data"]["direction"] = serde_json::json!("outbound");
    let stranger = received(
        "msg-32",
        "chat-dm-1",
        None,
        "+15559998888",
        text_parts("hi"),
    );
    let no_id = received("msg-33", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
    let mut no_id = no_id;
    no_id["data"].as_object_mut().expect("object").remove("id");
    let no_chat = received("msg-34", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
    let mut no_chat = no_chat;
    no_chat["data"]["chat"]
        .as_object_mut()
        .expect("object")
        .remove("id");
    let bad_group = {
        let mut value = received("msg-35", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
        value["data"]["chat"]["is_group"] = serde_json::json!("yes");
        value
    };
    let media_only = received(
        "msg-36",
        "chat-dm-1",
        None,
        OWNER_HANDLE,
        serde_json::json!([{"type": "media", "id": "att-1"}]),
    );
    let no_parts = {
        let mut value = received("msg-37", "chat-dm-1", None, OWNER_HANDLE, text_parts("hi"));
        value["data"]
            .as_object_mut()
            .expect("object")
            .remove("parts");
        value
    };
    let empty = dm_message("msg-38", "");
    let blank = dm_message("msg-39", "   ");
    let nul = dm_message("msg-40", "a\u{0}b");
    let oversized = dm_message("msg-41", &"x".repeat(imessage::MAX_PROMPT_BYTES + 1));
    for value in [
        sent,
        outbound,
        stranger,
        no_id,
        no_chat,
        bad_group,
        media_only,
        no_parts,
        serde_json::from_str(&empty).expect("json"),
        serde_json::from_str(&blank).expect("json"),
        serde_json::from_str(&nul).expect("json"),
        serde_json::from_str(&oversized).expect("json"),
    ] {
        let body = value.to_string();
        let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
        assert_eq!(status, 200, "{reply}");
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(harness.sink.recorded_decisions().is_empty());
}

#[test]
fn an_owner_approval_grammar_is_a_decision_and_strangers_are_dropped() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let deny = address::approval_custom_id("q-9", false).expect("a qid");
    let body = dm_message("msg-50", &approve);
    let (status, reply) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let body = group_message("msg-51", &deny);
    let (status, _) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let stranger = received(
        "msg-52",
        "chat-dm-1",
        None,
        "+15559998888",
        text_parts(&approve),
    );
    let body = stranger.to_string();
    let (status, _) = harness.post(imessage::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let malformed = dm_message("msg-53", "wisp-approve:not a qid");
    let (status, _) = harness.post(
        imessage::WEBHOOK_PATH,
        &harness.signed(&malformed),
        &malformed,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let decisions = harness.sink.recorded_decisions();
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "imessage:msg-50")
        .expect("dm approval");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(first.answer, None);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::Imessage, Scope::Dm, "chat-dm-1")
            .expect("key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "imessage:msg-51")
        .expect("group deny");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(
        second.session_id,
        ConversationKey::new(Adapter::Imessage, Scope::Channel, "chat-group-1")
            .expect("key")
            .session_id()
    );
    assert!(!decisions
        .iter()
        .any(|decision| decision.receipt == "imessage:msg-52"));
    assert!(harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "imessage:msg-53"));
    assert!(!harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "imessage:msg-50"));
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
    let clock: imessage::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_handle: OWNER_HANDLE.to_string(),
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
    let body = dm_message("msg-60", "hi");
    let headers = signed_headers(&body, "evt-1", STAMP, SECRET);
    let (status, reply) = http(port, "POST", imessage::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| {
        logs.lock()
            .expect("log lock")
            .iter()
            .any(|line| line.contains("imessage turn dropped: session busy"))
    }));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_handle: OWNER_HANDLE.to_string(),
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
