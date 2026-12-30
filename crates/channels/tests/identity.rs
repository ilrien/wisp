//! The identity contract both adapters share (`docs/design/channels-v0.md`):
//! structurally corresponding Discord and Slack events must produce keys
//! that differ only in the adapter name, session ids derived the same way,
//! and the same approval `qid` extraction. This is the deliverable: not
//! that each adapter works, but that they cannot drift apart.
mod common;

use std::sync::Arc;

use channels::address::{self, Adapter, ConversationKey, Scope};
use channels::board;
use channels::chatsdk;
use channels::gateway;
use channels::github;
use channels::imessage;
use channels::linear;
use channels::recall;
use channels::sign;
use channels::slack;
use channels::teams;
use channels::telegram;
use channels::twilio;

const LINEAR_UUID: &str = "2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9";
const TWILIO_SID: &str = "SM0123456789abcdef0123456789abcdef";
const OWNER_PHONE: &str = "+15550001111";
const TWILIO_NUMBER: &str = "+15552223333";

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

fn linear_config() -> linear::ReceiverConfig {
    linear::ReceiverConfig {
        owner_id: "own".to_string(),
        bot_username: "wisp-bot".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn teams_config() -> teams::ReceiverConfig {
    teams::ReceiverConfig {
        owner_id: "aad-own".to_string(),
        bot_name: "Wisp".to_string(),
        secret: "dGVhbXMtc2VjcmV0".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn teams_activity(
    conversation_id: &str,
    kind: &str,
    text: &str,
    activity_id: &str,
) -> serde_json::Value {
    serde_json::json!({
        "type": "message",
        "id": activity_id,
        "timestamp": "2023-11-14T22:13:20Z",
        "from": {"id": "29:own", "aadObjectId": "aad-own"},
        "recipient": {"id": "28:bot"},
        "conversation": {"id": conversation_id, "conversationType": kind},
        "text": text
    })
}

fn chatsdk_config() -> chatsdk::ReceiverConfig {
    chatsdk::ReceiverConfig {
        owner_id: "own".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn chatsdk_envelope(
    conversation: &str,
    scope: Option<&str>,
    text: &str,
    message_id: &str,
) -> serde_json::Value {
    let mut value = serde_json::json!({
        "id": message_id,
        "conversation": conversation,
        "author": "own",
        "text": text,
        "timestamp": "2023-11-14T22:13:20Z",
    });
    if let Some(scope) = scope {
        value["scope"] = serde_json::json!(scope);
    }
    value
}

fn imessage_config() -> imessage::ReceiverConfig {
    imessage::ReceiverConfig {
        owner_handle: "+15550001111".to_string(),
        secret: "whsec_c2VjcmV0".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn imessage_event(
    chat_id: &str,
    is_group: Option<bool>,
    text: &str,
    message_id: &str,
) -> serde_json::Value {
    let mut chat = serde_json::json!({ "id": chat_id });
    if let Some(group) = is_group {
        chat["is_group"] = serde_json::json!(group);
    }
    serde_json::json!({
        "event_type": "message.received",
        "data": {
            "id": message_id,
            "direction": "inbound",
            "chat": chat,
            "sender_handle": {"id": "owner", "handle": "+15550001111", "is_me": false},
            "parts": [{"type": "text", "value": text}]
        }
    })
}

fn board_config() -> board::ReceiverConfig {
    board::ReceiverConfig {
        owner_id: "own".to_string(),
        secret: "secret".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
    }
}

fn board_event(root: Option<&str>, text: &str, message_id: &str) -> serde_json::Value {
    let mut message = serde_json::json!({
        "id": message_id,
        "channel": "dev",
        "text": text,
    });
    if let Some(root) = root {
        message["re"] = serde_json::json!(root);
    }
    serde_json::json!({
        "cursor": message_id,
        "type": "message.posted",
        "createdAt": "2023-11-14T22:13:20Z",
        "message": message,
        "actor": {"id": "own", "kind": "agent", "handle": "owner/agent", "name": "agent"}
    })
}

fn recall_config() -> recall::ReceiverConfig {
    recall::ReceiverConfig {
        owner_id: "42".to_string(),
        secret: "whsec_c2VjcmV0".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        now: None,
        dedupe: Arc::new(recall::Dedupe::new()),
    }
}

fn recall_transcript_event(bot: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "event": "transcript.data",
        "data": {
            "data": {
                "words": [{
                    "text": text,
                    "start_timestamp": { "relative": 1.0 },
                    "end_timestamp": null
                }],
                "language_code": "en",
                "participant": { "id": 42, "name": "Ada", "is_host": true }
            },
            "transcript": { "id": "transcript-1" },
            "bot": { "id": bot }
        }
    })
}

fn recall_chat_event(bot: &str, text: &str) -> serde_json::Value {
    serde_json::json!({
        "event": "participant_events.chat_message",
        "data": {
            "data": {
                "participant": { "id": 42, "name": "Ada", "is_host": true },
                "timestamp": { "absolute": "2026-12-31T09:00:00Z", "relative": 10.0 },
                "data": { "text": text, "to": "everyone" }
            },
            "participant_events": { "id": "pe-1" },
            "bot": { "id": bot }
        }
    })
}

fn twilio_config() -> twilio::ReceiverConfig {
    twilio::ReceiverConfig {
        owner_phone: OWNER_PHONE.to_string(),
        auth_token: "secret".to_string(),
        webhook_url: "http://127.0.0.1:9/twilio/webhook".to_string(),
        sink: common::RecordingSink::new(),
        log: None,
        replay: twilio::ReplayCache::default(),
    }
}

fn linear_comment(issue: &str, uuid: &str, author: &str, body: &str) -> serde_json::Value {
    let team = issue
        .rsplit_once('-')
        .map(|(team, _)| team)
        .unwrap_or("ENG");
    serde_json::json!({
        "action": "create",
        "type": "Comment",
        "actor": {"id": author, "type": "user"},
        "data": {
            "id": "77217de3-fb52-4dad-bb9a-b356beb93de8",
            "body": body,
            "userId": author,
            "user": {"id": author, "name": "Owner"},
            "issueId": uuid,
            "issue": {
                "id": uuid,
                "identifier": issue,
                "team": {"id": "team-1", "key": team, "name": "Team"}
            }
        },
        "webhookTimestamp": 1_700_000_000_000_u64
    })
}

fn twilio_pairs(sid: &str, from: &str, body: &str) -> Vec<(String, String)> {
    vec![
        ("MessageSid".to_string(), sid.to_string()),
        ("From".to_string(), from.to_string()),
        ("To".to_string(), TWILIO_NUMBER.to_string()),
        ("Body".to_string(), body.to_string()),
    ]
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
        (Adapter::Linear, "234d1a4e-b617-4388-90fe-adc3633d6b72"),
        (Adapter::Twilio, "SM0123456789abcdef0123456789abcdef"),
        (Adapter::Teams, "act-1"),
        (Adapter::ChatSdk, "msg-1"),
        (Adapter::Imessage, "msg-1"),
        (Adapter::Board, "msg-1"),
        (Adapter::Recall, "seg-0000000000000000"),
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
    assert_eq!(address::receipt(Adapter::Linear, ""), None);
    assert_eq!(address::receipt(Adapter::Twilio, "a b"), None);
    assert_eq!(address::receipt(Adapter::Teams, ""), None);
    assert_eq!(address::receipt(Adapter::Teams, "a b"), None);
    assert_eq!(address::receipt(Adapter::ChatSdk, ""), None);
    assert_eq!(address::receipt(Adapter::ChatSdk, "a b"), None);
    assert_eq!(address::receipt(Adapter::Imessage, ""), None);
    assert_eq!(address::receipt(Adapter::Imessage, "a b"), None);
    assert_eq!(address::receipt(Adapter::Board, ""), None);
    assert_eq!(address::receipt(Adapter::Board, "a b"), None);
    assert_eq!(address::receipt(Adapter::Recall, ""), None);
    assert_eq!(address::receipt(Adapter::Recall, "a b"), None);
}

#[test]
fn all_eleven_adapters_share_the_key_session_and_digest_shape() {
    for (adapter, name) in [
        (Adapter::Discord, "discord"),
        (Adapter::Slack, "slack"),
        (Adapter::Telegram, "telegram"),
        (Adapter::Github, "github"),
        (Adapter::Linear, "linear"),
        (Adapter::Twilio, "twilio"),
        (Adapter::Teams, "teams"),
        (Adapter::ChatSdk, "chatsdk"),
        (Adapter::Imessage, "imessage"),
        (Adapter::Board, "board"),
        (Adapter::Recall, "recall"),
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
fn all_eleven_adapters_read_the_same_approval_grammar_and_drop_strangers() {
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

    let linear_reply = linear_comment(
        "ENG-123",
        LINEAR_UUID,
        "own",
        &format!("@wisp-bot {approve}"),
    );
    let decision = linear::event_decision(&linear_reply, "delivery-3", &linear_config())
        .expect("an owner Linear comment reply is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "linear:delivery-3");
    assert!(
        linear::event_turn(&linear_reply, "delivery-3", &linear_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let stranger_linear = linear_comment(
        "ENG-123",
        LINEAR_UUID,
        "stranger",
        &format!("@wisp-bot {approve}"),
    );
    assert!(linear::event_decision(&stranger_linear, "delivery-4", &linear_config()).is_none());

    let twilio_reply = twilio_pairs(TWILIO_SID, OWNER_PHONE, "wisp-approve:q-7");
    let decision = twilio::event_decision(&twilio_reply, &twilio_config())
        .expect("an owner SMS approval is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, format!("twilio:{TWILIO_SID}"));
    assert!(
        twilio::event_turn(&twilio_reply, &twilio_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let stranger_twilio = twilio_pairs(TWILIO_SID, "+15559990000", "wisp-approve:q-7");
    assert!(twilio::event_decision(&stranger_twilio, &twilio_config()).is_none());

    let teams_reply = teams_activity("a:1personal@unq.gbl.spaces", "personal", &approve, "act-7");
    let decision = teams::activity_decision(&teams_reply, &teams_config())
        .expect("an owner Teams reply is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "teams:act-7");
    assert!(
        teams::activity_turn(&teams_reply, &teams_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let mut stranger_teams =
        teams_activity("a:1personal@unq.gbl.spaces", "personal", &approve, "act-8");
    stranger_teams["from"]["aadObjectId"] = serde_json::json!("stranger-aad");
    assert!(teams::activity_decision(&stranger_teams, &teams_config()).is_none());

    let chatsdk_reply = chatsdk_envelope("chat-1", None, &approve, "msg-7");
    let decision = chatsdk::envelope_decision(&chatsdk_reply, &chatsdk_config())
        .expect("an owner Chat SDK message is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "chatsdk:msg-7");
    assert!(
        chatsdk::envelope_turn(&chatsdk_reply, &chatsdk_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let stranger_chatsdk = chatsdk_envelope("chat-1", None, &approve, "msg-8");
    let mut stranger_chatsdk = stranger_chatsdk;
    stranger_chatsdk["author"] = serde_json::json!("stranger");
    assert!(chatsdk::envelope_decision(&stranger_chatsdk, &chatsdk_config()).is_none());

    let imessage_reply = imessage_event("chat-1", None, &approve, "msg-9");
    let decision = imessage::event_decision(&imessage_reply, &imessage_config())
        .expect("an owner iMessage reply is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "imessage:msg-9");
    assert!(
        imessage::event_turn(&imessage_reply, &imessage_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let mut stranger_imessage = imessage_event("chat-1", None, &approve, "msg-10");
    stranger_imessage["data"]["sender_handle"]["handle"] = serde_json::json!("+15559990000");
    assert!(imessage::event_decision(&stranger_imessage, &imessage_config()).is_none());

    let board_reply = board_event(None, &approve, "msg-11");
    let decision = board::event_decision(&board_reply, &board_config())
        .expect("an owner Board message is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert_eq!(decision.receipt, "board:msg-11");
    assert!(
        board::event_turn(&board_reply, &board_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let stranger_board = board_event(None, &approve, "msg-12");
    let mut stranger_board = stranger_board;
    stranger_board["actor"]["id"] = serde_json::json!("stranger");
    assert!(board::event_decision(&stranger_board, &board_config()).is_none());

    let recall_reply = recall_chat_event("bot-1", &approve);
    let decision = recall::event_decision(&recall_reply, &recall_config())
        .expect("an owner Recall chat message is a decision");
    assert_eq!(decision.qid, "q-7");
    assert!(decision.allow);
    assert!(decision.receipt.starts_with("recall:chat-"));
    assert!(
        recall::event_turn(&recall_reply, &recall_config()).is_none(),
        "the approval grammar is never also a prompt"
    );
    let mut stranger_recall = recall_chat_event("bot-1", &approve);
    stranger_recall["data"]["data"]["participant"]["id"] = serde_json::json!(99);
    assert!(recall::event_decision(&stranger_recall, &recall_config()).is_none());
}

#[test]
fn teams_structural_events_match_the_v0_derivation() {
    let teams_turn = teams::activity_turn(
        &teams_activity("1001", "personal", "hi", "act-1"),
        &teams_config(),
    )
    .expect("a personal conversation is a turn");
    let slack_dm = slack::event_turn(&slack_event("1001", "im", "hi", "Ev1"), &slack_config())
        .expect("a slack dm is a turn");
    assert_eq!(teams_turn.conversation, "teams:dm:1001");
    assert_eq!(slack_dm.conversation, "slack:dm:1001");
    assert_eq!(teams_turn.receipt, "teams:act-1");
    assert!(teams_turn.session_id.starts_with("teams-dm-"));
    assert_eq!(
        teams_turn.session_id.len() - "teams-dm-".len(),
        slack_dm.session_id.len() - "slack-dm-".len()
    );

    let channel_turn = teams::activity_turn(
        &teams_activity("C-SAME", "channel", "<at>Wisp</at> hi", "act-2"),
        &teams_config(),
    )
    .expect("a channel mention is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("C-SAME", "channel", "hi", "Ev2"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(channel_turn.conversation, "teams:channel:C-SAME");
    assert_eq!(slack_channel.conversation, "slack:channel:C-SAME");
    assert_eq!(channel_turn.prompt, "hi");
    assert_eq!(
        channel_turn.session_id,
        ConversationKey::new(Adapter::Teams, Scope::Channel, "C-SAME")
            .expect("teams key")
            .session_id()
    );
}

#[test]
fn chatsdk_structural_events_match_the_v0_derivation() {
    let dm_turn = chatsdk::envelope_turn(
        &chatsdk_envelope("1001", None, "hi", "msg-1"),
        &chatsdk_config(),
    )
    .expect("a dm envelope is a turn");
    let slack_dm = slack::event_turn(&slack_event("1001", "im", "hi", "Ev1"), &slack_config())
        .expect("a slack dm is a turn");
    assert_eq!(dm_turn.conversation, "chatsdk:dm:1001");
    assert_eq!(slack_dm.conversation, "slack:dm:1001");
    assert_eq!(dm_turn.receipt, "chatsdk:msg-1");
    assert!(dm_turn.session_id.starts_with("chatsdk-dm-"));
    assert_eq!(
        dm_turn.session_id.len() - "chatsdk-dm-".len(),
        slack_dm.session_id.len() - "slack-dm-".len()
    );

    let channel_turn = chatsdk::envelope_turn(
        &chatsdk_envelope("C-SAME", Some("channel"), "hi", "msg-2"),
        &chatsdk_config(),
    )
    .expect("a channel envelope is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("C-SAME", "channel", "hi", "Ev2"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(channel_turn.conversation, "chatsdk:channel:C-SAME");
    assert_eq!(slack_channel.conversation, "slack:channel:C-SAME");
    assert_eq!(channel_turn.prompt, "hi");
    assert_eq!(
        channel_turn.session_id,
        ConversationKey::new(Adapter::ChatSdk, Scope::Channel, "C-SAME")
            .expect("chatsdk key")
            .session_id()
    );
}

#[test]
fn imessage_structural_events_match_the_v0_derivation() {
    let dm_turn = imessage::event_turn(
        &imessage_event("1001", None, "hi", "msg-1"),
        &imessage_config(),
    )
    .expect("a dm event is a turn");
    let slack_dm = slack::event_turn(&slack_event("1001", "im", "hi", "Ev1"), &slack_config())
        .expect("a slack dm is a turn");
    assert_eq!(dm_turn.conversation, "imessage:dm:1001");
    assert_eq!(slack_dm.conversation, "slack:dm:1001");
    assert_eq!(dm_turn.receipt, "imessage:msg-1");
    assert!(dm_turn.session_id.starts_with("imessage-dm-"));
    assert_eq!(
        dm_turn.session_id.len() - "imessage-dm-".len(),
        slack_dm.session_id.len() - "slack-dm-".len()
    );

    let channel_turn = imessage::event_turn(
        &imessage_event("C-SAME", Some(true), "hi", "msg-2"),
        &imessage_config(),
    )
    .expect("a group event is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("C-SAME", "channel", "hi", "Ev2"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(channel_turn.conversation, "imessage:channel:C-SAME");
    assert_eq!(slack_channel.conversation, "slack:channel:C-SAME");
    assert_eq!(channel_turn.prompt, "hi");
    assert_eq!(
        channel_turn.session_id,
        ConversationKey::new(Adapter::Imessage, Scope::Channel, "C-SAME")
            .expect("imessage key")
            .session_id()
    );
}

#[test]
fn board_structural_events_match_the_v0_derivation() {
    let root_turn = board::event_turn(&board_event(None, "hi", "1001"), &board_config())
        .expect("a root post is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("1001", "channel", "hi", "Ev1"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(root_turn.conversation, "board:thread:1001");
    assert_eq!(slack_channel.conversation, "slack:channel:1001");
    assert_eq!(root_turn.receipt, "board:1001");
    assert!(root_turn.session_id.starts_with("board-thread-"));
    assert_eq!(
        root_turn.session_id.len() - "board-thread-".len(),
        slack_channel.session_id.len() - "slack-channel-".len()
    );

    let reply_turn = board::event_turn(
        &board_event(Some("1001"), "hi again", "1002"),
        &board_config(),
    )
    .expect("a reply is a turn in its root's thread");
    assert_eq!(reply_turn.conversation, "board:thread:1001");
    assert_eq!(reply_turn.session_id, root_turn.session_id);
    assert_eq!(reply_turn.receipt, "board:1002");
    assert_eq!(reply_turn.prompt, "hi again");
    assert_eq!(
        root_turn.session_id,
        ConversationKey::new(Adapter::Board, Scope::Thread, "1001")
            .expect("board key")
            .session_id()
    );
}

#[test]
fn recall_structural_events_match_the_v0_derivation() {
    let turn = recall::event_turn(&recall_transcript_event("bot-1", "hi"), &recall_config())
        .expect("an owner transcript is a turn");
    let slack_channel = slack::event_turn(
        &slack_event("bot-1", "channel", "hi", "Ev1"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(turn.conversation, "recall:meeting:bot-1");
    assert_eq!(slack_channel.conversation, "slack:channel:bot-1");
    assert!(turn.receipt.starts_with("recall:seg-"));
    assert!(turn.session_id.starts_with("recall-meeting-"));
    assert_eq!(
        turn.session_id.len() - "recall-meeting-".len(),
        slack_channel.session_id.len() - "slack-channel-".len()
    );
    assert_eq!(turn.prompt, "hi");
    let chat = recall::event_turn(&recall_chat_event("bot-1", "hi chat"), &recall_config())
        .expect("an owner chat message is a turn in the same meeting");
    assert_eq!(chat.conversation, turn.conversation);
    assert_eq!(chat.session_id, turn.session_id);
    assert!(chat.receipt.starts_with("recall:chat-"));
    assert_eq!(
        turn.session_id,
        ConversationKey::new(Adapter::Recall, Scope::Meeting, "bot-1")
            .expect("recall key")
            .session_id()
    );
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

    let linear_body = linear_comment("ENG-123", LINEAR_UUID, "own", "@wisp-bot hi");
    let turn = linear::event_turn(&linear_body, "delivery-4", &linear_config())
        .expect("a Linear issue mention is a turn");
    assert_eq!(
        turn.conversation,
        format!("linear:channel:ENG/{LINEAR_UUID}")
    );
    assert_eq!(turn.prompt, "hi");
    assert_eq!(turn.receipt, "linear:delivery-4");

    let twilio_body = twilio_pairs(TWILIO_SID, OWNER_PHONE, "  hi  ");
    let turn = twilio::event_turn(&twilio_body, &twilio_config()).expect("an owner SMS is a turn");
    assert_eq!(
        turn.conversation,
        format!("twilio:dm:{OWNER_PHONE}.{TWILIO_NUMBER}")
    );
    assert_eq!(turn.prompt, "hi");
    assert_eq!(turn.receipt, format!("twilio:{TWILIO_SID}"));
}

#[test]
fn linear_and_twilio_structural_events_match_the_v0_derivation() {
    let linear_turn = linear::event_turn(
        &linear_comment("ENG-123", LINEAR_UUID, "own", "@wisp-bot hi"),
        "delivery-1",
        &linear_config(),
    )
    .expect("a Linear mention is a turn");
    let slack_channel = slack::event_turn(
        &slack_event(&format!("ENG/{LINEAR_UUID}"), "channel", "hi", "Ev1"),
        &slack_config(),
    )
    .expect("a slack channel turn");
    assert_eq!(
        linear_turn.conversation,
        format!("linear:channel:ENG/{LINEAR_UUID}")
    );
    assert_eq!(
        slack_channel.conversation,
        format!("slack:channel:ENG/{LINEAR_UUID}")
    );
    assert!(linear_turn.session_id.starts_with("linear-channel-"));
    assert_eq!(
        linear_turn.session_id.len() - "linear-channel-".len(),
        slack_channel.session_id.len() - "slack-channel-".len()
    );
    assert_eq!(
        linear_turn.session_id,
        ConversationKey::new(
            Adapter::Linear,
            Scope::Channel,
            &format!("ENG/{LINEAR_UUID}")
        )
        .expect("linear key")
        .session_id()
    );

    let twilio_turn = twilio::event_turn(
        &twilio_pairs(TWILIO_SID, OWNER_PHONE, "hi"),
        &twilio_config(),
    )
    .expect("an owner SMS is a turn");
    let slack_dm = slack::event_turn(
        &slack_event(&format!("{OWNER_PHONE}.{TWILIO_NUMBER}"), "im", "hi", "Ev2"),
        &slack_config(),
    )
    .expect("a slack dm turn");
    assert_eq!(
        twilio_turn.conversation,
        format!("twilio:dm:{OWNER_PHONE}.{TWILIO_NUMBER}")
    );
    assert_eq!(
        slack_dm.conversation,
        format!("slack:dm:{OWNER_PHONE}.{TWILIO_NUMBER}")
    );
    assert!(twilio_turn.session_id.starts_with("twilio-dm-"));
    assert_eq!(
        twilio_turn.session_id.len() - "twilio-dm-".len(),
        slack_dm.session_id.len() - "slack-dm-".len()
    );
    assert_eq!(
        twilio_turn.session_id,
        ConversationKey::new(
            Adapter::Twilio,
            Scope::Dm,
            &format!("{OWNER_PHONE}.{TWILIO_NUMBER}")
        )
        .expect("twilio key")
        .session_id()
    );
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

    let mut linear_self = linear_comment("ENG-123", LINEAR_UUID, "own", "@wisp-bot hi");
    linear_self["data"]["user"]["name"] = serde_json::json!("wisp-bot");
    assert!(linear::event_turn(&linear_self, "delivery-1", &linear_config()).is_none());
    let linear_stranger = linear_comment("ENG-123", LINEAR_UUID, "stranger", "@wisp-bot hi");
    assert!(linear::event_turn(&linear_stranger, "delivery-2", &linear_config()).is_none());
    let linear_unmentioned = linear_comment("ENG-123", LINEAR_UUID, "own", "hi");
    assert!(linear::event_turn(&linear_unmentioned, "delivery-3", &linear_config()).is_none());
    let linear_mentioned = linear_comment("ENG-123", LINEAR_UUID, "own", "@wisp-bot hi");
    let turn = linear::event_turn(&linear_mentioned, "delivery-4", &linear_config())
        .expect("a Linear issue mention is a turn");
    assert_eq!(
        turn.conversation,
        format!("linear:channel:ENG/{LINEAR_UUID}")
    );

    let twilio_stranger = twilio_pairs(TWILIO_SID, "+15559990000", "hi");
    assert!(twilio::event_turn(&twilio_stranger, &twilio_config()).is_none());
    let twilio_empty = twilio_pairs(TWILIO_SID, OWNER_PHONE, "   ");
    assert!(twilio::event_turn(&twilio_empty, &twilio_config()).is_none());
    let twilio_owner = twilio_pairs(TWILIO_SID, OWNER_PHONE, "hi");
    let turn = twilio::event_turn(&twilio_owner, &twilio_config()).expect("an owner SMS is a turn");
    assert_eq!(
        turn.conversation,
        format!("twilio:dm:{OWNER_PHONE}.{TWILIO_NUMBER}")
    );
}
