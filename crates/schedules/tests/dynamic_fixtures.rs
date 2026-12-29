//! ManualClock fixtures for dynamic creator-owned schedules
//! (`docs/design/dynamic-schedules-v0.md`): creation, firing beside
//! static entries, one-time terminalisation, trust revocation before a
//! fire, remove/disable, restart recovery, and defer-once overlap.

use schedules::dynamic::{
    dynamic_dir, read_dynamic_records, CreatorAccess, DynamicPatch, DynamicRecord, DynamicSchedule,
    DynamicState, DynamicTiming, JournalScheduleProvider, NewDynamicSchedule, ScheduleProvider,
    TrustVerdict, CREATOR_PROJECT_OWNER,
};
use schedules::file::{parse_schedule, Schedule, ScheduleSet};
use schedules::journal::{journal_dir, read_journal, Fire, FireJournal, FireOutcome, FireRecord};
use schedules::runner::{FireDone, FireHandler, ManualClock, Runner, UtcMinute};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;

fn scratch(name: &str) -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "wisp-dynamic-fixture-{name}-{}-{}",
        std::process::id(),
        unique()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("fixture root");
    path
}

fn unique() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    COUNTER.fetch_add(1, Ordering::Relaxed)
}

fn at(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> UtcMinute {
    UtcMinute::from_parts(year, month, day, hour, minute)
}

fn session() -> corelib::SessionId {
    corelib::SessionId::new("chat").expect("static session id")
}

fn branch() -> corelib::BranchId {
    corelib::BranchId::new("b").expect("static branch")
}

fn open_journal(root: &Path) -> FireJournal {
    FireJournal::open(&journal_dir(root, "fixture"), session(), branch()).expect("journal opens")
}

fn fire_records(root: &Path) -> Vec<FireRecord> {
    read_journal(&journal_dir(root, "fixture"), &session()).expect("journal reads")
}

fn dynamic_provider(root: &Path) -> JournalScheduleProvider {
    JournalScheduleProvider::new(dynamic_dir(root))
}

fn create(
    provider: &mut JournalScheduleProvider,
    name: &str,
    timing: DynamicTiming,
    payload: &str,
) -> DynamicSchedule {
    provider
        .create(NewDynamicSchedule::new(
            name,
            timing,
            payload,
            CREATOR_PROJECT_OWNER,
        ))
        .expect("dynamic schedule creates")
}

fn cron_schedule(cron: &str, name: &str) -> Schedule {
    let text =
        format!("---\nname: {name}\ncron: \"{cron}\"\ndescription: fixture\n---\nStatic body.\n");
    parse_schedule(&PathBuf::from("fixture.md"), &text).expect("static schedule parses")
}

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
    advance_on_first: Option<(u64, Rc<ManualClock>)>,
}

impl Script {
    fn new() -> Self {
        Self {
            log: Log::default(),
            advance_on_first: None,
        }
    }

    fn with_log(log: &Log) -> Self {
        Self {
            log: log.clone(),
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
            .push(format!("static:{}@{}", schedule.name, fire.minute));
        Ok(FireDone {
            summary: "ok".to_string(),
            bytes: 2,
        })
    }

    fn fire_dynamic(
        &mut self,
        schedule: &DynamicSchedule,
        fire: &Fire,
    ) -> Result<FireDone, String> {
        self.log.0.borrow_mut().push(format!(
            "dynamic:{}@{}:{}",
            schedule.name, fire.minute, schedule.payload
        ));
        if let Some((minutes, clock)) = &self.advance_on_first {
            if self.log.len() == 1 {
                clock.advance(*minutes);
            }
        }
        Ok(FireDone {
            summary: "ok".to_string(),
            bytes: 2,
        })
    }
}

struct ToggleAccess {
    allowed: Cell<bool>,
    reason: RefCell<String>,
}

impl ToggleAccess {
    fn allowed() -> Self {
        Self {
            allowed: Cell::new(true),
            reason: RefCell::new("project trusted".to_string()),
        }
    }

    fn deny(&self, reason: &str) {
        self.allowed.set(false);
        *self.reason.borrow_mut() = reason.to_string();
    }

