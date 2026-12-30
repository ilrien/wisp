//! Recall.ai meeting webhook adapter over a real loopback receiver:
//! workspace verification-secret signature verification over the raw body,
//! the webhook timestamp window, meeting-scoped conversations, the owner
//! gate, finalized-transcript and chat-message mapping, partial-event and
//! duplicate filtering, approval-grammar decisions, and the failure table
//! of `docs/design/channels-v7.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::recall::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const STAMP: &str = "1700000000";
const OWNER: &str = "42";
const BOT: &str = "bot-1";

fn secret() -> String {
    format!("whsec_{}", sign::base64_encode(b"recall-shared-secret"))
}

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
        let clock: recall::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
            secret: secret(),
            sink: sink.clone(),
            log: Some(log),
            now: Some(clock),
            dedupe: Arc::new(recall::Dedupe::new()),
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

    fn signed(&self, id: &str, body: &str) -> Vec<(&'static str, String)> {
        signed_headers(&secret(), id, STAMP, body)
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
    secret: &str,
    id: &str,
    timestamp: &str,
    body: &str,
) -> Vec<(&'static str, String)> {
    let signature =
        sign::recall_signature(secret, id, timestamp, body.as_bytes()).expect("usable secret");
    vec![
        ("webhook-id", id.to_string()),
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

fn transcript_event(
    bot: &str,
    participant: serde_json::Value,
    text: &str,
    transcript_id: &str,
    start: f64,
) -> serde_json::Value {
    let words: Vec<serde_json::Value> = text
        .split(' ')
        .map(|word| {
            serde_json::json!({
                "text": word,
                "start_timestamp": {"relative": start},
                "end_timestamp": null
            })
        })
        .collect();
    serde_json::json!({
        "event": "transcript.data",
        "data": {
            "data": {
                "words": words,
                "language_code": "en",
                "participant": {
                    "id": participant,
                    "name": "Ada",
                    "is_host": true,
                    "platform": "zoom",
                    "extra_data": null,
                    "email": null
                }
            },
            "transcript": {"id": transcript_id, "metadata": {}},
            "recording": {"id": "recording-1", "metadata": {}},
            "bot": {"id": bot, "metadata": {}}
        }
    })
}

fn chat_event(
    bot: &str,
    participant: serde_json::Value,
    text: &str,
    to: Option<&str>,
    absolute: &str,
    relative: f64,
) -> serde_json::Value {
    let mut data = serde_json::json!({ "text": text });
    if let Some(to) = to {
        data["to"] = serde_json::json!(to);
    }
    serde_json::json!({
        "event": "participant_events.chat_message",
        "data": {
            "data": {
                "participant": {
                    "id": participant,
                    "name": "Ada",
                    "is_host": true,
                    "platform": "zoom",
                    "extra_data": null,
                    "email": null
                },
                "timestamp": { "absolute": absolute, "relative": relative },
                "data": data
            },
            "participant_events": {"id": "pe-1", "metadata": {}},
            "recording": {"id": "recording-1", "metadata": {}},
            "bot": {"id": bot, "metadata": {}}
        }
    })
}

fn owner() -> serde_json::Value {
    serde_json::json!(42)
}

fn config() -> ReceiverConfig {
    ReceiverConfig {
        owner_id: OWNER.to_string(),
        secret: secret(),
        sink: RecordingSink::new(),
        log: None,
        now: Some(Arc::new(|| NOW)),
        dedupe: Arc::new(recall::Dedupe::new()),
    }
}

#[test]
fn missing_or_wrong_signature_is_refused_without_delivery() {
    let harness = Harness::start();
    let body = transcript_event(BOT, owner(), "hello", "t-1", 1.0).to_string();
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &[], &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let wrong_secret = format!("whsec_{}", sign::base64_encode(b"other-secret"));
    let wrong = signed_headers(&wrong_secret, "msg-1", STAMP, &body);
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let malformed = vec![
        ("webhook-id", "msg-1".to_string()),
        ("webhook-timestamp", STAMP.to_string()),
        ("webhook-signature", "md5=deadbeef".to_string()),
    ];
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &malformed, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    let empty = vec![("webhook-signature", String::new())];
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &empty, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");
    let tampered = transcript_event(BOT, owner(), "tampered", "t-1", 1.0).to_string();
    let headers = harness.signed("msg-1", &body);
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &headers, &tampered);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(!harness
        .logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains(&secret())));
}

