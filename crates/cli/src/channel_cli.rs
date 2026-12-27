//! `wisp channels list`: the messaging adapter listing and configuration
//! surface (`docs/design/channels-v0.md`).
//!
//! The listing names each adapter, the environment variables it reads
//! (by name — set or unset, never the value), and the `describe` string
//! the adapter serves. It performs no network call and starts no loop.
use channels::{DiscordChannel, SlackChannel};
use looplib::channel::Channel;

pub(crate) const USAGE: &str = "usage: wisp channels list";

struct AdapterLine {
    name: &'static str,
    describe: String,
    vars: Vec<(&'static str, String)>,
}

fn adapters() -> Vec<AdapterLine> {
    let discord = DiscordChannel::new();
    let slack = SlackChannel::new();
    vec![
        AdapterLine {
            name: "discord",
            describe: Channel::describe(&discord),
            vars: vec![
                ("token", discord.token_env),
                ("owner", discord.owner_id_env),
                ("bot", discord.bot_id_env),
            ],
        },
        AdapterLine {
            name: "slack",
            describe: Channel::describe(&slack),
            vars: vec![
                ("signing_secret", slack.signing_secret_env),
                ("bot_token", slack.bot_token_env),
                ("owner", slack.owner_id_env),
                ("bot", slack.bot_id_env),
            ],
        },
    ]
}

/// One line per adapter, built against an injected variable lookup so
/// the rendering is testable without touching the process environment.
pub(crate) fn render_list(set: &dyn Fn(&str) -> bool) -> Vec<String> {
    adapters()
        .into_iter()
        .map(|adapter| {
            let vars = adapter
                .vars
                .iter()
                .map(|(role, name)| {
                    format!("{role}={name}:{}", if set(name) { "set" } else { "unset" })
                })
                .collect::<Vec<_>>()
                .join(" ");
            format!("{} {} {vars}", adapter.name, adapter.describe)
        })
        .collect()
}

pub(crate) fn run(args: Vec<String>) -> ! {
    let words: Vec<&str> = args.iter().map(String::as_str).collect();
    match words.as_slice() {
        ["list"] => {
            for line in render_list(&|name| std::env::var_os(name).is_some()) {
                println!("{line}");
            }
            std::process::exit(0);
        }
        ["--help"] | ["-h"] | ["list", "--help"] | ["list", "-h"] => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        _ => {
            eprintln!("channels: {USAGE}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_listing_names_each_adapter_its_env_vars_and_no_values() {
        let lines = render_list(&|name| name == "WISP_DISCORD_TOKEN");
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].contains("discord gateway channel"), "{lines:?}");
        assert!(
            lines[0].contains("token=WISP_DISCORD_TOKEN:set"),
            "{lines:?}"
        );
        assert!(
            lines[0].contains("owner=WISP_DISCORD_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(lines[1].contains("slack webhook channel"), "{lines:?}");
        assert!(
            lines[1].contains("signing_secret=WISP_SLACK_SIGNING_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[1].contains("bot_token=WISP_SLACK_BOT_TOKEN:unset"),
            "{lines:?}"
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("Bearer"), "{joined}");
    }

    #[test]
    fn the_listing_reads_the_adapters_own_default_variable_names() {
        let discord = DiscordChannel::new();
        let slack = SlackChannel::new();
        let lines = render_list(&|_| false);
        assert!(lines[0].contains(&discord.token_env), "{lines:?}");
        assert!(lines[0].contains(&discord.owner_id_env), "{lines:?}");
        assert!(lines[1].contains(&slack.signing_secret_env), "{lines:?}");
        assert!(lines[1].contains(&slack.bot_token_env), "{lines:?}");
        assert!(lines[1].contains(&slack.owner_id_env), "{lines:?}");
    }
}
