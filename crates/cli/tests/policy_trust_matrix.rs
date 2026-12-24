//! Process-level project-trust and worker-policy matrix: the decisions
//! an operator makes in one run govern the next, at the binary
//! boundary where a unit test on the session cannot see them.
//!
//! Trust decisions persist per project path and gate foreign docs
//! across refreshes and reopens; policy rules persist per session root
//! and gate tool dispatch without a prompt; approvals journal as
//! facts a replay can read back.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

struct Scratch {
    dir: PathBuf,
}

impl Scratch {
    fn new(tag: &str) -> Self {
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let attempt = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wisp-policy-trust-{tag}-{}-{attempt}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch");
        Scratch { dir }
    }
    fn path(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

/// One piped chat run against a session root: the lines, then the
/// combined output.
fn chat(root: &Path, cwd: &Path, home: &Path, lines: &str) -> (Option<i32>, String, String) {
    let creds = home.join("credentials.env");
    let trust = home.join("trust.json");
    let mut child = Command::new(wisp())
        .args(["chat", root.to_str().expect("root")])
        .current_dir(cwd)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("WISP_CREDENTIALS_FILE", &creds)
        .env("WISP_TRUST_FILE", &trust)
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp chat runs");
    child
        .stdin
        .take()
        .expect("stdin")
        .write_all(lines.as_bytes())
        .expect("lines write");
    let output = child.wait_with_output().expect("wisp waits");
    (
        output.status.code(),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    )
}

#[test]
fn trust_decisions_persist_and_gate_foreign_docs_across_reopens() {
    let scratch = Scratch::new("trust");
    let dir = scratch.path();
    let project = dir.join("project");
    std::fs::create_dir_all(&project).expect("project");
    std::fs::write(project.join("AGENTS.md"), "use tabs always\n").expect("foreign doc");
    std::fs::write(project.join("CLAUDE.md"), "claude rules\n").expect("foreign doc");
    std::fs::write(project.join("WISP.md"), "first party\n").expect("first-party doc");
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let (code, out, err) = chat(&root, &project, &home, "/trust always\n/trust\n/quit\n");
    assert_eq!(code, Some(0), "{out} {err}");
    assert!(out.contains("trusted (always)"), "{out}");
    let (_, out, _) = chat(&root, &project, &home, "/docs\n/quit\n");
    assert!(
        out.contains("AGENTS.md"),
        "always keeps foreign docs: {out}"
    );
    assert!(out.contains("CLAUDE.md"), "{out}");
    assert!(out.contains("WISP.md"), "{out}");
    let (_, out, _) = chat(&root, &project, &home, "/trust never\n/quit\n");
    std::fs::write(project.join("AGENTS.md"), "edited after distrust\n").expect("edit");
    let (_, out, _) = chat(&root, &project, &home, "/docs\n/quit\n");
    assert!(
        !out.contains("AGENTS.md"),
        "never keeps foreign docs out: {out}"
    );
    assert!(!out.contains("CLAUDE.md"), "{out}");
    assert!(
        out.contains("WISP.md"),
        "first-party docs keep reloading: {out}"
    );
    let (_, out, _) = chat(&root, &project, &home, "/trust\n/quit\n");
    assert!(out.contains("untrusted (never)"), "{out}");
    let (_, out, _) = chat(&root, &project, &home, "/trust forget\n/quit\n");
    let (_, out, _) = chat(&root, &project, &home, "/docs\n/quit\n");
    assert!(
        out.contains("AGENTS.md"),
        "forget restores the undecided load: {out}"
    );
}

#[test]
fn policy_rules_persist_per_session_root_and_gate_dispatch_without_a_prompt() {
    let scratch = Scratch::new("policy");
    let dir = scratch.path();
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let ran = dir.join("ran-ask");
    let (code, out, err) = chat(&root, dir, &home, "/policy ask\n!touch ran-ask\nn\n/quit\n");
    assert!(code.is_some(), "{out} {err}");
    assert!(!ran.exists(), "a refused approval does not run the tool");
    assert!(
        out.contains("allow once") || err.contains("allow once"),
        "{out} {err}"
    );
    let ran = dir.join("ran-ask-yes");
    let (_, out, err) = chat(&root, dir, &home, "!touch ran-ask-yes\ny\n/quit\n");
    assert!(ran.exists(), "an approved call runs: {out} {err}");
    let denied = dir.join("ran-denied");
    let (_, out, err) = chat(
        &root,
        dir,
        &home,
        "/policy deny\n!touch ran-denied\n/quit\n",
    );
    assert!(!denied.exists(), "deny never runs the tool: {out} {err}");
    assert!(!out.contains("[exit 0]"), "{out}");
    let explicit = dir.join("ran-explicit");
    let (_, out, err) = chat(
        &root,
        dir,
        &home,
        "/policy allow\n!touch ran-explicit\n/quit\n",
    );
    assert!(explicit.exists(), "allow runs unattended: {out} {err}");
    assert!(
        !out.contains("allow once"),
        "no approval prompt under allow: {out}"
    );
    let again = dir.join("ran-again");
    let (_, out, err) = chat(&root, dir, &home, "!touch ran-again\n/quit\n");
    assert!(
        again.exists(),
        "the stored rule survives reopen: {out} {err}"
    );
    assert!(!out.contains("allow once"), "{out}");
}

#[test]
fn a_saved_ask_policy_fails_a_headless_queue_item_that_needs_an_answer() {
    use std::io::{BufRead, Read, Write};
    use std::net::TcpListener;
    let scratch = Scratch::new("queue-ask");
    let dir = scratch.path();
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let (code, out, err) = chat(&root, dir, &home, "/policy ask\n/quit\n");
    assert_eq!(code, Some(0), "{out} {err}");
    assert!(out.contains("Ask"), "{out}");
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("loopback provider");
    listener.set_nonblocking(true).expect("nonblocking");
    let endpoint = format!("http://{}/v1", listener.local_addr().expect("addr"));
    std::thread::spawn(move || {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        loop {
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    if std::time::Instant::now() > deadline {
                        return;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(10));
                    continue;
                }
                Err(_) => return,
            };
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(10)));
            let mut reader = std::io::BufReader::new(&mut stream);
            let mut request_line = String::new();
            if reader.read_line(&mut request_line).unwrap_or(0) == 0 {
                return;
            }
            let mut line = String::new();
            let mut length = 0;
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 || line == "\r\n" {
                    break;
                }
                if let Some((key, value)) = line.split_once(':') {
                    if key.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap_or(0);
                    }
                }
            }
            let mut body = Vec::new();
            if length > 0 {
                body.resize(length.min(1 << 20), 0);
                let _ = reader.read_exact(&mut body);
            }
            let payload = if request_line.starts_with("GET") {
                r#"{"data":[{"id":"mock-model"}]}"#.to_string()
            } else {
                concat!(
                    "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"ask-call\",",
                    "\"function\":{\"name\":\"bash/run\",\"arguments\":\"{\\\"command\\\":\\\"touch approval-needed\\\"}\"}}]}}]}\n\n",
                    "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"tool_calls\"}]}\n\n",
                    "data: [DONE]\n\n"
                )
                .to_string()
            };
            let kind = if request_line.starts_with("GET") {
                "application/json"
            } else {
                "text/event-stream"
            };
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(payload.as_bytes());
            let _ = stream.flush();
        }
    });
    std::fs::write(
        dir.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    for seed in [
        vec!["models", "mock"],
        vec!["default", "mock", "mock-model"],
    ] {
        let seeded = Command::new(wisp())
            .args(&seed)
            .current_dir(dir)
            .env_clear()
            .env("PATH", std::env::var("PATH").unwrap_or_default())
            .env("HOME", &home)
            .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
            .env("WISP_TRUST_FILE", home.join("trust.json"))
            .env("WISP_CONFIG_FILE", home.join("missing-config"))
            .env(
                "WISP_PROJECT_CONFIG_FILE",
                home.join("missing-project-config"),
            )
            .env("WISP_PROVIDER_MOCK_API_KEY", "queue-ask-key")
            .env("WISP_PROVIDER_MOCK_BASE_URL", &endpoint)
            .stdin(std::io::Stdio::null())
            .stdout(std::io::Stdio::piped())
            .stderr(std::io::Stdio::piped())
            .output()
            .expect("seed runs");
        assert!(
            seeded.status.success(),
            "{seed:?}: {} {}",
            String::from_utf8_lossy(&seeded.stdout),
            String::from_utf8_lossy(&seeded.stderr)
        );
    }
    let file = dir.join("work.queue");
    std::fs::write(&file, "one\ttouch via the model\n").expect("queue file");
    let mut child = Command::new(wisp())
        .arg("queue")
        .arg("run")
        .arg(&file)
        .arg("--session-root")
        .arg(&root)
        .current_dir(dir)
        .env_clear()
        .env("PATH", std::env::var("PATH").unwrap_or_default())
        .env("HOME", &home)
        .env("WISP_CREDENTIALS_FILE", home.join("credentials.env"))
        .env("WISP_TRUST_FILE", home.join("trust.json"))
        .env("WISP_CONFIG_FILE", home.join("missing-config"))
        .env(
            "WISP_PROJECT_CONFIG_FILE",
            home.join("missing-project-config"),
        )
        .env("WISP_PROVIDER_MOCK_API_KEY", "queue-ask-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", &endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .output()
        .expect("queue run runs");
    let stdout = String::from_utf8_lossy(&child.stdout);
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(
        stdout.contains("approval required") || stderr.contains("approval required"),
        "{stdout} {stderr}"
    );
    assert!(
        !dir.join("approval-needed").exists(),
        "a headless queue cannot answer an approval prompt: {stdout} {stderr}"
    );
}

#[test]
fn an_approved_call_journals_its_approval_fact_for_replay() {
    use corelib::SessionId;
    use frontend::headless::HeadlessRunner;

    let scratch = Scratch::new("journal-fact");
    let dir = scratch.path();
    let root = dir.join("sess");
    let home = dir.join("home");
    std::fs::create_dir_all(&home).expect("home");
    let probe = dir.join("fact-probe");
    let (_, out, err) = chat(
        &root,
        dir,
        &home,
        "/policy ask\n!touch fact-probe\ny\n/quit\n",
    );
    assert!(probe.exists(), "the approved call ran: {out} {err}");
    let runner = HeadlessRunner::open(
        &root.join("segments"),
        SessionId::new("chat").expect("the default session id is valid"),
        "wisp-fact-test",
    )
    .expect("the session opens read-only");
    let replay = runner.replay(None).expect("the session replays");
    assert!(
        replay
            .events
            .iter()
            .any(|event| String::from_utf8_lossy(&event.payload).contains("AllowedByAsk")),
        "the approval fact reached the journal: {:?}",
        replay
            .events
            .iter()
            .map(|event| String::from_utf8_lossy(&event.payload).to_string())
            .collect::<Vec<_>>()
    );
}
