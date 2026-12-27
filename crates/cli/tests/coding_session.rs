//! Production-path coverage for the coding loadout.
//!
//! This test deliberately launches the real `wisp` executable. Keeping the
//! executable boundary here means the test exercises `ChatSession::open`,
//! production loadout activation, the provider adapter, the subprocess
//! supervisor, and the journal rather than a test-only session clone.

use corelib::SessionId;
use frontend::headless::HeadlessRunner;
use looplib::SessionPhase;
use std::fs;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

fn wisp_bin() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
const PROCESS_TIMEOUT: Duration = Duration::from_secs(30);
const SERVER_DEADLINE: Duration = Duration::from_secs(45);

fn session_phases(root: &Path) -> Vec<SessionPhase> {
    let runner = HeadlessRunner::open(
        &root.join("segments"),
        SessionId::new("chat").expect("the production session id is valid"),
        "wisp-phase-test",
    )
    .expect("the production session opens read-only");
    runner
        .replay(None)
        .expect("the production session replays")
        .events
        .iter()
        .filter_map(|event| SessionPhase::parse_payload(&event.payload))
        .collect()
}

#[test]
#[cfg(unix)]
fn final_json_distinguishes_partial_and_interrupted_provider_runs() {
    use provider::{parse_json, JVal};

    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-exec-outcomes");
    let root = temp.path();
    let journal = root.join("session");
    fs::write(
        root.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let args = [
        "exec",
        "--format",
        "final-json",
        "--session-root",
        journal.to_str().unwrap(),
        "--",
        "test provider outcomes",
    ];
    let (endpoint, requests, server) = start_fixture_server(vec![
        text_response("partial answer").replace("\"stop\"", "\"length\""),
        text_response("later complete answer"),
    ]);
    let command = |endpoint: &str| {
        let mut command = Command::new(wisp_bin());
        command
            .current_dir(root)
            .args(args)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", root)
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
            .env("WISP_CONFIG_FILE", root.join("config"))
            .env("WISP_CREDENTIALS_FILE", root.join("credentials"))
            .env("WISP_TRUST_FILE", root.join("trust"))
            .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
            .env("WISP_PROVIDER_MOCK_BASE_URL", endpoint)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    };
    let partial = command(&endpoint).output().unwrap();
    assert_eq!(partial.status.code(), Some(1), "{partial:?}");
    let partial = parse_json(&partial.stdout).unwrap();
    let field = |key| partial.get(key).and_then(JVal::as_str);
    assert_eq!(field("outcome"), Some("partial"));
    assert_eq!(field("reply"), Some("partial answer"));
    assert_eq!(field("provider"), Some("mock"));
    assert_eq!(field("model"), Some("mock-model"));
    assert_eq!(field("run_id"), Some("chat:1"));
    let partial_usage = partial.get("usage").expect("partial usage object");
    assert_eq!(
        partial_usage.get("complete"),
        Some(&JVal::Bool(true)),
        "provider reported usage for the partial turn: {partial_usage:?}"
    );
    assert_eq!(partial_usage.get("rounds"), Some(&JVal::Int(1)));
    assert_eq!(partial_usage.get("reported_rounds"), Some(&JVal::Int(1)));
    assert_eq!(partial_usage.get("incomplete_rounds"), Some(&JVal::Int(0)));
    assert_eq!(partial_usage.get("total_tokens"), Some(&JVal::Int(7)));
    assert_eq!(partial_usage.get("unpriced_rounds"), Some(&JVal::Int(1)));
    assert_eq!(partial_usage.get("cost_usd_micro"), Some(&JVal::Null));

    let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
    listener.set_nonblocking(true).unwrap();
    let mut child = command(&format!("http://{}", listener.local_addr().unwrap()))
        .spawn()
        .unwrap();
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(5));
            }
            Err(error) => {
                let _ = child.kill();
                let output = child.wait_with_output().unwrap();
                panic!("interrupted request did not connect: {error}: {output:?}");
            }
        }
    };
    stream.set_read_timeout(Some(REQUEST_TIMEOUT)).unwrap();
    read_http_request(&stream).unwrap();
    stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 4096\r\n\r\ndata: {\"choices\":[{\"delta\":{\"content\":\"interrupted suffix\"}}]}\n\n").unwrap();
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&child),
        rustix::process::Signal::INT,
    )
    .unwrap();
    let deadline = Instant::now() + REQUEST_TIMEOUT;
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap();
            panic!("interrupted exec failed to exit: {output:?}");
        }
        thread::sleep(Duration::from_millis(5));
    }
    let cancelled = child.wait_with_output().unwrap();
    assert_eq!(cancelled.status.code(), Some(1), "{cancelled:?}");
    let cancelled = parse_json(&cancelled.stdout).unwrap();
    assert_eq!(
        cancelled.get("outcome").and_then(JVal::as_str),
        Some("cancelled")
    );
    assert_eq!(cancelled.get("reply"), Some(&JVal::Null));
    assert_eq!(cancelled.get("event_start"), partial.get("event_end"));
    assert_ne!(cancelled.get("run_id"), partial.get("run_id"));
    let cancelled_usage = cancelled.get("usage").expect("cancelled usage object");
    assert_eq!(
        cancelled_usage.get("complete"),
        Some(&JVal::Bool(false)),
        "an interrupted stream reported no usage: {cancelled_usage:?}"
    );
    assert_eq!(cancelled_usage.get("rounds"), Some(&JVal::Int(1)));
    assert_eq!(cancelled_usage.get("reported_rounds"), Some(&JVal::Int(0)));
    assert_eq!(
        cancelled_usage.get("incomplete_rounds"),
        Some(&JVal::Int(1))
    );
    assert_eq!(cancelled_usage.get("total_tokens"), Some(&JVal::Int(0)));
    assert_eq!(cancelled_usage.get("cost_usd_micro"), Some(&JVal::Null));

    let resumed = command(&endpoint).output().unwrap();
    assert_success("resume after SIGINT", &resumed);
    let resumed = parse_json(&resumed.stdout).unwrap();
    assert_eq!(
        resumed.get("outcome").and_then(JVal::as_str),
        Some("completed")
    );
    assert_eq!(resumed.get("event_start"), cancelled.get("event_end"));
    let resumed_usage = resumed.get("usage").expect("resumed usage object");
    assert_eq!(resumed_usage.get("complete"), Some(&JVal::Bool(true)));
    assert_eq!(resumed_usage.get("rounds"), Some(&JVal::Int(1)));
    assert_eq!(resumed_usage.get("total_tokens"), Some(&JVal::Int(7)));
    server.join().unwrap().unwrap();

    let usage = Command::new(wisp_bin())
        .arg("usage")
        .arg(&journal)
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("WISP_CONFIG_FILE", root.join("config"))
        .env("WISP_CREDENTIALS_FILE", root.join("credentials"))
        .output()
        .unwrap();
    assert!(
        usage.status.success(),
        "usage after mixed runs: {:?}",
        String::from_utf8_lossy(&usage.stderr)
    );
    let usage_text = String::from_utf8_lossy(&usage.stdout);
    assert!(usage_text.contains("billed turns: 2"), "{usage_text}");
    assert!(usage_text.contains("prompt tokens: 10"), "{usage_text}");
    assert!(usage_text.contains("completion tokens: 4"), "{usage_text}");
    assert!(usage_text.contains("total tokens: 14"), "{usage_text}");
    assert!(
        usage_text.contains("incomplete usage turns: 1"),
        "the interrupted round is reported incomplete, not zero-billed: {usage_text}"
    );
    let resumed_request = requests.try_iter().last().unwrap();
    assert!(resumed_request.contains("partial answer"));
    assert!(!resumed_request.contains("interrupted suffix"));
    assert_eq!(
        session_phases(&journal),
        [
            SessionPhase::Running,
            SessionPhase::Failed,
            SessionPhase::Running,
            SessionPhase::Failed,
            SessionPhase::Running,
            SessionPhase::Done
        ]
    );
}

