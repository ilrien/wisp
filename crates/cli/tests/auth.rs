//! Auth cycle tests (EVE-52): `login` stores 0600, `models`
//! lists against a live loopback fixture and caches ids, `logout`
//! removes. Env-var access is serialized; every run uses a fresh
//! credentials file and mock port.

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

/// Acquires the env-var serialization lock.
///
/// A panic while holding this lock poisons it, and `expect` would then turn
/// one real failure into every later test failing with `PoisonError`, hiding
/// the actual defect. Recover the guard so a single failure reports once.
fn serial() -> std::sync::MutexGuard<'static, ()> {
    ENV_SERIAL
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// `wisp exec` preflights the coding loadout, which resolves each member
/// binary beside the `wisp` executable. `cargo test -p cli` builds only
/// this package's targets, so those sibling binaries are not guaranteed to
/// exist; the workspace gate builds them. Skip with an explicit reason rather
/// than failing on a missing build artifact.
macro_rules! require_loadout_binaries {
    () => {
        let dir = match wisp().parent() {
            Some(dir) => dir.to_path_buf(),
            None => return,
        };
        // `resolve_loadout_binary` probes the exe dir and then its parent,
        // so a binary is available if either location holds it.
        let parent = dir.parent().map(|up| up.to_path_buf());
        let available = |binary: &str| {
            dir.join(binary).is_file()
                || parent.as_ref().is_some_and(|up| up.join(binary).is_file())
        };
        let missing: Vec<&str> = ["wisp-fs", "wisp-bash", "wisp-git"]
            .into_iter()
            .filter(|binary| !available(binary))
            .collect();
        if !missing.is_empty() {
            eprintln!(
                "skipping: loadout member binaries {:?} are not built beside {}; \
                 run the workspace gate or build cli with its loadout members",
                missing,
                dir.display()
            );
            return;
        }
    };
}

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch() -> PathBuf {
    let id = SEQ.fetch_add(1, Ordering::SeqCst);
    std::env::temp_dir().join(format!("eve52-auth-{}-{id}", std::process::id()))
}

/// One-shot mock: checks the Bearer head, serves the models list.
fn serve_models(expected_key: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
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
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8(head).expect("ascii head");
        assert!(head.starts_with("GET /models "), "{head}");
        assert!(
            head.contains(&format!("Authorization: Bearer {expected_key}")),
            "{head}"
        );
        let body = r#"{"object":"list","data":[{"id":"mock-a"},{"id":"mock-b"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
    });
    format!("http://127.0.0.1:{port}/")
}

fn run(cmd: &mut Command, stdin: Option<&str>, creds: &PathBuf) -> (bool, String, String) {
    let mut child = cmd
        .env("WISP_CREDENTIALS_FILE", creds)
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawns");
    if let Some(text) = stdin {
        child
            .stdin
            .take()
            .expect("piped")
            .write_all(text.as_bytes())
            .expect("writes key");
    }
    let out = child.wait_with_output().expect("waits");
    (
        out.status.success(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    )
}

#[cfg(unix)]
fn mode(path: &PathBuf) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).expect("stat").permissions().mode() & 0o777
}

