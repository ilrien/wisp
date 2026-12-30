//! `wisp channels list` and `wisp channels serve`: the messaging adapter
//! listing and foreground host surface (`docs/design/channels-v0.md`,
//! `docs/design/channels-host-v0.md`).
//!
//! The listing names each adapter, the environment variables it reads
//! (by name — set or unset, never the value), and the `describe` string
//! the adapter serves. It performs no network call and starts no loop.
//! `serve` starts one adapter foreground with the host `SessionSink` and
//! the real outbound sender; required variables are checked before any
//! directory, listener, or gateway is touched.
use crate::channel_host::{ChannelHost, ExecRunner, LogFn, TurnRunner};
use crate::channel_http::RealHttpTransport;
use channels::{
    BoardChannel, ChatSdkChannel, DiscordChannel, GithubChannel, ImessageChannel, LinearChannel,
    RecallChannel, SlackChannel, TeamsChannel, TelegramChannel, TwilioChannel,
};
use looplib::channel::{Channel, ChannelReply, SessionSink};
use std::io::Write;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::Arc;
use std::time::Duration;

pub(crate) const USAGE: &str = "usage: wisp channels list";
pub(crate) const SERVE_USAGE: &str = "usage: wisp channels serve <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ServeAdapter {
    Discord,
    Slack,
    Telegram,
    Github,
    Linear,
    Twilio,
    Teams,
    ChatSdk,
    Imessage,
    Board,
    Recall,
}

impl ServeAdapter {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "discord" => Some(Self::Discord),
            "slack" => Some(Self::Slack),
            "telegram" => Some(Self::Telegram),
            "github" => Some(Self::Github),
            "linear" => Some(Self::Linear),
            "twilio" => Some(Self::Twilio),
            "teams" => Some(Self::Teams),
            "chatsdk" => Some(Self::ChatSdk),
            "imessage" => Some(Self::Imessage),
            "board" => Some(Self::Board),
            "recall" => Some(Self::Recall),
            _ => None,
        }
    }

    pub(crate) fn word(self) -> &'static str {
        match self {
            Self::Discord => "discord",
            Self::Slack => "slack",
            Self::Telegram => "telegram",
            Self::Github => "github",
            Self::Linear => "linear",
            Self::Twilio => "twilio",
            Self::Teams => "teams",
            Self::ChatSdk => "chatsdk",
            Self::Imessage => "imessage",
            Self::Board => "board",
            Self::Recall => "recall",
        }
    }

    pub(crate) fn required_vars(self) -> &'static [&'static str] {
        match self {
            Self::Discord => &["WISP_DISCORD_OWNER_ID", "WISP_DISCORD_TOKEN"],
            Self::Slack => &[
                "WISP_SLACK_OWNER_ID",
                "WISP_SLACK_SIGNING_SECRET",
                "WISP_SLACK_BOT_TOKEN",
            ],
            Self::Telegram => &[
                "WISP_TELEGRAM_OWNER_ID",
                "WISP_TELEGRAM_SECRET_TOKEN",
                "WISP_TELEGRAM_BOT_TOKEN",
            ],
            Self::Github => &[
                "WISP_GITHUB_OWNER_ID",
                "WISP_GITHUB_WEBHOOK_SECRET",
                "WISP_GITHUB_TOKEN",
            ],
            Self::Linear => &[
                "WISP_LINEAR_OWNER_ID",
                "WISP_LINEAR_WEBHOOK_SECRET",
                "WISP_LINEAR_API_KEY",
            ],
            Self::Twilio => &[
                "WISP_TWILIO_OWNER_PHONE",
                "WISP_TWILIO_AUTH_TOKEN",
                "WISP_TWILIO_ACCOUNT_SID",
                "WISP_TWILIO_WEBHOOK_URL",
            ],
            Self::Teams => &[
                "WISP_TEAMS_OWNER_ID",
                "WISP_TEAMS_SECRET",
                "WISP_TEAMS_TOKEN",
            ],
            Self::ChatSdk => &[
                "WISP_CHATSDK_OWNER_ID",
                "WISP_CHATSDK_SECRET",
                "WISP_CHATSDK_REPLY_URL",
            ],
            Self::Imessage => &[
                "WISP_IMESSAGE_OWNER_HANDLE",
                "WISP_IMESSAGE_WEBHOOK_SECRET",
                "WISP_IMESSAGE_API_KEY",
            ],
            Self::Board => &[
                "WISP_BOARD_OWNER_ID",
                "WISP_BOARD_SECRET",
                "WISP_BOARD_TOKEN",
            ],
            Self::Recall => &[
                "WISP_RECALL_OWNER_ID",
                "WISP_RECALL_VERIFICATION_SECRET",
                "WISP_RECALL_API_KEY",
            ],
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServePlan {
    pub(crate) adapter: ServeAdapter,
    pub(crate) dir: PathBuf,
    pub(crate) api_base: Option<String>,
    pub(crate) port: u16,
    pub(crate) demo: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ServeRequest {
    Help,
    Plan(ServePlan),
}

fn validate_api_base(url: &str) -> Result<String, String> {
    if url.is_empty()
        || url.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
        || url.contains(['#', '?'])
    {
        return Err(format!(
            "--api-base must be an absolute http:// or https:// URL without whitespace, query, or fragment; {SERVE_USAGE}"
        ));
    }
    let target = channels::http::Target::parse(url)
        .map_err(|error| format!("--api-base {error}; {SERVE_USAGE}"))?;
    if target.host.is_empty()
        || !target
            .host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_'))
    {
        return Err(format!(
            "--api-base host is not a plain host name; {SERVE_USAGE}"
        ));
    }
    if target.path.contains('\\') {
        return Err(format!(
            "--api-base path contains a backslash; {SERVE_USAGE}"
        ));
    }
    Ok(url.to_string())
}

pub(crate) fn parse_serve(args: &[String]) -> Result<ServeRequest, String> {
    if args.len() == 1 && matches!(args[0].as_str(), "--help" | "-h") {
        return Ok(ServeRequest::Help);
    }
    let Some(first) = args.first() else {
        return Err(format!("serve needs an adapter; {SERVE_USAGE}"));
    };
    let Some(adapter) = ServeAdapter::parse(first) else {
        return Err(format!(
            "unknown serve adapter {first:?}; expected discord, slack, telegram, github, linear, twilio, teams, chatsdk, imessage, board, or recall; {SERVE_USAGE}"
        ));
    };
    let mut dir: Option<PathBuf> = None;
    let mut api_base: Option<String> = None;
    let mut port: Option<u16> = None;
    let mut demo = false;
    let mut index = 1;
    while index < args.len() {
        match args[index].as_str() {
            "--dir" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--dir needs a directory; {SERVE_USAGE}"));
                };
                if value.is_empty() {
                    return Err(format!("--dir needs a non-empty directory; {SERVE_USAGE}"));
                }
                if dir.is_some() {
                    return Err(format!("--dir given twice; {SERVE_USAGE}"));
                }
                dir = Some(PathBuf::from(value));
            }
            "--api-base" => {
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--api-base needs a URL; {SERVE_USAGE}"));
                };
                if api_base.is_some() {
                    return Err(format!("--api-base given twice; {SERVE_USAGE}"));
                }
                api_base = Some(validate_api_base(value)?);
            }
            "--port" => {
                if adapter == ServeAdapter::Discord {
                    return Err(format!(
                        "--port applies only to slack, telegram, github, linear, twilio, teams, chatsdk, imessage, board, and recall; {SERVE_USAGE}"
                    ));
                }
                index += 1;
                let Some(value) = args.get(index) else {
                    return Err(format!("--port needs a port number; {SERVE_USAGE}"));
                };
                if port.is_some() {
                    return Err(format!("--port given twice; {SERVE_USAGE}"));
                }
                let parsed = value
                    .parse::<u16>()
                    .map_err(|_| format!("--port expects a port number; {SERVE_USAGE}"))?;
                port = Some(parsed);
            }
            "--demo" => demo = true,
            other => {
                return Err(format!("unknown serve argument {other:?}; {SERVE_USAGE}"));
            }
        }
        index += 1;
    }
    let Some(dir) = dir else {
        return Err(format!("--dir is required; {SERVE_USAGE}"));
    };
    if adapter == ServeAdapter::ChatSdk && api_base.is_some() {
        return Err(format!(
            "--api-base does not apply to chatsdk: the reply URL comes from WISP_CHATSDK_REPLY_URL; {SERVE_USAGE}"
        ));
    }
    Ok(ServeRequest::Plan(ServePlan {
        adapter,
        dir,
        api_base,
        port: port.unwrap_or(0),
        demo,
    }))
}

