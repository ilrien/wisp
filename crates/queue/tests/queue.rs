//! The durable queue contract, proved against the journal.
//!
//! Every case here runs the shipped path: [`QueueRun`] journals typed
//! records onto a locked segment writer, and [`read_queue`] replays them
//! back lock-free. A kill is modelled exactly the way one is durable —
//! records committed before the death stay, the run's close never lands
//! — by panicking the fake runner between items and catching it at the
//! test boundary, so the journal state after the catch is the journal
//! state a `SIGKILL` would have left. The binary test adds the real
//! signal on top.
use corelib::{BranchId, SessionId};
use queue::{
    ItemDone, ItemId, ItemOutcome, ItemRunner, ItemState, JournalConfig, Queue, QueueError,
    QueueRecord, QueueRun, RunId, RunPolicy, StopFlag, MAX_ITEMS, MAX_QUEUE_BYTES, MAX_TASK_BYTES,
    QUEUE_SCHEMA,
};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

fn session() -> SessionId {
    SessionId::new("chat").expect("static id")
}

fn branch() -> BranchId {
    BranchId::new("b").expect("static branch")
}

/// A queue root, unique per test and per process. Journal bytes land
/// under it, so the quota walk and the lock paths are the real ones.
fn root(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-queue-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock after epoch")
            .as_nanos()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("queue test root");
    path
}

fn journal(root: &Path, name: &str) -> PathBuf {
    root.join("queues").join(name)
}

/// A queue name that satisfies the byte rule but names the queues
/// directory itself or its parent must refuse: the name is joined
/// under `<root>/queues`, so `.` and `..` would journal outside it.
#[test]
fn dot_names_are_not_queue_names() {
    assert!(!queue::valid_queue_name("."));
    assert!(!queue::valid_queue_name(".."));
    assert!(queue::valid_queue_name("..."));
    assert!(queue::valid_queue_name("fix.queue"));
    assert!(Queue::parse(".", b"a\ttask\n").is_err());
    assert!(Queue::parse("..", b"a\ttask\n").is_err());
}

fn queue_of(bytes: &[u8]) -> Queue {
    Queue::parse("probe", bytes).expect("the fixture queue parses")
}

fn three_items() -> Queue {
    queue_of(b"one\tfirst task\ntwo\tsecond task\nthree\tthird task\n")
}

/// A runner with a script: which items complete, which fail, and where
/// the process "dies". A panic in `run_item` is the test's kill: it
/// unwinds through [`QueueRun::run`] without a `RunClosed`, exactly the
/// journal state a signal would leave, and the test catches it at the
/// boundary.
#[derive(Debug, Default)]
struct Script {
    fail: Vec<String>,
    die_on: Vec<String>,
    calls: Vec<String>,
    cursor: u64,
}

impl Script {
    fn failing(names: &[&str]) -> Self {
        Self {
            fail: names.iter().map(|name| name.to_string()).collect(),
            ..Self::default()
        }
    }

    fn dying_on(names: &[&str]) -> Self {
        Self {
            die_on: names.iter().map(|name| name.to_string()).collect(),
            ..Self::default()
        }
    }
}

impl ItemRunner for Script {
    fn run_item(&mut self, item: &queue::WorkItem, _run: &RunId) -> Result<ItemDone, String> {
        self.calls.push(item.id.as_str().to_string());
        self.cursor += 1;
        if self.die_on.iter().any(|name| name == item.id.as_str()) {
            panic!("the driver died on {}", item.id.as_str());
        }
        if self.fail.iter().any(|name| name == item.id.as_str()) {
            return Err(format!("{} refused", item.id.as_str()));
        }
        Ok(ItemDone::new(format!("did {}", item.id.as_str()), 7))
    }

    fn cursor(&self) -> Option<u64> {
        Some(self.cursor)
    }
}

fn run_journal(
    dir: &Path,
    queue: &Queue,
    script: &mut impl ItemRunner,
    stop: &StopFlag,
) -> Result<queue::RunReport, QueueError> {
    let run = QueueRun::open(dir, session(), branch(), JournalConfig::default(), queue)?;
    run.run(queue, RunPolicy::Allow, stop, script)
}

fn starts_for(dir: &Path, name: &str, item: &str) -> usize {
    let projection = queue::read_queue(&journal(dir, name), &session()).expect("the journal reads");
    projection
        .records
        .iter()
        .filter(|record| {
            matches!(record, QueueRecord::ItemStarted { item: started, .. } if started.as_str() == item)
        })
        .count()
}

#[test]
fn items_run_in_order_and_each_attempt_gets_one_terminal() {
    let dir = root("order");
    let queue = three_items();
    let mut script = Script::default();
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the run succeeds");
    assert_eq!(script.calls, vec!["one", "two", "three"]);
    assert_eq!(report.started, 3);
    assert_eq!(
        (
            report.completed,
            report.failed,
            report.unknown,
            report.pending
        ),
        (3, 0, 0, 0)
    );
    assert!(!report.stopped);

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert_eq!(projection.name, "probe");
    assert_eq!(
        projection.records.len(),
        8,
        "open + 3 starts + 3 settles + close"
    );
    for item in &projection.items {
        assert_eq!(item.attempts, 1, "{} ran once", item.id.as_str());
        assert_eq!(item.state, ItemState::Completed);
    }
    assert_eq!(projection.runs.len(), 1);
    assert!(projection.runs[0].closed);
    assert_eq!(projection.runs[0].run.as_str(), report.run.as_str());
}

