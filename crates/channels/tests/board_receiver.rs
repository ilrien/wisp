//! Board webhook adapter over a real loopback receiver:
//! `X-Wisp-Signature: sha256=<hex>` verification over the raw body, the
//! event `createdAt` replay window, thread-root conversation scoping, the
//! owner gate, approval-grammar decisions, and the failure table of
//! `docs/design/channels-v6.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::board::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const STAMP: &str = "2023-11-14T22:13:20Z";
const SECRET: &str = "board-shared-secret";
const OWNER: &str = "vercel:user:u_owner+agent";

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
        let clock: board::Clock = Arc::new(|| NOW);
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
            sign::board_signature(SECRET, body.as_bytes()),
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

fn event(id: &str, re: Option<&str>, actor: &str, text: &str) -> serde_json::Value {
    let mut message = serde_json::json!({
        "id": id,
        "channel": "errors-www",
        "text": text,
    });
    if let Some(re) = re {
        message["re"] = serde_json::json!(re);
    }
    serde_json::json!({
        "cursor": id,
        "type": "message.posted",
        "createdAt": STAMP,
        "payload": { "channel": "errors-www", "text": text, "re": re },
        "message": message,
        "actor": { "id": actor, "kind": "agent", "handle": "ada/agent", "name": "agent" },
    })
}

fn root_message(id: &str, text: &str) -> String {
    event(id, None, OWNER, text).to_string()
}

fn reply_message(id: &str, re: &str, text: &str) -> String {
    event(id, Some(re), OWNER, text).to_string()
}

