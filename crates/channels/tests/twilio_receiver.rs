//! Twilio SMS webhook adapter over a real loopback receiver:
//! `X-Twilio-Signature` (HMAC-SHA1 over the configured URL and sorted form
//! parameters), form decoding, owner-phone gating, `MessageSid` replay
//! suppression, approval keywords, and the failure table of
//! `docs/design/channels-v2.md`.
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
use channels::twilio::{self, Receiver, ReceiverConfig, ReplayCache};
use common::{wait_until, RecordingSink};

const AUTH_TOKEN: &str = "twilio-auth-token";
const OWNER_PHONE: &str = "+15550001111";
const TWILIO_NUMBER: &str = "+15552223333";
const SID: &str = "SM0123456789abcdef0123456789abcdef";

struct Harness {
    port: u16,
    webhook_url: String,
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
        let webhook_url = format!("http://127.0.0.1:{port}{}", twilio::WEBHOOK_PATH);
        let config = ReceiverConfig {
            owner_phone: OWNER_PHONE.to_string(),
            auth_token: AUTH_TOKEN.to_string(),
            webhook_url: webhook_url.clone(),
            sink: sink.clone(),
            log: Some(log),
            replay: ReplayCache::default(),
        };
        let stop = Arc::new(AtomicBool::new(false));
        let stop_c = stop.clone();
        let handle = std::thread::spawn(move || {
            let _ = receiver.serve(config, stop_c);
        });
        Self {
            port,
            webhook_url,
            stop,
            sink,
            logs,
            handle: Some(handle),
        }
    }

    fn post_signed(&self, pairs: &[(String, String)]) -> (u16, String) {
        let body = encoded(pairs);
        let signature = sign::twilio_signature(AUTH_TOKEN, &self.webhook_url, pairs);
        let headers = form_headers(&signature);
        http(self.port, "POST", twilio::WEBHOOK_PATH, &headers, &body)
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

fn encoded(pairs: &[(String, String)]) -> String {
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    channels::http::form_encode_pairs(&refs)
}

fn form_headers(signature: &str) -> Vec<(&'static str, String)> {
    vec![
        (
            "Content-Type",
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("X-Twilio-Signature", signature.to_string()),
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

fn sms(sid: &str, body: &str) -> Vec<(String, String)> {
    vec![
        ("MessageSid".to_string(), sid.to_string()),
        (
            "AccountSid".to_string(),
            concat!("AC", "0123456789abcdef", "0123456789abcdef").to_string(),
        ),
        (
            "MessagingServiceSid".to_string(),
            "MG0123456789abcdef0123456789abcdef".to_string(),
        ),
        ("From".to_string(), OWNER_PHONE.to_string()),
        ("To".to_string(), TWILIO_NUMBER.to_string()),
        ("Body".to_string(), body.to_string()),
        ("NumSegments".to_string(), "1".to_string()),
    ]
}

fn conversation_key() -> ConversationKey {
    ConversationKey::new(
        Adapter::Twilio,
        Scope::Dm,
        &format!("{OWNER_PHONE}.{TWILIO_NUMBER}"),
    )
    .expect("twilio dm key")
}

#[test]
fn signature_content_type_form_and_route_are_gated() {
    let harness = Harness::start();
    let pairs = sms(SID, "hello wisp");
    let body = encoded(&pairs);
    let signature = sign::twilio_signature(AUTH_TOKEN, &harness.webhook_url, &pairs);

    let no_signature = vec![(
        "Content-Type",
        "application/x-www-form-urlencoded".to_string(),
    )];
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &no_signature,
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let wrong = form_headers("AAAA");
    let (status, reply) = http(harness.port, "POST", twilio::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let wrong_content = vec![
        ("Content-Type", "application/json".to_string()),
        ("X-Twilio-Signature", signature.clone()),
    ];
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &wrong_content,
        &body,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_content_type"), "{reply}");

    let no_content_type = vec![("X-Twilio-Signature", signature.clone())];
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &no_content_type,
        &body,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_content_type"), "{reply}");

    let malformed_headers = vec![
        (
            "Content-Type",
            "application/x-www-form-urlencoded".to_string(),
        ),
        ("X-Twilio-Signature", "AAAA".to_string()),
    ];
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &malformed_headers,
        "Body=%",
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_form"), "{reply}");

    let duplicates =
        "From=%2B15550001111&From=%2B15550001111&To=%2B15552223333&Body=hi&MessageSid=SM1";
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &malformed_headers,
        duplicates,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_form"), "{reply}");

    // A valid signed form maps and reaches the sink.
    let (status, reply) = harness.post_signed(&pairs);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));

    // A query string on the request path is accepted; the configured URL
    // remains the signature base.
    let mut query_pairs = sms("SM1123456789abcdef0123456789abcdef", "with query");
    query_pairs[5].1 = "with query".to_string();
    let query_body = encoded(&query_pairs);
    let query_signature = sign::twilio_signature(AUTH_TOKEN, &harness.webhook_url, &query_pairs);
    let query_headers = form_headers(&query_signature);
    let (status, reply) = http(
        harness.port,
        "POST",
        "/twilio/webhook?bodySHA256=abc",
        &query_headers,
        &query_body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));

    // Every received parameter is in the signature base: changing an extra
    // parameter while keeping the old signature is refused, re-signing works.
    let mut changed = sms("SM2123456789abcdef0123456789abcdef", "changed extra");
    let mut old_signature_pairs = changed.clone();
    old_signature_pairs[6].1 = "2".to_string();
    let old_signature =
        sign::twilio_signature(AUTH_TOKEN, &harness.webhook_url, &old_signature_pairs);
    let changed_body = encoded(&changed);
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &form_headers(&old_signature),
        &changed_body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");
    changed[6].1 = "2".to_string();
    let (status, reply) = harness.post_signed(&changed);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 3));

    // A signature computed over a different webhook URL is refused.
    let wrong_url_signature = sign::twilio_signature(
        AUTH_TOKEN,
        "https://example.test/twilio/webhook",
        &sms("SM3123456789abcdef0123456789abcdef", "wrong url"),
    );
    let wrong_url_pairs = sms("SM3123456789abcdef0123456789abcdef", "wrong url");
    let (status, reply) = http(
        harness.port,
        "POST",
        twilio::WEBHOOK_PATH,
        &form_headers(&wrong_url_signature),
        &encoded(&wrong_url_pairs),
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let (status, reply) = http(harness.port, "POST", "/wrong/path", &form_headers("x"), "");
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(
        harness.port,
        "GET",
        twilio::WEBHOOK_PATH,
        &form_headers("x"),
        "",
    );
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");

    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        twilio::WEBHOOK_PATH,
        harness.port,
        twilio::MAX_BODY_BYTES + 1
    );
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).expect("loopback connect");
    stream.write_all(raw.as_bytes()).expect("request writes");
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    assert!(text.starts_with("HTTP/1.1 413 "), "{text:?}");
    assert!(text.contains("payload_too_large"), "{text:?}");

    let empty_token_config = ReceiverConfig {
        owner_phone: OWNER_PHONE.to_string(),
        auth_token: String::new(),
        webhook_url: harness.webhook_url.clone(),
        sink: RecordingSink::new(),
        log: None,
        replay: ReplayCache::default(),
    };
    let request = twilio::Request {
        method: "POST".to_string(),
        path: twilio::WEBHOOK_PATH.to_string(),
        headers: vec![
            (
                "Content-Type".to_string(),
                "application/x-www-form-urlencoded".to_string(),
            ),
            ("X-Twilio-Signature".to_string(), "anything".to_string()),
        ],
        body: encoded(&sms(SID, "empty token")).into_bytes(),
    };
    let reply = twilio::route(&request, &empty_token_config);
    assert_eq!(reply.status, 401, "{reply:?}");
    assert!(reply.body.contains("bad_signature"), "{reply:?}");
}