#[test]
fn an_empty_or_unusable_configured_secret_refuses_every_signature() {
    for configured in [String::new(), "not-a-whsec-secret".to_string()] {
        let receiver = Receiver::bind(0).expect("bind");
        let port = receiver.port().expect("port");
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
            secret: configured,
            sink: RecordingSink::new(),
            log: None,
            now: Some(Arc::new(|| NOW)),
            dedupe: Arc::new(recall::Dedupe::new()),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        let handle = std::thread::spawn(move || {
            let _ = receiver.serve(config, stop_c);
        });
        let body = transcript_event(BOT, owner(), "hello", "t-1", 1.0).to_string();
        let headers = vec![
            ("webhook-id", "msg-1".to_string()),
            ("webhook-timestamp", STAMP.to_string()),
            ("webhook-signature", "v1,AAAA".to_string()),
        ];
        let (status, reply) = http(port, "POST", recall::WEBHOOK_PATH, &headers, &body);
        assert_eq!(status, 401, "{reply}");
        assert!(reply.contains("bad_signature"), "{reply}");
        stop.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}

#[test]
fn legacy_svix_headers_verify_the_same_signature() {
    let harness = Harness::start();
    let body = transcript_event(BOT, owner(), "legacy hello", "t-1", 1.0).to_string();
    let signature =
        sign::recall_signature(&secret(), "msg-legacy", STAMP, body.as_bytes()).expect("signature");
    let headers = vec![
        ("svix-id", "msg-legacy".to_string()),
        ("svix-timestamp", STAMP.to_string()),
        ("svix-signature", format!("v1,{signature}")),
    ];
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1);
    assert_eq!(turns[0].conversation, "recall:meeting:bot-1");
}

#[test]
fn a_finalized_transcript_becomes_a_turn_with_a_derived_segment_receipt() {
    let harness = Harness::start();
    let event = transcript_event(BOT, owner(), "hello everyone", "t-1", 12.5);
    let body = event.to_string();
    let (status, reply) =
        harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-1", &body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Recall, Scope::Meeting, BOT).expect("recall key");
    assert_eq!(turns[0].conversation, "recall:meeting:bot-1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert!(
        turns[0].receipt.starts_with("recall:seg-"),
        "{:?}",
        turns[0].receipt
    );
    assert_eq!(turns[0].prompt, "hello everyone");
    let mapped = recall::event_turn(&event, &config()).expect("mapped");
    assert_eq!(mapped.receipt, turns[0].receipt);
}

#[test]
fn a_chat_message_becomes_a_turn_and_a_private_chat_is_dropped() {
    let harness = Harness::start();
    let public = chat_event(
        BOT,
        owner(),
        "hello bot",
        Some("everyone"),
        "2026-12-31T09:00:00Z",
        30.0,
    )
    .to_string();
    let (status, reply) = harness.post(
        recall::WEBHOOK_PATH,
        &harness.signed("msg-1", &public),
        &public,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns[0].conversation, "recall:meeting:bot-1");
    assert!(
        turns[0].receipt.starts_with("recall:chat-"),
        "{:?}",
        turns[0].receipt
    );
    assert_eq!(turns[0].prompt, "hello bot");

    let private = chat_event(
        BOT,
        owner(),
        "secret message",
        Some("Ada"),
        "2026-12-31T09:00:01Z",
        31.0,
    )
    .to_string();
    let (status, reply) = harness.post(
        recall::WEBHOOK_PATH,
        &harness.signed("msg-2", &private),
        &private,
    );
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(harness.sink.recorded_turns().len(), 1);
}

