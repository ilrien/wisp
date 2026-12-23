//! `wisp goals …`: read the goal ledger from a shell, outside a session.
//!
//! The session owns goal *mutations* (`/goal …`). An operator, a script,
//! or an orchestrator needs the same facts *read* without opening a
//! workbench — and an unopenable session is exactly the state
//! `wisp goals quarantine` exists to repair, so the read verbs have to work
//! when the session cannot. They therefore go through
//! [`goals::GoalLedger`], the same reader the session itself uses, and
//! they only read: no verb here opens, reports, completes or blocks a
//! goal.
//!
//! Two rules the rest of this file exists to keep:
//!
//! - **A ledger that will not open is unreadable, not empty.** Reporting
//!   "no active goal" from a journal that could not be replayed is the
//!   failure mode the ledger contract already refuses in
//!   [`session`]; the read surface refuses it the same way, with a
//!   non-zero exit and the repair named.
//! - **Reading a root that has no ledger creates nothing.** The verb stops
//!   before [`session::open_goal_ledger`] when `<root>/goals` is absent, so
//!   an inspection of a fresh root is not a way to materialise a journal.

use crate::session;
use goals::{GoalRecord, GoalState};
use std::path::{Path, PathBuf};

/// Session root every goals verb falls back to when none is named: the
/// the default line loop and `wisp exec` use.
const DEFAULT_ROOT: &str = ".wisp-chat";

/// What one invocation of `wisp goals` is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Verb {
    /// The active goal: its identity and its objective.
    Status,
    /// The latest progress report for the active goal.
    Progress,
    /// Where the goal journal stands: its cursor and record count.
    Cursor,
    /// The one supported repair for a ledger that no longer opens.
    Quarantine,
}

impl Verb {
    fn parse(word: &str) -> Option<Self> {
        match word {
            "status" => Some(Self::Status),
            "progress" => Some(Self::Progress),
            "cursor" => Some(Self::Cursor),
            "quarantine" => Some(Self::Quarantine),
            _ => None,
        }
    }

    fn read(self) -> Option<View> {
        match self {
            Self::Status => Some(View::Status),
            Self::Progress => Some(View::Progress),
            Self::Cursor => Some(View::Cursor),
            Self::Quarantine => None,
        }
    }
}

/// One read view, resolved from the verb.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum View {
    Status,
    Progress,
    Cursor,
}

impl View {
    fn name(self) -> &'static str {
        match self {
            Self::Status => "status",
            Self::Progress => "progress",
            Self::Cursor => "cursor",
        }
    }
}

/// A parsed argv line: the verb, the root it reads, and the output shape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Plan {
    pub(crate) verb: Verb,
    pub(crate) root: PathBuf,
    pub(crate) json: bool,
}

/// A read that could not be answered. The detail is what failed; the
/// repair is the command that can be run about it, printed rather
/// than left implicit because a fail-closed read with no next step is
/// a stall.
///
/// `code` is the machine-readable classification. A ledger that will
/// not REPLAY is `goal-ledger-unreadable` and its repair is the
/// quarantine the design doc reserves for that case. A ledger that is
/// merely LOCKED is `goal-ledger-busy`: another session holds it, which
/// is what a healthy in-use root always looks like from outside.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ReadFailure {
    pub(crate) code: &'static str,
    pub(crate) detail: String,
    pub(crate) repair: String,
}

/// `wisp goals <verb> [session-root] [--json]`, parsed without touching the
/// filesystem. Every shape outside that grammar is a usage error, so a
/// mistyped flag can never be read as a session root.
pub(crate) fn plan(args: &[String]) -> Result<Plan, String> {
    const USAGE: &str =
        "usage: wisp goals <status|progress|cursor|quarantine> [session-root] [--json]";
    let Some(head) = args.first() else {
        return Err(USAGE.to_string());
    };
    let Some(verb) = Verb::parse(head) else {
        return Err(format!("unknown goals verb {head:?}; {USAGE}"));
    };
    let mut root: Option<String> = None;
    let mut json = false;
    for arg in args.iter().skip(1) {
        if arg == "--json" {
            if verb == Verb::Quarantine {
                return Err(format!("--json does not apply to quarantine; {USAGE}"));
            }
            json = true;
        } else if arg.starts_with('-') {
            return Err(format!("unknown goals option {arg:?}; {USAGE}"));
        } else if root.is_some() {
            return Err(format!("wisp goals takes one session root; {USAGE}"));
        } else {
            root = Some(arg.clone());
        }
    }
    Ok(Plan {
        verb,
        root: root.map_or_else(|| PathBuf::from(DEFAULT_ROOT), PathBuf::from),
        json,
    })
}

