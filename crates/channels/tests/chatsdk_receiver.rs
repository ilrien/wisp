//! Generic Chat SDK webhook adapter over a real loopback receiver:
//! `X-Wisp-Signature: sha256=<hex>` verification over the raw body, the
//! envelope-timestamp replay window, dm/channel conversation scoping, the
//! owner gate, approval-grammar decisions, and the failure table of
//! `docs/design/channels-v4.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::chatsdk::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const STAMP: &str = "2023-11-14T22:13:20Z";
const SECRET: &str = "chatsdk-shared-secret";
const OWNER: &str = "owner-1";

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
        let clock: chatsdk::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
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
        vec![(
            "X-Wisp-Signature",
            sign::chatsdk_signature(SECRET, body.as_bytes()),
        )]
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

fn envelope(
    id: &str,
    conversation: &str,
    scope: Option<&str>,
    author: &str,
    kind: Option<&str>,
    text: &str,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": id,
        "conversation": conversation,
        "author": author,
        "text": text,
        "timestamp": STAMP,
    });
    if let Some(scope) = scope {
        value["scope"] = serde_json::json!(scope);
    }
    if let Some(kind) = kind {
        value["kind"] = serde_json::json!(kind);
    }
    value
}

fn dm_message(id: &str, text: &str) -> String {
    envelope(id, "chat-1", None, OWNER, None, text).to_string()
}

fn channel_message(id: &str, text: &str) -> String {
    envelope(id, "room-1", Some("channel"), OWNER, None, text).to_string()
}

#[test]
fn missing_or_wrong_signature_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = dm_message("msg-1", "hello");
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let wrong = vec![(
        "X-Wisp-Signature",
        sign::chatsdk_signature("other-secret", body.as_bytes()),
    )];
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let malformed = vec![("X-Wisp-Signature", "md5=deadbeef".to_string())];
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &malformed, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let empty = vec![("X-Wisp-Signature", String::new())];
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let tampered = dm_message("msg-1", "tampered");
    let headers = harness.signed(&body);
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &headers, &tampered);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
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
fn an_empty_configured_secret_refuses_every_signature() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        secret: String::new(),
        sink: RecordingSink::new(),
        log: None,
        now: Some(Arc::new(|| NOW)),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let body = dm_message("msg-1", "hello");
    let headers = vec![("X-Wisp-Signature", "sha256=AAAA".to_string())];
    let (status, reply) = http(port, "POST", chatsdk::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn a_dm_envelope_becomes_a_turn_with_receipt_and_trimmed_prompt() {
    let harness = Harness::start();
    let body = dm_message("msg-1", "  run the tests  ");
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::ChatSdk, Scope::Dm, "chat-1").expect("dm key");
    assert_eq!(turns[0].conversation, "chatsdk:dm:chat-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "chatsdk:msg-1");
    assert_eq!(turns[0].prompt, "run the tests");

    let explicit = envelope("msg-2", "chat-2", Some("dm"), OWNER, Some("message"), "hi");
    let body = explicit.to_string();
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns[1].conversation, "chatsdk:dm:chat-2");
    assert_eq!(turns[1].receipt, "chatsdk:msg-2");
    assert_eq!(turns[1].prompt, "hi");
}

#[test]
fn a_channel_scope_envelope_addresses_the_channel_session() {
    let harness = Harness::start();
    let body = channel_message("msg-10", "hello room");
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::ChatSdk, Scope::Channel, "room-1").expect("key");
    assert_eq!(turns[0].conversation, "chatsdk:channel:room-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "chatsdk:msg-10");
    assert_eq!(turns[0].prompt, "hello room");
    assert_ne!(
        key.session_id(),
        ConversationKey::new(Adapter::ChatSdk, Scope::Dm, "room-1")
            .expect("dm key")
            .session_id(),
        "the scope is part of the session identity"
    );
}