#[test]
fn a_failed_item_does_not_abort_the_queue() {
    let dir = root("failure");
    let queue = three_items();
    let mut script = Script::failing(&["two"]);
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the run itself succeeds");
    assert_eq!(script.calls, vec!["one", "two", "three"]);
    assert_eq!(
        (
            report.completed,
            report.failed,
            report.unknown,
            report.pending
        ),
        (2, 1, 0, 0)
    );

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let states: HashMap<&str, ItemState> = projection
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.state))
        .collect();
    assert_eq!(states["one"], ItemState::Completed);
    assert_eq!(states["two"], ItemState::Failed);
    assert_eq!(states["three"], ItemState::Completed);
    assert_eq!(
        projection
            .items
            .iter()
            .find(|item| item.id.as_str() == "two")
            .expect("two projected")
            .last_reason,
        "two refused"
    );
}

#[test]
fn a_kill_between_items_is_continued_not_restarted() {
    let dir = root("resume");
    let queue = three_items();
    // The first run dies while turning the second item: its start is
    // durable, its terminal never lands, and no close is journaled.
    let mut dying = Script::dying_on(&["two"]);
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_journal(
            &journal(&dir, "probe"),
            &queue,
            &mut dying,
            &StopFlag::new(),
        )
    }));
    assert!(outcome.is_err(), "the kill unwinds through the run");
    drop(outcome);

    let mid = queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert_eq!(mid.runs.len(), 1);
    assert!(!mid.runs[0].closed, "the killed run never closed");
    let states: HashMap<&str, ItemState> = mid
        .items
        .iter()
        .map(|item| (item.id.as_str(), item.state))
        .collect();
    assert_eq!(states["one"], ItemState::Completed);
    assert_eq!(states["two"], ItemState::Interrupted);
    assert_eq!(states["three"], ItemState::Pending);

    // The resumed run settles the interrupted attempt as unknown, then
    // re-runs only what is outstanding: no second start for `one`.
    let mut alive = Script::default();
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut alive,
        &StopFlag::new(),
    )
    .expect("the resumed run succeeds");
    assert_eq!(
        alive.calls,
        vec!["two", "three"],
        "settled items are not re-run"
    );
    assert_eq!(report.started, 2);
    assert_eq!(
        (
            report.completed,
            report.failed,
            report.unknown,
            report.pending
        ),
        (3, 0, 0, 0)
    );

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert_eq!(projection.runs.len(), 2);
    assert_eq!(
        starts_for(&dir, "probe", "one"),
        1,
        "one was never restarted"
    );
    assert_eq!(starts_for(&dir, "probe", "two"), 2, "two was retried once");
    let two_attempts: Vec<&QueueRecord> = projection
        .records
        .iter()
        .filter(|record| {
            matches!(
                record,
                QueueRecord::ItemSettled { item, .. } if item.as_str() == "two"
            )
        })
        .collect();
    assert_eq!(two_attempts.len(), 2);
    assert!(
        matches!(
            two_attempts[0],
            QueueRecord::ItemSettled {
                outcome: ItemOutcome::Unknown,
                ..
            }
        ),
        "the interrupted attempt reads unknown, never a fabricated result"
    );
    assert!(
        matches!(
            two_attempts[1],
            QueueRecord::ItemSettled {
                outcome: ItemOutcome::Completed,
                ..
            }
        ),
        "the retry completes"
    );
}

#[test]
fn a_second_resume_is_idempotent() {
    let dir = root("idempotent");
    let queue = three_items();
    let mut first = Script::default();
    run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut first,
        &StopFlag::new(),
    )
    .expect("the first run succeeds");
    let mut second = Script::default();
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut second,
        &StopFlag::new(),
    )
    .expect("the second run succeeds");
    assert!(second.calls.is_empty(), "nothing is re-run");
    assert_eq!(report.started, 0);
    assert_eq!(report.pending, 0);
}

#[test]
fn a_changed_file_is_refused_rather_than_resumed() {
    let dir = root("changed");
    let before = three_items();
    let mut script = Script::default();
    run_journal(
        &journal(&dir, "probe"),
        &before,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the first run succeeds");
    let after = queue_of(b"one\tfirst task\ntwo\tSECOND task\nthree\tthird task\n");
    assert_ne!(before.digest, after.digest);
    // The refusal happens at open, before any runner could be built:
    // nothing runs, and the journal keeps the old run's records.
    match QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &after,
    ) {
        Err(QueueError::DigestChanged { .. }) => {}
        other => panic!("a changed file must be refused, got {other:?}"),
    }
    assert_eq!(
        starts_for(&dir, "probe", "one"),
        1,
        "no new attempt started"
    );
}

#[test]
fn a_refused_queue_writes_no_journal() {
    let dir = root("refused");
    let target = journal(&dir, "probe");
    assert!(Queue::parse("probe", b"one\tfirst\none\tsecond\n").is_err());
    assert!(!target.exists(), "a refused queue writes nothing");
}

#[test]
fn a_stopped_run_closes_early_and_leaves_the_rest_pending() {
    let dir = root("stopped");
    let queue = three_items();
    let stop = StopFlag::new();
    stop.raise();
    let mut script = Script::default();
    let report = run_journal(&journal(&dir, "probe"), &queue, &mut script, &stop)
        .expect("a stopped run still closes");
    assert!(report.stopped);
    assert!(script.calls.is_empty());
    assert_eq!(report.pending, 3);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert!(projection.runs[0].closed);
    assert!(projection.runs[0].stopped);
    assert!(projection
        .items
        .iter()
        .all(|item| item.state == ItemState::Pending));
}