#[test]
fn an_owner_sms_maps_to_the_from_to_conversation_with_receipt_and_prompt() {
    let harness = Harness::start();
    let pairs = sms(SID, "  hello wisp  ");
    let (status, reply) = harness.post_signed(&pairs);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let turns = harness.sink.recorded_turns();
    let turn = &turns[0];
    assert_eq!(
        turn.conversation,
        format!("twilio:dm:{OWNER_PHONE}.{TWILIO_NUMBER}")
    );
    assert_eq!(turn.session_id, conversation_key().session_id());
    assert_eq!(turn.receipt, format!("twilio:{SID}"));
    assert_eq!(turn.prompt, "hello wisp");

    let other = "+15559998888";
    let mut second = sms("SM4123456789abcdef0123456789abcdef", "other line");
    second[4].1 = other.to_string();
    let (status, reply) = harness.post_signed(&second);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    let turns = harness.sink.recorded_turns();
    assert_eq!(
        turns[1].conversation,
        format!("twilio:dm:{OWNER_PHONE}.{other}")
    );
    assert_ne!(turns[1].session_id, turn.session_id);
    assert_eq!(turns[1].prompt, "other line");
}

#[test]
fn strangers_invalid_numbers_and_unusable_sms_are_dropped() {
    let harness = Harness::start();
    let mut cases: Vec<(&str, Vec<(String, String)>)> = Vec::new();

    let mut stranger = sms("SM5123456789abcdef0123456789abcdef", "hi");
    stranger[3].1 = "+15559990000".to_string();
    cases.push(("stranger", stranger));

    let mut bad_from = sms("SM6123456789abcdef0123456789abcdef", "hi");
    bad_from[3].1 = "15550001111".to_string();
    cases.push(("non-e164 from", bad_from));

    let mut bad_to = sms("SM7123456789abcdef0123456789abcdef", "hi");
    bad_to[4].1 = "not-a-number".to_string();
    cases.push(("bad to", bad_to));

    let mut status_callback = sms("SM8123456789abcdef0123456789abcdef", "hi");
    status_callback.retain(|(name, _)| name != "Body");
    cases.push(("status callback without body", status_callback));

    let mut missing_sid = sms("SM9123456789abcdef0123456789abcdef", "hi");
    missing_sid.retain(|(name, _)| name != "MessageSid");
    cases.push(("missing message sid", missing_sid));

    let mut bad_sid = sms("SM 1", "hi");
    bad_sid[0].1 = "SM 1".to_string();
    cases.push(("unusable sid", bad_sid));

    cases.push(("empty body", sms("SMa123456789abcdef0123456789abcdef", "")));
    cases.push((
        "whitespace body",
        sms("SMb123456789abcdef0123456789abcdef", "   \t  "),
    ));
    cases.push((
        "nul body",
        sms("SMc123456789abcdef0123456789abcdef", "hi\u{0}"),
    ));
    let oversized = format!("hi {}", "a".repeat(9000));
    cases.push((
        "oversized body",
        sms("SMd123456789abcdef0123456789abcdef", &oversized),
    ));
    let mut stranger_approval = sms("SMe123456789abcdef0123456789abcdef", "wisp-approve:q-1");
    stranger_approval[3].1 = "+15559990000".to_string();
    cases.push(("stranger approval", stranger_approval));

    for (label, pairs) in &cases {
        let (status, reply) = harness.post_signed(pairs);
        assert_eq!(status, 200, "{label}: {reply}");
        assert_eq!(reply, "{\"ok\":true}", "{label}");
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        harness.sink.recorded_turns().is_empty(),
        "{:?}",
        harness.sink.recorded_turns()
    );
    assert!(harness.sink.recorded_decisions().is_empty());
}