#[cfg(unix)]
fn loopback_final_json_command(
    root: &Path,
    journal: &Path,
    endpoint: &str,
    extra: &[&str],
    prompt: &str,
) -> Command {
    let mut command = Command::new(wisp_bin());
    command
        .current_dir(root)
        .arg("exec")
        .arg("--format")
        .arg("final-json")
        .args(extra)
        .arg("--session-root")
        .arg(journal)
        .arg("--")
        .arg(prompt)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
        .env("HOME", root)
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
        .env("WISP_CONFIG_FILE", root.join("config"))
        .env("WISP_CREDENTIALS_FILE", root.join("credentials"))
        .env("WISP_TRUST_FILE", root.join("trust"))
        .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[test]
#[cfg(unix)]
fn final_json_schema_validates_json_reply_and_reports_per_run_usage() {
    use provider::{parse_json, JVal};

    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-exec-schema");
    let root = temp.path();
    let journal = root.join("session");
    fs::write(
        root.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let schema = root.join("reply.schema.json");
    fs::write(
        &schema,
        r#"{"type":"object","required":["answer"],"properties":{"answer":{"type":"string","minLength":2}},"additionalProperties":false}"#,
    )
    .unwrap();
    let (endpoint, _requests, server) = start_fixture_server(vec![
        text_response(r#"{"answer":"ok"}"#),
        text_response(r#"{"answer":1}"#),
    ]);
    let command = |endpoint: &str| {
        loopback_final_json_command(
            root,
            &journal,
            endpoint,
            &["--output-schema", schema.to_str().unwrap()],
            "answer as schema-constrained JSON",
        )
    };
    let valid = command(&endpoint).output().unwrap();
    assert_eq!(
        valid.status.code(),
        Some(0),
        "valid reply passes: {valid:?}"
    );
    let valid = parse_json(&valid.stdout).expect("one final result");
    assert_eq!(
        valid.get("outcome").and_then(JVal::as_str),
        Some("completed")
    );
    assert_eq!(
        valid.get("reply").and_then(JVal::as_str),
        Some(r#"{"answer":"ok"}"#),
        "the raw reply is preserved"
    );
    let result = valid.get("result").expect("validated structured result");
    assert_eq!(result.get("answer").and_then(JVal::as_str), Some("ok"));
    let usage = valid.get("usage").expect("usage object");
    assert_eq!(usage.get("complete"), Some(&JVal::Bool(true)));
    assert_eq!(usage.get("rounds"), Some(&JVal::Int(1)));
    assert_eq!(usage.get("reported_rounds"), Some(&JVal::Int(1)));
    assert_eq!(usage.get("incomplete_rounds"), Some(&JVal::Int(0)));
    assert_eq!(usage.get("prompt_tokens"), Some(&JVal::Int(5)));
    assert_eq!(usage.get("completion_tokens"), Some(&JVal::Int(2)));
    assert_eq!(usage.get("total_tokens"), Some(&JVal::Int(7)));
    assert_eq!(usage.get("unpriced_rounds"), Some(&JVal::Int(1)));
    assert_eq!(usage.get("cost_usd_micro"), Some(&JVal::Null));

    let invalid = command(&endpoint).output().unwrap();
    assert_eq!(
        invalid.status.code(),
        Some(1),
        "schema mismatch fails: {invalid:?}"
    );
    let stderr = String::from_utf8_lossy(&invalid.stderr);
    assert!(
        stderr.contains("output schema validation failed"),
        "stderr carries the contract diagnostic: {stderr}"
    );
    let invalid = parse_json(&invalid.stdout).expect("one failure result");
    assert_eq!(
        invalid.get("outcome").and_then(JVal::as_str),
        Some("failed")
    );
    assert_eq!(invalid.get("result"), Some(&JVal::Null));
    assert_eq!(
        invalid.get("reply").and_then(JVal::as_str),
        Some(r#"{"answer":1}"#),
        "the rejected reply remains inspectable"
    );
    assert!(invalid
        .get("error")
        .and_then(JVal::as_str)
        .is_some_and(|error| error.contains("expected string")));
    let second_usage = invalid.get("usage").expect("second run usage");
    assert_eq!(second_usage.get("complete"), Some(&JVal::Bool(true)));
    assert_eq!(
        second_usage.get("rounds"),
        Some(&JVal::Int(1)),
        "usage is scoped to this run's event range"
    );
    assert_eq!(second_usage.get("reported_rounds"), Some(&JVal::Int(1)));
    assert_eq!(second_usage.get("total_tokens"), Some(&JVal::Int(7)));
    server.join().unwrap().unwrap();
}

#[test]
#[cfg(unix)]
fn final_json_partial_output_is_not_schema_validated() {
    use provider::{parse_json, JVal};

    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-exec-schema-partial");
    let root = temp.path();
    let journal = root.join("session");
    fs::write(
        root.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let schema = root.join("reply.schema.json");
    fs::write(&schema, r#"{"type":"object"}"#).unwrap();
    let (endpoint, _requests, server) = start_fixture_server(vec![
        text_response("partial answer").replace("\"stop\"", "\"length\"")
    ]);
    let output = loopback_final_json_command(
        root,
        &journal,
        &endpoint,
        &["--output-schema", schema.to_str().unwrap()],
        "partial output with schema",
    )
    .output()
    .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("provider reached its output limit"),
        "the output-limit diagnostic stays: {stderr}"
    );
    assert!(
        !stderr.contains("output schema validation failed"),
        "partial output is not validated as a complete result: {stderr}"
    );
    let value = parse_json(&output.stdout).expect("one partial final result");
    assert_eq!(value.get("outcome").and_then(JVal::as_str), Some("partial"));
    assert_eq!(
        value.get("reply").and_then(JVal::as_str),
        Some("partial answer"),
        "committed partial reply is delivered"
    );
    assert_eq!(value.get("result"), Some(&JVal::Null));
    assert_eq!(value.get("error"), Some(&JVal::Null));
    let usage = value.get("usage").expect("partial usage object");
    assert_eq!(usage.get("complete"), Some(&JVal::Bool(true)));
    assert_eq!(usage.get("total_tokens"), Some(&JVal::Int(7)));
    server.join().unwrap().unwrap();
}

/// Reads one pid's `starttime` (field 22 of `/proc/<pid>/stat`), the
/// OS counter a recycled pid can never inherit.
fn shell_starttime(raw: i32) -> Option<u64> {
    let stat = std::fs::read_to_string(format!("/proc/{raw}/stat")).ok()?;
    let rest = stat.rsplit(") ").next()?;
    rest.split_whitespace().nth(19)?.parse().ok()
}

/// Whether the plugin's uncooperative shell is gone: ESRCH, or the
/// pid no longer carries the fixture's command line — a recycled pid
/// moves `starttime` on, and a zombie's command line is empty.
#[cfg(unix)]
fn plugin_shell_gone(pid: rustix::process::Pid, raw: i32, started: u64) -> bool {
    match rustix::process::test_kill_process(pid) {
        Err(rustix::io::Errno::SRCH) => true,
        Ok(()) => {
            const MARKER: &[u8] = b"slow-plugin.pid";
            let still_bash = shell_starttime(raw).map_or(false, |now| now == started)
                && std::fs::read(format!("/proc/{raw}/cmdline"))
                    .map(|cmd| cmd.windows(MARKER.len()).any(|window| window == MARKER))
                    .unwrap_or(false);
            !still_bash
        }
        Err(_) => false,
    }
}

#[test]
#[cfg(unix)]
fn sigint_cancels_a_blocking_plugin_tool_kills_its_group_and_releases_the_session() {
    use provider::{parse_json, JVal};

    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-exec-plugin-cancel");
    let root = temp.path();
    let journal = root.join("session");
    fs::write(
        root.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let slow_command = "trap '' INT TERM; echo $$ > slow-plugin.pid; while :; do sleep 1; done";
    let tool_args = format!(r#"{{"command":{}}}"#, json_string(slow_command));
    let (endpoint, _requests, server) = start_fixture_server(vec![
        single_tool_response("call-plugin-slow", "bash/run", &tool_args),
        text_response("recovered after plugin cancellation"),
    ]);
    let mut child =
        loopback_final_json_command(root, &journal, &endpoint, &[], "run a blocking plugin tool")
            .spawn()
            .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let shell_raw = loop {
        if let Ok(pid) = fs::read_to_string(root.join("slow-plugin.pid")) {
            if let Ok(pid) = pid.trim().parse::<i32>() {
                break pid;
            }
        }
        if Instant::now() >= deadline || child.try_wait().unwrap().is_some() {
            let _ = child.kill();
            panic!(
                "plugin tool did not start: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(5));
    };
    let shell_pid = rustix::process::Pid::from_raw(shell_raw).unwrap();
    let started = shell_starttime(shell_raw).expect("plugin shell starttime");
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&child),
        rustix::process::Signal::INT,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = rustix::process::kill_process(shell_pid, rustix::process::Signal::KILL);
            panic!(
                "plugin cancellation timed out: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let cancelled = parse_json(&output.stdout).expect("one cancelled final result");
    assert_eq!(
        cancelled.get("outcome").and_then(JVal::as_str),
        Some("cancelled"),
        "plugin cancellation uses the common cancelled outcome: {cancelled:?}"
    );
    assert_eq!(cancelled.get("reply"), Some(&JVal::Null));
    let deadline = Instant::now() + Duration::from_secs(5);
    while !plugin_shell_gone(shell_pid, shell_raw, started) && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        plugin_shell_gone(shell_pid, shell_raw, started),
        "the uncooperative shell dies with its plugin process group"
    );

    let resumed =
        loopback_final_json_command(root, &journal, &endpoint, &[], "after plugin cancellation")
            .output()
            .unwrap();
    assert_eq!(
        resumed.status.code(),
        Some(0),
        "a later run reacquires the released session: {resumed:?}"
    );
    let resumed = parse_json(&resumed.stdout).expect("one resumed final result");
    assert_eq!(
        resumed.get("outcome").and_then(JVal::as_str),
        Some("completed")
    );
    assert!(resumed
        .get("reply")
        .and_then(JVal::as_str)
        .is_some_and(|reply| reply.contains("recovered after plugin cancellation")));
    server.join().unwrap().unwrap();
}

#[test]
fn coding_loadout_drives_edit_verification_replay_and_resume() {
    if let Some(binary) = testsupport::binaries::acceptance_binary() {
        ensure_loadout_binaries();
        coding_journey(&binary);
        return;
    }
    let installed: Vec<_> = ["WISP_SMOKE_NATIVE_BIN", "WISP_SMOKE_SOURCE_BIN"]
        .into_iter()
        .filter_map(std::env::var_os)
        .collect();
    if installed.is_empty() {
        ensure_loadout_binaries();
        coding_journey(&wisp_bin());
    } else {
        for binary in installed {
            coding_journey(Path::new(&binary));
        }
    }
}

#[test]
fn a_direct_edit_is_recoverable_after_reopen_without_touching_the_index() {
    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-recover-direct-edit");
    let project = temp.path();
    let root = project.join("session");
    let home = project.join("home");
    fs::create_dir(&home).unwrap();
    let file = project.join("note.txt");
    fs::write(&file, "before\n").unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(project)
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert_success("Git fixture", &output);
    };
    git(&["init", "--quiet"]);
    git(&["add", "note.txt"]);
    let index = fs::read(project.join(".git/index")).unwrap();
    let run = |line: &str| {
        let output = Command::new(wisp_bin())
            .current_dir(project)
            .env_clear()
            .env("HOME", &home)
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
            .env("PATH", std::env::var_os("PATH").unwrap())
            .args(["exec", "--session-root", root.to_str().unwrap(), "--", line])
            .output()
            .unwrap();
        assert_success(line, &output);
        String::from_utf8(output.stdout).unwrap()
    };
    run("/edit note.txt :: before :: after");
    assert_eq!(fs::read_to_string(&file).unwrap(), "after\n");
    assert!(run("/recover").contains("call-1  note.txt"));
    assert!(run("/recover preview call-1").contains("+before"));
    fs::write(&file, "after\nkept\n").unwrap();
    run("/recover apply call-1");
    assert_eq!(fs::read_to_string(&file).unwrap(), "before\nkept\n");
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
}

#[test]
fn selective_recovery_chooses_among_recorded_edits_and_keeps_later_work() {
    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-recover-selection");
    let project = temp.path();
    let root = project.join("session");
    let home = project.join("home");
    fs::create_dir(&home).unwrap();
    let note = project.join("note.txt");
    let other = project.join("other.txt");
    fs::write(&note, "one\ntwo\nthree\n").unwrap();
    fs::write(&other, "alpha\nbeta\n").unwrap();
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(project)
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert_success("Git fixture", &output);
    };
    git(&["init", "--quiet"]);
    git(&["add", "note.txt"]);
    let index = fs::read(project.join(".git/index")).unwrap();
    let attempt = |line: &str| {
        Command::new(wisp_bin())
            .current_dir(project)
            .env_clear()
            .env("HOME", &home)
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
            .env("PATH", std::env::var_os("PATH").unwrap())
            .args(["exec", "--session-root", root.to_str().unwrap(), "--", line])
            .output()
            .unwrap()
    };
    let run = |line: &str| {
        let output = attempt(line);
        assert_success(line, &output);
        String::from_utf8(output.stdout).unwrap()
    };
    run("/edit note.txt :: one :: ONE");
    run("/edit note.txt :: two\\nthree :: TWO\\nTHREE");
    run("/edit other.txt :: alpha :: ALPHA");
    assert_eq!(fs::read_to_string(&note).unwrap(), "ONE\nTWO\nTHREE\n");
    assert_eq!(fs::read_to_string(&other).unwrap(), "ALPHA\nbeta\n");

    let listed = run("/recover");
    assert!(listed.contains("call-3  other.txt"), "{listed}");
    assert!(listed.contains("call-2  note.txt"), "{listed}");
    assert!(listed.contains("call-1  note.txt"), "{listed}");
    let position = |needle: &str| listed.find(needle).unwrap();
    assert!(position("call-3  other.txt") < position("call-2  note.txt"));
    assert!(position("call-2  note.txt") < position("call-1  note.txt"));

    let preview = run("/recover preview call-2");
    assert!(preview.contains("-TWO"), "{preview}");
    assert!(preview.contains("-THREE"), "{preview}");
    assert!(preview.contains("+two"), "{preview}");
    assert!(preview.contains("+three"), "{preview}");
    assert!(
        preview.contains("Apply with /recover apply call-2"),
        "{preview}"
    );

    fs::write(&note, "ONE\nTWO\nTHREE\nuser later\n").unwrap();
    let untracked = project.join("operator.txt");
    fs::write(&untracked, "untracked work\n").unwrap();
    run("/recover apply call-2");
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "ONE\ntwo\nthree\nuser later\n"
    );
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(fs::read_to_string(&other).unwrap(), "ALPHA\nbeta\n");
    assert_eq!(fs::read_to_string(&untracked).unwrap(), "untracked work\n");

    let overlap = attempt("/recover apply call-2");
    assert!(!overlap.status.success(), "{overlap:?}");
    assert!(
        String::from_utf8_lossy(&overlap.stderr).contains("Edited lines have changed"),
        "{overlap:?}"
    );
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "ONE\ntwo\nthree\nuser later\n"
    );

    run("/recover apply call-1");
    assert_eq!(
        fs::read_to_string(&note).unwrap(),
        "one\ntwo\nthree\nuser later\n"
    );
    run("/recover apply call-3");
    assert_eq!(fs::read_to_string(&other).unwrap(), "alpha\nbeta\n");
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);

    let unknown = attempt("/recover preview missing");
    assert!(!unknown.status.success(), "{unknown:?}");
    assert!(
        String::from_utf8_lossy(&unknown.stderr).contains("No recoverable edit with that call ID"),
        "{unknown:?}"
    );
    let usage = attempt("/recover preview");
    assert!(!usage.status.success(), "{usage:?}");
    assert!(
        String::from_utf8_lossy(&usage.stderr)
            .contains("Usage: /recover [preview|apply <call-id>]"),
        "{usage:?}"
    );
}

#[test]
#[cfg(unix)]
fn model_review_selects_staged_unstaged_and_literal_spaced_paths() {
    ensure_loadout_binaries();
    let temp = TempDir::new("wisp-review-selection");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&home).unwrap();
    fs::write(&credentials, "").unwrap();
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    fs::write(&config, "").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600)).unwrap();
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).unwrap();
    }
    let git = |args: &[&str]| {
        let output = Command::new("git")
            .current_dir(&project)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap())
            .env("HOME", &home)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .args(args)
            .output()
            .unwrap();
        assert_success("Git fixture", &output);
    };
    git(&["init", "--quiet"]);
    git(&["config", "user.name", "Fixture"]);
    git(&["config", "user.email", "fixture@example.invalid"]);
    fs::write(project.join("note with spaces.txt"), "base\n").unwrap();
    fs::write(project.join("other.txt"), "other base\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    fs::write(project.join("note with spaces.txt"), "staged\n").unwrap();
    git(&["add", "note with spaces.txt"]);
    fs::write(project.join("note with spaces.txt"), "working\n").unwrap();
    fs::write(project.join("other.txt"), "other working\n").unwrap();
    fs::write(project.join("untracked.txt"), "untracked secret\n").unwrap();
    fs::write(project.join("staged-other.txt"), "staged other\n").unwrap();
    git(&["add", "staged-other.txt"]);
    let index = fs::read(project.join(".git/index")).unwrap();

    let responses = vec![
        text_response(
            r#"[{"path":"note with spaces.txt","line":1,"message":"Staged review finding."}]"#,
        ),
        text_response(
            r#"[{"path":"note with spaces.txt","line":1,"message":"Unstaged review finding."}]"#,
        ),
        text_response(r#"[{"path":"other.txt","line":1,"message":"Default review finding."}]"#),
    ];
    let (base_url, requests, server) = start_fixture_server(responses);
    let staged = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &["review", "--model", "staged", "note", "with", "spaces.txt"],
    );
    assert_success("model review of staged spaced path", &staged);
    let staged_text = String::from_utf8_lossy(&staged.stdout);
    assert!(
        staged_text.contains("Review of staged changes against HEAD"),
        "{staged_text}"
    );
    assert!(
        staged_text.contains("note with spaces.txt:1: Staged review finding."),
        "{staged_text}"
    );

    let unstaged = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().unwrap(),
            "--",
            "/review --model unstaged note with spaces.txt",
        ],
    );
    assert_success("model review of unstaged spaced path", &unstaged);
    let unstaged_text = String::from_utf8_lossy(&unstaged.stdout);
    assert!(
        unstaged_text.contains("Review of unstaged changes against the index"),
        "{unstaged_text}"
    );
    assert!(
        unstaged_text.contains("note with spaces.txt:1: Unstaged review finding."),
        "{unstaged_text}"
    );

    let default = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().unwrap(),
            "--",
            "/review --model",
        ],
    );
    assert_success("model review defaulting to unstaged changes", &default);
    let default_text = String::from_utf8_lossy(&default.stdout);
    assert!(
        default_text.contains("Review of unstaged changes against the index"),
        "{default_text}"
    );
    assert!(
        default_text.contains("other.txt:1: Default review finding."),
        "{default_text}"
    );

    server.join().unwrap().unwrap();
    let requests: Vec<String> = requests.try_iter().collect();
    assert_eq!(requests.len(), 3);
    assert!(
        requests[0].contains("+++ b/note with spaces.txt"),
        "{}",
        requests[0]
    );
    assert!(
        requests[0].contains("-base") && requests[0].contains("+staged"),
        "{}",
        requests[0]
    );
    for excluded in [
        "+working",
        "other working",
        "untracked secret",
        "staged other",
    ] {
        assert!(!requests[0].contains(excluded), "{}", requests[0]);
    }
    assert!(
        requests[1].contains("-staged") && requests[1].contains("+working"),
        "{}",
        requests[1]
    );
    for excluded in ["+staged", "base", "other working", "untracked secret"] {
        assert!(!requests[1].contains(excluded), "{}", requests[1]);
    }
    assert!(
        requests[2].contains("+++ b/note with spaces.txt")
            && requests[2].contains("+++ b/other.txt"),
        "{}",
        requests[2]
    );
    for excluded in ["-base", "+base", "untracked secret", "staged other"] {
        assert!(!requests[2].contains(excluded), "{}", requests[2]);
    }
    assert_eq!(fs::read(project.join(".git/index")).unwrap(), index);
    assert_eq!(
        fs::read_to_string(project.join("note with spaces.txt")).unwrap(),
        "working\n"
    );
    assert_eq!(
        fs::read_to_string(project.join("other.txt")).unwrap(),
        "other working\n"
    );
    assert_eq!(
        fs::read_to_string(project.join("untracked.txt")).unwrap(),
        "untracked secret\n"
    );
}

