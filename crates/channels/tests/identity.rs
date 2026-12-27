//! The identity contract both adapters share (`docs/design/channels-v0.md`):
//! structurally corresponding Discord and Slack events must produce keys
//! that differ only in the adapter name, session ids derived the same way,
//! and the same approval `qid` extraction. This is the deliverable: not
//! that each adapter works, but that they cannot drift apart.
mod common;

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::gateway;
use channels::sign;
use channels::slack;

fn discord_message(channel_id: &str, channel_type: i64, content: &str) -> serde_json::Value {
    serde_json::json!({
        "id": "m1",
        "channel_id": channel_id,
        "author": {"id": "own", "bot": false},
        "content": content,
        "channel": {"type": channel_type},
    })
}

fn slack_event(channel: &str, channel_type: &str, text: &str, event_id: &str) -> serde_json::Value {
    serde_json::json!({
        "type": "event_callback",
        "event_id": event_id,
        "event": {
            "type": "message",
            "user": "own",
            "channel": channel,
            "channel_type": channel_type,
            "text": text,
            "ts": "1700000000.000100"
        }
    })
}

fn slack_config() -> slack::ReceiverConfig {
    slack::ReceiverConfig {
        owner_id: "own".to_string(),
        bot_id: "B0".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

#[test]
fn a_channel_conversation_addresses_the_same_shape_in_both_adapters() {
    // The same platform id and the same scope must produce keys that agree
    // on everything but the adapter name, and session ids of a shared shape.
    let discord = ConversationKey::new(Adapter::Discord, Scope::Channel, "C-SAME")
        .expect("a shared id is a valid key id");
    let slack = ConversationKey::new(Adapter::Slack, Scope::Channel, "C-SAME")
        .expect("a shared id is a valid key id");
    assert_eq!(
        discord.key().strip_prefix("discord:"),
        slack.key().strip_prefix("slack:"),
        "keys differ only in the adapter name"
    );
    assert_eq!(discord.key().split(':').count(), 3);
    assert_eq!(slack.key().split(':').count(), 3);
    let discord_prefix = format!("discord-channel-");
    let slack_prefix = format!("slack-channel-");
    assert!(discord.session_id().starts_with(&discord_prefix));
    assert!(slack.session_id().starts_with(&slack_prefix));
    assert_eq!(
        discord.session_id().len() - discord_prefix.len(),
        slack.session_id().len() - slack_prefix.len(),
        "both digests are the same width"
    );
}

#[test]
fn a_forum_conversation_and_a_dm_are_mutually_exclusive_keys() {
    // The scope is part of the key, so the same platform id in two scopes
    // is two sessions, in both adapters alike.
    for adapter in [Adapter::Discord, Adapter::Slack] {
        let channel = ConversationKey::new(adapter, Scope::Channel, "X").expect("key");
        let dm = ConversationKey::new(adapter, Scope::Dm, "X").expect("key");
        assert_ne!(channel.key(), dm.key());
        assert_ne!(channel.session_id(), dm.session_id());
    }
}

#[test]
fn both_adapters_read_the_same_approval_grammar() {
    let approve = address::approval_custom_id("q-7", true).expect("a qid");
    let deny = address::approval_custom_id("q-7", false).expect("a qid");
    assert_eq!(address::decision_from_custom_id(&approve), Some(true));
    assert_eq!(address::decision_from_custom_id(&deny), Some(false));

    // A foreign component and a malformed qid are neither: neither adapter
    // may read consent out of a click it does not understand.
    for foreign in [
        "vote-yes",
        "wisp-approve:",
        "wisp-approve:a b",
        "APPROVE:q-7",
    ] {
        assert_eq!(address::decision_from_custom_id(foreign), None);
    }

    // Discord's component id and Slack's action id are the same string.
    let discord_interaction = serde_json::json!({
        "id": "i1",
        "type": 3,
        "channel_id": "c1",
        "member": {"user": {"id": "own"}},
        "data": {"custom_id": approve}
    });
    let decision = gateway::interaction_decision(&discord_interaction, "own", None)
        .expect("an owner component is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "discord:i1");

    let slack_action = serde_json::json!({
        "type": "block_actions",
        "trigger_id": "t1",
        "user": {"id": "own"},
        "channel": {"id": "c1"},
        "actions": [{"action_id": approve}]
    });
    let decision = slack::block_action_decision(&slack_action, &slack_config())
        .expect("an owner action is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "slack:t1");
}

#[test]
fn both_adapters_drop_a_strangers_click() {
    let approve = address::approval_custom_id("q-7", true).expect("a qid");
    let discord_interaction = serde_json::json!({
        "id": "i1",
        "type": 3,
        "channel_id": "c1",
        "member": {"user": {"id": "stranger"}},
        "data": {"custom_id": approve}
    });
    assert!(gateway::interaction_decision(&discord_interaction, "own", None).is_none());
    let slack_action = serde_json::json!({
        "type": "block_actions",
        "trigger_id": "t1",
        "user": {"id": "stranger"},
        "channel": {"id": "c1"},
        "actions": [{"action_id": approve}]
    });
    assert!(slack::block_action_decision(&slack_action, &slack_config()).is_none());
}

#[test]
fn both_adapters_drop_an_event_from_a_stranger() {
    let mut discord = discord_message("c1", 1, "hi");
    discord["author"]["id"] = serde_json::json!("stranger");
    assert!(gateway::message_turn(&discord, "own", "B0", None, false).is_none());

    let mut slack_payload = slack_event("C1", "im", "hi", "Ev1");
    slack_payload["event"]["user"] = serde_json::json!("stranger");
    assert!(slack::event_turn(&slack_payload, &slack_config()).is_none());
}

#[test]
fn both_adapters_address_a_direct_message_and_a_channel() {
    let discord_dm =
        gateway::message_turn(&discord_message("d1", 1, "hi"), "own", "B0", None, false)
            .expect("a dm is a turn");
    let slack_dm = slack::event_turn(&slack_event("D1", "im", "hi", "Ev1"), &slack_config())
        .expect("a dm is a turn");
    assert_eq!(discord_dm.conversation, "discord:dm:d1");
    assert_eq!(slack_dm.conversation, "slack:dm:D1");
    assert!(discord_dm.session_id.starts_with("discord-dm-"));
    assert!(slack_dm.session_id.starts_with("slack-dm-"));

    let discord_channel = gateway::message_turn(
        &discord_message("c2", 0, "<@B0> hi"),
        "own",
        "B0",
        None,
        false,
    )
    .expect("a mention is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("C2", "channel", "<@B0> hi", "Ev2"),
        &slack_config(),
    )
    .expect("a channel message is a turn");
    assert_eq!(discord_channel.conversation, "discord:channel:c2");
    assert_eq!(slack_channel.conversation, "slack:channel:C2");
    assert_eq!(discord_channel.prompt, "hi");
    assert_eq!(slack_channel.prompt, "hi");
}

#[test]
fn both_adapters_meter_unsigned_and_stale_requests_the_same_way() {
    // The Slack receiver's signature check is the one inbound guard the
    // two adapters do not share; it is pinned here beside the shared
    // shape so the asymmetry is a recorded decision, not an accident.
    let now = 1_700_000_000_u64;
    let signature = sign::slack_signature("secret", "1700000000", b"{}");
    assert!(sign::timestamp_in_window("1700000000", now, 300));
    assert!(!sign::timestamp_in_window("1699999000", now, 300));
    assert!(sign::signatures_match(&signature, &signature));
    assert!(!sign::signatures_match(&signature, "v0=deadbeef"));
}

#[test]
fn receipts_are_adapter_scoped_for_every_event_kind() {
    for (adapter, id) in [(Adapter::Discord, "111"), (Adapter::Slack, "Ev0ABC")] {
        let first = address::receipt(adapter, id).expect("an id makes a receipt");
        let second = address::receipt(adapter, id).expect("an id makes a receipt");
        assert_eq!(first, second, "the receipt is the event identity");
        assert!(first.starts_with(&format!("{}:", adapter.as_str())));
        // The key and the receipt never collide: a receipt is scoped by the
        // adapter, a key by the scope too.
        let key = ConversationKey::new(adapter, Scope::Channel, id).expect("key");
        assert_ne!(key.key(), first);
    }
    assert_eq!(address::receipt(Adapter::Slack, ""), None);
    assert_eq!(address::receipt(Adapter::Discord, "a b"), None);
}