#[test]
fn a_replayed_signed_sms_is_acknowledged_once_and_dropped() {
    let harness = Harness::start();
    let pairs = sms(SID, "hello once");
    let (status, reply) = harness.post_signed(&pairs);
    assert_eq!(status, 200, "{reply}");
    let (status, reply) = harness.post_signed(&pairs);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(harness.sink.recorded_turns().len(), 1, "replay dropped");

    let second = sms("SMf123456789abcdef0123456789abcdef", "hello twice");
    let (status, _) = harness.post_signed(&second);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));

    let cache = ReplayCache::new(2);
    assert!(cache.accept("a"));
    assert!(!cache.accept("a"));
    assert!(cache.accept("b"));
    assert!(cache.accept("c"));
    assert!(cache.accept("a"), "the oldest entry was evicted");
    assert!(!cache.accept("c"));
    assert_eq!(cache.capacity(), 2);
}

#[test]
fn an_sms_approval_keyword_settles_the_park() {
    let harness = Harness::start();
    let approve = sms(SID, "  wisp-approve:q-9  ");
    let (status, reply) = harness.post_signed(&approve);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));

    let deny_sid = "SM1023456789abcdef0123456789abcdef";
    let deny = sms(deny_sid, "wisp-deny:q-9");
    let (status, _) = harness.post_signed(&deny);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));

    let stranger_sid = "SM1123456789abcdef0123456789abcdef";
    let mut stranger = sms(stranger_sid, "wisp-approve:q-9");
    stranger[3].1 = "+15559990000".to_string();
    let (status, _) = harness.post_signed(&stranger);
    assert_eq!(status, 200);

    let malformed = sms(
        "SM1223456789abcdef0123456789abcdef",
        "wisp-approve:not a qid",
    );
    let (status, _) = harness.post_signed(&malformed);
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));

    let decisions = harness.sink.recorded_decisions();
    assert_eq!(decisions.len(), 2, "{decisions:?}");
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == format!("twilio:{SID}"))
        .expect("approve decision");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(first.session_id, conversation_key().session_id());
    assert_eq!(first.answer, None);
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == format!("twilio:{deny_sid}"))
        .expect("deny decision");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(second.session_id, conversation_key().session_id());

    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].prompt, "wisp-approve:not a qid");
    assert_eq!(
        turns[0].receipt,
        "twilio:SM1223456789abcdef0123456789abcdef"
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
    let webhook_url = format!("http://127.0.0.1:{port}{}", twilio::WEBHOOK_PATH);
    let config = ReceiverConfig {
        owner_phone: OWNER_PHONE.to_string(),
        auth_token: AUTH_TOKEN.to_string(),
        webhook_url: webhook_url.clone(),
        sink,
        log: Some(log),
        replay: ReplayCache::default(),
    };
    let stop = Arc::new(AtomicBool::new(false));
    let stop_c = stop.clone();
    let handle = std::thread::spawn(move || {
        let _ = receiver.serve(config, stop_c);
    });
    let pairs = sms(SID, "hi");
    let body = encoded(&pairs);
    let signature = sign::twilio_signature(AUTH_TOKEN, &webhook_url, &pairs);
    let (status, reply) = http(
        port,
        "POST",
        twilio::WEBHOOK_PATH,
        &form_headers(&signature),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("twilio turn dropped: session busy"))));

    let decision_sid = "SM1323456789abcdef0123456789abcdef";
    let decision_pairs = sms(decision_sid, "wisp-approve:q-fail");
    let decision_body = encoded(&decision_pairs);
    let decision_signature = sign::twilio_signature(AUTH_TOKEN, &webhook_url, &decision_pairs);
    let (status, reply) = http(
        port,
        "POST",
        twilio::WEBHOOK_PATH,
        &form_headers(&decision_signature),
        &decision_body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| logs.lock().expect("log lock").iter().any(
        |line| line.contains("twilio decision dropped: session busy")
    )));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_auth_token_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_phone: OWNER_PHONE.to_string(),
        auth_token: AUTH_TOKEN.to_string(),
        webhook_url: format!("http://127.0.0.1:{port}{}", twilio::WEBHOOK_PATH),
        sink: RecordingSink::new(),
        log: None,
        replay: ReplayCache::default(),
    };
    let printed = format!("{config:?}");
    assert!(!printed.contains(AUTH_TOKEN), "{printed}");
    assert!(printed.contains(OWNER_PHONE), "{printed}");
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connects");
    drop(stream);
}
