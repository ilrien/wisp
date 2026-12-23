//! `wisp steer` through the shipped binary.
//!
//! The command is a supervisor's channel into a session that is already
//! running, so what matters is not that it prints something — it is
//! that what it writes is **exactly one addressed message**, in a form
//! the session can read without guessing. Every assertion here is
//! against the inbox's own bytes, read through the same contract the
//! session reads, so the test fails if the command changes what it
//! means by a message, not merely how it spells one.
//!
//! One clause is load-bearing beyond the command itself: the inbox
//! lives in the session root, and the quota ledger refuses to open a
//! session whose root holds a file it cannot classify. A steer that
//! made the root unopenable would be a steer that broke the session it
//! was steering — so the last fixture here runs a session with an
//! inbox in its root and asserts it still opens.

use corelib::inbox::{self, SteerMessage};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wisp-steer-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn steer(dir: &Path, args: &[&str]) -> Output {
    Command::new(wisp())
        .current_dir(dir)
        .arg("steer")
        .args(args)
        .output()
        .expect("wisp steer runs")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The messages the inbox holds, read the way the session reads them.
fn messages(root: &Path) -> Vec<SteerMessage> {
    let (messages, _) = inbox::read_from(&inbox::inbox_path(root), 0).expect("the inbox reads");
    messages
}

#[test]
fn a_steer_writes_one_addressed_message() {
    let dir = scratch("one");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = steer(
        &dir,
        &[
            "--dir",
            &root_arg,
            "--session",
            "s-1",
            "stop",
            "and",
            "do",
            "this",
        ],
    );
    assert!(
        output.status.success(),
        "the steer succeeds: {}",
        stderr_of(&output)
    );
    assert!(
        stdout_of(&output).contains("queued for session s-1"),
        "the command says what it did: {}",
        stdout_of(&output)
    );

    let held = messages(&root);
    assert_eq!(held.len(), 1, "one message is in the inbox: {held:?}");
    assert_eq!(held[0].session, "s-1", "the message is addressed");
    assert_eq!(held[0].text, "stop and do this", "the message is the line");
    assert!(!held[0].token.is_empty(), "the message carries a receipt");
}

#[test]
fn two_steers_are_two_whole_messages() {
    let dir = scratch("two");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    for message in ["first", "second"] {
        let output = steer(&dir, &["--dir", &root_arg, "--session", "s-1", message]);
        assert!(
            output.status.success(),
            "the steer succeeds: {}",
            stderr_of(&output)
        );
    }
    let held = messages(&root);
    assert_eq!(held.len(), 2, "both messages are in the inbox: {held:?}");
    assert_eq!(held[0].text, "first");
    assert_eq!(held[1].text, "second");
    assert_ne!(
        held[0].token, held[1].token,
        "two messages never share a receipt"
    );
}

#[test]
fn a_steer_without_a_message_is_refused() {
    let dir = scratch("refused");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = steer(&dir, &["--dir", &root_arg, "--session", "s-1"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a refusal is exit 2: {}",
        stderr_of(&output)
    );
    assert!(
        stderr_of(&output).contains("a message is required"),
        "the refusal says why: {}",
        stderr_of(&output)
    );
    assert!(
        !inbox::inbox_path(&root).exists(),
        "a refused steer writes nothing"
    );
}

#[test]
fn a_steer_without_a_session_is_refused() {
    let dir = scratch("no-session");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = steer(&dir, &["--dir", &root_arg, "hello"]);
    assert_eq!(
        output.status.code(),
        Some(2),
        "a refusal is exit 2: {}",
        stderr_of(&output)
    );
    assert!(
        stderr_of(&output).contains("--session is required"),
        "the refusal says why: {}",
        stderr_of(&output)
    );
}

#[test]
fn the_inbox_does_not_break_the_session_it_steers() {
    // The inbox is a file in the session root, and the quota ledger
    // refuses to open a session whose root holds a file it cannot
    // classify. A steer that made the root unopenable would be a steer
    // that broke the session it was steering.
    let dir = scratch("opens");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();
    let output = steer(&dir, &["--dir", &root_arg, "--session", "s-1", "hello"]);
    assert!(
        output.status.success(),
        "the steer succeeds: {}",
        stderr_of(&output)
    );

    let mut command = Command::new(wisp());
    command
        .current_dir(&dir)
        .arg("run")
        .arg("--headless")
        .arg(&root)
        .arg("s-1");
    command.env("WISP_CREDENTIALS_FILE", dir.join("no-credentials.env"));
    let run = command.output().expect("wisp run --headless runs");
    assert!(
        run.status.success(),
        "the session still opens and runs with an inbox in its root: {}",
        stderr_of(&run)
    );
}
