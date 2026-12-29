//! Microsoft Teams webhook adapter over a real loopback receiver:
//! `Authorization: HMAC <base64>` verification over the raw body, the
//! activity-timestamp replay window, personal/channel conversation scoping,
//! `<at>…</at>` mention gating, the owner gate, reply-keyword approval
//! decisions, and the failure table of `docs/design/channels-v3.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::sign;
use channels::teams::{self, Receiver, ReceiverConfig};
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const STAMP: &str = "2023-11-14T22:13:20Z";
const SECRET: &str = "dGVhbXMtc2VjcmV0";
const OWNER_AAD: &str = "aad-owner";
const OWNER_ID: &str = "29:owner";
const BOT_ID: &str = "28:bot";
const BOT_NAME: &str = "Wisp";
const CHANNEL_CONVERSATION: &str = "19:abc@thread.tacv2";
const PERSONAL_CONVERSATION: &str = "a:1personal@unq.gbl.spaces";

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
        let clock: teams::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER_AAD.to_string(),
            bot_name: BOT_NAME.to_string(),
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
        let signature = sign::teams_signature(SECRET, body.as_bytes()).expect("secret decodes");
        vec![("Authorization", format!("HMAC {signature}"))]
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

fn activity(
    id: &str,
    conversation_id: &str,
    conversation_type: &str,
    text: &str,
    from_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "message",
        "id": id,
        "timestamp": STAMP,
        "serviceUrl": "https://smba.trafficmanager.net/teams",
        "channelId": "msteams",
        "from": {"id": from_id, "aadObjectId": OWNER_AAD, "name": "Owner"},
        "recipient": {"id": BOT_ID, "name": BOT_NAME},
        "conversation": {
            "id": conversation_id,
            "conversationType": conversation_type,
            "tenantId": "tenant-1"
        },
        "channelData": {
            "tenant": {"id": "tenant-1"},
            "team": {"id": "team-1"},
            "channel": {"id": "channel-1"}
        },
        "text": text,
        "textFormat": "plain"
    })
}

fn personal_message(id: &str, text: &str) -> String {
    activity(id, PERSONAL_CONVERSATION, "personal", text, OWNER_ID).to_string()
}

fn channel_message(id: &str, text: &str) -> String {
    activity(id, CHANNEL_CONVERSATION, "channel", text, OWNER_ID).to_string()
}

#[test]
fn missing_or_wrong_signature_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = personal_message("act-1", "hello");
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let wrong = vec![("Authorization", "HMAC AAAA".to_string())];
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let malformed = vec![("Authorization", "Bearer token-value".to_string())];
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &malformed, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let empty = vec![("Authorization", String::new())];
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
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
fn a_non_base64_configured_secret_refuses_every_signature() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER_AAD.to_string(),
        bot_name: BOT_NAME.to_string(),
        secret: "not*base64*secret".to_string(),
        sink: RecordingSink::new(),
        log: None,
        now: Some(Arc::new(|| NOW)),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let body = personal_message("act-1", "hello");
    let headers = vec![("Authorization", "HMAC AAAA".to_string())];
    let (status, reply) = http(port, "POST", teams::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn a_personal_message_becomes_a_dm_turn_with_receipt_and_stripped_prompt() {
    let harness = Harness::start();
    let body = personal_message("act-1", "  <at>Wisp</at> run the tests  ");
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key =
        ConversationKey::new(Adapter::Teams, Scope::Dm, PERSONAL_CONVERSATION).expect("dm key");
    assert_eq!(
        turns[0].conversation,
        format!("teams:dm:{PERSONAL_CONVERSATION}")
    );
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "teams:act-1");
    assert_eq!(turns[0].prompt, "run the tests");
}

#[test]
fn a_channel_message_requires_a_mention_and_strips_it() {
    let harness = Harness::start();
    let quiet = channel_message("act-10", "hello everyone");
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&quiet), &quiet);
    assert_eq!(status, 200);
    let mentioned = channel_message("act-11", "<at>Wisp</at> hello channel");
    let (status, reply) =
        harness.post(teams::WEBHOOK_PATH, &harness.signed(&mentioned), &mentioned);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let plain = channel_message("act-12", "@wisp hello plain");
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&plain), &plain);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let boundary = channel_message("act-13", "@Wisp_extra not a mention");
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&boundary), &boundary);
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(60));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 2, "{turns:?}");
    let key =
        ConversationKey::new(Adapter::Teams, Scope::Channel, CHANNEL_CONVERSATION).expect("key");
    assert_eq!(
        turns[0].conversation,
        format!("teams:channel:{CHANNEL_CONVERSATION}")
    );
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "teams:act-11");
    assert_eq!(turns[0].prompt, "hello channel");
    assert_eq!(turns[1].receipt, "teams:act-12");
    assert_eq!(turns[1].prompt, "hello plain");
}