fn coding_journey(binary: &Path) {
    let temp = TempDir::new("wisp-coding-session");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");

    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::write(project.join("note.txt"), "before\n").expect("write initial project file");
    fs::write(&credentials, "").expect("write credentials file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
    }
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    let run = |base_url: &str, args: &[&str]| {
        run_wisp_at(
            binary,
            &project,
            &home,
            &credentials,
            &config,
            &trust,
            base_url,
            args,
        )
    };
    #[cfg(unix)]
    let git = |args: &[&str]| {
        Command::new("git")
            .env_clear()
            .env("PATH", std::env::var_os("PATH").expect("Git is on PATH"))
            .env("HOME", &home)
            .current_dir(&project)
            .args(args)
            .output()
            .expect("run Git")
    };
    #[cfg(unix)]
    {
        assert_success(
            "initialize scratch Git repository",
            &git(&["init", "--quiet"]),
        );
        assert_success("stage original bytes", &git(&["add", "note.txt"]));
        fs::write(project.join(".gitignore"), "ignored.txt\n").unwrap();
        fs::write(project.join("ignored.txt"), "after ignored\n").unwrap();
        fs::write(project.join(".env"), "after secret\n").unwrap();
        fs::write(project.join("binary.dat"), b"after\0binary").unwrap();
        fs::write(project.join("untracked.txt"), "after untracked\n").unwrap();
    }

    let edit_path = project.join("note.txt");
    let edit_path_json = json_string(&edit_path.to_string_lossy());
    let mut responses = vec![tool_plan_response(&edit_path_json)];
    #[cfg(unix)]
    responses.push(verification_plan_response());
    responses.extend([
        text_response("verified after follow-up"),
        text_response("resumed"),
    ]);
    let expected_requests = responses.len();
    let (base_url, requests_rx, server_thread) = start_fixture_server(responses);

    let first = run(
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "edit and verify",
        ],
    );
    assert_success("first coding turn", &first);

    let first_replay = run(
        &base_url,
        &[
            "replay",
            session_root
                .join("segments")
                .to_str()
                .expect("utf-8 segments"),
            "chat",
        ],
    );
    assert_success("replay after first turn", &first_replay);
    let first_replay_text = String::from_utf8_lossy(&first_replay.stdout);
    let first_high_water = high_water(&first_replay_text);

    let second = run(
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "resume",
        ],
    );
    assert_success("resumed coding turn", &second);

    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve both provider requests");

    let first_stdout = String::from_utf8_lossy(&first.stdout);
    assert!(
        first_stdout.contains("verified"),
        "first turn: {first_stdout}"
    );
    let second_stdout = String::from_utf8_lossy(&second.stdout);
    assert!(
        second_stdout.contains("resumed"),
        "second turn: {second_stdout}"
    );
    assert_eq!(
        fs::read_to_string(&edit_path).expect("read edited file"),
        "after\n"
    );

    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(
        requests.len(),
        expected_requests,
        "the server sees every planned round and the resumed turn"
    );
    assert!(
        requests[0].contains("fs/read"),
        "request tools: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("fs/edit"),
        "request tools: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("bash/run"),
        "the executor is an ordinary offered tool — nothing denies it: {}",
        requests[0]
    );
    assert!(
        requests[0].contains("mock-model"),
        "request model: {}",
        requests[0]
    );
    assert!(
        requests[1].contains("\"role\":\"tool\""),
        "follow-up carries tool results: {}",
        requests[1]
    );
    assert!(
        requests[1].contains("call-read-1") && requests[1].contains("call-edit-1"),
        "follow-up correlates the admitted read and edit plans: {}",
        requests[1]
    );
    assert!(
        requests
            .last()
            .expect("resumed request")
            .contains("fs/edit"),
        "resumed request omits the edit tool: {requests:?}"
    );

    #[cfg(unix)]
    {
        let verification = &requests[2];
        assert!(requests[0].contains("\"name\":\"tool/search\""));
        let wire = provider::parse_json(verification.as_bytes()).unwrap();
        let provider::JVal::Arr(messages) = wire.get("messages").unwrap() else {
            panic!("provider messages must be an array");
        };
        let search = messages
            .iter()
            .find(|message| {
                message.get("tool_call_id").and_then(provider::JVal::as_str) == Some("call-search")
            })
            .and_then(|message| message.get("content"))
            .and_then(provider::JVal::as_str)
            .unwrap();
        assert!(search.contains("note.txt:1: after"), "{search}");
        assert!(
            search.contains("untracked.txt:1: after untracked"),
            "{search}"
        );
        for excluded in ["ignored.txt:", ".env:", "binary.dat:"] {
            assert!(!search.contains(excluded), "{search}");
        }
        assert!(
            verification.contains("coding-check-passed"),
            "the shell checked the edited bytes: {verification}"
        );
        assert!(
            verification.contains("am note.txt"),
            "the Git call returned the scratch repository status: {verification}"
        );
    }

    let journal = String::from_utf8_lossy(
        &fs::read(session_root.join("segments/seg-000001.wispj")).expect("read coding journal"),
    )
    .to_string();
    assert!(journal.contains("call_admitted"), "journal: {journal}");
    assert!(journal.contains("call_settled"), "journal: {journal}");
    assert!(journal.contains("call-edit-1"), "journal: {journal}");
    assert!(journal.contains("call-read-1"), "journal: {journal}");

    let final_replay = run(
        &base_url,
        &[
            "replay",
            session_root
                .join("segments")
                .to_str()
                .expect("utf-8 segments"),
            "chat",
        ],
    );
    assert_success("replay after resume", &final_replay);
    let final_replay_text = String::from_utf8_lossy(&final_replay.stdout);
    let final_high_water = high_water(&final_replay_text);
    assert!(
        final_high_water > first_high_water,
        "resume must append journal events: first={first_high_water}, final={final_high_water}"
    );
    assert!(
        final_replay_text.contains("call-settled"),
        "replay: {final_replay_text}"
    );
    assert_eq!(
        session_phases(&session_root),
        [
            SessionPhase::Running,
            SessionPhase::Done,
            SessionPhase::Running,
            SessionPhase::Done,
        ],
        "each successful exec turn journals ordered RUNNING and DONE facts"
    );
    let recover = |query: &str| {
        run(
            &base_url,
            &["exec", session_root.to_str().unwrap(), "--", query],
        )
    };
    let listed = recover("/recover");
    assert_success("list verified edits after reopen", &listed);
    assert!(String::from_utf8_lossy(&listed.stdout).contains("call-edit-1  note.txt"));
    #[cfg(unix)]
    {
        let status = recover("/changes");
        assert_success("working-tree status after reopen", &status);
        let status = String::from_utf8_lossy(&status.stdout);
        assert!(status.contains("[agent-edit] call-edit-1"), "{status}");
        let review = recover("/changes unstaged note.txt");
        assert_success("working-tree review after reopen", &review);
        let review = String::from_utf8_lossy(&review.stdout);
        assert!(
            review.contains("[agent-edit] call-edit-1: recorded line 1 present in current file"),
            "{review}"
        );
    }
    let patch = recover("/recover preview call-edit-1");
    assert_success("preview a journaled inverse", &patch);
    assert!(
        String::from_utf8_lossy(&patch.stdout).contains("Apply with /recover apply call-edit-1")
    );

    fs::write(&edit_path, "after modified by operator\n").unwrap();
    let overlap = recover("/recover apply call-edit-1");
    assert!(!overlap.status.success(), "{overlap:?}");
    assert!(String::from_utf8_lossy(&overlap.stderr).contains("Edited lines have changed"));
    assert_eq!(
        fs::read_to_string(&edit_path).unwrap(),
        "after modified by operator\n"
    );

    #[cfg(unix)]
    {
        fs::write(project.join("staged.txt"), "unrelated staged work\n").unwrap();
        assert_success("stage an unrelated file", &git(&["add", "staged.txt"]));
    }
    let index = fs::read(project.join(".git/index")).ok();
    fs::write(&edit_path, "after\noperator later line\n").unwrap();
    let untracked = project.join("operator.txt");
    fs::write(&untracked, "untracked work\n").unwrap();
    #[cfg(unix)]
    let check = r#"!if read -r line < note.txt && test "$line" = before; then printf '%s\n' recovery-check-passed; else printf '%s\n' recovery-check-failed; exit 1; fi"#;
    #[cfg(unix)]
    {
        let failed = recover(check);
        assert!(!failed.status.success(), "{failed:?}");
        let (base_url, requests, server) = start_fixture_server(vec![
            text_response(
                r#"[{"path":"note.txt","line":1,"message":"The check requires the original first line."}]"#,
            ),
            text_response(r#"[{"path":"operator.txt","line":1,"message":"Unrelated finding."}]"#),
        ]);
        let review = run(
            &base_url,
            &[
                "exec",
                session_root.to_str().unwrap(),
                "--",
                "/review --model unstaged note.txt",
            ],
        );
        assert_success("review selected changes after a failed check", &review);
        assert!(String::from_utf8_lossy(&review.stdout)
            .contains("note.txt:1: The check requires the original first line."));
        let outside = run(&base_url, &["review", "--model", "unstaged", "note.txt"]);
        assert!(!outside.status.success(), "{outside:?}");
        assert!(String::from_utf8_lossy(&outside.stderr).contains("outside the selected diff"));
        server.join().unwrap().unwrap();
        let requests: Vec<_> = requests.try_iter().collect();
        assert_eq!(requests.len(), 2);
        for request in requests {
            assert!(request.contains("+++ b/note.txt"), "{request}");
            assert!(request.contains("+operator later line"), "{request}");
            assert!(request.contains("\"tools\":[]"), "{request}");
            for excluded in [
                "untracked work",
                "unrelated staged work",
                "recovery-check-passed",
                "recovery-check-failed",
                "edit and verify",
            ] {
                assert!(!request.contains(excluded), "{request}");
            }
        }
        assert_eq!(fs::read(project.join(".git/index")).ok(), index);
    }
    assert_success("require approval for recovery", &recover("/policy ask"));
    let unanswered = recover("/recover apply call-edit-1");
    assert!(!unanswered.status.success(), "{unanswered:?}");
    assert!(String::from_utf8_lossy(&unanswered.stderr).contains("approval required"));
    assert_eq!(
        fs::read_to_string(&edit_path).unwrap(),
        "after\noperator later line\n"
    );
    assert_success(
        "explicitly authorize unattended recovery",
        &recover("/policy allow"),
    );
    let restored = recover("/recover apply call-edit-1");
    assert_success("apply guarded inverse after reopen", &restored);
    assert_eq!(
        fs::read_to_string(&edit_path).unwrap(),
        "before\noperator later line\n"
    );
    assert_eq!(fs::read_to_string(untracked).unwrap(), "untracked work\n");
    assert_eq!(fs::read(project.join(".git/index")).ok(), index);
    #[cfg(unix)]
    {
        let passed = recover(check);
        assert_success("rerun the failed check after selective recovery", &passed);
        assert!(String::from_utf8_lossy(&passed.stdout).contains("recovery-check-passed"));
        let journal = HeadlessRunner::open(
            &session_root.join("segments"),
            SessionId::new("chat").unwrap(),
            "review-replay",
        )
        .unwrap()
        .replay(None)
        .unwrap();
        let has_payload = |text| {
            journal
                .events
                .iter()
                .any(|event| String::from_utf8_lossy(&event.payload).contains(text))
        };
        assert!(has_payload("The check requires the original first line."));
        assert!(has_payload("recovery-check-failed"));
        assert!(session_phases(&session_root).contains(&SessionPhase::Failed));
    }
    assert!(!recover("/recover apply call-edit-1").status.success());
}

