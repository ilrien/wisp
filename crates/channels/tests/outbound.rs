//! Outbound transport contract: both adapters send through the injected
//! `HttpTransport`, and the recording fixture asserts the exact request
//! the host's real sender will have to make.
//!
//! Outbound is fixture-only in this slice (`docs/design/channels-v0.md`):
//! no test here touches the network beyond a recording sender.
mod common;

use std::sync::Arc;

use channels::http::{Header, HttpTransport};
use channels::{DiscordChannel, SlackChannel};
use common::{EnvGuard, RecordingTransport};
use looplib::channel::{Channel, ChannelReply};
use pluginapi::registry::Disposable;

fn discord(
    token_env: &str,
    post: Arc<RecordingTransport>,
    api_base: Option<&str>,
) -> DiscordChannel {
    DiscordChannel {
        token_env: token_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_DISCORD_OWNER_ID".to_string(),
        bot_id_env: "WISP_TEST_UNSET_DISCORD_BOT_ID".to_string(),
        sink: None,
        open: None,
        log: None,
        post: Some(post as Arc<dyn HttpTransport>),
        api_base: api_base.map(|base| base.to_string()),
    }
}

fn slack(token_env: &str, post: Arc<RecordingTransport>, api_base: Option<&str>) -> SlackChannel {
    SlackChannel {
        signing_secret_env: "WISP_TEST_UNSET_SLACK_SECRET".to_string(),
        bot_token_env: token_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_SLACK_OWNER_ID".to_string(),
        bot_id_env: "WISP_TEST_UNSET_SLACK_BOT_ID".to_string(),
        sink: None,
        post: Some(post as Arc<dyn HttpTransport>),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn reply(route: &str, text: &str) -> ChannelReply {
    ChannelReply {
        conversation: "discord:dm:c1".to_string(),
        session_id: "discord-dm-00000000000000000000000000000000".to_string(),
        route: route.to_string(),
        text: text.to_string(),
    }
}

#[test]
fn a_discord_reply_posts_to_the_channel_and_the_message_reference() {
    let _guard = EnvGuard::set("WISP_TEST_DISCORD_SEND_TOKEN", "tok");
    let post = RecordingTransport::answering(200, "{}");
    let mut channel = discord(
        "WISP_TEST_DISCORD_SEND_TOKEN",
        post.clone(),
        Some("https://discord.test/"),
    );
    channel
        .deliver(&reply("c1", "hello"))
        .expect("a 200 is delivered");
    channel
        .deliver(&reply("c1:m9", "in the thread"))
        .expect("a thread reply is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://discord.test/api/v10/channels/c1/messages"
    );
    assert!(sent[0]
        .headers
        .iter()
        .any(|header| header.name == "Authorization" && header.value == "Bot tok"));
    let first: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json body");
    assert_eq!(first["content"], "hello");
    assert!(first.get("message_reference").is_none(), "{first}");
    let second: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json body");
    assert_eq!(second["content"], "in the thread");
    assert_eq!(second["message_reference"]["message_id"], "m9");
}

#[test]
fn a_slack_reply_posts_to_the_channel_and_sets_thread_ts_from_the_route() {
    let _guard = EnvGuard::set("WISP_TEST_SLACK_SEND_TOKEN", "xtok");
    let post = RecordingTransport::answering(200, "{\"ok\":true}");
    let mut channel = slack(
        "WISP_TEST_SLACK_SEND_TOKEN",
        post.clone(),
        Some("http://127.0.0.1:9/"),
    );
    channel
        .deliver(&reply("C1", "hello"))
        .expect("a 200 ok is delivered");
    channel
        .deliver(&reply("C1:1700000000.000001", "in the thread"))
        .expect("a thread reply is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert_eq!(sent[0].url, "http://127.0.0.1:9/api/chat.postMessage");
    assert!(sent[0]
        .headers
        .iter()
        .any(|header| header.name == "Authorization" && header.value == "Bearer xtok"));
    let first: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json body");
    assert_eq!(first["channel"], "C1");
    assert_eq!(first["text"], "hello");
    assert!(first.get("thread_ts").is_none(), "{first}");
    let second: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json body");
    assert_eq!(second["channel"], "C1");
    assert_eq!(second["thread_ts"], "1700000000.000001");
    assert_eq!(second["text"], "in the thread");
}

#[test]
fn a_non_2xx_a_json_refusal_and_a_transport_error_are_three_distinct_failures() {
    let _guard = EnvGuard::set("WISP_TEST_DISCORD_SEND_TOKEN", "tok");
    let _slack_guard = EnvGuard::set("WISP_TEST_SLACK_SEND_TOKEN", "xtok");

    let refused = RecordingTransport::answering(403, "{}");
    let mut d = discord(
        "WISP_TEST_DISCORD_SEND_TOKEN",
        refused,
        Some("https://discord.test"),
    );
    let error = d.deliver(&reply("c1", "hi")).expect_err("403 is a refusal");
    assert!(error.contains("403"), "{error}");

    let down = RecordingTransport::failing();
    let mut s = slack(
        "WISP_TEST_SLACK_SEND_TOKEN",
        down.clone(),
        Some("https://slack.test"),
    );
    let error = s.deliver(&reply("C1", "hi")).expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");
    // The next scripted response is a delivered one.
    s.deliver(&reply("C1", "again")).expect("second send");

    let json_refusal =
        RecordingTransport::answering(200, "{\"ok\":false,\"error\":\"channel_not_found\"}");
    let mut s = slack(
        "WISP_TEST_SLACK_SEND_TOKEN",
        json_refusal,
        Some("https://slack.test"),
    );
    let error = s
        .deliver(&reply("C1", "hi"))
        .expect_err("ok:false is a refusal");
    assert!(error.contains("channel_not_found"), "{error}");
}

#[test]
fn a_reply_without_a_configured_endpoint_or_transport_is_refused() {
    let _guard = EnvGuard::set("WISP_TEST_DISCORD_SEND_TOKEN", "tok");
    let post = RecordingTransport::answering(200, "{}");
    let mut no_base = discord("WISP_TEST_DISCORD_SEND_TOKEN", post.clone(), None);
    let error = no_base
        .deliver(&reply("c1", "hi"))
        .expect_err("no endpoint");
    assert!(error.contains("no outbound endpoint"), "{error}");
    let mut no_post = DiscordChannel {
        token_env: "WISP_TEST_DISCORD_SEND_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_UNSET_DISCORD_OWNER_ID".to_string(),
        bot_id_env: "WISP_TEST_UNSET_DISCORD_BOT_ID".to_string(),
        sink: None,
        open: None,
        log: None,
        post: None,
        api_base: Some("https://discord.test".to_string()),
    };
    let error = no_post
        .deliver(&reply("c1", "hi"))
        .expect_err("no transport");
    assert!(error.contains("no transport"), "{error}");
    assert!(post.recorded().is_empty());
}

#[test]
fn a_header_with_a_newline_is_refused_before_any_send() {
    let transport = RecordingTransport::answering(200, "{\"ok\":true}");
    let bad = [Header::new("Authorization", "Bearer x\r\nX-Injected: 1")];
    let error = transport
        .post_json("https://slack.test/api/chat.postMessage", &bad, "{}")
        .expect_err("a newline header is not writable");
    assert!(error.contains("not writable"), "{error}");
    assert!(transport.recorded().is_empty());

    // A newline in an outbound route is refused before the transport too.
    let _guard = EnvGuard::set("WISP_TEST_SLACK_SEND_TOKEN", "xtok");
    let mut channel = slack(
        "WISP_TEST_SLACK_SEND_TOKEN",
        RecordingTransport::answering(200, "{\"ok\":true}"),
        Some("https://slack.test"),
    );
    let error = channel
        .deliver(&reply("C1\r\nX-Injected: 1", "hi"))
        .expect_err("a newline route is refused");
    assert!(error.contains("names no channel"), "{error}");
}

#[test]
fn the_adapters_refuse_to_start_without_an_owner_gate_secret_or_sink() {
    let token = EnvGuard::set("WISP_TEST_START_DISCORD_TOKEN", "tok");
    let owner = EnvGuard::set("WISP_TEST_START_DISCORD_OWNER", "own");
    let mut no_sink = DiscordChannel {
        token_env: "WISP_TEST_START_DISCORD_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_START_DISCORD_OWNER".to_string(),
        bot_id_env: "WISP_TEST_UNSET_DISCORD_BOT_ID".to_string(),
        sink: None,
        open: None,
        log: None,
        post: None,
        api_base: None,
    };
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = no_sink.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    drop(owner);
    let error = no_sink.start(stop.clone()).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    drop(token);
    let mut unset_token = DiscordChannel::new();
    unset_token.token_env = "WISP_TEST_UNSET_DISCORD_TOKEN_X".to_string();
    unset_token.owner_id_env = "WISP_TEST_SET_DISCORD_OWNER_X".to_string();
    let _set_owner = EnvGuard::set("WISP_TEST_SET_DISCORD_OWNER_X", "own");
    let error = unset_token.start(stop.clone()).expect_err("token unset");
    assert!(error.contains("unset"), "{error}");

    let _secret = EnvGuard::set("WISP_TEST_START_SLACK_SECRET", "s");
    let _owner = EnvGuard::set("WISP_TEST_START_SLACK_OWNER", "own");
    let mut slack_channel = SlackChannel {
        signing_secret_env: "WISP_TEST_UNSET_SLACK_SECRET_X".to_string(),
        bot_token_env: "WISP_TEST_START_SLACK_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_START_SLACK_OWNER".to_string(),
        bot_id_env: "WISP_TEST_UNSET_SLACK_BOT_ID".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = slack_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    slack_channel.signing_secret_env = "WISP_TEST_START_SLACK_SECRET".to_string();
    let error = slack_channel.start(stop).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
}

#[test]
fn describing_an_adapter_names_it_and_never_touches_the_network() {
    let channel = DiscordChannel::new();
    assert_eq!(Disposable::describe(&channel), "discord");
    assert_eq!(Channel::describe(&channel), "discord gateway channel");
    let slack_channel = SlackChannel::new();
    assert_eq!(Disposable::describe(&slack_channel), "slack");
    assert_eq!(Channel::describe(&slack_channel), "slack webhook channel");
    let printed = format!("{channel:?}");
    let slack_printed = format!("{slack_channel:?}");
    assert!(printed.contains("WISP_DISCORD_TOKEN"), "{printed}");
    assert!(
        slack_printed.contains("WISP_SLACK_SIGNING_SECRET"),
        "{slack_printed}"
    );
}
