//! `wisp events` through the shipped binary.
//!
//! The command exists for a supervisor that watches many sessions at
//! once, so what matters is not that it prints something — it is that
//! what it prints is **exactly the journal**, in order, with nothing
//! added and nothing dropped. Every assertion here is against the
//! journal's own bytes, not against a golden string: the expected
//! lines are computed from the same contract the command reads, so
//! the test fails if the command changes what it means by an event,
//! not merely if it changes how it spells one.
//!
//! The headless run that produces the journal is the shipped
//! `wisp run --headless`, which uses a scripted provider: no network,
//! no credential, no model.
//!
//! The follow half (`--follow`) is the same stream, followed: the
//! journal is written while the follower is already watching, so the
//! assertions are about *timing* — that a line reaches the consumer
//! because the session journalled it, not because the follower
//! happened to start afterwards.

use corelib::journal::ReplayItem;
use corelib::quota::QuotaConfig;
use corelib::segments::{LockedSegmentWriter, SegmentConfig};
use corelib::writer::WriteMode;
use corelib::{
    encode_envelope, BranchId, EventEnvelope, EventKind, PluginId, SchemaVersion, Sequence,
    SessionId,
};
use frontend::events_json::event_to_json;
use frontend::headless::HeadlessRunner;
use looplib::SessionPhase;
use std::io::{BufRead, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::Duration;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

/// A private scratch directory per call.
fn scratch(name: &str) -> PathBuf {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let attempt = COUNTER.fetch_add(1, Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wisp-events-cli-{name}-{}-{attempt}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

/// One headless turn, journalled under `root`.
fn headless_run(cwd: &Path, root: &Path, session: &str) -> Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("run")
        .arg("--headless")
        .arg(root)
        .arg(session);
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    command.output().expect("wisp run --headless runs")
}

/// The stream, read the way a supervisor reads it.
fn events(cwd: &Path, root: &Path, session: &str, extra: &[&str]) -> Output {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("events")
        .arg("--dir")
        .arg(root)
        .arg("--session")
        .arg(session)
        .args(extra);
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    command.output().expect("wisp events runs")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The journal's own record count, read without the frontend.
fn journal_records(root: &Path, session: &SessionId) -> usize {
    let mut count = 0usize;
    corelib::segments::replay_session_dir(&root.join("segments"), session, |item| {
        if let ReplayItem::Record(_) = item {
            count += 1;
        }
        true
    })
    .expect("the journal reads");
    count
}

/// The lines a consumer would get from the contract's own projection.
fn contract_events(root: &Path, session: &SessionId) -> Vec<frontend::FrontendEvent> {
    let runner = HeadlessRunner::open(&root.join("segments"), session.clone(), "wisp-events-test")
        .expect("the session opens");
    runner.replay(None).expect("the session replays").events
}

fn contract_lines(root: &Path, session: &SessionId) -> Vec<String> {
    contract_events(root, session)
        .iter()
        .map(event_to_json)
        .collect()
}

fn phase_event(session: &SessionId, sequence: u64, phase: SessionPhase) -> EventEnvelope {
    let mut payload = looplib::SESSION_PHASE_SCHEMA.as_bytes().to_vec();
    payload.push(b'\n');
    payload.extend_from_slice(&phase.encode_payload());
    EventEnvelope {
        session: session.clone(),
        branch: BranchId::new("b").expect("a usable branch"),
        sequence: Sequence::new(sequence).expect("a usable sequence"),
        parent: if sequence > 1 {
            Some(Sequence::new(sequence - 1).expect("a usable sequence"))
        } else {
            None
        },
        kind: EventKind::Custom,
        call: None,
        plugin: Some(PluginId::new(looplib::LOOP_PLUGIN).expect("loop plugin id")),
        schema: SchemaVersion::V0,
        payload,
    }
}

#[test]
fn a_headless_run_reads_back_as_one_json_object_per_line() {
    let dir = scratch("read-back");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let run = headless_run(&dir, &root, "s-test");
    assert!(
        run.status.success(),
        "the headless run exits 0, stderr: {}",
        stderr_of(&run)
    );

    let output = events(&dir, &root, "s-test", &[]);
    assert!(
        output.status.success(),
        "the stream exits 0, stderr: {}",
        stderr_of(&output)
    );
    let text = stdout_of(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert!(!lines.is_empty(), "the run journalled something: {text}");
    for line in &lines {
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "every line is one JSON object: {line}"
        );
        assert!(
            line.contains("\"schema\":\"eve/session-events-v0\""),
            "every line names its schema: {line}"
        );
        assert!(
            !line.contains('\n') && !line.contains('\t'),
            "a line never breaks: {line}"
        );
    }

    // The stream is the contract's projection, byte for byte: the
    // command adds nothing and drops nothing.
    let session = SessionId::new("s-test").expect("a usable id");
    assert_eq!(
        lines,
        contract_lines(&root, &session),
        "the stream is the contract's projection, exactly"
    );

    // And the stream is a view of the journal: one line per record.
    assert_eq!(
        lines.len(),
        journal_records(&root, &session),
        "one line per journalled record"
    );
    let phases: Vec<SessionPhase> = contract_events(&root, &session)
        .iter()
        .filter_map(|event| SessionPhase::parse_payload(&event.payload))
        .collect();
    assert_eq!(
        phases,
        [SessionPhase::Running, SessionPhase::Done],
        "the headless run's versioned lifecycle facts are in the stream"
    );
}

#[test]
fn the_stream_holds_only_what_comes_after_the_sequence_it_is_given() {
    let dir = scratch("after");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let run = headless_run(&dir, &root, "s-test");
    assert!(
        run.status.success(),
        "the headless run exits 0, stderr: {}",
        stderr_of(&run)
    );

    let whole = stdout_of(&events(&dir, &root, "s-test", &[]));
    let whole: Vec<&str> = whole.lines().collect();
    assert!(whole.len() >= 3, "the run journalled a few events");

    // The resync point: everything after the given sequence, and
    // nothing at or before it.
    let output = events(&dir, &root, "s-test", &["--after", "2"]);
    assert!(
        output.status.success(),
        "the stream exits 0, stderr: {}",
        stderr_of(&output)
    );
    let tail = stdout_of(&output);
    let tail: Vec<&str> = tail.lines().collect();
    assert_eq!(
        tail.len(),
        whole.len() - 2,
        "the tail is the whole minus its first two: {tail:?}"
    );
    assert_eq!(tail, &whole[2..], "the tail is the rest, in order");

    // A cursor past the end is an empty stream, not an error: the
    // supervisor has already seen everything.
    let output = events(&dir, &root, "s-test", &["--after", "999"]);
    assert!(
        output.status.success(),
        "a cursor past the end exits 0, stderr: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output), "", "and it says nothing");

    // A cursor of zero is refused: sequence zero is reserved, so it
    // cannot mean "from the beginning".
    let output = events(&dir, &root, "s-test", &["--after", "0"]);
    assert_eq!(output.status.code(), Some(2), "a zero cursor refuses");
}

#[test]
fn a_root_that_never_ran_is_an_empty_stream_and_stays_empty() {
    let dir = scratch("never-ran");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");

    let output = events(&dir, &root, "s-test", &[]);
    assert!(
        output.status.success(),
        "a root that never ran exits 0, stderr: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output), "", "and it says nothing");
    // Not a silent empty success: the note names the root that is
    // empty, so an operator can see which one has not started.
    assert!(
        stderr_of(&output).contains("sess"),
        "the note names the root: {}",
        stderr_of(&output)
    );

    // And reading created nothing: no journal, no segments directory.
    let entries: Vec<String> = std::fs::read_dir(&root)
        .expect("the root reads")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    assert!(
        entries.is_empty(),
        "reading wrote nothing into the root: {entries:?}"
    );
}

#[test]
fn a_refused_read_reads_nothing() {
    let dir = scratch("refused");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");

    // No session: the id is the operator's to state, so a missing one
    // is a refusal, not a guess.
    let output = events(&dir, &root, "s-test", &[]);
    assert!(output.status.success());

    let mut command = Command::new(wisp());
    command
        .current_dir(&dir)
        .arg("events")
        .arg("--dir")
        .arg(&root);
    command.env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"));
    let output = command.output().expect("wisp events runs");
    assert_eq!(output.status.code(), Some(2), "a missing session refuses");
    assert!(
        stderr_of(&output).contains("--session is required"),
        "the refusal says what is missing: {}",
        stderr_of(&output)
    );
    assert_eq!(stdout_of(&output), "", "a refusal writes no stream");

    // A session id the contract would refuse is refused here too: the
    // contract refuses a quote or a backslash, not a space.
    let output = events(&dir, &root, "bad\"id", &[]);
    assert_eq!(output.status.code(), Some(2), "a bad session id refuses");
    assert_eq!(stdout_of(&output), "", "a refusal writes no stream");
}

// ---------------------------------------------------------------------------
// The follow half: the same stream, followed.
// ---------------------------------------------------------------------------

/// How long a follower may take to print a line the journal already
/// holds. Long enough for a loaded machine, short enough that a
/// broken follower fails the test instead of hanging it.
const FOLLOW_WAIT: Duration = Duration::from_secs(20);

/// A follower running as a child process, with its stdout collected
/// line by line as it prints them.
struct Follower {
    child: Child,
    lines: Receiver<String>,
    stderr: Receiver<String>,
}

impl Follower {
    /// The next line the follower prints, or `None` if it printed
    /// nothing within `wait`.
    fn next_line(&self, wait: Duration) -> Option<String> {
        match self.lines.recv_timeout(wait) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// Interrupts the follower and waits for it to end.
    ///
    /// The interrupt is the documented stop condition: the stream has
    /// no "session ended" event, so Ctrl-C is how a follow ends. The
    /// workspace `unsafe_code = "forbid"` lint stops the test from
    /// calling `libc::kill` directly, so the signal is delivered by a
    /// one-shot shell child and the test process stays a clean
    /// observer.
    fn interrupt(&mut self) -> std::process::ExitStatus {
        #[cfg(unix)]
        {
            let target = self.child.id();
            Command::new("sh")
                .arg("-c")
                .arg(format!("kill -INT {target}"))
                .status()
                .expect("kill -INT runs");
        }
        self.child.wait().expect("the follower ends")
    }

    /// The follower's stderr, read once it has ended.
    fn stderr_text(&self) -> String {
        self.stderr
            .recv_timeout(Duration::from_secs(10))
            .unwrap_or_default()
    }
}

/// Spawns `wisp events --follow` with a short poll interval, and
/// collects its stdout and stderr on their own threads so a test can
/// read a line the moment it is printed.
fn spawn_follower(cwd: &Path, root: &Path, session: &str, extra: &[&str]) -> Follower {
    let mut command = Command::new(wisp());
    command
        .current_dir(cwd)
        .arg("events")
        .arg("--dir")
        .arg(root)
        .arg("--session")
        .arg(session)
        .args(extra)
        .arg("--follow")
        .arg("--poll-ms")
        .arg("20")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    command.env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"));
    let mut child = command.spawn().expect("wisp events --follow spawns");
    let stdout_pipe = child.stdout.take().expect("piped stdout");
    let stderr_pipe = child.stderr.take().expect("piped stderr");
    let (lines_tx, lines) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout_pipe).lines() {
            let Ok(line) = line else {
                break;
            };
            if lines_tx.send(line).is_err() {
                break;
            }
        }
    });
    let (stderr_tx, stderr) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if std::io::BufReader::new(stderr_pipe)
            .read_to_string(&mut text)
            .is_ok()
        {
            let _ = stderr_tx.send(text);
        }
    });
    Follower {
        child,
        lines,
        stderr,
    }
}

/// Opens the session's journal the way the session itself does, so a
/// test can journal records while a follower is watching.
fn journal(root: &Path, session: &SessionId) -> LockedSegmentWriter {
    LockedSegmentWriter::create_or_recover_with_quota(
        &root.join("segments"),
        session.clone(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: 1 << 20,
        },
    )
    .expect("the writer opens")
    .0
}

/// One journalled message.
fn message(session: &SessionId, seq: u64, text: &str) -> EventEnvelope {
    EventEnvelope {
        session: session.clone(),
        branch: BranchId::new("b").expect("a usable branch"),
        sequence: Sequence::new(seq).expect("a usable sequence"),
        parent: if seq > 1 {
            Some(Sequence::new(seq - 1).expect("a usable sequence"))
        } else {
            None
        },
        kind: EventKind::Message,
        call: None,
        plugin: None,
        schema: SchemaVersion::V0,
        payload: text.as_bytes().to_vec(),
    }
}

/// The live half: a follower already watching a session prints what
/// that session journals, while it runs.
#[test]
fn a_follower_prints_what_the_session_journals_while_it_watches() {
    let dir = scratch("follow");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let session = SessionId::new("s-follow").expect("a usable id");

    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);

    // The session journals while the follower is already watching.
    let mut writer = journal(&root, &session);
    for (index, text) in ["one", "two", "three"].iter().enumerate() {
        let event = message(&session, index as u64 + 1, text);
        writer
            .append(&encode_envelope(&event).into_bytes())
            .expect("append works");
    }
    drop(writer);

    let mut lines = Vec::new();
    while lines.len() < 3 {
        match follower.next_line(FOLLOW_WAIT) {
            Some(line) => lines.push(line),
            None => break,
        }
    }
    let expected = contract_lines(&root, &session);
    if lines != expected {
        // A failing follower is usually a follower that died, and its
        // reason is on stderr — which is only readable once the child
        // ends. Interrupting here is what makes the failure name its
        // cause instead of an empty list.
        let _ = follower.interrupt();
        panic!(
            "the follower prints the journal, in order, as it is journalled\n\
             stdout: {lines:?}\n\
             stderr: {:?}",
            follower.stderr_text()
        );
    }

    // And the interrupt ends it: the stream has no "session ended"
    // event, so Ctrl-C is the stop condition.
    let status = follower.interrupt();
    assert!(status.success(), "the follower exits 0 on the interrupt");
}

