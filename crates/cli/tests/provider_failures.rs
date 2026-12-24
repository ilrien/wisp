//! Offline provider recovery and failure coverage for `wisp exec` and
//! `wisp auth check`: rate limits, credential rejection, offline OAuth
//! refresh, and custom endpoint diagnostics. Every server here is a
//! loopback fixture; no live or paid endpoint is contacted.

use std::io::{BufRead, BufReader, ErrorKind, Read, Write};
use std::net::TcpListener;
use std::path::Path;
use std::process::{Command, Output};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

fn fixture(name: &str) -> (testsupport::scratch::Scratch, std::path::PathBuf) {
    let scratch = testsupport::scratch::scratch(name);
    let creds = scratch.as_path().join("credentials.env");
    (scratch, creds)
}

/// The session root stays empty of fixture files: the journal owner
/// refuses a root that carries foreign files, while the credential store
/// and catalog cache live in its parent.
fn session_root(dir: &Path) -> std::path::PathBuf {
    dir.join("session")
}

fn wisp(dir: &Path, creds: &Path, args: &[&str], env: &[(&str, String)]) -> Output {
    let exe = env!("CARGO_BIN_EXE_wisp");
    let mut command = Command::new(exe);
    command
        .args(args)
        .current_dir(dir)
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
        .env("WISP_CATALOG_TTL_SECS", "86400");
    for (name, value) in env {
        command.env(name, value);
    }
    command.output().expect("wisp runs")
}

fn run_exec(dir: &Path, creds: &Path, provider: Option<(&str, &str)>, prompt: &str) -> Output {
    let root = session_root(dir);
    let root = root.to_str().expect("utf-8 scratch root");
    let mut args = vec!["exec", "--format", "final-json", "--session-root", root];
    if let Some((provider, model)) = provider {
        args.extend(["--provider", provider, "--model", model]);
    }
    args.extend(["--", prompt]);
    wisp(dir, creds, &args, &[])
}

fn final_json(output: &Output, expected_code: i32) -> provider::JVal {
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(expected_code), "{stderr}");
    provider::parse_json(&output.stdout).unwrap_or_else(|error| {
        panic!(
            "one final result: {error}; stdout: {:?}; stderr: {stderr}",
            String::from_utf8_lossy(&output.stdout)
        )
    })
}

fn string_field(value: &provider::JVal, name: &str) -> Option<String> {
    value
        .get(name)
        .and_then(provider::JVal::as_str)
        .map(str::to_owned)
}

fn journal_text(dir: &Path) -> String {
    let segments = session_root(dir).join(".wisp-chat/segments");
    let entries = std::fs::read_dir(&segments)
        .unwrap_or_else(|error| panic!("journal segments at {}: {error}", segments.display()));
    let mut text = String::new();
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "wispj") {
            let bytes = std::fs::read(entry.path()).expect("read journal segment");
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    assert!(!text.is_empty(), "the run wrote a journal segment");
    text
}

/// Journal text for runs that may fail before a session is opened.
fn journal_text_if_any(dir: &Path) -> String {
    let segments = session_root(dir).join(".wisp-chat/segments");
    let Ok(entries) = std::fs::read_dir(&segments) else {
        return String::new();
    };
    let mut text = String::new();
    for entry in entries.flatten() {
        if entry.path().extension().is_some_and(|ext| ext == "wispj") {
            let bytes = std::fs::read(entry.path()).expect("read journal segment");
            text.push_str(&String::from_utf8_lossy(&bytes));
        }
    }
    text
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: String,
}

impl Reply {
    fn status(code: u16, body: impl Into<String>) -> Self {
        Self {
            status: code,
            content_type: "application/json",
            body: body.into(),
        }
    }

    fn sse(text: &str) -> Self {
        Self {
            status: 200,
            content_type: "text/event-stream",
            body: format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{text}\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: [DONE]\n\n"
            ),
        }
    }
}

struct Recorded {
    request_line: String,
    authorization: String,
    body: Vec<u8>,
}

