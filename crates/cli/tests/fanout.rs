//! The session-facing fan-out, driven through the shipped binary.
//!
//! `wisp fanout` is the same path `/fanout` takes inside a session: the
//! session-owned handoff journal under `<root>/handoffs`, one supervised
//! worker process per brief, and exactly one terminal record per worker.
//! These tests use the real `wisp` binary in its `worker` mode with an
//! isolated credentials file, so every turn is the local echo and nothing
//! needs a provider, a network, or a secret.

use corelib::{BranchId, SessionId};
use fanoutlib::{read_workers, Brief, WorkerState, RUN_METHOD};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
use subagents::{HandoffJournal, HandoffRecord};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

/// A private scratch directory per call, with a credentials *path* that
/// does not exist: `discover_live` finds no provider that way, exactly as
/// `wisp exec`'s fixture does, and every worker turn is the local echo.
fn scratch(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wisp-fanout-cli-{name}-{}-{attempt}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn run(root: &Path, extra: &[(&str, &Path)], args: &[&str]) -> Output {
    let mut command = Command::new(wisp());
    command.current_dir(root).arg("fanout").args(args);
    command.env("WISP_CREDENTIALS_FILE", root.join("no-credentials.env"));
    for (key, value) in extra {
        command.env(key, value);
    }
    command.output().expect("wisp fanout runs")
}

/// The plugin handshake a supervision layer performs before any call.
fn handshake(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut std::io::BufReader<std::process::ChildStdout>,
) {
    use pluginapi::{decode_frame, encode_frame, HostHandshake};
    use std::io::{BufRead, Write};
    let (mut handshake, request) = HostHandshake::begin("h-1").expect("handshake builds");
    stdin
        .write_all(
            encode_frame(&request)
                .expect("handshake encodes")
                .as_bytes(),
        )
        .expect("handshake writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("handshake reply");
    handshake
        .accept(&decode_frame(line.as_bytes()).expect("handshake reply decodes"))
        .expect("the worker handshakes");
}

/// One `subagent/run` call, returning the reply frame's payload.
fn call(
    stdin: &mut std::process::ChildStdin,
    stdout: &mut std::io::BufReader<std::process::ChildStdout>,
    id: &str,
    params: &[u8],
) -> pluginapi::Payload {
    use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, Payload};
    use std::io::{BufRead, Write};
    let frame = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: id.to_string(),
            method: RUN_METHOD.to_string(),
            params: params.to_vec(),
        },
    )
    .expect("call frame");
    stdin
        .write_all(encode_frame(&frame).expect("call encodes").as_bytes())
        .expect("call writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("call reply");
    decode_frame(line.as_bytes())
        .expect("call reply decodes")
        .payload
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn session_rows(root: &Path) -> Vec<fanoutlib::WorkerStatus> {
    read_workers(root, &SessionId::new("chat").expect("static id")).expect("handoff journal reads")
}

#[test]
fn one_session_runs_a_fan_out_and_every_worker_is_journaled() {
    let dir = scratch("run");
    let root = dir.join("sess");
    let output = run(
        &dir,
        &[],
        &[
            root.to_str().expect("utf-8 root"),
            "2",
            "read the readme and summarize it",
        ],
    );
    let stdout = stdout_of(&output);
    assert!(
        output.status.success(),
        "a fan-out whose workers all complete exits 0: {} / {stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("worker worker-w1-1 — echo: read the readme and summarize it"),
        "each worker's own reply is reported: {stdout}"
    );
    assert!(
        stdout.contains("worker worker-w2-2 — echo: read the readme and summarize it"),
        "each worker's own reply is reported: {stdout}"
    );
    assert!(
        stdout.contains("fan-out: 2 completed, 0 unsettled of 2"),
        "the total is reported: {stdout}"
    );

    // The journal is the contract: every worker is there, and every one of
    // them has its terminal.
    let rows = session_rows(&root);
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row.state, WorkerState::Completed, "{row:?}");
        assert!(row.summary.contains("echo: read the readme"), "{row:?}");
        assert!(row.output_bytes > 0, "{row:?}");
    }
    // Each worker owned a session root of its own: no shared journal, no
    // shared writer between siblings.
    for name in ["worker-w1-1", "worker-w2-2"] {
        assert!(
            root.join("workers").join(name).join("segments").is_dir(),
            "worker {name} ran in its own session"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_worker_that_cannot_start_is_settled_failed_not_left_open() {
    // The fan-out promised two workers, so the journal carries two spawns
    // and two failure terminals. A worker program that does not exist is a
    // settled failure, not a silent drop and not an open promise.
    let dir = scratch("nostart");
    let root = dir.join("sess");
    let missing = dir.join("no-such-worker-program");
    let output = run(
        &dir,
        &[("WISP_WORKER_PROGRAM", missing.as_path())],
        &[root.to_str().expect("utf-8 root"), "2", "a brief"],
    );
    let stdout = stdout_of(&output);
    assert_eq!(output.status.code(), Some(1), "an unsettled worker exits 1");
    assert!(
        stdout.contains("fan-out: 0 completed, 2 unsettled of 2"),
        "the total is honest: {stdout}"
    );
    assert!(
        stdout.contains("failed:") && stdout.contains("no-such-worker-program"),
        "each refusal names its reason: {stdout}"
    );
    let rows = session_rows(&root);
    assert_eq!(
        rows.len(),
        2,
        "both promised workers are journaled: {rows:?}"
    );
    for row in &rows {
        assert_eq!(row.state, WorkerState::Failed, "{row:?}");
        assert!(
            !row.reason.is_empty(),
            "a failure carries its reason: {row:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_fan_out_needs_a_count_and_a_brief() {
    let dir = scratch("usage");
    for args in [
        vec!["/tmp/unused"],
        vec!["/tmp/unused", "2"],
        vec!["/tmp/unused", "0", "a brief"],
        vec!["/tmp/unused", "many", "a brief"],
    ] {
        let output = Command::new(wisp())
            .current_dir(&dir)
            .arg("fanout")
            .args(&args)
            .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
            .output()
            .expect("wisp fanout runs");
        assert_eq!(output.status.code(), Some(2), "usage exits 2 for {args:?}");
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_worker_answers_one_bounded_brief_and_refuses_a_malformed_one() {
    // The worker half, spoken to exactly the way a fan-out speaks to it: a
    // handshake, one `subagent/run` call, one bounded answer. The child is
    // started here rather than through `Supervisor` so this test can give
    // it an isolated credentials path (a supervisor child inherits the
    // parent's environment, and a machine with real credentials would make
    // the answer a live turn). The credentials path does not exist, so the
    // worker runs the same local echo the fan-out tests see.
    use pluginapi::{decode_frame, encode_frame, Frame, FrameKind, HostHandshake, Payload};
    use std::io::{BufRead, BufReader, Write};

    let dir = scratch("worker");
    let root = dir.join("worker-w1-1");
    std::fs::create_dir_all(&root).expect("worker root");
    let mut child = Command::new(wisp())
        .current_dir(&dir)
        .args([
            "worker",
            "--session-root",
            root.to_str().expect("utf-8 root"),
            "--session",
            "worker-w1-1",
        ])
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the worker starts");
    let mut stdin = child.stdin.take().expect("worker stdin");
    let mut stdout = BufReader::new(child.stdout.take().expect("worker stdout"));

    let (mut handshake, request) = HostHandshake::begin("h-1").expect("handshake builds");
    stdin
        .write_all(
            encode_frame(&request)
                .expect("handshake encodes")
                .as_bytes(),
        )
        .expect("handshake writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("handshake reply");
    handshake
        .accept(&decode_frame(line.as_bytes()).expect("handshake reply decodes"))
        .expect("the worker handshakes");
    assert!(handshake.ready(), "the worker is ready to be called");

    let brief = Brief {
        context: b"the only facts this worker gets".to_vec(),
        task: b"summarize the readme".to_vec(),
    };
    let call = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "c-1".to_string(),
            method: RUN_METHOD.to_string(),
            params: brief.encode(),
        },
    )
    .expect("call frame");
    stdin
        .write_all(encode_frame(&call).expect("call encodes").as_bytes())
        .expect("call writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("call reply");
    match decode_frame(line.as_bytes())
        .expect("call reply decodes")
        .payload
    {
        Payload::Result { outcome, .. } => {
            let reply = outcome.expect("the worker answered");
            let text = String::from_utf8_lossy(&reply);
            let context = text
                .find("the only facts this worker gets")
                .expect("the worker got the fresh context");
            let task = text
                .find("summarize the readme")
                .expect("the worker got the task");
            assert!(
                context < task,
                "the fresh context comes ahead of the task: {text}"
            );
        }
        other => panic!("expected a result frame, got {other:?}"),
    }

    // A header that understates its body: the worker must refuse rather
    // than run a brief the parent never sent.
    let call = Frame::new(
        FrameKind::Request,
        Payload::Call {
            id: "c-2".to_string(),
            method: RUN_METHOD.to_string(),
            params: b"99 99\nshort".to_vec(),
        },
    )
    .expect("call frame");
    stdin
        .write_all(encode_frame(&call).expect("call encodes").as_bytes())
        .expect("call writes");
    let mut line = String::new();
    stdout.read_line(&mut line).expect("call reply");
    match decode_frame(line.as_bytes())
        .expect("call reply decodes")
        .payload
    {
        Payload::Result { outcome, .. } => {
            let failure = outcome.expect_err("a malformed brief is refused");
            assert_eq!(failure.code, fanoutlib::ERR_BRIEF, "{}", failure.message);
        }
        other => panic!("expected a result frame, got {other:?}"),
    }

    // Closing stdin is the graceful stop: the worker exits 0.
    drop(stdin);
    let status = child.wait().expect("the worker exits");
    assert!(status.success(), "the worker exits cleanly on stdin EOF");
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_session_runs_a_fan_out_with_real_workers_and_journals_each_one() {
    // The in-session surface, end to end: `wisp exec` opens a real session and
    // `exec_turn` forks a slash line, so this is `/fanout 2 <brief>` running
    // inside a live session with real `wisp worker` children. The journal is
    // the proof: one spawn and one terminal per worker, in the session root.
    let dir = scratch("session");
    let root = dir.join("sess");
    let output = Command::new(wisp())
        .current_dir(&dir)
        .args([
            "exec",
            root.to_str().expect("utf-8 root"),
            "--",
            "/fanout",
            "2",
            "read the readme and summarize it",
        ])
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .output()
        .expect("wisp exec runs");
    let stdout = stdout_of(&output);
    assert!(
        output.status.success(),
        "a session fan-out whose workers all complete exits 0: {} / {stdout}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("fan-out: 2 completed, 0 unsettled of 2"),
        "the session reports the total: {stdout}"
    );
    let rows = session_rows(&root);
    assert_eq!(rows.len(), 2, "every worker is journaled: {rows:?}");
    for row in &rows {
        assert_eq!(row.state, WorkerState::Completed, "{row:?}");
        assert!(
            row.summary
                .contains("echo: read the readme and summarize it"),
            "each worker's own answer is recorded: {row:?}"
        );
    }
    // The projection proves the outcome; the raw journal proves the ledger
    // shape: exactly two spawns and exactly one completion terminal apiece.
    let mut journal = HandoffJournal::open(
        &root.join("handoffs"),
        SessionId::new("chat").expect("static id"),
        BranchId::new("b").expect("static id"),
        Default::default(),
    )
    .expect("the handoff journal reopens");
    let records = journal.records().expect("records replay");
    let mut spawned = Vec::new();
    let mut completed = Vec::new();
    for record in &records {
        match record {
            HandoffRecord::Spawned { child_session, .. } => {
                spawned.push(child_session.as_str());
            }
            HandoffRecord::ChildCompleted { child_session, .. } => {
                completed.push(child_session.as_str());
            }
            record => panic!("a completed fan-out journals no other fact: {record:?}"),
        }
    }
    spawned.sort_unstable();
    completed.sort_unstable();
    assert_eq!(
        spawned,
        ["worker-w1-1", "worker-w2-2"],
        "both workers were promised: {records:?}"
    );
    assert_eq!(
        completed,
        ["worker-w1-1", "worker-w2-2"],
        "each worker has exactly one terminal: {records:?}"
    );
    drop(journal);
    // The session's own turn loop is untouched by the fan-out: the workers
    // are a separate set of processes with their own session roots.
    assert!(root.join("segments").is_dir(), "the session journal exists");
    for name in ["worker-w1-1", "worker-w2-2"] {
        assert!(
            root.join("workers").join(name).join("segments").is_dir(),
            "worker {name} ran in its own session"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_worker_refuses_a_brief_that_is_a_session_command() {
    // A brief is a task, not a session line. `exec_turn` forks on a leading
    // `/` or `!`, so a brief that started with one would run a command in the
    // worker's session -- including `/fanout`, nesting a fan-out inside a
    // worker with no depth cap at all.
    let dir = scratch("task-shape");
    let root = dir.join("worker-w1-1");
    std::fs::create_dir_all(&root).expect("worker root");
    let mut child = Command::new(wisp())
        .current_dir(&dir)
        .args([
            "worker",
            "--session-root",
            root.to_str().expect("utf-8 root"),
            "--session",
            "worker-w1-1",
        ])
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("the worker starts");
    let mut stdin = child.stdin.take().expect("worker stdin");
    let mut stdout = std::io::BufReader::new(child.stdout.take().expect("worker stdout"));
    handshake(&mut stdin, &mut stdout);
    for task in ["/fanout 4 nest me", "!echo escaped"] {
        let brief = Brief {
            context: Vec::new(),
            task: task.as_bytes().to_vec(),
        };
        let reply = call(&mut stdin, &mut stdout, "c-1", &brief.encode());
        let pluginapi::Payload::Result { outcome, .. } = reply else {
            panic!("expected a result frame for {task:?}");
        };
        let failure = outcome.expect_err("a session command is not a task");
        assert_eq!(
            failure.code,
            fanoutlib::ERR_TASK_SHAPE,
            "{task}: {}",
            failure.message
        );
    }
    drop(stdin);
    let status = child.wait().expect("the worker exits");
    assert!(status.success(), "the worker exits cleanly on stdin EOF");
    // Nothing was journaled as a fan-out: the refused briefs never reached a
    // turn, and this worker root holds only its own session.
    assert!(
        !root.join("handoffs").exists(),
        "a refused brief starts no fan-out of its own"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_worker_refuses_a_root_that_is_not_named_for_its_identity() {
    // The parent's journaled promise and the worker's own journal have to
    // name the same worker. A mismatched root is refused, not adopted.
    let dir = scratch("mismatch");
    let root = dir.join("someone-elses-root");
    std::fs::create_dir_all(&root).expect("worker root");
    let output = Command::new(wisp())
        .current_dir(&dir)
        .args([
            "worker",
            "--session-root",
            root.to_str().expect("utf-8 root"),
            "--session",
            "worker-w1-1",
        ])
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .output()
        .expect("wisp worker runs");
    assert_eq!(output.status.code(), Some(2), "a mismatched root exits 2");
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("refusing to journal under someone else's identity"),
        "the refusal says why: {stderr}"
    );
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn a_worker_needs_both_arguments() {
    let dir = scratch("workargs");
    for args in [vec!["worker"], vec!["worker", "--session", "worker-w1-1"]] {
        let output = Command::new(wisp())
            .current_dir(&dir)
            .args(&args)
            .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
            .output()
            .expect("wisp worker runs");
        assert_eq!(output.status.code(), Some(2), "usage exits 2 for {args:?}");
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("required"),
            "the refusal names what is missing"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// The headless / CLI cancel path: `wisp fanout` installs a SIGINT
/// handler that raises the local stop flag, the supervision layer's
/// `stop_fanout_watch` thread drives the cancel ladder, and the
/// report carries the per-worker settled failure. The test points
/// `WISP_WORKER_PROGRAM` at a `sleep 60` script so the worker is
/// genuinely in flight when the signal lands, and the report is
/// checked for the "stopped" framing the session path also posts.
///
/// The regression this guards is the previous state, in which
/// `wisp fanout` had no SIGINT handler at all and a Ctrl-C exited
/// the process, leaving every promised worker without a terminal
/// and the journal in the "running forever" projection state.
#[test]
fn a_headless_fan_out_sigint_cancels_every_promised_worker() {
    let dir = scratch("sigint");
    let blocker_dir = std::env::temp_dir().join(format!(
        "wisp-fanout-sigint-blocker-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    std::fs::create_dir_all(&blocker_dir).expect("blocker dir");
    let blocker = blocker_dir.join("blocker.sh");
    std::fs::write(&blocker, "#!/bin/sh\nexec sleep 60\n").expect("blocker script");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&blocker).expect("stat").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&blocker, perms).expect("chmod");
    }
    let child = Command::new(wisp())
        .current_dir(&dir)
        .args([
            "fanout",
            dir.join("sess").to_str().expect("utf-8 root"),
            "1",
            "summarise the readme",
        ])
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .env("WISP_WORKER_PROGRAM", &blocker)
        .spawn()
        .expect("wisp fanout spawns");
    // Give the worker time to actually start and the call to land in
    // the in-flight set; a shorter delay races the spawn, a longer
    // one wastes test time.
    std::thread::sleep(std::time::Duration::from_millis(500));
    // SIGINT is the documented cancel trigger (the doc at
    // `docs/design/subagent-fanout-v0.md:169-173` calls it "a
    // headless/CLI cancel does now"); the handler is the
    // `signal_hook::iterator::Signals` thread installed in
    // `run_fanout`. The workspace `unsafe_code = "forbid"` lint
    // stops the test from calling `libc::kill` directly, so the
    // signal is delivered by a one-shot shell child that targets
    // the parent process by pid; the test process is then a clean
    // observer.
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        let target = child.id();
        Command::new("sh")
            .arg("-c")
            .arg(format!("kill -INT {target}"))
            .status()
            .expect("kill -INT runs");
        let output = child.wait_with_output().expect("wait wisp fanout");
        // The fan-out settles with at least one unsettled worker
        // and the per-worker settled failure is journaled; the
        // exit code is non-zero because not every worker completed.
        assert_eq!(
            output.status.code(),
            Some(1),
            "a cancelled fan-out exits 1: {output:?}"
        );
        assert!(
            !output
                .status
                .signal()
                .is_some_and(|signal| signal == libc::SIGINT),
            "the process is not killed by the signal; the handler caught it"
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let sess_root = dir.join("sess");
        let rows = if sess_root.join("handoffs").exists() {
            session_rows(&sess_root)
        } else {
            Vec::new()
        };
        assert!(
            stdout.contains("stopped")
                || rows.iter().any(|row| {
                    row.state == WorkerState::Failed
                        && !row.reason.is_empty()
                }),
            "the run settles with a stopped banner or a journaled failure: stdout={stdout:?} rows={rows:?}"
        );
    }
    let _ = std::fs::remove_dir_all(dir);
    let _ = std::fs::remove_dir_all(&blocker_dir);
}