/// Checks the adapter's required environment variables by name only.
pub(crate) fn check_required_env(
    adapter: ServeAdapter,
    is_set: &dyn Fn(&str) -> bool,
) -> Result<(), String> {
    let missing: Vec<&str> = adapter
        .required_vars()
        .iter()
        .copied()
        .filter(|name| !is_set(name))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    Err(format!(
        "missing required environment variable(s) for {}: {}",
        adapter.word(),
        missing.join(", ")
    ))
}

fn serve(plan: ServePlan) -> Result<(), String> {
    let runner = ExecRunner::new()?;
    std::fs::create_dir_all(&plan.dir).map_err(|error| {
        format!(
            "cannot create channels directory {}: {error}",
            plan.dir.display()
        )
    })?;
    let stop = crate::stop::StopFlag::new();
    crate::stop::install_sigint(&stop);
    let log: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|line: &str| eprintln!("channels: {line}"));
    let (reply_tx, reply_rx) = mpsc::channel::<ChannelReply>();
    let host_log: LogFn = Arc::clone(&log);
    let runner: Arc<dyn TurnRunner> = Arc::new(runner);
    let host = ChannelHost::new(plan.dir.clone(), plan.demo, runner, reply_tx, host_log);
    let sink: Arc<dyn SessionSink> = Arc::new(host);
    let post: Arc<dyn channels::http::HttpTransport> = Arc::new(RealHttpTransport::new());
    let ServePlan {
        adapter: kind,
        dir: _,
        api_base,
        port,
        demo: _,
    } = plan;
    let mut bound_port: Option<Arc<AtomicU16>> = None;
    let mut adapter: Box<dyn Channel> = match kind {
        ServeAdapter::Discord => {
            let mut discord = DiscordChannel::new();
            discord.sink = Some(Arc::clone(&sink));
            discord.post = Some(Arc::clone(&post));
            discord.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_DISCORD_API.to_string()));
            discord.log = Some(Arc::clone(&log));
            Box::new(discord)
        }
        ServeAdapter::Slack => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut slack = SlackChannel::new();
            slack.port = port;
            slack.sink = Some(Arc::clone(&sink));
            slack.post = Some(Arc::clone(&post));
            slack.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_SLACK_API.to_string()));
            slack.log = Some(Arc::clone(&log));
            slack.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(slack)
        }
        ServeAdapter::Telegram => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut telegram = TelegramChannel::new();
            telegram.port = port;
            telegram.sink = Some(Arc::clone(&sink));
            telegram.post = Some(Arc::clone(&post));
            telegram.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_TELEGRAM_API.to_string()));
            telegram.log = Some(Arc::clone(&log));
            telegram.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(telegram)
        }
        ServeAdapter::Github => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut github = GithubChannel::new();
            github.port = port;
            github.sink = Some(Arc::clone(&sink));
            github.post = Some(Arc::clone(&post));
            github.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_GITHUB_API.to_string()));
            github.log = Some(Arc::clone(&log));
            github.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(github)
        }
        ServeAdapter::Linear => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut linear = LinearChannel::new();
            linear.port = port;
            linear.sink = Some(Arc::clone(&sink));
            linear.post = Some(Arc::clone(&post));
            linear.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_LINEAR_API.to_string()));
            linear.log = Some(Arc::clone(&log));
            linear.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(linear)
        }
        ServeAdapter::Twilio => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut twilio = TwilioChannel::new();
            twilio.port = port;
            twilio.sink = Some(Arc::clone(&sink));
            twilio.post = Some(Arc::clone(&post));
            twilio.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_TWILIO_API.to_string()));
            twilio.log = Some(Arc::clone(&log));
            twilio.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(twilio)
        }
        ServeAdapter::Teams => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut teams = TeamsChannel::new();
            teams.port = port;
            teams.sink = Some(Arc::clone(&sink));
            teams.post = Some(Arc::clone(&post));
            teams.api_base =
                Some(api_base.unwrap_or_else(|| channels::DEFAULT_TEAMS_API.to_string()));
            teams.log = Some(Arc::clone(&log));
            teams.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(teams)
        }
        ServeAdapter::ChatSdk => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut chatsdk = ChatSdkChannel::new();
            chatsdk.port = port;
            chatsdk.sink = Some(Arc::clone(&sink));
            chatsdk.post = Some(Arc::clone(&post));
            chatsdk.log = Some(Arc::clone(&log));
            chatsdk.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(chatsdk)
        }
        ServeAdapter::Imessage => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut imessage = ImessageChannel::new();
            imessage.port = port;
            imessage.sink = Some(Arc::clone(&sink));
            imessage.post = Some(Arc::clone(&post));
            imessage.api_base = api_base;
            imessage.log = Some(Arc::clone(&log));
            imessage.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(imessage)
        }
        ServeAdapter::Board => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut board = BoardChannel::new();
            board.port = port;
            board.sink = Some(Arc::clone(&sink));
            board.post = Some(Arc::clone(&post));
            board.api_base = api_base;
            board.log = Some(Arc::clone(&log));
            board.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(board)
        }
        ServeAdapter::Recall => {
            let slot = Arc::new(AtomicU16::new(0));
            let mut recall = RecallChannel::new();
            recall.port = port;
            recall.sink = Some(Arc::clone(&sink));
            recall.post = Some(Arc::clone(&post));
            recall.api_base = api_base;
            recall.log = Some(Arc::clone(&log));
            recall.bound_port = Some(Arc::clone(&slot));
            bound_port = Some(slot);
            Box::new(recall)
        }
    };
    adapter
        .start(stop.shared())
        .map_err(|error| format!("adapter start failed: {error}"))?;
    match kind {
        ServeAdapter::Discord => {
            println!("Wisp channels serve: discord gateway adapter running");
        }
        ServeAdapter::Slack
        | ServeAdapter::Telegram
        | ServeAdapter::Github
        | ServeAdapter::Linear
        | ServeAdapter::Twilio
        | ServeAdapter::Teams
        | ServeAdapter::ChatSdk
        | ServeAdapter::Imessage
        | ServeAdapter::Board
        | ServeAdapter::Recall => {
            let Some(slot) = bound_port else {
                return Err(format!("{} receiver bound no port", kind.word()));
            };
            let actual = slot.load(Ordering::SeqCst);
            if actual == 0 {
                return Err(format!("{} receiver bound no port", kind.word()));
            }
            match kind {
                ServeAdapter::Slack => {
                    println!("Slack receiver listening at http://127.0.0.1:{actual}/slack/events");
                }
                ServeAdapter::Telegram => {
                    println!(
                        "Telegram receiver listening at http://127.0.0.1:{actual}/telegram/webhook"
                    );
                }
                ServeAdapter::Github => {
                    println!(
                        "GitHub receiver listening at http://127.0.0.1:{actual}/github/webhook"
                    );
                }
                ServeAdapter::Linear => {
                    println!(
                        "Linear receiver listening at http://127.0.0.1:{actual}/linear/webhook"
                    );
                }
                ServeAdapter::Twilio => {
                    println!(
                        "Twilio receiver listening at http://127.0.0.1:{actual}/twilio/webhook"
                    );
                }
                ServeAdapter::Teams => {
                    println!("Teams receiver listening at http://127.0.0.1:{actual}/teams/webhook");
                }
                ServeAdapter::ChatSdk => {
                    println!(
                        "Chat SDK receiver listening at http://127.0.0.1:{actual}/chatsdk/webhook"
                    );
                }
                ServeAdapter::Imessage => {
                    println!(
                        "iMessage receiver listening at http://127.0.0.1:{actual}/imessage/webhook"
                    );
                }
                ServeAdapter::Board => {
                    println!("Board receiver listening at http://127.0.0.1:{actual}/board/webhook");
                }
                ServeAdapter::Recall => {
                    println!(
                        "Recall receiver listening at http://127.0.0.1:{actual}/recall/webhook"
                    );
                }
                ServeAdapter::Discord => {}
            }
        }
    }
    std::io::stdout()
        .flush()
        .map_err(|error| format!("cannot flush stdout: {error}"))?;
    run_foreground(adapter.as_mut(), reply_rx, &stop, &log)
}

