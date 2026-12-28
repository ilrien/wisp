//! GitHub mention webhook adapter over a real loopback receiver:
//! `X-Hub-Signature-256` verification, issue and pull request review
//! comment mentions, the owner/bot/self gates, the comment-time replay
//! window, comment-reply approval decisions, and the failure table of
//! `docs/design/channels-v1.md`.
//!
//! Every request goes over `127.0.0.1` to an ephemeral port; there is no
//! external call and no DNS lookup.
mod common;

use std::io::{Read, Write};
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::github::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const SECRET: &str = "gh-secret";
const OWNER: &str = "owner";
const BOT: &str = "wisp-bot";
const CREATED_AT: &str = "2023-11-14T22:13:20Z";
const STALE_AT: &str = "2023-11-14T21:56:40Z";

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
        let clock: github::Clock = Arc::new(|| NOW);
        let config = ReceiverConfig {
            owner_id: OWNER.to_string(),
            bot_login: BOT.to_string(),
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

    fn signed(&self, event: &str, delivery: &str, body: &str) -> Vec<(&'static str, String)> {
        vec![
            (
                "X-Hub-Signature-256",
                sign::github_signature(SECRET, body.as_bytes()),
            ),
            ("X-GitHub-Event", event.to_string()),
            ("X-GitHub-Delivery", delivery.to_string()),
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

fn issue_comment(number: i64, login: &str, kind: &str, body: &str, created_at: &str) -> String {
    serde_json::json!({
        "action": "created",
        "issue": {"number": number},
        "comment": {
            "id": 55,
            "body": body,
            "user": {"login": login, "type": kind},
            "created_at": created_at
        },
        "repository": {"full_name": "owner/wisp"},
        "sender": {"login": login, "type": kind}
    })
    .to_string()
}

fn review_comment(number: i64, login: &str, kind: &str, body: &str, created_at: &str) -> String {
    serde_json::json!({
        "action": "created",
        "pull_request": {"number": number},
        "comment": {
            "id": 56,
            "body": body,
            "user": {"login": login, "type": kind},
            "created_at": created_at
        },
        "repository": {"full_name": "owner/wisp"},
        "sender": {"login": login, "type": kind}
    })
    .to_string()
}

#[test]
fn ping_is_acknowledged_and_signature_and_headers_are_gated() {
    let harness = Harness::start();
    let ping = r#"{"zen":"Keep it logically awesome."}"#;
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("ping", "delivery-ping", ping),
        ping,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");

    let body = issue_comment(42, OWNER, "User", "@wisp-bot hi", CREATED_AT);
    let unsigned = vec![
        ("X-GitHub-Event", "issue_comment".to_string()),
        ("X-GitHub-Delivery", "delivery-unsigned".to_string()),
    ];
    let (status, reply) = harness.post(github::WEBHOOK_PATH, &unsigned, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let wrong = vec![
        ("X-Hub-Signature-256", format!("sha256={}", "0".repeat(64))),
        ("X-GitHub-Event", "issue_comment".to_string()),
        ("X-GitHub-Delivery", "delivery-wrong".to_string()),
    ];
    let (status, reply) = harness.post(github::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let bad = "{not json";
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-bad", bad),
        bad,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");

    let valid_sig = vec![
        (
            "X-Hub-Signature-256",
            sign::github_signature(SECRET, body.as_bytes()),
        ),
        ("X-GitHub-Delivery", "delivery-no-event".to_string()),
    ];
    let (status, reply) = harness.post(github::WEBHOOK_PATH, &valid_sig, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("missing_event"), "{reply}");

    std::thread::sleep(std::time::Duration::from_millis(60));
    assert!(harness.sink.recorded_turns().is_empty());
    assert!(!harness
        .logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains(&"0".repeat(64))));
}

#[test]
fn an_issue_comment_mention_becomes_a_turn_on_the_repository_issue_session() {
    let harness = Harness::start();
    let body = issue_comment(42, OWNER, "User", "@wisp-bot run the tests", CREATED_AT);
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-1", &body),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key =
        ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42").expect("issue key");
    assert_eq!(turns[0].conversation, "github:channel:owner/wisp#42");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "github:delivery-1");
    assert_eq!(turns[0].prompt, "run the tests");
    assert_eq!(key.route(), "owner/wisp#42");
}

#[test]
fn a_pull_request_review_comment_mention_addresses_the_pull_request() {
    let harness = Harness::start();
    let body = review_comment(7, OWNER, "User", "@Wisp-Bot review this", CREATED_AT);
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("pull_request_review_comment", "delivery-2", &body),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_turns().is_empty()));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key =
        ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#7").expect("pull key");
    assert_eq!(turns[0].conversation, "github:channel:owner/wisp#7");
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "github:delivery-2");
    assert_eq!(turns[0].prompt, "review this");
}