#[test]
fn partial_transcripts_status_and_participant_events_are_acknowledged_and_dropped() {
    let harness = Harness::start();
    let mut partial = transcript_event(BOT, owner(), "half", "t-1", 1.0);
    partial["event"] = serde_json::json!("transcript.partial_data");
    let status_event = serde_json::json!({
        "event": "bot.done",
        "data": {
            "data": {"code": "done", "sub_code": null, "updated_at": "2026-12-31T09:00:00Z"},
            "bot": {"id": BOT, "metadata": {}}
        }
    });
    let join_event = serde_json::json!({
        "event": "participant_events.join",
        "data": {
            "data": {
                "participant": {"id": 42, "name": "Ada", "is_host": true},
                "timestamp": {"absolute": "2026-12-31T09:00:00Z", "relative": 0.0},
                "data": null
            },
            "participant_events": {"id": "pe-0"},
            "bot": {"id": BOT}
        }
    });
    for (index, event) in [partial, status_event, join_event].iter().enumerate() {
        let body = event.to_string();
        let id = format!("msg-{index}");
        let (status, reply) =
            harness.post(recall::WEBHOOK_PATH, &harness.signed(&id, &body), &body);
        assert_eq!(status, 200, "{reply}");
    }
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(harness.sink.recorded_decisions().is_empty());
}

#[test]
fn a_duplicate_segment_is_deduped() {
    let harness = Harness::start();
    let body = transcript_event(BOT, owner(), "once only", "t-1", 3.0).to_string();
    let headers = harness.signed("msg-1", &body);
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let second = harness.signed("msg-2", &body);
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &second, &body);
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(harness.sink.recorded_turns().len(), 1);
}

