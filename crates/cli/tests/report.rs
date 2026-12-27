//! `wisp report` on a finished run: the static document carries the
//! transcript and the spend, delivery goes to a terminal or to the
//! file `--out` names, and a redirected stdout without `--out` is
//! refused rather than filled.
//!
//! The run here is a real one: `wisp exec` on an isolated credentials
//! file, so the echo fallback answers and journals exactly like the
//! interactive twin. Calls with their measured durations and the
//! gate's approvals render through the same reader and renderer, and
//! are pinned where the scripted journal lives (the session
//! `report_facts_for_journal` tests); this file pins the command
//! surface around them: what the binary prints, where it writes,
//! and what it refuses.

use std::process::Command;

fn scratch() -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "wisp-report-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duty| duty.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    let creds = dir.join("no-credentials.env");
    std::fs::write(&creds, "").expect("empty credentials stay echo");
    std::fs::set_permissions(&creds, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .expect("credentials are owner-only");
    (dir, creds)
}

fn wisp(dir: &std::path::Path, creds: &std::path::Path, args: &[&str]) -> std::process::Output {
    Command::new(testsupport::binaries::probe_binary(env!(
        "CARGO_BIN_EXE_wisp"
    )))
    .args(args)
    .current_dir(dir)
    .env("WISP_CREDENTIALS_FILE", creds)
    .output()
    .expect("wisp runs")
}

#[test]
fn report_on_a_finished_run_writes_transcript_and_spend_to_out() {
    let (dir, creds) = scratch();
    let root = dir.join("sess");
    // `exec` takes the root first, then `--`, then the prompt words.
    let out = wisp(
        &dir,
        &creds,
        &[
            "exec",
            "--demo",
            root.to_str().unwrap(),
            "--",
            "hello report",
        ],
    );
    assert!(out.status.success(), "the scripted turn ran: {out:?}");

    let file = dir.join("run-report.txt");
    let out = wisp(
        &dir,
        &creds,
        &[
            "report",
            root.to_str().unwrap(),
            "--out",
            file.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "report --out exits 0: {out:?}");
    let report = std::fs::read_to_string(&file).expect("report written");
    assert!(
        report.contains("you: hello report"),
        "the transcript carries the prompt: {report}"
    );
    assert!(
        report.contains("demo: echo: hello report (no model called)"),
        "the transcript carries the labeled demo reply: {report}"
    );
    assert!(
        report.contains("outcome: done"),
        "a finished echo run is done: {report}"
    );
    assert!(
        report.contains("billed turns:"),
        "the spend names the billed turns: {report}"
    );
    assert!(
        report.contains("(no calls)") && report.contains("(no approvals)"),
        "empty sections say so instead of vanishing: {report}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn report_to_a_pipe_without_out_is_refused() {
    let (dir, creds) = scratch();
    let root = dir.join("sess");
    let out = wisp(
        &dir,
        &creds,
        &["exec", "--demo", root.to_str().unwrap(), "--", "hello"],
    );
    assert!(out.status.success(), "the scripted turn ran: {out:?}");

    // The harness always pipes stdout, so a bare `report` here is the
    // redirected case: refused, with the way out named.
    let out = wisp(&dir, &creds, &["report", root.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(1), "a pipe gets no report: {out:?}");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("--out"),
        "the refusal names the way out: {stderr}"
    );
    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn report_out_never_overwrites() {
    let (dir, creds) = scratch();
    let root = dir.join("sess");
    let out = wisp(
        &dir,
        &creds,
        &["exec", "--demo", root.to_str().unwrap(), "--", "hello"],
    );
    assert!(out.status.success(), "the scripted turn ran: {out:?}");

    let file = dir.join("run-report.txt");
    std::fs::write(&file, "the operator's own words\n").expect("pre-existing file");
    let out = wisp(
        &dir,
        &creds,
        &[
            "report",
            root.to_str().unwrap(),
            "--out",
            file.to_str().unwrap(),
        ],
    );
    assert!(
        !out.status.success(),
        "an existing file stops the write: {out:?}"
    );
    assert_eq!(
        std::fs::read_to_string(&file).expect("file kept"),
        "the operator's own words\n",
        "the first file stands"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// A missing root is named as a missing root.
///
/// The journal read surfaced `writer filesystem: No such file or
/// directory (os error 2)`, which names an internal component: the
/// operator could not tell a mistyped path from a broken store, and a
/// typo is by far the likelier cause. The message now names the path.
#[test]
fn report_on_a_missing_root_names_the_root() {
    let (dir, creds) = scratch();
    let missing = dir.join("not-a-session");
    let out = wisp(
        &dir,
        &creds,
        &["report", missing.to_str().unwrap(), "--out", "r.txt"],
    );
    assert!(!out.status.success(), "a missing root is an error");
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("no session root at") && stderr.contains("not-a-session"),
        "the message names the missing root rather than an internal component: {stderr}"
    );
    assert!(
        !stderr.contains("writer filesystem"),
        "the internal component name is not what the operator sees: {stderr}"
    );
    assert!(
        !dir.join("r.txt").exists(),
        "no report file is written for a root that does not exist"
    );
}