#[test]
fn login_models_logout_cycle() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let base = serve_models("cycle-key-abc");

    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "mock", &base]),
        Some("cycle-key-abc\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    assert!(!out.contains("cycle-key-abc"), "{out}");
    #[cfg(unix)]
    assert_eq!(mode(&creds), 0o600);

    let (ok, out, _) = run(Command::new(wisp()).args(["models", "mock"]), None, &creds);
    assert!(ok, "models: {out}");
    assert!(out.contains("mock-a") && out.contains("mock-b"), "{out}");
    assert!(!out.contains("cycle-key-abc"), "{out}");
    let cache = dir.join("catalog-mock.json");
    let cached = std::fs::read_to_string(&cache).expect("cache written");
    // Exact bytes: the double-quote bug (`""mock-a""`) passed a
    // `contains` check while `read_catalog` rejected the file, so a
    // correct login could never yield a live session.
    assert_eq!(cached, "{\"ids\":[\"mock-a\",\"mock-b\"]}", "{cached}");

    let (ok, out, _) = run(Command::new(wisp()).args(["logout", "mock"]), None, &creds);
    assert!(ok, "logout: {out}");
    let (ok, _, err) = run(Command::new(wisp()).args(["models", "mock"]), None, &creds);
    assert!(!ok, "models after logout must fail");
    assert!(err.contains("login"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// A catalog fetch is not a session call: `wisp models` journals
/// nothing.
///
/// The ledger contract says "wisp models catalog fetches are not
/// session calls: they journal nothing", and nothing proved it. A
/// catalog GET is a real provider request, so the tempting regression
/// is to bill it — every one of the other `models` tests would still
/// pass, because they only assert stdout and the cache file, and the
/// ledger would quietly under-report a billed call forever after.
///
/// The fetch is made real first (ids printed, cache bytes exact), so
/// a broken fixture cannot make this pass vacuously; then the session
/// root must still hold zero segment files and report zero turns.
#[test]
fn models_catalog_fetch_leaves_the_usage_ledger_empty() {
    let _guard = serial();
    let dir = scratch();
    let segments = dir.join("segments");
    std::fs::create_dir_all(&segments).expect("mkdir");
    let creds = dir.join("credentials.env");
    let base = serve_models("ledger-key-abc");

    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "mock", &base]),
        Some("ledger-key-abc\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let (ok, out, _) = run(Command::new(wisp()).args(["models", "mock"]), None, &creds);
    assert!(ok, "models: {out}");
    // The fetch really happened before the ledger assertions.
    assert!(out.contains("mock-a") && out.contains("mock-b"), "{out}");
    let cached = std::fs::read_to_string(dir.join("catalog-mock.json")).expect("cache written");
    assert_eq!(cached, "{\"ids\":[\"mock-a\",\"mock-b\"]}", "{cached}");

    let journaled = std::fs::read_dir(&segments)
        .expect("segments dir readable")
        .count();
    assert_eq!(
        journaled, 0,
        "a catalog fetch must write no session journal: {journaled} file(s)"
    );
    let output = Command::new(wisp())
        .arg("usage")
        .arg(&dir)
        .output()
        .expect("usage runs");
    assert!(output.status.success(), "exit 0: {output:?}");
    let stdout = String::from_utf8(output.stdout).expect("utf8");
    assert!(stdout.contains("billed turns: 0"), "{stdout}");
    assert!(stdout.contains("estimated cost: $0.000000"), "{stdout}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn login_refuses_empty_key_and_unknown_logout_fails() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let (ok, _, _) = run(
        Command::new(wisp()).args(["login", "mock"]),
        Some("   \n"),
        &creds,
    );
    assert!(!ok, "empty key refused");
    let (ok, _, err) = run(Command::new(wisp()).args(["logout", "ghost"]), None, &creds);
    assert!(!ok, "unknown logout fails");
    assert!(err.contains("ghost"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

/// One-shot mock asserting an exact models path and auth header line.
fn serve_models_shaped(
    expected_path: &'static str,
    expected_auth: &'static str,
    doc: &'static str,
) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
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
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8(head).expect("ascii head");
        assert!(head.starts_with(&format!("GET {expected_path} ")), "{head}");
        assert!(head.contains(expected_auth), "{head}");
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{doc}",
            doc.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
    });
    format!("http://127.0.0.1:{port}")
}

#[test]
fn models_uses_provider_wire_shape() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");

    // Anthropic: x-api-key against /v1/models.
    let base = serve_models_shaped(
        "/v1/models",
        "x-api-key: matrix-key",
        r#"{"data":[{"id":"claude-sonnet-4-6"}]}"#,
    );
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "anthropic", &base]),
        Some("matrix-key\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["models", "anthropic"]),
        None,
        &creds,
    );
    assert!(ok, "models: {out}");
    assert!(out.contains("claude-sonnet-4-6"), "{out}");
    assert!(!out.contains("matrix-key"), "{out}");

    // Gemini: x-goog-api-key against /v1beta/models, prefix stripped.
    let base = serve_models_shaped(
        "/v1beta/models",
        "x-goog-api-key: matrix-key",
        r#"{"models":[{"name":"models/gemini-2.0-flash"}]}"#,
    );
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "gemini", &base]),
        Some("matrix-key\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["models", "gemini"]),
        None,
        &creds,
    );
    assert!(ok, "models: {out}");
    assert!(out.contains("gemini-2.0-flash"), "{out}");
    assert!(!out.contains("models/gemini"), "{out}");
    std::fs::remove_dir_all(&dir).ok();
}

