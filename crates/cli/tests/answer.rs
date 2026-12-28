//! `wisp answer` writes one addressed answer into a session's UI
//! answer file, and `wisp ui` reads the session's UI outbox back
//! decoded. Together they are the supervisor's hands on a parked
//! session: `wisp ui` shows what the session is waiting on, and
//! `wisp answer` answers it by request id.

use corelib::inbox::{self, InboxMessage};
use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    let dir = env!("CARGO_BIN_EXE_wisp");
    PathBuf::from(dir)
}

fn scratch(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("wisp-answer-cli-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

fn run(dir: &PathBuf, args: &[&str]) -> std::process::Output {
    Command::new(wisp())
        .current_dir(dir)
        .args(args)
        .output()
        .expect("wisp runs")
}

fn stdout_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is text")
}

fn stderr_of(output: &std::process::Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is text")
}

/// `wisp answer` writes one answer addressed to a session and a
/// request id: the parked session matches it to its question.
#[test]
fn answer_writes_one_addressed_answer() {
    let dir = scratch("one");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = run(
        &dir,
        &["answer", "--dir", &root_arg, "--session", "s-1", "q-1", "y"],
    );
    assert!(
        output.status.success(),
        "the answer queues: {}",
        stderr_of(&output)
    );
    let (answers, _) = inbox::read_ui_answers_from(&root.join(inbox::UI_ANSWER_FILE), 0)
        .expect("the answers read");
    assert_eq!(answers.len(), 1, "one answer lands");
    assert_eq!(answers[0].token, "q-1");
    assert_eq!(answers[0].session, "s-1");
    assert_eq!(answers[0].text, "y");
}

/// An answer that is not a consent word is refused before
/// anything is written: the parked session only understands yes
/// and no, and anything else would wait out the deadline.
#[test]
fn answer_that_is_not_yes_or_no_is_refused() {
    let dir = scratch("word");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();

    let output = run(
        &dir,
        &[
            "answer",
            "--dir",
            &root_arg,
            "--session",
            "s-1",
            "q-1",
            "maybe",
        ],
    );
    assert!(
        !output.status.success(),
        "a non-answer refuses: {}",
        stdout_of(&output)
    );
    assert!(
        stderr_of(&output).contains("answer y or n"),
        "the refusal names the words: {}",
        stderr_of(&output)
    );
    assert!(
        !root.join(inbox::UI_ANSWER_FILE).exists(),
        "a refused answer writes nothing"
    );
}

/// `wisp ui` reads the outbox back decoded: one request per block,
/// with its id, its method, and its body.
#[test]
fn ui_reads_the_outbox_back_decoded() {
    let dir = scratch("read");
    let root = dir.join("session");
    std::fs::create_dir_all(&root).expect("the root exists");
    let root_arg = root.display().to_string();
    inbox::append_ui(
        &root.join(inbox::UI_FILE),
        &InboxMessage {
            token: "q-1".to_string(),
            session: "s-1".to_string(),
            text: "confirm\nrun `cargo test`?".to_string(),
        },
    )
    .expect("the request appends");
    inbox::append_ui(
        &root.join(inbox::UI_FILE),
        &InboxMessage {
            token: "q-9".to_string(),
            session: "other".to_string(),
            text: "notify\nelsewhere".to_string(),
        },
    )
    .expect("the other session's notice appends");

    let output = run(&dir, &["ui", "--dir", &root_arg, "--session", "s-1"]);
    assert!(
        output.status.success(),
        "the outbox reads: {}",
        stderr_of(&output)
    );
    let shown = stdout_of(&output);
    assert!(
        shown.contains("q-1") && shown.contains("confirm") && shown.contains("run `cargo test`?"),
        "the request reads back decoded: {shown}"
    );
    assert!(
        !shown.contains("elsewhere"),
        "another session's lines are not shown: {shown}"
    );

    /// `--text` answers an `ask_question` prompt: the free-form text is
    /// written verbatim as the answer line for the request id.
    #[test]
    fn answer_text_writes_one_free_form_answer() {
        let dir = scratch("text");
        let root = dir.join("session");
        std::fs::create_dir_all(&root).expect("the root exists");
        let root_arg = root.display().to_string();

        let output = run(
            &dir,
            &[
                "answer",
                "--dir",
                &root_arg,
                "--session",
                "s-1",
                "--text",
                "  Beta  ",
                "q-2",
            ],
        );
        assert!(
            output.status.success(),
            "the text answer queues: {}",
            stderr_of(&output)
        );
        let (answers, _) = inbox::read_ui_answers_from(&root.join(inbox::UI_ANSWER_FILE), 0)
            .expect("the answers read");
        assert_eq!(answers.len(), 1, "one answer lands");
        assert_eq!(answers[0].token, "q-2");
        assert_eq!(answers[0].session, "s-1");
        assert_eq!(answers[0].text, "Beta");

        let empty_dir = scratch("text-empty");
        let empty_root = empty_dir.join("session");
        std::fs::create_dir_all(&empty_root).expect("the root exists");
        let empty_arg = empty_root.display().to_string();
        let refused = run(
            &empty_dir,
            &[
                "answer",
                "--dir",
                &empty_arg,
                "--session",
                "s-1",
                "--text",
                "   ",
                "q-2",
            ],
        );
        assert!(!refused.status.success(), "an empty text answer refuses");
        assert!(
            stderr_of(&refused).contains("--text needs a non-empty answer"),
            "the refusal names the reason: {}",
            stderr_of(&refused)
        );
        assert!(
            !empty_root.join(inbox::UI_ANSWER_FILE).exists(),
            "a refused text answer writes nothing"
        );
    }
}
