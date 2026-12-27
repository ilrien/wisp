//! Discord `INTERACTION_CREATE` → `ChannelDecision`: the approval
//! component grammar, the owner gate, and the session the decision
//! addresses, driven through the typed seam.
mod common;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::gateway::{self, SeamOpts};
use common::{wait_until, EnvGuard, RecordingSink, ScriptedGateway};

fn seam_opts(
    sink: Arc<RecordingSink>,
    gateway: &Arc<ScriptedGateway>,
    fetch: Option<channels::gateway::FetchChannelTypeFn>,
) -> SeamOpts {
    SeamOpts {
        token_env: "DISCORD_SEAM_TOKEN_DECISION".to_string(),
        owner_id: "own".to_string(),
        bot_id: "B0".to_string(),
        gateway_url: Some("wss://fake.test".to_string()),
        log: None,
        open: Some(gateway.opener()),
        fetch_channel_type: fetch,
        sink,
    }
}

fn component(id: &str, user: &str, channel: &str, custom_id: &str) -> String {
    serde_json::json!({
        "op": 0, "t": "INTERACTION_CREATE", "s": 1,
        "d": {
            "id": id,
            "type": 3,
            "token": "tok",
            "channel_id": channel,
            "guild_id": "g1",
            "member": {"user": {"id": user}},
            "data": {"custom_id": custom_id, "component_type": 2}
        }
    })
    .to_string()
}

#[test]
fn an_owner_approve_component_becomes_an_allowing_decision() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_DECISION", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let custom_id = address::approval_custom_id("q-7", true).expect("a qid");
    gateway.push(&[&component("i1", "own", "c1", &custom_id)], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, None),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_decisions().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let decisions = sink.recorded_decisions();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    let key = ConversationKey::new(Adapter::Discord, Scope::Channel, "c1").expect("key");
    assert_eq!(decisions[0].qid, "q-7");
    assert!(decisions[0].allow);
    assert_eq!(decisions[0].receipt, "discord:i1");
    assert_eq!(decisions[0].session_id, key.session_id());
    assert!(sink.recorded_turns().is_empty(), "a click is not a turn");
}

#[test]
fn an_owner_deny_component_refuses_the_same_qid() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_DECISION", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let custom_id = address::approval_custom_id("q-7", false).expect("a qid");
    gateway.push(&[&component("i2", "own", "c1", &custom_id)], None);
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, None),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_decisions().is_empty()));
    stop.store(true, Ordering::Relaxed);
    let decisions = sink.recorded_decisions();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].qid, "q-7");
    assert!(!decisions[0].allow);
}

#[test]
fn a_strangers_click_and_a_foreign_component_are_dropped() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_DECISION", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let approve = address::approval_custom_id("q-7", true).expect("a qid");
    let autocomplete = serde_json::json!({
        "op": 0, "t": "INTERACTION_CREATE", "s": 1,
        "d": {
            "id": "i4", "type": 4, "token": "tok", "channel_id": "c1",
            "member": {"user": {"id": "own"}},
            "data": {"custom_id": approve}
        }
    })
    .to_string();
    let modal = serde_json::json!({
        "op": 0, "t": "INTERACTION_CREATE", "s": 1,
        "d": {
            "id": "i5", "type": 5, "token": "tok", "channel_id": "c1",
            "member": {"user": {"id": "own"}},
            "data": {"custom_id": approve}
        }
    })
    .to_string();
    gateway.push(
        &[
            &component("i1", "stranger", "c1", &approve),
            &component("i2", "own", "c1", "some-other-button"),
            &component("i3", "own", "c1", "wisp-approve:"),
            &autocomplete,
            &modal,
            &component("i6", "own", "c1", &approve),
        ],
        None,
    );
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, None),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| !sink.recorded_decisions().is_empty()));
    std::thread::sleep(std::time::Duration::from_millis(80));
    stop.store(true, Ordering::Relaxed);
    let decisions = sink.recorded_decisions();
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    assert_eq!(decisions[0].receipt, "discord:i6");
    assert_eq!(decisions[0].qid, "q-7");
}

#[test]
fn a_direct_message_component_reads_the_user_id_without_a_member() {
    let frame = serde_json::json!({
        "id": "i9", "type": 3, "channel_id": "d1",
        "user": {"id": "own"},
        "data": {"custom_id": "wisp-deny:q-3"}
    });
    let decision = gateway::interaction_decision(&frame, "own", Some(1)).expect("a decision");
    assert_eq!(decision.qid, "q-3");
    assert!(!decision.allow);
    assert_eq!(decision.receipt, "discord:i9");
    // A DM click addresses the DM's session, the same key a DM message does.
    assert!(decision.session_id.starts_with("discord-dm-"));
    assert_eq!(
        decision.session_id,
        ConversationKey::new(Adapter::Discord, Scope::Dm, "d1")
            .expect("key")
            .session_id()
    );
}

#[test]
fn a_thread_component_addresses_the_threads_session() {
    let _guard = EnvGuard::set("DISCORD_SEAM_TOKEN_DECISION", "tok");
    let sink = RecordingSink::new();
    let gateway = ScriptedGateway::new();
    let approve = address::approval_custom_id("q-4", true).expect("a qid");
    let click = component("i1", "own", "th1", &approve);
    let message = serde_json::json!({
        "op": 0, "t": "MESSAGE_CREATE", "s": 1,
        "d": {
            "id": "m1", "channel_id": "th1",
            "author": {"id": "own", "bot": false},
            "content": "the same thread",
            "channel": {"type": 0}
        }
    })
    .to_string();
    gateway.push(&[&message, &click], None);
    let fetcher: channels::gateway::FetchChannelTypeFn = Arc::new(|_channel| Ok(Some(11)));
    let stop = Arc::new(AtomicBool::new(false));
    assert!(gateway::run_seam_with(
        seam_opts(sink.clone(), &gateway, Some(fetcher)),
        stop.clone(),
        std::time::Duration::from_millis(10),
    )
    .is_ok());
    assert!(wait_until(|| {
        !sink.recorded_turns().is_empty() && !sink.recorded_decisions().is_empty()
    }));
    stop.store(true, Ordering::Relaxed);
    let turns = sink.recorded_turns();
    let decisions = sink.recorded_decisions();
    assert_eq!(turns.len(), 1, "{turns:?}");
    assert_eq!(decisions.len(), 1, "{decisions:?}");
    // The message and the button address one session.
    assert_eq!(turns[0].session_id, decisions[0].session_id);
    assert_eq!(
        turns[0].session_id,
        ConversationKey::new(Adapter::Discord, Scope::Thread, "th1")
            .expect("key")
            .session_id()
    );
}

#[test]
fn the_raw_interaction_mapping_still_forwards_foreign_components() {
    // The pre-typed edge forwarded any owner component as an ad-hoc JSON
    // blob; `map_interaction_create` keeps that contract for old hosts.
    let frame = serde_json::json!({
        "id": "i1", "type": 2, "token": "t1", "channel_id": "c1",
        "member": {"user": {"id": "own"}},
        "data": {"custom_id": "btn"}
    });
    let out = gateway::map_interaction_create(&frame, "own").expect("raw blob");
    let parsed: serde_json::Value = serde_json::from_str(&out).expect("json");
    assert_eq!(parsed["userId"], "own");
    assert_eq!(parsed["data"]["custom_id"], "btn");
    assert!(gateway::map_interaction_create(&frame, "stranger").is_none());
}