#[test]
fn a_stop_raised_during_an_item_settles_it_unknown_and_closes_stopped() {
    let dir = root("stop-mid-item");
    let queue = three_items();
    let stop = StopFlag::new();
    let shared = stop.shared();
    struct StopOnFirst {
        stop: StopFlag,
        calls: Vec<String>,
    }
    impl ItemRunner for StopOnFirst {
        fn run_item(&mut self, item: &queue::WorkItem, _run: &RunId) -> Result<ItemDone, String> {
            self.calls.push(item.id.as_str().to_string());
            if self.calls.len() == 1 {
                self.stop.raise();
                return Err("cancelled while running".to_string());
            }
            Ok(ItemDone::new("done".to_string(), 4))
        }
    }
    let mut runner = StopOnFirst {
        stop,
        calls: Vec::new(),
    };
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("queue opens");
    let report = run
        .run(
            &queue,
            RunPolicy::Allow,
            &StopFlag::from_shared(shared),
            &mut runner,
        )
        .expect("the stopped run still closes");
    assert!(report.stopped, "the stop is recorded on the run");
    assert_eq!(report.completed, 0);
    assert_eq!(report.failed, 0);
    assert_eq!(report.unknown, 1, "the in-flight attempt is unknown");
    assert_eq!(report.pending, 2, "the rest of the queue stays pending");
    assert_eq!(runner.calls, vec!["one".to_string()]);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert!(projection.runs[0].closed);
    assert!(projection.runs[0].stopped);
    assert_eq!(projection.items[0].state, ItemState::Unknown);
    assert_eq!(projection.items[1].state, ItemState::Pending);
    assert_eq!(projection.items[2].state, ItemState::Pending);
}

#[test]
fn run_identities_continue_across_runs() {
    let dir = root("runs");
    let queue = three_items();
    let mut first = Script::dying_on(&["three"]);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_journal(
            &journal(&dir, "probe"),
            &queue,
            &mut first,
            &StopFlag::new(),
        )
    }));
    let mut second = Script::default();
    let _ = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut second,
        &StopFlag::new(),
    )
    .expect("the resumed run succeeds");
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let ids: Vec<&str> = projection.runs.iter().map(|run| run.run.as_str()).collect();
    assert_eq!(ids, vec!["run-1", "run-2"]);
}

#[test]
fn the_journal_records_the_session_cursor_per_attempt() {
    let dir = root("cursors");
    let queue = three_items();
    let mut script = Script::default();
    run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the run succeeds");
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let mut saw = 0;
    for record in &projection.records {
        if let QueueRecord::ItemSettled { item, to, .. } = record {
            assert!(to.is_some(), "{} carries its durable cursor", item.as_str());
            saw += 1;
        }
    }
    assert_eq!(saw, 3);
}

#[test]
fn queue_file_refusals_name_the_line() {
    for (bytes, line) in [
        ("first task with no id\n", 1),
        ("ok\tfine\n\tno id here\n", 2),
        ("ok\tfine\nbad id!\ttask\n", 2),
        ("one\ttask with\ta tab\n", 1),
        ("one\t\n", 1),
        ("one\ttask\none\tagain\n", 2),
    ] {
        match Queue::parse("probe", bytes.as_bytes()) {
            Err(QueueError::Parse { line: got, .. }) => assert_eq!(got, line, "{bytes:?}"),
            other => panic!("{bytes:?} must be refused, got {other:?}"),
        }
    }
    assert!(matches!(
        Queue::parse("probe", b""),
        Err(QueueError::Invalid(_))
    ));
    assert!(matches!(
        Queue::parse("probe", b"# nothing but a comment\n\n"),
        Err(QueueError::Invalid(_))
    ));
    assert!(matches!(
        Queue::parse("bad name", b"one\ttask\n"),
        Err(QueueError::Invalid(_))
    ));
}

#[test]
fn comments_blank_lines_and_crlf_are_not_items() {
    let queue = queue_of(b"# a comment\n\none\tfirst\r\n\n# another\ntwo\tsecond\n");
    let ids: Vec<&str> = queue.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(ids, vec!["one", "two"]);
    assert_eq!(queue.items[0].task, b"first");
}

#[test]
fn digests_change_with_the_bytes() {
    let left = queue_of(b"one\tfirst\n");
    let right = queue_of(b"one\tfirst \n");
    assert_ne!(left.digest, right.digest);
    assert_eq!(left.digest.len(), 16);
}

#[test]
fn long_terminal_text_is_bounded_at_write_time() {
    let dir = root("bounds");
    let queue = queue_of(b"one\ttask\n");
    struct Loud;
    impl ItemRunner for Loud {
        fn run_item(&mut self, _item: &queue::WorkItem, _run: &RunId) -> Result<ItemDone, String> {
            Ok(ItemDone {
                summary: "x".repeat(4096),
                reply_bytes: 4096,
            })
        }
    }
    let mut runner = Loud;
    run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut runner,
        &StopFlag::new(),
    )
    .expect("the run succeeds");
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    match projection.records.iter().find_map(|record| match record {
        QueueRecord::ItemSettled { reason, bytes, .. } => Some((reason, bytes)),
        _ => None,
    }) {
        Some((reason, bytes)) => {
            assert!(
                reason.len() <= queue::MAX_SUMMARY_BYTES,
                "the summary is bounded"
            );
            assert_eq!(*bytes, 4096, "the full length is still carried");
        }
        None => panic!("no terminal was journaled"),
    }
}

#[test]
fn corrupt_records_fail_the_replay() {
    use corelib::quota::QuotaConfig;
    use corelib::segments::{LockedSegmentWriter, SegmentConfig};
    use corelib::writer::WriteMode;
    use corelib::{encode_envelope, EventEnvelope, EventKind, PluginId, SchemaVersion};

    let dir = journal(&root("corrupt"), "probe");
    std::fs::create_dir_all(&dir).expect("the journal dir exists");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
    )
    .expect("the writer opens");
    let mut tagged = QUEUE_SCHEMA.as_bytes().to_vec();
    tagged.push(b'\n');
    tagged.extend_from_slice(b"v=1 kind=item-settled item=zz run=zz");
    writer
        .append(
            encode_envelope(&EventEnvelope {
                session: session(),
                branch: branch(),
                sequence: corelib::Sequence::FIRST,
                parent: None,
                kind: EventKind::Custom,
                call: None,
                plugin: Some(PluginId::new(queue::PLUGIN_ID).expect("static id")),
                schema: SchemaVersion::V0,
                payload: tagged,
            })
            .as_bytes(),
        )
        .expect("the corrupt record lands");
    writer.commit().expect("the corrupt record commits");
    drop(writer);
    match queue::read_queue(&dir, &session()) {
        Err(QueueError::Corrupt(_)) => {}
        other => panic!("a terminal with no start is corruption, got {other:?}"),
    }
}

