//! Fleet fixtures: many sessions, one observer, isolated state.

use fleet::{spawn, spawn_with_cancellation, FleetSpec, RunOutcome, ScriptEvent, WorkerState};
use std::sync::{atomic::AtomicBool, Arc};

fn work_script(tool: &str) -> Vec<ScriptEvent> {
    vec![
        ScriptEvent::Text("fleet check-in".to_string()),
        ScriptEvent::ToolCall {
            id: "call-1".to_string(),
            name: tool.to_string(),
            args: b"{}".to_vec(),
        },
        ScriptEvent::TurnEnd,
        ScriptEvent::RunEnd,
    ]
}

fn spec(sessions: usize, tools: &[&str], tool: &str) -> FleetSpec {
    FleetSpec {
        sessions,
        // The pool is as wide as the fleet: the fixtures want every
        // session running at once.
        concurrency: sessions,
        turns_each: 8,
        tools: tools.iter().map(|name| name.to_string()).collect(),
        scripts: (0..sessions).map(|_| work_script(tool)).collect(),
        project: None,
    }
}

fn scratch(name: &str) -> std::path::PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wisp-fleet-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).expect("scratch");
    dir
}

#[test]
fn fleet_runs_many_sessions_under_one_observer() {
    let dir = scratch("many");
    let (handle, mut observer) = spawn(&dir, &spec(8, &["echo"], "echo")).expect("spawn");
    // Poll mid-run: only liveness, no count assertions — scheduling varies.
    let _ = observer.poll();
    handle.join();
    let mut reports = observer.poll();
    reports.sort_by(|a, b| a.session.cmp(&b.session));
    assert_eq!(reports.len(), 8, "one report per session");
    for (i, report) in reports.iter().enumerate() {
        assert_eq!(report.session, format!("s-{i}"), "session {i} named");
        assert!(report.opened, "session {i} opened");
        assert_eq!(report.error, None, "session {i} clean");
        assert_eq!(report.outcome, Some(RunOutcome::Completed));
        assert_eq!(report.calls_settled, 1, "session {i} settled its call");
        assert_eq!(report.calls_denied, 0);
        assert!(report.turns_completed >= 1);
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn cancelled_queued_briefs_have_terminal_rows_without_opening_journals() {
    let dir = scratch("cancelled");
    let mut spec = spec(3, &["echo"], "echo");
    spec.concurrency = 1;
    let cancel = Arc::new(AtomicBool::new(true));
    let (handle, mut observer) = spawn_with_cancellation(&dir, &spec, cancel).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 3);
    for report in reports {
        assert_eq!(report.state(), WorkerState::Cancelled);
        assert_eq!(report.outcome, Some(RunOutcome::Cancelled));
        assert!(!report.opened);
        assert_eq!(report.error, None);
        assert_eq!(report.calls_settled, 0);
        assert!(!dir.join(&report.session).join("segments").exists());
    }
    std::fs::remove_dir_all(&dir).expect("remove scratch fleet");
}

#[test]
fn fleet_counts_denied_calls_without_losing_the_session() {
    let dir = scratch("denied");
    // Script calls a tool the session never committed: the approval
    // gate refuses, the session still completes.
    let (handle, mut observer) = spawn(&dir, &spec(2, &["echo"], "ghost")).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 2);
    for report in &reports {
        assert!(report.opened);
        assert_eq!(report.error, None);
        assert_eq!(report.calls_settled, 0);
        assert_eq!(report.calls_denied, 1, "unknown tool refused: {report:?}");
    }
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn fleet_refuses_out_of_bound_session_counts() {
    let dir = scratch("bounds");
    let tools = vec!["echo".to_string()];
    let script = work_script("echo");
    let zero = FleetSpec {
        sessions: 0,
        concurrency: 1,
        turns_each: 8,
        tools: tools.clone(),
        scripts: vec![script.clone()],
        project: None,
    };
    assert!(spawn(&dir, &zero).is_err(), "zero sessions refused");
    let huge = FleetSpec {
        sessions: 101,
        concurrency: 1,
        turns_each: 8,
        tools: tools.clone(),
        scripts: vec![script.clone()],
        project: None,
    };
    let error = spawn(&dir, &huge).expect_err("101 sessions must exceed the fleet cap");
    assert!(
        error.contains("fleet sessions 101 outside 1..=100"),
        "{error}"
    );
    // The pool has its own bounds: a fleet with no workers never runs,
    // and a pool wider than the cap is a fleet that opens more than it
    // should.
    let no_workers = FleetSpec {
        sessions: 2,
        concurrency: 0,
        turns_each: 8,
        tools: tools.clone(),
        scripts: vec![script.clone(), script.clone()],
        project: None,
    };
    assert!(
        spawn(&dir, &no_workers).is_err(),
        "a pool with no workers refused"
    );
    let wide_pool = FleetSpec {
        sessions: 2,
        concurrency: 65,
        turns_each: 8,
        tools,
        scripts: vec![script.clone(), script.clone()],
        project: None,
    };
    assert!(
        spawn(&dir, &wide_pool).is_err(),
        "a pool wider than the cap refused"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The doc's isolation claim, stated as the code implements it.
///
/// `spawn` creates every `s-{i}` root before starting any thread, so
/// a root it cannot create fails the whole spawn. The per-session
/// `opened: false` + `error` path exists in `run_one` but is not
/// reachable this way — the doc used to claim an `OpenFailed`
/// outcome and a per-session report that never occurs.
///
/// Also pins the happy path: every session opens, and no session
/// carries an error or a stray outcome.
#[test]
fn spawn_refuses_a_blocked_root_rather_than_reporting_per_session() {
    let dir = scratch("blocked-root");
    let good = spec(4, &["echo"], "echo");

    // Happy path first: four sessions, all opened, all clean.
    let (handle, mut observer) = spawn(&dir, &good).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 4, "one report per session: {reports:?}");
    for report in &reports {
        assert!(report.opened, "{} opened: {report:?}", report.session);
        assert_eq!(report.error, None, "{} has no error", report.session);
        assert_eq!(
            report.outcome,
            Some(RunOutcome::Completed),
            "{} completed",
            report.session
        );
    }

    // Block one root with a regular file: spawn refuses outright, and
    // no observer/handle pair is produced to report per-session. The
    // error names the session that could not get a root, so an
    // operator can see which root is at fault without a fixture per
    // session.
    let blocked = dir.join("s-1");
    std::fs::remove_dir_all(&blocked).expect("rm root");
    std::fs::write(&blocked, b"not a directory").expect("block");
    let refused = spawn(&dir, &good);
    let refusal = refused.expect_err("blocked root refuses the fleet");
    assert!(
        refusal.contains("s-1"),
        "the refusal names the root at fault: {refusal:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The states a worker can be in, and the words they carry.
///
/// The vocabulary is the operator's: one word per row, and the word
/// says what to do next.
#[test]
fn a_worker_whose_call_waited_for_a_human_reads_waiting_for_a_human() {
    let dir = scratch("waiting");
    // The destructive gate is armed, so a call to an execution-shaped
    // tool asks first. Nobody answers in a headless fleet, so the call
    // is denied — and the worker is left waiting for a person.
    let scripts = vec![vec![
        ScriptEvent::Text("fleet check-in".to_string()),
        ScriptEvent::ToolCall {
            id: "call-1".to_string(),
            name: "fleet/exec".to_string(),
            args: b"{}".to_vec(),
        },
        ScriptEvent::TurnEnd,
        ScriptEvent::RunEnd,
    ]];
    let spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 8,
        tools: vec!["fleet/exec".to_string()],
        scripts,
        project: None,
    };
    let (handle, mut observer) = spawn(&dir, &spec).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert_eq!(
        report.calls_denied, 1,
        "the asked call was denied: {report:?}"
    );
    assert_eq!(
        report.state(),
        fleet::WorkerState::WaitingForHuman,
        "a denied call leaves the worker waiting for a human: {report:?}"
    );
    assert!(
        report.state().needs_a_human(),
        "and that is the state a person can unblock"
    );
    // The denial outranks the run's own completion: the turn ended,
    // but the thing that needs a person did not.
    assert_eq!(report.outcome, Some(RunOutcome::Completed));
    std::fs::remove_dir_all(&dir).ok();
}

/// A worker whose run stopped without delivering is verifying, not
/// failed: the work is unfinished and unproven, which is a different
/// fact from broken.
#[test]
fn a_worker_that_ran_out_of_turns_reads_verifying() {
    let dir = scratch("verifying");
    // The script never ends the run, so the loop exhausts its turn
    // budget and stops mid-work.
    let scripts = vec![vec![
        ScriptEvent::Text("fleet check-in".to_string()),
        ScriptEvent::TurnEnd,
    ]];
    let spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 2,
        tools: vec!["fleet/echo".to_string()],
        scripts,
        project: None,
    };
    let (handle, mut observer) = spawn(&dir, &spec).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert_eq!(
        report.outcome,
        Some(RunOutcome::TurnLimit),
        "the worker ran out of turns: {report:?}"
    );
    assert_eq!(
        report.state(),
        fleet::WorkerState::Verifying,
        "unfinished work is verifying, not failed: {report:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A finished worker reads done, and a broken one reads failed.
#[test]
fn a_finished_worker_reads_done_and_a_broken_one_reads_failed() {
    let dir = scratch("done");
    let (handle, mut observer) = spawn(&dir, &spec(1, &["echo"], "echo")).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        reports[0].state(),
        fleet::WorkerState::Done,
        "a completed run is done: {reports:?}"
    );
    std::fs::remove_dir_all(&dir).ok();

    // A session that never opened is failed, whatever else it says.
    let broken = fleet::SessionReport {
        session: "s-0".to_string(),
        opened: false,
        outcome: None,
        turns_completed: 0,
        calls_settled: 0,
        calls_failed: 0,
        calls_denied: 0,
        error: Some("open: refused".to_string()),
    };
    assert_eq!(broken.state(), fleet::WorkerState::Failed);
}

/// One brief per worker: a fleet whose briefs do not match its
/// workers is refused, because a fleet that repeats a brief is a
/// fixture pretending to be a fleet.
#[test]
fn a_fleet_whose_briefs_do_not_match_its_workers_is_refused() {
    let dir = scratch("briefs");
    let mut mismatched = spec(3, &["echo"], "echo");
    mismatched.scripts = vec![work_script("echo")];
    let refusal = spawn(&dir, &mismatched).expect_err("one brief for three workers refuses");
    assert!(
        refusal.contains("briefs"),
        "the refusal names the briefs: {refusal:?}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The fleet's rows are the fleet *now*, not only the workers that
/// happen to be running.
///
/// A pool is wider than one worker as often as not, and the briefs
/// that have not had their turn are **queued** — a state of their
/// own, not a failure and not a run. Every session is a row from the
/// first moment, and the row says which of the three it is.
///
/// The first poll below cannot assert an all-`Queued` table: worker
/// threads start reporting the moment `spawn` returns, so that table
/// exists only in the scheduling window before the first worker
/// reports, and under load the observer lands after it. What the
/// product guarantees — a row per session from the start, never a
/// failure, no counts on a queued row — is what the poll asserts.
#[test]
fn every_session_is_a_row_from_the_start_and_a_queued_one_is_not_a_failure() {
    let dir = scratch("queued");
    let mut bounded = spec(4, &["echo"], "echo");
    // One worker, four briefs: the fleet cannot open them all at
    // once, which is the whole point of a pool.
    bounded.concurrency = 1;
    let (handle, mut observer) = spawn(&dir, &bounded).expect("spawn");
    let queued = observer.poll();
    assert_eq!(
        queued.len(),
        4,
        "every session is a row from the start: {queued:?}"
    );
    for report in &queued {
        assert_ne!(
            report.state(),
            fleet::WorkerState::Failed,
            "a brief that has not run is never a failure: {report:?}"
        );
        if report.state() == fleet::WorkerState::Queued {
            assert!(
                !report.counts_known(),
                "and a queued brief has no counts to report: {report:?}"
            );
        }
    }
    handle.join();
    let finished = observer.poll();
    assert_eq!(finished.len(), 4, "still one row per session: {finished:?}");
    for report in &finished {
        assert_eq!(
            report.state(),
            fleet::WorkerState::Done,
            "every brief ran to the end: {report:?}"
        );
        assert!(
            report.counts_known(),
            "and the counts are known: {report:?}"
        );
    }
    std::fs::remove_dir_all(&dir).ok();
}

/// The pool bounds what is open at once.
///
/// A fleet of a hundred agents is a hundred agents' worth of resident
/// bytes when every one of them is open. The pool is the lever: the
/// briefs queue and a worker takes the next one when it finishes.
#[test]
fn the_pool_bounds_the_workers_that_run_at_once() {
    let dir = scratch("pool");
    let mut bounded = spec(6, &["echo"], "echo");
    bounded.concurrency = 2;
    let (handle, mut observer) = spawn(&dir, &bounded).expect("spawn");
    // While the fleet runs, no more than the pool's width may be
    // running at once. The rows say which are running, so the widest
    // running set is a fact the observer can answer.
    let mut widest = 0;
    for _ in 0..200 {
        let rows = observer.poll();
        let running = rows
            .iter()
            .filter(|row| row.state() == fleet::WorkerState::Running)
            .count();
        widest = widest.max(running);
        if handle.is_finished() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
    handle.join();
    let rows = observer.poll();
    assert_eq!(rows.len(), 6, "one row per session: {rows:?}");
    assert!(
        widest <= 2,
        "the pool bounds the running workers: {widest} were running at once"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// Locates a git binary through `PATH`: the worktree side takes an
/// absolute argv and never searches, so the harness resolves it the
/// way the supervisor does.
fn git_binary() -> std::path::PathBuf {
    for dir in std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()) {
        let candidate = dir.join("git");
        if candidate.is_file() {
            return candidate;
        }
    }
    panic!("no git on PATH for fixtures");
}

fn git(repo: &std::path::Path, args: &[&str]) {
    let status = std::process::Command::new(git_binary())
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", repo.join("no-such-global-config"))
        .status()
        .expect("git runs");
    assert!(status.success(), "git {args:?} succeeds in {repo:?}");
}

/// A repository with one commit for a fleet to cultivate: the base
/// the workers' branches fork from and merge back into.
fn seed_repo(dir: &std::path::Path) -> std::path::PathBuf {
    let repo = dir.join("repo");
    std::fs::create_dir_all(&repo).expect("repo dir");
    git(&repo, &["init", "-b", "main"]);
    git(
        &repo,
        &[
            "-c",
            "user.name=wisp-test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "--allow-empty",
            "-m",
            "base",
        ],
    );
    repo
}

/// Real pool workers each run on their own `wisp/<name>` tree: three
/// sessions over a pool of two, each writing its own file through
/// `fs/write`, and every finished branch merged back — the base holds
/// all three files, the branches exist, and each branch's own commit
/// touches only its own file.
#[test]
fn fleet_workers_cultivate_their_own_trees_and_merge_back() {
    let dir = scratch("worktrees");
    let repo = seed_repo(&dir);
    let sessions = 3;
    let scripts: Vec<Vec<ScriptEvent>> = (0..sessions)
        .map(|index| {
            let args =
                format!("{{\"path\": \"worker-{index}.txt\", \"content\": \"from s-{index}\\n\"}}");
            vec![
                ScriptEvent::Text(format!("worker {index} check-in")),
                ScriptEvent::ToolCall {
                    id: format!("call-{index}"),
                    name: "fs/write".to_string(),
                    args: args.into_bytes(),
                },
                ScriptEvent::TurnEnd,
                ScriptEvent::RunEnd,
            ]
        })
        .collect();
    let spec = FleetSpec {
        sessions,
        concurrency: 2,
        turns_each: 8,
        tools: vec!["fs/write".to_string()],
        scripts,
        project: Some(repo.clone()),
    };
    let fleet_dir = dir.join("fleet");
    let (handle, mut observer) = spawn(&fleet_dir, &spec).expect("spawn");
    handle.join();
    let mut reports = observer.poll();
    reports.sort_by(|a, b| a.session.cmp(&b.session));
    assert_eq!(reports.len(), sessions, "one report per session");
    for (index, report) in reports.iter().enumerate() {
        assert_eq!(report.session, format!("s-{index}"));
        assert!(report.opened, "session {index} opened: {report:?}");
        assert_eq!(report.error, None, "session {index} clean: {report:?}");
        assert_eq!(report.outcome, Some(RunOutcome::Completed));
        assert_eq!(
            report.calls_settled, 1,
            "session {index} wrote its file: {report:?}"
        );
    }
    // Every finished branch merged back: the base holds all three files.
    for index in 0..sessions {
        let path = repo.join(format!("worker-{index}.txt"));
        let content = std::fs::read_to_string(&path)
            .unwrap_or_else(|_| panic!("worker {index}'s file merged to the base"));
        assert_eq!(content, format!("from s-{index}\n"));
    }
    // The branches exist under the namespace, one per worker.
    for index in 0..sessions {
        let status = std::process::Command::new(git_binary())
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "--verify", &format!("wisp/s-{index}")])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .expect("git runs");
        assert!(status.success(), "branch wisp/s-{index} exists");
    }
    // Each branch's own commit touches only its own file: a tree
    // forked after an earlier landing inherits that work from a main
    // that moved, but the worker authored exactly its own file — the
    // trees isolate uncommitted work, not merged history.
    for index in 0..sessions {
        let out = std::process::Command::new(git_binary())
            .arg("-C")
            .arg(&repo)
            .args([
                "show",
                "--name-only",
                "--format=",
                &format!("wisp/s-{index}"),
            ])
            .output()
            .expect("git runs");
        assert!(out.status.success(), "git show reads wisp/s-{index}");
        let files: Vec<&str> = std::str::from_utf8(&out.stdout)
            .expect("filenames are UTF-8")
            .lines()
            .collect();
        assert_eq!(
            files,
            [format!("worker-{index}.txt")],
            "wisp/s-{index} authored only its own file"
        );
    }
    let stem = repo.file_name().expect("repo name").to_string_lossy();
    let trees = repo
        .parent()
        .expect("repo parent")
        .join(format!("{stem}-worktrees"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&trees).ok();
}

/// A cultivating worker still answers to the worker authority
/// policy: `fs/*` is what the tree executor serves and is pinned to
/// Allow, while an execution-shaped call is classified destructive,
/// asks a human who is not there, and is denied — the worker reads
/// as waiting for a human rather than failing as unavailable.
#[test]
fn a_cultivating_worker_denies_an_execution_shaped_call_headless() {
    let dir = scratch("cultivation-denial");
    let repo = seed_repo(&dir);
    let spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 4,
        tools: vec!["fleet/run".to_string()],
        scripts: vec![vec![
            ScriptEvent::Text("worker tries to run".to_string()),
            ScriptEvent::ToolCall {
                id: "exec-1".to_string(),
                name: "fleet/run".to_string(),
                args: b"{}".to_vec(),
            },
            ScriptEvent::TurnEnd,
            ScriptEvent::RunEnd,
        ]],
        project: Some(repo.clone()),
    };
    let fleet_dir = dir.join("fleet");
    let (handle, mut observer) = spawn(&fleet_dir, &spec).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 1, "one report per session: {reports:?}");
    let report = &reports[0];
    assert!(report.opened, "session opened: {report:?}");
    assert_eq!(report.error, None, "denial is not an error: {report:?}");
    assert_eq!(
        report.calls_denied, 1,
        "execution-shaped call is denied: {report:?}"
    );
    assert_eq!(
        report.state(),
        WorkerState::WaitingForHuman,
        "the denied call leaves the worker waiting for a human: {report:?}"
    );
    let stem = repo.file_name().expect("repo name").to_string_lossy();
    let trees = repo
        .parent()
        .expect("repo parent")
        .join(format!("{stem}-worktrees"));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::remove_dir_all(&trees).ok();
}

fn journal_markers(root: &std::path::Path, session: &str) -> Vec<looplib::TurnOutcome> {
    let id = corelib::SessionId::new(session).expect("valid session id");
    let mut outcomes = Vec::new();
    let _ = corelib::segments::replay_session_dir(&root.join("segments"), &id, |item| {
        if let corelib::journal::ReplayItem::Record(record) = item {
            if let Some(marker) =
                looplib::TurnMarker::parse(&record.event().payload, record.event().sequence)
            {
                outcomes.push(marker.outcome);
            }
        }
        true
    });
    outcomes
}

#[test]
fn cancel_stops_an_active_loop_journals_cancelled_turn_and_releases_the_root() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let dir = scratch("active-cancel");
    let spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 100_000,
        tools: Vec::new(),
        scripts: vec![vec![
            ScriptEvent::Text("tick".to_string()),
            ScriptEvent::TurnEnd,
        ]],
        project: None,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    let (handle, mut observer) =
        spawn_with_cancellation(&dir, &spec, Arc::clone(&cancel)).expect("spawn");
    let root = dir.join("s-0");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let rows = observer.poll();
        let running = rows.iter().any(|row| row.state() == WorkerState::Running);
        if running && !journal_markers(&root, "s-0").is_empty() {
            break;
        }
        if handle.is_finished() {
            panic!("worker finished before cancel was raised: {rows:?}");
        }
        if Instant::now() >= deadline {
            cancel.store(true, Ordering::SeqCst);
            handle.join();
            panic!("worker never reached its first turn: {rows:?}");
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    cancel.store(true, Ordering::SeqCst);
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), 1);
    let report = &reports[0];
    assert!(report.opened);
    assert_eq!(
        report.outcome,
        Some(RunOutcome::Cancelled),
        "an active worker stops with the common cancelled outcome: {report:?}"
    );
    assert_eq!(report.state(), WorkerState::Verifying);
    let markers = journal_markers(&root, "s-0");
    assert!(
        markers.contains(&looplib::TurnOutcome::Cancelled),
        "the interrupted turn is durably finalized as cancelled: {markers:?}"
    );

    let resumed_spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 8,
        tools: vec!["echo".to_string()],
        scripts: vec![work_script("echo")],
        project: None,
    };
    let (resumed, mut resumed_observer) =
        spawn(&dir, &resumed_spec).expect("the cleaned-up root can be reopened");
    resumed.join();
    let rows = resumed_observer.poll();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, Some(RunOutcome::Completed));
    assert!(rows[0].opened);
    std::fs::remove_dir_all(&dir).ok();
}

