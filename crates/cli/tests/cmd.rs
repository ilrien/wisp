//! `wisp cmd` through the shipped binary.
//!
//! The command is a supervisor's channel for *control* into a session
//! that is already running: the session's own command language, sent
//! from another shell. What matters is not that it prints something —
//! it is that what it writes is **exactly one addressed command**, in a
//! form the session can read without guessing. Every assertion here is
//! against the inbox's own bytes, read through the same contract the
//! session reads, so the test fails if the command changes what it
//! means by a command, not merely how it spells one.
//!
//! The command inbox is a **separate file** from the steer inbox, and
//! the last fixture here is the point of that: a prompt written into
//! the steer inbox is not a command, and a command written into the
//! command inbox is not a prompt. One must not be able to smuggle the
//! other.

use corelib::inbox::{self, InboxMessage};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wisp-cmd-cli-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn cmd(dir: &Path, args: &[&str]) -> Output {
    Command::new(wisp())
        .current_dir(dir)
        .arg("cmd")
        .args(args)
        .output()
        .expect("wisp cmd runs")
}

fn stdout_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr_of(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The commands the inbox holds, read the way the session reads them.
fn commands(root: &Path) -> Vec<InboxMessage> {
    let (messages, _) =
        inbox::read_commands_from(&root.join(inbox::COMMAND_FILE), 0).expect("the inbox reads");
    messages
}

#[test]
fn a_command_writes_one_addressed_command() {
    let dir = scratch("one");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = cmd(
        &dir,
        &["--dir", &root_arg, "--session", "s-1", "/fork", "2"],
    );
    assert!(
        output.status.success(),
        "the command succeeds: {}",
        stderr_of(&output)
    );
    assert!(
        stdout_of(&output).contains("queued for session s-1"),
        "the command says what it did: {}",
        stdout_of(&output)
    );

    let held = commands(&root);
    assert_eq!(held.len(), 1, "one command is in the inbox: {held:?}");
    assert_eq!(held[0].session, "s-1", "the command is addressed");
    assert_eq!(held[0].text, "/fork 2", "the command is the line");
    assert!(!held[0].token.is_empty(), "the command carries a receipt");
}

#[test]
fn two_commands_are_two_whole_commands() {
    let dir = scratch("two");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    for line in ["/tree", "/checkpoint manual"] {
        let output = cmd(&dir, &["--dir", &root_arg, "--session", "s-1", line]);
        assert!(
            output.status.success(),
            "the command succeeds: {}",
            stderr_of(&output)
        );
    }
    let held = commands(&root);
    assert_eq!(held.len(), 2, "both commands are in the inbox: {held:?}");
    assert_ne!(
        held[0].token, held[1].token,
        "two commands never share a receipt"
    );
}

#[test]
fn a_command_without_a_command_is_refused() {
    let dir = scratch("empty");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = cmd(&dir, &["--dir", &root_arg, "--session", "s-1"]);
    assert!(
        !output.status.success(),
        "a command with nothing to run is refused: {}",
        stdout_of(&output)
    );
    assert!(
        !root.join(inbox::COMMAND_FILE).exists(),
        "a refused command writes nothing"
    );
}

#[test]
fn a_prompt_is_refused_before_anything_is_written() {
    let dir = scratch("prompt");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = cmd(
        &dir,
        &["--dir", &root_arg, "--session", "s-1", "stop", "that"],
    );
    assert!(
        !output.status.success(),
        "a prompt is not a command: {}",
        stdout_of(&output)
    );
    assert!(
        stderr_of(&output).contains("a prompt belongs to `wisp steer`"),
        "the refusal points at the other door: {}",
        stderr_of(&output)
    );
    assert!(
        !root.join(inbox::COMMAND_FILE).exists(),
        "a refused command writes nothing"
    );
}

#[test]
fn a_command_addressed_to_another_session_is_left_alone() {
    let dir = scratch("addressed");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = cmd(&dir, &["--dir", &root_arg, "--session", "s-2", "/tree"]);
    assert!(output.status.success(), "the command is queued");
    let held = commands(&root);
    assert_eq!(held.len(), 1, "the command is in the inbox");
    assert_eq!(held[0].session, "s-2", "and it names its own session");
}

/// The two channels are separate files under separate schemas.
///
/// A prompt must not be able to smuggle a command, and a command must
/// not be able to pass as a prompt. This is the whole reason the
/// command inbox exists as its own file rather than as a mode of the
/// steer one.
#[test]
fn a_prompt_and_a_command_do_not_read_each_other() {
    let dir = scratch("separate");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let steered = Command::new(wisp())
        .current_dir(&dir)
        .arg("steer")
        .args(["--dir", &root_arg, "--session", "s-1", "do it differently"])
        .output()
        .expect("wisp steer runs");
    assert!(steered.status.success(), "the steer is queued");

    let output = cmd(&dir, &["--dir", &root_arg, "--session", "s-1", "/tree"]);
    assert!(output.status.success(), "the command is queued");

    // The command inbox holds the command, and only the command.
    let held = commands(&root);
    assert_eq!(held.len(), 1, "the command inbox holds one command");
    assert_eq!(held[0].text, "/tree");

    // The steer inbox holds the prompt, and only the prompt.
    let (prompts, _) = inbox::read_from(&root.join(inbox::INBOX_FILE), 0).expect("the inbox reads");
    assert_eq!(prompts.len(), 1, "the steer inbox holds one prompt");
    assert_eq!(prompts[0].text, "do it differently");
}

/// `--wait` reads the reply back: the command is queued, the
/// session's answer arrives under the command's token, and the
/// report is printed with a zero exit. The stand-in session here
/// is the test itself — it reads the queued command's token out
/// of the inbox and answers it — because what is under test is
/// the wait, not the session.
#[test]
fn wait_reads_the_reply_for_its_own_command() {
    let dir = scratch("wait");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let mut child = Command::new(wisp())
        .current_dir(&dir)
        .arg("cmd")
        .args([
            "--dir",
            &root_arg,
            "--session",
            "s-1",
            "--wait",
            "10",
            "/tree",
        ])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .expect("wisp cmd spawns");
    // The command lands first; its token is what the reply must
    // carry. Bounded: a queue that never lands fails the test
    // instead of hanging it.
    let token = {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        loop {
            let held = commands(&root);
            if let Some(first) = held.first() {
                break first.token.clone();
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the command never landed"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    };
    inbox::append_reply(
        &root.join(inbox::REPLY_FILE),
        &InboxMessage {
            token,
            session: "s-1".to_string(),
            text: "ran\nturn 1 (completed)".to_string(),
        },
    )
    .expect("the reply appends");
    let output = child.wait_with_output().expect("wisp cmd exits");
    assert!(
        output.status.success(),
        "a ran reply exits zero: {}",
        stderr_of(&output)
    );
    assert!(
        stdout_of(&output).contains("turn 1 (completed)"),
        "the report is printed: {}",
        stdout_of(&output)
    );
}

/// `--wait 0` reads once: with no session answering, it reports
/// the miss and exits non-zero instead of hanging.
#[test]
fn wait_without_an_answer_reports_the_miss() {
    let dir = scratch("wait-miss");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = cmd(
        &dir,
        &[
            "--dir",
            &root_arg,
            "--session",
            "s-1",
            "--wait",
            "0",
            "/tree",
        ],
    );
    assert!(
        !output.status.success(),
        "no reply is a non-zero exit: {}",
        stdout_of(&output)
    );
    assert!(
        stderr_of(&output).contains("no reply within 0s"),
        "the miss says what happened: {}",
        stderr_of(&output)
    );
    assert_eq!(
        commands(&root).len(),
        1,
        "the command stays queued for the session"
    );
}
