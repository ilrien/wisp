//! `wisp goals …` read surface, driven through the built binary: the
//! whole point is that an operator, a script, or an orchestrator can read
//! the goal ledger from a shell — including when the session it belongs to
//! will not open, which is why these verbs exist beside the repair.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    testsupport::scratch::scratch(name).into_path()
}

/// Writes a ledger the session itself would have written: the same
/// `<root>/goals` journal, the same session and branch identity, opened
/// with the same reader `ChatSession` uses.
fn seeded_root(name: &str) -> PathBuf {
    let dir = scratch(name);
    {
        let mut goals = goals::GoalLedger::open(
            &dir.join("goals"),
            corelib::SessionId::new("chat").expect("the session id the CLI writes under"),
            corelib::BranchId::new("b").expect("the branch the CLI writes under"),
            goals::JournalConfig::default(),
        )
        .expect("the fixture ledger opens");
        goals
            .open_goal("ship the argv goal reads")
            .expect("a goal opens");
        goals
            .report(
                45,
                "reading the reader",
                "wiring the verbs",
                Some("build+2"),
            )
            .expect("a report lands");
    }
    dir
}

fn run(args: &[&str]) -> Output {
    Command::new(wisp()).args(args).output().expect("wisp runs")
}

/// Runs the binary, retrying a bounded number of times when the only
/// thing wrong is a lock held by *this* test process: a sibling test's
/// spawned child inherits an open descriptor and keeps the fixture's lock
/// held after the test that opened it has dropped its ledger. That is a
/// descriptor artifact of running tests in one binary, not a ledger fact,
/// so the assertion under it still has to be about the ledger.
fn run_stable(args: &[&str]) -> Output {
    let start = std::time::Instant::now();
    loop {
        let output = run(args);
        let stderr = String::from_utf8_lossy(&output.stderr);
        let ours = stderr.contains("session kernel lock held")
            && stderr.contains(&std::process::id().to_string());
        if output.status.success() || !ours || start.elapsed() > std::time::Duration::from_secs(5) {
            return output;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn root_str(root: &Path) -> String {
    root.display().to_string()
}

#[test]
fn an_operator_reads_the_active_goal_and_its_progress_from_a_shell() {
    let dir = seeded_root("wisp-goals-cli-read");
    let root = root_str(&dir);

    let status = run_stable(&["goals", "status", &root]);
    assert!(status.status.success(), "{status:?}");
    assert_eq!(
        stdout_of(&status),
        "active goal: goal-1\nobjective: ship the argv goal reads\n"
    );

    let progress = run_stable(&["goals", "progress", &root]);
    assert!(progress.status.success(), "{progress:?}");
    let text = stdout_of(&progress);
    assert!(text.contains("goal: goal-1\n"), "{text}");
    assert!(text.contains("percent: 45\n"), "{text}");
    assert!(text.contains("current: reading the reader\n"), "{text}");
    assert!(text.contains("next: wiring the verbs\n"), "{text}");
    assert!(text.contains("checkpoint: build+2\n"), "{text}");

    let cursor = run_stable(&["goals", "cursor", &root]);
    assert!(cursor.status.success(), "{cursor:?}");
    assert_eq!(stdout_of(&cursor), "cursor: 2\nrecords: 2\n");
}

/// The machine-readable form carries the same facts, one object per
/// line, and a value with a newline in it stays on that line.
#[test]
fn the_json_form_is_one_object_per_line() {
    let dir = seeded_root("wisp-goals-cli-json");
    let root = root_str(&dir);
    for (verb, expected) in [
        ("status", "\"active\":{\"goal\":\"goal-1\""),
        ("progress", "\"progress\":{\"percent\":45"),
        ("cursor", "\"cursor\":2,\"records\":2"),
    ] {
        let output = run_stable(&["goals", verb, &root, "--json"]);
        assert!(output.status.success(), "{verb}: {output:?}");
        let text = stdout_of(&output);
        assert_eq!(text.lines().count(), 1, "{verb} prints one line: {text}");
        assert!(text.contains(expected), "{verb}: {text}");
        assert!(
            text.contains(&format!("\"view\":\"{verb}\"")),
            "{verb}: {text}"
        );
        assert!(
            text.starts_with('{') && text.trim_end().ends_with('}'),
            "{verb} is a JSON object: {text}"
        );
    }
    // A multi-line field is escaped, so the object stays one line.
    let multiline = scratch("wisp-goals-cli-multiline");
    {
        let mut goals = goals::GoalLedger::open(
            &multiline.join("goals"),
            corelib::SessionId::new("chat").expect("session id"),
            corelib::BranchId::new("b").expect("branch id"),
            goals::JournalConfig::default(),
        )
        .expect("the fixture ledger opens");
        goals.open_goal("one\ntwo").expect("a goal opens");
    }
    let output = run_stable(&["goals", "status", &root_str(&multiline), "--json"]);
    assert_eq!(stdout_of(&output).lines().count(), 1, "still one line");
    assert!(
        stdout_of(&output).contains("\"objective\":\"one\\ntwo\""),
        "{}",
        stdout_of(&output)
    );
}

/// The fail-closed half of the contract: a journal that will not replay
/// is unreadable, exits non-zero, says so, and names the repair — never a
/// quiet "no active goal".
#[test]
fn a_corrupt_ledger_fails_closed_with_the_repair_named() {
    let dir = seeded_root("wisp-goals-cli-corrupt");
    let root = root_str(&dir);
    std::fs::write(dir.join("goals/seg-000009.wispj"), b"not a journal frame")
        .expect("the corrupt fixture lands");

    for verb in ["status", "progress", "cursor"] {
        let output = run_stable(&["goals", verb, &root]);
        assert_eq!(
            output.status.code(),
            Some(1),
            "{verb} exits non-zero: {output:?}"
        );
        assert!(
            stdout_of(&output).is_empty(),
            "{verb} prints nothing on stdout when it cannot answer"
        );
        let stderr = stderr_of(&output);
        assert!(stderr.contains("is unreadable"), "{verb}: {stderr}");
        assert!(
            stderr.contains("wisp goals quarantine"),
            "{verb} names the repair: {stderr}"
        );
        assert!(
            !stderr.contains("no active goal"),
            "{verb} must never read as empty: {stderr}"
        );
    }

    // The machine-readable failure is an object, so a script can branch
    // without parsing prose.
    let output = run_stable(&["goals", "status", &root, "--json"]);
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stderr = stderr_of(&output);
    assert!(
        stderr.contains("\"error\":\"goal-ledger-unreadable\""),
        "{stderr}"
    );
    assert!(
        stderr.contains(&format!("\"repair\":\"wisp goals quarantine {root}")),
        "{stderr}"
    );
}

/// Inspecting a root that has never run a goal is a no-op on disk: the
/// read must not be the thing that creates a ledger.
#[test]
fn reading_an_empty_root_creates_nothing() {
    let dir = scratch("wisp-goals-cli-empty");
    let root = root_str(&dir);
    for verb in ["status", "progress", "cursor"] {
        let output = run_stable(&["goals", verb, &root]);
        assert!(output.status.success(), "{verb}: {output:?}");
        assert_eq!(
            stdout_of(&output),
            format!("no goal ledger at {}/goals\n", root)
        );
    }
    assert!(
        !dir.join("goals").exists(),
        "the read verbs must not materialise a ledger"
    );
    let json = run_stable(&["goals", "status", &root, "--json"]);
    assert!(stdout_of(&json).contains("\"present\":false"), "{json:?}");
}

/// The grammar is closed: a mistyped verb or flag is a usage error (exit
/// 2), never a session root that happens to be spelled like a flag.
#[test]
fn a_mistyped_goals_line_is_a_usage_error() {
    for args in [
        vec!["goals", "stauts"],
        vec!["goals", "status", "--verbose"],
        vec!["goals", "status", "a", "b"],
        vec!["goals"],
        vec!["goals", "quarantine", "--json"],
    ] {
        let output = run(&args);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(
            stdout_of(&output).is_empty(),
            "a usage error prints nothing on stdout: {args:?}"
        );
        assert!(
            stderr_of(&output).contains("usage: wisp goals"),
            "{args:?}: {}",
            stderr_of(&output)
        );
    }
}

/// The repair still behaves exactly as its own contract says after the
/// reads moved into the same module: the directory is renamed aside, the
/// bytes stay, and the next read answers "no active goal" because the
/// ledger that held the goal is no longer there.
#[test]
fn the_repair_still_answers_the_reads_after_quarantine() {
    let dir = seeded_root("wisp-goals-cli-repair");
    let root = root_str(&dir);
    let output = run_stable(&["goals", "quarantine", &root]);
    assert!(output.status.success(), "{output:?}");
    assert!(
        stdout_of(&output).contains("goal ledger quarantined at "),
        "{}",
        stdout_of(&output)
    );
    assert!(!dir.join("goals").exists(), "the ledger was moved aside");
    assert_eq!(
        stdout_of(&run_stable(&["goals", "status", &root])),
        format!("no goal ledger at {root}/goals\n"),
        "the quarantined ledger is no longer the session's"
    );
    // Every byte is kept for inspection, not deleted.
    let kept: Vec<PathBuf> = std::fs::read_dir(&dir)
        .expect("the root lists")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("goals.quarantined-"))
        })
        .collect();
    assert_eq!(kept.len(), 1, "exactly one quarantine directory: {kept:?}");
    let segments: Vec<PathBuf> = std::fs::read_dir(&kept[0])
        .expect("the quarantine lists")
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("seg-") && name.ends_with(".wispj"))
        })
        .collect();
    assert!(
        !segments.is_empty(),
        "the quarantined bytes are kept, not deleted: {:?}",
        segments
    );
}

/// The goal ledger's budget is the goal stream's share, not the
/// session's.
///
/// The budget was measured against the whole session root, so a
/// session whose own journal had passed 8 MiB could no longer open
/// its goal ledger at all: every goal command failed permanently
/// while the goal journal was still empty.
#[test]
fn a_session_past_the_goal_budget_can_still_open_its_goal_ledger() {
    let dir = scratch("goal-budget");
    std::fs::create_dir_all(&dir).expect("root");
    // A turn journal already past the goal ledger's 8 MiB budget.
    std::fs::write(dir.join("seg-0.wispj"), vec![0u8; 9 << 20]).expect("the turn journal");
    let mut goals = goals::GoalLedger::open(
        &dir.join("goals"),
        corelib::SessionId::new("chat").expect("the session id the CLI writes under"),
        corelib::BranchId::new("b").expect("the branch the CLI writes under"),
        goals::JournalConfig::default(),
    )
    .expect("the goal ledger opens in a session past the goal budget");
    goals.open_goal("still workable").expect("a goal opens");
}