/// The live reader exposes versioned session phases as durable custom
/// facts, in journal order; `--after` can resume from any phase.
#[test]
fn a_follower_streams_and_replays_versioned_session_phases() {
    let dir = scratch("follow-phases");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let session = SessionId::new("s-follow").expect("a usable id");
    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);
    let phases = [
        SessionPhase::Running,
        SessionPhase::WaitingForHuman,
        SessionPhase::Done,
        SessionPhase::Failed,
    ];
    let mut writer = journal(&root, &session);
    for (index, phase) in phases.iter().enumerate() {
        let event = phase_event(&session, index as u64 + 1, *phase);
        writer
            .append(&encode_envelope(&event).into_bytes())
            .expect("append phase");
        writer
            .commit()
            .expect("phase is durable before the next transition");
    }
    drop(writer);

    let mut lines = Vec::new();
    while lines.len() < phases.len() {
        match follower.next_line(FOLLOW_WAIT) {
            Some(line) => lines.push(line),
            None => break,
        }
    }
    let replayed = contract_events(&root, &session);
    let observed: Vec<(u64, SessionPhase)> = replayed
        .iter()
        .filter_map(|event| {
            SessionPhase::parse_payload(&event.payload).map(|phase| (event.sequence, phase))
        })
        .collect();
    assert_eq!(
        observed,
        phases
            .iter()
            .enumerate()
            .map(|(index, phase)| (index as u64 + 1, *phase))
            .collect::<Vec<_>>(),
        "the v1 payload is recognizable and ordered"
    );
    assert_eq!(
        lines,
        replayed.iter().map(event_to_json).collect::<Vec<_>>(),
        "--follow exposes every durable phase as the ordinary event projection"
    );

    let after = events(&dir, &root, "s-follow", &["--after", "1"]);
    assert!(
        after.status.success(),
        "phase replay succeeds: {}",
        stderr_of(&after)
    );
    assert_eq!(
        stdout_of(&after).lines().collect::<Vec<_>>(),
        lines[1..].iter().map(String::as_str).collect::<Vec<_>>(),
        "--after resumes after the RUNNING fact without losing later phases"
    );
    assert!(follower.interrupt().success(), "the follower exits cleanly");
}

