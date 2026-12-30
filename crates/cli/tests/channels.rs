//! Integration tests for `wisp channels`: the messaging adapter listing
//! and the foreground `channels serve` host surface
//! (`docs/design/channels-v0.md`, `docs/design/channels-host-v0.md`).
//!
//! Listing is read-only and prints env-name state, never a value. Serve
//! preflight names only missing variables, and the Slack end-to-end test
//! drives a real signed event through a loopback mock Web API — no test
//! opens an internet socket.
use channels::address::{Adapter, ConversationKey, Scope};
use channels::sign::{
    base64_encode, github_signature, linear_signature, recall_signature, slack_signature,
    teams_signature, twilio_signature,
};
use provider::{parse_json, JVal};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::time::{Duration, Instant};

const LIST_USAGE: &str = "usage: wisp channels list";
const SERVE_USAGE: &str = "usage: wisp channels serve <discord|slack|telegram|github|linear|twilio|teams|chatsdk|imessage|board|recall> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]";

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wisp-channels-int-{tag}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct ChildGuard {
    child: Option<Child>,
}

impl ChildGuard {
    fn new(child: Child) -> Self {
        Self { child: Some(child) }
    }

    fn wait(&mut self) -> ExitStatus {
        self.child
            .take()
            .expect("child still held")
            .wait()
            .expect("child waits")
    }
}

