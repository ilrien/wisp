//! Fleet argv gate: `wisp fleet run` runs N sessions under one
//! observer and persists text rows; `wisp fleet status` renders the
//! same rows without touching a journal.

use fleet::{FleetSpec, ScriptEvent};
use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wisp-fleet-argv-test-{}-{name}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run(args: &[&str], dir: &Path) -> (bool, String, String) {
    let _ = dir;
    let output = Command::new(wisp()).args(args).output().expect("wisp runs");
    (
        output.status.success(),
        String::from_utf8(output.stdout).expect("stdout is text"),
        String::from_utf8(output.stderr).expect("stderr is text"),
    )
}

#[test]
fn fleet_run_renders_one_row_per_session_and_status_replays_them() {
    let dir = scratch("rows").join("fleet");
    let dir_arg = dir.display().to_string();
    let (ok, stdout, stderr) = run(
        &["fleet", "run", "--dir", &dir_arg, "--sessions", "3"],
        &dir,
    );
    assert!(ok, "fleet run succeeds: {stdout} {stderr}");
    for session in ["s-0", "s-1", "s-2"] {
        assert!(
            stdout.contains(&format!("{session} opened outcome=Completed")),
            "one row per session: {stdout}"
        );
    }
    // The smoke script settles one echo call per session.
    assert!(stdout.contains("settled=1"), "{stdout}");
    assert!(
        stdout.contains("fleet: 3/3 opened, 3 completed"),
        "{stdout}"
    );
    // Rows persist beside the session roots, and status replays the
    // same rows without running anything.
    assert!(dir.join("fleet-status.tsv").is_file(), "rows persist");
    let (ok, status_out, status_err) = run(&["fleet", "status", "--dir", &dir_arg], &dir);
    assert!(ok, "fleet status succeeds: {status_out} {status_err}");
    assert_eq!(status_out, stdout, "status replays the run rows");
}

#[cfg(unix)]
#[test]
fn sigint_settles_active_and_queued_workers_in_the_final_snapshot() {
    use std::os::unix::fs::PermissionsExt;

    let dir = testsupport::scratch::scratch("wisp-fleet-sigint");
    let root = dir.as_path();
    let repo = root.join("project");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let output = Command::new("git")
            .args(args)
            .env("HOME", root)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }

    // Trigger SIGINT at a known setup boundary, before the worker can
    // poll its provider and while the other briefs are still queued.
    let git = root.join("interrupting-git");
    std::fs::write(
        &git,
        "#!/bin/sh\nif [ \"$2:$3\" = worktree:add ]; then kill -s INT \"$PPID\" || exit 1; fi\nexec git \"$@\"\n",
    )
    .unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o700)).unwrap();
    let fleet = root.join("fleet");
    let output = Command::new(wisp())
        .args(["fleet", "run", "--dir"])
        .arg(&fleet)
        .args(["--sessions", "3", "--concurrency", "1", "--project"])
        .arg(&repo)
        .env("HOME", root)
        .env("WISP_GIT_BINARY", git)
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(1), "{output:?}");
    let stdout = String::from_utf8(output.stdout).unwrap();
    let opened: Vec<_> = stdout
        .lines()
        .filter_map(|line| {
            line.split_once(" opened outcome=Cancelled state=verifying turns=0 settled=0")
                .map(|(session, _)| session)
        })
        .collect();
    assert_eq!(opened.len(), 1, "{stdout}");
    assert_eq!(
        stdout
            .matches("NOT-OPENED outcome=Cancelled state=cancelled")
            .count(),
        2,
        "{stdout}"
    );
    for session in ["s-0", "s-1", "s-2"] {
        assert_eq!(
            fleet.join(session).join("segments").is_dir(),
            opened[0] == session
        );
    }

    let (ok, status, stderr) = run(
        &[
            "fleet",
            "status",
            "--dir",
            fleet.to_str().unwrap(),
            "--follow",
        ],
        &fleet,
    );
    assert!(ok, "{stderr}");
    assert_eq!(status, stdout);
    let snapshot = std::fs::read_to_string(fleet.join("fleet-status.tsv")).unwrap();
    assert!(
        snapshot.ends_with("# wisp fleet status: done\n"),
        "{snapshot}"
    );

    // Cleanup released the writer locks: a second fleet run reacquires
    // the old session root and completes a turn in it.
    let (ok, second, stderr) = run(
        &[
            "fleet",
            "run",
            "--dir",
            fleet.to_str().unwrap(),
            "--sessions",
            "1",
        ],
        root,
    );
    assert!(
        ok,
        "a later fleet run reacquires the old session root: {second} {stderr}"
    );
    assert!(
        second.contains("s-0 opened outcome=Completed"),
        "the old session completed after reacquisition: {second}"
    );
}

