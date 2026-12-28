//! Linear webhook adapter over a real loopback receiver:
//! `Linear-Signature` verification, comment mention mapping, owner/actor/bot
//! gates, the signed `webhookTimestamp` replay window, comment-reply
//! approval decisions, and the failure table of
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
use channels::linear::{self, Receiver, ReceiverConfig};
use channels::sign;
use common::{wait_until, RecordingSink};

const NOW: u64 = 1_700_000_000;
const NOW_MS: u64 = NOW * 1000;
const SECRET: &str = "lin-secret";
const OWNER: &str = "user-1";
const BOT: &str = "wisp-bot";
const ISSUE_UUID: &str = "2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9";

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
        let clock: linear::Clock = Arc::new(|| NOW);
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

    fn signed(&self, event: &str, delivery: &str, body: &str) -> Vec<(&'static str, String)> {
        vec![
            (
                "Linear-Signature",
                sign::linear_signature(SECRET, body.as_bytes()),
            ),
            ("Linear-Event", event.to_string()),
            ("Linear-Delivery", delivery.to_string()),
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

fn comment(body: &str) -> serde_json::Value {
    serde_json::json!({
        "action": "create",
        "type": "Comment",
        "actor": {"id": OWNER, "type": "user", "name": "Owner"},
        "data": {
            "id": "77217de3-fb52-4dad-bb9a-b356beb93de8",
            "body": body,
            "userId": OWNER,
            "user": {"id": OWNER, "name": "Owner"},
            "issueId": ISSUE_UUID,
            "issue": {
                "id": ISSUE_UUID,
                "identifier": "ENG-123",
                "team": {"id": "team-1", "key": "ENG", "name": "Engineering"},
                "title": "Fix the build",
                "url": "https://linear.app/acme/issue/ENG-123/fix-the-build"
            }
        },
        "createdAt": "2023-11-14T22:13:20.000Z",
        "webhookTimestamp": NOW_MS,
        "webhookId": "000042e3-d123-4980-b49f-8e140eef9329"
    })
}

fn issue_key() -> ConversationKey {
    ConversationKey::new(
        Adapter::Linear,
        Scope::Channel,
        &format!("ENG/{ISSUE_UUID}"),
    )
    .expect("linear issue key")
}

#[test]
fn signature_event_and_delivery_headers_are_gated() {
    let harness = Harness::start();
    let body = comment("@wisp-bot hello").to_string();

    let no_signature = vec![
        ("Linear-Event", "Comment".to_string()),
        ("Linear-Delivery", "d-unsigned".to_string()),
    ];
    let (status, reply) = harness.post(linear::WEBHOOK_PATH, &no_signature, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("missing_signature"), "{reply}");

    let wrong = vec![
        ("Linear-Signature", "0".repeat(64)),
        ("Linear-Event", "Comment".to_string()),
        ("Linear-Delivery", "d-wrong".to_string()),
    ];
    let (status, reply) = harness.post(linear::WEBHOOK_PATH, &wrong, &body);
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("bad_signature"), "{reply}");

    let no_event = vec![
        (
            "Linear-Signature",
            sign::linear_signature(SECRET, body.as_bytes()),
        ),
        ("Linear-Delivery", "d-no-event".to_string()),
    ];
    let (status, reply) = harness.post(linear::WEBHOOK_PATH, &no_event, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("missing_event"), "{reply}");

    let malformed = "{not json";
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "d-json", malformed),
        malformed,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_json"), "{reply}");

    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "d-ok", &body),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");

    let no_delivery = vec![
        (
            "Linear-Signature",
            sign::linear_signature(SECRET, body.as_bytes()),
        ),
        ("Linear-Event", "Comment".to_string()),
    ];
    let (status, reply) = harness.post(linear::WEBHOOK_PATH, &no_delivery, &body);
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("missing_delivery"), "{reply}");

    let (status, reply) = http(harness.port, "POST", "/wrong/path", &[], "");
    assert_eq!(status, 404, "{reply}");
    assert!(reply.contains("unknown_route"), "{reply}");
    let (status, reply) = http(harness.port, "GET", linear::WEBHOOK_PATH, &[], "");
    assert_eq!(status, 405, "{reply}");
    assert!(reply.contains("method_not_allowed"), "{reply}");

    let raw = format!(
        "POST {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Length: {}\r\n\r\n",
        linear::WEBHOOK_PATH,
        harness.port,
        linear::MAX_BODY_BYTES + 1
    );
    let mut stream = TcpStream::connect(("127.0.0.1", harness.port)).expect("loopback connect");
    stream.write_all(raw.as_bytes()).expect("request writes");
    let mut text = String::new();
    let _ = stream.read_to_string(&mut text);
    assert!(text.starts_with("HTTP/1.1 413 "), "{text:?}");
    assert!(text.contains("payload_too_large"), "{text:?}");

    let empty_secret_config = ReceiverConfig {
        owner_id: OWNER.to_string(),
        bot_username: BOT.to_string(),
        secret: String::new(),
        sink: RecordingSink::new(),
        log: None,
        now: None,
    };
    let request = linear::Request {
        method: "POST".to_string(),
        path: linear::WEBHOOK_PATH.to_string(),
        headers: vec![
            ("Linear-Signature".to_string(), "anything".to_string()),
            ("Linear-Event".to_string(), "Comment".to_string()),
            ("Linear-Delivery".to_string(), "d-empty".to_string()),
        ],
        body: b"{}".to_vec(),
    };
    let reply = linear::route(&request, &empty_secret_config);
    assert_eq!(reply.status, 401, "{reply:?}");
    assert!(reply.body.contains("bad_signature"), "{reply:?}");

    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    std::thread::sleep(std::time::Duration::from_millis(60));
    assert_eq!(
        harness.sink.recorded_turns().len(),
        1,
        "gated requests never reach the sink"
    );
    assert!(harness.sink.recorded_decisions().is_empty());
}