/// Cancellation and recovery repeat under the same supervisor contract
/// as exec: cancel settles the active worker durably, the released root
/// reacquires and completes, and a second cancel during that recovery
/// stops it again the same way — the contract holds on every repeat,
/// not only the first.
#[test]
fn cancellation_and_recovery_repeat_under_the_supervisor_contract() {
    use std::sync::atomic::Ordering;
    use std::time::{Duration, Instant};

    let dir = scratch("cancel-repeat");
    let spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 100_000,
        tools: Vec::new(),
        scripts: vec![vec![
            ScriptEvent::Text("tick".to_string()),
            ScriptEvent::TurnEnd,
        ]],
        project: None,
    };
    let root = dir.join("s-0");
    let marker_count = || journal_markers(&root, "s-0").len();

    let first_cancel = Arc::new(AtomicBool::new(false));
    {
        let (handle, mut observer) =
            spawn_with_cancellation(&dir, &spec.clone(), Arc::clone(&first_cancel)).expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows = observer.poll();
            let running = rows.iter().any(|row| row.state() == WorkerState::Running);
            if running && !journal_markers(&root, "s-0").is_empty() {
                break;
            }
            if handle.is_finished() {
                panic!("worker finished before cancel was raised");
            }
            if Instant::now() >= deadline {
                first_cancel.store(true, Ordering::SeqCst);
                handle.join();
                panic!("worker never reached its first turn");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        first_cancel.store(true, Ordering::SeqCst);
        handle.join();
        let reports = observer.poll();
        assert_eq!(reports[0].outcome, Some(RunOutcome::Cancelled));
        assert_eq!(reports[0].state(), WorkerState::Verifying);
        assert!(
            journal_markers(&root, "s-0")
                .iter()
                .copied()
                .any(|outcome| outcome == looplib::TurnOutcome::Cancelled),
            "the first cancel finalizes the turn durably cancelled"
        );
    }

    // Recovery: the released root reacquires and completes.
    let recovered_spec = FleetSpec {
        sessions: 1,
        concurrency: 1,
        turns_each: 8,
        tools: vec!["echo".to_string()],
        scripts: vec![work_script("echo")],
        project: None,
    };
    {
        let (handle, mut observer) = spawn(&dir, &recovered_spec).expect("recovery spawns");
        handle.join();
        let rows = observer.poll();
        assert_eq!(rows[0].outcome, Some(RunOutcome::Completed));
        assert!(rows[0].opened);
        assert_eq!(rows[0].error, None);
    }
    let after_recovery = marker_count();

    // Repeat: a second cancel during an active loop stops it again,
    // durably, the same way.
    let second_cancel = Arc::new(AtomicBool::new(false));
    {
        let (handle, mut observer) =
            spawn_with_cancellation(&dir, &spec.clone(), Arc::clone(&second_cancel))
                .expect("spawn");
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let rows = observer.poll();
            let running = rows.iter().any(|row| row.state() == WorkerState::Running);
            if running && journal_markers(&root, "s-0").len() > after_recovery {
                break;
            }
            if handle.is_finished() {
                panic!("worker finished before the second cancel was raised");
            }
            if Instant::now() >= deadline {
                second_cancel.store(true, Ordering::SeqCst);
                handle.join();
                panic!("worker never reached its next turn");
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        second_cancel.store(true, Ordering::SeqCst);
        handle.join();
        let reports = observer.poll();
        assert_eq!(reports[0].outcome, Some(RunOutcome::Cancelled));
        assert!(
            journal_markers(&root, "s-0")
                .iter()
                .copied()
                .filter(|outcome| *outcome == looplib::TurnOutcome::Cancelled)
                .count()
                >= 2,
            "the second cancel journals its own cancelled turn marker"
        );
    }

    // And the root releases again: one more recovery completes.
    let (handle, mut observer) = spawn(&dir, &recovered_spec).expect("second recovery spawns");
    handle.join();
    let rows = observer.poll();
    assert_eq!(rows[0].outcome, Some(RunOutcome::Completed));
    std::fs::remove_dir_all(&dir).ok();
}