    fn allow(&self, reason: &str) {
        self.allowed.set(true);
        *self.reason.borrow_mut() = reason.to_string();
    }
}

impl CreatorAccess for ToggleAccess {
    fn check(&self, _schedule: &DynamicSchedule) -> TrustVerdict {
        let reason = self.reason.borrow().clone();
        if self.allowed.get() {
            TrustVerdict::allowed(reason)
        } else {
            TrustVerdict::denied(reason)
        }
    }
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

fn trust_checks(provider: &JournalScheduleProvider) -> Vec<(String, String, bool, String)> {
    read_dynamic_records(provider.dir())
        .expect("dynamic journal reads")
        .into_iter()
        .filter_map(|record| match record {
            DynamicRecord::TrustCheck {
                name,
                minute,
                allowed,
                reason,
                ..
            } => Some((name, minute, allowed, reason)),
            _ => None,
        })
        .collect()
}

#[test]
fn dynamic_recurring_schedule_fires_each_minute_once_and_records_creator() {
    let root = scratch("recurring");
    let mut provider = dynamic_provider(&root);
    let timing = DynamicTiming::parse_cron("* * * * *").expect("cron");
    let created = create(
        &mut provider,
        "every-minute",
        timing,
        "{\"task\":\"Say hi\"}",
    );
    assert_eq!(created.creator, CREATOR_PROJECT_OWNER);
    assert_eq!(created.state, DynamicState::Active);

    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick(), "10:00 fires");
        assert!(!runner.tick(), "the same minute does not fire twice");
        assert_eq!(
            log.calls(),
            vec!["dynamic:every-minute@2026-12-27T10:00Z:{\"task\":\"Say hi\"}"]
        );
        clock.advance(1);
        assert!(runner.tick(), "10:01 fires");
        assert!(!runner.tick(), "10:01 does not repeat");
    }
    assert_eq!(log.len(), 2);
    assert!(log.calls()[1].contains("2026-12-27T10:01Z"));
    let facts = fire_records(&root);
    assert_eq!(
        settled_count(&facts, "every-minute", "2026-12-27T10:00Z"),
        1
    );
    assert_eq!(
        settled_count(&facts, "every-minute", "2026-12-27T10:01Z"),
        1
    );
    let checks = trust_checks(&provider);
    assert_eq!(checks.len(), 2);
    assert!(checks
        .iter()
        .all(|(name, .., allowed, _)| name == "every-minute" && *allowed));
}

#[test]
fn one_time_schedule_fires_once_then_is_terminal_and_never_refires() {
    let root = scratch("once");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "once",
        DynamicTiming::parse_once("2026-12-27T10:00Z").expect("once"),
        "{\"task\":\"One shot\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 9, 59)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(!runner.tick(), "09:59 is not the at minute");
        clock.advance(1);
        assert!(runner.tick(), "10:00 fires once");
        assert!(!runner.tick(), "the settled at minute never repeats");
        clock.advance(1);
        assert!(!runner.tick(), "a one-time schedule never fires again");
    }
    assert_eq!(
        log.calls(),
        vec!["dynamic:once@2026-12-27T10:00Z:{\"task\":\"One shot\"}"]
    );
    let entry = provider.get("once").expect("get").expect("present");
    assert_eq!(
        entry.state,
        DynamicState::Terminal {
            minute: "2026-12-27T10:00Z".to_string(),
            outcome: FireOutcome::Completed,
        }
    );
    let records = read_dynamic_records(provider.dir()).expect("records");
    assert!(records.iter().any(|record| matches!(
        record,
        DynamicRecord::Terminal {
            name,
            minute,
            outcome: FireOutcome::Completed
        } if name == "once" && minute == "2026-12-27T10:00Z"
    )));
    assert_eq!(
        trust_checks(&provider)
            .iter()
            .filter(|(name, ..)| name == "once")
            .count(),
        1
    );
}

#[test]
fn trust_revocation_before_a_fire_refuses_it_records_the_fact_and_delivers_nothing() {
    let root = scratch("trust-revoked");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "guarded",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Protected\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick(), "trusted fire delivers");
        access.deny("project untrusted (/trust always to load them)");
        clock.advance(1);
        assert!(runner.tick(), "denied fire is still a fire attempt");
        assert!(!runner.tick(), "denied fire is not retried in its minute");
        assert_eq!(log.len(), 1, "the denied fire delivered nothing");
    }
    let checks = trust_checks(&provider);
    assert_eq!(checks.len(), 2);
    assert!(checks[0].2, "first fire allowed");
    assert!(!checks[1].2, "second fire denied");
    assert!(checks[1].3.contains("untrusted"), "{:?}", checks[1]);
    let facts = fire_records(&root);
    let denied = facts
        .iter()
        .find(|record| {
            matches!(
                record,
                FireRecord::FireSettled { name, minute, outcome: FireOutcome::Failed, .. }
                    if name == "guarded" && minute == "2026-12-27T10:01Z"
            )
        })
        .expect("denied terminal journals failed");
    if let FireRecord::FireSettled { reason, .. } = denied {
        assert!(reason.contains("creator access denied"), "{reason}");
        assert!(reason.contains("untrusted"), "{reason}");
    }
    assert_eq!(settled_count(&facts, "guarded", "2026-12-27T10:00Z"), 1);
    assert_eq!(settled_count(&facts, "guarded", "2026-12-27T10:01Z"), 1);
}