#[test]
fn a_comment_mention_maps_to_the_issue_session_with_receipt_and_route() {
    let harness = Harness::start();
    let body = comment("@wisp-bot fix the build").to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-1", &body),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let turn = &turns[0];
    assert_eq!(
        turn.conversation,
        format!("linear:channel:ENG/{ISSUE_UUID}")
    );
    assert_eq!(turn.session_id, issue_key().session_id());
    assert_eq!(turn.receipt, "linear:delivery-1");
    assert_eq!(turn.prompt, "fix the build");
    assert_eq!(turn.prompt.len(), "fix the build".len(), "mention stripped");

    // Case-insensitive mention stripping with a token boundary.
    let mut case = comment("please @Wisp-Bot check this");
    case["webhookTimestamp"] = serde_json::json!(NOW_MS);
    let case_body = case.to_string();
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-2", &case_body),
        &case_body,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 2));
    assert_eq!(
        harness.sink.recorded_turns()[1].prompt,
        "please   check this"
    );

    // Non-Comment events and non-create actions are acknowledged and ignored.
    let issue_event = serde_json::json!({
        "action": "create",
        "type": "Issue",
        "webhookTimestamp": NOW_MS,
        "data": {"id": ISSUE_UUID}
    })
    .to_string();
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Issue", "delivery-issue", &issue_event),
        &issue_event,
    );
    assert_eq!(status, 200);
    let mut updated = comment("@wisp-bot should not run");
    updated["action"] = serde_json::json!("update");
    let updated_body = updated.to_string();
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-update", &updated_body),
        &updated_body,
    );
    assert_eq!(status, 200);
    std::thread::sleep(std::time::Duration::from_millis(80));
    assert_eq!(harness.sink.recorded_turns().len(), 2);
}

