//! `wisp schedules add|update|enable|disable|remove|list --dynamic`
//! through the shipped binary (`docs/design/dynamic-schedules-v0.md`).
//!
//! The mutating verbs write the `eve/schedule-dynamic-v0` journal under
//! the project; listing and refusal paths create nothing. Fire semantics
//! live in `crates/schedules` ManualClock fixtures, and the model-facing
//! `tool/schedule` surface is covered by the crate unit tests and the
//! optional-builtins workflow test.

use schedules::dynamic::{dynamic_dir, read_dynamic_records, DynamicRecord, CREATOR_PROJECT_OWNER};
use std::path::{Path, PathBuf};
use std::process::Command;

fn wisp() -> PathBuf {
    testsupport::binaries::probe_binary(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let path = std::env::temp_dir().join(format!(
        "wisp-dynamic-schedules-cli-{name}-{}-{id}",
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
        .env("WISP_TRUST_FILE", cwd.join("no-trust-file"))
        .output()
        .expect("wisp runs")
}

fn static_file(project: &Path, file: &str, name: &str, cron: &str) -> PathBuf {
    let dir = project.join(".wisp-chat").join("schedules");
    std::fs::create_dir_all(&dir).expect("schedules dir");
    let path = dir.join(file);
    let text =
        format!("---\nname: {name}\ncron: \"{cron}\"\ndescription: fixture\n---\nFire the body.\n");
    std::fs::write(&path, text).expect("schedule writes");
    path
}

#[test]
fn dynamic_schedules_add_list_update_enable_disable_remove() {
    let project = scratch("lifecycle");
    let project_arg = project.to_str().expect("utf8 project");
    let payload = r#"{"task":"Summarize open issues.","context":"daily"}"#;
    let add = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "digest",
            "--cron",
            "*/5 * * * *",
            "--payload",
            payload,
        ],
    );
    let stdout = String::from_utf8_lossy(&add.stdout);
    assert!(
        add.status.success(),
        "{stdout}{}",
        String::from_utf8_lossy(&add.stderr)
    );
    assert!(
        stdout.contains("added digest kind=cron expression=\"*/5 * * * *\" enabled=true"),
        "{stdout}"
    );
    assert!(stdout.contains("creator=project-owner"), "{stdout}");
    assert!(dynamic_dir(&project).is_dir(), "add materialises the store");

    let records = read_dynamic_records(&dynamic_dir(&project)).expect("records");
    assert!(records.iter().any(|record| matches!(
        record,
        DynamicRecord::Created { name, payload: stored, creator, .. }
            if name == "digest" && stored == payload && creator == CREATOR_PROJECT_OWNER
    )));

    let list = wisp_run(&project, &["schedules", "list", project_arg]);
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(list.status.success(), "{stdout}");
    assert!(
        stdout.contains("digest dynamic kind=cron expression=\"*/5 * * * *\""),
        "{stdout}"
    );
    assert!(stdout.contains("creator=project-owner"), "{stdout}");
    assert!(stdout.contains("state=active"), "{stdout}");
    assert!(stdout.contains("payload_bytes="), "{stdout}");
    assert!(
        !stdout.contains("Summarize"),
        "list omits payload: {stdout}"
    );

    let json = wisp_run(&project, &["schedules", "list", project_arg, "--json"]);
    let stdout = String::from_utf8_lossy(&json.stdout);
    assert!(json.status.success(), "{stdout}");
    assert!(stdout.contains("\"dynamic\":[{"), "{stdout}");
    assert!(stdout.contains("\"name\":\"digest\""), "{stdout}");
    assert!(stdout.contains("\"kind\":\"cron\""), "{stdout}");
    assert!(stdout.contains("\"creator\":\"project-owner\""), "{stdout}");
    assert!(stdout.contains("\"invalid\":[]"), "{stdout}");
    assert!(
        !stdout.contains("Summarize"),
        "list JSON omits payload: {stdout}"
    );

    let dynamic_json = wisp_run(
        &project,
        &["schedules", "list", project_arg, "--dynamic", "--json"],
    );
    let stdout = String::from_utf8_lossy(&dynamic_json.stdout);
    assert!(dynamic_json.status.success(), "{stdout}");
    assert!(stdout.contains("\"schedules\":[]"), "{stdout}");
    assert!(stdout.contains("\"dynamic\":[{"), "{stdout}");

    let once = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "once",
            "--at",
            "2026-12-29T10:00Z",
            "--payload",
            r#"{"task":"One shot"}"#,
        ],
    );
    let stdout = String::from_utf8_lossy(&once.stdout);
    assert!(once.status.success(), "{stdout}");
    assert!(
        stdout.contains("added once kind=once expression=\"2026-12-29T10:00Z\""),
        "{stdout}"
    );

    let disabled = wisp_run(&project, &["schedules", "disable", project_arg, "digest"]);
    let stdout = String::from_utf8_lossy(&disabled.stdout);
    assert!(disabled.status.success(), "{stdout}");
    assert!(stdout.contains("disabled digest"), "{stdout}");
    assert!(stdout.contains("enabled=false"), "{stdout}");

    let enabled = wisp_run(&project, &["schedules", "enable", project_arg, "digest"]);
    let stdout = String::from_utf8_lossy(&enabled.stdout);
    assert!(enabled.status.success(), "{stdout}");
    assert!(stdout.contains("enabled digest"), "{stdout}");
    assert!(stdout.contains("enabled=true"), "{stdout}");

    let updated = wisp_run(
        &project,
        &[
            "schedules",
            "update",
            project_arg,
            "digest",
            "--payload",
            r#"{"task":"Updated task"}"#,
        ],
    );
    let stdout = String::from_utf8_lossy(&updated.stdout);
    assert!(updated.status.success(), "{stdout}");
    assert!(stdout.contains("updated digest"), "{stdout}");
    assert!(stdout.contains("kind=cron"), "{stdout}");
    assert!(stdout.contains("creator=project-owner"), "{stdout}");

    let removed = wisp_run(&project, &["schedules", "remove", project_arg, "digest"]);
    let stdout = String::from_utf8_lossy(&removed.stdout);
    assert!(removed.status.success(), "{stdout}");
    assert_eq!(stdout.trim(), "removed digest");
    let list = wisp_run(&project, &["schedules", "list", project_arg]);
    let stdout = String::from_utf8_lossy(&list.stdout);
    assert!(!stdout.contains("digest dynamic"), "{stdout}");
    assert!(stdout.contains("once dynamic kind=once"), "{stdout}");

    let records = read_dynamic_records(&dynamic_dir(&project)).expect("records");
    assert!(records.iter().any(|record| matches!(
        record,
        DynamicRecord::Updated { name, payload, creator, .. }
            if name == "digest" && payload == r#"{"task":"Updated task"}"# && creator == CREATOR_PROJECT_OWNER
    )));
    assert!(records.iter().any(|record| matches!(
        record,
        DynamicRecord::Removed { name } if name == "digest"
    )));
}

