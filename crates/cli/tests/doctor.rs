#![cfg(unix)]

use corelib::{lock::SessionLock, segments::LockedSegmentWriter};
use provider::JVal;
use std::fs;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn standalone(root: &Path) -> PathBuf {
    let bin = root.join("install/bin");
    fs::create_dir_all(&bin).expect("isolated install");
    let wisp = bin.join("wisp");
    let source = env!("CARGO_BIN_EXE_wisp");
    if fs::hard_link(source, &wisp).is_err() {
        fs::copy(source, &wisp).expect("install test binary");
    }
    wisp
}

fn write_private(path: &Path, contents: &str, mode: u32) {
    fs::write(path, contents).expect("write fixture");
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).expect("set fixture mode");
}

fn companions(wisp: &Path) -> PathBuf {
    let bin = wisp.parent().expect("bin directory");
    for name in ["wisp-fs", "wisp-bash", "wisp-git", "git"] {
        write_private(
            &bin.join(name),
            "#!/bin/sh\n: > unexpected-process\n",
            0o700,
        );
    }
    bin.join("git")
}

fn doctor(wisp: &Path, project: &Path, git: &Path, args: &[&str]) -> Output {
    Command::new(wisp)
        .current_dir(project)
        .env_clear()
        .env("HOME", project)
        .env("WISP_CONFIG_FILE", project.join("user-config"))
        .env("WISP_PROJECT_CONFIG_FILE", project.join("project-config"))
        .env("WISP_CREDENTIALS_FILE", project.join("credentials"))
        .env("WISP_GIT_BINARY", git)
        .args(["doctor", "--format", "json"])
        .args(args)
        .output()
        .expect("run doctor")
}

fn report(output: &Output) -> JVal {
    let report = provider::parse_json(&output.stdout).expect("one JSON report");
    assert_eq!(
        report.get("schema").and_then(JVal::as_str),
        Some("eve/doctor-v0")
    );
    report
}

fn row<'a>(report: &'a JVal, id: &str) -> &'a JVal {
    let Some(JVal::Arr(rows)) = report.get("checks") else {
        panic!("missing checks");
    };
    rows.iter()
        .find(|row| row.get("id").and_then(JVal::as_str) == Some(id))
        .expect("named check")
}

fn status<'a>(report: &'a JVal, id: &str) -> Option<&'a str> {
    row(report, id).get("status").and_then(JVal::as_str)
}

#[test]
fn doctor_checks_a_fresh_install_without_spawning_tools_or_creating_a_session() {
    let temp = testsupport::scratch::scratch("wisp-doctor-clean");
    let project = temp.as_path();
    let wisp = standalone(project);
    let git = companions(&wisp);
    write_private(
        &project.join("credentials"),
        "WISP_PROVIDER_OPENAI_API_KEY=token-must-not-be-disclosed\n",
        0o600,
    );
    let output = doctor(&wisp, project, &git, &[]);
    assert!(output.status.success(), "{output:?}");
    assert!(!String::from_utf8_lossy(&output.stdout).contains("token-must-not-be-disclosed"));
    let report = report(&output);
    for id in [
        "git",
        "tool-fs",
        "tool-bash",
        "tool-git",
        "credentials",
        "session-lock",
    ] {
        assert_eq!(status(&report, id), Some("ok"), "{id}");
    }
    assert_eq!(status(&report, "terminal"), Some("note"));
    assert!(!project.join(".wisp-chat").exists());
    assert!(!project.join("unexpected-process").exists());

    let output = doctor(&wisp, project, &git, &["--require-terminal"]);
    assert_eq!(output.status.code(), Some(1));
    let report = self::report(&output);
    assert_eq!(status(&report, "terminal"), Some("error"));
}

#[test]
fn doctor_aggregates_startup_failures_and_redacts_bad_config_content() {
    let temp = testsupport::scratch::scratch("wisp-doctor-broken");
    let project = temp.as_path();
    let wisp = standalone(project);
    write_private(
        &project.join("user-config"),
        "secret-canary-key = secret-canary-value\n",
        0o600,
    );
    write_private(&project.join("credentials"), "a malformed secret\n", 0o600);
    let output = doctor(&wisp, project, &project.join("missing-git"), &[]);
    assert_eq!(output.status.code(), Some(1));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        !stdout.contains("secret-canary") && !stdout.contains("a malformed secret"),
        "{stdout}"
    );
    let report = report(&output);
    for id in [
        "git",
        "tool-fs",
        "tool-bash",
        "tool-git",
        "credentials",
        "user-config",
    ] {
        assert_eq!(status(&report, id), Some("error"), "{id}");
    }
    assert!(!project.join(".wisp-chat").exists());

    let root = project.join("broken-session");
    fs::create_dir(&root).expect("session directory");
    fs::write(root.join("segments"), b"regular file").expect("block journal directory");
    let output = doctor(
        &wisp,
        project,
        &project.join("missing-git"),
        &["--session-root", root.to_str().expect("session path")],
    );
    assert_eq!(output.status.code(), Some(1));
    let report = self::report(&output);
    assert_eq!(status(&report, "session-lock"), Some("error"));
    assert!(!root.join("segments.lock").exists());
}

#[test]
fn doctor_reports_live_writer_locks_and_leaves_owner_records_intact() {
    let temp = testsupport::scratch::scratch("wisp-doctor-lock");
    let project = temp.as_path();
    let wisp = standalone(project);
    let git = companions(&wisp);
    let session = project.join("existing");
    fs::create_dir(&session).expect("session directory");
    let mut guards = Vec::new();
    let mut owner_records = Vec::new();
    for name in ["segments", "goals"] {
        let path = LockedSegmentWriter::lock_path(&session.join(name));
        let lock = SessionLock::acquire(path.clone()).expect("hold existing journal lock");
        let before = fs::read(&path).expect("snapshot owner");
        guards.push(lock);
        owner_records.push((path, before));
    }
    let args = ["--session-root", session.to_str().expect("session path")];
    let output = doctor(&wisp, project, &git, &args);
    assert_eq!(output.status.code(), Some(1));
    let report = report(&output);
    for id in ["session-lock", "goal-lock"] {
        assert_eq!(status(&report, id), Some("error"), "{id}");
    }

    drop(guards);
    let output = doctor(&wisp, project, &git, &args);
    assert!(output.status.success(), "{output:?}");
    for (path, before) in owner_records {
        assert_eq!(fs::read(&path).expect("owner record"), before);
    }
    assert!(!session.join("segments").exists() && !session.join("goals").exists());
}