#[test]
fn unmentioned_bot_self_stranger_and_edited_comments_are_dropped() {
    let harness = Harness::start();
    let unmentioned = issue_comment(42, OWNER, "User", "no mention here", CREATED_AT);
    let bot = issue_comment(42, OWNER, "Bot", "@wisp-bot bot comment", CREATED_AT);
    let self_comment = issue_comment(42, BOT, "User", "@wisp-bot self comment", CREATED_AT);
    let stranger = issue_comment(42, "stranger", "User", "@wisp-bot stranger", CREATED_AT);
    let no_repo_mention = review_comment(7, OWNER, "User", "plain review note", CREATED_AT);
    let mut edited: serde_json::Value = serde_json::from_str(&issue_comment(
        42,
        OWNER,
        "User",
        "@wisp-bot edited",
        CREATED_AT,
    ))
    .expect("payload");
    edited["action"] = serde_json::json!("edited");
    let edited = edited.to_string();
    let mut sender_bot: serde_json::Value = serde_json::from_str(&issue_comment(
        42,
        OWNER,
        "User",
        "@wisp-bot sender bot",
        CREATED_AT,
    ))
    .expect("payload");
    sender_bot["sender"]["type"] = serde_json::json!("Bot");
    let sender_bot = sender_bot.to_string();
    let push = serde_json::json!({
        "ref": "refs/heads/main",
        "repository": {"full_name": "owner/wisp"}
    })
    .to_string();
    let cases: [(&str, &str); 8] = [
        ("issue_comment", unmentioned.as_str()),
        ("issue_comment", bot.as_str()),
        ("issue_comment", self_comment.as_str()),
        ("issue_comment", stranger.as_str()),
        ("pull_request_review_comment", no_repo_mention.as_str()),
        ("issue_comment", edited.as_str()),
        ("issue_comment", sender_bot.as_str()),
        ("push", push.as_str()),
    ];
    for (index, (event, body)) in cases.into_iter().enumerate() {
        let delivery = format!("delivery-drop-{index}");
        let headers = harness.signed(event, &delivery, body);
        let (status, reply) = harness.post(github::WEBHOOK_PATH, &headers, body);
        assert_eq!(status, 200, "{event}: {reply}");
    }
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert!(harness.sink.recorded_turns().is_empty());
}

#[test]
fn stale_comment_bad_json_oversized_and_unknown_routes_are_refused() {
    let harness = Harness::start();
    let stale = issue_comment(42, OWNER, "User", "@wisp-bot old", STALE_AT);
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-stale", &stale),
        &stale,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");
    let bad = "{not json";
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-bad", bad),
        bad,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");
    let valid = issue_comment(42, OWNER, "User", "@wisp-bot hi", CREATED_AT);
    let (status, reply) = harness.post(
        "/other",
        &harness.signed("issue_comment", "delivery-route", &valid),
        &valid,
    );
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", github::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");
    let missing_delivery = vec![
        (
            "X-Hub-Signature-256",
            sign::github_signature(SECRET, valid.as_bytes()),
        ),
        ("X-GitHub-Event", "issue_comment".to_string()),
    ];
    let (status, reply) = harness.post(github::WEBHOOK_PATH, &missing_delivery, &valid);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("missing_delivery"), "{reply}");
    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        github::WEBHOOK_PATH,
        harness.port,
        github::MAX_BODY_BYTES + 1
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
fn a_comment_reply_with_the_approval_grammar_settles_the_park() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let deny = address::approval_custom_id("q-9", false).expect("a qid");
    let approve_body = issue_comment(
        42,
        OWNER,
        "User",
        &format!("@wisp-bot {approve}"),
        CREATED_AT,
    );
    let (status, reply) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-ap", &approve_body),
        &approve_body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));
    let deny_body = review_comment(7, OWNER, "User", &format!("@Wisp-Bot {deny}"), CREATED_AT);
    let (status, _) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("pull_request_review_comment", "delivery-deny", &deny_body),
        &deny_body,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));
    let stranger_body = issue_comment(
        42,
        "stranger",
        "User",
        &format!("@wisp-bot {approve}"),
        CREATED_AT,
    );
    let (status, _) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-stranger", &stranger_body),
        &stranger_body,
    );
    assert_eq!(status, 200);
    let foreign_body = issue_comment(
        42,
        OWNER,
        "User",
        "@wisp-bot wisp-approve:not a qid",
        CREATED_AT,
    );
    let (status, _) = harness.post(
        github::WEBHOOK_PATH,
        &harness.signed("issue_comment", "delivery-foreign", &foreign_body),
        &foreign_body,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    std::thread::sleep(std::time::Duration::from_millis(60));
    let decisions = harness.sink.recorded_decisions();
    assert_eq!(decisions.len(), 2, "{decisions:?}");
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "github:delivery-ap")
        .expect("approve decision");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(
        first.session_id,
        ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42")
            .expect("issue key")
            .session_id()
    );
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "github:delivery-deny")
        .expect("deny decision");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(
        second.session_id,
        ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#7")
            .expect("pull key")
            .session_id()
    );
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].prompt, "wisp-approve:not a qid");
    assert_eq!(turns[0].receipt, "github:delivery-foreign");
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
    let clock: github::Clock = Arc::new(|| NOW);
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_login: BOT.to_string(),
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
    let body = issue_comment(42, OWNER, "User", "@wisp-bot hi", CREATED_AT);
    let headers = vec![
        (
            "X-Hub-Signature-256",
            sign::github_signature(SECRET, body.as_bytes()),
        ),
        ("X-GitHub-Event", "issue_comment".to_string()),
        ("X-GitHub-Delivery", "delivery-fail".to_string()),
    ];
    let (status, reply) = http(port, "POST", github::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("github turn dropped: session busy"))));
    stop.store(true, Ordering::Relaxed);
    let _ = handle.join();
}

#[test]
fn the_config_debug_never_prints_the_secret_and_the_receiver_binds_loopback() {
    let receiver = Receiver::bind(0).expect("bind");
    let port = receiver.port().expect("port");
    let config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_login: BOT.to_string(),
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