#[test]
fn dynamic_schedule_refusals_exit_two_and_create_nothing_unasked() {
    let project = scratch("refusals");
    let project_arg = project.to_str().expect("utf8 project");
    let empty = scratch("list-empty-dynamic");
    let empty_arg = empty.to_str().expect("utf8 project");
    for args in [
        vec!["schedules", "list", empty_arg],
        vec!["schedules", "list", empty_arg, "--dynamic"],
        vec!["schedules", "list", empty_arg, "--dynamic", "--json"],
    ] {
        let output = wisp_run(&empty, &args);
        assert!(
            output.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!empty.join(".wisp-chat").exists(), "list creates nothing");
    }
    let json = wisp_run(&empty, &["schedules", "list", empty_arg, "--json"]);
    let stdout = String::from_utf8_lossy(&json.stdout);
    assert!(
        stdout.contains("\"dynamic\":[]") && stdout.contains("\"invalid\":[]"),
        "{stdout}"
    );

    for (label, args) in [
        (
            "missing timing",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "both timings",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--cron",
                "* * * * *",
                "--at",
                "2026-12-29T10:00Z",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "missing payload",
            vec!["schedules", "add", project_arg, "x", "--cron", "* * * * *"],
        ),
        (
            "bad cron",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--cron",
                "0 24 * * *",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "bad at",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--at",
                "2026-02-30T10:00Z",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "bad payload",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--cron",
                "* * * * *",
                "--payload",
                r#"{"task":""}"#,
            ],
        ),
        (
            "bad name",
            vec![
                "schedules",
                "add",
                project_arg,
                "bad name",
                "--cron",
                "* * * * *",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "bad option",
            vec!["schedules", "add", project_arg, "x", "--bogus"],
        ),
        (
            "empty update",
            vec!["schedules", "update", project_arg, "x"],
        ),
        (
            "both update timings",
            vec![
                "schedules",
                "update",
                project_arg,
                "x",
                "--cron",
                "* * * * *",
                "--at",
                "2026-12-29T10:00Z",
            ],
        ),
        (
            "update missing schedule",
            vec![
                "schedules",
                "update",
                project_arg,
                "nope",
                "--payload",
                r#"{"task":"x"}"#,
            ],
        ),
        (
            "enable missing schedule",
            vec!["schedules", "enable", project_arg, "nope"],
        ),
        (
            "remove missing schedule",
            vec!["schedules", "remove", project_arg, "nope"],
        ),
        (
            "dynamic on add",
            vec![
                "schedules",
                "add",
                project_arg,
                "x",
                "--cron",
                "* * * * *",
                "--payload",
                r#"{"task":"x"}"#,
                "--dynamic",
            ],
        ),
    ] {
        let output = wisp_run(&project, &args);
        assert_eq!(
            output.status.code(),
            Some(2),
            "{label}: status {:?} stdout={} stderr={}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
    }
    let records = read_dynamic_records(&dynamic_dir(&project)).expect("records");
    assert!(
        records.is_empty(),
        "refused mutations journal nothing: {records:?}"
    );

    let add = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "dup",
            "--cron",
            "*/5 * * * *",
            "--payload",
            r#"{"task":"x"}"#,
        ],
    );
    assert!(add.status.success());
    let duplicate = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "dup",
            "--cron",
            "*/5 * * * *",
            "--payload",
            r#"{"task":"y"}"#,
        ],
    );
    assert_eq!(duplicate.status.code(), Some(2), "{:?}", duplicate.status);
    assert!(
        String::from_utf8_lossy(&duplicate.stderr).contains("already exists"),
        "{}",
        String::from_utf8_lossy(&duplicate.stderr)
    );
}