/// RD-27 residual: fleet cultivation workers answer to the same
/// authority model as every other entry point, checked at the CLI
/// boundary. A cultivating worker's `fs/*` stays allowed while an
/// execution-shaped call is denied headless, so the CLI row reports
/// `waiting-for-human` instead of a failed executor call.
#[test]
fn fleet_cultivation_denies_an_execution_shaped_call_at_the_cli_boundary() {
    let dir = testsupport::scratch::scratch("wisp-fleet-cultivation-policy");
    let root = dir.as_path();
    let repo = root.join("project");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let output = Command::new("git")
            .args(args)
            .env("HOME", root)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let fleet = root.join("fleet");
    let output = Command::new(wisp())
        .args(["fleet", "run", "--dir"])
        .arg(&fleet)
        .args(["--sessions", "1", "--tools", "fleet/run", "--project"])
        .arg(&repo)
        .env("HOME", root)
        .output()
        .unwrap();
    let stdout = String::from_utf8(output.stdout).unwrap();
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert!(
        output.status.success(),
        "a denied worker is not a fleet failure: {stdout} {stderr}"
    );
    assert!(
        stdout.contains("s-0 opened outcome=Completed state=waiting-for-human"),
        "the CLI row shows the policy denial: {stdout}"
    );
    assert!(stdout.contains("denied=1"), "{stdout}");
    let rows = std::fs::read_to_string(fleet.join("fleet-status.tsv")).unwrap();
    let denied_row = rows
        .lines()
        .find(|line| line.starts_with("s-0\t"))
        .expect("one row per session");
    let fields: Vec<&str> = denied_row.split('\t').collect();
    assert_eq!(fields.len(), 8, "the persisted columns: {denied_row}");
    assert_eq!(fields[1], "1", "opened");
    assert_eq!(
        fields[6], "1",
        "the persisted row carries the denial: {denied_row}"
    );
}

#[test]
fn fleet_run_refuses_bad_counts_before_writing_anything() {
    let dir = scratch("refusals").join("fleet");
    let dir_arg = dir.display().to_string();
    for count in ["0", "101"] {
        let (ok, stdout, stderr) = run(
            &["fleet", "run", "--dir", &dir_arg, "--sessions", count],
            &dir,
        );
        assert!(!ok, "sessions={count} refuses: {stdout} {stderr}");
        assert!(stderr.contains("--sessions must be"), "{stderr}");
    }
    let (ok, _, stderr) = run(&["fleet", "run", "--sessions", "2"], &dir);
    assert!(!ok, "missing --dir refuses: {stderr}");
    let file = scratch("refusals").join("not-a-dir");
    std::fs::write(&file, b"x").expect("file fixture");
    let file_arg = file.display().to_string();
    let (ok, _, stderr) = run(&["fleet", "run", "--dir", &file_arg], &dir);
    assert!(!ok, "a file for --dir refuses: {stderr}");
    assert!(
        !dir.exists() || !dir.join("fleet-status.tsv").exists(),
        "a refused run writes nothing"
    );
}

#[test]
fn a_shared_process_fleet_accepts_one_hundred_sessions() {
    let scratch = testsupport::scratch::scratch("wisp-fleet-100");
    let dir = scratch.as_path().join("fleet");
    let (ok, stdout, stderr) = run(
        &[
            "fleet",
            "run",
            "--dir",
            dir.to_str().unwrap(),
            "--sessions",
            "100",
            "--concurrency",
            "8",
            "--turns",
            "8",
        ],
        &dir,
    );
    assert!(ok, "{stdout} {stderr}");
    assert!(
        stdout.contains("fleet: 100/100 opened, 100 completed"),
        "{stdout}"
    );
    assert_eq!(
        std::fs::read_to_string(dir.join("fleet-status.tsv"))
            .unwrap()
            .lines()
            .filter(|line| !line.starts_with('#'))
            .count(),
        100
    );
}

