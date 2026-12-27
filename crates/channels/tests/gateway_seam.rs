//! Gateway loop seam: resume after a retryable close, portal-error stop,
//! heartbeat and identify, and the sink's behavior on a failed delivery.
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use channels::gateway::{self, SeamOpts};
use common::{wait_until, EnvGuard, RecordingSink, ScriptedGateway};

fn opts(sink: Arc<RecordingSink>, gateway: &Arc<ScriptedGateway>) -> SeamOpts {
    SeamOpts {
        token_env: "DISCORD_SEAM_TOKEN_LOOP".to_string(),
        owner_id: "own".to_string(),
        bot_id: "B0".to_string(),
        gateway_url: Some("wss://fake.test".to_string()),
        log: None,
        open: Some(gateway.opener()),
        fetch_channel_type: None,
        sink,
    }
}

fn message(id: &str, channel: &str) -> String {
    serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 9,
        "d": {
            "id": id, "channel_id": channel,
            "author": {"id": "own", "bot": false},
            "content": "after resume",
            "channel": {"type": 1}
        }
    })
    .to_string()
}

#[test]
fn a_retryable_close_reconnects_and_resumes_with_the_session_and_sequence() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_LOOP", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    // Connection 1: hello, READY with a session id and a sequence, then
    // the stream ends with a retryable close.
    let hello = r#"{"op":10,"d":{"heartbeat_interval":60000}}"#;
    let ready = serde_json::json!({
        "op": 0, "t": "READY", "s": 7,
        "d": {"session_id": "sess-1"}
    })
    .to_string();
    gateway.push(&[hello, ready.as_str()], Some(4000));
    // Connection 2: RESUMED, then one message.
    let resumed = r#"{"op":0,"t":"RESUMED","s":8,"d":{}}"#;
    let after_resume = message("m1", "d1");
    gateway.push(&[resumed, after_resume.as_str()], Some(1001));
    let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = logs.clone();
    let log: channels::gateway::StrCallback = Arc::new(move |line: &str| {
        logs_c.lock().expect("log lock").push(line.to_string());
    });
    let mut seam = opts(sink.clone(), &gateway);
    seam.log = Some(log);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(
        gateway::run_seam_with(seam, stop.clone(), std::time::Duration::from_millis(10)).is_ok()
    );
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    stop.store(true, Ordering::Relaxed);
    assert!(gateway.connect_count() >= 2, "the loop reconnected");
    let frames = gateway.sent_frames();
    assert!(
        frames.iter().any(|frame| frame.contains("\"op\":2")),
        "first connection identifies: {frames:?}"
    );
    let resume = frames
        .iter()
        .find(|frame| frame.contains("\"op\":6"))
        .unwrap_or_else(|| panic!("second connection resumes: {frames:?}"));
    assert!(resume.contains("\"session_id\":\"sess-1\""), "{resume}");
    assert!(resume.contains("\"seq\":7"), "{resume}");
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].conversation, "discord:dm:d1");
    assert_eq!(turns[0].receipt, "discord:m1");
    let logs = logs.lock().expect("log lock").clone();
    assert!(
        logs.iter().any(|line| line.contains("resumed")),
        "RESUMED is logged: {logs:?}"
    );
}

#[test]
fn a_portal_error_close_stops_the_loop_without_reconnecting() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_LOOP", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    gateway.push::<&str>(&[], Some(4014));
    let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = logs.clone();
    let log: channels::gateway::StrCallback = Arc::new(move |line: &str| {
        logs_c.lock().expect("log lock").push(line.to_string());
    });
    let mut seam = opts(sink.clone(), &gateway);
    seam.log = Some(log);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(seam, stop, std::time::Duration::from_millis(10)).is_ok());
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert_eq!(
        gateway.connect_count(),
        1,
        "no reconnect after a portal error"
    );
    let logs = logs.lock().expect("log lock").clone();
    assert!(
        logs.iter()
            .any(|line| line.contains("fatal portal close 4014")),
        "{logs:?}"
    );
}

#[test]
fn a_failed_sink_delivery_is_logged_and_the_loop_keeps_running() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_LOOP", "tok");
    let sink = RecordingSink::failing("session busy");
    let gateway = ScriptedGateway::new();
    let first = message("m1", "d1");
    let second = message("m2", "d2");
    gateway.push(&[first.as_str(), second.as_str()], None);
    let logs: Arc<std::sync::Mutex<Vec<String>>> = Arc::new(std::sync::Mutex::new(Vec::new()));
    let logs_c = logs.clone();
    let log: channels::gateway::StrCallback = Arc::new(move |line: &str| {
        logs_c.lock().expect("log lock").push(line.to_string());
    });
    let mut seam = opts(sink.clone(), &gateway);
    seam.log = Some(log);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(
        gateway::run_seam_with(seam, stop.clone(), std::time::Duration::from_millis(10)).is_ok()
    );
    assert!(wait_until(|| {
        logs.lock()
            .expect("log lock")
            .iter()
            .filter(|line| line.contains("turn dropped"))
            .count()
            >= 2
    }));
    stop.store(true, Ordering::Relaxed);
    let logs = logs.lock().expect("log lock").clone();
    let dropped = logs
        .iter()
        .filter(|line| line.contains("turn dropped: session busy"))
        .count();
    assert!(dropped >= 2, "{logs:?}");
    assert!(sink.recorded_turns().is_empty());
}

#[test]
fn heartbeat_is_sent_after_the_hello_interval() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_LOOP", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let hello = r#"{"op":10,"d":{"heartbeat_interval":25}}"#;
    let after = message("m1", "d1");
    gateway.push_live(&[hello, after.as_str()]);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        opts(sink.clone(), &gateway),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    // The script has three frames; give the loop a beat to send a
    // heartbeat at the 25ms interval before the stop flag is read.
    std::thread::sleep(std::time::Duration::from_millis(60));
    stop.store(true, Ordering::Relaxed);
    let frames = gateway.sent_frames();
    assert!(
        frames.iter().any(|frame| frame.contains("\"op\":1")),
        "a heartbeat follows the hello interval: {frames:?}"
    );
}