#[test]
fn dynamic_schedule_static_collision_refuses_add_and_run() {
    let project = scratch("collision");
    let project_arg = project.to_str().expect("utf8 project");
    static_file(&project, "shared.md", "shared", "0 2 * * *");
    let collision = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "shared",
            "--cron",
            "* * * * *",
            "--payload",
            r#"{"task":"x"}"#,
        ],
    );
    assert_eq!(collision.status.code(), Some(2), "{:?}", collision.status);
    assert!(
        String::from_utf8_lossy(&collision.stderr).contains("collides"),
        "{}",
        String::from_utf8_lossy(&collision.stderr)
    );
    assert!(!dynamic_dir(&project).exists());

    let add = wisp_run(
        &project,
        &[
            "schedules",
            "add",
            project_arg,
            "only-dynamic",
            "--cron",
            "* * * * *",
            "--payload",
            r#"{"task":"x"}"#,
        ],
    );
    assert!(
        add.status.success(),
        "{}",
        String::from_utf8_lossy(&add.stderr)
    );
    static_file(&project, "only.md", "only-dynamic", "0 2 * * *");
    let run = wisp_run(&project, &["schedules", "run", project_arg]);
    assert_eq!(run.status.code(), Some(2), "{:?}", run.status);
    assert!(
        String::from_utf8_lossy(&run.stderr).contains("declared both statically and dynamically"),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        !project.join("schedules").exists(),
        "a refused run creates no fire journal"
    );
}

#[test]
fn dynamic_schedules_help_and_completion_mention_the_new_verbs() {
    let dir = scratch("help");
    let help = wisp_run(&dir, &["schedules", "--help"]);
    let stdout = String::from_utf8_lossy(&help.stdout);
    assert!(help.status.success(), "{:?}", help.status);
    for verb in ["add", "update", "enable", "disable", "remove", "--dynamic"] {
        assert!(stdout.contains(verb), "help names {verb}: {stdout}");
    }
    let completion = wisp_run(&dir, &["completion", "bash"]);
    let script = String::from_utf8_lossy(&completion.stdout);
    assert!(completion.status.success(), "{:?}", completion.status);
    assert!(script.contains("schedules"), "{script}");
    assert!(
        script.contains("remove"),
        "completion knows new verbs: {script}"
    );
}