fn run_foreground(
    adapter: &mut dyn Channel,
    replies: mpsc::Receiver<ChannelReply>,
    stop: &crate::stop::StopFlag,
    log: &Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<(), String> {
    loop {
        if stop.stopped() {
            return Ok(());
        }
        match replies.recv_timeout(Duration::from_millis(100)) {
            Ok(reply) => {
                if let Err(error) = adapter.deliver(&reply) {
                    log(&format!("outbound reply failed: {error}"));
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}

struct AdapterLine {
    name: &'static str,
    describe: String,
    vars: Vec<(&'static str, String)>,
}

fn adapters() -> Vec<AdapterLine> {
    let discord = DiscordChannel::new();
    let slack = SlackChannel::new();
    let telegram = TelegramChannel::new();
    let github = GithubChannel::new();
    let linear = LinearChannel::new();
    let twilio = TwilioChannel::new();
    let teams = TeamsChannel::new();
    let chatsdk = ChatSdkChannel::new();
    let imessage = ImessageChannel::new();
    let board = BoardChannel::new();
    let recall = RecallChannel::new();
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
        AdapterLine {
            name: "telegram",
            describe: Channel::describe(&telegram),
            vars: vec![
                ("secret_token", telegram.secret_token_env),
                ("bot_token", telegram.bot_token_env),
                ("owner", telegram.owner_id_env),
                ("bot_username", telegram.bot_username_env),
            ],
        },
        AdapterLine {
            name: "github",
            describe: Channel::describe(&github),
            vars: vec![
                ("webhook_secret", github.webhook_secret_env),
                ("token", github.bot_token_env),
                ("owner", github.owner_id_env),
                ("bot_login", github.bot_login_env),
            ],
        },
        AdapterLine {
            name: "linear",
            describe: Channel::describe(&linear),
            vars: vec![
                ("webhook_secret", linear.webhook_secret_env),
                ("api_key", linear.api_key_env),
                ("owner", linear.owner_id_env),
                ("bot_username", linear.bot_username_env),
            ],
        },
        AdapterLine {
            name: "twilio",
            describe: Channel::describe(&twilio),
            vars: vec![
                ("auth_token", twilio.auth_token_env),
                ("account_sid", twilio.account_sid_env),
                ("owner_phone", twilio.owner_phone_env),
                ("webhook_url", twilio.webhook_url_env),
            ],
        },
        AdapterLine {
            name: "teams",
            describe: Channel::describe(&teams),
            vars: vec![
                ("secret", teams.secret_env),
                ("token", teams.token_env),
                ("owner", teams.owner_id_env),
                ("bot_name", teams.bot_name_env),
            ],
        },
        AdapterLine {
            name: "chatsdk",
            describe: Channel::describe(&chatsdk),
            vars: vec![
                ("secret", chatsdk.secret_env),
                ("owner", chatsdk.owner_id_env),
                ("reply_url", chatsdk.reply_url_env),
                ("reply_token", chatsdk.reply_token_env),
            ],
        },
        AdapterLine {
            name: "imessage",
            describe: Channel::describe(&imessage),
            vars: vec![
                ("webhook_secret", imessage.webhook_secret_env),
                ("owner_handle", imessage.owner_handle_env),
                ("api_key", imessage.api_key_env),
                ("api_base", imessage.api_base_env),
            ],
        },
        AdapterLine {
            name: "board",
            describe: Channel::describe(&board),
            vars: vec![
                ("secret", board.secret_env),
                ("owner", board.owner_id_env),
                ("token", board.token_env),
                ("api_base", board.api_base_env),
            ],
        },
        AdapterLine {
            name: "recall",
            describe: Channel::describe(&recall),
            vars: vec![
                ("verification_secret", recall.verification_secret_env),
                ("owner", recall.owner_id_env),
                ("api_key", recall.api_key_env),
                ("api_base", recall.api_base_env),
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
        ["--help"] | ["-h"] => {
            println!("{USAGE}");
            println!("{SERVE_USAGE}");
            std::process::exit(0);
        }
        ["list", "--help"] | ["list", "-h"] => {
            println!("{USAGE}");
            std::process::exit(0);
        }
        ["serve", ..] => run_serve(&args[1..]),
        _ => {
            eprintln!("channels: {USAGE}");
            eprintln!("channels: {SERVE_USAGE}");
            std::process::exit(2);
        }
    }
}

fn run_serve(args: &[String]) -> ! {
    match parse_serve(args) {
        Ok(ServeRequest::Help) => {
            println!("{SERVE_USAGE}");
            std::process::exit(0);
        }
        Ok(ServeRequest::Plan(plan)) => {
            let env_set = |name: &str| {
                std::env::var(name)
                    .map(|value| !value.is_empty())
                    .unwrap_or(false)
            };
            if let Err(error) = check_required_env(plan.adapter, &env_set) {
                eprintln!("channels: {error}");
                std::process::exit(2);
            }
            match serve(plan) {
                Ok(()) => std::process::exit(0),
                Err(error) => {
                    eprintln!("channels: {error}");
                    std::process::exit(1);
                }
            }
        }
        Err(error) => {
            eprintln!("channels: {error}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(words: &[&str]) -> Vec<String> {
        words.iter().map(|word| word.to_string()).collect()
    }

    #[test]
    fn the_listing_names_each_adapter_its_env_vars_and_no_values() {
        let lines = render_list(&|name| name == "WISP_DISCORD_TOKEN");
        assert_eq!(lines.len(), 11, "{lines:?}");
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
        assert!(lines[2].contains("telegram webhook channel"), "{lines:?}");
        assert!(
            lines[2].contains("secret_token=WISP_TELEGRAM_SECRET_TOKEN:unset"),
            "{lines:?}"
        );
        assert!(
            lines[2].contains("bot_username=WISP_TELEGRAM_BOT_USERNAME:unset"),
            "{lines:?}"
        );
        assert!(lines[3].contains("github webhook channel"), "{lines:?}");
        assert!(
            lines[3].contains("webhook_secret=WISP_GITHUB_WEBHOOK_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[3].contains("bot_login=WISP_GITHUB_BOT_LOGIN:unset"),
            "{lines:?}"
        );
        assert!(lines[4].contains("linear webhook channel"), "{lines:?}");
        assert!(
            lines[4].contains("webhook_secret=WISP_LINEAR_WEBHOOK_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[4].contains("api_key=WISP_LINEAR_API_KEY:unset"),
            "{lines:?}"
        );
        assert!(
            lines[4].contains("owner=WISP_LINEAR_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[4].contains("bot_username=WISP_LINEAR_BOT_USERNAME:unset"),
            "{lines:?}"
        );
        assert!(lines[5].contains("twilio sms webhook channel"), "{lines:?}");
        assert!(
            lines[5].contains("auth_token=WISP_TWILIO_AUTH_TOKEN:unset"),
            "{lines:?}"
        );
        assert!(
            lines[5].contains("account_sid=WISP_TWILIO_ACCOUNT_SID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[5].contains("owner_phone=WISP_TWILIO_OWNER_PHONE:unset"),
            "{lines:?}"
        );
        assert!(
            lines[5].contains("webhook_url=WISP_TWILIO_WEBHOOK_URL:unset"),
            "{lines:?}"
        );
        assert!(lines[6].contains("teams webhook channel"), "{lines:?}");
        assert!(
            lines[6].contains("secret=WISP_TEAMS_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[6].contains("token=WISP_TEAMS_TOKEN:unset"),
            "{lines:?}"
        );
        assert!(
            lines[6].contains("owner=WISP_TEAMS_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[6].contains("bot_name=WISP_TEAMS_BOT_NAME:unset"),
            "{lines:?}"
        );
        assert!(lines[7].contains("chatsdk webhook channel"), "{lines:?}");
        assert!(
            lines[7].contains("secret=WISP_CHATSDK_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[7].contains("owner=WISP_CHATSDK_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[7].contains("reply_url=WISP_CHATSDK_REPLY_URL:unset"),
            "{lines:?}"
        );
        assert!(
            lines[7].contains("reply_token=WISP_CHATSDK_REPLY_TOKEN:unset"),
            "{lines:?}"
        );
        assert!(lines[8].contains("imessage webhook channel"), "{lines:?}");
        assert!(
            lines[8].contains("webhook_secret=WISP_IMESSAGE_WEBHOOK_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[8].contains("owner_handle=WISP_IMESSAGE_OWNER_HANDLE:unset"),
            "{lines:?}"
        );
        assert!(
            lines[8].contains("api_key=WISP_IMESSAGE_API_KEY:unset"),
            "{lines:?}"
        );
        assert!(
            lines[8].contains("api_base=WISP_IMESSAGE_API_BASE:unset"),
            "{lines:?}"
        );
        assert!(lines[9].contains("board webhook channel"), "{lines:?}");
        assert!(
            lines[9].contains("secret=WISP_BOARD_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[9].contains("owner=WISP_BOARD_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[9].contains("token=WISP_BOARD_TOKEN:unset"),
            "{lines:?}"
        );
        assert!(
            lines[9].contains("api_base=WISP_BOARD_API_BASE:unset"),
            "{lines:?}"
        );
        assert!(lines[10].contains("recall webhook channel"), "{lines:?}");
        assert!(
            lines[10].contains("verification_secret=WISP_RECALL_VERIFICATION_SECRET:unset"),
            "{lines:?}"
        );
        assert!(
            lines[10].contains("owner=WISP_RECALL_OWNER_ID:unset"),
            "{lines:?}"
        );
        assert!(
            lines[10].contains("api_key=WISP_RECALL_API_KEY:unset"),
            "{lines:?}"
        );
        assert!(
            lines[10].contains("api_base=WISP_RECALL_API_BASE:unset"),
            "{lines:?}"
        );
        let joined = lines.join("\n");
        assert!(!joined.contains("Bearer"), "{joined}");
    }

    #[test]
    fn the_listing_reads_the_adapters_own_default_variable_names() {
        let discord = DiscordChannel::new();
        let slack = SlackChannel::new();
        let telegram = TelegramChannel::new();
        let github = GithubChannel::new();
        let linear = LinearChannel::new();
        let twilio = TwilioChannel::new();
        let teams = TeamsChannel::new();
        let chatsdk = ChatSdkChannel::new();
        let imessage = ImessageChannel::new();
        let board = BoardChannel::new();
        let recall = RecallChannel::new();
        let lines = render_list(&|_| false);
        assert!(lines[0].contains(&discord.token_env), "{lines:?}");
        assert!(lines[0].contains(&discord.owner_id_env), "{lines:?}");
        assert!(lines[1].contains(&slack.signing_secret_env), "{lines:?}");
        assert!(lines[1].contains(&slack.bot_token_env), "{lines:?}");
        assert!(lines[1].contains(&slack.owner_id_env), "{lines:?}");
        assert!(lines[2].contains(&telegram.secret_token_env), "{lines:?}");
        assert!(lines[2].contains(&telegram.bot_token_env), "{lines:?}");
        assert!(lines[2].contains(&telegram.owner_id_env), "{lines:?}");
        assert!(lines[2].contains(&telegram.bot_username_env), "{lines:?}");
        assert!(lines[3].contains(&github.webhook_secret_env), "{lines:?}");
        assert!(lines[3].contains(&github.bot_token_env), "{lines:?}");
        assert!(lines[3].contains(&github.owner_id_env), "{lines:?}");
        assert!(lines[3].contains(&github.bot_login_env), "{lines:?}");
        assert!(lines[4].contains(&linear.webhook_secret_env), "{lines:?}");
        assert!(lines[4].contains(&linear.api_key_env), "{lines:?}");
        assert!(lines[4].contains(&linear.owner_id_env), "{lines:?}");
        assert!(lines[4].contains(&linear.bot_username_env), "{lines:?}");
        assert!(lines[5].contains(&twilio.auth_token_env), "{lines:?}");
        assert!(lines[5].contains(&twilio.account_sid_env), "{lines:?}");
        assert!(lines[5].contains(&twilio.owner_phone_env), "{lines:?}");
        assert!(lines[5].contains(&twilio.webhook_url_env), "{lines:?}");
        assert!(lines[6].contains(&teams.secret_env), "{lines:?}");
        assert!(lines[6].contains(&teams.token_env), "{lines:?}");
        assert!(lines[6].contains(&teams.owner_id_env), "{lines:?}");
        assert!(lines[6].contains(&teams.bot_name_env), "{lines:?}");
        assert!(lines[7].contains(&chatsdk.secret_env), "{lines:?}");
        assert!(lines[7].contains(&chatsdk.owner_id_env), "{lines:?}");
        assert!(lines[7].contains(&chatsdk.reply_url_env), "{lines:?}");
        assert!(lines[7].contains(&chatsdk.reply_token_env), "{lines:?}");
        assert!(lines[8].contains(&imessage.webhook_secret_env), "{lines:?}");
        assert!(lines[8].contains(&imessage.owner_handle_env), "{lines:?}");
        assert!(lines[8].contains(&imessage.api_key_env), "{lines:?}");
        assert!(lines[8].contains(&imessage.api_base_env), "{lines:?}");
        assert!(lines[9].contains(&board.secret_env), "{lines:?}");
        assert!(lines[9].contains(&board.owner_id_env), "{lines:?}");
        assert!(lines[9].contains(&board.token_env), "{lines:?}");
        assert!(lines[9].contains(&board.api_base_env), "{lines:?}");
        assert!(
            lines[10].contains(&recall.verification_secret_env),
            "{lines:?}"
        );
        assert!(lines[10].contains(&recall.owner_id_env), "{lines:?}");
        assert!(lines[10].contains(&recall.api_key_env), "{lines:?}");
        assert!(lines[10].contains(&recall.api_base_env), "{lines:?}");
    }

    #[test]
    fn serve_plan_parses_all_adapters_and_their_flags() {
        let request = parse_serve(&strings(&[
            "slack",
            "--dir",
            "/tmp/channels",
            "--api-base",
            "http://127.0.0.1:9999",
            "--port",
            "0",
            "--demo",
        ]))
        .expect("slack plan");
        assert_eq!(
            request,
            ServeRequest::Plan(ServePlan {
                adapter: ServeAdapter::Slack,
                dir: PathBuf::from("/tmp/channels"),
                api_base: Some("http://127.0.0.1:9999".to_string()),
                port: 0,
                demo: true,
            })
        );
        let request =
            parse_serve(&strings(&["discord", "--dir", "/tmp/channels"])).expect("discord plan");
        assert_eq!(
            request,
            ServeRequest::Plan(ServePlan {
                adapter: ServeAdapter::Discord,
                dir: PathBuf::from("/tmp/channels"),
                api_base: None,
                port: 0,
                demo: false,
            })
        );
        for (word, adapter) in [
            ("telegram", ServeAdapter::Telegram),
            ("github", ServeAdapter::Github),
            ("linear", ServeAdapter::Linear),
            ("twilio", ServeAdapter::Twilio),
            ("teams", ServeAdapter::Teams),
            ("chatsdk", ServeAdapter::ChatSdk),
            ("imessage", ServeAdapter::Imessage),
            ("board", ServeAdapter::Board),
            ("recall", ServeAdapter::Recall),
        ] {
            let request = parse_serve(&strings(&[word, "--dir", "/tmp/channels", "--port", "0"]))
                .expect("receiver plan");
            assert_eq!(
                request,
                ServeRequest::Plan(ServePlan {
                    adapter,
                    dir: PathBuf::from("/tmp/channels"),
                    api_base: None,
                    port: 0,
                    demo: false,
                })
            );
        }
        assert_eq!(
            parse_serve(&strings(&["--help"])).expect("serve help"),
            ServeRequest::Help
        );
        assert_eq!(
            parse_serve(&strings(&["-h"])).expect("serve help"),
            ServeRequest::Help
        );
    }

    #[test]
    fn serve_plan_refuses_bad_shapes_before_touching_anything() {
        let cases: &[&[&str]] = &[
            &[],
            &["bogus", "--dir", "/tmp/channels"],
            &["slack"],
            &["slack", "--dir"],
            &["slack", "--dir", ""],
            &["slack", "--dir", "/a", "--dir", "/b"],
            &["slack", "--dir", "/a", "--port", "not-a-port"],
            &["slack", "--dir", "/a", "--port", "70000"],
            &["discord", "--dir", "/a", "--port", "0"],
            &["slack", "--dir", "/a", "--api-base", "ftp://example.test"],
            &["slack", "--dir", "/a", "--api-base", "http://host/bad path"],
            &["slack", "--dir", "/a", "--api-base", "http://host/#frag"],
            &["slack", "--dir", "/a", "--api-base", "http://host/?q=1"],
            &["slack", "--dir", "/a", "--api-base", "http://user@host"],
            &["slack", "--dir", "/a", "--bogus"],
            &["slack", "extra", "--dir", "/a"],
            &["slack", "--dir", "/a", "--help"],
            &["telegram", "--dir", "/a", "--port", "not-a-port"],
            &["github", "--dir", "/a", "--port", "70000"],
            &["linear", "--dir", "/a", "--port", "70000"],
            &["twilio", "--dir", "/a", "--port", "not-a-port"],
            &["teams", "--dir", "/a", "--port", "70000"],
            &["chatsdk", "--dir", "/a", "--port", "70000"],
            &["imessage", "--dir", "/a", "--port", "70000"],
            &["board", "--dir", "/a", "--port", "70000"],
            &["recall", "--dir", "/a", "--port", "70000"],
            &[
                "chatsdk",
                "--dir",
                "/a",
                "--api-base",
                "http://127.0.0.1:9999",
            ],
        ];
        for case in cases {
            assert!(
                parse_serve(&strings(case)).is_err(),
                "case {case:?} must refuse"
            );
        }
    }

    #[test]
    fn required_env_preflight_names_missing_variables_only() {
        let discord = check_required_env(ServeAdapter::Discord, &|_: &str| false)
            .expect_err("discord needs variables");
        assert!(discord.contains("WISP_DISCORD_OWNER_ID"), "{discord}");
        assert!(discord.contains("WISP_DISCORD_TOKEN"), "{discord}");
        let discord_set =
            |name: &str| name == "WISP_DISCORD_OWNER_ID" || name == "WISP_DISCORD_TOKEN";
        assert!(check_required_env(ServeAdapter::Discord, &discord_set).is_ok());

        let partial =
            check_required_env(ServeAdapter::Slack, &|name| name == "WISP_SLACK_OWNER_ID")
                .expect_err("slack needs the rest");
        assert!(partial.contains("WISP_SLACK_SIGNING_SECRET"), "{partial}");
        assert!(partial.contains("WISP_SLACK_BOT_TOKEN"), "{partial}");
        assert!(
            !partial.contains("WISP_SLACK_OWNER_ID"),
            "satisfied variables are not named as missing: {partial}"
        );
        assert!(!partial.contains("super-secret"), "{partial}");
        assert!(check_required_env(ServeAdapter::Slack, &|_: &str| true).is_ok());

        let telegram = check_required_env(ServeAdapter::Telegram, &|name| {
            name == "WISP_TELEGRAM_OWNER_ID"
        })
        .expect_err("telegram needs the rest");
        assert!(
            telegram.contains("WISP_TELEGRAM_SECRET_TOKEN"),
            "{telegram}"
        );
        assert!(telegram.contains("WISP_TELEGRAM_BOT_TOKEN"), "{telegram}");
        assert!(
            !telegram.contains("WISP_TELEGRAM_OWNER_ID"),
            "satisfied variables are not named as missing: {telegram}"
        );
        assert!(check_required_env(ServeAdapter::Telegram, &|_: &str| true).is_ok());

        let github =
            check_required_env(ServeAdapter::Github, &|name| name == "WISP_GITHUB_OWNER_ID")
                .expect_err("github needs the rest");
        assert!(github.contains("WISP_GITHUB_WEBHOOK_SECRET"), "{github}");
        assert!(github.contains("WISP_GITHUB_TOKEN"), "{github}");
        assert!(
            !github.contains("WISP_GITHUB_OWNER_ID"),
            "satisfied variables are not named as missing: {github}"
        );
        assert!(check_required_env(ServeAdapter::Github, &|_: &str| true).is_ok());

        let linear =
            check_required_env(ServeAdapter::Linear, &|name| name == "WISP_LINEAR_OWNER_ID")
                .expect_err("linear needs the rest");
        assert!(linear.contains("WISP_LINEAR_WEBHOOK_SECRET"), "{linear}");
        assert!(linear.contains("WISP_LINEAR_API_KEY"), "{linear}");
        assert!(
            !linear.contains("WISP_LINEAR_OWNER_ID"),
            "satisfied variables are not named as missing: {linear}"
        );
        assert!(check_required_env(ServeAdapter::Linear, &|_: &str| true).is_ok());

        let twilio = check_required_env(ServeAdapter::Twilio, &|name| {
            name == "WISP_TWILIO_OWNER_PHONE"
        })
        .expect_err("twilio needs the rest");
        assert!(twilio.contains("WISP_TWILIO_AUTH_TOKEN"), "{twilio}");
        assert!(twilio.contains("WISP_TWILIO_ACCOUNT_SID"), "{twilio}");
        assert!(twilio.contains("WISP_TWILIO_WEBHOOK_URL"), "{twilio}");
        assert!(
            !twilio.contains("WISP_TWILIO_OWNER_PHONE"),
            "satisfied variables are not named as missing: {twilio}"
        );
        assert!(check_required_env(ServeAdapter::Twilio, &|_: &str| true).is_ok());

        let teams = check_required_env(ServeAdapter::Teams, &|name| name == "WISP_TEAMS_OWNER_ID")
            .expect_err("teams needs the rest");
        assert!(teams.contains("WISP_TEAMS_SECRET"), "{teams}");
        assert!(teams.contains("WISP_TEAMS_TOKEN"), "{teams}");
        assert!(
            !teams.contains("WISP_TEAMS_OWNER_ID"),
            "satisfied variables are not named as missing: {teams}"
        );
        assert!(check_required_env(ServeAdapter::Teams, &|_: &str| true).is_ok());

        let chatsdk = check_required_env(ServeAdapter::ChatSdk, &|name| {
            name == "WISP_CHATSDK_OWNER_ID"
        })
        .expect_err("chatsdk needs the rest");
        assert!(chatsdk.contains("WISP_CHATSDK_SECRET"), "{chatsdk}");
        assert!(chatsdk.contains("WISP_CHATSDK_REPLY_URL"), "{chatsdk}");
        assert!(
            !chatsdk.contains("WISP_CHATSDK_OWNER_ID"),
            "satisfied variables are not named as missing: {chatsdk}"
        );
        assert!(check_required_env(ServeAdapter::ChatSdk, &|_: &str| true).is_ok());

        let imessage = check_required_env(ServeAdapter::Imessage, &|name| {
            name == "WISP_IMESSAGE_OWNER_HANDLE"
        })
        .expect_err("imessage needs the rest");
        assert!(
            imessage.contains("WISP_IMESSAGE_WEBHOOK_SECRET"),
            "{imessage}"
        );
        assert!(imessage.contains("WISP_IMESSAGE_API_KEY"), "{imessage}");
        assert!(
            !imessage.contains("WISP_IMESSAGE_OWNER_HANDLE"),
            "satisfied variables are not named as missing: {imessage}"
        );
        assert!(check_required_env(ServeAdapter::Imessage, &|_: &str| true).is_ok());

        let board = check_required_env(ServeAdapter::Board, &|name| name == "WISP_BOARD_OWNER_ID")
            .expect_err("board needs the rest");
        assert!(board.contains("WISP_BOARD_SECRET"), "{board}");
        assert!(board.contains("WISP_BOARD_TOKEN"), "{board}");
        assert!(
            !board.contains("WISP_BOARD_OWNER_ID"),
            "satisfied variables are not named as missing: {board}"
        );
        assert!(check_required_env(ServeAdapter::Board, &|_: &str| true).is_ok());

        let recall =
            check_required_env(ServeAdapter::Recall, &|name| name == "WISP_RECALL_OWNER_ID")
                .expect_err("recall needs the rest");
        assert!(
            recall.contains("WISP_RECALL_VERIFICATION_SECRET"),
            "{recall}"
        );
        assert!(recall.contains("WISP_RECALL_API_KEY"), "{recall}");
        assert!(
            !recall.contains("WISP_RECALL_OWNER_ID"),
            "satisfied variables are not named as missing: {recall}"
        );
        assert!(check_required_env(ServeAdapter::Recall, &|_: &str| true).is_ok());
    }

    #[test]
    fn serve_required_vars_match_the_adapters_default_env_names() {
        let discord = DiscordChannel::new();
        let vars = ServeAdapter::Discord.required_vars();
        assert!(vars.contains(&discord.owner_id_env.as_str()));
        assert!(vars.contains(&discord.token_env.as_str()));
        let slack = SlackChannel::new();
        let vars = ServeAdapter::Slack.required_vars();
        assert!(vars.contains(&slack.owner_id_env.as_str()));
        assert!(vars.contains(&slack.signing_secret_env.as_str()));
        assert!(vars.contains(&slack.bot_token_env.as_str()));
        let telegram = TelegramChannel::new();
        let vars = ServeAdapter::Telegram.required_vars();
        assert!(vars.contains(&telegram.owner_id_env.as_str()));
        assert!(vars.contains(&telegram.secret_token_env.as_str()));
        assert!(vars.contains(&telegram.bot_token_env.as_str()));
        assert!(!vars.contains(&telegram.bot_username_env.as_str()));
        let github = GithubChannel::new();
        let vars = ServeAdapter::Github.required_vars();
        assert!(vars.contains(&github.owner_id_env.as_str()));
        assert!(vars.contains(&github.webhook_secret_env.as_str()));
        assert!(vars.contains(&github.bot_token_env.as_str()));
        assert!(!vars.contains(&github.bot_login_env.as_str()));
        let linear = LinearChannel::new();
        let vars = ServeAdapter::Linear.required_vars();
        assert!(vars.contains(&linear.owner_id_env.as_str()));
        assert!(vars.contains(&linear.webhook_secret_env.as_str()));
        assert!(vars.contains(&linear.api_key_env.as_str()));
        assert!(!vars.contains(&linear.bot_username_env.as_str()));
        let twilio = TwilioChannel::new();
        let vars = ServeAdapter::Twilio.required_vars();
        assert!(vars.contains(&twilio.owner_phone_env.as_str()));
        assert!(vars.contains(&twilio.auth_token_env.as_str()));
        assert!(vars.contains(&twilio.account_sid_env.as_str()));
        assert!(vars.contains(&twilio.webhook_url_env.as_str()));
        let teams = TeamsChannel::new();
        let vars = ServeAdapter::Teams.required_vars();
        assert!(vars.contains(&teams.owner_id_env.as_str()));
        assert!(vars.contains(&teams.secret_env.as_str()));
        assert!(vars.contains(&teams.token_env.as_str()));
        assert!(!vars.contains(&teams.bot_name_env.as_str()));
        let chatsdk = ChatSdkChannel::new();
        let vars = ServeAdapter::ChatSdk.required_vars();
        assert!(vars.contains(&chatsdk.owner_id_env.as_str()));
        assert!(vars.contains(&chatsdk.secret_env.as_str()));
        assert!(vars.contains(&chatsdk.reply_url_env.as_str()));
        assert!(!vars.contains(&chatsdk.reply_token_env.as_str()));
        let imessage = ImessageChannel::new();
        let vars = ServeAdapter::Imessage.required_vars();
        assert!(vars.contains(&imessage.owner_handle_env.as_str()));
        assert!(vars.contains(&imessage.webhook_secret_env.as_str()));
        assert!(vars.contains(&imessage.api_key_env.as_str()));
        assert!(!vars.contains(&imessage.api_base_env.as_str()));
        let board = BoardChannel::new();
        let vars = ServeAdapter::Board.required_vars();
        assert!(vars.contains(&board.owner_id_env.as_str()));
        assert!(vars.contains(&board.secret_env.as_str()));
        assert!(vars.contains(&board.token_env.as_str()));
        assert!(!vars.contains(&board.api_base_env.as_str()));
        let recall = RecallChannel::new();
        let vars = ServeAdapter::Recall.required_vars();
        assert!(vars.contains(&recall.owner_id_env.as_str()));
        assert!(vars.contains(&recall.verification_secret_env.as_str()));
        assert!(vars.contains(&recall.api_key_env.as_str()));
        assert!(!vars.contains(&recall.api_base_env.as_str()));
    }
}