#[test]
fn strangers_bots_self_and_malformed_comments_are_dropped() {
    let harness = Harness::start();
    let mut cases: Vec<(&str, serde_json::Value)> = Vec::new();

    let mut stranger = comment("@wisp-bot hi");
    stranger["data"]["userId"] = serde_json::json!("stranger-2");
    stranger["data"]["user"]["id"] = serde_json::json!("stranger-2");
    stranger["actor"]["id"] = serde_json::json!("stranger-2");
    cases.push(("stranger", stranger));

    let mut actor_mismatch = comment("@wisp-bot hi");
    actor_mismatch["actor"]["id"] = serde_json::json!("stranger-2");
    cases.push(("actor mismatch", actor_mismatch));

    let mut integration_actor = comment("@wisp-bot hi");
    integration_actor["actor"]["type"] = serde_json::json!("integration");
    cases.push(("integration actor", integration_actor));

    let mut bot_actor = comment("@wisp-bot hi");
    bot_actor["data"]["botActor"] = serde_json::json!({"id": "bot-1"});
    cases.push(("bot actor", bot_actor));

    let mut external_user = comment("@wisp-bot hi");
    external_user["data"]["externalUser"] = serde_json::json!({"id": "ext-1"});
    cases.push(("external user", external_user));

    let mut self_name = comment("@wisp-bot hi");
    self_name["data"]["user"]["name"] = serde_json::json!(BOT);
    cases.push(("self name", self_name));

    let mut disagreeing_ids = comment("@wisp-bot hi");
    disagreeing_ids["data"]["userId"] = serde_json::json!("other-user");
    cases.push(("disagreeing ids", disagreeing_ids));

    cases.push(("unmentioned", comment("hello there")));
    cases.push(("mention only", comment("@wisp-bot")));
    cases.push(("email mention", comment("mail a@wisp-bot.example hi")));
    cases.push(("nul body", comment("@wisp-bot hi\u{0}")));
    cases.push((
        "oversized body",
        comment(&format!("@wisp-bot {}", "a".repeat(9000))),
    ));

    let mut no_identifier = comment("@wisp-bot hi");
    no_identifier["data"]["issue"]["identifier"] = serde_json::Value::Null;
    cases.push(("missing identifier", no_identifier));

    let mut bad_identifier = comment("@wisp-bot hi");
    bad_identifier["data"]["issue"]["identifier"] = serde_json::json!("ENG-0");
    cases.push(("zero issue number", bad_identifier));

    let mut bad_team = comment("@wisp-bot hi");
    bad_team["data"]["issue"]["identifier"] = serde_json::json!("ENG!-12");
    cases.push(("bad team", bad_team));

    let mut team_mismatch = comment("@wisp-bot hi");
    team_mismatch["data"]["issue"]["team"]["key"] = serde_json::json!("OTHER");
    cases.push(("team mismatch", team_mismatch));

    let mut bad_uuid = comment("@wisp-bot hi");
    bad_uuid["data"]["issueId"] = serde_json::json!("not-a-uuid");
    bad_uuid["data"]["issue"]["id"] = serde_json::json!("not-a-uuid");
    cases.push(("bad uuid", bad_uuid));

    let mut disagreeing_issue = comment("@wisp-bot hi");
    disagreeing_issue["data"]["issue"]["id"] =
        serde_json::json!("539068e2-ae88-4d09-bd75-22eb4a59612f");
    cases.push(("disagreeing issue ids", disagreeing_issue));

    for (index, (label, payload)) in cases.iter().enumerate() {
        let body = payload.to_string();
        let delivery = format!("delivery-drop-{index}");
        let (status, reply) = harness.post(
            linear::WEBHOOK_PATH,
            &harness.signed("Comment", &delivery, &body),
            &body,
        );
        assert_eq!(status, 200, "{label}: {reply}");
        assert_eq!(reply, "{\"ok\":true}", "{label}");
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    assert!(
        harness.sink.recorded_turns().is_empty(),
        "{:?}",
        harness.sink.recorded_turns()
    );
}

#[test]
fn stale_or_missing_webhook_timestamps_are_refused() {
    let harness = Harness::start();
    let mut stale = comment("@wisp-bot hi");
    stale["webhookTimestamp"] = serde_json::json!(NOW_MS - 61_000);
    let body = stale.to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-stale", &body),
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");

    let mut future = comment("@wisp-bot hi");
    future["webhookTimestamp"] = serde_json::json!(NOW_MS + 61_000);
    let body = future.to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-future", &body),
        &body,
    );
    assert_eq!(status, 401, "{reply}");
    assert!(reply.contains("stale_event"), "{reply}");

    let mut missing = comment("@wisp-bot hi");
    missing["webhookTimestamp"] = serde_json::Value::Null;
    let body = missing.to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-missing", &body),
        &body,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");

    let mut wrong_type = comment("@wisp-bot hi");
    wrong_type["webhookTimestamp"] = serde_json::json!("yesterday");
    let body = wrong_type.to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-type", &body),
        &body,
    );
    assert_eq!(status, 400, "{reply}");
    assert!(reply.contains("bad_payload"), "{reply}");

    let mut edge = comment("@wisp-bot right at the edge");
    edge["webhookTimestamp"] = serde_json::json!(NOW_MS + 60_000);
    let body = edge.to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-edge", &body),
        &body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));
    assert_eq!(
        harness.sink.recorded_turns()[0].receipt,
        "linear:delivery-edge"
    );
}