#[test]
fn a_denied_bash_run_is_blocked_with_the_executor_available() {
    let temp = TempDir::new("wisp-hard-deny");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    // Wisp ships no deny list of its own, so the denial is the
    // operator's own `policy.deny_tools`.
    fs::write(&config, "policy.deny_tools = bash/run\n").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    ensure_loadout_binaries();

    let marker = project.join("must-not-run");
    let command = format!("touch {}", marker.display());
    let arguments = format!(r#"{{"command":{}}}"#, json_string(&command));
    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![
        single_tool_response("call-denied", "bash/run", &arguments),
        // A denied plan is returned to the model as a tool result, so
        // the normal follow-up request must also be serviced before
        // exec can report the host's refusal as its settled outcome.
        text_response("the tool was refused"),
    ]);
    let result = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "run the command",
        ],
    );
    assert!(!result.status.success(), "a denied call fails exec");
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve the provider request");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(
        requests.len(),
        2,
        "initial call plus denied-result follow-up"
    );
    assert!(
        !requests[0].contains("bash/run"),
        "the denied executor is not offered — the call comes from the scripted fixture, not the schema"
    );
    assert!(
        requests[1].contains("\"role\":\"tool\"") && requests[1].contains("call-denied"),
        "the follow-up sees the denied call result: {}",
        requests[1]
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("DeniedByHardDeny") && stderr.contains("bash/run"),
        "the call is refused by the exact-name denial: {stderr}"
    );
    assert!(!marker.exists(), "the available executor was never invoked");
}