/// One-shot mock serving a fixed body to any GET path (the
/// probe and registry tests assert on CLI output, not the
/// request line, so one flexible responder covers both).
fn serve_get(doc: &'static str) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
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
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{doc}",
            doc.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
    });
    format!("http://127.0.0.1:{port}/")
}

/// A bound-then-dropped port: connecting refuses immediately, so
/// the probe reports transport failure without waiting.
fn dead_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    drop(listener);
    format!("http://127.0.0.1:{port}/")
}

#[test]
fn auth_check_reports_ok_and_fail_per_provider() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let base_ok = serve_get(r#"{"data":[{"id":"m-a"}]}"#);
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "probea", &base_ok]),
        Some("probe-key-a\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let base_dead = dead_base();
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "probeb", &base_dead]),
        Some("probe-key-b\n"),
        &creds,
    );
    assert!(ok, "login: {out}");

    let (ok, out, _) = run(Command::new(wisp()).args(["auth", "check"]), None, &creds);
    assert!(!ok, "one dead provider fails the probe");
    assert!(
        out.contains("probea: ok (1 model(s), api key from file)"),
        "{out}"
    );
    assert!(out.contains("probeb: FAIL"), "{out}");
    assert!(!out.contains("probe-key-a"), "{out}");
    assert!(!out.contains("probe-key-b"), "{out}");

    // Single-provider check needs a fresh one-shot mock (the
    // first was consumed) and re-login repoints the base URL.
    let base_ok2 = serve_get(r#"{"data":[{"id":"m-a"}]}"#);
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "probea", &base_ok2]),
        Some("probe-key-a\n"),
        &creds,
    );
    assert!(ok, "re-login: {out}");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["auth", "check", "probea"]),
        None,
        &creds,
    );
    assert!(ok, "single check: {out}");
    assert!(
        out.contains("probea: ok (1 model(s), api key from file)"),
        "{out}"
    );

    let (ok, out, _) = run(
        Command::new(wisp()).args(["auth", "check", "nosuch"]),
        None,
        &creds,
    );
    assert!(!ok, "unknown provider fails");
    assert!(out.contains("nosuch: FAIL"), "{out}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn registry_models_keyless_with_stale_fallback() {
    let _guard = serial();
    let var = "WISP_PROVIDER_REGCAT_CATALOG_URL";
    let previous = std::env::var_os(var);
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    // No login at all: a registry fetch needs no key.
    let base = serve_get(r#"{"data":[{"id":"reg-a"},{"id":"reg-b"}]}"#);
    std::env::set_var(var, format!("{base}catalog.json"));
    let (ok, out, _) = run(
        Command::new(wisp()).args(["models", "regcat"]),
        None,
        &creds,
    );
    assert!(ok, "registry models: {out}");
    assert!(out.contains("reg-a") && out.contains("reg-b"), "{out}");
    let cache = dir.join("catalog-regcat.json");
    let cached = std::fs::read_to_string(&cache).expect("cache written");
    assert_eq!(cached, "{\"ids\":[\"reg-a\",\"reg-b\"]}", "{cached}");

    // Dead registry with a warm cache: stale ids print, exit 0.
    std::env::set_var(var, format!("{}catalog.json", dead_base()));
    let (ok, out, err) = run(
        Command::new(wisp()).args(["models", "regcat"]),
        None,
        &creds,
    );
    assert!(ok, "stale fallback exits 0: {out} {err}");
    assert!(out.contains("reg-a") && out.contains("reg-b"), "{out}");
    assert!(err.contains("stale"), "{err}");

    // Dead registry with no cache: exit 1.
    std::fs::remove_file(&cache).expect("drop cache");
    let (ok, _, err) = run(
        Command::new(wisp()).args(["models", "regcat"]),
        None,
        &creds,
    );
    assert!(!ok, "no cache means failure");
    assert!(err.contains("models fetch failed"), "{err}");
    match previous {
        Some(value) => std::env::set_var(var, value),
        None => std::env::remove_var(var),
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Aggregator-compat proof (the opencode.ai/zen shape): a plain
/// OpenAI-compatible gateway serving namespaced model ids drives
/// a live `exec` turn end to end — no Wisp-side gateway logic.
#[test]
fn gateway_namespaced_models_drive_exec() {
    require_loadout_binaries!();
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        // 1. `wisp models gw`: the namespaced catalog.
        let (mut stream, _) = listener.accept().expect("accept models");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("read");
            assert!(n > 0, "client closed early");
            head.extend_from_slice(&piece[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let doc = r#"{"data":[{"id":"zen/anthropic/claude-x"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{doc}",
            doc.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
        // 2. `wisp exec`: one chat turn against the namespaced id.
        let (mut stream, _) = listener.accept().expect("accept chat");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut raw = Vec::new();
        loop {
            let n = stream.read(&mut piece).expect("read");
            assert!(n > 0, "client closed early");
            raw.extend_from_slice(&piece[..n]);
            if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                let mut body = raw.split_off(i + 4);
                let head_text = String::from_utf8(raw).expect("ascii head");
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
                raw = head_text.into_bytes();
                raw.extend_from_slice(&body);
                break;
            }
        }
        let raw = String::from_utf8(raw).expect("ascii request");
        assert!(raw.starts_with("POST /chat/completions "), "{raw}");
        assert!(
            raw.contains("\"model\":\"zen/anthropic/claude-x\""),
            "{raw}"
        );
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"gateway says hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
    });
    let base = format!("http://127.0.0.1:{port}/");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "gw", &base]),
        Some("gateway-key\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let (ok, out, _) = run(Command::new(wisp()).args(["models", "gw"]), None, &creds);
    assert!(ok, "models: {out}");
    assert!(out.contains("zen/anthropic/claude-x"), "{out}");
    let root = dir.join("sess");
    let (ok, out, err) = run(
        Command::new(wisp()).args(["exec", root.to_str().expect("utf8 root"), "--", "hello"]),
        None,
        &creds,
    );
    assert!(ok, "exec: {out} {err}");
    assert!(out.contains("gateway says hi"), "{out}");
    assert!(!out.contains("gateway-key"), "{out}");
    std::fs::remove_dir_all(&dir).ok();
}

/// models.dev envelope end to end: the community registry doc
/// filters to the requested provider (no login — registries are
/// public), and an unknown provider fails loud with a count.
#[test]
fn models_dev_registry_filters_by_provider() {
    let _guard = serial();
    let var = "WISP_PROVIDER_DEVPROV_CATALOG_URL";
    let previous = std::env::var_os(var);
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let doc = r#"{"devprov":{"models":{"dev-a":{"cost":{"input":1}},"dev-b":{}}},"other":{"models":{"other-a":{}}}}"#;
    let base = serve_get(doc);
    std::env::set_var(var, format!("{base}api.json"));
    let (ok, out, _) = run(
        Command::new(wisp()).args(["models", "devprov"]),
        None,
        &creds,
    );
    assert!(ok, "registry models: {out}");
    assert!(out.contains("dev-a") && out.contains("dev-b"), "{out}");
    assert!(!out.contains("other-a"), "{out}");
    let cache = dir.join("catalog-devprov.json");
    let cached = std::fs::read_to_string(&cache).expect("cache written");
    assert_eq!(cached, "{\"ids\":[\"dev-a\",\"dev-b\"]}", "{cached}");

    let var_ghost = "WISP_PROVIDER_GHOSTX_CATALOG_URL";
    let previous_ghost = std::env::var_os(var_ghost);
    let base2 = serve_get(doc);
    std::env::set_var(var_ghost, format!("{base2}api.json"));
    let (ok, _, err) = run(
        Command::new(wisp()).args(["models", "ghostx"]),
        None,
        &creds,
    );
    assert!(!ok, "unknown registry provider fails");
    assert!(err.contains("no provider"), "{err}");
    assert!(err.contains("2 provider(s)"), "{err}");
    match previous {
        Some(value) => std::env::set_var(var, value),
        None => std::env::remove_var(var),
    }
    match previous_ghost {
        Some(value) => std::env::set_var(var_ghost, value),
        None => std::env::remove_var(var_ghost),
    }
    std::fs::remove_dir_all(&dir).ok();
}

fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Registry TTL end to end: a fresh meta serves the cache with
/// no network (a dead URL proves no dial happens), `--refresh`
/// forces the pull, and an ancient stamp pulls again.
#[test]
fn registry_ttl_skips_fetch_until_refresh() {
    let _guard = serial();
    let var = "WISP_PROVIDER_TTLPROV_CATALOG_URL";
    let previous = std::env::var_os(var);
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let dead = format!("{}api.json", dead_base());
    std::fs::write(dir.join("catalog-ttlprov.json"), "{\"ids\":[\"ttl-a\"]}").expect("cache");
    std::fs::write(
        dir.join("catalog-ttlprov.meta.json"),
        format!("{{\"fetched_at\":{},\"source\":\"{dead}\"}}", now_secs()),
    )
    .expect("meta");
    std::env::set_var(var, &dead);

    // Fresh meta: no network (the URL is dead — a dial would
    // fall into the stale path, not the fresh one).
    let (ok, out, err) = run(
        Command::new(wisp()).args(["models", "ttlprov"]),
        None,
        &creds,
    );
    assert!(ok, "fresh cache serves: {out} {err}");
    assert!(out.contains("ttl-a"), "{out}");
    assert!(err.contains("fresh"), "{err}");
    assert!(!err.contains("stale"), "{err}");

    // --refresh forces the pull: dead URL, warm cache → stale.
    let (ok, out, err) = run(
        Command::new(wisp()).args(["models", "ttlprov", "--refresh"]),
        None,
        &creds,
    );
    assert!(ok, "stale fallback exits 0: {out} {err}");
    assert!(out.contains("ttl-a"), "{out}");
    assert!(err.contains("stale"), "{err}");

    // Ancient stamp: pulls again (dead URL → stale path).
    std::fs::write(
        dir.join("catalog-ttlprov.meta.json"),
        format!("{{\"fetched_at\":1,\"source\":\"{dead}\"}}"),
    )
    .expect("old meta");
    let (ok, out, err) = run(
        Command::new(wisp()).args(["models", "ttlprov"]),
        None,
        &creds,
    );
    assert!(ok, "expired meta refetches: {out} {err}");
    assert!(err.contains("stale"), "{err}");
    match previous {
        Some(value) => std::env::set_var(var, value),
        None => std::env::remove_var(var),
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// Pricing overlay end to end: a registry price row bills a live
/// turn that the static table cannot price (namespaced ids match
/// nothing static), and `wisp usage` shows the overlay number.
#[test]
fn registry_pricing_overlay_bills_live_turn() {
    require_loadout_binaries!();
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("mock binds");
    let port = listener.local_addr().expect("addr").port();
    thread::spawn(move || {
        // 1. `wisp models payprov`: vendor catalog, no costs.
        let (mut stream, _) = listener.accept().expect("accept models");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut head = Vec::new();
        let mut piece = [0u8; 1024];
        loop {
            let n = stream.read(&mut piece).expect("read");
            assert!(n > 0, "client closed early");
            head.extend_from_slice(&piece[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let doc = r#"{"data":[{"id":"pay-a"}]}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{doc}",
            doc.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
        // 2. `wisp exec`: text turn plus a usage chunk (1000 in,
        // 500 out) so billing has counters to price.
        let (mut stream, _) = listener.accept().expect("accept chat");
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .expect("timeout");
        let mut raw = Vec::new();
        loop {
            let n = stream.read(&mut piece).expect("read");
            assert!(n > 0, "client closed early");
            raw.extend_from_slice(&piece[..n]);
            if raw.windows(4).any(|w| w == b"\r\n\r\n") {
                break;
            }
        }
        let sse = "data: {\"choices\":[{\"delta\":{\"content\":\"billed hi\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1000,\"completion_tokens\":500,\"total_tokens\":1500}}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n";
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sse}",
            sse.len()
        );
        stream.write_all(response.as_bytes()).expect("write");
        stream.flush().expect("flush");
    });
    let base = format!("http://127.0.0.1:{port}/");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "payprov", &base]),
        Some("pay-key\n"),
        &creds,
    );
    assert!(ok, "login: {out}");
    let (ok, out, _) = run(
        Command::new(wisp()).args(["models", "payprov"]),
        None,
        &creds,
    );
    assert!(ok, "models: {out}");
    // Registry price row, as a cost-bearing fetch would write:
    // $2/M in, $4/M out → 1000*2 + 500*4 = 4000 micro.
    std::fs::write(
        dir.join("pricing-payprov.json"),
        r#"{"source":"test","fetched_at":1,"rates":{"pay-a":{"prompt":2000000,"completion":4000000}}}"#,
    )
    .expect("overlay");
    let root = dir.join("sess");
    let (ok, out, err) = run(
        Command::new(wisp()).args(["exec", root.to_str().expect("utf8 root"), "--", "hi"]),
        None,
        &creds,
    );
    assert!(ok, "exec: {out} {err}");
    assert!(out.contains("billed hi"), "{out}");
    let output = Command::new(wisp())
        .args(["usage", root.to_str().expect("utf8 root")])
        .env("WISP_CREDENTIALS_FILE", &creds)
        .output()
        .expect("usage runs");
    assert!(output.status.success(), "usage: {:?}", output.status);
    let summary = String::from_utf8_lossy(&output.stdout).into_owned();
    assert!(summary.contains("estimated cost: $0.004000"), "{summary}");
    assert!(!summary.contains("unpriced"), "{summary}");
    std::fs::remove_dir_all(&dir).ok();
}

/// The provider matrix is real: every tabled vendor logs in with no
/// base URL (the default endpoint is named in the confirmation), the
/// key never echoes, and the entry resolves afterward. No network is
/// involved — login only stores — so this pins the whole table
/// through the real binary in one test.
#[test]
fn login_matrix_covers_tabled_vendors_without_base_url() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("mkdir");
    let creds = dir.join("credentials.env");
    // (provider, default endpoint fragment): the fragment is what the
    // login confirmation prints, so the assertion proves the table
    // entry the binary actually used.
    let matrix: &[(&str, &str)] = &[
        ("openai", "api.openai.com"),
        ("anthropic", "api.anthropic.com"),
        ("deepseek", "api.deepseek.com"),
        ("grok", "api.x.ai"),
        ("gemini", "generativelanguage.googleapis.com"),
        ("groq", "api.groq.com"),
        ("mistral", "api.mistral.ai"),
        ("cerebras", "api.cerebras.ai"),
        ("fireworks", "api.fireworks.ai"),
        ("together", "api.together.xyz"),
        ("openrouter", "openrouter.ai"),
        ("moonshot", "api.moonshot.ai"),
        ("minimax", "api.minimax.io"),
        ("qwen", "dashscope-intl.aliyuncs.com"),
        ("zai", "api.z.ai"),
        ("nvidia", "integrate.api.nvidia.com"),
        ("ollama", "localhost:11434"),
        ("lm-studio", "localhost:1234"),
    ];
    for (provider, endpoint) in matrix {
        let key = format!("key-for-{provider}\n");
        let (ok, out, _) = run(
            Command::new(wisp()).args(["login", provider]),
            Some(&key),
            &creds,
        );
        assert!(ok, "login {provider}: {out}");
        assert!(
            out.contains(endpoint),
            "login {provider} names its default endpoint: {out}"
        );
        assert!(
            !out.contains(&key.trim()),
            "login {provider}: key never echoes"
        );
    }
    let stored = std::fs::read_to_string(&creds).expect("credentials stored");
    for (provider, _) in matrix {
        assert!(
            stored.contains(&format!(
                "WISP_PROVIDER_{}_API_KEY=",
                provider.to_uppercase().replace('-', "_")
            )),
            "entry stored for {provider}"
        );
    }
    // A vendor with no single default still logs in when given a URL.
    let (ok, out, _) = run(
        Command::new(wisp()).args(["login", "azure", "https://example.openai.azure.com"]),
        Some("azure-key\n"),
        &creds,
    );
    assert!(ok, "login azure with URL: {out}");
    std::fs::remove_dir_all(&dir).ok();
}