#[test]
fn a_comment_reply_with_the_approval_grammar_settles_the_park() {
    let harness = Harness::start();
    let approve = address::approval_custom_id("q-9", true).expect("a qid");
    let deny = address::approval_custom_id("q-9", false).expect("a qid");
    let approve_body = comment(&format!("@wisp-bot {approve}")).to_string();
    let (status, reply) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-ap", &approve_body),
        &approve_body,
    );
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| !harness.sink.recorded_decisions().is_empty()));

    let deny_body = comment(&format!("@Wisp-Bot {deny}")).to_string();
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-deny", &deny_body),
        &deny_body,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_decisions().len() == 2));

    let stranger_body = {
        let mut payload = comment(&format!("@wisp-bot {approve}"));
        payload["data"]["userId"] = serde_json::json!("stranger");
        payload["data"]["user"]["id"] = serde_json::json!("stranger");
        payload["actor"]["id"] = serde_json::json!("stranger");
        payload.to_string()
    };
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-stranger", &stranger_body),
        &stranger_body,
    );
    assert_eq!(status, 200);

    let foreign_body = comment("@wisp-bot wisp-approve:not a qid").to_string();
    let (status, _) = harness.post(
        linear::WEBHOOK_PATH,
        &harness.signed("Comment", "delivery-foreign", &foreign_body),
        &foreign_body,
    );
    assert_eq!(status, 200);
    assert!(wait_until(|| harness.sink.recorded_turns().len() == 1));

    let decisions = harness.sink.recorded_decisions();
    assert_eq!(decisions.len(), 2, "{decisions:?}");
    let first = decisions
        .iter()
        .find(|decision| decision.receipt == "linear:delivery-ap")
        .expect("approve decision");
    assert_eq!(first.qid, "q-9");
    assert!(first.allow);
    assert_eq!(first.session_id, issue_key().session_id());
    assert_eq!(first.answer, None);
    let second = decisions
        .iter()
        .find(|decision| decision.receipt == "linear:delivery-deny")
        .expect("deny decision");
    assert_eq!(second.qid, "q-9");
    assert!(!second.allow);
    assert_eq!(second.session_id, issue_key().session_id());

    let turns = harness.sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].prompt, "wisp-approve:not a qid");
    assert_eq!(turns[0].receipt, "linear:delivery-foreign");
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
    let clock: linear::Clock = Arc::new(|| NOW);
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
    let body = comment("@wisp-bot hi").to_string();
    let headers = vec![
        (
            "Linear-Signature",
            sign::linear_signature(SECRET, body.as_bytes()),
        ),
        ("Linear-Event", "Comment".to_string()),
        ("Linear-Delivery", "delivery-fail".to_string()),
    ];
    let (status, reply) = http(port, "POST", linear::WEBHOOK_PATH, &headers, &body);
    assert_eq!(status, 200, "{reply}");
    assert_eq!(reply, "{\"ok\":true}");
    assert!(wait_until(|| logs
        .lock()
        .expect("log lock")
        .iter()
        .any(|line| line.contains("linear turn dropped: session busy"))));

    let approve = address::approval_custom_id("q-fail", true).expect("a qid");
    let decision_body = comment(&format!("@wisp-bot {approve}")).to_string();
    let headers = vec![
        (
            "Linear-Signature",
            sign::linear_signature(SECRET, decision_body.as_bytes()),
        ),
        ("Linear-Event", "Comment".to_string()),
        ("Linear-Delivery", "delivery-fail-decision".to_string()),
    ];
    let (status, reply) = http(port, "POST", linear::WEBHOOK_PATH, &headers, &decision_body);
    assert_eq!(status, 200, "{reply}");
    assert!(wait_until(|| logs.lock().expect("log lock").iter().any(
        |line| line.contains("linear decision dropped: session busy")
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
    assert!(printed.contains(OWNER), "{printed}");
    let stream = TcpStream::connect(("127.0.0.1", port)).expect("loopback connects");
    drop(stream);
}
