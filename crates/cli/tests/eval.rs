//! R4 CLI gate: `wisp eval run` replays recorded fixtures with
//! stable verdicts and exit codes.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn corpus() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("eval")
        .join("fixtures")
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "wisp-evalcli-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn eval_run_replays_the_committed_corpus() {
    let output = Command::new(wisp())
        .args(["eval", "run"])
        .arg(corpus())
        .output()
        .expect("wisp runs");
    let stdout = String::from_utf8(output.stdout).expect("eval output is text");
    assert!(
        output.status.success(),
        "corpus replays green: {stdout} {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(stdout.contains("MATCH scripted-openai/gpt-x"), "{stdout}");
    assert!(stdout.contains("MATCH scripted-local/tiny-y"), "{stdout}");
    assert!(
        stdout.contains("MATCH scripted-anthropic/claude-x"),
        "{stdout}"
    );
    assert!(stdout.contains("MATCH scripted-gemini/flash-x"), "{stdout}");
    assert!(
        stdout.contains("6 passed, 0 failed (6 fixtures)"),
        "{stdout}"
    );
}

#[test]
fn eval_run_fails_closed_on_empty_or_missing_dirs() {
    let empty = scratch("empty");
    let output = Command::new(wisp())
        .args(["eval", "run"])
        .arg(&empty)
        .output()
        .expect("wisp runs");
    assert!(!output.status.success(), "empty dir must fail");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("no fixtures"),
        "empty dir says so: {:?}",
        String::from_utf8_lossy(&output.stderr)
    );
    let missing = empty.join("does-not-exist");
    let output = Command::new(wisp())
        .args(["eval", "run"])
        .arg(&missing)
        .output()
        .expect("wisp runs");
    assert!(!output.status.success(), "missing dir must fail");
}

#[test]
fn eval_rejects_bad_verbs_with_usage() {
    for args in [vec!["eval"], vec!["eval", "record"], vec!["eval", "run"]] {
        let output = Command::new(wisp())
            .args(&args)
            .output()
            .expect("wisp runs");
        assert_eq!(
            output.status.code(),
            Some(2),
            "{args:?} exits 2: {output:?}"
        );
        assert!(
            String::from_utf8_lossy(&output.stderr).contains("wisp eval run"),
            "{args:?} shows usage"
        );
    }
}