#[test]
fn denied_one_time_fire_terminalises_and_never_retries() {
    let root = scratch("trust-once");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "once-denied",
        DynamicTiming::parse_once("2026-12-27T10:00Z").expect("once"),
        "{\"task\":\"Denied\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    access.deny("project trust undecided denied by fixture");
    {
        let mut script = Script::with_log(&log);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick());
        assert!(!runner.tick());
    }
    assert!(log.calls().is_empty());
    let entry = provider.get("once-denied").expect("get").expect("present");
    assert_eq!(entry.state.as_str(), "terminal");
    let facts = fire_records(&root);
    assert_eq!(settled_count(&facts, "once-denied", "2026-12-27T10:00Z"), 1);
    assert!(facts.iter().any(|record| matches!(
        record,
        FireRecord::FireSettled { name, outcome: FireOutcome::Failed, .. } if name == "once-denied"
    )));
}

#[test]
fn remove_and_disable_stop_future_fires() {
    let root = scratch("remove-disable");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "toggle",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Toggle\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    let mut other = JournalScheduleProvider::new(provider.dir().to_path_buf());
    let mut script = Script::with_log(&log);
    let journal = open_journal(&root);
    let mut runner = Runner::with_dynamic(
        ScheduleSet {
            schedules: Vec::new(),
        },
        Vec::new(),
        clock.as_ref(),
        &mut script,
        journal,
        &mut provider,
        &access,
    );
    assert!(runner.tick(), "10:00 fires");
    other.set_enabled("toggle", false).expect("disable");
    clock.advance(1);
    assert!(!runner.tick(), "disabled schedule does not fire at 10:01");
    other.set_enabled("toggle", true).expect("enable");
    clock.advance(1);
    assert!(runner.tick(), "enabled schedule fires again at 10:02");
    other.remove("toggle").expect("remove");
    clock.advance(1);
    assert!(!runner.tick(), "removed schedule does not fire at 10:03");
    drop(runner);
    assert_eq!(log.len(), 2);
    assert!(provider.get("toggle").expect("get").is_none());
    assert_eq!(
        settled_count(&fire_records(&root), "toggle", "2026-12-27T10:03Z"),
        0
    );
}

#[test]
fn restart_resumes_a_pending_due_fire_and_never_refires_a_settled_minute() {
    let root = scratch("restart-resume");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "resume",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Resume\"}",
    );
    {
        let mut journal = open_journal(&root);
        journal
            .append(&FireRecord::FireDue {
                name: "resume".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            })
            .expect("due fact");
    }
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let facts = fire_records(&root);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            facts,
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick(), "due-without-start resumes on restart");
        assert_eq!(
            log.calls(),
            vec!["dynamic:resume@2026-12-27T10:00Z:{\"task\":\"Resume\"}"]
        );
        assert!(!runner.tick());
    }
    assert_eq!(
        settled_count(&fire_records(&root), "resume", "2026-12-27T10:00Z"),
        1
    );
    {
        let mut script = Script::with_log(&log);
        let facts = fire_records(&root);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            facts,
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(!runner.tick(), "settled minute never re-fires on restart");
    }
    assert_eq!(log.len(), 1);
    assert_eq!(trust_checks(&provider).len(), 1);
}

#[test]
fn defer_once_overlap_holds_for_dynamic_entries() {
    let root = scratch("defer-dynamic");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "slow",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Slow\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log).slow(2, Rc::clone(&clock));
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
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
                if name == "slow"
                    && minute == "2026-12-27T10:02Z"
                    && into == "2026-12-27T10:01Z"
        )));
        assert!(runner.tick(), "the deferred dynamic fire runs next");
        assert!(!runner.tick(), "10:02 was coalesced, never a separate fire");
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains("2026-12-27T10:00Z"));
    assert!(calls[1].contains("2026-12-27T10:01Z"));
    let facts = fire_records(&root);
    assert_eq!(settled_count(&facts, "slow", "2026-12-27T10:00Z"), 1);
    assert_eq!(settled_count(&facts, "slow", "2026-12-27T10:01Z"), 1);
    assert_eq!(settled_count(&facts, "slow", "2026-12-27T10:02Z"), 0);
}