#[test]
fn a_journal_that_mixes_two_queue_files_is_refused_by_both_paths() {
    use corelib::quota::QuotaConfig;
    use corelib::segments::{LockedSegmentWriter, SegmentConfig};
    use corelib::writer::WriteMode;
    use corelib::{encode_envelope, EventEnvelope, EventKind, SchemaVersion};

    /// One `RunOpened` fact, written the way the run writes it: the
    /// run id and the item list are hex-encoded, the digest is the
    /// file's own, exactly as the record codec emits them.
    fn run_opened(number: u64, digest: &str) -> Vec<u8> {
        fn hex(text: &str) -> String {
            text.bytes().map(|byte| format!("{byte:02x}")).collect()
        }
        let body = format!(
            "v=1 kind=run-opened run={} digest={digest} items={} policy=allow",
            hex(&format!("run-{number}")),
            hex("one")
        );
        let mut payload = queue::QUEUE_SCHEMA.as_bytes().to_vec();
        payload.push(b'\n');
        payload.extend_from_slice(body.as_bytes());
        encode_envelope(&EventEnvelope {
            session: session(),
            branch: branch(),
            sequence: corelib::Sequence::new(number).expect("sequence allocates"),
            // Zero is the reserved "no fact" sentinel, so the first
            // record has no parent rather than parent 0.
            parent: number
                .checked_sub(1)
                .filter(|raw| *raw > 0)
                .map(|raw| corelib::Sequence::new(raw).expect("parent")),
            kind: EventKind::Custom,
            call: None,
            plugin: Some(corelib::ids::PluginId::new(queue::PLUGIN_ID).expect("static plugin id")),
            schema: SchemaVersion::V0,
            payload,
        })
        .as_bytes()
        .to_vec()
    }

    let dir = journal(&root("mixed"), "probe");
    std::fs::create_dir_all(&dir).expect("the journal dir exists");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &dir,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
    )
    .expect("the writer opens");
    for (number, digest) in [(1_u64, "1111111111111111"), (2, "2222222222222222")] {
        writer
            .append(&run_opened(number, digest))
            .expect("the fact lands");
    }
    writer.commit().expect("the facts commit");
    drop(writer);

    // The lock-free reader refuses: two queue files are not one queue.
    match queue::read_queue(&dir, &session()) {
        Err(QueueError::Corrupt(reason)) => assert!(reason.contains("two queue files"), "{reason}"),
        other => panic!("a mixed journal must not read, got {other:?}"),
    }
    // And the writer refuses it too, rather than continuing a list that
    // is not the file it holds.
    let held = queue_of(b"one\tfirst\n");
    let refused = QueueRun::open(&dir, session(), branch(), JournalConfig::default(), &held);
    match refused {
        Err(QueueError::DigestChanged { .. }) | Err(QueueError::Corrupt(_)) => {}
        other => panic!("a mixed journal must not open, got {other:?}"),
    }
    // A single-digest journal is untouched by the check.
    let single = journal(&root("single"), "probe");
    std::fs::create_dir_all(&single).expect("the journal dir exists");
    let (mut writer, _) = LockedSegmentWriter::create_or_recover_with_quota(
        &single,
        session(),
        WriteMode::Strict,
        SegmentConfig {
            max_segment_bytes: 1 << 20,
        },
        QuotaConfig {
            budget_bytes: u64::MAX,
        },
    )
    .expect("the writer opens");
    writer
        .append(&run_opened(1, &held.digest))
        .expect("the fact lands");
    writer.commit().expect("the fact commits");
    drop(writer);
    let projection = queue::read_queue(&single, &session()).expect("one file still reads");
    assert_eq!(projection.runs.len(), 1);
    assert_eq!(projection.runs[0].digest, held.digest);
}

#[test]
fn item_and_run_identities_reject_bad_shapes() {
    assert!(ItemId::new("").is_err());
    assert!(ItemId::new("has space").is_err());
    assert!(ItemId::new("no+plus").is_err());
    assert!(ItemId::new("ok_1.-x").is_ok());
    assert!(RunId::new("1").is_err());
    assert!(RunId::new("run-").is_err());
    assert!(RunId::new("run-1x").is_err());
    assert_eq!(RunId::mint(7).as_str(), "run-7");
}