/// A model-style relative path reaches the fs plugin and is honoured.
///
/// The regression this pins: `fs/*` required an absolute path, so the
/// plugin refused `note.txt` with `-32011 outside-root` before touching
/// the filesystem. A model is never told the plugin root, so a relative
/// path is the only spelling it can produce — meaning every fs tool was
/// unusable from a real session, and a live run showed four `fs/read`
/// and three `fs/write` refusals in one conversation.
///
/// The provider here is scripted rather than live, so the assertion is
/// about Wisp's dispatch path and not about a model's willingness: the
/// tool result the follow-up request carries must be the file's bytes.
#[test]
fn a_relative_path_reaches_the_fs_plugin_and_is_honoured() {
    let temp = TempDir::new("wisp-relative-path");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&session_root).expect("create session root");
    fs::write(project.join("note.txt"), "inside-the-project\n").expect("write project file");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    corelib::session_state::save(
        &session_root,
        &corelib::session_state::SessionState {
            approval_default: "allow-explicit".to_string(),
            ..Default::default()
        },
    )
    .expect("save explicit tool policy");
    ensure_loadout_binaries();

    // The path a model writes: relative to the project it is editing.
    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![
        single_tool_response("call-relative", "fs/read", r#"{"path":"note.txt"}"#),
        text_response("done"),
    ]);
    let result = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "read the note",
        ],
    );
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve the provider request");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(requests.len(), 2, "initial call plus tool-result follow-up");
    assert!(
        !requests[1].contains("-32011"),
        "the relative path was refused as outside the root: {}",
        requests[1]
    );
    assert!(
        requests[1].contains("inside-the-project"),
        "the follow-up carries the file's bytes, so the read happened: {}",
        requests[1]
    );
    assert_eq!(
        result.status.code(),
        Some(0),
        "the turn completes: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

/// The model is told how to fix an outside-root path, not just that it
/// failed.
///
/// The sibling test above proves a *relative* path is honoured. This one
/// covers the other half: when a model writes an absolute spelling that
/// escapes the root (`/`), the reason it reads back has to name the form
/// that works. A bare `path escapes the plugin root` left a live session
/// retrying the same spelling and then answering "unknown", so the hint is
/// the difference between a dead end and a retry — and it is lost silently
/// if anything between the plugin and the model shortens the reason.
#[test]
fn an_outside_root_path_is_refused_with_an_actionable_hint() {
    let temp = TempDir::new("wisp-outside-root-hint");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&session_root).expect("create session root");
    fs::write(project.join("note.txt"), "inside-the-project\n").expect("write project file");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    corelib::session_state::save(
        &session_root,
        &corelib::session_state::SessionState {
            approval_default: "allow-explicit".to_string(),
            ..Default::default()
        },
    )
    .expect("save explicit tool policy");
    ensure_loadout_binaries();

    // The absolute spelling a model reaches for when it has not been told
    // the root: the filesystem root itself.
    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![
        single_tool_response("call-outside", "fs/read", r#"{"path":"/"}"#),
        text_response("done"),
    ]);
    let result = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "read the note",
        ],
    );
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve the provider request");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(requests.len(), 2, "initial call plus tool-result follow-up");
    let follow_up = &requests[1];
    assert!(
        follow_up.contains("-32011"),
        "the refusal reaches the model as the outside-root code: {follow_up}"
    );
    // Actionable, not a fixed phrase: it must say the accepted path is
    // relative and must show one. A rewording that still does both passes;
    // the pre-fix bare message does not.
    let lower = follow_up.to_ascii_lowercase();
    let mentions_relative = lower.contains("relative");
    let gives_example = lower.contains("readme.md")
        || lower.contains("such as")
        || lower.contains("e.g.")
        || lower.contains("for example");
    assert!(
        mentions_relative && gives_example,
        "the refusal names the accepted form and gives an example: {follow_up}"
    );
    // A refused call is not swallowed: `exec` reports the refusal rather
    // than exiting clean over work that never happened.
    assert_ne!(
        result.status.code(),
        Some(0),
        "a refused call must not exit clean: {}",
        String::from_utf8_lossy(&result.stderr)
    );
}