/// A follower attached before the session it watches exists waits for
/// it, the way `tail -f` waits for a file to appear.
#[test]
fn a_follower_waits_for_a_root_that_has_not_started() {
    let dir = scratch("follow-wait");
    let root = dir.join("sess");
    // The root does not exist yet.
    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);

    std::thread::sleep(Duration::from_millis(300));
    assert!(
        follower
            .child
            .try_wait()
            .expect("the follower is alive")
            .is_none(),
        "the follower waits for a root that has not started"
    );

    let status = follower.interrupt();
    assert!(status.success(), "the follower exits 0 on the interrupt");
    let stderr = follower.stderr_text();
    assert!(
        stderr.contains("waiting for"),
        "the follower says what it waits for: {stderr}"
    );
}

/// The resync point applies to the live half too: a follower that
/// already holds a prefix prints only what comes after it.
#[test]
fn a_follower_resumes_from_the_sequence_it_is_given() {
    let dir = scratch("follow-after");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let session = SessionId::new("s-follow").expect("a usable id");
    let mut writer = journal(&root, &session);
    for (index, text) in ["one", "two", "three", "four"].iter().enumerate() {
        let event = message(&session, index as u64 + 1, text);
        writer
            .append(&encode_envelope(&event).into_bytes())
            .expect("append works");
    }
    drop(writer);

    let mut follower = spawn_follower(&dir, &root, "s-follow", &["--after", "2"]);
    let mut lines = Vec::new();
    while lines.len() < 2 {
        match follower.next_line(FOLLOW_WAIT) {
            Some(line) => lines.push(line),
            None => break,
        }
    }
    let whole = contract_lines(&root, &session);
    assert_eq!(lines, whole[2..].to_vec(), "the tail is the rest, in order");
    assert_eq!(lines.len(), 2, "the tail is what comes after the cursor");
    assert!(
        lines.iter().all(|line| !line.contains("\"sequence\":1,")),
        "nothing at or below the cursor is printed: {lines:?}"
    );

    follower.interrupt();
}