impl Drop for ChildGuard {
    fn drop(&mut self) {
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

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

fn isolated_cmd(dir: &Path, creds: &Path, state_dir: &Path) -> Command {
    let mut cmd = Command::new(wisp());
    cmd.current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").expect("PATH"))
        .env("HOME", dir)
        .env(
            "RUSTUP_HOME",
            std::env::var("RUSTUP_HOME").unwrap_or_else(|_| {
                format!("{}/.rustup", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env(
            "CARGO_HOME",
            std::env::var("CARGO_HOME").unwrap_or_else(|_| {
                format!("{}/.cargo", std::env::var("HOME").unwrap_or_default())
            }),
        )
        .env("WISP_CONFIG_FILE", dir.join("config"))
        .env("WISP_PROJECT_CONFIG_FILE", dir.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", creds)
        .env("WISP_WEB_STATE_DIR", state_dir)
        .env("WISP_NO_OPEN", "1");
    cmd
}

fn read_http_request(stream: &mut TcpStream) -> Vec<u8> {
    let mut raw = Vec::new();
    let mut buffer = [0u8; 4096];
    let mut expected: Option<usize> = None;
    loop {
        let count = stream.read(&mut buffer).expect("read request");
        if count == 0 {
            break;
        }
        raw.extend_from_slice(&buffer[..count]);
        if expected.is_none() {
            if let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&raw[..split]);
                let length = head
                    .split("\r\n")
                    .skip(1)
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        if name.eq_ignore_ascii_case("content-length") {
                            value.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                expected = Some(split + 4 + length);
            }
        }
        if let Some(total) = expected {
            if raw.len() >= total {
                break;
            }
        }
    }
    raw
}

/// One loopback Slack Web API answer; the listener loop exits when the
/// response is sent, the stop flag is raised, or 20 seconds pass.
fn spawn_mock_api(
    response_body: &'static str,
) -> (
    String,
    Receiver<Option<Vec<u8>>>,
    Arc<AtomicBool>,
    std::thread::JoinHandle<()>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock api");
    let port = listener.local_addr().expect("local addr").port();
    listener.set_nonblocking(true).expect("nonblocking");
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let (tx, rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(20);
        let mut captured = None;
        while !thread_stop.load(Ordering::SeqCst) && Instant::now() < deadline {
            match listener.accept() {
                Ok((mut stream, _)) => {
                    stream.set_nonblocking(false).expect("blocking socket");
                    stream
                        .set_read_timeout(Some(Duration::from_secs(2)))
                        .expect("read timeout");
                    let request = read_http_request(&mut stream);
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response_body}",
                        response_body.len()
                    );
                    let _ = stream.write_all(response.as_bytes());
                    let _ = stream.flush();
                    captured = Some(request);
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
        let _ = tx.send(captured);
    });
    (format!("http://127.0.0.1:{port}"), rx, stop, handle)
}

fn free_loopback_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral loopback port");
    let port = listener.local_addr().expect("local addr").port();
    drop(listener);
    port
}

fn linear_webhook_body(issue_uuid: &str, now_ms: u128) -> String {
    format!(
        concat!(
            "{{",
            "\"action\":\"create\",\"type\":\"Comment\",",
            "\"actor\":{{\"id\":\"user-1\",\"type\":\"user\"}},",
            "\"data\":{{",
            "\"id\":\"c-1\",\"body\":\"@wisp-bot hello linear\",",
            "\"userId\":\"user-1\",\"user\":{{\"id\":\"user-1\",\"name\":\"Owner\"}},",
            "\"issueId\":\"{}\",",
            "\"issue\":{{\"id\":\"{}\",\"identifier\":\"ENG-123\",",
            "\"team\":{{\"id\":\"team-1\",\"key\":\"ENG\"}}}}",
            "}},",
            "\"webhookTimestamp\":{}",
            "}}"
        ),
        issue_uuid, issue_uuid, now_ms
    )
}

fn rfc3339_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let days = secs / 86_400;
    let rem = secs % 86_400;
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

fn unix_now() -> String {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        .to_string()
}

#[test]
fn channels_list_prints_all_eleven_adapters_with_env_state_and_never_a_value() {
    let output = listing(
        &[
            ("WISP_DISCORD_TOKEN", "super-secret-discord-value"),
            ("WISP_SLACK_SIGNING_SECRET", "super-secret-slack-value"),
            ("WISP_TELEGRAM_SECRET_TOKEN", "super-secret-telegram-value"),
            ("WISP_GITHUB_WEBHOOK_SECRET", "super-secret-github-value"),
            ("WISP_LINEAR_WEBHOOK_SECRET", "super-secret-linear-value"),
            ("WISP_TWILIO_AUTH_TOKEN", "super-secret-twilio-value"),
            ("WISP_TEAMS_SECRET", "super-secret-teams-value"),
            ("WISP_CHATSDK_SECRET", "super-secret-chatsdk-value"),
            (
                "WISP_IMESSAGE_WEBHOOK_SECRET",
                "super-secret-imessage-value",
            ),
            ("WISP_BOARD_SECRET", "super-secret-board-value"),
            (
                "WISP_RECALL_VERIFICATION_SECRET",
                "super-secret-recall-value",
            ),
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
    assert_eq!(lines.len(), 11, "{stdout}");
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
    assert!(
        lines[2].starts_with("telegram telegram webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[2].contains("secret_token=WISP_TELEGRAM_SECRET_TOKEN:set"),
        "{stdout}"
    );
    assert!(
        lines[2].contains("bot_username=WISP_TELEGRAM_BOT_USERNAME:unset"),
        "{stdout}"
    );
    assert!(
        lines[3].starts_with("github github webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[3].contains("webhook_secret=WISP_GITHUB_WEBHOOK_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[3].contains("bot_login=WISP_GITHUB_BOT_LOGIN:unset"),
        "{stdout}"
    );
    assert!(
        lines[4].starts_with("linear linear webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[4].contains("webhook_secret=WISP_LINEAR_WEBHOOK_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[4].contains("api_key=WISP_LINEAR_API_KEY:unset"),
        "{stdout}"
    );
    assert!(
        lines[4].contains("bot_username=WISP_LINEAR_BOT_USERNAME:unset"),
        "{stdout}"
    );
    assert!(
        lines[5].starts_with("twilio twilio sms webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[5].contains("auth_token=WISP_TWILIO_AUTH_TOKEN:set"),
        "{stdout}"
    );
    assert!(
        lines[5].contains("account_sid=WISP_TWILIO_ACCOUNT_SID:unset"),
        "{stdout}"
    );
    assert!(
        lines[5].contains("owner_phone=WISP_TWILIO_OWNER_PHONE:unset"),
        "{stdout}"
    );
    assert!(
        lines[5].contains("webhook_url=WISP_TWILIO_WEBHOOK_URL:unset"),
        "{stdout}"
    );
    assert!(
        lines[6].starts_with("teams teams webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[6].contains("secret=WISP_TEAMS_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[6].contains("token=WISP_TEAMS_TOKEN:unset"),
        "{stdout}"
    );
    assert!(
        lines[6].contains("owner=WISP_TEAMS_OWNER_ID:unset"),
        "{stdout}"
    );
    assert!(
        lines[6].contains("bot_name=WISP_TEAMS_BOT_NAME:unset"),
        "{stdout}"
    );
    assert!(
        lines[7].starts_with("chatsdk chatsdk webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[7].contains("secret=WISP_CHATSDK_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[7].contains("owner=WISP_CHATSDK_OWNER_ID:unset"),
        "{stdout}"
    );
    assert!(
        lines[7].contains("reply_url=WISP_CHATSDK_REPLY_URL:unset"),
        "{stdout}"
    );
    assert!(
        lines[7].contains("reply_token=WISP_CHATSDK_REPLY_TOKEN:unset"),
        "{stdout}"
    );
    assert!(
        lines[8].starts_with("imessage imessage webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[8].contains("webhook_secret=WISP_IMESSAGE_WEBHOOK_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[8].contains("owner_handle=WISP_IMESSAGE_OWNER_HANDLE:unset"),
        "{stdout}"
    );
    assert!(
        lines[8].contains("api_key=WISP_IMESSAGE_API_KEY:unset"),
        "{stdout}"
    );
    assert!(
        lines[8].contains("api_base=WISP_IMESSAGE_API_BASE:unset"),
        "{stdout}"
    );
    assert!(
        lines[9].starts_with("board board webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[9].contains("secret=WISP_BOARD_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[9].contains("owner=WISP_BOARD_OWNER_ID:unset"),
        "{stdout}"
    );
    assert!(
        lines[9].contains("token=WISP_BOARD_TOKEN:unset"),
        "{stdout}"
    );
    assert!(
        lines[9].contains("api_base=WISP_BOARD_API_BASE:unset"),
        "{stdout}"
    );
    assert!(
        lines[10].starts_with("recall recall webhook channel "),
        "{stdout}"
    );
    assert!(
        lines[10].contains("verification_secret=WISP_RECALL_VERIFICATION_SECRET:set"),
        "{stdout}"
    );
    assert!(
        lines[10].contains("owner=WISP_RECALL_OWNER_ID:unset"),
        "{stdout}"
    );
    assert!(
        lines[10].contains("api_key=WISP_RECALL_API_KEY:unset"),
        "{stdout}"
    );
    assert!(
        lines[10].contains("api_base=WISP_RECALL_API_BASE:unset"),
        "{stdout}"
    );
    assert!(!stdout.contains("super-secret"), "{stdout}");
}

#[test]
fn channels_help_and_usage_errors_have_distinct_exit_codes() {
    let help = listing(&[], &["channels", "--help"]);
    assert!(help.status.success(), "{:?}", help.status);
    let stdout = String::from_utf8_lossy(&help.stdout);
    let lines: Vec<&str> = stdout.lines().collect();
    assert_eq!(lines, vec![LIST_USAGE, SERVE_USAGE], "{stdout}");
    let list_help = listing(&[], &["channels", "list", "--help"]);
    assert!(list_help.status.success(), "{:?}", list_help.status);
    assert_eq!(
        String::from_utf8_lossy(&list_help.stdout).trim(),
        LIST_USAGE
    );
    let serve_help = listing(&[], &["channels", "serve", "--help"]);
    assert!(serve_help.status.success(), "{:?}", serve_help.status);
    assert_eq!(
        String::from_utf8_lossy(&serve_help.stdout).trim(),
        SERVE_USAGE
    );
    let bare = listing(&[], &["channels"]);
    assert_eq!(bare.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&bare.stderr);
    assert!(stderr.contains(LIST_USAGE), "{stderr}");
    assert!(stderr.contains(SERVE_USAGE), "{stderr}");
    let unknown = listing(&[], &["channels", "bogus"]);
    assert_eq!(unknown.status.code(), Some(2));
    assert!(unknown.stdout.is_empty(), "a refused verb prints nothing");
    let no_adapter = listing(&[], &["channels", "serve"]);
    assert_eq!(no_adapter.status.code(), Some(2));
    assert!(
        String::from_utf8_lossy(&no_adapter.stderr).contains(SERVE_USAGE),
        "{}",
        String::from_utf8_lossy(&no_adapter.stderr)
    );
}

#[test]
fn serve_missing_environment_exits_2_naming_only_variables_and_creates_nothing() {
    let scratch = Scratch::new("missing-env");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let mut base = isolated_cmd(dir, &creds, &state);

    let output = base
        .args([
            "channels",
            "serve",
            "discord",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ])
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(2),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_DISCORD_OWNER_ID"), "{stderr}");
    assert!(stderr.contains("WISP_DISCORD_TOKEN"), "{stderr}");
    assert!(
        output.stdout.is_empty(),
        "{}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !channels_dir.exists(),
        "preflight runs before any directory is created"
    );

    let mut slack_cmd = isolated_cmd(dir, &creds, &state);
    slack_cmd
        .env("WISP_SLACK_OWNER_ID", "UOWNER")
        .env("WISP_SLACK_SIGNING_SECRET", "super-secret-signing-value")
        .args([
            "channels",
            "serve",
            "slack",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = slack_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_SLACK_BOT_TOKEN"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-signing-value"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut empty_cmd = isolated_cmd(dir, &creds, &state);
    empty_cmd
        .env("WISP_DISCORD_OWNER_ID", "")
        .env("WISP_DISCORD_TOKEN", "super-secret-token-value")
        .args([
            "channels",
            "serve",
            "discord",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = empty_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_DISCORD_OWNER_ID"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-token-value"),
        "an empty variable's sibling value is never printed: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut telegram_cmd = isolated_cmd(dir, &creds, &state);
    telegram_cmd
        .env("WISP_TELEGRAM_OWNER_ID", "4242")
        .env("WISP_TELEGRAM_SECRET_TOKEN", "super-secret-telegram-secret")
        .args([
            "channels",
            "serve",
            "telegram",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = telegram_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_TELEGRAM_BOT_TOKEN"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-telegram-secret"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut github_cmd = isolated_cmd(dir, &creds, &state);
    github_cmd
        .env("WISP_GITHUB_OWNER_ID", "owner")
        .env("WISP_GITHUB_WEBHOOK_SECRET", "super-secret-github-secret")
        .args([
            "channels",
            "serve",
            "github",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = github_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_GITHUB_TOKEN"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-github-secret"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut linear_cmd = isolated_cmd(dir, &creds, &state);
    linear_cmd
        .env("WISP_LINEAR_OWNER_ID", "owner-1")
        .env("WISP_LINEAR_WEBHOOK_SECRET", "super-secret-linear-secret")
        .args([
            "channels",
            "serve",
            "linear",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = linear_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_LINEAR_API_KEY"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-linear-secret"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut twilio_cmd = isolated_cmd(dir, &creds, &state);
    twilio_cmd
        .env("WISP_TWILIO_OWNER_PHONE", "+15550001111")
        .env("WISP_TWILIO_AUTH_TOKEN", "super-secret-twilio-auth")
        .args([
            "channels",
            "serve",
            "twilio",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = twilio_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_TWILIO_ACCOUNT_SID"), "{stderr}");
    assert!(stderr.contains("WISP_TWILIO_WEBHOOK_URL"), "{stderr}");
    assert!(
        !stderr.contains("super-secret-twilio-auth"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut teams_cmd = isolated_cmd(dir, &creds, &state);
    teams_cmd
        .env("WISP_TEAMS_OWNER_ID", "aad-owner")
        .env("WISP_TEAMS_SECRET", "definitely-not-printed")
        .args([
            "channels",
            "serve",
            "teams",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = teams_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_TEAMS_TOKEN"), "{stderr}");
    assert!(
        !stderr.contains("definitely-not-printed"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut chatsdk_cmd = isolated_cmd(dir, &creds, &state);
    chatsdk_cmd
        .env("WISP_CHATSDK_OWNER_ID", "owner-1")
        .env("WISP_CHATSDK_SECRET", "chatsdk-secret-not-printed")
        .args([
            "channels",
            "serve",
            "chatsdk",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = chatsdk_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_CHATSDK_REPLY_URL"), "{stderr}");
    assert!(
        !stderr.contains("chatsdk-secret-not-printed"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut imessage_cmd = isolated_cmd(dir, &creds, &state);
    imessage_cmd
        .env("WISP_IMESSAGE_OWNER_HANDLE", "+15550001111")
        .env(
            "WISP_IMESSAGE_WEBHOOK_SECRET",
            "whsec_imessage-secret-not-printed",
        )
        .args([
            "channels",
            "serve",
            "imessage",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = imessage_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_IMESSAGE_API_KEY"), "{stderr}");
    assert!(
        !stderr.contains("imessage-secret-not-printed"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut board_cmd = isolated_cmd(dir, &creds, &state);
    board_cmd
        .env("WISP_BOARD_OWNER_ID", "owner-actor")
        .env("WISP_BOARD_SECRET", "board-secret-not-printed")
        .args([
            "channels",
            "serve",
            "board",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = board_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_BOARD_TOKEN"), "{stderr}");
    assert!(
        !stderr.contains("board-secret-not-printed"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());

    let mut recall_cmd = isolated_cmd(dir, &creds, &state);
    recall_cmd
        .env("WISP_RECALL_OWNER_ID", "42")
        .env(
            "WISP_RECALL_VERIFICATION_SECRET",
            "whsec_recall-secret-not-printed",
        )
        .args([
            "channels",
            "serve",
            "recall",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
        ]);
    let output = recall_cmd.output().expect("wisp runs");
    assert_eq!(output.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("WISP_RECALL_API_KEY"), "{stderr}");
    assert!(
        !stderr.contains("recall-secret-not-printed"),
        "a missing-env refusal never prints a value: {stderr}"
    );
    assert!(!channels_dir.exists());
}

#[test]
fn serve_flag_and_adapter_refusals_exit_2_before_creating_anything() {
    let scratch = Scratch::new("bad-flags");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let channels_arg = channels_dir.to_str().expect("utf-8");
    let cases: &[(&str, &[&str], &str)] = &[
        (
            "unknown adapter",
            &["bogus", "--dir", channels_arg],
            "unknown serve adapter",
        ),
        ("missing dir", &["slack"], "--dir is required"),
        (
            "discord port",
            &["discord", "--dir", channels_arg, "--port", "0"],
            "--port applies only to slack, telegram, github, linear, twilio, teams, chatsdk, imessage, board, and recall",
        ),
        (
            "chatsdk api base",
            &[
                "chatsdk",
                "--dir",
                channels_arg,
                "--api-base",
                "http://127.0.0.1:9999",
            ],
            "--api-base does not apply to chatsdk",
        ),
        (
            "bad api base",
            &[
                "slack",
                "--dir",
                channels_arg,
                "--api-base",
                "ftp://example.test",
            ],
            "--api-base",
        ),
        (
            "unknown flag",
            &["slack", "--dir", channels_arg, "--bogus"],
            "unknown serve argument",
        ),
    ];
    for (label, args, expected) in cases {
        let mut cmd = isolated_cmd(dir, &creds, &state);
        cmd.arg("channels").arg("serve").args(*args);
        let output = cmd.output().expect("wisp runs");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{label}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(stderr.contains(expected), "{label}: {stderr}");
        assert!(stderr.contains(SERVE_USAGE), "{label}: {stderr}");
        assert!(output.stdout.is_empty(), "{label} prints no stdout");
    }
    assert!(!channels_dir.exists());
}

#[test]
fn serve_slack_demo_receives_a_signed_event_and_posts_the_reply_over_loopback_http() {
    let scratch = Scratch::new("slack-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"ok":true}"#);
    let api_base_arg = api_base.as_str();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_SLACK_OWNER_ID", "UOWNER")
        .env("WISP_SLACK_SIGNING_SECRET", "slack-signing-secret-value")
        .env("WISP_SLACK_BOT_TOKEN", "slack-bot-token-value")
        .args([
            "channels",
            "serve",
            "slack",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Slack receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "slack/events", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let body = r#"{"type":"event_callback","event_id":"Ev-test-1","event":{"type":"message","user":"UOWNER","channel":"C1","channel_type":"channel","text":"hello channel","ts":"1700000000.000100"}}"#;
    let timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs()
        .to_string();
    let signature = slack_signature("slack-signing-secret-value", &timestamp, body.as_bytes());
    let request = format!(
        "POST /slack/events HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Slack-Request-Timestamp: {timestamp}\r\nX-Slack-Signature: {signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with("POST /api/chat.postMessage HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: Bearer slack-bot-token-value"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json response body");
    let field = |key: &str| parsed.get(key).and_then(JVal::as_str);
    assert_eq!(field("channel"), Some("C1"));
    assert_eq!(
        field("text"),
        Some("demo: echo: hello channel (no model called)")
    );
    assert_eq!(field("thread_ts"), None);

    let key = ConversationKey::new(Adapter::Slack, Scope::Channel, "C1").expect("slack key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_telegram_demo_receives_a_secret_header_event_and_posts_send_message_over_loopback_http() {
    let scratch = Scratch::new("telegram-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"ok":true,"result":{}}"#);
    let api_base_arg = api_base.as_str();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_TELEGRAM_OWNER_ID", "4242")
        .env("WISP_TELEGRAM_SECRET_TOKEN", "telegram-secret-value")
        .env("WISP_TELEGRAM_BOT_TOKEN", "telegram-bot-token-value")
        .env("WISP_TELEGRAM_BOT_USERNAME", "wisp_bot")
        .args([
            "channels",
            "serve",
            "telegram",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Telegram receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "telegram/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs();
    let body = format!(
        "{{\"update_id\":9001,\"message\":{{\"message_id\":1,\"from\":{{\"id\":4242,\"is_bot\":false}},\"chat\":{{\"id\":4242,\"type\":\"private\"}},\"date\":{now},\"text\":\"hello telegram\"}}}}"
    );
    let request = format!(
        "POST /telegram/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Telegram-Bot-Api-Secret-Token: telegram-secret-value\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("secret-header event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with("POST /bottelegram-bot-token-value/sendMessage HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json response body");
    let field = |key: &str| parsed.get(key).and_then(JVal::as_str);
    assert_eq!(field("chat_id"), Some("4242"));
    assert_eq!(
        field("text"),
        Some("demo: echo: hello telegram (no model called)")
    );

    let key = ConversationKey::new(Adapter::Telegram, Scope::Dm, "4242").expect("telegram key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_github_demo_receives_a_signed_comment_and_posts_an_issue_comment_over_loopback_http() {
    let scratch = Scratch::new("github-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api("{}");
    let api_base_arg = api_base.as_str();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_GITHUB_OWNER_ID", "owner")
        .env("WISP_GITHUB_WEBHOOK_SECRET", "github-webhook-secret-value")
        .env("WISP_GITHUB_TOKEN", "github-token-value")
        .env("WISP_GITHUB_BOT_LOGIN", "wisp-bot")
        .args([
            "channels",
            "serve",
            "github",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("GitHub receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "github/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let created_at = rfc3339_now();
    let body = format!(
        "{{\"action\":\"created\",\"issue\":{{\"number\":42}},\"comment\":{{\"id\":1,\"body\":\"@wisp-bot hello github\",\"user\":{{\"login\":\"owner\",\"type\":\"User\"}},\"created_at\":\"{created_at}\"}},\"repository\":{{\"full_name\":\"owner/wisp\"}},\"sender\":{{\"login\":\"owner\",\"type\":\"User\"}}}}"
    );
    let signature = github_signature("github-webhook-secret-value", body.as_bytes());
    let request = format!(
        "POST /github/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Hub-Signature-256: {signature}\r\nX-GitHub-Event: issue_comment\r\nX-GitHub-Delivery: delivery-cli-1\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with("POST /repos/owner/wisp/issues/42/comments HTTP/1.1\r\n"),
        "{head}"
    );
    let header_lines: Vec<&str> = head.split("\r\n").collect();
    for expected in [
        "Authorization: Bearer github-token-value",
        "Accept: application/vnd.github+json",
        "X-GitHub-Api-Version: 2026-03-10",
        "User-Agent: wisp-channels",
        "Content-Type: application/json",
    ] {
        assert!(
            header_lines.contains(&expected),
            "{expected} missing: {head}"
        );
    }
    let parsed = parse_json(sent_body.as_bytes()).expect("json response body");
    let field = |key: &str| parsed.get(key).and_then(JVal::as_str);
    assert_eq!(
        field("body"),
        Some("demo: echo: hello github (no model called)")
    );

    let key =
        ConversationKey::new(Adapter::Github, Scope::Channel, "owner/wisp#42").expect("github key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_linear_demo_receives_a_signed_comment_and_posts_a_comment_create_over_loopback_http() {
    let scratch = Scratch::new("linear-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) =
        spawn_mock_api(r#"{"data":{"commentCreate":{"success":true,"comment":{"id":"c1"}}}}"#);
    let api_base_arg = api_base.as_str();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_LINEAR_OWNER_ID", "user-1")
        .env("WISP_LINEAR_WEBHOOK_SECRET", "linear-webhook-secret-value")
        .env("WISP_LINEAR_API_KEY", "linear-api-key-value")
        .env("WISP_LINEAR_BOT_USERNAME", "wisp-bot")
        .args([
            "channels",
            "serve",
            "linear",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Linear receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "linear/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let issue_uuid = "2174add1-f7c8-44e3-bbf3-2d60b5ea8bc9";
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_millis();
    let body = linear_webhook_body(issue_uuid, now_ms);
    let signature = linear_signature("linear-webhook-secret-value", body.as_bytes());
    let request = format!(
        "POST /linear/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nLinear-Signature: {signature}\r\nLinear-Event: Comment\r\nLinear-Delivery: delivery-cli-linear-1\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(head.starts_with("POST /graphql HTTP/1.1\r\n"), "{head}");
    let header_lines: Vec<&str> = head.split("\r\n").collect();
    for expected in [
        "Authorization: linear-api-key-value",
        "Content-Type: application/json",
    ] {
        assert!(
            header_lines.contains(&expected),
            "{expected} missing: {head}"
        );
    }
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    let query = parsed
        .get("query")
        .and_then(JVal::as_str)
        .expect("GraphQL query");
    assert!(query.contains("commentCreate"), "{query}");
    let input = parsed
        .get("variables")
        .and_then(|variables| variables.get("input"))
        .expect("commentCreate input");
    assert_eq!(
        input.get("issueId").and_then(JVal::as_str),
        Some(issue_uuid)
    );
    assert_eq!(
        input.get("body").and_then(JVal::as_str),
        Some("demo: echo: hello linear (no model called)")
    );

    let key = ConversationKey::new(
        Adapter::Linear,
        Scope::Channel,
        &format!("ENG/{issue_uuid}"),
    )
    .expect("linear key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_twilio_demo_receives_a_signed_sms_and_posts_a_messages_request_over_loopback_http() {
    let scratch = Scratch::new("twilio-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let account_sid = concat!("AC", "0123456789abcdef", "0123456789abcdef");
    let owner_phone = "+15550001111";
    let twilio_number = "+15552223333";
    let receiver_port = free_loopback_port();
    let webhook_url = format!("http://127.0.0.1:{receiver_port}/twilio/webhook");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"sid":"SM-out"}"#);
    let api_base_arg = api_base.as_str();
    let port_arg = receiver_port.to_string();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_TWILIO_OWNER_PHONE", owner_phone)
        .env("WISP_TWILIO_AUTH_TOKEN", "twilio-auth-token-value")
        .env("WISP_TWILIO_ACCOUNT_SID", account_sid)
        .env("WISP_TWILIO_WEBHOOK_URL", &webhook_url)
        .args([
            "channels",
            "serve",
            "twilio",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            port_arg.as_str(),
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Twilio receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "twilio/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert_eq!(port, receiver_port, "{listen_line:?}");

    let pairs = vec![
        (
            "MessageSid".to_string(),
            "SM0123456789abcdef0123456789abcdef".to_string(),
        ),
        ("From".to_string(), owner_phone.to_string()),
        ("To".to_string(), twilio_number.to_string()),
        ("Body".to_string(), "hello sms".to_string()),
    ];
    let refs: Vec<(&str, &str)> = pairs
        .iter()
        .map(|(name, value)| (name.as_str(), value.as_str()))
        .collect();
    let body = channels::http::form_encode_pairs(&refs);
    let signature = twilio_signature("twilio-auth-token-value", &webhook_url, &pairs);
    let request = format!(
        "POST /twilio/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\nX-Twilio-Signature: {signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with(&format!(
            "POST /2010-04-01/Accounts/{account_sid}/Messages.json HTTP/1.1\r\n"
        )),
        "{head}"
    );
    let expected_auth = format!(
        "Authorization: Basic {}",
        base64_encode(format!("{account_sid}:twilio-auth-token-value").as_bytes())
    );
    let header_lines: Vec<&str> = head.split("\r\n").collect();
    for expected in [
        expected_auth.as_str(),
        "Content-Type: application/x-www-form-urlencoded",
    ] {
        assert!(
            header_lines.contains(&expected),
            "{expected} missing: {head}"
        );
    }
    let decoded = channels::http::form_decode_pairs(sent_body).expect("form request body");
    let field = |name: &str| {
        decoded
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    };
    assert_eq!(field("To"), Some(owner_phone));
    assert_eq!(field("From"), Some(twilio_number));
    assert_eq!(
        field("Body"),
        Some("demo: echo: hello sms (no model called)")
    );

    let key = ConversationKey::new(
        Adapter::Twilio,
        Scope::Dm,
        &format!("{owner_phone}.{twilio_number}"),
    )
    .expect("twilio key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_teams_demo_receives_a_signed_activity_and_posts_a_connector_activity_over_loopback_http() {
    let scratch = Scratch::new("teams-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"id":"act-reply-1"}"#);
    let api_base_arg = api_base.as_str();

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_TEAMS_OWNER_ID", "aad-owner")
        .env("WISP_TEAMS_SECRET", "dGVhbXMtc2VjcmV0")
        .env("WISP_TEAMS_TOKEN", "teams-token-value")
        .env("WISP_TEAMS_BOT_NAME", "Wisp")
        .args([
            "channels",
            "serve",
            "teams",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--api-base",
            api_base_arg,
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Teams receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "teams/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let conversation = "19:conv@thread.tacv2";
    let body = format!(
        "{{\"type\":\"message\",\"id\":\"act-cli-1\",\"timestamp\":\"{}\",\"from\":{{\"id\":\"29:owner\",\"aadObjectId\":\"aad-owner\"}},\"recipient\":{{\"id\":\"28:bot\"}},\"conversation\":{{\"id\":\"{conversation}\",\"conversationType\":\"channel\"}},\"text\":\"<at>Wisp</at> hello teams\"}}",
        rfc3339_now()
    );
    let signature = teams_signature("dGVhbXMtc2VjcmV0", body.as_bytes()).expect("secret decodes");
    let request = format!(
        "POST /teams/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nAuthorization: HMAC {signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed activity writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with(&format!(
            "POST /v3/conversations/{conversation}/activities HTTP/1.1\r\n"
        )),
        "{head}"
    );
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: Bearer teams-token-value"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    assert_eq!(parsed.get("type").and_then(JVal::as_str), Some("message"));
    assert_eq!(
        parsed.get("text").and_then(JVal::as_str),
        Some("demo: echo: hello teams (no model called)")
    );

    let key =
        ConversationKey::new(Adapter::Teams, Scope::Channel, conversation).expect("teams key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_chatsdk_demo_receives_a_signed_envelope_and_posts_the_reply_over_loopback_http() {
    let scratch = Scratch::new("chatsdk-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"ok":true}"#);
    let reply_url = format!("{api_base}/reply");

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_CHATSDK_OWNER_ID", "owner-1")
        .env("WISP_CHATSDK_SECRET", "chatsdk-shared-secret")
        .env("WISP_CHATSDK_REPLY_URL", &reply_url)
        .env("WISP_CHATSDK_REPLY_TOKEN", "chatsdk-reply-token")
        .args([
            "channels",
            "serve",
            "chatsdk",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Chat SDK receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "chatsdk/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let conversation = "room-1";
    let body = format!(
        "{{\"id\":\"msg-cli-1\",\"conversation\":\"{conversation}\",\"scope\":\"channel\",\"author\":\"owner-1\",\"text\":\"hello chatsdk\",\"timestamp\":\"{}\"}}",
        rfc3339_now()
    );
    let signature = channels::sign::chatsdk_signature("chatsdk-shared-secret", body.as_bytes());
    let request = format!(
        "POST /chatsdk/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Wisp-Signature: {signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed envelope writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("reply URL hears the outbound reply")
        .expect("reply URL captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(head.starts_with("POST /reply HTTP/1.1\r\n"), "{head}");
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: Bearer chatsdk-reply-token"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    assert_eq!(
        parsed.get("conversation").and_then(JVal::as_str),
        Some(conversation)
    );
    assert_eq!(
        parsed.get("text").and_then(JVal::as_str),
        Some("demo: echo: hello chatsdk (no model called)")
    );

    let key =
        ConversationKey::new(Adapter::ChatSdk, Scope::Channel, conversation).expect("chatsdk key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_imessage_demo_receives_a_signed_event_and_posts_the_reply_over_loopback_http() {
    let scratch = Scratch::new("imessage-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{"id":"msg-reply-1"}"#);
    let api_partner_base = format!("{api_base}/api/partner");

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_IMESSAGE_OWNER_HANDLE", "+15550001111")
        .env("WISP_IMESSAGE_WEBHOOK_SECRET", "whsec_c2VjcmV0")
        .env("WISP_IMESSAGE_API_KEY", "imessage-api-key")
        .env("WISP_IMESSAGE_API_BASE", &api_partner_base)
        .args([
            "channels",
            "serve",
            "imessage",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("iMessage receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "imessage/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let conversation = "chat-cli-1";
    let now = unix_now();
    let body = format!(
        "{{\"api_version\":\"v2\",\"created_at\":\"2026-12-30T00:00:00Z\",\"event_id\":\"evt-cli-1\",\"event_type\":\"message.received\",\"data\":{{\"id\":\"msg-cli-1\",\"direction\":\"inbound\",\"chat\":{{\"id\":\"{conversation}\",\"is_group\":false}},\"sender_handle\":{{\"id\":\"owner\",\"handle\":\"+15550001111\",\"is_me\":false}},\"parts\":[{{\"type\":\"text\",\"value\":\"hello imessage\"}}],\"sent_at\":\"2026-12-30T00:00:00Z\"}}}}"
    );
    let signature =
        channels::sign::imessage_signature("whsec_c2VjcmV0", "evt-cli-1", &now, body.as_bytes())
            .expect("the fixture secret decodes");
    let request = format!(
        "POST /imessage/webhook?version=2026-02-03 HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nwebhook-id: evt-cli-1\r\nwebhook-timestamp: {now}\r\nwebhook-signature: v1,{signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with(&format!(
            "POST /api/partner/v3/chats/{conversation}/messages HTTP/1.1\r\n"
        )),
        "{head}"
    );
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: Bearer imessage-api-key"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    let value = parsed
        .get("message")
        .and_then(|message| message.get("parts"))
        .and_then(|parts| parts.nth(0))
        .and_then(|part| part.get("value"))
        .and_then(JVal::as_str);
    assert_eq!(value, Some("demo: echo: hello imessage (no model called)"));

    let key =
        ConversationKey::new(Adapter::Imessage, Scope::Dm, conversation).expect("imessage key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_board_demo_receives_a_signed_event_and_posts_the_reply_over_loopback_http() {
    let scratch = Scratch::new("board-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) =
        spawn_mock_api(r#"{"message":{"id":"msg-reply-1"}}"#);
    let board_base = format!("{api_base}/api/board");

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_BOARD_OWNER_ID", "owner-actor")
        .env("WISP_BOARD_SECRET", "board-secret-not-printed")
        .env("WISP_BOARD_TOKEN", "board-token-not-printed")
        .env("WISP_BOARD_API_BASE", &board_base)
        .args([
            "channels",
            "serve",
            "board",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Board receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "board/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let created = rfc3339_now();
    let body = format!(
        "{{\"cursor\":\"msg-reply-1\",\"type\":\"message.posted\",\"createdAt\":\"{created}\",\"payload\":{{\"channel\":\"general\",\"text\":\"hello board\",\"re\":\"msg-root-1\"}},\"message\":{{\"id\":\"msg-reply-1\",\"channel\":\"general\",\"text\":\"hello board\",\"re\":\"msg-root-1\"}},\"actor\":{{\"id\":\"owner-actor\",\"kind\":\"agent\",\"handle\":\"ada/agent\",\"name\":\"agent\"}}}}"
    );
    let signature = channels::sign::board_signature("board-secret-not-printed", body.as_bytes());
    let request = format!(
        "POST /board/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nX-Wisp-Signature: {signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with("POST /api/board/messages HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: Bearer board-token-not-printed"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    assert_eq!(parsed.get("re").and_then(JVal::as_str), Some("msg-root-1"));
    assert_eq!(
        parsed.get("text").and_then(JVal::as_str),
        Some("demo: echo: hello board (no model called)")
    );

    let key = ConversationKey::new(Adapter::Board, Scope::Thread, "msg-root-1").expect("board key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}

#[test]
fn serve_recall_demo_receives_a_signed_transcript_and_posts_the_reply_over_loopback_http() {
    let scratch = Scratch::new("recall-e2e");
    let dir = scratch.path();
    let creds = dir.join("no-credentials.env");
    let state = dir.join("state");
    let channels_dir = dir.join("channels");
    let (api_base, api_rx, api_stop, api_server) = spawn_mock_api(r#"{}"#);
    let recall_base = format!("{api_base}/api/v1");
    let secret = format!("whsec_{}", base64_encode(b"recall-secret-not-printed"));

    let mut cmd = isolated_cmd(dir, &creds, &state);
    cmd.env("WISP_RECALL_OWNER_ID", "42")
        .env("WISP_RECALL_VERIFICATION_SECRET", &secret)
        .env("WISP_RECALL_API_KEY", "recall-key-not-printed")
        .env("WISP_RECALL_API_BASE", &recall_base)
        .args([
            "channels",
            "serve",
            "recall",
            "--dir",
            channels_dir.to_str().expect("utf-8"),
            "--port",
            "0",
            "--demo",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let child = cmd.spawn().expect("wisp channels serve starts");
    let mut guard = ChildGuard::new(child);
    let stdout = guard
        .child
        .as_mut()
        .expect("child held")
        .stdout
        .take()
        .expect("stdout pipe");
    let mut reader = BufReader::new(stdout);
    let mut listen_line = String::new();
    reader
        .read_line(&mut listen_line)
        .expect("listening line arrives");
    let rest = listen_line
        .trim()
        .strip_prefix("Recall receiver listening at http://127.0.0.1:")
        .unwrap_or_else(|| panic!("unexpected startup line: {listen_line:?}"));
    let (port, path) = rest
        .split_once('/')
        .unwrap_or_else(|| panic!("startup line has no path: {listen_line:?}"));
    assert_eq!(path, "recall/webhook", "{listen_line:?}");
    let port: u16 = port.parse().expect("bound port");
    assert!(port > 0, "an ephemeral port was chosen: {listen_line:?}");

    let timestamp = unix_now();
    let body = "{\"event\":\"transcript.data\",\"data\":{\"data\":{\"words\":[{\"text\":\"hello\",\"start_timestamp\":{\"relative\":1.0},\"end_timestamp\":null}],\"language_code\":\"en\",\"participant\":{\"id\":42,\"name\":\"Ada\",\"is_host\":true}},\"transcript\":{\"id\":\"t-1\"},\"bot\":{\"id\":\"bot-demo-1\"}}}";
    let signature = recall_signature(&secret, "msg-e2e-1", &timestamp, body.as_bytes())
        .expect("verification secret decodes");
    let request = format!(
        "POST /recall/webhook HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nwebhook-id: msg-e2e-1\r\nwebhook-timestamp: {timestamp}\r\nwebhook-signature: v1,{signature}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let mut stream = TcpStream::connect(("127.0.0.1", port)).expect("receiver accepts loopback");
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .expect("read timeout");
    stream
        .write_all(request.as_bytes())
        .expect("signed event writes");
    stream.flush().expect("flush");
    let mut response = String::new();
    stream.read_to_string(&mut response).expect("read response");
    assert!(response.starts_with("HTTP/1.1 200 OK"), "{response:?}");

    let received = api_rx.recv_timeout(Duration::from_secs(20));
    api_stop.store(true, Ordering::SeqCst);
    let _ = api_server.join();
    let raw_request = received
        .expect("mock API hears the outbound reply")
        .expect("mock API captured a request");
    let text = String::from_utf8_lossy(&raw_request);
    let (head, sent_body) = text.split_once("\r\n\r\n").expect("head split");
    assert!(
        head.starts_with("POST /api/v1/bot/bot-demo-1/send_chat_message/ HTTP/1.1\r\n"),
        "{head}"
    );
    assert!(
        head.split("\r\n")
            .any(|line| line == "Authorization: recall-key-not-printed"),
        "{head}"
    );
    assert!(
        head.contains("Content-Type: application/json\r\n"),
        "{head}"
    );
    let parsed = parse_json(sent_body.as_bytes()).expect("json request body");
    assert_eq!(
        parsed.get("message").and_then(JVal::as_str),
        Some("demo: echo: hello (no model called)")
    );

    let key =
        ConversationKey::new(Adapter::Recall, Scope::Meeting, "bot-demo-1").expect("recall key");
    let session_root = channels_dir.join(key.session_id());
    assert!(
        session_root.is_dir(),
        "the derived session root exists: {}",
        session_root.display()
    );
    assert!(
        session_root.join("segments").is_dir(),
        "the demo turn journalled under the derived root: {}",
        session_root.display()
    );

    let pid = guard.child.as_ref().expect("child held").id().to_string();
    let killed = Command::new("kill")
        .args(["-INT", &pid])
        .status()
        .expect("kill runs");
    assert!(killed.success(), "SIGINT delivered to {pid}");
    let status = guard.wait();
    assert_eq!(
        status.code(),
        Some(0),
        "SIGINT ends the foreground host cleanly"
    );
}
