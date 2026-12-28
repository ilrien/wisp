//! Integration tests for `wisp channels`: the messaging adapter listing
//! and the foreground `channels serve` host surface
//! (`docs/design/channels-v0.md`, `docs/design/channels-host-v0.md`).
//!
//! Listing is read-only and prints env-name state, never a value. Serve
//! preflight names only missing variables, and the Slack end-to-end test
//! drives a real signed event through a loopback mock Web API — no test
//! opens an internet socket.
use channels::address::{Adapter, ConversationKey, Scope};
use channels::sign::{github_signature, slack_signature};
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
const SERVE_USAGE: &str = "usage: wisp channels serve <discord|slack|telegram|github|linear|twilio> --dir <channels-dir> [--api-base <url>] [--port <port>] [--demo]";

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

#[test]
fn channels_list_prints_all_six_adapters_with_env_state_and_never_a_value() {
    let output = listing(
        &[
            ("WISP_DISCORD_TOKEN", "super-secret-discord-value"),
            ("WISP_SLACK_SIGNING_SECRET", "super-secret-slack-value"),
            ("WISP_TELEGRAM_SECRET_TOKEN", "super-secret-telegram-value"),
            ("WISP_GITHUB_WEBHOOK_SECRET", "super-secret-github-value"),
            ("WISP_LINEAR_WEBHOOK_SECRET", "super-secret-linear-value"),
            ("WISP_TWILIO_AUTH_TOKEN", "super-secret-twilio-value"),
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
    assert_eq!(lines.len(), 6, "{stdout}");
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
            "--port applies only to slack, telegram, github, linear, and twilio",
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