#[test]
fn stranger_participants_are_dropped() {
    let harness = Harness::start();
    let body =
        transcript_event(BOT, serde_json::json!(99), "not the owner", "t-1", 1.0).to_string();
    let (status, reply) =
        harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-1", &body), &body);
    assert_eq!(status, 200, "{reply}");
    let chat = chat_event(
        BOT,
        serde_json::json!("99"),
        "stranger chat",
        Some("everyone"),
        "2026-12-31T09:00:00Z",
        5.0,
    )
    .to_string();
    let (status, reply) =
        harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-2", &chat), &chat);
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn stale_or_future_timestamps_are_refused() {
    let harness = Harness::start();
    let body = transcript_event(BOT, owner(), "hello", "t-1", 1.0).to_string();
    for stale in [format!("{}", NOW - 301), format!("{}", NOW + 301)] {
        let headers = signed_headers(&secret(), "msg-1", &stale, &body);
        let (status, reply) = harness.post(recall::WEBHOOK_PATH, &headers, &body);
        assert_eq!(status, 401, "{reply}");
        assert!(reply.contains("stale_event"), "{reply}");
    }
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn malformed_oversized_and_missing_header_requests_are_refused() {
    let harness = Harness::start();
    let (status, reply) = harness.post("/recall/other", &[], "");
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", recall::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");

    let body = "not-json";
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-1", body), body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let array = "[]";
    let (status, reply) =
        harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-2", array), array);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");

    let body = transcript_event(BOT, owner(), "hello", "t-1", 1.0).to_string();
    let signature =
        sign::recall_signature(&secret(), "msg-3", STAMP, body.as_bytes()).expect("signature");
    let missing_id = vec![
        ("webhook-timestamp", STAMP.to_string()),
        ("webhook-signature", format!("v1,{signature}")),
    ];
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &missing_id, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");
    let missing_timestamp = vec![
        ("webhook-id", "msg-3".to_string()),
        ("webhook-signature", format!("v1,{signature}")),
    ];
    let (status, reply) = harness.post(recall::WEBHOOK_PATH, &missing_timestamp, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");

    let oversized_prompt = "a".repeat(recall::MAX_PROMPT_BYTES + 10);
    let oversized_body = transcript_event(BOT, owner(), &oversized_prompt, "t-2", 1.0).to_string();
    let (status, reply) = harness.post(
        recall::WEBHOOK_PATH,
        &harness.signed("msg-4", &oversized_body),
        &oversized_body,
    );
    assert_eq!(status, 200, "{reply}");
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn an_oversized_declared_body_is_refused_with_413() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        secret: secret(),
        sink: RecordingSink::new(),
        log: None,
        now: Some(Arc::new(|| NOW)),
        dedupe: Arc::new(recall::Dedupe::new()),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let body = "{}";
    let headers = signed_headers(&secret(), "msg-1", STAMP, body);
    let request = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nwebhook-id: {}\r\nwebhook-timestamp: {}\r\nwebhook-signature: {}\r\nConnection: close\r\n\r\n{}",
        recall::WEBHOOK_PATH,
        recall::MAX_BODY_BYTES + 1,
        headers[0].1,
        headers[1].1,
        headers[2].1,
        body
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("connect");
    stream
        .set_read_timeout(Some(std::time::Duration::from_secs(5)))
        .expect("read deadline");
    stream.write_all(request.as_bytes()).expect("write");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read");
    assert!(response.starts_with("HTTP/1.1 413"), "{response:?}");
    assert!(response.contains("payload_too_large"), "{response:?}");
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn approval_grammar_on_owner_chat_is_a_decision_and_never_a_turn() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-7", true).expect("qid");
    let event = chat_event(
        BOT,
        owner(),
        &approve,
        Some("everyone"),
        "2026-12-31T09:00:00Z",
        10.0,
    );
    let body = event.to_string();
    let (status, reply) =
        harness.post(recall::WEBHOOK_PATH, &harness.signed("msg-1", &body), &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let decision = &harness.sink.recorded_decisions()[0];
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert!(decision.receipt.starts_with("recall:chat-"));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(recall::event_turn(&event, &config()).is_none());

    let spoken = transcript_event(BOT, owner(), &approve, "t-1", 1.0);
    assert!(recall::event_decision(&spoken, &config()).is_none());
    assert!(recall::event_turn(&spoken, &config()).is_some());

    let malformed = format!("{approve} extra");
    let malformed_event = chat_event(
        BOT,
        owner(),
        &malformed,
        Some("everyone"),
        "2026-12-31T09:00:01Z",
        11.0,
    );
    assert!(recall::event_decision(&malformed_event, &config()).is_none());
    assert!(recall::event_turn(&malformed_event, &config()).is_some());

    let mut stranger = event.clone();
    stranger["data"]["data"]["participant"]["id"] = serde_json::json!(99);
    assert!(recall::event_decision(&stranger, &config()).is_none());
}

#[test]
fn ack_is_written_before_a_failing_sink_and_the_failure_is_logged() {
    let sink = RecordingSink::failing("sink offline");
    let logs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let logs_c = logs.clone();
    let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(move |line: &str| {
        logs_c.lock().expect("log lock").push(line.to_string());
    });
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        secret: secret(),
        sink,
        log: Some(log),
        now: Some(Arc::new(|| NOW)),
        dedupe: Arc::new(recall::Dedupe::new()),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let body = transcript_event(BOT, owner(), "hello", "t-1", 1.0).to_string();
    let headers = signed_headers(&secret(), "msg-1", STAMP, &body);
    let (status, reply) = http(port, "POST", recall::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("recall turn dropped: sink offline"))));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn reply_routes_and_api_bases_are_validated() {
    assert_eq!(recall::parse_reply_route("bot-1").as_deref(), Some("bot-1"));
    for bad in ["", "a/b", "a?b", "a#b", "a b", "a\"b", "a\\b"] {
        assert_eq!(recall::parse_reply_route(bad), None, "{bad:?}");
    }
    assert!(recall::is_api_base("https://us-east-1.recall.ai/api/v1"));
    assert!(recall::is_api_base("http://127.0.0.1:8080/api/v1"));
    for bad in [
        "",
        "ftp://recall.test",
        "https://recall.test?x=1",
        "https://a b",
    ] {
        assert!(!recall::is_api_base(bad), "{bad:?}");
    }
}

#[test]
fn config_debug_never_prints_the_secret() {
    let config = config();
    let printed = format!("{config:?}");
    assert!(printed.contains(OWNER), "{printed}");
    assert!(!printed.contains(&secret()), "{printed}");
}