fn serve(replies: Vec<Reply>) -> (String, JoinHandle<Vec<Recorded>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback mock");
    listener
        .set_nonblocking(true)
        .expect("nonblocking mock listener");
    let endpoint = format!(
        "http://{}/v1",
        listener.local_addr().expect("mock listener address")
    );
    let handle = std::thread::spawn(move || {
        let mut recorded = Vec::new();
        for reply in replies {
            let deadline = Instant::now() + Duration::from_secs(30);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("waiting for mock request: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("mock read timeout");
            let mut reader = BufReader::new(&mut stream);
            let mut request_line = String::new();
            assert_ne!(
                reader.read_line(&mut request_line).expect("request line"),
                0
            );
            let mut length = 0usize;
            let mut authorization = String::new();
            loop {
                let mut header = String::new();
                assert_ne!(reader.read_line(&mut header).expect("header"), 0);
                if header == "\r\n" {
                    break;
                }
                if let Some((name, value)) = header.split_once(':') {
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().expect("content length");
                    } else if name.eq_ignore_ascii_case("authorization") {
                        authorization = value.trim().to_string();
                    }
                }
            }
            let mut body = vec![0u8; length];
            if length > 0 {
                reader.read_exact(&mut body).expect("request body");
            }
            drop(reader);
            recorded.push(Recorded {
                request_line: request_line.trim().to_string(),
                authorization,
                body,
            });
            let reason = match reply.status {
                200 => "OK",
                401 => "Unauthorized",
                429 => "Too Many Requests",
                500 => "Internal Server Error",
                503 => "Service Unavailable",
                _ => "Status",
            };
            let response = format!(
                "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                reply.status,
                reason,
                reply.content_type,
                reply.body.len(),
                reply.body
            );
            stream
                .write_all(response.as_bytes())
                .expect("mock response");
            stream.flush().expect("flush mock response");
        }
        recorded
    });
    (endpoint, handle)
}

/// A loopback listener that accepts the expected connections and closes
/// each without a response: a deterministic unreachable endpoint that
/// never risks a reused-port race.
fn closing_server(accepts: usize) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind closing server");
    listener
        .set_nonblocking(true)
        .expect("nonblocking closing server");
    let endpoint = format!(
        "http://{}/v1",
        listener.local_addr().expect("closing server address")
    );
    let handle = std::thread::spawn(move || {
        for _ in 0..accepts {
            let deadline = Instant::now() + Duration::from_secs(30);
            let stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("waiting for closing connection: {error}"),
                }
            };
            drop(stream);
        }
    });
    (endpoint, handle)
}