#[test]
fn fleet_status_on_a_virgin_dir_fails_loudly() {
    let dir = scratch("virgin").join("fleet");
    std::fs::create_dir_all(&dir).expect("virgin dir");
    let dir_arg = dir.display().to_string();
    let (ok, stdout, stderr) = run(&["fleet", "status", "--dir", &dir_arg], &dir);
    assert!(!ok, "no run yet fails: {stdout} {stderr}");
    assert!(stderr.contains("fleet status: read"), "{stderr}");
}

/// The pool is the fleet's memory, and the operator sets it.
///
/// A fleet of a hundred agents is a hundred agents' worth of resident
/// bytes when every one of them is open at once. `--concurrency` is
/// the lever: the briefs queue and a worker takes the next one when it
/// finishes.
#[test]
fn the_fleet_runs_with_a_bounded_pool() {
    let dir = scratch("pool").join("fleet");
    let dir_arg = dir.display().to_string();
    let (ok, stdout, stderr) = run(
        &[
            "fleet",
            "run",
            "--dir",
            &dir_arg,
            "--sessions",
            "4",
            "--concurrency",
            "1",
        ],
        &dir,
    );
    assert!(ok, "a bounded pool runs: {stdout} {stderr}");
    // Every brief still ran: the pool bounds what is open at once, not
    // what the fleet does.
    for session in ["s-0", "s-1", "s-2", "s-3"] {
        assert!(stdout.contains(session), "every brief ran: {stdout}");
    }
    assert!(
        stdout.contains("state=done"),
        "and every worker finished: {stdout}"
    );

    // The pool has its own bounds, refused before anything is written.
    for count in ["0", "65"] {
        let (ok, stdout, stderr) = run(
            &["fleet", "run", "--dir", &dir_arg, "--concurrency", count],
            &dir,
        );
        assert!(!ok, "concurrency={count} refuses: {stdout} {stderr}");
        assert!(stderr.contains("--concurrency must be"), "{stderr}");
    }
}

/// The rows are the fleet now, not only the workers that finished.
///
/// A queued worker — a brief the pool has not reached yet — is a row
/// of its own, and it is **not** a failure: the table has to tell the
/// operator which briefs are still waiting.
#[test]
fn a_queued_worker_is_a_row_and_not_a_failure() {
    let dir = scratch("queued").join("fleet");
    let dir_arg = dir.display().to_string();
    // One worker, three briefs: the pool cannot open them all.
    let (ok, stdout, stderr) = run(
        &[
            "fleet",
            "run",
            "--dir",
            &dir_arg,
            "--sessions",
            "3",
            "--concurrency",
            "1",
        ],
        &dir,
    );
    assert!(ok, "the fleet runs: {stdout} {stderr}");

    // The status file carries a row per session, and the states are
    // the ones the fleet knows: a brief that has not had its turn is
    // queued, and the counts for a worker the fleet cannot see are
    // absent rather than zero.
    let (ok, rows, stderr) = run(&["fleet", "status", "--dir", &dir_arg], &dir);
    assert!(ok, "the rows render: {rows} {stderr}");
    assert_eq!(
        rows.lines().filter(|line| line.contains("state=")).count(),
        3,
        "one row per session: {rows}"
    );
    assert!(
        !rows.contains("state=failed"),
        "a queued worker is not a failure: {rows}"
    );
}