/// Explicit bridge selection authorizes a saved model without copying
/// a bearer into Wisp's store or exposing it in command output.
#[test]
fn minimax_plan_bridge_reads_without_importing_the_key() {
    let _guard = serial();
    const AUTH_ENV: &str = "WISP_OPENCODE_AUTH_FILE";
    const KEY: &str = "plan-bridge-test-key";

    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let creds = dir.join("credentials.env");
    std::fs::write(&creds, "").expect("empty credential store");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600))
            .expect("credential store is private");
    }
    let auth = dir.join("opencode-auth.json");
    let auth_bytes = format!(
        "{{\"minimax-coding-plan\":{{\"type\":\"api\",\"key\":\"{KEY}\"}},\"openai\":{{\"type\":\"api\",\"key\":\"other\"}}}}"
    );
    std::fs::write(&auth, &auth_bytes).expect("auth fixture");

    let mut command = Command::new(wisp());
    command
        .args(["default", "minimax-coding-plan", "MiniMax-M3.1-Flash"])
        .current_dir(&dir)
        .env(AUTH_ENV, &auth);
    let (ok, out, err) = run(&mut command, None, &creds);

    assert!(ok, "default with the bridged key: {out} {err}");
    assert!(
        out.contains("minimax_coding_plan/MiniMax-M3.1-Flash"),
        "the plan model is accepted: {out}"
    );
    assert_eq!(
        std::fs::read(&auth).expect("auth file still readable"),
        auth_bytes.as_bytes(),
        "the source auth file was not rewritten"
    );
    let stored = std::fs::read_to_string(&creds).expect("credentials still readable");
    assert!(
        !stored.contains(KEY),
        "the key was not copied into Wisp's store"
    );
    assert!(!out.contains(KEY) && !err.contains(KEY));

    let mut logout = Command::new(wisp());
    logout
        .args(["logout", "minimax-coding-plan"])
        .env(AUTH_ENV, &auth);
    let (ok, out, err) = run(&mut logout, None, &creds);
    assert!(ok && out.contains("unset it to disconnect"), "{out} {err}");
    assert!(!out.contains(KEY) && !err.contains(KEY));
    assert_eq!(std::fs::read(&auth).unwrap(), auth_bytes.as_bytes());

    let mut disconnected = Command::new(wisp());
    disconnected
        .args(["default", "minimax-coding-plan", "MiniMax-M3.1-Flash"])
        .current_dir(&dir)
        .env_remove(AUTH_ENV)
        .env_remove("WISP_PROVIDER_MINIMAX_CODING_PLAN_API_KEY")
        .env_remove("WISP_PROVIDER_MINIMAX_CODING_PLAN_ACCESS_TOKEN");
    let (ok, _, err) = run(&mut disconnected, None, &creds);
    assert!(!ok && err.contains("not logged in"), "{err}");
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn subq_and_pi_bridges_resolve_without_copying_secrets() {
    let _guard = serial();
    let dir = scratch();
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let creds = dir.join("credentials.env");
    std::fs::write(&creds, "").expect("empty creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }

    let subq_key_path = dir.join("subq-key");
    let subq_secret = "fixture-subq-bridge-only\n";
    std::fs::write(&subq_key_path, subq_secret).expect("subq key");

    let pi_auth_path = dir.join("pi-auth.json");
    let or_secret = "fixture-or-pi-bridge";
    let kilo_secret = "fixture-kilo-oauth-bridge";
    std::fs::write(
        &pi_auth_path,
        format!(
            r#"{{
                "openrouter":{{"type":"api_key","key":"{or_secret}"}},
                "vercel-ai-gateway":{{"type":"api_key","key":"vck-pi-bridge"}},
                "kilocode":{{"type":"oauth","access":"{kilo_secret}","expires":4102444800000}}
            }}"#
        ),
    )
    .expect("pi auth");

    let pi_models_path = dir.join("pi-models.json");
    std::fs::write(
        &pi_models_path,
        r#"{"providers":{
            "subq":{
                "baseUrl":"https://api.subq.ai/v1",
                "api":"openai-completions",
                "models":[{"id":"subq-savant-latest","name":"SubQ Savant Latest","reasoning":true,"contextWindow":128000}]
            },
            "openrouter":{
                "models":[{"id":"meta/muse-ember-1.1:free","api":"openai-completions"}]
            }
        }}"#,
    )
    .expect("pi models");

    for (prov, model) in [
        ("subq", "subq-savant-latest"),
        ("openrouter", "meta/muse-ember-1.1:free"),
        ("vercel-ai-gateway", "alibaba/qwen-3-14b"),
        ("kilocode", "kilo-auto/free"),
    ] {
        let mut cmd = Command::new(wisp());
        cmd.args(["default", prov, model])
            .current_dir(&dir)
            .env("WISP_SUBQ_KEY_FILE", &subq_key_path)
            .env("WISP_PI_AUTH_FILE", &pi_auth_path)
            .env("WISP_PI_MODELS_FILE", &pi_models_path);
        let (ok, out, err) = run(&mut cmd, None, &creds);
        assert!(ok, "default {prov}/{model} failed: out={out} err={err}");
        assert!(!out.contains("sk-subq-bridge") && !err.contains("sk-subq-bridge"));
        assert!(!out.contains(or_secret) && !err.contains(or_secret));
        assert!(!out.contains(kilo_secret) && !err.contains(kilo_secret));
    }

    let stored = std::fs::read_to_string(&creds).expect("creds untouched");
    assert!(!stored.contains("sk-subq-bridge"));
    assert!(!stored.contains(or_secret));
    assert!(!stored.contains(kilo_secret));
    std::fs::remove_dir_all(&dir).ok();
}