#[test]
fn stale_replay_bad_json_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let mut stale = activity("act-20", PERSONAL_CONVERSATION, "personal", "old", OWNER_ID);
    stale["timestamp"] = serde_json::json!("2023-11-14T22:00:00Z");
    let body = stale.to_string();
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let mut undated = activity("act-21", PERSONAL_CONVERSATION, "personal", "hi", OWNER_ID);
    undated.as_object_mut().expect("object").remove("timestamp");
    let body = undated.to_string();
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");
    let bad = "{not json";
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(bad), bad);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let valid = personal_message("act-22", "hi");
    let (status, reply) = harness.post("/other", &harness.signed(&valid), &valid);
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", teams::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        teams::WEBHOOK_PATH,
        harness.port,
        teams::MAX_BODY_BYTES + 1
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
fn stranger_self_bot_and_unmapped_activities_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let mut stranger = activity(
        "act-30",
        PERSONAL_CONVERSATION,
        "personal",
        "hi",
        "29:other",
    );
    stranger["from"]["aadObjectId"] = serde_json::json!("other-aad");
    let self_echo = activity(
        "act-31",
        PERSONAL_CONVERSATION,
        "personal",
        "bot noise",
        BOT_ID,
    );
    let non_message = serde_json::json!({
        "type": "conversationUpdate",
        "id": "act-32",
        "timestamp": STAMP,
        "conversation": {"id": PERSONAL_CONVERSATION, "conversationType": "personal"}
    });
    let empty = personal_message("act-33", "");
    let nul = personal_message("act-34", "a\u{0}b");
    let oversized = personal_message("act-35", &"x".repeat(teams::MAX_PROMPT_BYTES + 1));
    let mut missing_id = activity("act-36", PERSONAL_CONVERSATION, "personal", "hi", OWNER_ID);
    missing_id.as_object_mut().expect("object").remove("id");
    let mut unknown_kind = activity("act-37", PERSONAL_CONVERSATION, "bot", "hi", OWNER_ID);
    unknown_kind["conversation"]["conversationType"] = serde_json::json!("webchat");
    for value in [
        stranger,
        self_echo,
        non_message,
        serde_json::from_str(&empty).expect("json"),
        serde_json::from_str(&nul).expect("json"),
        serde_json::from_str(&oversized).expect("json"),
        missing_id,
        unknown_kind,
    ] {
        let body = value.to_string();
        let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
        assert_eq!(status, 200, "{reply}");
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn an_owner_reply_keyword_is_a_decision_and_strangers_are_dropped() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let deny = address::approval_custom_id("q-9", false).expect("a qid");
    let body = personal_message("act-40", &approve);
    let (status, reply) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let body = channel_message("act-41", &format!("<at>Wisp</at> {deny}"));
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let mut stranger = activity(
        "act-42",
        PERSONAL_CONVERSATION,
        "personal",
        &approve,
        "29:x",
    );
    stranger["from"]["aadObjectId"] = serde_json::json!("stranger-aad");
    let body = stranger.to_string();
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&body), &body);
    assert_eq!(status, 200);
    let malformed = personal_message("act-43", "wisp-approve:not a qid");
    let (status, _) = harness.post(teams::WEBHOOK_PATH, &harness.signed(&malformed), &malformed);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));
    let decisions = harness.sink.recorded_decisions();
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "teams:act-40")
        .expect("personal approval");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::Teams, Scope::Dm, PERSONAL_CONVERSATION)
            .expect("key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "teams:act-41")
        .expect("channel deny");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(
        second.session_id,
        ConversationKey::new(Adapter::Teams, Scope::Channel, CHANNEL_CONVERSATION)
            .expect("key")
            .session_id()
    );
    assert!(harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "teams:act-43"));
    assert!(!harness
        .sink
        .recorded_turns()
        .iter()
        .any(|turn| turn.receipt == "teams:act-40"));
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
    let clock: teams::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_id: OWNER_AAD.to_string(),
        bot_name: BOT_NAME.to_string(),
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
    let body = personal_message("act-50", "hi");
    let signature = sign::teams_signature(SECRET, body.as_bytes()).expect("secret decodes");
    let headers = vec![("Authorization", format!("HMAC {signature}"))];
    let (status, reply) = http(port, "POST", teams::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("teams turn dropped: session busy"))));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER_AAD.to_string(),
        bot_name: BOT_NAME.to_string(),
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