#[test]
fn deferred_dynamic_fire_survives_restart_and_runs_once() {
    let root = scratch("deferred-restart");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "slow",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Slow\"}",
    );
    {
        let mut journal = open_journal(&root);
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
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let facts = fire_records(&root);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            facts,
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick(), "deferred fire runs after restart");
        assert!(!runner.tick(), "deferred minute never repeats");
    }
    assert_eq!(
        log.calls(),
        vec!["dynamic:slow@2026-12-27T10:01Z:{\"task\":\"Slow\"}"]
    );
    assert_eq!(
        settled_count(&fire_records(&root), "slow", "2026-12-27T10:01Z"),
        1
    );
}

#[test]
fn static_and_dynamic_entries_fire_beside_each_other() {
    let root = scratch("beside");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "dynamic-one",
        DynamicTiming::parse_cron("* * * * *").expect("cron"),
        "{\"task\":\"Dynamic\"}",
    );
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 0)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let journal = open_journal(&root);
        let sets = ScheduleSet {
            schedules: vec![cron_schedule("* * * * *", "static-one")],
        };
        let mut runner = Runner::with_dynamic(
            sets,
            Vec::new(),
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(runner.tick());
        assert!(runner.tick());
        assert!(!runner.tick());
    }
    let calls = log.calls();
    assert_eq!(calls.len(), 2, "{calls:?}");
    assert!(calls
        .iter()
        .any(|call| call.starts_with("static:static-one@")));
    assert!(calls
        .iter()
        .any(|call| call.starts_with("dynamic:dynamic-one@")));
    let facts = fire_records(&root);
    assert_eq!(settled_count(&facts, "static-one", "2026-12-27T10:00Z"), 1);
    assert_eq!(settled_count(&facts, "dynamic-one", "2026-12-27T10:00Z"), 1);
}

#[test]
fn restart_reconciles_a_settled_one_time_schedule() {
    let root = scratch("reconcile-once");
    let mut provider = dynamic_provider(&root);
    create(
        &mut provider,
        "once",
        DynamicTiming::parse_once("2026-12-27T10:00Z").expect("once"),
        "{\"task\":\"Once\"}",
    );
    {
        let mut journal = open_journal(&root);
        for record in [
            FireRecord::FireDue {
                name: "once".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            },
            FireRecord::FireStarted {
                name: "once".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                from: None,
            },
            FireRecord::FireSettled {
                name: "once".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                outcome: FireOutcome::Completed,
                reason: String::new(),
                bytes: 2,
                to: None,
            },
        ] {
            journal.append(&record).expect("fact appends");
        }
    }
    let clock = Rc::new(ManualClock::new(at(2026, 12, 27, 10, 1)));
    let log = Log::default();
    let access = ToggleAccess::allowed();
    {
        let mut script = Script::with_log(&log);
        let facts = fire_records(&root);
        let journal = open_journal(&root);
        let mut runner = Runner::with_dynamic(
            ScheduleSet {
                schedules: Vec::new(),
            },
            facts,
            clock.as_ref(),
            &mut script,
            journal,
            &mut provider,
            &access,
        );
        assert!(
            !runner.tick(),
            "no fire; only terminalisation is reconciled"
        );
    }
    assert!(log.calls().is_empty());
    let entry = provider.get("once").expect("get").expect("present");
    assert_eq!(entry.state.as_str(), "terminal");
    assert_eq!(
        settled_count(&fire_records(&root), "once", "2026-12-27T10:00Z"),
        1
    );
}

#[test]
fn lock_free_reader_sees_records_written_by_another_provider() {
    let root = scratch("reader");
    let mut writer = dynamic_provider(&root);
    let reader = JournalScheduleProvider::new(writer.dir().to_path_buf());
    create(
        &mut writer,
        "readable",
        DynamicTiming::parse_once("2026-12-27T10:00Z").expect("once"),
        "{\"task\":\"Read\"}",
    );
    let entries = reader.list().expect("reader lists");
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "readable");
    let updated = writer
        .update(
            "readable",
            DynamicPatch::new(CREATOR_PROJECT_OWNER)
                .with_timing(DynamicTiming::parse_cron("0 1 * * *").expect("cron")),
        )
        .expect("update");
    assert_eq!(updated.timing.kind(), "cron");
    assert_eq!(
        reader.list().expect("reader lists")[0].timing.kind(),
        "cron"
    );
}