/// The viewport: one row per worker, with the state that says what
/// the operator should do next.
#[test]
fn the_fleet_table_shows_one_row_per_worker_with_its_state() {
    let dir = scratch("table").join("fleet");
    let dir_arg = dir.display().to_string();
    let (ok, stdout, stderr) = run(
        &["fleet", "run", "--dir", &dir_arg, "--sessions", "3"],
        &dir,
    );
    assert!(ok, "fleet run succeeds: {stdout} {stderr}");

    let (ok, table, stderr) = run(&["fleet", "status", "--dir", &dir_arg, "--table"], &dir);
    assert!(ok, "the table renders: {table} {stderr}");
    let lines: Vec<&str> = table.lines().collect();
    assert!(
        lines[0].starts_with("WORKER"),
        "the table names its columns: {table}"
    );
    assert!(
        lines[0].contains("STATE"),
        "the state is a column of its own: {table}"
    );
    // One row per worker, and no more.
    assert_eq!(lines.len(), 4, "a header and three workers: {table}");
    for (index, session) in ["s-0", "s-1", "s-2"].iter().enumerate() {
        let row = lines[index + 1];
        assert!(row.starts_with(session), "one row per worker: {row}");
        assert!(
            row.contains("done"),
            "the finished worker reads done: {row}"
        );
    }

    // The rows still carry the state beside the counters.
    let (ok, rows, _) = run(&["fleet", "status", "--dir", &dir_arg], &dir);
    assert!(ok, "the rows render: {rows}");
    assert!(rows.contains("state=done"), "{rows}");
}

/// Promotion opens the session the worker actually ran.
///
/// The worker's own root is the session's journal — not a new root
/// that would look like the same worker and carry none of its
/// history.
#[test]
fn promoting_a_worker_opens_the_session_it_actually_ran() {
    let dir = scratch("promote").join("fleet");
    let dir_arg = dir.display().to_string();
    let (ok, stdout, stderr) = run(
        &["fleet", "run", "--dir", &dir_arg, "--sessions", "2"],
        &dir,
    );
    assert!(ok, "fleet run succeeds: {stdout} {stderr}");

    let (ok, promoted, stderr) = run(&["fleet", "promote", "--dir", &dir_arg, "s-1"], &dir);
    assert!(ok, "promotion resolves: {promoted} {stderr}");
    let worker_root = dir.join("s-1");
    assert!(
        promoted.contains(&worker_root.display().to_string()),
        "the promotion names the worker's own root: {promoted}"
    );
    assert!(
        worker_root.join("segments").is_dir(),
        "and that root holds the journal the worker ran"
    );
    assert!(
        !promoted.contains("s-0"),
        "the promotion names the worker asked for: {promoted}"
    );

    // A worker that does not exist is refused, loudly.
    let (ok, _, stderr) = run(&["fleet", "promote", "--dir", &dir_arg, "s-9"], &dir);
    assert!(!ok, "an unknown worker refuses");
    assert!(stderr.contains("no worker"), "{stderr}");
}

