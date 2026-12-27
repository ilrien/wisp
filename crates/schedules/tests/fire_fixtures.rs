//! ManualClock fixtures for the fire semantics
//! (`docs/design/schedules-v0.md`): a fire at exactly its minute,
//! defer-once coalescing, a restart not re-firing a settled minute, an
//! interrupted fire settling unknown, and a deferred fire surviving a
//! restart.

use schedules::file::{parse_schedule, Schedule, ScheduleSet};
use schedules::journal::{journal_dir, read_journal, Fire, FireJournal, FireOutcome, FireRecord};
use schedules::runner::{FireDone, FireHandler, ManualClock, Runner, UtcMinute};
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

fn schedule(cron: &str, name: &str) -> Schedule {
    let text =
        format!("---\nname: {name}\ncron: \"{cron}\"\ndescription: fixture\n---\nFire the body.\n");
    parse_schedule(&PathBuf::from("fixture.md"), &text).expect("schedule parses")
}

fn set(schedules: Vec<Schedule>) -> ScheduleSet {
    ScheduleSet { schedules }
}

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-schedules-fixture-{name}-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("fixture root");
    path
}

fn session() -> corelib::SessionId {
    corelib::SessionId::new("chat").expect("static session id")
}

fn branch() -> corelib::BranchId {
    corelib::BranchId::new("b").expect("static branch")
}

fn open(root: &PathBuf) -> FireJournal {
    FireJournal::open(&journal_dir(root, "fixture"), session(), branch()).expect("journal opens")
}

fn records(root: &PathBuf) -> Vec<FireRecord> {
    read_journal(&journal_dir(root, "fixture"), &session()).expect("journal reads")
}

/// A scripted handler: records each call, can fail, and can drive the
/// clock forward on its first call to simulate a slow handler.
#[derive(Clone, Default)]
struct Log(Rc<RefCell<Vec<String>>>);

impl Log {
    fn calls(&self) -> Vec<String> {
        self.0.borrow().clone()
    }

    fn len(&self) -> usize {
        self.0.borrow().len()
    }
}

struct Script {
    log: Log,
    fail: bool,
    advance_on_first: Option<(u64, Rc<ManualClock>)>,
}

impl Script {
    fn new() -> Self {
        Self {
            log: Log::default(),
            fail: false,
            advance_on_first: None,
        }
    }

    fn with_log(log: &Log) -> Self {
        Self {
            log: log.clone(),
            fail: false,
            advance_on_first: None,
        }
    }

    fn slow(mut self, minutes: u64, clock: Rc<ManualClock>) -> Self {
        self.advance_on_first = Some((minutes, clock));
        self
    }
}

impl FireHandler for Script {
    fn fire(&mut self, schedule: &Schedule, fire: &Fire) -> Result<FireDone, String> {
        self.log
            .0
            .borrow_mut()
            .push(format!("{}@{}", schedule.name, fire.minute));
        if let Some((minutes, clock)) = &self.advance_on_first {
            if self.log.len() == 1 {
                clock.advance(*minutes);
            }
        }
        if self.fail {
            return Err("handler failed".to_string());
        }
        Ok(FireDone {
            summary: "ok".to_string(),
            bytes: 2,
        })
    }
}

fn at(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> UtcMinute {
    UtcMinute::from_parts(year, month, day, hour, minute)
}

fn settled_count(facts: &[FireRecord], name: &str, minute: &str) -> usize {
    facts
        .iter()
        .filter(|record| {
            matches!(
                record,
                FireRecord::FireSettled { name: n, minute: m, .. } if n.as_str() == name && m.as_str() == minute
            )
        })
        .count()
}

#[test]
fn a_fire_lands_once_at_its_minute() {
    let root = scratch("once");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "every-minute")]);
    let mut runner = Runner::new(set, Vec::new(), clock.as_ref(), &mut script, journal);

    assert!(runner.tick(), "the 10:00 minute fires");
    assert!(!runner.tick(), "the same minute does not fire twice");
    assert_eq!(log.calls(), vec!["every-minute@2026-12-27T10:00Z"]);

    clock.advance(1);
    assert!(runner.tick(), "the 10:01 minute fires");
    assert!(!runner.tick(), "the 10:01 minute does not fire twice");
    assert_eq!(
        log.calls(),
        vec![
            "every-minute@2026-12-27T10:00Z",
            "every-minute@2026-12-27T10:01Z"
        ]
    );
    assert_eq!(
        settled_count(runner.records(), "every-minute", "2026-12-27T10:00Z"),
        1
    );
    assert_eq!(
        settled_count(runner.records(), "every-minute", "2026-12-27T10:01Z"),
        1
    );
}

