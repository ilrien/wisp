//! `wisp schedules list|check|status` through the shipped binary, plus the
//! journal reader against a written fire journal
//! (`docs/design/schedules-v0.md`).
//!
//! The listing and checking verbs are read-only: they create nothing,
//! start no loop, and touch no network. The one mutating verb (`run`)
//! is covered by the crate fixtures with a ManualClock; here the fire
//! journal is written directly with [`FireJournal`] and read back
//! through `status`.

use corelib::{BranchId, SessionId};
use schedules::journal::{journal_dir, read_journal, FireJournal, FireOutcome, FireRecord};
use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wisp-schedules-cli-{name}-{}-{id}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&path);
    std::fs::create_dir_all(&path).expect("scratch root");
    path
}

fn wisp_run(cwd: &Path, args: &[&str]) -> std::process::Output {
    Command::new(wisp())
        .current_dir(cwd)
        .args(args)
        .env("WISP_CREDENTIALS_FILE", cwd.join("no-credentials.env"))
        .output()
        .expect("wisp runs")
}

fn schedule_file(project: &Path, file: &str, name: &str, cron: &str) -> PathBuf {
    let dir = project.join(".wisp-chat").join("schedules");
    std::fs::create_dir_all(&dir).expect("schedules dir");
    let path = dir.join(file);
    let text =
        format!("---\nname: {name}\ncron: \"{cron}\"\ndescription: fixture\n---\nFire the body.\n");
    std::fs::write(&path, text).expect("schedule writes");
    path
}

