//! Integration tests for `wisp channels list`: the messaging adapter
//! listing surface (`docs/design/channels-v0.md`).
//!
//! The listing is read-only: it prints env-name configuration state and
//! never a value, starts no loop, and makes no network call.
use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn listing(env: &[(&str, &str)], args: &[&str]) -> std::process::Output {
    let mut command = Command::new(wisp());
    command.env_clear().args(args);
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("the wisp binary runs")
}

#[test]
fn channels_list_prints_both_adapters_with_env_state_and_never_a_value() {
    let output = listing(
        &[
            ("WISP_DISCORD_TOKEN", "super-secret-discord-value"),
            ("WISP_SLACK_SIGNING_SECRET", "super-secret-slack-value"),
        ],
        &["channels", "list"],
    );
    assert!(
        output.status.success(),
        "status {:?}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines.len(), 2, "{stdout}");
    assert!(
        lines[0].starts_with("discord discord gateway channel "),
        "{stdout}"
    );
    assert!(
        lines[0].contains("token=WISP_DISCORD_TOKEN:set"),
        "{stdout}"
    );
    assert!(
        lines[0].contains("owner=WISP_DISCORD_OWNER_ID:unset"),
        "{stdout}"
    );
    assert!(
        lines[1].starts_with("slack slack webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[1].contains("signing_secret=WISP_SLACK_SIGNING_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[1].contains("bot_token=WISP_SLACK_BOT_TOKEN:unset"),
        "{stdout}"
    );
    assert!(!stdout.contains("super-secret"), "{stdout}");
}

#[test]
fn channels_help_and_usage_errors_have_distinct_exit_codes() {
    let help = listing(&[], &["channels", "--help"]);
    assert!(help.status.success(), "{:?}", help.status);
    assert_eq!(
        String::from_utf8_lossy(&help.stdout).trim(),
        "usage: wisp channels list"
    );
    let bare = listing(&[], &["channels"]);
    assert_eq!(bare.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&bare.stderr).contains("usage: wisp channels list"));
    let unknown = listing(&[], &["channels", "serve"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty(), "a refused verb prints nothing");
}