/// A follower on a root that never ran does not invent a journal and
/// does not exit on its own: it waits, and it creates nothing.
#[test]
fn a_follower_creates_nothing_and_says_nothing() {
    let dir = scratch("follow-empty");
    let root = dir.join("sess");
    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);

    std::thread::sleep(Duration::from_millis(300));
    assert!(
        follower.next_line(Duration::from_millis(100)).is_none(),
        "a follower with nothing to say says nothing on stdout"
    );

    let status = follower.interrupt();
    assert!(status.success(), "the follower exits 0 on the interrupt");

    assert!(
        !root.exists(),
        "watching a root creates nothing: {:?}",
        std::fs::read_dir(dir)
            .expect("the parent reads")
            .map(|entry| entry.expect("an entry").file_name())
            .collect::<Vec<_>>()
    );
}

/// A torn head is not a failure: the writer's tail may still be
/// moving, so the follower waits for the repair and reads the journal
/// once it is whole again.
#[test]
fn a_follower_waits_for_a_torn_head_and_reads_the_repaired_journal() {
    let dir = scratch("follow-torn");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let session = SessionId::new("s-follow").expect("a usable id");
    let mut writer = journal(&root, &session);
    writer
        .append(&encode_envelope(&message(&session, 1, "one")).into_bytes())
        .expect("append works");
    drop(writer);

    // The writer dies mid-frame: the head is torn.
    {
        use std::io::Write;
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(root.join("segments").join("seg-000001.wispj"))
            .expect("the segment opens");
        file.write_all(b"\x00\x00\x00\x10truncated!!")
            .expect("the tear is written");
        file.sync_all().expect("the tear is durable");
    }

    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);
    std::thread::sleep(Duration::from_millis(300));
    assert!(
        follower
            .child
            .try_wait()
            .expect("the follower is alive")
            .is_none(),
        "a torn head does not end the follow"
    );

    // The writer repairs the tail, and the journal reads again.
    let writer = journal(&root, &session);
    drop(writer);

    // The repaired journal carries a recovery notice before its
    // records, so the follower prints the notice and then the record.
    let expected = contract_lines(&root, &session);
    assert!(
        expected.len() >= 2,
        "the repair is visible as a notice: {expected:?}"
    );
    let mut lines = Vec::new();
    while lines.len() < expected.len() {
        match follower.next_line(FOLLOW_WAIT) {
            Some(line) => lines.push(line),
            None => break,
        }
    }
    assert_eq!(
        lines, expected,
        "the follower reads the repaired journal, notice and all"
    );

    let status = follower.interrupt();
    assert!(status.success(), "the follower exits 0 on the interrupt");
    let stderr = follower.stderr_text();
    assert!(
        stderr.contains("torn"),
        "the follower says why it is waiting: {stderr}"
    );
}

