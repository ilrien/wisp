//! Discord `MESSAGE_CREATE` → `ChannelTurn`: the addressing table, the
//! owner gate, the prompt bounds, and the receipt, driven through the
//! typed seam with scripted gateway frames.
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use channels::address::{Adapter, ConversationKey, Scope};
use channels::gateway::{self, SeamOpts};
use common::{wait_until, EnvGuard, RecordingSink, ScriptedGateway};

fn seam_opts(sink: Arc<RecordingSink>, gateway: &Arc<ScriptedGateway>, bot_id: &str) -> SeamOpts {
    SeamOpts {
        token_env: "DISCORD_SEAM_TOKEN_TURN".to_string(),
        owner_id: "own".to_string(),
        bot_id: bot_id.to_string(),
        gateway_url: Some("wss://fake.test".to_string()),
        log: None,
        open: Some(gateway.opener()),
        fetch_channel_type: None,
        sink,
    }
}

fn dm(id: &str, author: &str, content: &str) -> String {
    serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": id,
            "channel_id": "d1",
            "author": {"id": author, "bot": false},
            "content": content,
            "channel": {"type": 1}
        }
    })
    .to_string()
}

#[test]
fn an_owner_dm_becomes_a_turn_addressed_to_its_session() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    gateway.push(&[&dm("m1", "own", "hello")], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B0"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Discord, Scope::Dm, "d1").expect("key");
    assert_eq!(turns[0].conversation, "discord:dm:d1");
    assert_eq!(turns[0].conversation, key.key());
    assert_eq!(turns[0].session_id, key.session_id());
    assert_eq!(turns[0].receipt, "discord:m1");
    assert_eq!(turns[0].prompt, "hello");
}

#[test]
fn the_owner_gate_drops_strangers_and_bots() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let mut bot_author = dm("m2", "own", "from a bot");
    bot_author = bot_author.replace("\"bot\":false", "\"bot\":true");
    gateway.push(
        &[
            &dm("m1", "stranger", "not the owner"),
            &bot_author,
            &dm("m3", "own", "from the owner"),
        ],
        None,
    );
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B0"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    std::thread::sleep(std::time::Duration::from_millis(80));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].receipt, "discord:m3");
    assert_eq!(turns[0].prompt, "from the owner");
}

#[test]
fn a_guild_mention_is_a_turn_with_the_mention_stripped() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let frame = serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": "m9",
            "channel_id": "c9",
            "author": {"id": "own", "bot": false},
            "content": "<@B9> run the tests",
            "channel": {"type": 0}
        }
    })
    .to_string();
    gateway.push(&[&frame], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B9"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].conversation, "discord:channel:c9");
    assert_eq!(turns[0].prompt, "run the tests");
    assert_eq!(turns[0].receipt, "discord:m9");
}

#[test]
fn a_guild_message_without_a_mention_is_ambient_chatter() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let frame = serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": "m1",
            "channel_id": "c1",
            "author": {"id": "own", "bot": false},
            "content": "just chatting",
            "channel": {"type": 0}
        }
    })
    .to_string();
    gateway.push(&[&frame], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B9"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    std::thread::sleep(std::time::Duration::from_millis(120));
    stop.store(true, Ordering::Relaxed);
    assert!(sink.recorded_turns().is_empty());
}

#[test]
fn a_thread_message_continues_the_threads_session() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let frame = serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": "m5",
            "channel_id": "th1",
            "author": {"id": "own", "bot": false},
            "content": "follow-up in the thread",
            "channel": {"type": 0},
            "thread": {"id": "th1", "type": 11}
        }
    })
    .to_string();
    gateway.push(&[&frame], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B9"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    let key = ConversationKey::new(Adapter::Discord, Scope::Thread, "th1").expect("key");
    assert_eq!(turns[0].conversation, "discord:thread:th1");
    assert_eq!(turns[0].session_id, key.session_id());
    assert!(turns[0].session_id.starts_with("discord-thread-"));
    assert_eq!(turns[0].receipt, "discord:m5");
}

#[test]
fn a_channel_resolved_as_a_thread_is_addressed_as_a_thread() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let frame = serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": "m6",
            "channel_id": "th2",
            "author": {"id": "own", "bot": false},
            "content": "known thread channel",
            "channel": {"type": 0}
        }
    })
    .to_string();
    gateway.push(&[&frame], None);
    let mut opts = seam_opts(sink.clone(), &gateway, "B9");
    let fetcher: channels::gateway::FetchChannelTypeFn = Arc::new(|_channel| Ok(Some(11)));
    opts.fetch_channel_type = Some(fetcher);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(
        gateway::run_seam_with(opts, stop.clone(), std::time::Duration::from_millis(10)).is_ok()
    );
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].conversation, "discord:thread:th2");
    assert!(turns[0].session_id.starts_with("discord-thread-"));
}

#[test]
fn an_empty_oversized_or_nul_prompt_is_dropped() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_TURN", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let oversized = "x".repeat(gateway::MAX_PROMPT_BYTES + 1);
    let nul = "a\u{0}b";
    gateway.push(
        &[
            &dm("m1", "own", ""),
            &dm("m2", "own", "   "),
            &dm("m3", "own", &oversized),
            &dm("m4", "own", nul),
            &dm("m5", "own", "kept"),
        ],
        None,
    );
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, "B0"),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_turns().is_empty()));
    std::thread::sleep(std::time::Duration::from_millis(80));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(turns[0].receipt, "discord:m5");
    assert_eq!(turns[0].prompt, "kept");
}

#[test]
fn classification_is_a_pure_function_of_the_frame() {
    // Row-by-row on the addressing table, without a gateway in between.
    let channel_mention = serde_json::json!({
        "id": "m1", "channel_id": "c1",
        "author": {"id": "own", "bot": false},
        "content": "<@B1> hi", "channel": {"type": 0}
    });
    assert_eq!(
        gateway::classify_message(&channel_mention, "B1", None, false),
        gateway::MessageRoute::Mention(
            ConversationKey::new(Adapter::Discord, Scope::Channel, "c1").expect("key")
        )
    );
    let ambient = serde_json::json!({
        "id": "m1", "channel_id": "c1",
        "author": {"id": "own", "bot": false},
        "content": "hi", "channel": {"type": 0}
    });
    assert_eq!(
        gateway::classify_message(&ambient, "B1", None, false),
        gateway::MessageRoute::Ignored(gateway::IgnoreReason::AmbientChannelMessage)
    );
    let dm = serde_json::json!({
        "id": "m1", "channel_id": "d1",
        "author": {"id": "own", "bot": false},
        "content": "hi", "channel": {"type": 1}
    });
    assert!(matches!(
        gateway::classify_message(&dm, "B1", None, false),
        gateway::MessageRoute::Dm(_)
    ));
    let thread = serde_json::json!({
        "id": "m1", "channel_id": "t1",
        "author": {"id": "own", "bot": false},
        "content": "hi", "channel": {"type": 0},
        "thread": {"id": "t1", "type": 12}
    });
    assert!(matches!(
        gateway::classify_message(&thread, "B1", None, true),
        gateway::MessageRoute::Thread(_)
    ));
}

#[test]
fn the_raw_string_mapping_keeps_its_signature_and_shape() {
    let envelope: serde_json::Value = serde_json::from_str(&dm("m1", "own", "hi")).expect("frame");
    let frame = &envelope["d"];
    let out = gateway::map_message_create(frame, "own", "B0", None, false)
        .expect("an owner dm is a message");
    assert_eq!(out, "owner message in discord:dm:d1");
    assert!(gateway::map_message_create(frame, "stranger", "B0", None, false).is_none());
}
