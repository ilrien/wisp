//! `wisp queue run` and `wisp queue status` through the shipped binary.
//!
//! Every case here runs the real `wisp` binary with an isolated
//! credentials file that does not exist, so there is no live provider
//! and every turn is the local echo: no network, no secret, no model.
//! The journal assertions go through [`queue::read_queue`], the
//! same lock-free reader `status` uses, so the test proves what an
//! operator would see — not what the process printed.
//!
//! The kill case is a real `SIGKILL` of a live run, not a modelled
//! one: the test polls the journal until the second item settles, kills
//! the process, resumes with the same command, and asserts the settled
//! items were not restarted. Sequential order is what makes the
//! assertions timing-proof: item one settling before item two is a
//! journal fact, not a race.

use corelib::SessionId;
use queue::{ItemState, QueueRecord};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::Arc;
use std::time::{Duration, Instant};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn chat() -> SessionId {
    SessionId::new("chat").expect("static id")
}

/// A private scratch directory per call, with a credentials *path* that
/// does not exist: `discover_live` finds no provider that way, exactly
/// as `wisp exec`'s fixture does, and every turn is the local echo.
fn scratch(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wisp-queue-cli-{name}-{}-{attempt}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn queue_file(dir: &Path, name: &str, items: &[(&str, &str)]) -> PathBuf {
    let path = dir.join(name);
    let mut text = String::new();
    for (id, task) in items {
        text.push_str(id);
        text.push('\t');
        text.push_str(task);
        text.push('\n');
    }
    std::fs::write(&path, text).expect("queue file writes");
    path
}

fn journal(root: &Path, name: &str) -> PathBuf {
    root.join("queues").join(name)
}

fn run_queue(cwd: &Path, root: &Path, file: &Path) -> Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("queue")
        .arg("run")
        .arg(file)
        .arg("--session-root")
        .arg(root);
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    command.output().expect("wisp queue run runs")
}

/// The same run, with the event stream written where the test wants
/// it: a path, or `-` for stdout.
fn run_queue_with_events(cwd: &Path, root: &Path, file: &Path, events: &Path) -> Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("queue")
        .arg("run")
        .arg(file)
        .arg("--session-root")
        .arg(root)
        .arg("--events")
        .arg(events);
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    command.output().expect("wisp queue run runs")
}

fn status(cwd: &Path, root: &Path, extra: &[&str]) -> Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("queue")
        .arg("status")
        .arg(root)
        .args(extra);
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    command.output().expect("wisp queue status runs")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn projection(root: &Path, name: &str) -> queue::QueueProjection {
    queue::read_queue(&journal(root, name), &chat()).expect("the journal reads")
}

fn starts_of(root: &Path, name: &str, item: &str) -> usize {
    projection(root, name)
        .records
        .iter()
        .filter(|record| {
            matches!(record, QueueRecord::ItemStarted { item: started, .. } if started.as_str() == item)
        })
        .count()
}

#[test]
fn three_items_run_headless_and_each_outcome_is_journaled() {
    let dir = scratch("three");
    let root = dir.join("sess");
    let file = queue_file(
        &dir,
        "work.queue",
        &[
            ("one", "first thing"),
            ("two", "second thing"),
            ("three", "third thing"),
        ],
    );
    let output = run_queue(&dir, &root, &file);
    assert!(
        output.status.success(),
        "a clean queue exits 0, stderr: {}",
        stderr_of(&output)
    );
    let stdout = stdout_of(&output);
    assert!(stdout.contains("item one — completed"), "{stdout}");
    assert!(stdout.contains("item two — completed"), "{stdout}");
    assert!(stdout.contains("item three — completed"), "{stdout}");
    assert!(
        stdout.contains("queue work run-1: 3 completed, 0 failed, 0 unknown, 0 pending of 3"),
        "{stdout}"
    );

    // The journal — not the stdout — is the assertion that matters.
    let journal = projection(&root, "work");
    assert_eq!(
        journal.records.len(),
        8,
        "open + 3 starts + 3 settles + close"
    );
    for item in &journal.items {
        assert_eq!(item.attempts, 1, "{} ran once", item.id.as_str());
        assert_eq!(item.state, ItemState::Completed, "{}", item.id.as_str());
        assert!(
            item.to.is_some(),
            "{} carries its session cursor",
            item.id.as_str()
        );
    }
    assert_eq!(journal.runs.len(), 1);
    assert!(journal.runs[0].closed);

    // And the status surface reads the same facts back.
    let output = status(&dir, &root, &[]);
    assert!(
        output.status.success(),
        "status exits 0, stderr: {}",
        stderr_of(&output)
    );
    let text = stdout_of(&output);
    assert!(text.contains("queue: work"), "{text}");
    assert!(text.contains("one: completed"), "{text}");
    assert!(
        text.contains("totals: 3 completed, 0 failed, 0 unknown, 0 pending of 3"),
        "{text}"
    );

    let output = status(&dir, &root, &["--json"]);
    assert!(
        output.status.success(),
        "json status exits 0, stderr: {}",
        stderr_of(&output)
    );
    let json = stdout_of(&output);
    assert!(
        json.contains("\"id\":\"one\",\"state\":\"completed\""),
        "{json}"
    );
    assert!(json.contains("\"attempts\":1"), "{json}");
}