/// The bounded page is not the end: a follower pages through a session
/// that holds more events than one page holds.
///
/// This is the guard for the paging bug: the follower skips the read
/// when the journal's shape has not moved, so a page that was cut
/// short by the bound — not by the journal — has to force the next
/// read, or the rest of the session would never arrive.
#[test]
fn a_follower_pages_through_a_session_longer_than_one_page() {
    let dir = scratch("follow-page");
    let root = dir.join("sess");
    std::fs::create_dir_all(&root).expect("the root exists");
    let session = SessionId::new("s-follow").expect("a usable id");

    // A relaxed writer, so four thousand appends cost one flush
    // instead of four thousand durable ones: the fixture is about the
    // reader's paging, not about the writer's durability.
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &root.join("segments"),
        session.clone(),
        WriteMode::Relaxed(corelib::writer::RelaxedLimits {
            max_bytes: 1 << 20,
            max_records: 1 << 20,
        }),
        SegmentConfig {
            max_segment_bytes: 8 << 20,
        },
        QuotaConfig {
            budget_bytes: 8 << 20,
        },
    )
    .expect("the writer opens");
    let total = frontend::MAX_REPLAY_EVENTS + 1;
    for index in 0..total {
        let event = message(&session, index as u64 + 1, "x");
        writer
            .append(&encode_envelope(&event).into_bytes())
            .expect("append works");
    }
    writer.commit().expect("the journal commits");
    drop(writer);

    let mut follower = spawn_follower(&dir, &root, "s-follow", &[]);
    let mut lines = Vec::new();
    while lines.len() < total {
        match follower.next_line(FOLLOW_WAIT) {
            Some(line) => lines.push(line),
            None => break,
        }
    }
    assert_eq!(
        lines.len(),
        total,
        "the follower pages past the bound: {} of {total}",
        lines.len()
    );
    assert!(
        lines[0].contains("\"sequence\":1,"),
        "the first line is the first event: {}",
        lines[0]
    );
    assert!(
        lines[total - 1].contains(&format!("\"sequence\":{total},")),
        "the last line is the last event: {}",
        lines[total - 1]
    );

    follower.interrupt();
}

/// A consumer that goes away ends the stream cleanly.
///
/// Rust ignores SIGPIPE, so a write to a closed stdout fails with
/// EPIPE and `println!` panics: a supervisor that piped `wisp events`
/// into `head` or `jq -e` saw a panic and exit 101 instead of the
/// documented clean exit, and the JSONL stream stopped mid-line.
#[test]
fn a_closed_consumer_ends_the_event_stream_cleanly() {
    let dir = scratch("closed-consumer");
    let root = dir.join("root");
    let run = headless_run(&dir, &root, "s-pipe");
    assert!(
        run.status.success() || !run.stderr.is_empty(),
        "the headless run produced a session to read: {:?}",
        run.stderr
    );
    let mut command = Command::new(wisp());
    command
        .current_dir(&dir)
        .arg("events")
        .arg("--dir")
        .arg(&root)
        .arg("--session")
        .arg("s-pipe");
    command.env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"));
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("wisp events runs");
    // The consumer goes away before the stream can be read: the pipe
    // has no reader, so the next write fails with EPIPE.
    drop(child.stdout.take());
    let status = child.wait().expect("wisp events exits");
    assert!(
        status.success(),
        "a consumer that went away ends the stream with a clean exit: {status:?}"
    );
}