#[test]
fn a_fire_is_journaled_due_started_and_settled() {
    let root = scratch("facts");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let mut script = Script::new();
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "facts")]);
    let mut runner = Runner::new(set, Vec::new(), clock.as_ref(), &mut script, journal);
    assert!(runner.tick());
    let kinds: Vec<&'static str> = runner
        .records()
        .iter()
        .map(|record| match record {
            FireRecord::FireDue { .. } => "due",
            FireRecord::FireStarted { .. } => "started",
            FireRecord::FireSettled { .. } => "settled",
            FireRecord::FireDeferred { .. } => "deferred",
            FireRecord::FireCoalesced { .. } => "coalesced",
        })
        .collect();
    assert_eq!(kinds, vec!["due", "started", "settled"]);
    let facts = records(&root);
    assert_eq!(facts.len(), 3, "the journal holds what the runner reported");
    assert!(matches!(
        &facts[2],
        FireRecord::FireSettled {
            outcome: FireOutcome::Completed,
            ..
        }
    ));
}

#[test]
fn a_failed_fire_is_journaled_and_not_retried() {
    let root = scratch("failed");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    script.fail = true;
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "failing")]);
    let mut runner = Runner::new(set, Vec::new(), clock.as_ref(), &mut script, journal);
    assert!(runner.tick());
    assert!(
        !runner.tick(),
        "a failed fire does not re-run in its minute"
    );
    assert_eq!(log.len(), 1);
    let facts = records(&root);
    match facts.last() {
        Some(FireRecord::FireSettled {
            outcome: FireOutcome::Failed,
            reason,
            ..
        }) => assert_eq!(reason, "handler failed"),
        other => panic!("expected a failed terminal, got {other:?}"),
    }
    clock.advance(1);
    assert!(runner.tick(), "the next minute is a new fire");
    assert_eq!(log.len(), 2);
}

#[test]
fn an_overlap_defers_once_and_coalesces_later_minutes() {
    let root = scratch("defer");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log).slow(2, Rc::clone(&clock));
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "slow")]);
    let mut runner = Runner::new(set, Vec::new(), clock.as_ref(), &mut script, journal);

    assert!(runner.tick());
    let facts = runner.records();
    assert!(facts.iter().any(|record| matches!(
        record,
        FireRecord::FireDeferred { name, minute }
            if name == "slow" && minute == "2026-12-27T10:01Z"
    )));
    assert!(facts.iter().any(|record| matches!(
        record,
        FireRecord::FireCoalesced { name, minute, into }
            if name == "slow" && minute == "2026-12-27T10:02Z" && into == "2026-12-27T10:01Z"
    )));
    let deferred_count = settled_count(runner.records(), "slow", "2026-12-27T10:00Z");
    assert_eq!(deferred_count, 1);
    assert_eq!(log.calls(), vec!["slow@2026-12-27T10:00Z"]);

    assert!(runner.tick(), "the deferred fire runs next");
    assert_eq!(
        log.calls(),
        vec!["slow@2026-12-27T10:00Z", "slow@2026-12-27T10:01Z"]
    );
    assert!(!runner.tick(), "10:02 was coalesced, never a separate fire");
    assert_eq!(log.len(), 2);
    assert_eq!(
        settled_count(runner.records(), "slow", "2026-12-27T10:01Z"),
        1
    );
    assert_eq!(
        settled_count(runner.records(), "slow", "2026-12-27T10:02Z"),
        0
    );
}

#[test]
fn a_restart_does_not_refire_a_settled_minute() {
    let root = scratch("restart");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    {
        let log = Log::default();
        let mut script = Script::with_log(&log);
        let journal = open(&root);
        let set = set(vec![schedule("* * * * *", "restart")]);
        let mut runner = Runner::new(set, Vec::new(), clock.as_ref(), &mut script, journal);
        assert!(runner.tick());
        assert_eq!(log.len(), 1);
    }
    let facts = records(&root);
    let mut script = Script::new();
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "restart")]);
    let mut runner = Runner::new(set, facts, clock.as_ref(), &mut script, journal);
    assert!(!runner.tick(), "a settled minute is never re-fired");
    clock.advance(1);
    assert!(runner.tick(), "a new minute fires");
    assert_eq!(
        settled_count(runner.records(), "restart", "2026-12-27T10:01Z"),
        1
    );
}