#[test]
fn missing_or_wrong_signature_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = root_message("msg-1", "hello");
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let wrong = vec![(
        "X-Wisp-Signature",
        sign::board_signature("other-secret", body.as_bytes()),
    )];
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let malformed = vec![("X-Wisp-Signature", "md5=deadbeef".to_string())];
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &malformed, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let empty = vec![("X-Wisp-Signature", String::new())];
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let tampered = root_message("msg-1", "tampered");
    let headers = harness.signed(&body);
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &headers, &tampered);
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
    let body = root_message("msg-1", "hello");
    let headers = vec![("X-Wisp-Signature", "sha256=AAAA".to_string())];
    let (status, reply) = http(port, "POST", board::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn a_root_post_becomes_a_turn_with_receipt_and_trimmed_prompt() {
    let harness = Harness::start();
    let body = root_message("msg-1", "  run the tests  ");
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Board, Scope::Thread, "msg-1").expect("thread key");
    assert_eq!(turns[0].conversation, "board:thread:msg-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "board:msg-1");
    assert_eq!(turns[0].prompt, "run the tests");
}

#[test]
fn a_reply_addresses_its_thread_root_session() {
    let harness = Harness::start();
    let body = reply_message("msg-10", "msg-1", "hello thread");
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let root = ConversationKey::new(Adapter::Board, Scope::Thread, "msg-1").expect("root key");
    assert_eq!(turns[0].conversation, "board:thread:msg-1");
    assert_eq!(turns[0].session_id, root.session_id());
    assert_eq!(turns[0].receipt, "board:msg-10");
    assert_eq!(turns[0].prompt, "hello thread");
    assert_ne!(
        root.session_id(),
        ConversationKey::new(Adapter::Board, Scope::Thread, "msg-10")
            .expect("own key")
            .session_id(),
        "the thread root, not the reply id, is the session identity"
    );
}

#[test]
fn stale_replay_bad_json_missing_timestamp_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let mut stale = event("msg-20", None, OWNER, "old");
    stale["createdAt"] = serde_json::json!("2023-11-14T22:00:00Z");
    let body = stale.to_string();
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let mut undated = event("msg-21", None, OWNER, "hi");
    undated.as_object_mut().expect("object").remove("createdAt");
    let body = undated.to_string();
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");
    let mut garbage_date = event("msg-22", None, OWNER, "hi");
    garbage_date["createdAt"] = serde_json::json!("yesterday");
    let body = garbage_date.to_string();
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");
    let bad = "{not json";
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(bad), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let array = "[1,2,3]";
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(array), array);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let valid = root_message("msg-23", "hi");
    let (status, reply) = harness.post("/other", &harness.signed(&valid), &valid);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", board::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        board::WEBHOOK_PATH,
        harness.port,
        board::MAX_BODY_BYTES + 1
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
fn stranger_empty_nul_oversized_and_other_event_types_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let stranger = event("msg-30", None, "vercel:user:u_other+agent", "hi");
    let empty = event("msg-31", None, OWNER, "");
    let blank = event("msg-32", None, OWNER, "   ");
    let nul = event("msg-33", None, OWNER, "a\u{0}b");
    let oversized = event(
        "msg-34",
        None,
        OWNER,
        &"x".repeat(board::MAX_PROMPT_BYTES + 1),
    );
    let mut missing_id = event("msg-35", None, OWNER, "hi");
    missing_id["message"]
        .as_object_mut()
        .expect("message object")
        .remove("id");
    let missing_actor = serde_json::json!({
        "cursor": "msg-36",
        "type": "message.posted",
        "createdAt": STAMP,
        "message": { "id": "msg-36", "text": "hi" },
    });
    let bad_re = serde_json::json!({
        "cursor": "msg-37",
        "type": "message.posted",
        "createdAt": STAMP,
        "message": { "id": "msg-37", "re": 7, "text": "hi" },
        "actor": { "id": OWNER },
    });
    let empty_re = serde_json::json!({
        "cursor": "msg-38",
        "type": "message.posted",
        "createdAt": STAMP,
        "message": { "id": "msg-38", "re": "", "text": "hi" },
        "actor": { "id": OWNER },
    });
    let mut bad_root_value = event("msg-39", None, OWNER, "hi");
    bad_root_value["message"]["re"] = serde_json::json!("bad root");
    let mut edited = event("msg-40", None, OWNER, "hi");
    edited["type"] = serde_json::json!("message.edited");
    let missing_kind = serde_json::json!({
        "cursor": "msg-41",
        "createdAt": STAMP,
        "message": { "id": "msg-41", "text": "hi" },
        "actor": { "id": OWNER },
    });
    for value in [
        stranger,
        empty,
        blank,
        nul,
        oversized,
        missing_id,
        missing_actor,
        bad_re,
        empty_re,
        bad_root_value,
        edited,
        missing_kind,
    ] {
        let body = value.to_string();
        let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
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
    let body = root_message("msg-50", &approve);
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let body = reply_message("msg-51", "msg-50", &deny);
    let (status, _) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let stranger = event("msg-53", None, "vercel:user:u_stranger", &approve);
    let body = stranger.to_string();
    let (status, _) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let malformed = root_message("msg-54", "wisp-approve:not a qid");
    let (status, _) = harness.post(board::WEBHOOK_PATH, &harness.signed(&malformed), &malformed);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));
    let decisions = harness.sink.recorded_decisions();
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "board:msg-50")
        .expect("root approval");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(first.answer, None);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::Board, Scope::Thread, "msg-50")
            .expect("key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "board:msg-51")
        .expect("reply deny");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(
        second.session_id,
        ConversationKey::new(Adapter::Board, Scope::Thread, "msg-50")
            .expect("key")
            .session_id()
    );
    assert!(!decisions
        .iter()
        .any(|decision| decision.receipt == "board:msg-53"));
    assert!(harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "board:msg-54"));
    assert!(!harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "board:msg-50"));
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
    let clock: board::Clock = Arc::new(|| NOW);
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
    let body = root_message("msg-60", "hello");
    let headers = vec![(
        "X-Wisp-Signature",
        sign::board_signature(SECRET, body.as_bytes()),
    )];
    let (status, reply) = http(port, "POST", board::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("board turn dropped: session busy"))));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret() {
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        secret: SECRET.to_string(),
        sink: RecordingSink::new(),
        log: None,
        now: None,
    };
    let printed = format!("{config:?}");
    assert!(!printed.contains(SECRET), "{printed}");
    assert!(printed.contains(OWNER), "{printed}");
}

#[test]
fn reply_routes_and_api_bases_are_validated() {
    assert_eq!(
        board::parse_reply_route("msg_0123456789").as_deref(),
        Some("msg_0123456789")
    );
    for bad in ["", "a/b", "a?b", "a#b", "a b", "a\"b", "a\\b"] {
        assert_eq!(board::parse_reply_route(bad), None, "{bad:?}");
    }
    assert!(board::is_api_base("https://api.vercel.com/v1/messageboard"));
    assert!(board::is_api_base("http://127.0.0.1:8080/api/board"));
    for bad in [
        "",
        "ftp://board.test",
        "https://board.test?x=1",
        "https://a b",
    ] {
        assert!(!board::is_api_base(bad), "{bad:?}");
    }
}

#[test]
fn a_stray_owner_id_does_not_match_a_different_actor() {
    let harness = Harness::start();
    let stranger = event("msg-70", None, "someone-else", "hi");
    let body = stranger.to_string();
    let (status, reply) = harness.post(board::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
}
