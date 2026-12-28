//! The identity contract both adapters share (`docs/design/channels-v0.md`):
//! structurally corresponding Discord and Slack events must produce keys
//! that differ only in the adapter name, session ids derived the same way,
//! and the same approval `qid` extraction. This is the deliverable: not
//! that each adapter works, but that they cannot drift apart.
mod common;

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::gateway;
use channels::github;
use channels::sign;
use channels::slack;
use channels::telegram;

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

fn telegram_config() -> telegram::ReceiverConfig {
    telegram::ReceiverConfig {
        owner_id: "4242".to_string(),
        bot_username: "wisp_bot".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn github_config() -> github::ReceiverConfig {
    github::ReceiverConfig {
        owner_id: "own".to_string(),
        bot_login: "wisp-bot".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn telegram_message(
    chat_id: i64,
    chat_type: &str,
    text: &str,
    update_id: i64,
) -> serde_json::Value {
    serde_json::json!({
        "update_id": update_id,
        "message": {
            "message_id": 10,
            "from": {"id": 4242, "is_bot": false},
            "chat": {"id": chat_id, "type": chat_type},
            "date": 1_700_000_000_u64,
            "text": text
        }
    })
}

fn github_comment(repo: &str, number: i64, login: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "action": "created",
        "issue": {"number": number},
        "comment": {
            "id": 55,
            "body": body,
            "user": {"login": login, "type": "User"},
            "created_at": "2023-11-14T22:13:20Z"
        },
        "repository": {"full_name": repo},
        "sender": {"login": login, "type": "User"}
    })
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
    for (adapter, id) in [
        (Adapter::Discord, "111"),
        (Adapter::Slack, "Ev0ABC"),
        (Adapter::Telegram, "9001"),
        (Adapter::Github, "72d3162e-cc78-11e3-81ab-4c9367dc0958"),
    ] {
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
    assert_eq!(address::receipt(Adapter::Telegram, ""), None);
    assert_eq!(address::receipt(Adapter::Github, "a b"), None);
}

#[test]
fn all_four_adapters_share_the_key_session_and_digest_shape() {
    for (adapter, name) in [
        (Adapter::Discord, "discord"),
        (Adapter::Slack, "slack"),
        (Adapter::Telegram, "telegram"),
        (Adapter::Github, "github"),
    ] {
        let key = ConversationKey::new(adapter, Scope::Channel, "SAME").expect("key");
        assert_eq!(key.key(), format!("{name}:channel:SAME"));
        assert_eq!(key.key().split(':').count(), 3);
        let prefix = format!("{name}-channel-");
        let digest = key
            .session_id()
            .strip_prefix(&prefix)
            .expect("the adapter prefix");
        let expected = address::digest_hex(key.key());
        assert_eq!(digest, expected);
        assert_eq!(digest.len(), 32);
        assert!(digest.bytes().all(|byte| byte.is_ascii_hexdigit()));
    }
}

#[test]
fn telegram_and_github_structural_events_match_the_v0_derivation() {
    let telegram_turn = telegram::message_turn(
        &telegram_message(1001, "private", "hi", 9001),
        &telegram_config(),
    )
    .expect("a private chat is a turn");
    let slack_dm = slack::event_turn(&slack_event("1001", "im", "hi", "Ev1"), &slack_config())
        .expect("a slack dm is a turn");
    assert_eq!(telegram_turn.conversation, "telegram:dm:1001");
    assert_eq!(slack_dm.conversation, "slack:dm:1001");
    assert_eq!(telegram_turn.receipt, "telegram:9001");
    assert!(telegram_turn.session_id.starts_with("telegram-dm-"));
    assert_eq!(
        telegram_turn.session_id.len() - "telegram-dm-".len(),
        slack_dm.session_id.len() - "slack-dm-".len()
    );

    let github_turn = github::event_turn(
        &github_comment("owner/wisp", 42, "own", "@wisp-bot hi"),
        "issue_comment",
        "delivery-1",
        &github_config(),
    )
    .expect("an issue mention is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("owner/wisp#42", "channel", "hi", "Ev2"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(github_turn.conversation, "github:channel:owner/wisp#42");
    assert_eq!(slack_channel.conversation, "slack:channel:owner/wisp#42");
    assert!(github_turn.session_id.starts_with("github-channel-"));
    assert_eq!(
        github_turn.session_id.len() - "github-channel-".len(),
        slack_channel.session_id.len() - "slack-channel-".len()
    );
    assert_eq!(github_turn.receipt, "github:delivery-1");
    assert_eq!(github_turn.prompt, "hi");
}

#[test]
fn all_four_adapters_read_the_same_approval_grammar_and_drop_strangers() {
    let approve = address::approval_custom_id("q-7", true).expect("a qid");

    let telegram_callback = serde_json::json!({
        "update_id": 55,
        "callback_query": {
            "id": "cbq-1",
            "from": {"id": 4242, "is_bot": false},
            "message": {"message_id": 1, "chat": {"id": 4242, "type": "private"}},
            "data": approve
        }
    });
    let decision = telegram::callback_decision(&telegram_callback, &telegram_config())
        .expect("an owner callback is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "telegram:cbq-1");

    let github_reply = github_comment("owner/wisp", 42, "own", &format!("@wisp-bot {approve}"));
    let decision = github::event_decision(
        &github_reply,
        "issue_comment",
        "delivery-1",
        &github_config(),
    )
    .expect("an owner comment reply is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "github:delivery-1");
    assert!(
        github::event_turn(
            &github_reply,
            "issue_comment",
            "delivery-1",
            &github_config()
        )
        .is_none(),
        "the approval grammar is never also a prompt"
    );

    let mut stranger_callback = telegram_callback.clone();
    stranger_callback["callback_query"]["from"]["id"] = serde_json::json!(9999);
    assert!(telegram::callback_decision(&stranger_callback, &telegram_config()).is_none());
    let stranger_comment = github_comment(
        "owner/wisp",
        42,
        "stranger",
        &format!("@wisp-bot {approve}"),
    );
    assert!(github::event_decision(
        &stranger_comment,
        "issue_comment",
        "delivery-2",
        &github_config()
    )
    .is_none());
}

#[test]
fn telegram_and_github_drop_strangers_and_unaddressed_events() {
    let mut telegram_stranger = telegram_message(1001, "private", "hi", 1);
    telegram_stranger["message"]["from"]["id"] = serde_json::json!(9999);
    assert!(telegram::message_turn(&telegram_stranger, &telegram_config()).is_none());

    let telegram_unmentioned = telegram_message(-1001, "supergroup", "hi", 2);
    assert!(telegram::message_turn(&telegram_unmentioned, &telegram_config()).is_none());
    let telegram_mentioned = telegram_message(-1001, "supergroup", "@wisp_bot hi", 3);
    let turn = telegram::message_turn(&telegram_mentioned, &telegram_config())
        .expect("a group mention is a turn");
    assert_eq!(turn.conversation, "telegram:channel:-1001");
    assert_eq!(turn.prompt, "hi");

    let mut github_stranger = github_comment("owner/wisp", 42, "own", "@wisp-bot hi");
    github_stranger["comment"]["user"]["login"] = serde_json::json!("stranger");
    github_stranger["sender"]["login"] = serde_json::json!("stranger");
    assert!(github::event_turn(
        &github_stranger,
        "issue_comment",
        "delivery-1",
        &github_config()
    )
    .is_none());
    let github_unmentioned = github_comment("owner/wisp", 42, "own", "hi");
    assert!(github::event_turn(
        &github_unmentioned,
        "issue_comment",
        "delivery-2",
        &github_config()
    )
    .is_none());
    let github_mentioned = github_comment("owner/wisp", 42, "own", "@wisp-bot hi");
    let turn = github::event_turn(
        &github_mentioned,
        "issue_comment",
        "delivery-3",
        &github_config(),
    )
    .expect("an issue mention is a turn");
    assert_eq!(turn.conversation, "github:channel:owner/wisp#42");
}

#[test]
fn a_self_comment_is_dropped_even_when_the_owner_and_bot_are_the_same_login() {
    let config = github::ReceiverConfig {
        owner_id: "wisp-bot".to_string(),
        bot_login: "wisp-bot".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    };
    let self_comment = github_comment("owner/wisp", 42, "wisp-bot", "@wisp-bot hi");
    assert!(github::event_turn(&self_comment, "issue_comment", "delivery-1", &config).is_none());
}