/// The two size bounds, from both ends, and the line each refusal names.
///
/// The doc states "A task is the rest of the line: 1..=8192 bytes" and
/// "At most 64 items and 256 KiB per file". The parse fixtures covered
/// grammar — a missing tab, an empty id, a bad character, a tab inside the
/// task, a duplicate id — so neither bound was reached: no fixture had
/// built 64 or 65 items, or a task of 8192 or 8193 bytes. A cap nobody
/// crosses is not a cap.
///
/// The two bounds are enforced by differently-shaped comparisons and the
/// difference is load-bearing. The item count is checked *before* the push
/// (`items.len() >= MAX_ITEMS`), so exactly 64 is admitted and the 65th is
/// refused; a `>` there would silently admit 65. The task length is checked
/// after the split (`task.len() > MAX_TASK_BYTES`), so exactly 8192 bytes
/// is admitted; a `>=` there would refuse a legal task. The 256 KiB
/// file bound is deliberately left out: it is a whole-file read bound
/// reached only through a real file on disk, and `queue_file_bytes`
/// would have to build 256 KiB to cross it — worth its own fixture, not a
/// footnote here.
#[test]
fn the_item_count_and_task_length_edges_are_exact_and_name_their_line() {
    // --- 64 items is the cap, 65 is not ---------------------------
    let file_of = |count: usize| -> String {
        (0..count)
            .map(|index| format!("item-{index:03}\ttask {index}\n"))
            .collect()
    };
    let queue = Queue::parse("probe", file_of(MAX_ITEMS).as_bytes())
        .expect("exactly MAX_ITEMS items is inside the bound");
    assert_eq!(
        queue.items.len(),
        MAX_ITEMS,
        "the whole file is admitted, so the bound is a ceiling and not one \\
         short of it"
    );
    match Queue::parse("probe", file_of(MAX_ITEMS + 1).as_bytes()) {
        Err(QueueError::Parse { line, reason }) => {
            assert_eq!(line, MAX_ITEMS + 1, "the refusal names the extra line");
            assert_eq!(reason, "too many items", "and says which bound");
        }
        other => panic!("{MAX_ITEMS} + 1 items must be refused, got {other:?}"),
    }

    // --- a task of exactly MAX_TASK_BYTES is inside the bound ------
    let at_cap = format!("one\t{}\n", "x".repeat(MAX_TASK_BYTES));
    let queue = Queue::parse("probe", at_cap.as_bytes())
        .expect("a task of exactly MAX_TASK_BYTES is inside the bound");
    assert_eq!(
        queue.items[0].task.len(),
        MAX_TASK_BYTES,
        "and the whole task is carried, not trimmed"
    );
    let over = format!("one\t{}\n", "x".repeat(MAX_TASK_BYTES + 1));
    match Queue::parse("probe", over.as_bytes()) {
        Err(QueueError::Parse { line, reason }) => {
            assert_eq!(line, 1, "the refusal names its line");
            assert_eq!(reason, "task out of bounds", "and says which bound");
        }
        other => panic!("one byte over must be refused, got {other:?}"),
    }

    // --- the two bounds together, and the file bound is separate --
    // 64 maximal tasks are ~512 KiB, which is over the 256 KiB file
    // bound: the *file* bound is what refuses this, not the count, and
    // the refusal says so. A reader who assumed the count arm fired
    // would be wrong about which rule is load-bearing at this size.
    let big = file_of(64).replace("task", &"t".repeat(4090));
    assert!(
        big.len() > MAX_QUEUE_BYTES,
        "the fixture is over the whole-file bound: {} bytes",
        big.len()
    );
    match Queue::parse("probe", big.as_bytes()) {
        Err(QueueError::Invalid(reason)) => {
            assert!(
                reason.contains("out of bounds"),
                "the file bound refuses the file, not the item count: {reason}"
            )
        }
        other => panic!("an oversize file must be refused, got {other:?}"),
    }
}

// --- the event projection and the live sink --

/// A sink that keeps what it saw. Shared, because the run takes the
/// sink by value and the test still wants to read it afterwards.
#[derive(Debug, Clone, Default)]
struct Collected(std::sync::Arc<std::sync::Mutex<Vec<QueueRecord>>>);

impl queue::RecordSink for Collected {
    fn record(&mut self, record: &QueueRecord) {
        self.0
            .lock()
            .expect("the collector lock")
            .push(record.clone());
    }
}

#[test]
fn the_projection_names_every_record_kind() {
    let item = ItemId::new("one").expect("valid id");
    let run = RunId::mint(1);
    let opened = queue::record_to_json(&QueueRecord::RunOpened {
        run: run.clone(),
        digest: "0123456789abcdef".to_string(),
        items: vec![item.clone(), ItemId::new("two").expect("valid id")],
        policy: RunPolicy::AllowDestructiveAsk,
    });
    assert_eq!(
        opened,
        "{\"schema\":\"eve/queue-events-v0\",\"event\":\"run-opened\",\"run\":\"run-1\",\
         \"digest\":\"0123456789abcdef\",\"items\":[\"one\",\"two\"],\"policy\":\"allow+destructive-ask\"}"
    );

    let started = queue::record_to_json(&QueueRecord::ItemStarted {
        item: item.clone(),
        run: run.clone(),
        from: Some(41),
    });
    assert_eq!(
        started,
        "{\"schema\":\"eve/queue-events-v0\",\"event\":\"item-started\",\"item\":\"one\",\
         \"run\":\"run-1\",\"from\":41}"
    );

    let without_from = queue::record_to_json(&QueueRecord::ItemStarted {
        item: item.clone(),
        run: run.clone(),
        from: None,
    });
    assert!(
        without_from.ends_with("\"from\":null}"),
        "an absent cursor is null, not a zero: {without_from}"
    );

    let settled = queue::record_to_json(&QueueRecord::ItemSettled {
        item: item.clone(),
        run: run.clone(),
        outcome: ItemOutcome::Failed,
        reason: "turn failed: dreadful\nmultiline\ttabbed \"quoted\"".to_string(),
        bytes: 4096,
        to: Some(42),
        rss_bytes: None,
        effects: Vec::new(),
    });
    assert_eq!(
        settled,
        "{\"schema\":\"eve/queue-events-v0\",\"event\":\"item-settled\",\"item\":\"one\",\
         \"run\":\"run-1\",\"outcome\":\"failed\",\
         \"reason\":\"turn failed: dreadful\\nmultiline\\ttabbed \\\"quoted\\\"\",\"bytes\":4096,\"to\":42}"
    );

    // The worker's own memory rides the same record, and a worker whose
    // tree could not be measured says nothing at all.
    let measured = queue::record_to_json(&QueueRecord::ItemSettled {
        item: item.clone(),
        run: run.clone(),
        outcome: ItemOutcome::Completed,
        reason: String::new(),
        bytes: 0,
        to: None,
        rss_bytes: Some(1_048_576),
        effects: Vec::new(),
    });
    assert!(
        measured.ends_with("\"rss_bytes\":1048576}"),
        "the measured tree rides the record: {measured}"
    );
    assert!(
        !settled.contains("rss_bytes"),
        "an unmeasured tree is absent, not zero: {settled}"
    );

    let closed = queue::record_to_json(&QueueRecord::RunClosed {
        run: run.clone(),
        completed: 1,
        failed: 1,
        unknown: 0,
        pending: 2,
        stopped: true,
    });
    assert_eq!(
        closed,
        "{\"schema\":\"eve/queue-events-v0\",\"event\":\"run-closed\",\"run\":\"run-1\",\
         \"completed\":1,\"failed\":1,\"unknown\":0,\"pending\":2,\"stopped\":true}"
    );
}

