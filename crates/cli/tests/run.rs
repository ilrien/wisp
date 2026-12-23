//! M0 CLI gate: `wisp run --headless` completes a scripted run
//! against a real session root, and `wisp replay` reads the same facts
//! back. No sleeps; the run is fully scripted.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "wisp-m0cli-{name}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn run_headless_completes_and_replay_matches() {
    let root = root("run");
    let run = Command::new(wisp())
        .args(["run", "--headless"])
        .arg(&root)
        .arg("s-m0cli")
        .output()
        .expect("wisp runs");
    assert!(
        run.status.success(),
        "run failed: {}",
        String::from_utf8_lossy(&run.stderr)
    );
    let stdout = String::from_utf8(run.stdout).expect("run output is text");
    assert!(
        stdout.contains("outcome=Some(Completed)"),
        "run completes: {stdout}"
    );
    assert!(stdout.contains("settled=1"), "one call settles: {stdout}");
    assert!(
        stdout.contains("replayed=7"),
        "seven facts replay: {stdout}"
    );

    let replay = Command::new(wisp())
        .args(["replay"])
        .arg(root.join("segments"))
        .arg("s-m0cli")
        .output()
        .expect("wisp replays");
    assert!(
        replay.status.success(),
        "replay failed: {}",
        String::from_utf8_lossy(&replay.stderr)
    );
    let out = String::from_utf8(replay.stdout).expect("replay output is text");
    assert!(out.contains("high-water=7"), "high-water 7: {out}");
    assert!(out.contains("call-settled"), "settlement visible: {out}");
}
