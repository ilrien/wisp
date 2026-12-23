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
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};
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
