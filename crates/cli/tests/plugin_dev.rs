//! `wisp plugin dev [--watch]` at the process boundary: the opt-in
//! developer utility stays up and stays separate from session UX.
//!
//! `plugin dev` is a plugin-authoring loop, not a session surface:
//! it builds a scaffold dir, prints one conformance report, and —
//! only with `--watch` — stays up polling mtimes for rebuilds. The
//! session prompt loop never watches the filesystem and never
//! rebuilds anything; these fixtures pin the dev side of that
//! separation (one shot exits, `--watch` stays) without asserting
//! anything about sessions.

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch(tag: &str) -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir =
        std::env::temp_dir().join(format!("wisp-plugin-dev-{tag}-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// One shot refuses a bare dir and exits: no scaffold markers means
/// no build, and the refusal names what a scaffold needs.
#[test]
fn plugin_dev_without_watch_refuses_a_bare_dir_and_exits() {
    let dir = scratch("bare");
    let output = Command::new(wisp())
        .args(["plugin", "dev"])
        .arg(&dir)
        .current_dir(&dir)
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(1),
        "a bare dir fails the one-shot dev run"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stderr.contains("not a scaffolded plugin dir")
            || stdout.contains("not a scaffolded plugin dir"),
        "and the refusal names the scaffold markers: stderr={stderr:?} stdout={stdout:?}"
    );
}

/// `--watch` is still alive after its first poll interval: spawn,
/// wait past two polls, and require the process to still be running
/// before killing it. The report text itself is pinned by the
/// one-shot refusal test and the `dev_once` unit fixtures.
#[test]
fn plugin_dev_watch_survives_past_its_first_poll() {
    let dir = scratch("alive");
    let mut child = Command::new(wisp())
        .args(["plugin", "dev"])
        .arg(&dir)
        .arg("--watch")
        .current_dir(&dir)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("wisp runs");
    std::thread::sleep(Duration::from_millis(2500));
    let alive = child.try_wait().expect("try_wait").is_none();
    let _ = child.kill();
    let _ = child.wait();
    assert!(
        alive,
        "--watch stays up instead of exiting after one report"
    );
}