#[test]
fn every_projected_line_is_one_object_and_names_its_schema() {
    let records = vec![
        QueueRecord::RunOpened {
            run: RunId::mint(1),
            digest: "d".to_string(),
            items: vec![ItemId::new("one").expect("valid id")],
            policy: RunPolicy::Allow,
        },
        QueueRecord::ItemStarted {
            item: ItemId::new("one").expect("valid id"),
            run: RunId::mint(1),
            from: None,
        },
        QueueRecord::ItemSettled {
            item: ItemId::new("one").expect("valid id"),
            run: RunId::mint(1),
            outcome: ItemOutcome::Completed,
            reason: String::new(),
            bytes: 0,
            to: None,
            rss_bytes: None,
            effects: Vec::new(),
        },
        QueueRecord::RunClosed {
            run: RunId::mint(1),
            completed: 1,
            failed: 0,
            unknown: 0,
            pending: 0,
            stopped: false,
        },
    ];
    for record in &records {
        let line = queue::record_to_json(record);
        assert!(
            line.starts_with('{') && line.ends_with('}'),
            "a projected line is one object: {line}"
        );
        assert!(
            !line.contains('\n'),
            "a projected line never breaks: {line}"
        );
        assert!(
            line.contains("\"schema\":\"eve/queue-events-v0\""),
            "every line names its schema: {line}"
        );
        assert!(
            line.contains("\"event\":\""),
            "every line names its event: {line}"
        );
    }
}

#[test]
fn the_sink_sees_every_committed_record_and_nothing_else() {
    let dir = root("sink");
    let queue = three_items();
    let mut script = Script::failing(&["two"]);
    let mut collected = Collected::default();
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens")
    .with_sink(collected.clone());
    run.run(&queue, RunPolicy::Allow, &StopFlag::new(), &mut script)
        .expect("the run succeeds");

    // The sink saw exactly what the journal holds: open, three starts,
    // three settles, close.
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    assert_eq!(
        *collected.0.lock().expect("the collector lock"),
        projection.records,
        "the sink and the journal must agree: the stream is a view of the durable record"
    );
    assert_eq!(collected.0.lock().expect("the collector lock").len(), 8);
}

#[test]
fn a_run_without_a_sink_behaves_exactly_as_before() {
    let dir = root("no-sink");
    let queue = three_items();
    let mut script = Script::default();
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the run succeeds");
    assert_eq!(report.completed, 3);
}

// --- the worker's own memory ---

/// The settled items carry the resident bytes of the tree that ran
/// them.
///
/// The probe is the seam, so the number in the journal is the number
/// the probe returned: nothing between the measurement and the record
/// may transform it, scale it, or round it.
#[test]
fn a_settled_item_carries_the_workers_tree_resident_bytes() {
    let dir = root("memory");
    let queue = three_items();
    let mut script = Script::default();
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens")
    .with_memory_probe(|| Some(4_242));
    run.run(&queue, RunPolicy::Allow, &StopFlag::new(), &mut script)
        .expect("the run succeeds");

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let settled: Vec<Option<u64>> = projection
        .records
        .iter()
        .filter_map(|record| match record {
            QueueRecord::ItemSettled { rss_bytes, .. } => Some(*rss_bytes),
            _ => None,
        })
        .collect();
    assert_eq!(settled.len(), 3, "every item settled");
    assert!(
        settled.iter().all(|bytes| *bytes == Some(4_242)),
        "every settled item carries the measured tree: {settled:?}"
    );

    // And the projection a consumer reads carries it too.
    let line = queue::record_to_json(
        projection
            .records
            .iter()
            .find(|record| matches!(record, QueueRecord::ItemSettled { .. }))
            .expect("a settled record"),
    );
    assert!(line.contains("\"rss_bytes\":4242"), "{line}");
}

/// The number in the journal is `observe`'s own number for that
/// tree.
///
/// The probe here *is* `observe`'s snapshot, and it keeps what it
/// read, so the agreement is exact rather than approximate: the
/// journal carries the number the observer produced, not a number
/// shaped like it.
#[test]
fn the_recorded_memory_is_observe_s_own_number_for_the_same_tree() {
    let dir = root("memory-observe");
    let queue = three_items();
    let mut script = Script::default();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens")
    .with_memory_probe({
        let seen = seen.clone();
        move || {
            let value = observe::process::snapshot_tree(std::process::id()).rss_bytes();
            seen.borrow_mut().push(value);
            value
        }
    });
    run.run(&queue, RunPolicy::Allow, &StopFlag::new(), &mut script)
        .expect("the run succeeds");

    let measured = seen.borrow().clone();
    assert_eq!(measured.len(), 3, "the probe was read once per item");
    assert!(
        measured.iter().all(|value| value.expect("measurable") > 0),
        "observe measured a real tree: {measured:?}"
    );

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let recorded: Vec<Option<u64>> = projection
        .records
        .iter()
        .filter_map(|record| match record {
            QueueRecord::ItemSettled { rss_bytes, .. } => Some(*rss_bytes),
            _ => None,
        })
        .collect();
    assert_eq!(
        recorded, measured,
        "the journal carries observe's own numbers for the tree, in order"
    );
}