#[test]
fn a_killed_run_is_continued_not_restarted() {
    let dir = scratch("kill");
    let root = dir.join("sess");
    let items: Vec<(String, String)> = (1..=8)
        .map(|number| (format!("i{number}"), format!("task number {number}")))
        .collect();
    let borrowed: Vec<(&str, &str)> = items
        .iter()
        .map(|(id, task)| (id.as_str(), task.as_str()))
        .collect();
    let file = queue_file(&dir, "work.queue", &borrowed);

    let mut child = Command::new(wisp())
        .current_dir(&dir)
        .arg("queue")
        .arg("run")
        .arg(&file)
        .arg("--session-root")
        .arg(&root)
        .env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"))
        .spawn()
        .expect("the run starts");
    // The journal is the tripwire: item two cannot settle before item
    // one has, so seeing it settled means the kill lands mid-queue —
    // never on a guess about timing.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        let settled_two = read_queue_now(&journal(&root, "work"))
            .map(|journal| {
                journal
                    .items
                    .iter()
                    .any(|item| item.id.as_str() == "i2" && item.state == ItemState::Completed)
            })
            .unwrap_or(false);
        if settled_two {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "the run never reached its second item"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    child.kill().expect("the kill lands");
    let _ = child.wait();

    // The same command resumes: no new mode, no extra flag.
    let output = run_queue(&dir, &root, &file);
    assert!(
        output.status.success(),
        "the resumed run exits 0, stderr: {}",
        stderr_of(&output)
    );

    let journal = projection(&root, "work");
    assert_eq!(
        journal.runs.len(),
        2,
        "the resume opened a second run, not a second queue"
    );
    assert!(journal.runs[1].closed, "the resumed run closed");
    for item in &journal.items {
        assert_eq!(item.state, ItemState::Completed, "{}", item.id.as_str());
    }
    // Item one settled before the tripwire fired, so it has exactly
    // one start: the proof nothing settled is ever re-run.
    assert_eq!(
        starts_of(&root, "work", "i1"),
        1,
        "settled items are not restarted"
    );
    // Sequential order means at most one attempt could have been open
    // when the kill landed, so the whole queue holds at most nine
    // starts for eight items — whatever the exact timing was.
    let total_starts: usize = (1..=8)
        .map(|n| starts_of(&root, "work", &format!("i{n}")))
        .sum();
    assert!(
        total_starts <= 9,
        "at most one interrupted attempt was retried, got {total_starts}"
    );
    // And any retried attempt shows its history honestly: unknown
    // first, completed after.
    let mut unknowns = 0;
    for item in &journal.items {
        if item.attempts == 2 {
            unknowns += 1;
            let terminals: Vec<ItemState> = journal
                .records
                .iter()
                .filter_map(|record| match record {
                    QueueRecord::ItemSettled {
                        item: settled,
                        outcome,
                        ..
                    } if settled == &item.id => Some(match outcome {
                        queue::ItemOutcome::Completed => ItemState::Completed,
                        queue::ItemOutcome::Failed => ItemState::Failed,
                        queue::ItemOutcome::Unknown => ItemState::Unknown,
                    }),
                    _ => None,
                })
                .collect();
            assert_eq!(
                terminals,
                vec![ItemState::Unknown, ItemState::Completed],
                "{} was interrupted, then retried",
                item.id.as_str()
            );
        }
    }
    assert!(
        unknowns <= 1,
        "at most one attempt was interrupted, got {unknowns}"
    );
}

/// A lock-free read that tolerates the journal not existing yet: the
/// run creates it, and the poll must not fail before that.
fn read_queue_now(dir: &Path) -> Result<queue::QueueProjection, queue::QueueError> {
    if !dir.is_dir() {
        return Err(queue::QueueError::Invalid("not yet created"));
    }
    queue::read_queue(dir, &chat())
}

#[test]
fn an_edited_queue_file_is_refused() {
    let dir = scratch("edited");
    let root = dir.join("sess");
    let file = queue_file(&dir, "work.queue", &[("one", "first"), ("two", "second")]);
    let first = run_queue(&dir, &root, &file);
    assert!(
        first.status.success(),
        "the first run exits 0: {}",
        stderr_of(&first)
    );

    std::fs::write(&file, "one\tfirst\ntwo\tSECOND\n").expect("the file is edited");
    let second = run_queue(&dir, &root, &file);
    assert_eq!(second.status.code(), Some(2), "a changed file refuses");
    assert!(
        stderr_of(&second).contains("changed"),
        "the refusal names the change: {}",
        stderr_of(&second)
    );
    assert_eq!(starts_of(&root, "work", "one"), 1, "nothing new started");
}

#[test]
fn a_session_command_item_fails_without_aborting_the_queue() {
    let dir = scratch("command");
    let root = dir.join("sess");
    let file = queue_file(
        &dir,
        "work.queue",
        &[
            ("ok-one", "a normal task"),
            ("evil", "/fanout 1 hi"),
            ("ok-two", "another task"),
        ],
    );
    let output = run_queue(&dir, &root, &file);
    assert_eq!(output.status.code(), Some(1), "one failed item exits 1");
    let journal = projection(&root, "work");
    let states: std::collections::HashMap<&str, ItemState> = journal
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.state))
        .collect();
    assert_eq!(states["ok-one"], ItemState::Completed);
    assert_eq!(
        states["ok-two"],
        ItemState::Completed,
        "the queue continued past the refusal"
    );
    assert_eq!(states["evil"], ItemState::Failed);
    let evil = journal
        .items
        .iter()
        .find(|item| item.id.as_str() == "evil")
        .expect("evil projected");
    assert!(
        evil.last_reason.contains("not a session command"),
        "{}",
        evil.last_reason
    );
}

