//! OAuth device-flow tests: `login --oauth` against a scripted
//! loopback authorizer, transparent refresh on `auth check`, and
//! loud failure without a refresh grant. Env-var access is
//! serialized; every run uses a fresh credentials file and port.
//! Token material is fake; assertions prove it never prints.

use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{
    atomic::{AtomicU64, Ordering},
    Mutex,
};
use std::thread;
use std::time::Duration;

static SEQ: AtomicU64 = AtomicU64::new(0);
static ENV_SERIAL: Mutex<()> = Mutex::new(());

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch() -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("wisp-oauth-{}-{id}", std::process::id()))
}

/// One scripted exchange: the request head must start with
/// `expect_head` and contain `expect_part` ("" skips), then the
/// canned response goes back.
struct Step {
    expect_head: &'static str,
    expect_part: &'static str,
    response: String,
}

fn reply(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// Serves the steps in order, one connection each, then drops
/// the listener (an unexpected extra connection refuses loudly
/// instead of hanging the test).
fn serve_script(steps: Vec<Step>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        for step in steps {
            let (mut stream, _) = listener.accept().expect("accept");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            let mut head = Vec::new();
            let mut piece = [0u8; 1024];
            loop {
                let n = stream.read(&mut piece).expect("read");
                assert!(n > 0, "client closed early");
                head.extend_from_slice(&piece[..n]);
                if let Some(i) = head.windows(4).position(|w| w == b"\r\n\r\n") {
                    let mut body = head.split_off(i + 4);
                    let head_text = String::from_utf8(head).expect("ascii head");
                    let length = head_text
                        .lines()
                        .find_map(|line| {
                            line.split_once(':').and_then(|(name, value)| {
                                if name.trim().eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                        })
                        .unwrap_or(0);
                    while body.len() < length {
                        let n = stream.read(&mut piece).expect("read body");
                        assert!(n > 0, "client closed mid-body");
                        body.extend_from_slice(&piece[..n]);
                    }
                    let raw = head_text.clone() + &String::from_utf8(body).expect("utf8 body");
                    assert!(
                        head_text.starts_with(step.expect_head),
                        "head {head_text:?} vs {}",
                        step.expect_head
                    );
                    if !step.expect_part.is_empty() {
                        assert!(
                            raw.contains(step.expect_part),
                            "missing {:?} in {raw:?}",
                            step.expect_part
                        );
                    }
                    stream.write_all(step.response.as_bytes()).expect("write");
                    stream.flush().expect("flush");
                    break;
                }
            }
        }
    });
    format!("http://127.0.0.1:{port}")
}

fn run(args: &[&str], creds: &PathBuf) -> (bool, String, String) {
    let child = Command::new(wisp())
        .args(args)
        .env("WISP_CREDENTIALS_FILE", creds)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    let out = child.wait_with_output().expect("waits");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

fn write_creds(path: &PathBuf, text: &str) {
    std::fs::write(path, text).expect("fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("chmod");
    }
}

#[test]
fn device_login_stores_grant_and_leaks_nothing() {
    let _guard = ENV_SERIAL.lock().expect("serial");
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let base = serve_script(vec![
        Step {
            expect_head: "POST /device ",
            expect_part: "client_id=test-client",
            response: reply(
                "200 OK",
                r#"{"device_code":"dev-code-1","user_code":"USER-7X2","verification_uri":"http://example.test/approve","expires_in":600,"interval":1}"#,
            ),
        },
        Step {
            expect_head: "POST /token ",
            expect_part: "grant_type=urn%3aietf%3aparams%3aoauth%3agrant-type%3adevice_code",
            response: reply("400 Bad Request", r#"{"error":"authorization_pending"}"#),
        },
        Step {
            expect_head: "POST /token ",
            expect_part: "device_code=dev-code-1",
            response: reply(
                "200 OK",
                r#"{"access_token":"tok-live-a","refresh_token":"ref-live-a","expires_in":3600}"#,
            ),
        },
    ]);
    let (ok, out, err) = run(
        &[
            "login",
            "--oauth",
            "oauthmock",
            "--device-url",
            &format!("{base}/device"),
            "--token-url",
            &format!("{base}/token"),
            "--client-id",
            "test-client",
            "--scope",
            "read write",
        ],
        &creds,
    );
    assert!(ok, "login: {out} {err}");
    // The user code is display-intended; everything else stays
    // in request bodies and the credentials file.
    assert!(out.contains("USER-7X2"), "{out}");
    assert!(!out.contains("tok-live-a"), "{out}");
    assert!(!out.contains("ref-live-a"), "{out}");
    assert!(!out.contains("dev-code-1"), "{out}");
    assert!(!err.contains("tok-live-a"), "{err}");
    let stored = std::fs::read_to_string(&creds).expect("grant stored");
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHMOCK_ACCESS_TOKEN=tok-live-a"),
        "{stored}"
    );
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHMOCK_REFRESH_TOKEN=ref-live-a"),
        "{stored}"
    );
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHMOCK_CLIENT_ID=test-client"),
        "{stored}"
    );
    assert!(!stored.contains("dev-code-1"), "{stored}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            std::fs::metadata(&creds)
                .expect("stat")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn expired_grant_refreshes_transparently_on_probe() {
    let _guard = ENV_SERIAL.lock().expect("serial");
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let base = serve_script(vec![
        Step {
            expect_head: "POST /token ",
            expect_part: "grant_type=refresh_token",
            response: reply(
                "200 OK",
                r#"{"access_token":"tok-new-b","expires_in":3600}"#,
            ),
        },
        Step {
            expect_head: "GET /models ",
            expect_part: "Authorization: Bearer tok-new-b",
            response: reply("200 OK", r#"{"data":[{"id":"m-b"}]}"#),
        },
    ]);
    write_creds(
        &creds,
        &format!(
            "WISP_PROVIDER_OAUTHREF_ACCESS_TOKEN=tok-old-b\nWISP_PROVIDER_OAUTHREF_TOKEN_EXPIRES_AT=1\nWISP_PROVIDER_OAUTHREF_REFRESH_TOKEN=ref-old-b\nWISP_PROVIDER_OAUTHREF_TOKEN_URL={base}/token\nWISP_PROVIDER_OAUTHREF_CLIENT_ID=c\nWISP_PROVIDER_OAUTHREF_BASE_URL={base}\n"
        ),
    );
    let (ok, out, err) = run(&["auth", "check", "oauthref"], &creds);
    assert!(ok, "probe: {out} {err}");
    assert!(
        out.contains("oauthref: ok (1 model(s), oauth token from file)"),
        "{out}"
    );
    assert!(!out.contains("tok-new-b"), "{out}");
    assert!(!out.contains("ref-old-b"), "{out}");
    // The refreshed access token persisted; the server answered
    // without a new refresh token, so the old one is kept.
    let stored = std::fs::read_to_string(&creds).expect("grant kept");
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHREF_ACCESS_TOKEN=tok-new-b"),
        "{stored}"
    );
    assert!(
        stored.contains("WISP_PROVIDER_OAUTHREF_REFRESH_TOKEN=ref-old-b"),
        "{stored}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn missing_endpoints_fail_before_any_dial() {
    let _guard = ENV_SERIAL.lock().expect("serial");
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    // No flags, no env, no preset: usage error, no network.
    let child = Command::new(wisp())
        .args(["login", "--oauth", "presetless", "--client-id", "c"])
        .env("WISP_CREDENTIALS_FILE", &creds)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    let out = child.wait_with_output().expect("waits");
    assert_eq!(out.status.code(), Some(2), "usage exits 2");
    let err = String::from_utf8_lossy(&out.stderr).into_owned();
    assert!(err.contains("--device-url"), "{err}");
    // A preset provider skips the endpoint requirement (the
    // URLs are public); the client id is still mandatory. The
    // preset points at the real Google endpoint, so this test
    // only asserts the arg validation — never dials.
    let child = Command::new(wisp())
        .args(["login", "--oauth", "gemini"])
        .env("WISP_CREDENTIALS_FILE", &creds)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    let out = child.wait_with_output().expect("waits");
    assert_eq!(out.status.code(), Some(2), "missing client id exits 2");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn expired_grant_without_refresh_fails_loud() {
    let _guard = ENV_SERIAL.lock().expect("serial");
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    write_creds(
        &creds,
        "WISP_PROVIDER_OAUTHEXP_ACCESS_TOKEN=tok-old-c\nWISP_PROVIDER_OAUTHEXP_TOKEN_EXPIRES_AT=1\nWISP_PROVIDER_OAUTHEXP_BASE_URL=http://127.0.0.1:9/\n",
    );
    let (ok, out, _) = run(&["auth", "check", "oauthexp"], &creds);
    assert!(!ok, "expired grant without refresh must fail");
    assert!(out.contains("oauthexp: FAIL"), "{out}");
    assert!(out.contains("expired"), "{out}");
    assert!(!out.contains("tok-old-c"), "{out}");
    std::fs::remove_dir_all(&dir).ok();
}