/// The default probe measures the tree the run happens in.
///
/// The two numbers are the same measurement of the same tree, taken at
/// two moments, so they agree to within the drift between those
/// moments — and a number taken from some other tree would not.
#[test]
fn the_default_probe_measures_the_tree_the_run_happens_in() {
    let dir = root("memory-default");
    let queue = three_items();
    let mut script = Script::default();
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut script,
        &StopFlag::new(),
    )
    .expect("the run succeeds");
    assert_eq!(report.completed, 3);

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let resident = projection
        .records
        .iter()
        .find_map(|record| match record {
            QueueRecord::ItemSettled { rss_bytes, .. } => *rss_bytes,
            _ => None,
        })
        .expect("the default probe measured the tree");
    assert!(resident > 0, "a real process has a size: {resident}");

    let fresh = observe::process::snapshot_tree(std::process::id())
        .rss_bytes()
        .expect("the same tree is measurable now");
    assert!(
        resident * 2 >= fresh && fresh * 2 >= resident,
        "the default agrees with observe's own snapshot: {resident} vs {fresh}"
    );
}

/// A worker whose tree cannot be measured says nothing.
///
/// Absent is not zero: "not measured" and "uses no memory" are
/// different facts, and only the first one is true of a tree that
/// could not be walked.
#[test]
fn a_worker_with_no_tree_reports_the_field_absent_rather_than_zero() {
    let dir = root("memory-absent");
    let queue = three_items();
    let mut script = Script::default();
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens")
    .with_memory_probe(|| None);
    run.run(&queue, RunPolicy::Allow, &StopFlag::new(), &mut script)
        .expect("the run succeeds");

    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let mut checked = 0;
    for record in &projection.records {
        if let QueueRecord::ItemSettled { rss_bytes, .. } = record {
            assert_eq!(*rss_bytes, None, "the field is absent, not zero");
            checked += 1;
        }
    }
    assert_eq!(checked, 3, "every settled item was checked");

    // And the consumer's line omits the member entirely — it does not
    // say `"rss_bytes":0`.
    let line = queue::record_to_json(
        projection
            .records
            .iter()
            .find(|record| matches!(record, QueueRecord::ItemSettled { .. }))
            .expect("a settled record"),
    );
    assert!(!line.contains("rss_bytes"), "{line}");
}

/// A runner whose host can report which tool names the session journaled
/// between the attempt's start cursor and now.
///
/// This is the seam the shipped CLI fills by reading the session
/// journal: the fixture scripts the answer so the recovery decision is
/// pinned without a provider or a filesystem tool.
#[derive(Debug, Default)]
struct EffectsScript {
    effects: HashMap<Option<u64>, Result<Vec<String>, String>>,
    die_on: Vec<String>,
    calls: Vec<String>,
    cursor: u64,
}

impl EffectsScript {
    fn dying_on(names: &[&str]) -> Self {
        Self {
            die_on: names.iter().map(|name| name.to_string()).collect(),
            ..Self::default()
        }
    }
}

impl ItemRunner for EffectsScript {
    fn run_item(&mut self, item: &queue::WorkItem, _run: &RunId) -> Result<ItemDone, String> {
        self.calls.push(item.id.as_str().to_string());
        self.cursor += 1;
        if self.die_on.iter().any(|name| name == item.id.as_str()) {
            panic!("the driver died on {}", item.id.as_str());
        }
        Ok(ItemDone::new(format!("did {}", item.id.as_str()), 7))
    }

    fn cursor(&self) -> Option<u64> {
        Some(self.cursor)
    }

    fn journaled_effects(&self, from: Option<u64>) -> Result<Vec<String>, String> {
        self.effects
            .get(&from)
            .cloned()
            .unwrap_or_else(|| Ok(Vec::new()))
    }
}