#[test]
fn a_malformed_queue_file_refuses_before_anything_runs() {
    let dir = scratch("malformed");
    let root = dir.join("sess");
    let file = queue_file(&dir, "work.queue", &[("one", "first"), ("one", "again")]);
    let output = run_queue(&dir, &root, &file);
    assert_eq!(output.status.code(), Some(2), "a bad file refuses");
    assert!(
        stderr_of(&output).contains("duplicate item id"),
        "{}",
        stderr_of(&output)
    );
    assert!(
        !root.join("queues").exists(),
        "a refused queue journals nothing, not even a directory"
    );
}

/// Both halves of the session-command refusal, and the whitespace in
/// between them.
///
/// The doc says a queue item whose task "is a *session command* (a
/// leading `/` or `!`)" is refused, because `exec_turn` forks on those
/// "and an item would run `/fanout` or a shell escape in the queue's own
/// session". The fixture behind that claim drives **only** the `/` half:
/// one item with task `/fanout 1 hi`. Nothing has ever put a `!` task in
/// a queue file, so half the rule and the whole `trim_start` in it were
/// unasserted — and the arms are two adjacent disjuncts, which is exactly
/// the shape a refactor drops one of.
///
/// What each half is worth differs, and the fixture says so rather than
/// implying the `!` arm is a fork hazard too. `exec_turn` forks only on
/// `/`; a `!` task would be submitted as ordinary turn text. So the `/`
/// arm is the dangerous one and the `!` arm keeps a shell-escape-shaped
/// string out of that session's turn stream entirely. Both are refusals
/// with the same message, and both are pinned here.
///
/// `trim_start` makes each arm *stricter* than the fork it defends: a
/// task of `"  /fanout 1 hi"` is refused even though `exec_turn` would
/// have submitted it as text. That is deliberate belt, not the load-
/// bearing part, and the fixture records it as an accepted refusal rather
/// than as a security claim.
#[test]
fn a_bang_or_padded_command_shaped_task_fails_without_aborting_the_queue() {
    let dir = scratch("bang-command");
    let root = dir.join("sess");
    let file = queue_file(
        &dir,
        "work.queue",
        &[
            ("ok-one", "a normal task"),
            ("escape", "!echo pwned"),
            ("padded", "  /fanout 1 hi"),
            ("spaced-bang", "  !echo pwned"),
            ("ok-two", "another task"),
        ],
    );
    let output = run_queue(&dir, &root, &file);
    assert_eq!(
        output.status.code(),
        Some(1),
        "three refused items exit 1 (a run with a failure), not 0 — and \
         not 2, which is the code for a file the queue itself refused"
    );
    let journal = projection(&root, "work");
    let state = |id: &str| {
        journal
            .items
            .iter()
            .find(|item| item.id.as_str() == id)
            .unwrap_or_else(|| panic!("{id} projected"))
            .state
    };
    assert_eq!(state("ok-one"), ItemState::Completed);
    assert_eq!(state("ok-two"), ItemState::Completed);
    // Note what a *tab* cannot do here: the queue file is tab-separated,
    // so a tab inside a task is a parse refusal of the whole file (exit 2,
    // nothing run) rather than an item failure. The whitespace this rule
    // can see is therefore spaces, which is what the two padded items use.
    for id in ["escape", "padded", "spaced-bang"] {
        assert_eq!(state(id), ItemState::Failed, "{id} is refused");
        let item = journal
            .items
            .iter()
            .find(|item| item.id.as_str() == id)
            .expect("item projected");
        assert!(
            item.last_reason.contains("not a session command"),
            "{id} names the rule it broke: {}",
            item.last_reason
        );
    }

    // The refusal is per item: the run kept going past all three, so a
    // queue with one hostile entry still does the work it was asked to
    // do. A blanket refusal would be the other failure mode, and it is
    // the one a "refuse the whole file" fix would introduce.
    assert!(
        journal
            .items
            .iter()
            .filter(|item| item.state == ItemState::Completed)
            .count()
            >= 2,
        "the queue is not abandoned: {:?}",
        journal.items
    );
}