/// The live viewport: a follower watches the fleet's rows as the
/// fleet writes them, and ends when the fleet says it is over.
///
/// The follower starts first, because a supervisor may attach to a
/// fleet that has not started yet. The fleet's own marker ends the
/// watch, so the follower exits by itself rather than waiting for an
/// interrupt.
#[test]
fn a_fleet_status_follower_watches_the_fleet_and_ends_when_it_is_done() {
    use std::process::Stdio;
    use std::sync::mpsc;
    use std::time::Duration;

    let dir = scratch("follow").join("fleet");
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let dir_arg = dir.display().to_string();

    let follower = Command::new(wisp())
        .args([
            "fleet",
            "status",
            "--dir",
            &dir_arg,
            "--table",
            "--follow",
            "--poll-ms",
            "20",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("the follower spawns");

    // The follower must not outlive the test: the wait is bounded, so
    // a follower that never ends fails here instead of hanging.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(follower.wait_with_output());
    });

    let (ok, stdout, stderr) = run(
        &["fleet", "run", "--dir", &dir_arg, "--sessions", "3"],
        &dir,
    );
    assert!(ok, "the fleet runs: {stdout} {stderr}");

    let output = rx
        .recv_timeout(Duration::from_secs(120))
        .expect("the follower ends when the fleet is done");
    let output = output.expect("the follower ends");
    assert!(
        output.status.success(),
        "the follower exits 0: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = String::from_utf8_lossy(&output.stdout);
    assert!(
        text.contains("WORKER"),
        "the follower painted the table: {text}"
    );
    for session in ["s-0", "s-1", "s-2"] {
        assert!(
            text.contains(session),
            "the follower shows {session}: {text}"
        );
    }
    assert!(
        text.contains("done"),
        "the final table shows the workers finished: {text}"
    );
    // A piped stdout is a script: no escape may reach it.
    assert!(
        !text.contains('\u{1b}'),
        "the piped follower writes no escape: {text:?}"
    );
}

/// Promotion preserves the worker result and the destination worktree
/// changes: a cultivating worker's branch merged back into the
/// repository, and promoting that worker neither resets the merge nor
/// disturbs the repository the fleet cultivated.

/// Promotion preserves the worker result and the destination worktree
/// changes: a cultivating worker's branch merged back into the
/// repository, and promoting that worker neither resets the merge nor
/// disturbs the repository the fleet cultivated.
#[test]
fn promoting_a_cultivating_worker_preserves_the_worker_result_and_destination_changes() {
    let dir = testsupport::scratch::scratch("wisp-fleet-promote-cultivation");
    let root = dir.as_path();
    let repo = root.join("project");
    std::fs::create_dir(&repo).unwrap();
    for args in [
        vec!["init", "-q", "-b", "main"],
        vec![
            "-c",
            "user.name=Fixture",
            "-c",
            "user.email=fixture@localhost",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "initial",
        ],
    ] {
        let output = std::process::Command::new("git")
            .args(args)
            .env("HOME", root)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
    }
    let sessions = 2;
    let scripts: Vec<Vec<fleet::ScriptEvent>> = (0..sessions)
        .map(|index| {
            let args =
                format!("{{\"path\": \"worker-{index}.txt\", \"content\": \"from s-{index}\\n\"}}");
            vec![
                fleet::ScriptEvent::Text(format!("worker {index} check-in")),
                fleet::ScriptEvent::ToolCall {
                    id: format!("call-{index}"),
                    name: "fs/write".to_string(),
                    args: args.into_bytes(),
                },
                fleet::ScriptEvent::TurnEnd,
                fleet::ScriptEvent::RunEnd,
            ]
        })
        .collect();
    let spec = fleet::FleetSpec {
        sessions,
        concurrency: 1,
        turns_each: 8,
        tools: vec!["fs/write".to_string()],
        scripts,
        project: Some(repo.clone()),
    };
    let fleet_dir = root.join("fleet");
    let (handle, mut observer) = fleet::spawn(&fleet_dir, &spec).expect("spawn");
    handle.join();
    let reports = observer.poll();
    assert_eq!(reports.len(), sessions, "one report per session");
    for report in &reports {
        assert!(report.opened, "{report:?}");
        assert_eq!(report.error, None, "{report:?}");
    }
    for index in 0..sessions {
        let path = repo.join(format!("worker-{index}.txt"));
        let content =
            std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("worker {index} merged"));
        assert_eq!(content, format!("from s-{index}\n"), "the merge landed");
    }
    let before = std::fs::read_to_string(repo.join("worker-1.txt")).unwrap();

    let dir_arg = fleet_dir.to_str().unwrap();
    let (ok, promoted, stderr) = run(&["fleet", "promote", "--dir", dir_arg, "s-1"], &fleet_dir);
    assert!(ok, "promotion resolves: {promoted} {stderr}");
    let worker_root = fleet_dir.join("s-1");
    assert!(
        promoted.contains(&worker_root.display().to_string()),
        "the promotion names the worker's own root: {promoted}"
    );
    assert!(
        worker_root.join("segments").is_dir(),
        "and that root holds the journal the worker ran"
    );
    let after = std::fs::read_to_string(repo.join("worker-1.txt")).unwrap();
    assert_eq!(
        before, after,
        "promotion preserved the destination worktree changes"
    );
    let status = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["status", "--porcelain"])
        .output()
        .unwrap();
    assert!(
        String::from_utf8_lossy(&status.stdout).trim().is_empty(),
        "the repository stayed clean after promotion"
    );
    let branch = std::process::Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "--verify", "wisp/s-1"])
        .output()
        .unwrap();
    assert!(
        branch.status.success(),
        "the worker branch survives promotion"
    );
    std::fs::remove_dir_all(dir.as_path()).ok();
}
