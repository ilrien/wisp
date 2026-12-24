//! `wisp recall`: one question, one request, the whole session.
//!
//! The contract this file holds down is the one the command exists
//! for — not "an answer came back", but *how* the answer was asked
//! for: every frame of the journal, in one request, with nothing
//! summarised, retrieved or chunked out of it. A mock provider is the
//! only honest witness to that: it counts requests and reads the body,
//! so a future change that starts paging the transcript fails here
//! instead of quietly answering from a window.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("wisp-recall-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("scratch");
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

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn isolated_cmd(dir: &Path, creds: &Path) -> Command {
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
        .env("WISP_NO_OPEN", "1");
    cmd
}

fn write_creds(path: &Path, base_url: &str) {
    std::fs::write(
        path,
        format!(
            "WISP_PROVIDER_OPENAI_API_KEY=sk-recall\nWISP_PROVIDER_OPENAI_BASE_URL={base_url}/v1\n"
        ),
    )
    .expect("creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
}

/// Reads one HTTP request, answering it with a single SSE chat reply.
///
/// The body is returned so the test can read exactly what the model
/// was shown; `requests` counts the calls, which is the claim.
fn serve_once(listener: &TcpListener, reply: &str) -> (Vec<String>, u32) {
    let mut bodies: Vec<String> = Vec::new();
    let mut requests = 0;
    listener.set_nonblocking(true).expect("nonblocking");
    let deadline = Instant::now() + Duration::from_secs(30);
    while Instant::now() < deadline {
        match listener.accept() {
            Ok((stream, _)) => {
                let mut body = String::new();
                read_request(&stream, &mut body);
                bodies.push(body);
                requests += 1;
                respond(stream, reply);
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => break,
        }
    }
    (bodies, requests)
}

fn read_request(stream: &TcpStream, body: &mut String) {
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .expect("read timeout");
    let mut reader = BufReader::new(stream);
    let mut content_len = 0usize;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            break;
        }
        if let Some(rest) = line.to_ascii_lowercase().strip_prefix("content-length:") {
            content_len = rest.trim().parse().unwrap_or(0);
        }
        if line == "\r\n" || line == "\n" {
            break;
        }
    }
    let mut buf = vec![0u8; content_len];
    if content_len > 0 {
        let _ = reader.read_exact(&mut buf);
    }
    body.push_str(&String::from_utf8_lossy(&buf));
}

fn respond(mut stream: TcpStream, reply: &str) {
    let frame = |delta: &str, finish: bool| {
        format!(
            "data: {{\"choices\":[{{\"delta\":{{\"content\":\"{delta}\"}},\"finish_reason\":{}}}]}}\n\n",
            if finish { "\"stop\"" } else { "null" }
        )
    };
    let sse = format!("{}{}data: [DONE]\n\n", frame(reply, false), frame("", true));
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
        sse.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(sse.as_bytes());
    let _ = stream.flush();
}

/// The sibling discovery the command uses, mirrored here so the test can
/// assert it without a second process.
fn team_children(root: &Path) -> Vec<PathBuf> {
    let Some(parent) = root.parent() else {
        return Vec::new();
    };
    let Some(name) = root.file_name().and_then(|n| n.to_str()) else {
        return Vec::new();
    };
    let prefix = format!("{name}-board-");
    let mut found: Vec<PathBuf> = std::fs::read_dir(parent)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            e.file_name()
                .to_str()
                .is_some_and(|d| d.starts_with(&prefix))
        })
        .map(|e| e.path())
        .collect();
    found.sort();
    found
}