#[test]
fn schedules_list_reports_valid_and_invalid_files_and_creates_nothing() {
    let project = scratch("list");
    schedule_file(&project, "nightly.md", "nightly", "0 2 * * *");
    let output = wisp_run(&project, &["schedules", "list", project.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status {:?}: {stdout}{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("nightly cron=\"0 2 * * *\" next="),
        "{stdout}"
    );
    assert!(stdout.contains("enabled=true"), "{stdout}");

    let json = wisp_run(
        &project,
        &["schedules", "list", project.to_str().unwrap(), "--json"],
    );
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(json.status.success(), "{json_out}");
    assert!(json_out.contains("\"name\":\"nightly\""), "{json_out}");
    assert!(json_out.contains("\"enabled\":true"), "{json_out}");
    assert!(json_out.contains("\"invalid\":[]"), "{json_out}");

    // A directory that never declared schedules answers without
    // creating `.wisp-chat`.
    let empty = scratch("list-empty");
    let output = wisp_run(&empty, &["schedules", "list"]);
    assert!(output.status.success(), "{:?}", output.status);
    assert!(!empty.join(".wisp-chat").exists(), "list creates nothing");

    // One invalid file is reported as an invalid entry and exits 1.
    schedule_file(&empty, "broken.md", "broken", "not a cron");
    let output = wisp_run(&empty, &["schedules", "list"]);
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("invalid "), "{stdout}");
    assert!(stdout.contains("broken.md"), "{stdout}");
}

#[test]
fn schedules_check_prints_next_times_and_refuses_bad_files() {
    let project = scratch("check");
    let file = schedule_file(&project, "nightly.md", "nightly", "0 2 * * *");
    let output = wisp_run(
        &project,
        &["schedules", "check", file.to_str().unwrap(), "--count", "2"],
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("nightly cron=\"0 2 * * *\""), "{stdout}");
    let nexts: Vec<&str> = stdout
        .lines()
        .filter(|line| line.starts_with("next "))
        .collect();
    assert_eq!(nexts.len(), 2, "{stdout}");
    for line in nexts {
        let minute = line.trim_start_matches("next ");
        assert!(minute.ends_with('Z') && minute.contains('T'), "{minute}");
    }

    let json = wisp_run(
        &project,
        &[
            "schedules",
            "check",
            file.to_str().unwrap(),
            "--count",
            "3",
            "--json",
        ],
    );
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(json.status.success(), "{json_out}");
    assert!(json_out.contains("\"name\":\"nightly\""), "{json_out}");
    assert_eq!(json_out.matches('Z').count(), 3, "{json_out}");

    let broken = schedule_file(&project, "broken.md", "broken", "0 24 * * *");
    let refused = wisp_run(&project, &["schedules", "check", broken.to_str().unwrap()]);
    assert_eq!(refused.status.code(), Some(2), "{:?}", refused.status);
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(stderr.contains("cron"), "{stderr}");

    let missing = wisp_run(&project, &["schedules", "check", "nope.md"]);
    assert_eq!(missing.status.code(), Some(2), "{:?}", missing.status);
}

#[test]
fn schedules_status_reads_the_journal_and_never_creates_one() {
    let root = scratch("status-empty");
    let output = wisp_run(&root, &["schedules", "status", root.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    assert!(!root.join("schedules").exists(), "status creates nothing");

    let root = scratch("status");
    let dir = journal_dir(&root, "schedules");
    {
        let mut journal = FireJournal::open(
            &dir,
            SessionId::new("chat").expect("static id"),
            BranchId::new("b").expect("static branch"),
        )
        .expect("journal opens");
        for record in [
            FireRecord::FireDue {
                name: "nightly".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
            },
            FireRecord::FireStarted {
                name: "nightly".to_string(),
                minute: "2026-12-27T10:00Z".to_string(),
                from: None,
            },
            FireRecord::FireSettled {
                name: "nightly".to_string(),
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
    let facts =
        read_journal(&dir, &SessionId::new("chat").expect("static id")).expect("journal reads");
    assert_eq!(facts.len(), 3);

    let output = wisp_run(&root, &["schedules", "status", root.to_str().unwrap()]);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        stdout.contains("nightly@2026-12-27T10:00Z: completed"),
        "{stdout}"
    );

    let json = wisp_run(
        &root,
        &["schedules", "status", root.to_str().unwrap(), "--json"],
    );
    let json_out = String::from_utf8_lossy(&json.stdout);
    assert!(json.status.success(), "{json_out}");
    assert!(json_out.contains("\"state\":\"completed\""), "{json_out}");
    assert!(
        json_out.contains("\"schedules\":\"schedules\""),
        "{json_out}"
    );
}

#[test]
fn schedules_help_completion_and_usage_errors() {
    let dir = scratch("help");
    let help = wisp_run(&dir, &["schedules", "--help"]);
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help.status.success(), "{:?}", help.status);
    assert!(stdout.starts_with("usage: wisp schedules"), "{stdout}");

    let bogus = wisp_run(&dir, &["schedules", "frobnicate"]);
    assert_eq!(bogus.status.code(), Some(2), "{:?}", bogus.status);
    let stderr = String::from_utf8_lossy(&bogus.stderr);
    assert!(stderr.contains("schedules"), "{stderr}");
    assert!(!dir.join("--").exists());

    let completion = wisp_run(&dir, &["completion", "bash"]);
    let script = String::from_utf8_lossy(&completion.stdout);
    assert!(completion.status.success(), "{:?}", completion.status);
    assert!(script.contains("schedules"), "completion knows the command");
}

#[test]
fn schedules_run_refuses_an_invalid_file_before_opening_a_session() {
    let project = scratch("run-refuse");
    schedule_file(&project, "broken.md", "broken", "0 24 * * *");
    let output = wisp_run(&project, &["schedules", "run", project.to_str().unwrap()]);
    assert_eq!(output.status.code(), Some(2), "{:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("schedule refused"), "{stderr}");
    assert!(stderr.contains("cron"), "{stderr}");
    assert!(
        !project
            .join(".wisp-chat")
            .join("schedules")
            .join("schedules")
            .exists(),
        "a refused run creates no journal"
    );
}

#[test]
fn schedules_status_refuses_a_missing_named_journal() {
    let root = scratch("status-missing");
    let output = wisp_run(
        &root,
        &[
            "schedules",
            "status",
            root.to_str().unwrap(),
            "--name",
            "nope",
        ],
    );
    assert_eq!(output.status.code(), Some(1), "{:?}", output.status);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("nope"), "{stderr}");
    assert!(!root.join("schedules").exists(), "status creates nothing");
}