// --- the event stream ---

#[test]
fn a_run_writes_its_events_as_one_json_object_per_line() {
    let dir = scratch("events");
    let root = dir.join("sess");
    let file = queue_file(
        &dir,
        "work.queue",
        &[("one", "first thing"), ("two", "second thing")],
    );
    let stream = dir.join("events.ndjson");
    let output = run_queue_with_events(&dir, &root, &file, &stream);
    assert!(
        output.status.success(),
        "a clean queue exits 0, stderr: {}",
        stderr_of(&output)
    );

    let text = std::fs::read_to_string(&stream).expect("the stream reads");
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(
        lines.len(),
        6,
        "open + two starts + two settles + close: {text}"
    );
    for line in &lines {
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "every line is one JSON object: {line}"
        );
        assert!(
            line.contains("\"schema\":\"eve/queue-events-v0\""),
            "every line names its schema: {line}"
        );
    }
    assert!(
        lines[0].contains("\"event\":\"run-opened\""),
        "the stream opens with the run: {text}"
    );
    assert!(
        lines[1].contains("\"event\":\"item-started\""),
        "then the first item starts: {text}"
    );
    assert!(
        lines
            .iter()
            .any(|line| line.contains("\"event\":\"item-settled\"")),
        "then an item settles: {text}"
    );
    assert!(
        lines
            .last()
            .expect("a last line")
            .contains("\"event\":\"run-closed\""),
        "the stream closes with the run: {text}"
    );

    // The stream is a view of the journal: the same records, the same
    // order, the same count.
    let records = projection(&root, "work").records;
    assert_eq!(lines.len(), records.len());
    for (line, record) in lines.iter().zip(records.iter()) {
        assert_eq!(
            line,
            &queue::record_to_json(record),
            "the stream and the journal must agree"
        );
    }
}