#[test]
fn an_interrupted_fire_settles_unknown_and_never_reruns() {
    let root = scratch("interrupted");
    {
        let mut journal = open(&root);
        journal
            .append(&FireRecord::FireDue {
                name: "crash".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            })
            .expect("due appends");
        journal
            .append(&FireRecord::FireStarted {
                name: "crash".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                from: None,
            })
            .expect("start appends");
    }
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    let facts = records(&root);
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "crash")]);
    let mut runner = Runner::new(set, facts, clock.as_ref(), &mut script, journal);
    assert!(runner.tick(), "the interrupted fire is settled");
    assert_eq!(log.len(), 0, "an interrupted fire is never re-run");
    let facts = records(&root);
    match facts.last() {
        Some(FireRecord::FireSettled {
            name,
            minute,
            outcome: FireOutcome::Unknown,
            ..
        }) => {
            assert_eq!(name, "crash");
            assert_eq!(minute, "2026-12-27T10:00Z");
        }
        other => panic!("expected an unknown terminal, got {other:?}"),
    }
    assert!(!runner.tick(), "the settled minute does not fire");
    assert_eq!(
        settled_count(runner.records(), "crash", "2026-12-27T10:00Z"),
        1
    );
}

#[test]
fn a_due_fire_without_a_start_resumes_on_restart() {
    let root = scratch("resume");
    {
        let mut journal = open(&root);
        journal
            .append(&FireRecord::FireDue {
                name: "resume".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            })
            .expect("due appends");
    }
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    let facts = records(&root);
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "resume")]);
    let mut runner = Runner::new(set, facts, clock.as_ref(), &mut script, journal);
    assert!(runner.tick(), "the due fire resumes");
    assert_eq!(log.calls(), vec!["resume@2026-12-27T10:00Z"]);
    assert_eq!(
        settled_count(runner.records(), "resume", "2026-12-27T10:00Z"),
        1
    );
    assert!(!runner.tick());
}

#[test]
fn a_deferred_fire_survives_a_restart_and_runs_once() {
    let root = scratch("deferred-restart");
    {
        let mut journal = open(&root);
        for record in [
            FireRecord::FireDue {
                name: "slow".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            },
            FireRecord::FireStarted {
                name: "slow".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                from: None,
            },
            FireRecord::FireSettled {
                name: "slow".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                outcome: FireOutcome::Completed,
                reason: String::new(),
                bytes: 2,
                to: None,
            },
            FireRecord::FireDeferred {
                name: "slow".to_string(),
                minute: "2026-12-27T10:01Z".to_string(),
            },
        ] {
            journal.append(&record).expect("fact appends");
        }
    }
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 1)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    let facts = records(&root);
    let journal = open(&root);
    let set = set(vec![schedule("* * * * *", "slow")]);
    let mut runner = Runner::new(set, facts, clock.as_ref(), &mut script, journal);
    assert!(runner.tick(), "the deferred fire runs after restart");
    assert_eq!(log.calls(), vec!["slow@2026-12-27T10:01Z"]);
    assert_eq!(
        settled_count(runner.records(), "slow", "2026-12-27T10:01Z"),
        1
    );
    assert!(
        !runner.tick(),
        "the deferred minute is settled and never repeats"
    );
}

#[test]
fn a_disabled_schedule_never_fires() {
    let root = scratch("disabled");
    let text = "---\nname: off\ncron: \"* * * * *\"\nenabled: false\n---\nFire the body.\n";
    let off = parse_schedule(&PathBuf::from("off.md"), text).expect("schedule parses");
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let mut script = Script::with_log(&log);
    let journal = open(&root);
    let mut runner = Runner::new(
        set(vec![off]),
        Vec::new(),
        clock.as_ref(),
        &mut script,
        journal,
    );
    assert!(!runner.tick());
    clock.advance(1);
    assert!(!runner.tick());
    assert_eq!(log.len(), 0);
}