/// Worker loss after a journaled side effect is surfaced, not replayed
/// blind.
///
/// The interrupted attempt is settled Unknown with the journaled tool
/// names attached; the other outstanding item still runs; a second run
/// does nothing; and only an explicit `--retry-unknown` re-runs the
/// uncertain item, after which the journal holds Unknown -> Completed.
#[test]
fn an_interrupted_attempt_with_journaled_effects_is_surfaced_and_waits_for_retry() {
    let dir = root("effects-resume");
    let queue = three_items();
    let mut first = EffectsScript::dying_on(&["two"]);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_journal(
            &journal(&dir, "probe"),
            &queue,
            &mut first,
            &StopFlag::new(),
        )
    }));
    assert_eq!(first.calls, vec!["one", "two"]);

    let mut resumed = EffectsScript::default();
    resumed.effects.insert(
        Some(1),
        Ok(vec!["tool/shell".to_string(), "fs/write".to_string()]),
    );
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut resumed,
        &StopFlag::new(),
    )
    .expect("the resumed run closes");
    assert_eq!(
        resumed.calls,
        vec!["three"],
        "the uncertain item is not retried blind, the pending one runs"
    );
    assert_eq!(report.started, 1);
    assert_eq!(report.unknown, 1);
    assert_eq!(report.completed, 2);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let two = projection
        .items
        .iter()
        .find(|item| item.id.as_str() == "two")
        .expect("two is projected");
    assert_eq!(two.state, ItemState::Unknown);
    assert_eq!(
        two.effects,
        vec!["tool/shell".to_string(), "fs/write".to_string()],
        "the journaled side effects are surfaced on the projection"
    );
    assert!(
        two.last_reason
            .contains("journaled effects: tool/shell, fs/write"),
        "and named in the terminal reason: {}",
        two.last_reason
    );

    // Re-running without the explicit retry flag does nothing at all.
    let mut again = EffectsScript::default();
    again.effects.insert(
        Some(1),
        Ok(vec!["tool/shell".to_string(), "fs/write".to_string()]),
    );
    let idle = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut again,
        &StopFlag::new(),
    )
    .expect("the third run closes");
    assert!(
        again.calls.is_empty(),
        "the uncertain item waits for a person"
    );
    assert_eq!(idle.started, 0);

    // Only the explicit retry re-runs it, with no oracle needed for the
    // new attempt once it completes.
    let mut retried = EffectsScript::default();
    let retry_run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens")
    .with_retry_unknown(true);
    let report = retry_run
        .run(&queue, RunPolicy::Allow, &StopFlag::new(), &mut retried)
        .expect("the retry run closes");
    assert_eq!(retried.calls, vec!["two"], "only the unknown item retried");
    assert_eq!(report.completed, 3);
    assert_eq!(report.unknown, 0);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let two = projection
        .items
        .iter()
        .find(|item| item.id.as_str() == "two")
        .expect("two is projected");
    assert_eq!(two.state, ItemState::Completed);
    assert_eq!(two.attempts, 2);
    assert!(
        two.effects.is_empty(),
        "the completed attempt supersedes the uncertain effects"
    );
    let outcomes: Vec<ItemOutcome> = projection
        .records
        .iter()
        .filter_map(|record| match record {
            QueueRecord::ItemSettled { item, outcome, .. } if item.as_str() == "two" => {
                Some(*outcome)
            }
            _ => None,
        })
        .collect();
    assert_eq!(
        outcomes,
        vec![ItemOutcome::Unknown, ItemOutcome::Completed],
        "the history keeps Unknown then Completed"
    );
}

/// A host that cannot read its own journal is uncertain, not safe to
/// replay: the failure is surfaced and blocks the automatic retry.
#[test]
fn an_unreadable_effect_journal_is_uncertain_not_retried() {
    let dir = root("effects-unreadable");
    let queue = queue_of(b"one\tfirst task\ntwo\tsecond task\n");
    let mut first = EffectsScript::dying_on(&["one"]);
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        run_journal(
            &journal(&dir, "probe"),
            &queue,
            &mut first,
            &StopFlag::new(),
        )
    }));
    let mut resumed = EffectsScript::default();
    resumed
        .effects
        .insert(Some(0), Err("journal is being repaired".to_string()));
    let report = run_journal(
        &journal(&dir, "probe"),
        &queue,
        &mut resumed,
        &StopFlag::new(),
    )
    .expect("the resumed run closes");
    assert_eq!(resumed.calls, vec!["two"], "one is not retried blind");
    assert_eq!(report.unknown, 1);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let one = projection
        .items
        .iter()
        .find(|item| item.id.as_str() == "one")
        .expect("one is projected");
    assert_eq!(one.state, ItemState::Unknown);
    assert_eq!(one.effects, vec!["journal-unreadable".to_string()]);
    assert!(
        one.last_reason
            .contains("effects unknown: journal is being repaired"),
        "{}",
        one.last_reason
    );
}

/// A stop raised while an actual tool call is in flight also carries
/// the journaled effects on its Unknown terminal.
#[test]
fn a_stop_during_an_admitted_call_surfaces_the_journaled_effect() {
    let dir = root("stop-effects");
    let queue = queue_of(b"one\tfirst task\ntwo\tsecond task\n");
    let stop = StopFlag::new();
    let shared = stop.shared();
    struct StopAfterCall {
        stop: StopFlag,
        effects: Vec<String>,
        started: bool,
    }
    impl ItemRunner for StopAfterCall {
        fn run_item(&mut self, item: &queue::WorkItem, _run: &RunId) -> Result<ItemDone, String> {
            self.started = true;
            if item.id.as_str() == "one" {
                self.stop.raise();
                return Err("output cancelled by stop".to_string());
            }
            Ok(ItemDone::new("done".to_string(), 4))
        }
        fn journaled_effects(&self, _from: Option<u64>) -> Result<Vec<String>, String> {
            if self.started {
                Ok(self.effects.clone())
            } else {
                Ok(Vec::new())
            }
        }
    }
    let mut runner = StopAfterCall {
        stop,
        effects: vec!["tool/shell".to_string()],
        started: false,
    };
    let run = QueueRun::open(
        &journal(&dir, "probe"),
        session(),
        branch(),
        JournalConfig::default(),
        &queue,
    )
    .expect("the journal opens");
    let report = run
        .run(
            &queue,
            RunPolicy::Allow,
            &StopFlag::from_shared(shared),
            &mut runner,
        )
        .expect("the stopped run closes");
    assert_eq!(report.unknown, 1);
    let projection =
        queue::read_queue(&journal(&dir, "probe"), &session()).expect("the journal reads");
    let one = &projection.items[0];
    assert_eq!(one.state, ItemState::Unknown);
    assert_eq!(one.effects, vec!["tool/shell".to_string()]);
    assert!(
        one.last_reason
            .contains("output cancelled by stop; journaled effects: tool/shell"),
        "{}",
        one.last_reason
    );
    let line = queue::record_to_json(
        projection
            .records
            .iter()
            .find(|record| matches!(record, QueueRecord::ItemSettled { .. }))
            .expect("a settled record"),
    );
    assert!(
        line.contains("\"effects\":[\"tool/shell\"]"),
        "the event projection carries the effects: {line}"
    );
}