#[test]
fn the_stream_on_stdout_leaves_the_report_on_stderr() {
    let dir = scratch("events-stdout");
    let root = dir.join("sess");
    let file = queue_file(&dir, "work.queue", &[("one", "first thing")]);
    let output = run_queue_with_events(&dir, &root, &file, Path::new("-"));
    assert!(
        output.status.success(),
        "a clean queue exits 0, stderr: {}",
        stderr_of(&output)
    );
    let stdout = stdout_of(&output);
    for line in stdout.lines() {
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "stdout is pure NDJSON when the stream is on it: {line}"
        );
    }
    assert!(stdout.contains("\"event\":\"run-opened\""), "{stdout}");
    assert!(
        stderr_of(&output).contains("item one — completed"),
        "the human report moves to stderr: {}",
        stderr_of(&output)
    );
}

#[test]
fn a_refused_run_writes_no_stream_at_all() {
    let dir = scratch("events-refused");
    let root = dir.join("sess");
    // A queue file whose stem is not a usable name refuses before the
    // journal opens, so no stream file may exist afterwards.
    let file = queue_file(&dir, "has space.queue", &[("one", "first thing")]);
    let stream = dir.join("events.ndjson");
    let output = run_queue_with_events(&dir, &root, &file, &stream);
    assert!(!output.status.success(), "the bad stem refuses");
    assert!(
        !stream.exists(),
        "a refused run writes nothing: {}",
        stderr_of(&output)
    );
}

/// The stream carries the worker's own memory.
///
/// This is the number the operator needs: the resident bytes of the
/// tree that ran the item, so "which of my thirty workers is costing
/// the machine" is answerable from the stream rather than from a
/// process table read at the wrong moment.
#[test]
fn a_run_streams_the_workers_own_tree_memory() {
    let dir = scratch("events-memory");
    let root = dir.join("sess");
    let file = queue_file(
        &dir,
        "work.queue",
        &[("one", "first thing"), ("two", "second thing")],
    );
    let stream = dir.join("events.ndjson");
    let output = run_queue_with_events(&dir, &root, &file, &stream);
    assert!(
        output.status.success(),
        "a clean queue exits 0, stderr: {}",
        stderr_of(&output)
    );

    let text = std::fs::read_to_string(&stream).expect("the stream reads");
    let settled: Vec<&str> = text
        .lines()
        .filter(|line| line.contains("\"event\":\"item-settled\""))
        .collect();
    assert_eq!(settled.len(), 2, "two items settled: {text}");
    for line in settled {
        let resident: u64 = line
            .rsplit_once("\"rss_bytes\":")
            .expect("the settled line carries the tree's bytes")
            .1
            .trim_end_matches('}')
            .parse()
            .expect("the resident bytes are a number");
        assert!(resident > 0, "a real process has a size: {line}");
    }

    // The journal holds the same numbers: the stream is a view of it.
    for record in &projection(&root, "work").records {
        if let queue::QueueRecord::ItemSettled { rss_bytes, .. } = record {
            assert!(
                rss_bytes.expect("the settled item measured its tree") > 0,
                "the journal holds the same number"
            );
        }
    }
}

#[cfg(unix)]
fn slow_then_complete_provider() -> (
    String,
    mpsc::Receiver<()>,
    mpsc::Sender<()>,
    std::thread::JoinHandle<Result<(), String>>,
) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback provider");
    let address = listener.local_addr().expect("provider address");
    let (started_tx, started_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        let (mut first, _) = listener
            .accept()
            .map_err(|error| format!("accept first request: {error}"))?;
        first
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| error.to_string())?;
        read_queue_http_request(&first)?;
        first
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: 4096\r\n\r\n")
            .map_err(|error| format!("write slow head: {error}"))?;
        first
            .write_all(b"data: {\"choices\":[{\"delta\":{\"content\":\"slow partial\"}}]}\n\n")
            .map_err(|error| format!("write slow delta: {error}"))?;
        first.flush().map_err(|error| error.to_string())?;
        let _ = started_tx.send(());
        let _ = release_rx.recv_timeout(Duration::from_secs(20));
        drop(first);

        let (mut second, _) = listener
            .accept()
            .map_err(|error| format!("accept resumed request: {error}"))?;
        second
            .set_read_timeout(Some(Duration::from_secs(10)))
            .map_err(|error| error.to_string())?;
        read_queue_http_request(&second)?;
        let body = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"resumed answer\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2,\"total_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        );
        second
            .write_all(response.as_bytes())
            .map_err(|error| format!("write resumed response: {error}"))?;
        second.flush().map_err(|error| error.to_string())?;
        Ok(())
    });
    (format!("http://{address}"), started_rx, release_tx, handle)
}