#[test]
fn exec_with_ask_fails_before_an_unapproved_edit_dispatches() {
    let temp = TempDir::new("wisp-headless-ask");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::create_dir_all(&session_root).expect("create session root");
    let edit_path = project.join("note.txt");
    fs::write(&edit_path, "before\n").expect("write initial project file");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "").expect("write config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    ensure_loadout_binaries();

    corelib::session_state::save(
        &session_root,
        &corelib::session_state::SessionState {
            approval_default: "ask".to_string(),
            ..Default::default()
        },
    )
    .expect("save Ask policy");

    let arguments = format!(
        r#"{{"path":{},"expected":"before","replacement":"after"}}"#,
        json_string(&edit_path.to_string_lossy())
    );
    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![single_tool_response(
        "call-ask", "fs/edit", &arguments,
    )]);
    let result = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "edit the note",
        ],
    );
    assert_eq!(result.status.code(), Some(1), "headless Ask fails the run");
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve the provider request");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(requests.len(), 1, "the pending Ask stops before follow-up");
    assert!(
        requests[0].contains("fs/edit"),
        "the ordinary tool was offered"
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("approval required") && stderr.contains("exec runs headless"),
        "the failure explains why no answer was accepted: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&edit_path).expect("read project file"),
        "before\n",
        "headless Ask never dispatches the edit"
    );
    assert_eq!(
        session_phases(&session_root),
        [SessionPhase::Running, SessionPhase::Failed],
        "headless Ask fails without claiming that a human is waiting"
    );
}

#[test]
fn configured_deny_tools_blocks_a_valid_edit_without_dispatch() {
    let temp = TempDir::new("wisp-configured-deny");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    let edit_path = project.join("note.txt");
    fs::write(&edit_path, "before\n").expect("write initial project file");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "policy.deny_tools = fs/edit\n").expect("write restrictive config");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
            .expect("protect credentials file");
        fs::set_permissions(&config, fs::Permissions::from_mode(0o600))
            .expect("protect config file");
    }
    ensure_loadout_binaries();

    let arguments = format!(
        r#"{{"path":{},"expected":"before","replacement":"after"}}"#,
        json_string(&edit_path.to_string_lossy())
    );
    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![
        single_tool_response("call-config-denied", "fs/edit", &arguments),
        text_response("the configured restriction was honored"),
    ]);
    let result = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "edit the note",
        ],
    );
    assert!(!result.status.success(), "configured denial fails exec");
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve the provider request");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(
        requests.len(),
        2,
        "initial call plus denied-result follow-up"
    );
    assert!(
        !requests[0].contains("fs/edit"),
        "the configured-denied tool is not offered"
    );
    assert!(
        requests[1].contains("\"role\":\"tool\"") && requests[1].contains("call-config-denied"),
        "the follow-up sees the denied call result: {}",
        requests[1]
    );
    let stderr = String::from_utf8_lossy(&result.stderr);
    assert!(
        stderr.contains("DeniedByHardDeny") && stderr.contains("fs/edit"),
        "the exact config restriction is applied by the host gate: {stderr}"
    );
    assert_eq!(
        fs::read_to_string(&edit_path).expect("read project file"),
        "before\n",
        "the denied edit never reaches the executor"
    );
}