#[test]
fn stale_replay_bad_json_missing_timestamp_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let mut stale = envelope("msg-20", "chat-1", None, OWNER, None, "old");
    stale["timestamp"] = serde_json::json!("2023-11-14T22:00:00Z");
    let body = stale.to_string();
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let mut undated = envelope("msg-21", "chat-1", None, OWNER, None, "hi");
    undated.as_object_mut().expect("object").remove("timestamp");
    let body = undated.to_string();
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");
    let bad = "{not json";
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(bad), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let array = "[1,2,3]";
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(array), array);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let valid = dm_message("msg-22", "hi");
    let (status, reply) = harness.post("/other", &harness.signed(&valid), &valid);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", chatsdk::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        chatsdk::WEBHOOK_PATH,
        harness.port,
        chatsdk::MAX_BODY_BYTES + 1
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
fn stranger_empty_nul_oversized_and_unknown_kind_or_scope_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let stranger = envelope("msg-30", "chat-1", None, "someone-else", None, "hi");
    let empty = dm_message("msg-31", "");
    let blank = dm_message("msg-32", "   ");
    let nul = dm_message("msg-33", "a\u{0}b");
    let oversized = dm_message("msg-34", &"x".repeat(chatsdk::MAX_PROMPT_BYTES + 1));
    let mut missing_id = envelope("msg-35", "chat-1", None, OWNER, None, "hi");
    missing_id.as_object_mut().expect("object").remove("id");
    let mut missing_author = envelope("msg-36", "chat-1", None, OWNER, None, "hi");
    missing_author
        .as_object_mut()
        .expect("object")
        .remove("author");
    let unknown_kind = envelope("msg-37", "chat-1", None, OWNER, Some("reaction"), "hi");
    let unknown_scope = envelope("msg-38", "chat-1", Some("thread"), OWNER, None, "hi");
    let bad_conversation = envelope("msg-39", "chat 1", None, OWNER, None, "hi");
    let decision_without_grammar =
        envelope("msg-40", "chat-1", None, OWNER, Some("decision"), "hello");
    let non_string_kind = serde_json::json!({
        "id": "msg-41",
        "conversation": "chat-1",
        "author": OWNER,
        "kind": 7,
        "text": "hi",
        "timestamp": STAMP,
    });
    for value in [
        stranger,
        serde_json::from_str(&empty).expect("json"),
        serde_json::from_str(&blank).expect("json"),
        serde_json::from_str(&nul).expect("json"),
        serde_json::from_str(&oversized).expect("json"),
        missing_id,
        missing_author,
        unknown_kind,
        unknown_scope,
        bad_conversation,
        decision_without_grammar,
        non_string_kind,
    ] {
        let body = value.to_string();
        let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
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
    let (status, reply) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let body = channel_message("msg-51", &deny);
    let (status, _) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let explicit = envelope("msg-52", "chat-1", None, OWNER, Some("decision"), &approve);
    let body = explicit.to_string();
    let (status, _) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let stranger = envelope("msg-53", "chat-1", None, "stranger", None, &approve);
    let body = stranger.to_string();
    let (status, _) = harness.post(chatsdk::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let malformed = dm_message("msg-54", "wisp-approve:not a qid");
    let (status, _) = harness.post(
        chatsdk::WEBHOOK_PATH,
        &harness.signed(&malformed),
        &malformed,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 3));
    let decisions = harness.sink.recorded_decisions();
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "chatsdk:msg-50")
        .expect("dm approval");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(first.answer, None);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::ChatSdk, Scope::Dm, "chat-1")
            .expect("key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "chatsdk:msg-51")
        .expect("channel deny");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(
        second.session_id,
        ConversationKey::new(Adapter::ChatSdk, Scope::Channel, "room-1")
            .expect("key")
            .session_id()
    );
    let third = decisions
        .iter()
        .find(|decision| decision.receipt == "chatsdk:msg-52")
        .expect("explicit decision kind");
    assert_eq!(third.qid, "q-9");
    assert!(third.allow);
    assert!(!decisions
        .iter()
        .any(|decision| decision.receipt == "chatsdk:msg-53"));
    assert!(harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "chatsdk:msg-54"));
    assert!(!harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "chatsdk:msg-50"));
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
    let clock: chatsdk::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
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
    let signature = sign::chatsdk_signature(SECRET, body.as_bytes());
    let headers = vec![("X-Wisp-Signature", signature)];
    let (status, reply) = http(port, "POST", chatsdk::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| {
        logs.lock()
            .expect("log lock")
            .iter()
            .any(|line| line.contains("chatsdk turn dropped: session busy"))
    }));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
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