#[cfg(unix)]
fn read_queue_http_request(stream: &TcpStream) -> Result<(), String> {
    let mut stream = stream;
    let mut request = Vec::new();
    let mut buffer = [0_u8; 4096];
    let header_end = loop {
        let count = stream
            .read(&mut buffer)
            .map_err(|error| format!("read request headers: {error}"))?;
        if count == 0 {
            return Err("request ended before headers".to_string());
        }
        request.extend_from_slice(&buffer[..count]);
        if let Some(position) = request.windows(4).position(|window| window == b"\r\n\r\n") {
            break position + 4;
        }
    };
    let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
    eprintln!(
        "provider request head: {}",
        headers.lines().next().unwrap_or("")
    );
    let content_length = headers
        .lines()
        .find_map(|line| line.strip_prefix("content-length:"))
        .and_then(|value| value.trim().parse::<usize>().ok())
        .ok_or_else(|| "request missing content-length".to_string())?;
    while request.len() < header_end + content_length {
        let count = stream
            .read(&mut buffer)
            .map_err(|error| format!("read request body: {error}"))?;
        if count == 0 {
            return Err("request ended before body".to_string());
        }
        request.extend_from_slice(&buffer[..count]);
    }
    Ok(())
}

#[cfg(unix)]
fn queue_provider_command(dir: &Path, root: &Path, file: &Path, endpoint: &str) -> Command {
    let mut command = Command::new(wisp());
    command
        .current_dir(dir)
        .arg("queue")
        .arg("run")
        .arg(file)
        .arg("--session-root")
        .arg(root)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap())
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
        .env("WISP_CREDENTIALS_FILE", dir.join("credentials"))
        .env("WISP_CONFIG_FILE", dir.join("config"))
        .env("WISP_TRUST_FILE", dir.join("trust"))
        .env("WISP_PROVIDER_MOCK_API_KEY", "loopback-key")
        .env("WISP_PROVIDER_MOCK_BASE_URL", endpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command
}

#[cfg(unix)]
#[test]
fn sigint_settles_the_inflight_item_unknown_then_a_later_run_resumes_pending_items() {
    let dir = scratch("sigint");
    let root = dir.join("sess");
    std::fs::write(
        dir.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let file = queue_file(
        &dir,
        "work.queue",
        &[("one", "first slow task"), ("two", "second task")],
    );
    let (endpoint, started, release, server) = slow_then_complete_provider();
    let mut child = queue_provider_command(&dir, &root, &file, &endpoint)
        .spawn()
        .expect("queue run spawns");
    started
        .recv_timeout(Duration::from_secs(20))
        .expect("the slow provider request reached the loopback server");
    rustix::process::kill_process(
        rustix::process::Pid::from_child(&child),
        rustix::process::Signal::INT,
    )
    .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait().unwrap().is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!(
                "queue run did not stop on SIGINT: {:?}",
                child.wait_with_output().unwrap()
            );
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    let output = child.wait_with_output().unwrap();
    let _ = release.send(());
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = stdout_of(&output);
    assert!(stdout.contains("item one — unknown"), "{stdout}");
    assert!(stdout.contains("item two — pending"), "{stdout}");
    assert!(
        stdout.contains(
            "queue work run-1: 0 completed, 0 failed, 1 unknown, 1 pending of 2 (stopped early)"
        ),
        "{stdout}"
    );
    let journal = projection(&root, "work");
    assert!(journal.runs[0].closed, "the stopped run closed");
    assert!(journal.runs[0].stopped, "the close records stopped");
    assert_eq!(journal.items[0].state, ItemState::Unknown);
    assert_eq!(journal.items[1].state, ItemState::Pending);
    assert_eq!(
        journal
            .records
            .iter()
            .filter(|record| matches!(record, QueueRecord::ItemSettled { .. }))
            .count(),
        1,
        "exactly one terminal was journaled for the interrupted attempt"
    );

    let resumed = queue_provider_command(&dir, &root, &file, &endpoint)
        .output()
        .expect("resumed queue run");
    server
        .join()
        .expect("provider thread")
        .expect("provider serves");
    assert_eq!(
        resumed.status.code(),
        Some(1),
        "the unknown item keeps the queue from claiming full success: {resumed:?}"
    );
    let resumed_stdout = stdout_of(&resumed);
    assert!(
        resumed_stdout.contains("item one — unknown"),
        "{resumed_stdout}"
    );
    assert!(
        resumed_stdout.contains("item two — completed"),
        "{resumed_stdout}"
    );
    let journal = projection(&root, "work");
    assert_eq!(journal.runs.len(), 2, "the resume opened run-2");
    assert!(journal.runs[1].closed);
    assert!(!journal.runs[1].stopped);
    assert_eq!(
        starts_of(&root, "work", "one"),
        1,
        "the unknown item is not restarted"
    );
    assert_eq!(
        starts_of(&root, "work", "two"),
        1,
        "the pending item ran once"
    );
    assert_eq!(journal.items[1].state, ItemState::Completed);
    assert_eq!(journal.items[0].state, ItemState::Unknown);
}

/// A worker lost after a journaled side effect is surfaced, not
/// replayed blind.
///
/// The provider emits one `fs/write` tool call and then hangs; the
/// call settles (the side effect is durable in the session journal),
/// the queue process is killed before the item's terminal lands, and
/// the resumed run settles the interrupted attempt Unknown with the
/// journaled effect named, skips it, finishes the rest of the queue,
/// and exits nonzero. Only `--retry-unknown` re-runs it.
/// The `fs/write` call in the fault fixture needs the shipped `wisp-fs`
/// companion, the same preflight the production loadout runs.
fn ensure_wisp_fs() {
    let profile_dir = PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
        .parent()
        .expect("wisp executable profile directory")
        .to_path_buf();
    if profile_dir.join("wisp-fs").is_file() {
        return;
    }
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let status = std::process::Command::new(cargo)
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--locked",
            "--offline",
            "--bins",
            "-p",
            "fs",
            "--target-dir",
        ])
        .arg(profile_dir.parent().expect("target directory"))
        .status()
        .expect("spawn sibling build");
    assert!(status.success(), "the wisp-fs companion builds");
}