/// Across processes, a resumed `wisp exec` request advertises the
/// operator's current tool policy and a fresh capability-state system
/// message rather than the denied toolset of the earlier run.
#[test]
#[cfg(unix)]
fn resumed_exec_request_reflects_current_policy_and_active_sources() {
    use provider::{parse_json, JVal};
    use std::os::unix::fs::PermissionsExt;

    let temp = TempDir::new("wisp-resumed-capability");
    let project = temp.path().join("project");
    let session_root = temp.path().join("session");
    let home = temp.path().join("home");
    let credentials = temp.path().join("credentials.json");
    let catalog = temp.path().join("catalog-mock.json");
    let config = temp.path().join("config.toml");
    let trust = temp.path().join("trust");
    fs::create_dir_all(&project).expect("create project");
    fs::create_dir_all(&home).expect("create home");
    fs::write(
        project.join("AGENTS.md"),
        "Resume marker: report the current context sources.\n",
    )
    .expect("write project guide");
    fs::write(&credentials, "").expect("write credentials");
    fs::write(
        &catalog,
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .expect("write model catalog");
    fs::write(&config, "policy.deny_tools = bash/run, tool/shell\n")
        .expect("write shell-denial config");
    fs::set_permissions(&credentials, fs::Permissions::from_mode(0o600))
        .expect("protect credentials file");
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).expect("protect config file");
    ensure_loadout_binaries();

    let (base_url, requests_rx, server_thread) = start_fixture_server(vec![
        text_response("first answer under denial"),
        text_response("resumed answer with tools restored"),
    ]);
    let first = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "first prompt under denial",
        ],
    );
    assert_success("first exec under denied shell tools", &first);

    fs::write(&config, "").expect("remove shell denial");
    fs::set_permissions(&config, fs::Permissions::from_mode(0o600)).expect("keep config protected");
    let resumed = run_wisp(
        &project,
        &home,
        &credentials,
        &config,
        &trust,
        &base_url,
        &[
            "exec",
            session_root.to_str().expect("utf-8 session root"),
            "--",
            "second prompt after resume",
        ],
    );
    assert_success("resumed exec with shell tools restored", &resumed);
    server_thread
        .join()
        .expect("loopback provider thread")
        .expect("serve both provider requests");
    let requests: Vec<String> = requests_rx.try_iter().collect();
    assert_eq!(requests.len(), 2, "one request per exec process");

    let first_json = parse_json(requests[0].as_bytes()).expect("first request is JSON");
    let Some(JVal::Arr(first_tools)) = first_json.get("tools") else {
        panic!("first request tools must be an array");
    };
    let tool_names = |tools: &[JVal]| -> Vec<String> {
        tools
            .iter()
            .map(|tool| {
                tool.get("function")
                    .and_then(|function| function.get("name"))
                    .and_then(JVal::as_str)
                    .expect("tool schema names a function")
                    .to_string()
            })
            .collect()
    };
    let first_names = tool_names(first_tools);
    assert!(
        !first_names.iter().any(|name| name.as_str() == "bash/run")
            && !first_names.iter().any(|name| name.as_str() == "tool/shell"),
        "the first request omits both denied shell tools: {first_names:?}"
    );
    let Some(JVal::Arr(first_messages)) = first_json.get("messages") else {
        panic!("first request messages must be an array");
    };
    assert!(
        first_messages.iter().all(|message| {
            message
                .get("content")
                .and_then(JVal::as_str)
                .is_none_or(|content| !content.contains("current wisp capability state"))
        }),
        "a fresh session carries no capability state: {first_messages:?}"
    );

    let resumed_json = parse_json(requests[1].as_bytes()).expect("resumed request is JSON");
    let Some(JVal::Arr(resumed_tools)) = resumed_json.get("tools") else {
        panic!("resumed request tools must be an array");
    };
    let resumed_names = tool_names(resumed_tools);
    for expected in ["bash/run", "tool/shell"] {
        assert!(
            resumed_names.iter().any(|name| name.as_str() == expected),
            "the resumed request offers {expected} once the denial is gone: {resumed_names:?}"
        );
    }
    let Some(JVal::Arr(resumed_messages)) = resumed_json.get("messages") else {
        panic!("resumed request messages must be an array");
    };
    let capability = resumed_messages
        .first()
        .and_then(|message| message.get("content"))
        .and_then(JVal::as_str)
        .expect("resumed request opens with a system capability message");
    assert_eq!(
        resumed_messages[0].get("role").and_then(JVal::as_str),
        Some("system"),
        "capability state leads the resumed request"
    );
    assert!(
        capability.starts_with("current wisp capability state."),
        "capability state leads the resumed request: {capability}"
    );
    assert!(
        capability.contains("tool execution policy is allow."),
        "the effective policy is named: {capability}"
    );
    assert!(
        capability.contains("effective tools available in this turn:")
            && capability.contains("bash/run")
            && capability.contains("tool/shell"),
        "the effective tool names match the advertised schemas: {capability}"
    );
    assert!(
        capability.contains("active context sources: instructions=[agents.md]"),
        "the active project instruction is reported: {capability}"
    );
    assert!(
        capability.contains("memory=0 fact(s)")
            && capability.contains("agent=none")
            && capability.contains("loadout=coding"),
        "memory, agent, and loadout sources are reported: {capability}"
    );

    let mut announced: Vec<String> = Vec::new();
    for message in resumed_messages {
        match message.get("role").and_then(JVal::as_str) {
            Some("tool") => {
                let call_id = message
                    .get("tool_call_id")
                    .and_then(JVal::as_str)
                    .expect("a tool message names its call");
                assert!(
                    announced.iter().any(|id| id.as_str() == call_id),
                    "tool message {call_id} answers a call from the preceding assistant turn"
                );
            }
            Some("assistant") => {
                announced.clear();
                if let Some(JVal::Arr(calls)) = message.get("tool_calls") {
                    for call in calls {
                        announced.push(
                            call.get("id")
                                .and_then(JVal::as_str)
                                .expect("an assistant tool call has an id")
                                .to_string(),
                        );
                    }
                }
            }
            Some("system") | Some("user") => {
                assert!(
                    message.get("tool_call_id").is_none() && message.get("tool_calls").is_none(),
                    "non-tool messages carry no tool correlation: {message:?}"
                );
            }
            other => panic!("unexpected provider message role {other:?}"),
        }
    }
    assert!(requests[1].contains("first prompt under denial"));
    assert!(requests[1].contains("first answer under denial"));
    assert!(requests[1].contains("second prompt after resume"));
}

/// The newest modification time under a directory, or `None` when it
/// cannot be read.
fn newest_mtime(dir: &Path) -> Option<std::time::SystemTime> {
    let mut newest = None;
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        let Ok(entries) = std::fs::read_dir(&next) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if let Ok(modified) = entry.metadata().and_then(|m| m.modified()) {
                newest = Some(match newest {
                    Some(seen) if seen >= modified => seen,
                    _ => modified,
                });
            }
        }
    }
    newest
}