#[test]
fn transient_rate_limit_retries_and_completes_without_leaking_the_key() {
    let (scratch, creds) = fixture("wisp-provider-rate-limit-transient");
    let dir = scratch.as_path();
    const KEY: &str = "fixture-transient-key-3b8f";
    let (endpoint, server) = serve(vec![
        Reply::status(429, r#"{"error":"slow down"}"#),
        Reply::status(429, r#"{"error":"slow down"}"#),
        Reply::sse("Recovered reply"),
    ]);
    config::credentials::store(&creds, "openai", KEY, &endpoint).unwrap();

    let out = run_exec(dir, &creds, Some(("openai", "old-model")), "hello");
    let value = final_json(&out, 0);
    assert_eq!(
        string_field(&value, "outcome").as_deref(),
        Some("completed")
    );
    assert_eq!(string_field(&value, "provider").as_deref(), Some("openai"));
    assert_eq!(string_field(&value, "model").as_deref(), Some("old-model"));
    assert_eq!(
        string_field(&value, "reply").as_deref(),
        Some("Recovered reply")
    );

    let records = server.join().expect("mock server completed");
    assert_eq!(
        records.len(),
        3,
        "two rate-limited attempts then the answer"
    );
    for record in &records {
        assert_eq!(record.request_line, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(record.authorization, format!("Bearer {KEY}"));
        let request = provider::parse_json(&record.body).expect("request JSON");
        assert_eq!(
            request.get("model").and_then(provider::JVal::as_str),
            Some("old-model")
        );
    }

    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    let journal = journal_text(dir);
    assert!(!stdout.contains(KEY), "no key in stdout: {stdout}");
    assert!(!stderr.contains(KEY), "no key in stderr: {stderr}");
    assert!(!journal.contains(KEY), "no key in journal");
}

#[test]
fn persistent_rate_limit_fails_and_preserves_selection_for_the_next_run() {
    let (scratch, creds) = fixture("wisp-provider-rate-limit-persistent");
    let dir = scratch.as_path();
    const KEY: &str = "fixture-limited-key-9c42";
    std::fs::write(dir.join("catalog-openai.json"), r#"{"ids":["old-model"]}"#).unwrap();
    let limited = format!(r#"{{"error":"rate limited {KEY}"}}"#);
    let (endpoint, server) = serve(vec![
        Reply::status(429, limited.clone()),
        Reply::status(429, limited.clone()),
        Reply::status(429, limited),
        Reply::sse("Selection survived"),
    ]);
    config::credentials::store(&creds, "openai", KEY, &endpoint).unwrap();

    let out = run_exec(dir, &creds, None, "hello");
    let value = final_json(&out, 1);
    assert_eq!(string_field(&value, "outcome").as_deref(), Some("failed"));
    assert_eq!(string_field(&value, "provider").as_deref(), Some("openai"));
    assert_eq!(string_field(&value, "model").as_deref(), Some("old-model"));
    assert_eq!(value.get("reply"), Some(&provider::JVal::Null));
    let error = string_field(&value, "error").expect("error text");
    assert!(
        error.contains("provider openai") && error.contains("rate limited (HTTP 429)"),
        "{error}"
    );
    assert!(
        error.contains("/model switches") && error.contains("wisp login openai to fix"),
        "{error}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(KEY), "no key in stdout: {stdout}");
    assert!(!stderr.contains(KEY), "no key in stderr: {stderr}");
    let journal = journal_text(dir);
    assert!(!journal.contains(KEY), "no key in journal");
    assert!(
        journal.contains("rate limited (HTTP 429)"),
        "journal keeps the failure classification"
    );
    assert!(
        journal.contains("[redacted]"),
        "raw journal failure redacts the echoed credential"
    );

    let out = run_exec(dir, &creds, None, "hello again");
    let value = final_json(&out, 0);
    assert_eq!(
        string_field(&value, "outcome").as_deref(),
        Some("completed")
    );
    assert_eq!(string_field(&value, "provider").as_deref(), Some("openai"));
    assert_eq!(string_field(&value, "model").as_deref(), Some("old-model"));
    assert_eq!(
        string_field(&value, "reply").as_deref(),
        Some("Selection survived")
    );

    let records = server.join().expect("mock server completed");
    assert_eq!(
        records.len(),
        4,
        "three failed attempts then the recovered run"
    );
    for record in &records {
        assert_eq!(record.request_line, "POST /v1/chat/completions HTTP/1.1");
        assert_eq!(record.authorization, format!("Bearer {KEY}"));
        let request = provider::parse_json(&record.body).expect("request JSON");
        assert_eq!(
            request.get("model").and_then(provider::JVal::as_str),
            Some("old-model"),
            "the selected model survives the failed run"
        );
    }
}

#[test]
fn rejected_key_fails_without_retrying_and_redacts_the_echoed_credential() {
    let (scratch, creds) = fixture("wisp-provider-rejected-key");
    let dir = scratch.as_path();
    const KEY: &str = "opaque-echo-key-5d2e";
    let (endpoint, server) = serve(vec![Reply::status(
        401,
        format!(r#"{{"error":"invalid credential {KEY}"}}"#),
    )]);
    config::credentials::store(&creds, "openai", KEY, &endpoint).unwrap();

    let out = run_exec(dir, &creds, Some(("openai", "old-model")), "hello");
    let value = final_json(&out, 1);
    assert_eq!(string_field(&value, "outcome").as_deref(), Some("failed"));
    assert_eq!(string_field(&value, "provider").as_deref(), Some("openai"));
    assert_eq!(string_field(&value, "model").as_deref(), Some("old-model"));
    assert_eq!(value.get("reply"), Some(&provider::JVal::Null));
    let error = string_field(&value, "error").expect("error text");
    assert!(
        error.contains(
            "provider openai: credentials rejected (HTTP 401) — /login openai to reconnect"
        ),
        "{error}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stdout.contains(KEY), "no key in stdout: {stdout}");
    assert!(!stderr.contains(KEY), "no key in stderr: {stderr}");
    let journal = journal_text(dir);
    assert!(!journal.contains(KEY), "no key in journal");
    assert!(
        journal.contains("[redacted]"),
        "journal raw failure redacts the echoed credential"
    );
    assert!(
        journal.contains("provider status 401"),
        "journal keeps the raw status failure"
    );

    let records = server.join().expect("mock server completed");
    assert_eq!(records.len(), 1, "a rejected credential is not retried");
}

#[test]
fn failed_oauth_refresh_fails_loudly_without_clobbering_or_leaking_the_grant() {
    let (scratch, creds) = fixture("wisp-provider-oauth-offline");
    let dir = scratch.as_path();
    const ACCESS: &str = "fixture-expired-access-7e1a";
    const REFRESH: &str = "fixture-refresh-grant-2c9b";
    let (endpoint, server) = closing_server(2);
    config::credentials::store_keyless(&creds, "oauthmock", &endpoint).unwrap();
    config::credentials::store_oauth(
        &creds,
        "oauthmock",
        ACCESS,
        REFRESH,
        1,
        &format!("{endpoint}/token"),
        "fixture-client",
    )
    .unwrap();
    let before = std::fs::read(&creds).expect("credentials before");

    let check = wisp(dir, &creds, &["auth", "check", "oauthmock"], &[]);
    assert_eq!(check.status.code(), Some(1), "{check:?}");
    let check_out = String::from_utf8_lossy(&check.stdout);
    let check_err = String::from_utf8_lossy(&check.stderr);
    assert!(check_out.contains("oauthmock: FAIL"), "{check_out}");
    assert!(
        check_out.contains("token endpoint unreachable"),
        "{check_out}"
    );
    for token in [ACCESS, REFRESH] {
        assert!(!check_out.contains(token), "{check_out}");
        assert!(!check_err.contains(token), "{check_err}");
    }
    assert_eq!(
        std::fs::read(&creds).expect("credentials after auth check"),
        before,
        "a failed refresh leaves the stored grant untouched"
    );

    let out = run_exec(dir, &creds, Some(("oauthmock", "old-model")), "hello");
    let value = final_json(&out, 1);
    assert_eq!(string_field(&value, "outcome").as_deref(), Some("failed"));
    let error = string_field(&value, "error").expect("error text");
    assert!(
        error.contains("provider oauthmock unavailable")
            && error.contains("token endpoint unreachable"),
        "{error}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    for token in [ACCESS, REFRESH] {
        assert!(!stdout.contains(token), "no token in stdout: {stdout}");
        assert!(!stderr.contains(token), "no token in stderr: {stderr}");
        assert!(
            !journal_text_if_any(dir).contains(token),
            "no token in journal"
        );
    }
    assert_eq!(
        std::fs::read(&creds).expect("credentials after exec"),
        before,
        "a failed refresh leaves the stored grant untouched"
    );
    server.join().expect("closing token endpoint completed");
}

#[test]
fn custom_endpoint_url_and_transport_failures_are_actionable_and_redacted() {
    let (scratch, creds) = fixture("wisp-provider-custom-endpoints");
    let dir = scratch.as_path();
    const KEY_A: &str = "fixture-custom-bad-url-key";
    config::credentials::store(&creds, "customa", KEY_A, "ftp://127.0.0.1:9/v1").unwrap();

    let bad = wisp(dir, &creds, &["auth", "check", "customa"], &[]);
    assert_eq!(bad.status.code(), Some(1), "{bad:?}");
    let stdout = String::from_utf8_lossy(&bad.stdout);
    let stderr = String::from_utf8_lossy(&bad.stderr);
    assert!(stdout.contains("customa: FAIL"), "{stdout}");
    assert!(
        stdout.contains("base URL must start with http:// or https://"),
        "{stdout}"
    );
    assert!(
        !stdout.contains(KEY_A) && !stderr.contains(KEY_A),
        "no key leaked"
    );

    const KEY_B: &str = "fixture-custom-unreachable-key";
    let (endpoint_b, server_b) = closing_server(1);
    config::credentials::store(&creds, "customb", KEY_B, &endpoint_b).unwrap();
    let unreachable = wisp(dir, &creds, &["auth", "check", "customb"], &[]);
    assert_eq!(unreachable.status.code(), Some(1), "{unreachable:?}");
    let stdout = String::from_utf8_lossy(&unreachable.stdout);
    let stderr = String::from_utf8_lossy(&unreachable.stderr);
    assert!(stdout.contains("customb: FAIL"), "{stdout}");
    assert!(
        stdout.contains("provider transport") || stdout.contains("provider timeout"),
        "{stdout}"
    );
    assert!(
        !stdout.contains(KEY_B) && !stderr.contains(KEY_B),
        "no key leaked"
    );
    server_b
        .join()
        .expect("unreachable auth-check endpoint completed");

    const KEY_C: &str = "fixture-custom-exec-key";
    let (endpoint_c, server_c) = closing_server(3);
    config::credentials::store(&creds, "customc", KEY_C, &endpoint_c).unwrap();
    let out = run_exec(dir, &creds, Some(("customc", "old-model")), "hello");
    let value = final_json(&out, 1);
    assert_eq!(string_field(&value, "outcome").as_deref(), Some("failed"));
    assert_eq!(string_field(&value, "provider").as_deref(), Some("customc"));
    let error = string_field(&value, "error").expect("error text");
    assert!(
        error.contains("provider customc unreachable (connection failed)"),
        "{error}"
    );
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        !stdout.contains(KEY_C) && !stderr.contains(KEY_C),
        "no key leaked"
    );
    assert!(!journal_text(dir).contains(KEY_C), "no key in journal");
    server_c
        .join()
        .expect("unreachable exec endpoint completed");
}