fn find_side_effect(dir: &Path, root: &Path) -> String {
    let output = std::process::Command::new("find")
        .arg(dir)
        .arg(root)
        .arg("-name")
        .arg("side-effect.txt")
        .output();
    let found = match output {
        Ok(output) => String::from_utf8_lossy(&output.stdout).to_string(),
        Err(error) => format!("find failed: {error}"),
    };
    let hits = std::process::Command::new("grep")
        .arg("-r")
        .arg("malformed")
        .arg(root)
        .output()
        .map(|output| String::from_utf8_lossy(&output.stdout).to_string())
        .unwrap_or_default();
    format!("{found}{hits}")
}

#[cfg(unix)]
#[test]
fn worker_loss_after_a_journaled_side_effect_surfaces_the_effect_and_waits_for_retry() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use std::time::{Duration, Instant};

    ensure_wisp_fs();
    let dir = scratch("loss-after");
    let root = dir.join("sess");
    std::fs::write(
        dir.join("catalog-mock.json"),
        r#"{"ids":["mock-model"],"fetched_at":1,"source":"loopback"}"#,
    )
    .unwrap();
    let file = queue_file(
        &dir,
        "work.queue",
        &[
            ("one", "write the side effect file"),
            ("two", "finish the queue"),
        ],
    );
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback provider");
    let address = listener.local_addr().expect("provider address");
    let endpoint = format!("http://{address}");

    let release = Arc::new(AtomicBool::new(false));
    let release_server = Arc::clone(&release);
    let connections = Arc::new(AtomicU32::new(0));
    let _server = std::thread::spawn(move || {
        loop {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            let index = connections.fetch_add(1, Ordering::SeqCst);
            let release = Arc::clone(&release_server);
            std::thread::spawn(move || {
                let mut stream = stream;
                if let Err(error) = read_queue_http_request(&stream) {
                    eprintln!("provider read failed: {error}");
                    return;
                }
                if index == 0 {
                    let tool_args = r#"{"path":"side-effect.txt","content":"written"}"#;
                    let body = format!(
                        "data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{{\"index\":0,\"id\":\"call-side\",\"function\":{{\"name\":\"fs/write\",\"arguments\":__ARGS__}}}}]}}]}}]}}\n\ndata: {{\"choices\":[{{\"delta\":{{}},\"finish_reason\":\"tool_calls\"}}]}}\n\n"
                    )
                    .replace("__ARGS__", tool_args);
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(head.as_bytes());
                    let _ = stream.write_all(body.as_bytes());
                    eprintln!("provider sent tool body");
                    let _ = stream.flush();
                    let deadline = Instant::now() + Duration::from_secs(120);
                    while !release.load(Ordering::SeqCst) && Instant::now() < deadline {
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    return;
                }
                let deadline = Instant::now() + Duration::from_secs(120);
                while !release.load(Ordering::SeqCst) && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(10));
                }
                let text = "data: {\"choices\":[{\"delta\":{\"content\":\"recovered\"},\"finish_reason\":null}]}\n\ndata: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\ndata: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1,\"total_tokens\":2}}\n\ndata: [DONE]\n\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    text.len(),
                    text
                );
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
            });
        }
        Ok::<(), String>(())
    });
    let mut child = queue_provider_command(&dir, &root, &file, &endpoint)
        .spawn()
        .expect("queue run spawns");
    let deadline = Instant::now() + Duration::from_secs(20);
    while !dir.join("side-effect.txt").is_file() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let output = child.wait_with_output().unwrap_or_else(|error| {
                panic!("wait output: {error}");
            });
            panic!(
                "the side-effect call never reached the provider; stdout {} stderr {} find {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr),
                find_side_effect(&dir, &root)
            );
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    // The provider hangs before the turn's end, so the item's terminal
    // cannot land: once the side effect is on disk the worker is lost
    // while the attempt is still open and its effect journaled.
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if dir.join("side-effect.txt").is_file() {
            break;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            panic!("the side-effect call never ran");
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    child
        .kill()
        .expect("the worker is lost after the side effect");
    let _ = child.wait();
    let side_effect = std::fs::read_to_string(dir.join("side-effect.txt")).unwrap_or_default();
    assert_eq!(side_effect, "written", "the journaled side effect happened");

    // The resumed run surfaces the uncertain effect instead of retrying.
    let resumed = queue_provider_command(&dir, &root, &file, &endpoint)
        .output()
        .expect("resumed queue run");
    assert_eq!(
        resumed.status.code(),
        Some(1),
        "the uncertain item keeps the queue from claiming success: {:?}",
        resumed
    );
    let resumed_stdout = stdout_of(&resumed);
    assert!(
        resumed_stdout.contains("item one — unknown (uncertain effects: fs/write)"),
        "{resumed_stdout}"
    );
    assert!(
        resumed_stdout.contains("item two — completed"),
        "{resumed_stdout}"
    );
    let journal = projection(&root, "work");
    let one = journal
        .items
        .iter()
        .find(|item| item.id.as_str() == "one")
        .unwrap();
    assert_eq!(one.state, ItemState::Unknown);
    assert_eq!(one.effects, vec!["fs/write".to_string()]);
    assert_eq!(
        starts_of(&root, "work", "one"),
        1,
        "the uncertain item waits"
    );
    assert_eq!(starts_of(&root, "work", "two"), 1);

    // Only the explicit retry re-runs the uncertain item.
    let retried = queue_provider_command(&dir, &root, &file, &endpoint)
        .arg("--retry-unknown")
        .output()
        .expect("retry queue run");
    assert_eq!(
        retried.status.code(),
        Some(0),
        "the retried queue completes: {:?}",
        retried
    );
    let retried_stdout = stdout_of(&retried);
    assert!(
        retried_stdout.contains("item one — completed"),
        "{retried_stdout}"
    );
    let journal = projection(&root, "work");
    let one = journal
        .items
        .iter()
        .find(|item| item.id.as_str() == "one")
        .unwrap();
    assert_eq!(one.state, ItemState::Completed);
    assert_eq!(starts_of(&root, "work", "one"), 2);
    let outcomes: Vec<queue::ItemOutcome> = journal
        .records
        .iter()
        .filter_map(|record| match record {
            queue::QueueRecord::ItemSettled { item, outcome, .. } if item.as_str() == "one" => {
                Some(*outcome)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![queue::ItemOutcome::Unknown, queue::ItemOutcome::Completed],
        "the history keeps Unknown then Completed"
    );
    release.store(true, Ordering::SeqCst);
}