fn ensure_loadout_binaries() {
    let binary = wisp_bin();
    let profile_dir = binary.parent().expect("wisp executable profile directory");
    if binary != Path::new(env!("CARGO_BIN_EXE_wisp")) {
        for name in ["wisp-fs", "wisp-bash", "wisp-git"] {
            assert!(
                profile_dir.join(name).is_file(),
                "packaged loadout member missing beside {}: {name}",
                binary.display()
            );
        }
        return;
    }
    let target_dir = profile_dir.parent().expect("Cargo target directory");
    // Rebuilt when a plugin source is newer than the binary, never
    // "the file exists, skip": a stale binary from an earlier revision
    // makes every plugin-behaviour test pass against code that no longer
    // exists (a stripped refusal message still passed). Rebuilding
    // unconditionally would be correct but serialises every test binary
    // behind cargo's build lock, so the mtime comparison decides.
    let required = ["wisp-fs", "wisp-bash", "wisp-git"];
    let newest_source = required
        .iter()
        .filter_map(|name| {
            let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../..")
                .join("crates")
                .join(name)
                .join("src");
            newest_mtime(&dir)
        })
        .max();
    let stale = match newest_source {
        Some(source) => required.iter().any(|name| {
            let binary = profile_dir.join(name);
            match std::fs::metadata(&binary).and_then(|m| m.modified()) {
                Ok(built) => built <= source,
                Err(_) => true,
            }
        }),
        None => true,
    };
    if !stale {
        return;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(cargo);
    command
        .current_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."))
        .args([
            "build",
            "--locked",
            "--offline",
            "--bins",
            "-p",
            "fs",
            "-p",
            "bash",
            "-p",
            "git",
            "--target-dir",
        ])
        .arg(target_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command.spawn().expect("spawn locked offline sibling build");
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match child.try_wait().expect("poll sibling build") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(20)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("sibling loadout build exceeded 180 seconds");
            }
        }
    }
    let status = child.wait().expect("reap sibling build");
    assert!(
        status.success(),
        "locked offline sibling build failed: {status}; run cargo build --workspace --bins --locked --offline"
    );
    for name in ["wisp-fs", "wisp-bash", "wisp-git"] {
        assert!(
            profile_dir.join(name).is_file(),
            "production loadout member binary missing after build: {name}"
        );
    }
}

fn start_fixture_server(
    responses: Vec<String>,
) -> (String, Receiver<String>, JoinHandle<Result<(), String>>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback provider");
    let address = listener.local_addr().expect("loopback provider address");
    let (requests_tx, requests_rx) = mpsc::channel();
    let handle = thread::spawn(move || serve_provider(listener, responses, requests_tx));
    (format!("http://{address}"), requests_rx, handle)
}

fn serve_provider(
    listener: TcpListener,
    responses: Vec<String>,
    requests_tx: mpsc::Sender<String>,
) -> Result<(), String> {
    listener
        .set_nonblocking(true)
        .map_err(|error| format!("set listener nonblocking: {error}"))?;
    let deadline = Instant::now() + SERVER_DEADLINE;
    for (index, body) in responses.into_iter().enumerate() {
        let stream = loop {
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for provider request {}",
                    index + 1
                ));
            }
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(2));
                }
                Err(error) => return Err(format!("accept provider request: {error}")),
            }
        };
        stream
            .set_read_timeout(Some(REQUEST_TIMEOUT))
            .map_err(|error| format!("set provider read timeout: {error}"))?;
        stream
            .set_write_timeout(Some(REQUEST_TIMEOUT))
            .map_err(|error| format!("set provider write timeout: {error}"))?;
        let request = read_http_request(&stream)
            .map_err(|error| format!("read provider request {}: {error}", index + 1))?;
        requests_tx
            .send(request)
            .map_err(|error| format!("record provider request: {error}"))?;
        write_http_response(&stream, &body)
            .map_err(|error| format!("write provider response {}: {error}", index + 1))?;
    }
    Ok(())
}

fn json_string(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('"');
    for character in value.chars() {
        match character {
            '"' => escaped.push_str("\\\""),
            '\\' => escaped.push_str("\\\\"),
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            '\t' => escaped.push_str("\\t"),
            character if character.is_control() => {
                escaped.push_str(&format!("\\u{:04x}", character as u32));
            }
            character => escaped.push(character),
        }
    }
    escaped.push('"');
    escaped
}

fn text_response(text: &str) -> String {
    let content = json_string(text);
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"content\":{content}}},\"finish_reason\":null}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"stop\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}}}\n\ndata: [DONE]\n\n"
    )
}

fn tool_delta(index: usize, id: &str, name: &str, arguments_json: &str) -> String {
    let function = format!(
        r#"{{"name":"{name}","arguments":{arguments}}}"#,
        arguments = json_string(arguments_json)
    );
    format!(
        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":{index},\"id\":\"{id}\",\"function\":{function}}}]}},\"finish_reason\":null}}]}}\n\n"
    )
}

fn tool_plan_response(edit_path_json: &str) -> String {
    let read_arguments = format!(r#"{{"path":{edit_path_json}}}"#);
    let edit_arguments =
        format!(r#"{{"path":{edit_path_json},"expected":"before","replacement":"after"}}"#);
    format!(
        "{}{}data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":11,\"completion_tokens\":7,\"total_tokens\":18}}}}\n\ndata: [DONE]\n\n",
        tool_delta(0, "call-read-1", "fs/read", &read_arguments),
        tool_delta(1, "call-edit-1", "fs/edit", &edit_arguments),
    )
}

#[cfg(unix)]
fn verification_plan_response() -> String {
    let command =
        r#"read -r line < note.txt && test "$line" = after && printf '%s\n' coding-check-passed"#;
    let arguments = format!(r#"{{"command":{}}}"#, json_string(command));
    let run = tool_delta(0, "call-verify", "bash/run", &arguments);
    let status = tool_delta(1, "call-status", "git/status", "{}");
    let search = tool_delta(2, "call-search", "tool/search", r#"{"query":"after"}"#);
    format!(
        "{run}{status}{search}data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: [DONE]\n"
    )
}

fn single_tool_response(id: &str, name: &str, arguments_json: &str) -> String {
    format!(
        "{}data: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{{\"prompt_tokens\":5,\"completion_tokens\":2,\"total_tokens\":7}}}}\n\ndata: [DONE]\n\n",
        tool_delta(0, id, name, arguments_json),
    )
}

fn read_http_request(mut stream: &TcpStream) -> std::io::Result<String> {
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end = loop {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before headers",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
        if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::InvalidData, "missing content-length")
        })?;
    while request.len() < header_end + content_length {
        let count = stream.read(&mut buffer)?;
        if count == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "request ended before body",
            ));
        }
        request.extend_from_slice(&buffer[..count]);
    }
    Ok(
        String::from_utf8_lossy(&request[header_end..header_end + content_length])
            .to_ascii_lowercase(),
    )
}

fn write_http_response(mut stream: &TcpStream, body: &str) -> std::io::Result<()> {
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
        body.len(),
        body
    );
    stream.write_all(response.as_bytes())?;
    stream.flush()
}

fn run_wisp(
    project: &Path,
    home: &Path,
    credentials: &Path,
    config: &Path,
    trust: &Path,
    base_url: &str,
    args: &[&str],
) -> Output {
    run_wisp_at(
        &wisp_bin(),
        project,
        home,
        credentials,
        config,
        trust,
        base_url,
        args,
    )
}

fn run_wisp_at(
    binary: &Path,
    project: &Path,
    home: &Path,
    credentials: &Path,
    config: &Path,
    trust: &Path,
    base_url: &str,
    args: &[&str],
) -> Output {
    let mut command = Command::new(binary);
    command
        .current_dir(project)
        .args(args)
        .env_clear()
        .env(
            "PATH",
            std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".to_owned()),
        )
        .env("HOME", home)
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
        .env("WISP_CREDENTIALS_FILE", credentials)
        .env("WISP_CONFIG_FILE", config)
        .env("WISP_TRUST_FILE", trust)
        .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", base_url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().expect("spawn wisp");
    let deadline = Instant::now() + PROCESS_TIMEOUT;
    loop {
        match child.try_wait().expect("poll wisp") {
            Some(_) => break,
            None if Instant::now() < deadline => thread::sleep(Duration::from_millis(10)),
            None => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("wisp timed out after {PROCESS_TIMEOUT:?}: {args:?}");
            }
        }
    }
    child.wait_with_output().expect("collect wisp output")
}

fn assert_success(label: &str, output: &Output) {
    assert!(
        output.status.success(),
        "{label} failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn high_water(text: &str) -> u64 {
    text.split_whitespace()
        .find_map(|token| token.strip_prefix("high-water="))
        .and_then(|value| value.trim_end_matches(';').parse().ok())
        .unwrap_or_else(|| panic!("replay did not report high-water: {text}"))
}

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new(label: &str) -> Self {
        let unique = format!(
            "{label}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("system time after epoch")
                .as_nanos()
        );
        let path = std::env::temp_dir()
            .join("wisp-coding-session")
            .join(unique);
        fs::create_dir_all(&path).expect("create temp root");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}
