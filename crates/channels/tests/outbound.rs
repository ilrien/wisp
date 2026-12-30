//! Outbound transport contract: both adapters send through the injected
//! `HttpTransport`, and the recording fixture asserts the exact request
//! the host's real sender will have to make.
//!
//! Outbound is fixture-only in this slice (`docs/design/channels-v0.md`):
//! no test here touches the network beyond a recording sender.
mod common;

use std::sync::Arc;

use channels::http::{Header, HttpTransport};
use channels::{
    BoardChannel, ChatSdkChannel, DiscordChannel, GithubChannel, ImessageChannel, LinearChannel,
    RecallChannel, SlackChannel, TeamsChannel, TelegramChannel, TwilioChannel,
};
use common::{EnvGuard, RecordingTransport};
use looplib::channel::{Channel, ChannelReply};
use pluginapi::registry::Disposable;

const LINEAR_ISSUE: &str = "2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9";
const TWILIO_SID: &str = concat!("AC", "0123456789abcdef", "0123456789abcdef");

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

fn telegram(
    bot_token_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> TelegramChannel {
    TelegramChannel {
        secret_token_env: "WISP_TEST_UNSET_TG_SECRET".to_string(),
        bot_token_env: bot_token_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_TG_OWNER".to_string(),
        bot_username_env: "WISP_TEST_UNSET_TG_BOT_USERNAME".to_string(),
        sink: None,
        post: Some(post),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn github(token_env: &str, post: Arc<dyn HttpTransport>, api_base: Option<&str>) -> GithubChannel {
    GithubChannel {
        webhook_secret_env: "WISP_TEST_UNSET_GH_SECRET".to_string(),
        bot_token_env: token_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_GH_OWNER".to_string(),
        bot_login_env: "WISP_TEST_UNSET_GH_BOT_LOGIN".to_string(),
        sink: None,
        post: Some(post),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn linear(
    api_key_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> LinearChannel {
    LinearChannel {
        webhook_secret_env: "WISP_TEST_UNSET_LINEAR_SECRET".to_string(),
        api_key_env: api_key_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_LINEAR_OWNER".to_string(),
        bot_username_env: "WISP_TEST_UNSET_LINEAR_BOT".to_string(),
        sink: None,
        post: Some(post),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn twilio(
    auth_token_env: &str,
    account_sid_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> TwilioChannel {
    TwilioChannel {
        auth_token_env: auth_token_env.to_string(),
        account_sid_env: account_sid_env.to_string(),
        owner_phone_env: "WISP_TEST_UNSET_TWILIO_OWNER".to_string(),
        webhook_url_env: "WISP_TEST_UNSET_TWILIO_URL".to_string(),
        sink: None,
        post: Some(post),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn teams(token_env: &str, post: Arc<dyn HttpTransport>, api_base: Option<&str>) -> TeamsChannel {
    TeamsChannel {
        secret_env: "WISP_TEST_UNSET_TEAMS_SECRET".to_string(),
        token_env: token_env.to_string(),
        owner_id_env: "WISP_TEST_UNSET_TEAMS_OWNER".to_string(),
        bot_name_env: "WISP_TEST_UNSET_TEAMS_BOT".to_string(),
        sink: None,
        post: Some(post),
        api_base: api_base.map(|base| base.to_string()),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn chatsdk(
    reply_url_env: &str,
    reply_token_env: &str,
    post: Arc<dyn HttpTransport>,
) -> ChatSdkChannel {
    ChatSdkChannel {
        secret_env: "WISP_TEST_UNSET_CHATSDK_SECRET".to_string(),
        owner_id_env: "WISP_TEST_UNSET_CHATSDK_OWNER".to_string(),
        reply_url_env: reply_url_env.to_string(),
        reply_token_env: reply_token_env.to_string(),
        sink: None,
        post: Some(post),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn imessage(
    api_key_env: &str,
    api_base_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> ImessageChannel {
    ImessageChannel {
        webhook_secret_env: "WISP_TEST_UNSET_IMESSAGE_SECRET".to_string(),
        owner_handle_env: "WISP_TEST_UNSET_IMESSAGE_OWNER".to_string(),
        api_key_env: api_key_env.to_string(),
        api_base_env: api_base_env.to_string(),
        api_base: api_base.map(|base| base.to_string()),
        sink: None,
        post: Some(post),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn board(
    token_env: &str,
    api_base_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> BoardChannel {
    BoardChannel {
        secret_env: "WISP_TEST_UNSET_BOARD_SECRET".to_string(),
        owner_id_env: "WISP_TEST_UNSET_BOARD_OWNER".to_string(),
        token_env: token_env.to_string(),
        api_base_env: api_base_env.to_string(),
        api_base: api_base.map(|base| base.to_string()),
        sink: None,
        post: Some(post),
        port: 0,
        log: None,
        bound_port: None,
    }
}

fn recall(
    api_key_env: &str,
    api_base_env: &str,
    post: Arc<dyn HttpTransport>,
    api_base: Option<&str>,
) -> RecallChannel {
    RecallChannel {
        verification_secret_env: "WISP_TEST_UNSET_RECALL_SECRET".to_string(),
        owner_id_env: "WISP_TEST_UNSET_RECALL_OWNER".to_string(),
        api_key_env: api_key_env.to_string(),
        api_base_env: api_base_env.to_string(),
        api_base: api_base.map(|base| base.to_string()),
        sink: None,
        post: Some(post),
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
fn a_telegram_reply_posts_send_message_with_chat_and_thread_routing() {
    let _guard = EnvGuard::set("WISP_TEST_TELEGRAM_SEND_TOKEN", "tg-tok");
    let post = RecordingTransport::answering(200, "{\"ok\":true}");
    let mut channel = telegram(
        "WISP_TEST_TELEGRAM_SEND_TOKEN",
        post.clone(),
        Some("http://127.0.0.1:9/"),
    );
    channel
        .deliver(&reply("12345", "hello"))
        .expect("a 200 ok is delivered");
    channel
        .deliver(&reply("-100123:77", "in the topic"))
        .expect("a topic reply is delivered");
    let long = "x".repeat(5000);
    channel
        .deliver(&reply("12345", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 3, "{sent:?}");
    assert_eq!(sent[0].url, "http://127.0.0.1:9/bottg-tok/sendMessage");
    let first: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json body");
    assert_eq!(first["chat_id"], "12345");
    assert_eq!(first["text"], "hello");
    assert!(first.get("message_thread_id").is_none(), "{first}");
    let second: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json body");
    assert_eq!(second["chat_id"], "-100123");
    assert_eq!(second["message_thread_id"], 77);
    assert_eq!(second["text"], "in the topic");
    let third: serde_json::Value = serde_json::from_str(&sent[2].body).expect("json body");
    let text = third["text"].as_str().expect("bounded text");
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");
    assert!(text.encode_utf16().count() <= 4096, "{}", text.len());

    let error = channel
        .deliver(&reply("12345:not-a-number", "hi"))
        .expect_err("a non-numeric thread is refused");
    assert!(error.contains("names no Telegram thread id"), "{error}");
    let error = channel
        .deliver(&reply("12345\r\nX-Injected: 1", "hi"))
        .expect_err("a newline route is refused");
    assert!(error.contains("names no chat"), "{error}");
    assert_eq!(post.recorded().len(), 3, "refused routes send nothing");
}

#[test]
fn a_github_reply_posts_an_issue_comment_to_the_repository_issue() {
    let _guard = EnvGuard::set("WISP_TEST_GITHUB_SEND_TOKEN", "gh-tok");
    let post = RecordingTransport::answering(201, "{\"id\":1}");
    let mut channel = github(
        "WISP_TEST_GITHUB_SEND_TOKEN",
        post.clone(),
        Some("https://api.github.test/"),
    );
    channel
        .deliver(&reply("owner/wisp#42", "hello"))
        .expect("201 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://api.github.test/repos/owner/wisp/issues/42/comments"
    );
    for (name, value) in [
        ("Authorization", "Bearer gh-tok"),
        ("Accept", "application/vnd.github+json"),
        ("X-GitHub-Api-Version", "2026-03-10"),
        ("User-Agent", "wisp-channels"),
    ] {
        assert!(
            sent[0]
                .headers
                .iter()
                .any(|header| header.name == name && header.value == value),
            "{name} missing: {:?}",
            sent[0].headers
        );
    }
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json body");
    assert_eq!(body["body"], "hello");
    for bad in [
        "owner/wisp",
        "owner/wisp#abc",
        "owner/wisp#0",
        "owner/wisp#1/2",
        "../x/y#1",
        "owner/wisp#42\r\nX-Injected: 1",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(error.contains("names no issue"), "{bad:?}: {error}");
    }
    assert_eq!(post.recorded().len(), 1, "refused routes send nothing");
}

#[derive(Debug)]
struct EchoingTransport;

impl HttpTransport for EchoingTransport {
    fn post_json(
        &self,
        url: &str,
        _headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        Err(format!("cannot reach {url}"))
    }

    fn post_form(
        &self,
        url: &str,
        _headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        Err(format!("cannot reach {url}"))
    }
}

#[derive(Debug)]
struct HeaderEchoTransport;

impl HttpTransport for HeaderEchoTransport {
    fn post_json(
        &self,
        _url: &str,
        headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        let joined = headers
            .iter()
            .map(|header| header.value.clone())
            .collect::<Vec<_>>()
            .join(" ");
        Err(format!("refused {joined}"))
    }

    fn post_form(
        &self,
        _url: &str,
        headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        let joined = headers
            .iter()
            .map(|header| header.value.clone())
            .collect::<Vec<_>>()
            .join(" ");
        Err(format!("refused {joined}"))
    }
}

#[derive(Debug)]
struct LeakingTransport(&'static str);

impl HttpTransport for LeakingTransport {
    fn post_json(
        &self,
        _url: &str,
        _headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        Err(format!("refused {}", self.0))
    }

    fn post_form(
        &self,
        _url: &str,
        _headers: &[Header],
        _body: &str,
    ) -> Result<channels::http::HttpResponse, String> {
        Err(format!("refused {}", self.0))
    }
}

#[test]
fn telegram_and_github_send_failures_are_distinct_and_never_echo_the_token() {
    let _tg = EnvGuard::set("WISP_TEST_TG_FAIL_TOKEN", "tg-secret-token");
    let _gh = EnvGuard::set("WISP_TEST_GH_FAIL_TOKEN", "gh-secret-token");

    let refused = RecordingTransport::answering(403, "{}");
    let mut tg = telegram(
        "WISP_TEST_TG_FAIL_TOKEN",
        refused,
        Some("http://127.0.0.1:9"),
    );
    let error = tg
        .deliver(&reply("12345", "hi"))
        .expect_err("403 is a refusal");
    assert!(error.contains("403"), "{error}");
    assert!(!error.contains("tg-secret-token"), "{error}");

    let ok_false =
        RecordingTransport::answering(200, "{\"ok\":false,\"description\":\"chat not found\"}");
    let mut tg = telegram(
        "WISP_TEST_TG_FAIL_TOKEN",
        ok_false,
        Some("http://127.0.0.1:9"),
    );
    let error = tg
        .deliver(&reply("12345", "hi"))
        .expect_err("ok:false is a refusal");
    assert!(error.contains("chat not found"), "{error}");

    let mut echoing = telegram(
        "WISP_TEST_TG_FAIL_TOKEN",
        Arc::new(EchoingTransport),
        Some("http://127.0.0.1:9"),
    );
    let error = echoing
        .deliver(&reply("12345", "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("tg-secret-token"), "{error}");

    let gh_refused = RecordingTransport::answering(422, "{}");
    let mut gh = github(
        "WISP_TEST_GH_FAIL_TOKEN",
        gh_refused,
        Some("https://api.github.test"),
    );
    let error = gh
        .deliver(&reply("owner/wisp#42", "hi"))
        .expect_err("422 is a refusal");
    assert!(error.contains("422"), "{error}");
    assert!(!error.contains("gh-secret-token"), "{error}");

    let down = RecordingTransport::failing();
    let mut gh = github(
        "WISP_TEST_GH_FAIL_TOKEN",
        down,
        Some("https://api.github.test"),
    );
    let error = gh
        .deliver(&reply("owner/wisp#42", "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");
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
fn a_linear_reply_posts_a_comment_create_mutation() {
    let _guard = EnvGuard::set("WISP_TEST_LINEAR_SEND_KEY", "lin-api-key");
    let post = RecordingTransport::answering(
        200,
        r#"{"data":{"commentCreate":{"success":true,"comment":{"id":"c1"}}}}"#,
    );
    let mut channel = linear(
        "WISP_TEST_LINEAR_SEND_KEY",
        post.clone(),
        Some("https://api.linear.test/"),
    );
    channel
        .deliver(&reply(&format!("ENG/{LINEAR_ISSUE}"), "hello linear"))
        .expect("a 200 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].url, "https://api.linear.test/graphql");
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization" && header.value == "lin-api-key"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json body");
    assert!(
        body["query"]
            .as_str()
            .expect("query string")
            .contains("commentCreate"),
        "{body}"
    );
    assert_eq!(body["variables"]["input"]["issueId"], LINEAR_ISSUE);
    assert_eq!(body["variables"]["input"]["body"], "hello linear");

    for bad in [
        "ENG/not-a-uuid".to_string(),
        "ENG".to_string(),
        format!("ENG/{LINEAR_ISSUE}/extra"),
        format!("../x/{LINEAR_ISSUE}"),
        format!("ENG/{LINEAR_ISSUE}\r\nX-Injected: 1"),
    ] {
        let error = channel
            .deliver(&reply(&bad, "hi"))
            .expect_err("route refused");
        assert!(error.contains("names no Linear issue"), "{bad:?}: {error}");
    }
    assert_eq!(post.recorded().len(), 1, "refused routes send nothing");
}

#[test]
fn linear_graphql_refusals_and_transport_failures_are_distinct() {
    let _guard = EnvGuard::set("WISP_TEST_LINEAR_FAIL_KEY", "lin-secret-key");
    let route = format!("ENG/{LINEAR_ISSUE}");

    let errors = RecordingTransport::answering(200, r#"{"errors":[{"message":"nope"}]}"#);
    let mut channel = linear(
        "WISP_TEST_LINEAR_FAIL_KEY",
        errors,
        Some("https://api.linear.test"),
    );
    let error = channel
        .deliver(&reply(&route, "hi"))
        .expect_err("GraphQL errors are a refusal");
    assert!(error.contains("GraphQL errors"), "{error}");
    assert!(!error.contains("lin-secret-key"), "{error}");

    let false_success =
        RecordingTransport::answering(200, r#"{"data":{"commentCreate":{"success":false}}}"#);
    let mut channel = linear(
        "WISP_TEST_LINEAR_FAIL_KEY",
        false_success,
        Some("https://api.linear.test"),
    );
    let error = channel
        .deliver(&reply(&route, "hi"))
        .expect_err("success=false is a refusal");
    assert!(error.contains("success=false"), "{error}");

    let refused = RecordingTransport::answering(500, "{}");
    let mut channel = linear(
        "WISP_TEST_LINEAR_FAIL_KEY",
        refused,
        Some("https://api.linear.test"),
    );
    let error = channel
        .deliver(&reply(&route, "hi"))
        .expect_err("500 is a refusal");
    assert!(error.contains("500"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = linear(
        "WISP_TEST_LINEAR_FAIL_KEY",
        down,
        Some("https://api.linear.test"),
    );
    let error = channel
        .deliver(&reply(&route, "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = linear(
        "WISP_TEST_LINEAR_FAIL_KEY",
        Arc::new(HeaderEchoTransport),
        Some("https://api.linear.test"),
    );
    let error = leaking
        .deliver(&reply(&route, "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("lin-secret-key"), "{error}");
}

#[test]
fn a_twilio_reply_posts_a_form_request_to_the_messages_api() {
    let _auth = EnvGuard::set("WISP_TEST_TWILIO_AUTH", "twilio-secret-token");
    let _sid = EnvGuard::set("WISP_TEST_TWILIO_SID", TWILIO_SID);
    let post = RecordingTransport::answering(201, r#"{"sid":"SM1"}"#);
    let mut channel = twilio(
        "WISP_TEST_TWILIO_AUTH",
        "WISP_TEST_TWILIO_SID",
        post.clone(),
        Some("https://api.twilio.test/"),
    );
    channel
        .deliver(&reply("+15550001111.+15552223333", "hello sms"))
        .expect("201 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        format!("https://api.twilio.test/2010-04-01/Accounts/{TWILIO_SID}/Messages.json")
    );
    assert_eq!(sent[0].content_type, "application/x-www-form-urlencoded");
    let expected_auth = format!(
        "Basic {}",
        channels::sign::base64_encode(format!("{TWILIO_SID}:twilio-secret-token").as_bytes())
    );
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization" && header.value == expected_auth),
        "{:?}",
        sent[0].headers
    );
    assert_eq!(
        sent[0].body,
        "To=%2B15550001111&From=%2B15552223333&Body=hello+sms"
    );
    let decoded = channels::http::form_decode_pairs(&sent[0].body).expect("form body");
    assert_eq!(
        decoded,
        vec![
            ("To".to_string(), "+15550001111".to_string()),
            ("From".to_string(), "+15552223333".to_string()),
            ("Body".to_string(), "hello sms".to_string())
        ]
    );

    let long = "x".repeat(2000);
    channel
        .deliver(&reply("+15550001111.+15552223333", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let decoded = channels::http::form_decode_pairs(&sent[1].body).expect("form body");
    let body = decoded
        .iter()
        .find(|(name, _)| name == "Body")
        .map(|(_, value)| value)
        .expect("Body field");
    assert_eq!(body.chars().count(), 1600);
    assert!(body.ends_with("\n…[truncated]"), "{body:?}");

    for bad in [
        "+15550001111".to_string(),
        "+15550001111.".to_string(),
        "01550001111.+15552223333".to_string(),
        "whatsapp:+15550001111.+15552223333".to_string(),
        "+15550001111.+15552223333\r\nX-Injected: 1".to_string(),
        "+15550001111.+15552223333.extra".to_string(),
    ] {
        let error = channel
            .deliver(&reply(&bad, "hi"))
            .expect_err("route refused");
        assert!(
            error.contains("names no Twilio conversation"),
            "{bad:?}: {error}"
        );
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn twilio_refusals_and_transport_failures_are_distinct_and_scrub_credentials() {
    let _auth = EnvGuard::set("WISP_TEST_TWILIO_FAIL_AUTH", "twilio-leak-token");
    let _sid = EnvGuard::set("WISP_TEST_TWILIO_FAIL_SID", TWILIO_SID);
    let route = "+15550001111.+15552223333";

    let refused = RecordingTransport::answering(401, "{}");
    let mut channel = twilio(
        "WISP_TEST_TWILIO_FAIL_AUTH",
        "WISP_TEST_TWILIO_FAIL_SID",
        refused,
        Some("https://api.twilio.test"),
    );
    let error = channel
        .deliver(&reply(route, "hi"))
        .expect_err("401 is a refusal");
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("twilio-leak-token"), "{error}");
    assert!(!error.contains(TWILIO_SID), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = twilio(
        "WISP_TEST_TWILIO_FAIL_AUTH",
        "WISP_TEST_TWILIO_FAIL_SID",
        down,
        Some("https://api.twilio.test"),
    );
    let error = channel
        .deliver(&reply(route, "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut echoing = twilio(
        "WISP_TEST_TWILIO_FAIL_AUTH",
        "WISP_TEST_TWILIO_FAIL_SID",
        Arc::new(EchoingTransport),
        Some("https://api.twilio.test"),
    );
    let error = echoing
        .deliver(&reply(route, "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains(TWILIO_SID), "{error}");

    let mut leaking = twilio(
        "WISP_TEST_TWILIO_FAIL_AUTH",
        "WISP_TEST_TWILIO_FAIL_SID",
        Arc::new(LeakingTransport("twilio-leak-token")),
        Some("https://api.twilio.test"),
    );
    let error = leaking
        .deliver(&reply(route, "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("twilio-leak-token"), "{error}");

    let _bad_sid = EnvGuard::set("WISP_TEST_TWILIO_BAD_SID", "ACnothex");
    let post = RecordingTransport::answering(201, "{}");
    let mut bad_sid = twilio(
        "WISP_TEST_TWILIO_FAIL_AUTH",
        "WISP_TEST_TWILIO_BAD_SID",
        post.clone(),
        Some("https://api.twilio.test"),
    );
    let error = bad_sid
        .deliver(&reply(route, "hi"))
        .expect_err("a bad account sid is refused");
    assert!(error.contains("not an AC sid"), "{error}");
    assert!(post.recorded().is_empty());
}

#[test]
fn a_teams_reply_posts_a_bot_framework_connector_activity() {
    let _token = EnvGuard::set("WISP_TEST_TEAMS_SEND_TOKEN", "teams-token-value");
    let post = RecordingTransport::answering(201, r#"{"id":"act-1"}"#);
    let mut channel = teams(
        "WISP_TEST_TEAMS_SEND_TOKEN",
        post.clone(),
        Some("https://smba.teams.test/teams/"),
    );
    channel
        .deliver(&reply("19:abc@thread.tacv2", "hello teams"))
        .expect("201 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://smba.teams.test/teams/v3/conversations/19:abc@thread.tacv2/activities"
    );
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization"
                && header.value == "Bearer teams-token-value"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json activity body");
    assert_eq!(body["type"], "message");
    assert_eq!(body["text"], "hello teams");

    let long = "x".repeat(9000);
    channel
        .deliver(&reply("19:abc@thread.tacv2", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json activity body");
    let text = body["text"].as_str().expect("text");
    assert_eq!(text.len(), 8192);
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");

    for bad in [
        "",
        "19:abc/../other",
        "19:abc?x=1",
        "19:abc#frag",
        "19:abc\r\nX-Injected: 1",
        "a b",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(
            error.contains("names no Teams conversation"),
            "{bad:?}: {error}"
        );
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn teams_refusals_and_transport_failures_are_distinct_and_scrub_the_token() {
    let _token = EnvGuard::set("WISP_TEST_TEAMS_FAIL_TOKEN", "teams-leak-token");
    let route = "19:abc@thread.tacv2";

    let refused = RecordingTransport::answering(401, "{}");
    let mut channel = teams(
        "WISP_TEST_TEAMS_FAIL_TOKEN",
        refused,
        Some("https://smba.teams.test"),
    );
    let error = channel
        .deliver(&reply(route, "hi"))
        .expect_err("401 is a refusal");
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("teams-leak-token"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = teams(
        "WISP_TEST_TEAMS_FAIL_TOKEN",
        down,
        Some("https://smba.teams.test"),
    );
    let error = channel
        .deliver(&reply(route, "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = teams(
        "WISP_TEST_TEAMS_FAIL_TOKEN",
        Arc::new(LeakingTransport("teams-leak-token")),
        Some("https://smba.teams.test"),
    );
    let error = leaking
        .deliver(&reply(route, "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("teams-leak-token"), "{error}");
}

#[test]
fn a_chatsdk_reply_posts_the_conversation_and_text_json() {
    let _url = EnvGuard::set("WISP_TEST_CHATSDK_SEND_URL", "https://chat.test/reply");
    let _token = EnvGuard::set("WISP_TEST_CHATSDK_SEND_TOKEN", "chat-token-value");
    let post = RecordingTransport::answering(200, r#"{"ok":true}"#);
    let mut channel = chatsdk(
        "WISP_TEST_CHATSDK_SEND_URL",
        "WISP_TEST_CHATSDK_SEND_TOKEN",
        post.clone(),
    );
    channel
        .deliver(&reply("room-1", "hello chat"))
        .expect("200 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].url, "https://chat.test/reply");
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization"
                && header.value == "Bearer chat-token-value"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json reply body");
    assert_eq!(body["conversation"], "room-1");
    assert_eq!(body["text"], "hello chat");

    let long = "x".repeat(9000);
    channel
        .deliver(&reply("room-1", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json reply body");
    let text = body["text"].as_str().expect("text");
    assert_eq!(text.len(), 8192);
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");

    for bad in [
        "",
        "room/../other",
        "room?x=1",
        "room#frag",
        "room\r\nX-Injected: 1",
        "a b",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(
            error.contains("names no Chat SDK conversation"),
            "{bad:?}: {error}"
        );
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn a_chatsdk_reply_omits_the_authorization_header_without_a_token() {
    let _url = EnvGuard::set("WISP_TEST_CHATSDK_NOAUTH_URL", "https://chat.test/reply");
    let post = RecordingTransport::answering(200, r#"{"ok":true}"#);
    let mut channel = chatsdk(
        "WISP_TEST_CHATSDK_NOAUTH_URL",
        "WISP_TEST_UNSET_CHATSDK_TOKEN",
        post.clone(),
    );
    channel
        .deliver(&reply("room-1", "hello"))
        .expect("200 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert!(
        sent[0]
            .headers
            .iter()
            .all(|header| header.name != "Authorization"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json reply body");
    assert_eq!(body["conversation"], "room-1");
    assert_eq!(body["text"], "hello");
}

#[test]
fn chatsdk_refusals_and_transport_failures_are_distinct_and_scrub_the_token() {
    let _url = EnvGuard::set("WISP_TEST_CHATSDK_FAIL_URL", "https://chat.test/reply");
    let _token = EnvGuard::set("WISP_TEST_CHATSDK_FAIL_TOKEN", "chat-leak-token");

    let refused = RecordingTransport::answering(401, "{}");
    let mut channel = chatsdk(
        "WISP_TEST_CHATSDK_FAIL_URL",
        "WISP_TEST_CHATSDK_FAIL_TOKEN",
        refused,
    );
    let error = channel
        .deliver(&reply("room-1", "hi"))
        .expect_err("401 is a refusal");
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("chat-leak-token"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = chatsdk(
        "WISP_TEST_CHATSDK_FAIL_URL",
        "WISP_TEST_CHATSDK_FAIL_TOKEN",
        down,
    );
    let error = channel
        .deliver(&reply("room-1", "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = chatsdk(
        "WISP_TEST_CHATSDK_FAIL_URL",
        "WISP_TEST_CHATSDK_FAIL_TOKEN",
        Arc::new(LeakingTransport("chat-leak-token")),
    );
    let error = leaking
        .deliver(&reply("room-1", "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("chat-leak-token"), "{error}");

    let mut unset_url = chatsdk(
        "WISP_TEST_UNSET_CHATSDK_URL",
        "WISP_TEST_CHATSDK_FAIL_TOKEN",
        RecordingTransport::answering(200, "{}"),
    );
    let error = unset_url
        .deliver(&reply("room-1", "hi"))
        .expect_err("reply URL unset");
    assert!(error.contains("WISP_TEST_UNSET_CHATSDK_URL"), "{error}");
}

#[test]
fn an_imessage_reply_posts_the_message_parts_json_to_the_chat_endpoint() {
    let _token = EnvGuard::set("WISP_TEST_IMESSAGE_SEND_TOKEN", "imessage-token-value");
    let _base = EnvGuard::set(
        "WISP_TEST_IMESSAGE_SEND_BASE",
        "https://api.linq.test/api/partner",
    );
    let post = RecordingTransport::answering(200, r#"{"id":"msg-reply"}"#);
    let mut channel = imessage(
        "WISP_TEST_IMESSAGE_SEND_TOKEN",
        "WISP_TEST_IMESSAGE_SEND_BASE",
        post.clone(),
        None,
    );
    channel
        .deliver(&reply("chat-1", "hello imessage"))
        .expect("200 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://api.linq.test/api/partner/v3/chats/chat-1/messages"
    );
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization"
                && header.value == "Bearer imessage-token-value"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json reply body");
    assert_eq!(body["message"]["parts"][0]["type"], "text");
    assert_eq!(body["message"]["parts"][0]["value"], "hello imessage");

    let long = "x".repeat(9000);
    channel
        .deliver(&reply("chat-1", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json reply body");
    let text = body["message"]["parts"][0]["value"].as_str().expect("text");
    assert_eq!(text.len(), 8192);
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");

    let _override_token = EnvGuard::set("WISP_TEST_IMESSAGE_IMPL_TOKEN", "imessage-token-value");
    let override_post = RecordingTransport::answering(200, "{}");
    let mut override_channel = imessage(
        "WISP_TEST_IMESSAGE_IMPL_TOKEN",
        "WISP_TEST_UNSET_IMESSAGE_BASE",
        override_post.clone(),
        Some("http://127.0.0.1:9999/api/partner"),
    );
    override_channel
        .deliver(&reply("chat-2", "override"))
        .expect("an explicit api base overrides the env and default");
    let sent = override_post.recorded();
    assert_eq!(
        sent[0].url,
        "http://127.0.0.1:9999/api/partner/v3/chats/chat-2/messages"
    );

    for bad in [
        "",
        "chat/../other",
        "chat?x=1",
        "chat#frag",
        "chat\r\nX-Injected: 1",
        "a b",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(error.contains("names no iMessage chat"), "{bad:?}: {error}");
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn imessage_refusals_and_transport_failures_are_distinct_and_scrub_the_token() {
    let _token = EnvGuard::set("WISP_TEST_IMESSAGE_FAIL_TOKEN", "imessage-leak-token");
    let _base = EnvGuard::set(
        "WISP_TEST_IMESSAGE_FAIL_BASE",
        "https://api.linq.test/api/partner",
    );

    let refused = RecordingTransport::answering(401, "{}");
    let mut channel = imessage(
        "WISP_TEST_IMESSAGE_FAIL_TOKEN",
        "WISP_TEST_IMESSAGE_FAIL_BASE",
        refused,
        None,
    );
    let error = channel
        .deliver(&reply("chat-1", "hi"))
        .expect_err("401 is a refusal");
    assert!(error.contains("401"), "{error}");
    assert!(!error.contains("imessage-leak-token"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = imessage(
        "WISP_TEST_IMESSAGE_FAIL_TOKEN",
        "WISP_TEST_IMESSAGE_FAIL_BASE",
        down,
        None,
    );
    let error = channel
        .deliver(&reply("chat-1", "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = imessage(
        "WISP_TEST_IMESSAGE_FAIL_TOKEN",
        "WISP_TEST_IMESSAGE_FAIL_BASE",
        Arc::new(LeakingTransport("imessage-leak-token")),
        None,
    );
    let error = leaking
        .deliver(&reply("chat-1", "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("imessage-leak-token"), "{error}");

    let mut unset_token = imessage(
        "WISP_TEST_UNSET_IMESSAGE_TOKEN",
        "WISP_TEST_IMESSAGE_FAIL_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = unset_token
        .deliver(&reply("chat-1", "hi"))
        .expect_err("token unset");
    assert!(error.contains("WISP_TEST_UNSET_IMESSAGE_TOKEN"), "{error}");

    let _bad_base = EnvGuard::set("WISP_TEST_BAD_IMESSAGE_BASE", "ftp://api.linq.test");
    let mut bad_base = imessage(
        "WISP_TEST_IMESSAGE_FAIL_TOKEN",
        "WISP_TEST_BAD_IMESSAGE_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = bad_base
        .deliver(&reply("chat-1", "hi"))
        .expect_err("bad api base");
    assert!(error.contains("absolute http:// or https://"), "{error}");
}

#[test]
fn a_board_reply_posts_the_message_json_to_the_messages_route() {
    let _token = EnvGuard::set("WISP_TEST_BOARD_SEND_TOKEN", "board-token-value");
    let _base = EnvGuard::set(
        "WISP_TEST_BOARD_SEND_BASE",
        "https://api.vercel.test/v1/messageboard",
    );
    let post = RecordingTransport::answering(201, r#"{"message":{"id":"msg-reply"}}"#);
    let mut channel = board(
        "WISP_TEST_BOARD_SEND_TOKEN",
        "WISP_TEST_BOARD_SEND_BASE",
        post.clone(),
        None,
    );
    channel
        .deliver(&reply("msg_0123456789", "hello board"))
        .expect("201 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://api.vercel.test/v1/messageboard/messages"
    );
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization"
                && header.value == "Bearer board-token-value"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json reply body");
    assert_eq!(body["re"], "msg_0123456789");
    assert_eq!(body["text"], "hello board");

    let long = "x".repeat(9000);
    channel
        .deliver(&reply("msg_0123456789", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json reply body");
    let text = body["text"].as_str().expect("text");
    assert_eq!(text.len(), 8192);
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");

    let _override_token = EnvGuard::set("WISP_TEST_BOARD_IMPL_TOKEN", "board-token-value");
    let override_post = RecordingTransport::answering(201, "{}");
    let mut override_channel = board(
        "WISP_TEST_BOARD_IMPL_TOKEN",
        "WISP_TEST_UNSET_BOARD_BASE",
        override_post.clone(),
        Some("http://127.0.0.1:9999/api/board"),
    );
    override_channel
        .deliver(&reply("msg-2", "override"))
        .expect("an explicit api base overrides the env and default");
    let sent = override_post.recorded();
    assert_eq!(sent[0].url, "http://127.0.0.1:9999/api/board/messages");

    let _default_token = EnvGuard::set("WISP_TEST_BOARD_DEFAULT_TOKEN", "board-token-value");
    let default_post = RecordingTransport::answering(201, "{}");
    let mut default_channel = board(
        "WISP_TEST_BOARD_DEFAULT_TOKEN",
        "WISP_TEST_UNSET_BOARD_BASE_X",
        default_post.clone(),
        None,
    );
    default_channel
        .deliver(&reply("msg-3", "default base"))
        .expect("the documented default base is used");
    let sent = default_post.recorded();
    assert_eq!(
        sent[0].url,
        "https://api.vercel.com/v1/messageboard/messages"
    );

    for bad in [
        "",
        "msg/../other",
        "msg?x=1",
        "msg#frag",
        "msg\r\nX-Injected: 1",
        "a b",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(error.contains("names no Board thread"), "{bad:?}: {error}");
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn board_refusals_and_transport_failures_are_distinct_and_scrub_the_token() {
    let _token = EnvGuard::set("WISP_TEST_BOARD_FAIL_TOKEN", "board-leak-token");
    let _base = EnvGuard::set(
        "WISP_TEST_BOARD_FAIL_BASE",
        "https://api.vercel.test/v1/messageboard",
    );

    let refused = RecordingTransport::answering(403, "{}");
    let mut channel = board(
        "WISP_TEST_BOARD_FAIL_TOKEN",
        "WISP_TEST_BOARD_FAIL_BASE",
        refused,
        None,
    );
    let error = channel
        .deliver(&reply("msg-1", "hi"))
        .expect_err("403 is a refusal");
    assert!(error.contains("403"), "{error}");
    assert!(!error.contains("board-leak-token"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = board(
        "WISP_TEST_BOARD_FAIL_TOKEN",
        "WISP_TEST_BOARD_FAIL_BASE",
        down,
        None,
    );
    let error = channel
        .deliver(&reply("msg-1", "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = board(
        "WISP_TEST_BOARD_FAIL_TOKEN",
        "WISP_TEST_BOARD_FAIL_BASE",
        Arc::new(LeakingTransport("board-leak-token")),
        None,
    );
    let error = leaking
        .deliver(&reply("msg-1", "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("board-leak-token"), "{error}");

    let mut unset_token = board(
        "WISP_TEST_UNSET_BOARD_TOKEN",
        "WISP_TEST_BOARD_FAIL_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = unset_token
        .deliver(&reply("msg-1", "hi"))
        .expect_err("token unset");
    assert!(error.contains("WISP_TEST_UNSET_BOARD_TOKEN"), "{error}");

    let _bad_base = EnvGuard::set("WISP_TEST_BAD_BOARD_BASE", "ftp://api.vercel.test");
    let mut bad_base = board(
        "WISP_TEST_BOARD_FAIL_TOKEN",
        "WISP_TEST_BAD_BOARD_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = bad_base
        .deliver(&reply("msg-1", "hi"))
        .expect_err("bad api base");
    assert!(error.contains("absolute http:// or https://"), "{error}");
}

#[test]
fn a_recall_reply_posts_the_message_json_to_send_chat_message() {
    let _key = EnvGuard::set("WISP_TEST_RECALL_SEND_KEY", "recall-api-key");
    let _base = EnvGuard::set(
        "WISP_TEST_RECALL_SEND_BASE",
        "https://us-east-1.recall.test/api/v1",
    );
    let post = RecordingTransport::answering(200, "{}");
    let mut channel = recall(
        "WISP_TEST_RECALL_SEND_KEY",
        "WISP_TEST_RECALL_SEND_BASE",
        post.clone(),
        None,
    );
    channel
        .deliver(&reply("bot-1", "hello meeting"))
        .expect("200 is delivered");
    let sent = post.recorded();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(
        sent[0].url,
        "https://us-east-1.recall.test/api/v1/bot/bot-1/send_chat_message/"
    );
    assert_eq!(sent[0].content_type, "application/json");
    assert!(
        sent[0]
            .headers
            .iter()
            .any(|header| header.name == "Authorization" && header.value == "recall-api-key"),
        "{:?}",
        sent[0].headers
    );
    let body: serde_json::Value = serde_json::from_str(&sent[0].body).expect("json reply body");
    assert_eq!(body["message"], "hello meeting");

    let long = "x".repeat(5000);
    channel
        .deliver(&reply("bot-1", &long))
        .expect("a long reply is clipped");
    let sent = post.recorded();
    assert_eq!(sent.len(), 2);
    let body: serde_json::Value = serde_json::from_str(&sent[1].body).expect("json reply body");
    let text = body["message"].as_str().expect("message");
    assert_eq!(text.len(), 4096);
    assert!(text.ends_with("\n…[truncated]"), "{text:?}");

    let _override_key = EnvGuard::set("WISP_TEST_RECALL_IMPL_KEY", "recall-api-key");
    let override_post = RecordingTransport::answering(200, "{}");
    let mut override_channel = recall(
        "WISP_TEST_RECALL_IMPL_KEY",
        "WISP_TEST_UNSET_RECALL_BASE",
        override_post.clone(),
        Some("http://127.0.0.1:9999/api/v1"),
    );
    override_channel
        .deliver(&reply("bot-2", "override"))
        .expect("an explicit api base overrides the env and default");
    let sent = override_post.recorded();
    assert_eq!(
        sent[0].url,
        "http://127.0.0.1:9999/api/v1/bot/bot-2/send_chat_message/"
    );

    let _default_key = EnvGuard::set("WISP_TEST_RECALL_DEFAULT_KEY", "recall-api-key");
    let default_post = RecordingTransport::answering(200, "{}");
    let mut default_channel = recall(
        "WISP_TEST_RECALL_DEFAULT_KEY",
        "WISP_TEST_UNSET_RECALL_BASE_X",
        default_post.clone(),
        None,
    );
    default_channel
        .deliver(&reply("bot-3", "default base"))
        .expect("the documented default base is used");
    let sent = default_post.recorded();
    assert_eq!(
        sent[0].url,
        "https://us-east-1.recall.ai/api/v1/bot/bot-3/send_chat_message/"
    );

    for bad in [
        "",
        "bot/../other",
        "bot?x=1",
        "bot#frag",
        "bot\r\nX-Injected: 1",
        "a b",
    ] {
        let error = channel
            .deliver(&reply(bad, "hi"))
            .expect_err("route refused");
        assert!(error.contains("names no Recall bot"), "{bad:?}: {error}");
    }
    assert_eq!(post.recorded().len(), 2, "refused routes send nothing");
}

#[test]
fn recall_refusals_and_transport_failures_are_distinct_and_scrub_the_key() {
    let _key = EnvGuard::set("WISP_TEST_RECALL_FAIL_KEY", "recall-leak-key");
    let _base = EnvGuard::set(
        "WISP_TEST_RECALL_FAIL_BASE",
        "https://us-east-1.recall.test/api/v1",
    );

    let refused = RecordingTransport::answering(403, "{}");
    let mut channel = recall(
        "WISP_TEST_RECALL_FAIL_KEY",
        "WISP_TEST_RECALL_FAIL_BASE",
        refused,
        None,
    );
    let error = channel
        .deliver(&reply("bot-1", "hi"))
        .expect_err("403 is a refusal");
    assert!(error.contains("403"), "{error}");
    assert!(!error.contains("recall-leak-key"), "{error}");

    let down = RecordingTransport::failing();
    let mut channel = recall(
        "WISP_TEST_RECALL_FAIL_KEY",
        "WISP_TEST_RECALL_FAIL_BASE",
        down,
        None,
    );
    let error = channel
        .deliver(&reply("bot-1", "hi"))
        .expect_err("transport error");
    assert!(error.contains("connect refused"), "{error}");

    let mut leaking = recall(
        "WISP_TEST_RECALL_FAIL_KEY",
        "WISP_TEST_RECALL_FAIL_BASE",
        Arc::new(LeakingTransport("recall-leak-key")),
        None,
    );
    let error = leaking
        .deliver(&reply("bot-1", "hi"))
        .expect_err("transport error is scrubbed");
    assert!(error.contains("[redacted]"), "{error}");
    assert!(!error.contains("recall-leak-key"), "{error}");

    let mut unset_key = recall(
        "WISP_TEST_UNSET_RECALL_KEY",
        "WISP_TEST_RECALL_FAIL_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = unset_key
        .deliver(&reply("bot-1", "hi"))
        .expect_err("key unset");
    assert!(error.contains("WISP_TEST_UNSET_RECALL_KEY"), "{error}");

    let _bad_base = EnvGuard::set("WISP_TEST_BAD_RECALL_BASE", "ftp://us-east-1.recall.test");
    let mut bad_base = recall(
        "WISP_TEST_RECALL_FAIL_KEY",
        "WISP_TEST_BAD_RECALL_BASE",
        RecordingTransport::answering(200, "{}"),
        None,
    );
    let error = bad_base
        .deliver(&reply("bot-1", "hi"))
        .expect_err("bad api base");
    assert!(error.contains("absolute http:// or https://"), "{error}");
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
    let error = slack_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");

    let _tg_secret = EnvGuard::set("WISP_TEST_START_TG_SECRET", "s");
    let _tg_owner = EnvGuard::set("WISP_TEST_START_TG_OWNER", "4242");
    let mut tg_channel = TelegramChannel {
        secret_token_env: "WISP_TEST_UNSET_TG_SECRET_X".to_string(),
        bot_token_env: "WISP_TEST_START_TG_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_START_TG_OWNER".to_string(),
        bot_username_env: "WISP_TEST_UNSET_TG_BOT_USERNAME".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = tg_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unverified requests"), "{error}");
    tg_channel.secret_token_env = "WISP_TEST_START_TG_SECRET".to_string();
    let error = tg_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");

    let _gh_secret = EnvGuard::set("WISP_TEST_START_GH_SECRET", "s");
    let _gh_owner = EnvGuard::set("WISP_TEST_START_GH_OWNER", "own");
    let mut gh_channel = GithubChannel {
        webhook_secret_env: "WISP_TEST_UNSET_GH_SECRET_X".to_string(),
        bot_token_env: "WISP_TEST_START_GH_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_START_GH_OWNER".to_string(),
        bot_login_env: "WISP_TEST_UNSET_GH_BOT_LOGIN".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = gh_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    gh_channel.webhook_secret_env = "WISP_TEST_START_GH_SECRET".to_string();
    let error = gh_channel.start(stop).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");

    let _lin_secret = EnvGuard::set("WISP_TEST_START_LINEAR_SECRET", "s");
    let _lin_owner = EnvGuard::set("WISP_TEST_START_LINEAR_OWNER", "user-1");
    let mut lin_channel = LinearChannel {
        webhook_secret_env: "WISP_TEST_UNSET_LINEAR_SECRET_X".to_string(),
        api_key_env: "WISP_TEST_START_LINEAR_KEY".to_string(),
        owner_id_env: "WISP_TEST_START_LINEAR_OWNER".to_string(),
        bot_username_env: "WISP_TEST_UNSET_LINEAR_BOT_X".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let error = lin_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    lin_channel.webhook_secret_env = "WISP_TEST_START_LINEAR_SECRET".to_string();
    let error = lin_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");

    let _tw_auth = EnvGuard::set("WISP_TEST_START_TWILIO_AUTH", "auth");
    let _tw_owner = EnvGuard::set("WISP_TEST_START_TWILIO_OWNER", "+15550001111");
    let _tw_sid = EnvGuard::set("WISP_TEST_TWILIO_START_SID", TWILIO_SID);
    let _tw_url = EnvGuard::set(
        "WISP_TEST_START_TWILIO_URL",
        "http://127.0.0.1:9/twilio/webhook",
    );
    let mut tw_channel = TwilioChannel {
        auth_token_env: "WISP_TEST_UNSET_TWILIO_AUTH_X".to_string(),
        account_sid_env: "WISP_TEST_TWILIO_START_SID".to_string(),
        owner_phone_env: "WISP_TEST_START_TWILIO_OWNER".to_string(),
        webhook_url_env: "WISP_TEST_START_TWILIO_URL".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = tw_channel.start(stop.clone()).expect_err("auth unset");
    assert!(error.contains("refuses unverified requests"), "{error}");
    tw_channel.auth_token_env = "WISP_TEST_START_TWILIO_AUTH".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    tw_channel.owner_phone_env = "WISP_TEST_UNSET_TWILIO_OWNER_X".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    tw_channel.owner_phone_env = "WISP_TEST_START_TWILIO_OWNER".to_string();
    tw_channel.account_sid_env = "WISP_TEST_UNSET_TWILIO_SID_X".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("sid unset");
    assert!(error.contains("outbound Messages API"), "{error}");
    tw_channel.account_sid_env = "WISP_TEST_TWILIO_START_SID".to_string();
    tw_channel.webhook_url_env = "WISP_TEST_UNSET_TWILIO_URL_X".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("url unset");
    assert!(error.contains("configured webhook URL"), "{error}");
    tw_channel.webhook_url_env = "WISP_TEST_START_TWILIO_URL".to_string();
    let _bad_owner = EnvGuard::set("WISP_TEST_BAD_TWILIO_OWNER", "+12");
    tw_channel.owner_phone_env = "WISP_TEST_BAD_TWILIO_OWNER".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("bad owner");
    assert!(error.contains("not an E.164"), "{error}");
    tw_channel.owner_phone_env = "WISP_TEST_START_TWILIO_OWNER".to_string();
    let _bad_sid = EnvGuard::set("WISP_TEST_BAD_TWILIO_SID", "ACbad");
    tw_channel.account_sid_env = "WISP_TEST_BAD_TWILIO_SID".to_string();
    let error = tw_channel.start(stop.clone()).expect_err("bad sid");
    assert!(error.contains("not a Twilio account SID"), "{error}");
    tw_channel.account_sid_env = "WISP_TEST_TWILIO_START_SID".to_string();
    let _bad_url = EnvGuard::set("WISP_TEST_BAD_TWILIO_URL", "ftp://example.test/hook");
    tw_channel.webhook_url_env = "WISP_TEST_BAD_TWILIO_URL".to_string();
    let error = tw_channel.start(stop).expect_err("bad url");
    assert!(error.contains("absolute http:// or https://"), "{error}");

    let _teams_secret = EnvGuard::set("WISP_TEST_START_TEAMS_SECRET", "c2VjcmV0");
    let _teams_owner = EnvGuard::set("WISP_TEST_START_TEAMS_OWNER", "aad-own");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut teams_channel = TeamsChannel {
        secret_env: "WISP_TEST_UNSET_TEAMS_SECRET_X".to_string(),
        token_env: "WISP_TEST_START_TEAMS_TOKEN".to_string(),
        owner_id_env: "WISP_TEST_START_TEAMS_OWNER".to_string(),
        bot_name_env: "WISP_TEST_UNSET_TEAMS_BOT_X".to_string(),
        sink: None,
        post: None,
        api_base: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = teams_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    teams_channel.secret_env = "WISP_TEST_START_TEAMS_SECRET".to_string();
    let error = teams_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    teams_channel.owner_id_env = "WISP_TEST_UNSET_TEAMS_OWNER_X".to_string();
    let error = teams_channel.start(stop).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");

    let _chat_secret = EnvGuard::set("WISP_TEST_START_CHATSDK_SECRET", "shared-secret");
    let _chat_owner = EnvGuard::set("WISP_TEST_START_CHATSDK_OWNER", "owner-1");
    let _chat_url = EnvGuard::set("WISP_TEST_START_CHATSDK_URL", "https://chat.test/reply");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut chat_channel = ChatSdkChannel {
        secret_env: "WISP_TEST_UNSET_CHATSDK_SECRET_X".to_string(),
        owner_id_env: "WISP_TEST_START_CHATSDK_OWNER".to_string(),
        reply_url_env: "WISP_TEST_START_CHATSDK_URL".to_string(),
        reply_token_env: "WISP_TEST_UNSET_CHATSDK_TOKEN_X".to_string(),
        sink: None,
        post: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = chat_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    chat_channel.secret_env = "WISP_TEST_START_CHATSDK_SECRET".to_string();
    let error = chat_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    chat_channel.owner_id_env = "WISP_TEST_UNSET_CHATSDK_OWNER_X".to_string();
    let error = chat_channel.start(stop.clone()).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    chat_channel.owner_id_env = "WISP_TEST_START_CHATSDK_OWNER".to_string();
    chat_channel.reply_url_env = "WISP_TEST_UNSET_CHATSDK_URL_X".to_string();
    let error = chat_channel.start(stop.clone()).expect_err("url unset");
    assert!(
        error.contains("outbound replies have no endpoint"),
        "{error}"
    );
    let _bad_chat_url = EnvGuard::set("WISP_TEST_BAD_CHATSDK_URL", "ftp://chat.test/reply");
    chat_channel.reply_url_env = "WISP_TEST_BAD_CHATSDK_URL".to_string();
    let error = chat_channel.start(stop).expect_err("bad url");
    assert!(error.contains("absolute http:// or https://"), "{error}");

    let _im_secret = EnvGuard::set("WISP_TEST_START_IMESSAGE_SECRET", "whsec_c2VjcmV0");
    let _im_owner = EnvGuard::set("WISP_TEST_START_IMESSAGE_OWNER", "+15550001111");
    let _im_key = EnvGuard::set("WISP_TEST_START_IMESSAGE_KEY", "imessage-api-key");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut imessage_channel = ImessageChannel {
        webhook_secret_env: "WISP_TEST_UNSET_IMESSAGE_SECRET_X".to_string(),
        owner_handle_env: "WISP_TEST_START_IMESSAGE_OWNER".to_string(),
        api_key_env: "WISP_TEST_START_IMESSAGE_KEY".to_string(),
        api_base_env: "WISP_TEST_UNSET_IMESSAGE_BASE_X".to_string(),
        api_base: None,
        sink: None,
        post: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = imessage_channel
        .start(stop.clone())
        .expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    let _bad_im_secret = EnvGuard::set("WISP_TEST_BAD_IMESSAGE_SECRET", "not-base64*");
    imessage_channel.webhook_secret_env = "WISP_TEST_BAD_IMESSAGE_SECRET".to_string();
    let error = imessage_channel
        .start(stop.clone())
        .expect_err("secret must decode");
    assert!(error.contains("Standard Webhooks"), "{error}");
    imessage_channel.webhook_secret_env = "WISP_TEST_START_IMESSAGE_SECRET".to_string();
    let error = imessage_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    imessage_channel.owner_handle_env = "WISP_TEST_UNSET_IMESSAGE_OWNER_X".to_string();
    let error = imessage_channel
        .start(stop.clone())
        .expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    imessage_channel.owner_handle_env = "WISP_TEST_START_IMESSAGE_OWNER".to_string();
    imessage_channel.api_key_env = "WISP_TEST_UNSET_IMESSAGE_KEY_X".to_string();
    let error = imessage_channel
        .start(stop.clone())
        .expect_err("api key unset");
    assert!(error.contains("outbound Messages API"), "{error}");
    imessage_channel.api_key_env = "WISP_TEST_START_IMESSAGE_KEY".to_string();
    let _bad_im_base = EnvGuard::set("WISP_TEST_BAD_IMESSAGE_BASE_X", "ftp://api.linq.test");
    imessage_channel.api_base_env = "WISP_TEST_BAD_IMESSAGE_BASE_X".to_string();
    let error = imessage_channel.start(stop).expect_err("bad base");
    assert!(error.contains("absolute http:// or https://"), "{error}");

    let _board_secret = EnvGuard::set("WISP_TEST_START_BOARD_SECRET", "board-secret-value");
    let _board_owner = EnvGuard::set("WISP_TEST_START_BOARD_OWNER", "owner-actor");
    let _board_token = EnvGuard::set("WISP_TEST_START_BOARD_TOKEN", "board-token-value");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut board_channel = BoardChannel {
        secret_env: "WISP_TEST_UNSET_BOARD_SECRET_X".to_string(),
        owner_id_env: "WISP_TEST_START_BOARD_OWNER".to_string(),
        token_env: "WISP_TEST_START_BOARD_TOKEN".to_string(),
        api_base_env: "WISP_TEST_UNSET_BOARD_BASE_X".to_string(),
        api_base: None,
        sink: None,
        post: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = board_channel.start(stop.clone()).expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    board_channel.secret_env = "WISP_TEST_START_BOARD_SECRET".to_string();
    let error = board_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    board_channel.owner_id_env = "WISP_TEST_UNSET_BOARD_OWNER_X".to_string();
    let error = board_channel.start(stop.clone()).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    board_channel.owner_id_env = "WISP_TEST_START_BOARD_OWNER".to_string();
    board_channel.token_env = "WISP_TEST_UNSET_BOARD_TOKEN_X".to_string();
    let error = board_channel.start(stop.clone()).expect_err("token unset");
    assert!(error.contains("outbound Messages API"), "{error}");
    board_channel.token_env = "WISP_TEST_START_BOARD_TOKEN".to_string();
    let _bad_board_base = EnvGuard::set("WISP_TEST_BAD_BOARD_BASE_X", "ftp://api.vercel.test");
    board_channel.api_base_env = "WISP_TEST_BAD_BOARD_BASE_X".to_string();
    let error = board_channel.start(stop).expect_err("bad base");
    assert!(error.contains("absolute http:// or https://"), "{error}");

    let _recall_secret = EnvGuard::set(
        "WISP_TEST_START_RECALL_SECRET",
        &format!("whsec_{}", channels::sign::base64_encode(b"recall-secret")),
    );
    let _recall_owner = EnvGuard::set("WISP_TEST_START_RECALL_OWNER", "42");
    let _recall_key = EnvGuard::set("WISP_TEST_START_RECALL_KEY", "recall-api-key");
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let mut recall_channel = RecallChannel {
        verification_secret_env: "WISP_TEST_UNSET_RECALL_SECRET_X".to_string(),
        owner_id_env: "WISP_TEST_START_RECALL_OWNER".to_string(),
        api_key_env: "WISP_TEST_START_RECALL_KEY".to_string(),
        api_base_env: "WISP_TEST_UNSET_RECALL_BASE_X".to_string(),
        api_base: None,
        sink: None,
        post: None,
        port: 0,
        log: None,
        bound_port: None,
    };
    let error = recall_channel
        .start(stop.clone())
        .expect_err("secret unset");
    assert!(error.contains("refuses unsigned requests"), "{error}");
    recall_channel.verification_secret_env = "WISP_TEST_START_RECALL_SECRET".to_string();
    let error = recall_channel.start(stop.clone()).expect_err("no sink");
    assert!(error.contains("no session sink"), "{error}");
    recall_channel.owner_id_env = "WISP_TEST_UNSET_RECALL_OWNER_X".to_string();
    let error = recall_channel.start(stop.clone()).expect_err("owner unset");
    assert!(error.contains("owner gate"), "{error}");
    recall_channel.owner_id_env = "WISP_TEST_START_RECALL_OWNER".to_string();
    recall_channel.api_key_env = "WISP_TEST_UNSET_RECALL_KEY_X".to_string();
    let error = recall_channel
        .start(stop.clone())
        .expect_err("api key unset");
    assert!(error.contains("outbound Send Chat Message"), "{error}");
    recall_channel.api_key_env = "WISP_TEST_START_RECALL_KEY".to_string();
    let _bad_recall_base = EnvGuard::set("WISP_TEST_BAD_RECALL_BASE_X", "ftp://recall.test");
    recall_channel.api_base_env = "WISP_TEST_BAD_RECALL_BASE_X".to_string();
    let error = recall_channel.start(stop.clone()).expect_err("bad base");
    assert!(error.contains("absolute http:// or https://"), "{error}");
    let _plain_recall_secret = EnvGuard::set("WISP_TEST_PLAIN_RECALL_SECRET", "not-base64*");
    recall_channel.api_base_env = "WISP_TEST_UNSET_RECALL_BASE_X".to_string();
    recall_channel.verification_secret_env = "WISP_TEST_PLAIN_RECALL_SECRET".to_string();
    let error = recall_channel.start(stop).expect_err("secret must decode");
    assert!(error.contains("whsec_ Base64"), "{error}");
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
    let telegram = TelegramChannel::new();
    assert_eq!(Disposable::describe(&telegram), "telegram");
    assert_eq!(Channel::describe(&telegram), "telegram webhook channel");
    let telegram_printed = format!("{telegram:?}");
    assert!(
        telegram_printed.contains("WISP_TELEGRAM_SECRET_TOKEN"),
        "{telegram_printed}"
    );
    let github = GithubChannel::new();
    assert_eq!(Disposable::describe(&github), "github");
    assert_eq!(Channel::describe(&github), "github webhook channel");
    let github_printed = format!("{github:?}");
    assert!(
        github_printed.contains("WISP_GITHUB_WEBHOOK_SECRET"),
        "{github_printed}"
    );
    let linear = LinearChannel::new();
    assert_eq!(Disposable::describe(&linear), "linear");
    assert_eq!(Channel::describe(&linear), "linear webhook channel");
    let linear_printed = format!("{linear:?}");
    assert!(
        linear_printed.contains("WISP_LINEAR_WEBHOOK_SECRET"),
        "{linear_printed}"
    );
    let twilio = TwilioChannel::new();
    assert_eq!(Disposable::describe(&twilio), "twilio");
    assert_eq!(Channel::describe(&twilio), "twilio sms webhook channel");
    let twilio_printed = format!("{twilio:?}");
    assert!(
        twilio_printed.contains("WISP_TWILIO_AUTH_TOKEN"),
        "{twilio_printed}"
    );
    let teams_channel = TeamsChannel::new();
    assert_eq!(Disposable::describe(&teams_channel), "teams");
    assert_eq!(Channel::describe(&teams_channel), "teams webhook channel");
    let teams_printed = format!("{teams_channel:?}");
    assert!(
        teams_printed.contains("WISP_TEAMS_SECRET"),
        "{teams_printed}"
    );
    let chatsdk_channel = ChatSdkChannel::new();
    assert_eq!(Disposable::describe(&chatsdk_channel), "chatsdk");
    assert_eq!(
        Channel::describe(&chatsdk_channel),
        "chatsdk webhook channel"
    );
    let chatsdk_printed = format!("{chatsdk_channel:?}");
    assert!(
        chatsdk_printed.contains("WISP_CHATSDK_SECRET"),
        "{chatsdk_printed}"
    );
    assert!(
        chatsdk_printed.contains("WISP_CHATSDK_REPLY_URL"),
        "{chatsdk_printed}"
    );
    let imessage_channel = ImessageChannel::new();
    assert_eq!(Disposable::describe(&imessage_channel), "imessage");
    assert_eq!(
        Channel::describe(&imessage_channel),
        "imessage webhook channel"
    );
    let imessage_printed = format!("{imessage_channel:?}");
    assert!(
        imessage_printed.contains("WISP_IMESSAGE_WEBHOOK_SECRET"),
        "{imessage_printed}"
    );
    assert!(
        imessage_printed.contains("WISP_IMESSAGE_API_KEY"),
        "{imessage_printed}"
    );
    let board_channel = BoardChannel::new();
    assert_eq!(Disposable::describe(&board_channel), "board");
    assert_eq!(Channel::describe(&board_channel), "board webhook channel");
    let board_printed = format!("{board_channel:?}");
    assert!(
        board_printed.contains("WISP_BOARD_SECRET"),
        "{board_printed}"
    );
    assert!(
        board_printed.contains("WISP_BOARD_TOKEN"),
        "{board_printed}"
    );
    assert!(
        board_printed.contains("WISP_BOARD_OWNER_ID"),
        "{board_printed}"
    );
    let recall_channel = RecallChannel::new();
    assert_eq!(Disposable::describe(&recall_channel), "recall");
    assert_eq!(Channel::describe(&recall_channel), "recall webhook channel");
    let recall_printed = format!("{recall_channel:?}");
    assert!(
        recall_printed.contains("WISP_RECALL_VERIFICATION_SECRET"),
        "{recall_printed}"
    );
    assert!(
        recall_printed.contains("WISP_RECALL_API_KEY"),
        "{recall_printed}"
    );
    assert!(
        recall_printed.contains("WISP_RECALL_OWNER_ID"),
        "{recall_printed}"
    );
}
