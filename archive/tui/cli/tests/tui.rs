//! `wisp tui` at the process boundary: the argv contract, the refusal
//! path when there is no terminal, and the surface the command
//! advertises.
//!
//! The layout and render rules are asserted without a pty in the
//! `wisp-tui` crate. What cannot be asserted there is what the binary
//! does before it ever reaches a terminal: whether it refuses a pipe
//! instead of filling it with escape sequences, and whether the command
//! is discoverable. Those are here.

use std::path::PathBuf;
use std::process::Command;

fn wisp() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_wisp"))
}

fn scratch() -> PathBuf {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let id = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("wisp-tui-cli-{}-{id}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("scratch dir");
    dir
}

/// The refusal is the whole point of this test: a TTY surface invoked
/// with stdout on a pipe must say so and stop, naming the two surfaces
/// that do work headlessly. Without the check the run would enter raw
/// mode (or fail deeper in), and the worst outcome — escape sequences
/// and cursor moves in a CI log — is invisible until someone reads the
/// log.
///
/// The ESC assertion is the part that actually bites: a message on
/// stderr is easy, and a clean stream with no escape byte is what makes
/// the refusal trustworthy.
#[test]
fn tui_without_a_tty_refuses_and_writes_no_escape_sequences() {
    let dir = scratch();
    let output = Command::new(wisp())
        .arg("tui")
        .arg(dir.join("sess"))
        .output()
        .expect("wisp runs");

    assert_eq!(
        output.status.code(),
        Some(1),
        "a TTY surface with no TTY is refused, not attempted"
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("needs a terminal"),
        "and it says why: {stderr:?}"
    );
    for alternative in ["wisp exec"] {
        assert!(
            stderr.contains(alternative),
            "naming {alternative} as the way to run headlessly: {stderr:?}"
        );
    }
    assert!(
        !output.stderr.contains(&0x1b) && !output.stdout.contains(&0x1b),
        "no escape byte reaches a pipe or a log: stdout={:?} stderr={stderr:?}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !dir.join("sess").exists(),
        "a refused command line writes no session root either: {}",
        dir.join("sess").display()
    );
}

/// `wisp tui` takes an optional session root and nothing else. Extra
/// words are a usage error rather than a silently ignored tail, which
/// is the same rule every other single-argument command follows.
#[test]
fn tui_takes_a_session_root_and_nothing_else() {
    let dir = scratch();
    let output = Command::new(wisp())
        .args(["tui", "one", "two"])
        .current_dir(&dir)
        .output()
        .expect("wisp runs");
    assert_eq!(
        output.status.code(),
        Some(2),
        "extra arguments are usage: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(
        !String::from_utf8_lossy(&output.stderr).is_empty(),
        "and the refusal is written down"
    );
}

/// A surface nobody can find is not a surface. `wisp --help` is the
/// discovery path a new command has to appear on, and the argv-only
/// surface column is how the registry says where it may run.
#[test]
fn the_tui_is_discoverable_from_help_and_the_registry() {
    let dir = scratch();
    let help = Command::new(wisp())
        .arg("--help")
        .current_dir(&dir)
        .output()
        .expect("wisp runs");
    let text = String::from_utf8_lossy(&help.stdout);
    assert!(text.contains("tui"), "help lists the tui command: {text}");
    assert!(
        !text.contains("\u{1b}"),
        "and plain help stays free of escape bytes"
    );

    // The in-session surface refuses it before any dispatch: a terminal
    // cannot be opened from inside one, so `/tui` is the registry's
    // stated refusal rather than a silent no-op.
    let mut session = Command::new(wisp());
    session
        .args([
            "exec",
            dir.join("sess").to_str().expect("path"),
            "--",
            "/tui",
        ])
        .current_dir(&dir)
        .env("EVE_CREDENTIALS_FILE", dir.join("no-credentials.env"));
    let typed = session.output().expect("wisp runs");
    let refusal = String::from_utf8_lossy(&typed.stderr);
    assert!(
        refusal.contains("unavailable on session") && refusal.contains("wisp subcommand"),
        "the session surface refuses an argv-only command by name: {refusal:?}"
    );
}