fn seed(root: &Path, creds: &Path, prompt: &str) {
    let out = isolated_cmd(root.parent().expect("parent"), creds)
        .args(["exec", "--demo", "--session-root"])
        .arg(root)
        .arg("--")
        .arg(prompt)
        .output()
        .expect("seed journal");
    assert!(
        out.status.success(),
        "seed failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn the_whole_journal_goes_in_one_request() {
    let scratch = Scratch::new("one");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    write_creds(&creds, &format!("http://127.0.0.1:{port}"));
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "plant the first marker");
    seed(&root, &creds, "plant the second marker");

    let server = std::thread::spawn(move || serve_once(&listener, "both markers were planted"));
    // The seed writes `last-model`, so the recall asks with the model the
    // session used; the mock accepts any id.
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--provider", "openai", "--model", "gpt-4o-mini"])
        .arg("--")
        .arg("which markers were planted?")
        .output()
        .expect("run recall");
    let (bodies, requests) = server.join().expect("server");
    let body = bodies.last().cloned().unwrap_or_default();

    assert!(
        out.status.success(),
        "recall failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // The claim: exactly one request, carrying both prompts.
    assert_eq!(requests, 1, "recall must make exactly one request");
    assert!(
        body.contains("plant the first marker"),
        "first prompt missing from the request: {body}"
    );
    assert!(
        body.contains("plant the second marker"),
        "second prompt missing from the request: {body}"
    );
    let answer = String::from_utf8_lossy(&out.stdout);
    assert!(
        answer.contains("both markers were planted"),
        "answer not printed: {answer}"
    );
    let receipt = String::from_utf8_lossy(&out.stderr);
    assert!(receipt.contains("1 request"), "receipt: {receipt}");
    assert!(receipt.contains("no chunking"), "receipt: {receipt}");
}

#[test]
fn the_subq_provider_path_carries_the_whole_transcript() {
    // The entry names SubQ Savant, so the provider name the contest uses
    // has to work through the same path: `subq` is not a key-optional
    // local provider, so this test stores a dummy key against a loopback
    // endpoint. What it proves is the wire path and the model id, not the
    // vendor's availability.
    let scratch = Scratch::new("subq");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    std::fs::write(
        &creds,
        format!(
            "WISP_PROVIDER_SUBQ_API_KEY=sk-mock\nWISP_PROVIDER_SUBQ_BASE_URL=http://127.0.0.1:{port}/v1\n"
        ),
    )
    .expect("creds");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&creds, std::fs::Permissions::from_mode(0o600)).expect("0600");
    }
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "the savant path marker");

    let server = std::thread::spawn(move || serve_once(&listener, "savant read it all"));
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--provider", "subq", "--model", "subq-savant-latest"])
        .arg("--")
        .arg("what marker is in the journal?")
        .output()
        .expect("run recall");
    let (bodies, requests) = server.join().expect("server");
    let body = bodies.last().cloned().unwrap_or_default();

    assert!(
        out.status.success(),
        "subq recall failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(requests, 1, "the savant path is still exactly one request");
    assert!(body.contains("the savant path marker"), "{body}");
    assert!(
        body.contains("subq-savant-latest"),
        "the model id must reach the wire: {body}"
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("subq/subq-savant-latest"));
}

#[test]
fn a_transcript_over_budget_is_refused_not_trimmed() {
    let scratch = Scratch::new("budget");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    write_creds(&creds, "http://127.0.0.1:9");
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "a marker that will not fit");

    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--budget-kb", "0"])
        .arg("--dry-run")
        .arg("--")
        .arg("anything")
        .output()
        .expect("run recall");
    assert_eq!(out.status.code(), Some(3), "refusal exit code");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("refused"), "{err}");
    assert!(err.contains("reads everything or sends nothing"), "{err}");
    assert!(out.stdout.is_empty(), "a refusal prints no answer");
}

#[test]
fn a_dry_run_measures_without_calling_anything() {
    let scratch = Scratch::new("dry");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    write_creds(&creds, "http://127.0.0.1:9");
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "measure me");

    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args([
            "--dry-run",
            "--provider",
            "openai",
            "--model",
            "gpt-4o-mini",
        ])
        .arg("--")
        .arg("what was measured?")
        .output()
        .expect("run recall");
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("would send"), "{text}");
    assert!(text.contains("in one request"), "{text}");
}

#[test]
fn the_baseline_shows_what_compression_dropped() {
    let scratch = Scratch::new("baseline");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    write_creds(&creds, &format!("http://127.0.0.1:{port}"));
    let root = proj.join(".wisp-chat");
    seed(
        &root,
        &creds,
        "day one the retries were blamed on the cache",
    );
    seed(
        &root,
        &creds,
        "day two the migrations ran in the wrong order",
    );

    let server = std::thread::spawn(move || serve_once(&listener, "an answer"));
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--provider", "openai", "--model", "gpt-4o-mini"])
        .args(["--baseline", "summary"])
        .arg("--")
        .arg("what did the two days share?")
        .output()
        .expect("run recall");
    let (bodies, requests) = server.join().expect("server");

    assert!(
        out.status.success(),
        "baseline run failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    // Three legs, and each one is what it says it is: compress, answer
    // from the compression, answer from the journal.
    assert_eq!(requests, 3, "the comparison is three requests");
    assert!(
        bodies[0].contains("day one the retries were blamed on the cache"),
        "the compression reads the whole journal"
    );
    assert!(
        bodies[1].contains("Session summary (compressed)"),
        "the baseline answers from the summary, not the journal: {}",
        bodies[1]
    );
    assert!(
        !bodies[1].contains("day two the migrations"),
        "the baseline must not be handed the journal it is supposed to have lost"
    );
    assert!(
        bodies[2].contains("day two the migrations"),
        "the recall leg reads the whole journal again"
    );
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(
        text.contains("baseline · answer from the compressed session"),
        "{text}"
    );
    assert!(
        text.contains("recall · answer from the whole session"),
        "{text}"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("baseline kept"), "{err}");
    assert!(err.contains("comparison · 3 requests"), "{err}");
}

#[test]
fn a_baseline_with_no_value_is_refused() {
    let scratch = Scratch::new("baseline-bad");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    write_creds(&creds, "http://127.0.0.1:9");
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "anything");
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--baseline", "rag"])
        .arg("--")
        .arg("q")
        .output()
        .expect("run recall");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--baseline takes one value: summary"));
}