/// Entry point for `wisp goals …`. Prints on stdout and exits 0, or prints
/// the reason on stderr and exits non-zero; a usage error exits 2.
pub(crate) fn run(args: Vec<String>) -> ! {
    let plan = match plan(&args) {
        Ok(plan) => plan,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(2);
        }
    };
    let Some(view) = plan.verb.read() else {
        quarantine(&plan.root);
    };
    let outcome = report(&plan.root, view, plan.json);
    let text = match outcome {
        Ok(text) => text,
        Err(failure) => {
            if plan.json {
                eprintln!(
                    "{{\"error\":\"{}\",\"message\":\"{}\",\"repair\":\"{}\"}}",
                    failure.code,
                    session::json_escape(&failure.detail),
                    session::json_escape(&failure.repair)
                );
            } else {
                eprintln!(
                    "{}\nthe one supported repair is `{}`, which keeps every byte",
                    failure.detail, failure.repair
                );
            }
            std::process::exit(1);
        }
    };
    println!("{text}");
    std::process::exit(0);
}

/// Renames the ledger aside, keeping every byte. Unchanged in behaviour:
/// this is the documented repair, now sharing one module with the reads.
fn quarantine(root: &Path) -> ! {
    match session::quarantine_goal_ledger(root) {
        Ok(quarantined) => {
            println!(
                "goal ledger quarantined at {}; the next open starts with no active goal",
                quarantined.display()
            );
            std::process::exit(0);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

/// Answers one read view from `<root>/goals` through the session's own
/// ledger reader. Reads never journal, and a root with no ledger answers
/// without creating one.
pub(crate) fn report(root: &Path, view: View, json: bool) -> Result<String, ReadFailure> {
    let dir = root.join("goals");
    if !dir.is_dir() {
        return Ok(absent(view, &dir, json));
    }
    let mut ledger = session::open_goal_ledger(root).map_err(|error| classify(root, error))?;
    // Order matters: `records` needs the writer, `active` borrows it back.
    let records = ledger
        .records()
        .map_err(|error| unreadable(root, error.to_string()))?;
    let active = ledger.active().cloned();
    let cursor = ledger.cursor().map(|sequence| sequence.get());
    Ok(match view {
        View::Status => status(&dir, active.as_ref(), json),
        View::Progress => progress(&dir, active.as_ref(), &records, json),
        View::Cursor => cursor_view(view, &dir, cursor, records.len(), json),
    })
}

/// Why a read is refused, with the command that can be run about it. The
/// repair is a command rather than a sentence so `--json` can hand a
/// script something it can execute or print unchanged.
fn unreadable(root: &Path, error: String) -> ReadFailure {
    ReadFailure {
        code: "goal-ledger-unreadable",
        detail: format!(
            "goal ledger at {} is unreadable: {error}",
            root.join("goals").display()
        ),
        repair: format!("wisp goals quarantine {}", root.display()),
    }
}

/// Classifies a ledger that would not open.
///
/// `open_goal_ledger` takes the ledger's EXCLUSIVE kernel lock, and a
/// live `ChatSession` holds that lock for its whole lifetime — so
/// `wisp goals status <live-root>` always fails while the session it
/// describes is running. That is not an unreadable ledger: the design
/// record (`docs/design/goal-ledger-v0.md`) reserves that verdict, and
/// the quarantine repair, for a journal that cannot be REPLAYED. A
/// healthy in-use ledger reported as corrupt hands an orchestrator a
/// destructive command for the one thing that is working, so the busy
/// case gets its own code and its own next step.
fn classify(root: &Path, error: String) -> ReadFailure {
    if error.contains("session kernel lock held") {
        return ReadFailure {
            code: "goal-ledger-busy",
            detail: format!(
                "goal ledger at {} is in use: a live session holds its lock ({error})",
                root.join("goals").display()
            ),
            repair: format!(
                "stop the session writing {} and read again; do not quarantine a working ledger",
                root.join("goals").display()
            ),
        };
    }
    unreadable(root, error)
}

/// A root with no ledger: nothing is active, and the answer says the
/// ledger is absent rather than implying an empty one.
fn absent(view: View, dir: &Path, json: bool) -> String {
    let ledger = dir.display().to_string();
    if json {
        return format!(
            "{{\"view\":\"{}\",\"ledger\":\"{}\",\"present\":false,\"goal\":null,\"active\":null,\"progress\":null,\"cursor\":null,\"records\":0}}",
            view.name(),
            session::json_escape(&ledger)
        );
    }
    format!("no goal ledger at {ledger}")
}

/// The active goal: who it is and what it set out to do. Progress lives in
/// its own view so a caller can read identity without the moving parts.
fn status(dir: &Path, active: Option<&GoalState>, json: bool) -> String {
    let Some(state) = active else {
        return if json {
            format!(
                "{{\"view\":\"status\",\"ledger\":\"{}\",\"present\":true,\"active\":null}}",
                session::json_escape(&dir.display().to_string())
            )
        } else {
            "no active goal".to_string()
        };
    };
    let goal = state.goal.as_str();
    let objective = text(&state.objective);
    if json {
        return format!(
            "{{\"view\":\"status\",\"ledger\":\"{}\",\"present\":true,\"active\":{{\"goal\":\"{}\",\"objective\":\"{}\",\"percent\":{}}}}}",
            session::json_escape(&dir.display().to_string()),
            session::json_escape(goal),
            session::json_escape(&objective),
            state.percent
        );
    }
    fields(&[("active goal", goal.to_string()), ("objective", objective)])
}

/// The latest progress report for the active goal, taken from the journal
/// in durable order rather than from the in-memory projection, so the
/// answer is the last thing that was committed.
fn progress(dir: &Path, active: Option<&GoalState>, records: &[GoalRecord], json: bool) -> String {
    let Some(state) = active else {
        return if json {
            format!(
                "{{\"view\":\"progress\",\"ledger\":\"{}\",\"present\":true,\"goal\":null,\"progress\":null}}",
                session::json_escape(&dir.display().to_string())
            )
        } else {
            "no active goal".to_string()
        };
    };
    let goal = state.goal.as_str();
    let latest = records.iter().rev().find_map(|record| match record {
        GoalRecord::Progress {
            goal: reported,
            percent,
            current,
            next,
            checkpoint,
        } if reported.as_str() == goal => {
            Some((*percent, text(current), text(next), checkpoint.clone()))
        }
        _ => None,
    });
    let Some((percent, current, next, checkpoint)) = latest else {
        return if json {
            format!(
                "{{\"view\":\"progress\",\"ledger\":\"{}\",\"present\":true,\"goal\":\"{}\",\"progress\":null}}",
                session::json_escape(&dir.display().to_string()),
                session::json_escape(goal)
            )
        } else {
            format!("no progress reported for {goal}")
        };
    };
    if json {
        return format!(
            "{{\"view\":\"progress\",\"ledger\":\"{}\",\"present\":true,\"goal\":\"{}\",\"progress\":{{\"percent\":{percent},\"current\":\"{}\",\"next\":\"{}\",\"checkpoint\":{}}}}}",
            session::json_escape(&dir.display().to_string()),
            session::json_escape(goal),
            session::json_escape(&current),
            session::json_escape(&next),
            match &checkpoint {
                Some(name) => format!("\"{}\"", session::json_escape(name)),
                None => "null".to_string(),
            }
        );
    }
    let mut pairs = vec![
        ("goal", goal.to_string()),
        ("percent", percent.to_string()),
        ("current", current),
        ("next", next),
    ];
    if let Some(name) = &checkpoint {
        pairs.push(("checkpoint", name.clone()));
    }
    fields(&pairs)
}

/// Where the goal journal stands: the cursor a reader resumes after, and
/// how many goal records it holds.
fn cursor_view(view: View, dir: &Path, cursor: Option<u64>, records: usize, json: bool) -> String {
    if json {
        return format!(
            "{{\"view\":\"{}\",\"ledger\":\"{}\",\"present\":true,\"cursor\":{},\"records\":{records}}}",
            view.name(),
            session::json_escape(&dir.display().to_string()),
            match cursor {
                Some(raw) => raw.to_string(),
                None => "null".to_string(),
            }
        );
    }
    fields(&[
        (
            "cursor",
            cursor.map_or("none".to_string(), |raw| raw.to_string()),
        ),
        ("records", records.to_string()),
    ])
}

/// One `label: value` field per line, joined with newlines and with no
/// trailing newline: `println!` owns the line break. A value that spans
/// lines keeps its shape — the first line sits beside its label, the rest
/// are indented under it — so a multi-line objective is still one field.
fn fields(pairs: &[(&str, String)]) -> String {
    let mut lines = Vec::new();
    for (label, value) in pairs {
        for (index, line) in value.split('\n').enumerate() {
            if index == 0 {
                lines.push(format!("{label}: {line}"));
            } else {
                lines.push(format!("  {line}"));
            }
        }
    }
    lines.join("\n")
}

/// Ledger fields are bytes; a reader that refused to print one would be
/// worse than a reader that shows the replacement character.
fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use testsupport::scratch::Scratch;

    /// A held lock is a legitimate answer — another session owns the
    /// ledger — but inside this binary a sibling test's spawned child can
    /// keep an inherited descriptor holding *our* lock, and a flake is not
    /// a ledger fact. The session tests retry the same bounded way, so the
    /// assertions below are about the ledger and not about descriptors.
    const RETRY: Duration = Duration::from_secs(5);

    fn held_by_us(detail: &str) -> bool {
        detail.contains("session kernel lock held")
            && detail.contains(&std::process::id().to_string())
    }

    /// The reader every assertion below goes through.
    fn read(root: &Path, view: View, json: bool) -> Result<String, ReadFailure> {
        let start = Instant::now();
        loop {
            match report(root, view, json) {
                Err(failure) if held_by_us(&failure.detail) && start.elapsed() < RETRY => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => return other,
            }
        }
    }

    /// Opens the fixture ledger, retrying the same bounded way.
    fn write_fixture(root: &Path) -> Result<goals::GoalLedger, String> {
        let start = Instant::now();
        loop {
            match session::open_goal_ledger(root) {
                Err(error) if held_by_us(&error) && start.elapsed() < RETRY => {
                    std::thread::sleep(Duration::from_millis(1));
                }
                other => return other,
            }
        }
    }

    /// A ledger with one open goal and two progress reports, then closed,
    /// so a reader can take the same lock the writer released.
    fn with_progress() -> Scratch {
        let dir = testsupport::scratch::scratch("wisp-goals-argv");
        {
            let mut goals = write_fixture(dir.as_path()).expect("the ledger opens");
            goals
                .open_goal("ship the argv surface")
                .expect("a goal opens");
            goals
                .report(20, "reading the reader", "writing the verb", None)
                .expect("a first report lands");
            goals
                .report(
                    60,
                    "the verbs are wired\nand the tests are red",
                    "bind the failure cases",
                    Some("build+1"),
                )
                .expect("a second report lands");
        }
        dir
    }

    fn words(list: &[&str]) -> Vec<String> {
        list.iter().map(|word| (*word).to_string()).collect()
    }

    #[test]
    fn the_active_goal_is_readable_from_a_shell() {
        let dir = with_progress();
        let text = read(dir.as_path(), View::Status, false).expect("the read succeeds");
        assert_eq!(
            text, "active goal: goal-1\nobjective: ship the argv surface",
            "the active goal is named and its objective read back"
        );
    }

    #[test]
    fn the_latest_progress_report_is_the_one_shown() {
        let dir = with_progress();
        let text = read(dir.as_path(), View::Progress, false).expect("the read succeeds");
        assert!(text.contains("percent: 60\n"), "{text}");
        assert!(text.contains("current: the verbs are wired\n"), "{text}");
        assert!(text.contains("  and the tests are red\n"), "{text}");
        assert!(text.contains("next: bind the failure cases\n"), "{text}");
        assert!(text.ends_with("checkpoint: build+1"), "{text}");
        assert!(
            !text.contains("reading the reader"),
            "the older report is not the latest: {text}"
        );
    }

    #[test]
    fn the_cursor_is_where_the_journal_stands() {
        let dir = with_progress();
        let text = read(dir.as_path(), View::Cursor, false).expect("the read succeeds");
        assert_eq!(text, "cursor: 3\nrecords: 3", "{text}");
        let json = read(dir.as_path(), View::Cursor, true).expect("the read succeeds");
        assert!(json.contains("\"cursor\":3"), "{json}");
        assert!(json.contains("\"records\":3"), "{json}");
    }

    /// A goal with no report yet is a real state, and it is not a zero:
    /// the reader says nothing was reported, rather than inventing a
    /// percent the operator never wrote.
    #[test]
    fn a_goal_with_no_report_says_so() {
        let dir = testsupport::scratch::scratch("wisp-goals-argv-fresh");
        {
            let mut goals = write_fixture(dir.as_path()).expect("the ledger opens");
            goals.open_goal("only opened").expect("a goal opens");
        }
        let text = read(dir.as_path(), View::Progress, false).expect("the read succeeds");
        assert_eq!(text, "no progress reported for goal-1", "{text}");
    }

    /// A completed goal leaves the ledger holding its history and no
    /// active goal, and the reads say that instead of the last goal.
    #[test]
    fn a_finished_ledger_reports_no_active_goal() {
        let dir = testsupport::scratch::scratch("wisp-goals-argv-done");
        {
            let mut goals = write_fixture(dir.as_path()).expect("the ledger opens");
            goals.open_goal("ship it").expect("a goal opens");
            goals.complete().expect("the goal completes");
        }
        assert_eq!(
            read(dir.as_path(), View::Status, false).expect("the read succeeds"),
            "no active goal"
        );
        assert_eq!(
            read(dir.as_path(), View::Progress, false).expect("the read succeeds"),
            "no active goal"
        );
        assert!(read(dir.as_path(), View::Cursor, false)
            .expect("the read succeeds")
            .contains("records: 2"));
    }

    /// A ledger held by a live session is BUSY, not unreadable.
    ///
    /// `open_goal_ledger` takes the ledger's exclusive kernel lock, and
    /// a live `ChatSession` holds that lock for its whole lifetime — so
    /// a read of a root whose session is running always fails. The
    /// design record reserves `unreadable` + quarantine for a journal
    /// that cannot be replayed, so reporting the healthy in-use case
    /// with that code handed an orchestrator a destructive command for
    /// the one thing that was working.
    #[test]
    fn a_ledger_held_by_a_live_session_reads_as_busy_not_corrupt() {
        let dir = testsupport::scratch::scratch("wisp-goals-argv-busy");
        {
            let mut goals = write_fixture(dir.as_path()).expect("the ledger opens");
            goals.open_goal("ship it").expect("a goal opens");
            // Still open: the writer holds the ledger's lock, exactly as
            // a live session does.
            let failure = report(dir.as_path(), View::Status, true)
                .expect_err("a held ledger cannot be read");
            assert_eq!(
                failure.code, "goal-ledger-busy",
                "a locked ledger is its own verdict: {failure:?}"
            );
            assert!(
                failure.detail.contains("is in use"),
                "the detail says the ledger is held, not corrupt: {failure:?}"
            );
            assert!(
                !failure.repair.contains("wisp goals quarantine"),
                "and the next step is never the destructive repair: {failure:?}"
            );
        }
        // Once the writer is gone the same read answers normally.
        let text = read(dir.as_path(), View::Status, false).expect("the read succeeds");
        assert!(
            text.contains("goal-1") && text.contains("ship it"),
            "the same read answers once the lock is released: {text}"
        );
    }

    /// Inspecting a root that has never run a goal must not bring a
    /// journal into existence: a read that creates what it is reading
    /// makes the next read look like there was always a goal there.
    #[test]
    fn an_empty_root_answers_without_creating_a_ledger() {
        let dir = testsupport::scratch::scratch("wisp-goals-argv-empty");
        for view in [View::Status, View::Progress, View::Cursor] {
            let text = read(dir.as_path(), view, false).expect("the read succeeds");
            assert!(
                text.starts_with("no goal ledger at "),
                "{view:?} names the absence: {text}"
            );
        }
        assert!(
            !dir.as_path().join("goals").exists(),
            "reading a root must not materialise a ledger"
        );
        let json = read(dir.as_path(), View::Status, true).expect("the read succeeds");
        assert!(json.contains("\"present\":false"), "{json}");
    }

    /// The fail-closed rule, stated as a test: a journal that will not
    /// replay is reported as unreadable, never as an empty ledger, and the
    /// answer names the repair.
    #[test]
    fn a_corrupt_ledger_is_unreadable_rather_than_empty() {
        let dir = with_progress();
        std::fs::write(
            dir.as_path().join("goals/seg-000009.wispj"),
            b"not a journal frame",
        )
        .expect("the corrupt fixture lands");
        let failure = read(dir.as_path(), View::Status, false).expect_err("the read fails");
        assert!(
            failure.detail.contains("unreadable"),
            "the answer is unreadable, not empty: {}",
            failure.detail
        );
        assert!(
            !failure.detail.contains("no active goal"),
            "a corrupt journal must never read as an empty one: {}",
            failure.detail
        );
        assert!(
            failure.repair.contains("wisp goals quarantine"),
            "the answer names the repair: {}",
            failure.repair
        );
        for view in [View::Progress, View::Cursor] {
            assert!(
                read(dir.as_path(), view, false).is_err(),
                "{view:?} refuses a ledger it cannot replay"
            );
        }
    }

    #[test]
    fn json_carries_the_same_facts_as_the_text() {
        let dir = with_progress();
        let status = read(dir.as_path(), View::Status, true).expect("the read succeeds");
        assert!(status.contains("\"goal\":\"goal-1\""), "{status}");
        assert!(
            status.contains("\"objective\":\"ship the argv surface\""),
            "{status}"
        );
        let progress = read(dir.as_path(), View::Progress, true).expect("the read succeeds");
        assert!(progress.contains("\"percent\":60"), "{progress}");
        assert!(
            progress.contains("\"checkpoint\":\"build+1\""),
            "{progress}"
        );
        // A value with a newline in it is escaped, not emitted raw: a
        // script parses this line.
        assert!(
            progress.contains("the verbs are wired\\nand the tests are red"),
            "{progress}"
        );
        // Quotes in a value cannot close the field early.
        let hostile = testsupport::scratch::scratch("wisp-goals-argv-hostile");
        {
            let mut goals = write_fixture(hostile.as_path()).expect("the ledger opens");
            goals
                .open_goal("close \", \"active\":null, \"x\":\"")
                .expect("a goal opens");
        }
        let escaped = read(hostile.as_path(), View::Status, true).expect("the read succeeds");
        assert!(
            !escaped.contains("\"active\":null"),
            "a hostile objective cannot forge a field: {escaped}"
        );
    }

    #[test]
    fn the_argv_grammar_is_closed() {
        assert_eq!(
            plan(&words(&["status"])).expect("a bare verb"),
            Plan {
                verb: Verb::Status,
                root: PathBuf::from(DEFAULT_ROOT),
                json: false
            }
        );
        assert_eq!(
            plan(&words(&["progress", "/tmp/root", "--json"])).expect("a full line"),
            Plan {
                verb: Verb::Progress,
                root: PathBuf::from("/tmp/root"),
                json: true
            }
        );
        assert_eq!(
            plan(&words(&["cursor", "--json"]))
                .expect("the flag may precede nothing else")
                .json,
            true
        );
        for bad in [
            vec![],
            words(&["statu"]),
            words(&["status", "--verbose"]),
            words(&["status", "a", "b"]),
            words(&["quarantine", "--json"]),
        ] {
            assert!(plan(&bad).is_err(), "{bad:?} is not a goals line");
        }
    }

    /// The harness has to bite: a read that quietly answered "no active
    /// goal" from a journal it never replayed would satisfy every
    /// assertion above except this one.
    #[test]
    fn a_read_never_invents_an_absent_ledger() {
        let dir = with_progress();
        std::fs::write(
            dir.as_path().join("goals/seg-000009.wispj"),
            b"not a journal frame",
        )
        .expect("the corrupt fixture lands");
        let every = [View::Status, View::Progress, View::Cursor];
        for view in every {
            let failure = read(dir.as_path(), view, false).expect_err("the read fails");
            assert!(
                failure.detail.contains("unreadable"),
                "{view:?} must refuse, not answer: {}",
                failure.detail
            );
        }
    }
}