#[test]
fn the_context_policy_is_chosen_per_question() {
    // Two runs, one journal, one question: the harness answers from the
    // whole journal by default and from a compression when asked — and it
    // says which it did. Nothing is chosen silently.
    let scratch = Scratch::new("memory");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    write_creds(&creds, &format!("http://127.0.0.1:{port}"));
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "the guard was added on day three");

    let server = std::thread::spawn(move || serve_once(&listener, "an answer"));
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--provider", "openai", "--model", "gpt-4o-mini"])
        .args(["--context", "summary"])
        .arg("--")
        .arg("when was the guard added?")
        .output()
        .expect("run recall");
    let (bodies, requests) = server.join().expect("server");

    assert!(
        out.status.success(),
        "summary memory failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        requests, 2,
        "summary memory is two requests: compress, answer"
    );
    assert!(
        bodies[0].contains("the guard was added on day three"),
        "the compression reads the journal"
    );
    assert!(
        bodies[1].contains("Session summary (compressed)"),
        "the answer comes from the compression, not the journal"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("context: summary"), "{err}");
    assert!(err.contains("2 requests"), "{err}");
    assert!(
        !err.contains("no chunking"),
        "a compressed answer must not carry the whole-session receipt: {err}"
    );
}

#[test]
fn a_context_policy_that_is_not_a_policy_is_refused() {
    let scratch = Scratch::new("memory-bad");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    write_creds(&creds, "http://127.0.0.1:9");
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "anything");
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .args(["--context", "rag"])
        .arg("--")
        .arg("q")
        .output()
        .expect("run recall");
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("--context takes whole or summary"));
}

#[test]
fn a_coordinator_reads_its_whole_team_in_one_request() {
    // The agent-workflow shape: the parent journal and every worker
    // journal the board started beside it, in one request. A worker's
    // summary is a model's account of the worker; this is the worker.
    let scratch = Scratch::new("team");
    let dir = scratch.path();
    let proj = dir.join("proj");
    std::fs::create_dir_all(&proj).expect("proj");
    let creds = dir.join("credentials.env");
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
    let port = listener.local_addr().expect("addr").port();
    write_creds(&creds, &format!("http://127.0.0.1:{port}"));
    let root = proj.join(".wisp-chat");
    seed(&root, &creds, "coordinator dispatched two workers");
    seed(
        &proj.join(".wisp-chat-board-1"),
        &creds,
        "worker one found the missing index",
    );
    seed(
        &proj.join(".wisp-chat-board-2"),
        &creds,
        "worker two saw it only under load",
    );

    assert_eq!(crate::team_children(&proj.join(".wisp-chat")).len(), 2);

    let server = std::thread::spawn(move || serve_once(&listener, "an answer"));
    let out = isolated_cmd(&proj, &creds)
        .args(["recall", "--session-root"])
        .arg(&root)
        .arg("--children")
        .args(["--provider", "openai", "--model", "gpt-4o-mini"])
        .arg("--")
        .arg("what did the team find?")
        .output()
        .expect("run recall");
    let (bodies, requests) = server.join().expect("server");

    assert!(
        out.status.success(),
        "team recall failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(requests, 1, "the team is still one request");
    let body = &bodies[0];
    for marker in [
        "coordinator dispatched two workers",
        "worker one found the missing index",
        "worker two saw it only under load",
    ] {
        assert!(body.contains(marker), "missing {marker} from {body}");
    }
    // Two journals both have a `#2`, so the section header is the
    // citation namespace.
    assert!(
        body.contains("=== session .wisp-chat-board-1 ==="),
        "{body}"
    );
    let receipt = String::from_utf8_lossy(&out.stderr);
    assert!(receipt.contains("3 sessions"), "{receipt}");
    assert!(receipt.contains("1 request"), "{receipt}");
}
